//! Explicit LRU idle-detachment for server-backed [`TabBackend::PersistentPty`] sessions.
//!
//! Keeps the active workspace plus the [`MAX_MOUNTED_BG_WORKSPACES`] most recently used
//! background workspaces mounted for instant 0 ms switching. Older hidden background workspaces
//! whose tabs are server-backed [`TabBackend::PersistentPty`]s release their local
//! `TerminalSession` (worker thread, WebSocket, Ghostty `VtCore`, and `TerminalSnapshot`) and
//! hidden `GRID_ROWS` after [`IDLE_DETACH_SECS`], transitioning cleanly back to
//! [`mount::Mount::Unmounted`] while retaining full tab metadata so returning to the workspace
//! re-attaches and replays scrollback seamlessly from the server.

mod session;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rune::machine::Effects;
use rune::{Tx, WakeKey};
use terminal::SessionStatus;

pub use self::session::{DemandEvent, DetachedDemand, DetachedInput, DetachedSession, TabSession};
use crate::memory::WindowWakes;
#[cfg(not(target_arch = "wasm32"))]
use crate::grid;
use crate::{
    HoverLink, TabBackend, TerminalPane, TerminalSurfaceHost, TerminalTab, calls, mount, ops,
    panel_key, persist, side_ops,
};

/// Most recently used background workspaces kept mounted alongside the active workspace so
/// switching among recent workspaces stays 0 ms instant.
pub const MAX_MOUNTED_BG_WORKSPACES: usize = 4;

/// Seconds a cold background workspace (beyond [`MAX_MOUNTED_BG_WORKSPACES`]) must remain hidden
/// before its server-backed [`TabBackend::PersistentPty`] tabs detach locally.
pub const IDLE_DETACH_SECS: f64 = 90.0;

/// Upper bound waiting for an async metadata save (`persist::queue_terminal_save`) before
/// detaching anyway when storage is slow or unavailable.
const FLUSH_TIMEOUT_SECS: f64 = 5.0;

/// Poll cadence while waiting for an in-flight metadata save to land in `persist::CACHE`.
const FLUSH_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Unique even ASCII `WakeKey` (`b"trm_idld"`, LSB `0`) for cold-workspace idle-detach timers.
const TERM_IDLE_DETACH_WAKE_KEY: WakeKey = WakeKey::new(0x7472_6d5f_6964_6c64);

thread_local! {
    static IDLE_DETACH_WAKES: WindowWakes = const { WindowWakes::new() };
}

fn state_due(state: &IdleDetach) -> Option<f64> {
    match state {
        IdleDetach::Idle => None,
        IdleDetach::Waiting { due_at } => Some(*due_at),
        IdleDetach::Flushing { next_check, deadline, .. } => Some((*next_check).min(*deadline)),
    }
}

fn to_tx_clock(host_now: f64, due: f64, tx: &Tx) -> Option<f64> {
    let clock = tx.clock();
    if !host_now.is_finite() || !due.is_finite() || !clock.is_finite() {
        return None;
    }
    let at = if host_now.to_bits() == clock.to_bits() { due } else { clock + (due - host_now) };
    at.is_finite().then_some(at)
}

fn sync_wake(dirty: &Arc<AtomicBool>, due: Option<f64>, tx: &mut Tx) {
    IDLE_DETACH_WAKES.with(|w| w.sync(dirty, TERM_IDLE_DETACH_WAKE_KEY, due, tx));
}

/// Explicit active/hidden residency of a [`crate::TerminalWorkspace`] on `host.clock()` (`f64`
/// seconds, `wasm32`-safe).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum WorkspaceActivity {
    #[default]
    Active,
    Hidden { since: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ActivityEvent {
    Activated,
    HiddenAt { now: f64 },
    RefreshedHidden { now: f64 },
}

impl WorkspaceActivity {
    pub fn step(&mut self, event: ActivityEvent) -> bool {
        let next = match (*self, event) {
            (Self::Active, ActivityEvent::Activated | ActivityEvent::RefreshedHidden { .. }) => return false,
            (Self::Hidden { .. }, ActivityEvent::Activated) => Self::Active,
            (Self::Active, ActivityEvent::HiddenAt { now }) => Self::Hidden { since: now },
            (Self::Hidden { .. }, ActivityEvent::HiddenAt { .. }) => return false,
            (Self::Hidden { .. }, ActivityEvent::RefreshedHidden { now }) => Self::Hidden { since: now },
        };
        *self = next;
        true
    }

    pub fn hidden_since(self) -> Option<f64> {
        match self {
            Self::Active => None,
            Self::Hidden { since } => Some(since),
        }
    }
}

/// A cold background workspace eligible to detach now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadyDetach {
    pub ws_key: String,
    pub needs_persist: bool,
}

/// Explicit idle-detach scheduler state machine for cold background `PersistentPty` workspaces.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum IdleDetach {
    /// No cold background workspaces beyond [`MAX_MOUNTED_BG_WORKSPACES`] hold detachable tabs.
    #[default]
    Idle,
    /// At least one cold background workspace holds attached `PersistentPty` tabs; earliest
    /// eligibility deadline on `host.clock()` is `due_at`.
    Waiting { due_at: f64 },
    /// A cold workspace reached [`IDLE_DETACH_SECS`] with unsaved metadata in `persist::CACHE`;
    /// queued an async save while its sessions remain attached and checks again at `next_check`.
    Flushing { ws_key: String, next_check: f64, deadline: f64 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum IdleDetachEvent {
    Clear,
    Tick {
        now: f64,
        ready: Option<ReadyDetach>,
        more_ready: bool,
        next_due: Option<f64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdleDetachEffect {
    QueueSave,
    Detach { ws_key: String },
    Wake(Duration),
}

fn wake_delay(due_at: f64, now: f64) -> Duration {
    let secs = due_at - now;
    let clamped = if secs.is_finite() { secs.clamp(0.05, IDLE_DETACH_SECS) } else { IDLE_DETACH_SECS };
    Duration::from_secs_f64(clamped)
}

impl IdleDetach {
    pub fn estimated_bytes(&self) -> usize {
        match self {
            Self::Idle | Self::Waiting { .. } => 0,
            Self::Flushing { ws_key, .. } => ws_key.capacity(),
        }
    }

    pub fn step(&mut self, event: IdleDetachEvent) -> Effects<IdleDetachEffect> {
        let prev = std::mem::take(self);
        match (prev, event) {
            (_, IdleDetachEvent::Clear)
            | (_, IdleDetachEvent::Tick { ready: None, next_due: None, .. }) => {
                *self = Self::Idle;
                Effects::none()
            }
            (prev, IdleDetachEvent::Tick { now, ready: None, next_due: Some(due_at), .. }) => {
                let next = Self::Waiting { due_at };
                let same = prev == next;
                *self = next;
                if same { Effects::none() } else { Effects::one(IdleDetachEffect::Wake(wake_delay(due_at, now))) }
            }
            (
                Self::Flushing { ws_key: flushing, deadline, .. },
                IdleDetachEvent::Tick { now, ready: Some(ready), more_ready, next_due },
            ) => {
                if ready.ws_key == flushing && ready.needs_persist && now < deadline {
                    let next_check = (now + FLUSH_POLL_INTERVAL.as_secs_f64()).min(deadline);
                    *self = Self::Flushing { ws_key: flushing, next_check, deadline };
                    return Effects::one(IdleDetachEffect::Wake(wake_delay(next_check, now)));
                }
                if ready.ws_key != flushing && ready.needs_persist {
                    let deadline = now + FLUSH_TIMEOUT_SECS;
                    let next_check = (now + FLUSH_POLL_INTERVAL.as_secs_f64()).min(deadline);
                    *self = Self::Flushing { ws_key: ready.ws_key, next_check, deadline };
                    return Effects::two(IdleDetachEffect::QueueSave, IdleDetachEffect::Wake(FLUSH_POLL_INTERVAL));
                }
                self.finish_detach(ready.ws_key, more_ready, next_due, now)
            }
            (
                Self::Idle | Self::Waiting { .. },
                IdleDetachEvent::Tick { now, ready: Some(ready), more_ready, next_due },
            ) => {
                if ready.needs_persist {
                    let deadline = now + FLUSH_TIMEOUT_SECS;
                    let next_check = (now + FLUSH_POLL_INTERVAL.as_secs_f64()).min(deadline);
                    *self = Self::Flushing { ws_key: ready.ws_key, next_check, deadline };
                    Effects::two(IdleDetachEffect::QueueSave, IdleDetachEffect::Wake(FLUSH_POLL_INTERVAL))
                } else {
                    self.finish_detach(ready.ws_key, more_ready, next_due, now)
                }
            }
        }
    }

    fn finish_detach(
        &mut self,
        ws_key: String,
        more_ready: bool,
        next_due: Option<f64>,
        now: f64,
    ) -> Effects<IdleDetachEffect> {
        if more_ready {
            *self = Self::Waiting { due_at: now };
            Effects::two(IdleDetachEffect::Detach { ws_key }, IdleDetachEffect::Wake(Duration::from_millis(16)))
        } else if let Some(due_at) = next_due {
            *self = Self::Waiting { due_at };
            Effects::two(IdleDetachEffect::Detach { ws_key }, IdleDetachEffect::Wake(wake_delay(due_at, now)))
        } else {
            *self = Self::Idle;
            Effects::one(IdleDetachEffect::Detach { ws_key })
        }
    }
}

/// Zero-allocation helper to format `"terminal:{id}"` on the stack for `side_tab_visible` checks.
pub(crate) fn with_panel_key<R>(id: &str, f: impl FnOnce(&str) -> R) -> R {
    const PREFIX: &str = "terminal:";
    let total = PREFIX.len() + id.len();
    let mut stack = [0u8; 96];
    if total <= stack.len() {
        stack[..PREFIX.len()].copy_from_slice(PREFIX.as_bytes());
        stack[PREFIX.len()..total].copy_from_slice(id.as_bytes());
        if let Ok(key) = std::str::from_utf8(&stack[..total]) {
            return f(key);
        }
    }
    f(&panel_key(id))
}

/// Zero-allocation lookup of the active workspace key present in `pane.workspaces`.
pub(crate) fn active_workspace_key_ref(host: &dyn TerminalSurfaceHost) -> Option<&str> {
    let pane = host.terminal();
    if host.is_story_stage() {
        let key = host.story_workspace_key();
        return pane.workspaces.get_key_value(key).map(|(k, _)| k.as_str());
    }
    let sid = host.active_session_id()?;
    let srv = ops::server_id_str(host);
    let root = host.panel_root(sid);
    pane.workspaces
        .keys()
        .find(|k| k.split_once('\0') == Some((srv, root)))
        .map(String::as_str)
}

/// Keeps `lru_order` and each workspace's [`WorkspaceActivity`] in sync with the active workspace.
/// Zero allocations and zero `host.terminal_mut()` writes when steady.
fn sync_workspace_activity(host: &mut dyn TerminalSurfaceHost, now: f64) {
    let (needs_lru, needs_activity, active_owned) = {
        let pane = host.terminal();
        if pane.workspaces.is_empty() {
            return;
        }
        let active_wk = active_workspace_key_ref(host);
        let needs_lru = active_wk.is_some_and(|ak| pane.lru_order.back().map(String::as_str) != Some(ak));
        let needs_activity = pane.workspaces.iter().any(|(wk, ws)| {
            let is_active = active_wk == Some(wk.as_str());
            is_active != matches!(ws.activity, WorkspaceActivity::Active)
        });
        if !needs_lru && !needs_activity {
            return;
        }
        (needs_lru, needs_activity, active_wk.map(str::to_owned))
    };

    let pane = host.terminal_mut();
    if needs_lru && let Some(ak) = active_owned.as_deref() {
        pane.touch_lru(ak);
    }
    if needs_activity {
        for (wk, ws) in &mut pane.workspaces {
            if active_owned.as_deref() == Some(wk.as_str()) {
                ws.activity.step(ActivityEvent::Activated);
            } else {
                ws.activity.step(ActivityEvent::HiddenAt { now });
            }
        }
    }
}

/// Verifies every safety invariant before detaching `tab` in background workspace `wk`:
/// - server-backed `TabBackend::PersistentPty` only (never local/stream/fixture shells)
/// - currently `TabSession::Attached` and `Mount::Live`, settled `SessionStatus::Connected`
/// - not visible in this window or active in another window's / narrow mode's `GRID_ROWS`
/// - not focused, no active drag/edge-scroll/selection/find/hover/preedit/rename/paste/osc8
fn is_tab_detachable(
    host: &dyn TerminalSurfaceHost,
    pane: &TerminalPane,
    wk: &str,
    tab: &TerminalTab,
    focus: Option<&(String, String)>,
) -> bool {
    if !matches!(tab.backend, TabBackend::PersistentPty)
        || !tab.session.is_attached()
        || !matches!(tab.mount, mount::Mount::Live { .. })
    {
        return false;
    }
    if tab.focused.get()
        || focus.is_some_and(|(fw, fid)| fw == wk && fid == &tab.id)
        || !matches!(tab.drag.get(), mount::TextDrag::Idle)
        || tab.edge_scroll.get().is_some()
        || tab.find.is_some()
        || tab.hover.get() != HoverLink::None
        || tab.preedit.is_some()
        || pane.renaming.is_renaming_tab(wk, &tab.id)
        || pane.pending_paste.as_ref().is_some_and(|p| p.ws == wk && p.tab == tab.id)
        || pane
            .pending_osc8
            .as_ref()
            .is_some_and(|p| wk.split_once('\0').map(|(_, s)| s) == Some(p.sid.as_str()))
    {
        return false;
    }
    let active_in_grid = |id: &str| {
        #[cfg(target_arch = "wasm32")] { crate::split_bridge::surface_is_tab_active_in_grid(id) }
        #[cfg(not(target_arch = "wasm32"))] { grid::is_tab_active_in_grid(id) }
    };
    if with_panel_key(&tab.id, |k| host.side_tab_visible(k)) || active_in_grid(&tab.id) {
        return false;
    }
    if tab.session.status() != SessionStatus::Connected || tab.session.generation() == 0 {
        return false;
    }
    !tab.session.has_selection()
}

/// Zero-allocation scan over `lru_order` (newest to oldest) for cold background `PersistentPty`
/// workspaces beyond [`MAX_MOUNTED_BG_WORKSPACES`].
fn scan_cold_workspaces(
    host: &dyn TerminalSurfaceHost,
    now: f64,
) -> (Option<ReadyDetach>, bool, Option<f64>) {
    let pane = host.terminal();
    let active_wk = active_workspace_key_ref(host);
    let mut mounted_bg = 0usize;
    let mut ready: Option<ReadyDetach> = None;
    let mut more_ready = false;
    let mut next_due: Option<f64> = None;
    let mut focus: Option<Option<(String, String)>> = None;

    for wk in pane.lru_order.iter().rev() {
        if active_wk == Some(wk.as_str()) {
            continue;
        }
        let Some(ws) = pane.workspaces.get(wk.as_str()) else { continue };
        let has_attached = ws.tabs.iter().any(|t| t.session.is_attached());
        if !has_attached {
            continue;
        }
        mounted_bg += 1;
        if mounted_bg <= MAX_MOUNTED_BG_WORKSPACES {
            continue;
        }
        if ws.call != calls::Call::Idle {
            continue;
        }
        let Some(since) = ws.activity.hidden_since() else { continue };
        let due = since + IDLE_DETACH_SECS;
        if now >= due {
            let focus_ref = focus.get_or_insert_with(|| side_ops::terminal_focus(host)).as_ref();
            let has_detachable = ws
                .tabs
                .iter()
                .any(|t| is_tab_detachable(host, pane, wk, t, focus_ref));
            if has_detachable {
                if ready.is_none() {
                    let needs_persist = persist::workspace_needs_save(host, wk);
                    ready = Some(ReadyDetach { ws_key: wk.clone(), needs_persist });
                } else {
                    more_ready = true;
                }
            }
        } else {
            let has_candidate = ws.tabs.iter().any(|t| {
                matches!(t.backend, TabBackend::PersistentPty)
                    && t.session.is_attached()
                    && matches!(t.mount, mount::Mount::Live { .. })
            });
            if has_candidate {
                next_due = Some(next_due.map_or(due, |prev| prev.min(due)));
            }
        }
    }
    (ready, more_ready, next_due)
}

/// Detaches all eligible `PersistentPty` tabs in `ws_key` via `Mount::step(MountEvent::IdleDetach)`.
fn detach_workspace(host: &mut dyn TerminalSurfaceHost, ws_key: &str) -> bool {
    let focus = side_ops::terminal_focus(host);
    let theme = host.terminal_theme(ops::terminal_dark(host));
    let tab_ids: Vec<String> = {
        let pane = host.terminal();
        if active_workspace_key_ref(host) == Some(ws_key) {
            return false;
        }
        let Some(ws) = pane.workspaces.get(ws_key) else { return false };
        if ws.call != calls::Call::Idle {
            return false;
        }
        ws.tabs
            .iter()
            .filter(|t| is_tab_detachable(host, pane, ws_key, t, focus.as_ref()))
            .map(|t| t.id.clone())
            .collect()
    };
    if tab_ids.is_empty() {
        return false;
    }
    let mut detached_any = false;
    let pane = host.terminal_mut();
    let Some(ws) = pane.workspaces.get_mut(ws_key) else { return false };
    for id in &tab_ids {
        let Some(tab) = ws.tabs.iter_mut().find(|t| &t.id == id) else { continue };
        if !matches!(tab.backend, TabBackend::PersistentPty) || !tab.session.is_attached() {
            continue;
        }
        for effect in tab.mount.step(mount::MountEvent::IdleDetach) {
            if matches!(effect, mount::MountEffect::Detach) && tab.session.detach(theme.clone()) {
                tab.fit.set(mount::Fit::Unmeasured);
                #[cfg(target_arch = "wasm32")]
                crate::split_bridge::surface_evict_tab_rows_if_hidden(&tab.id);
                #[cfg(not(target_arch = "wasm32"))]
                grid::evict_tab_rows_if_hidden(&tab.id);
                detached_any = true;
            }
        }
    }
    detached_any
}

/// Per-frame zero-allocation idle-detach poll. Returns `true` when at least one tab detached.
pub(crate) fn poll_idle_detach(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")] { crate::split_bridge::pty_poll_idle_detach(host, tx) }
    #[cfg(not(target_arch = "wasm32"))] { poll_idle_detach_impl(host, tx) }
}

pub(crate) fn poll_idle_detach_impl(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    let now = host.clock();
    sync_workspace_activity(host, now);

    let is_live = !host.is_story_stage() && host.live_server().is_some();
    let min_for_cold = MAX_MOUNTED_BG_WORKSPACES + usize::from(active_workspace_key_ref(host).is_some());
    if !is_live || host.terminal().workspaces.len() <= min_for_cold {
        if host.terminal().idle_detach != IdleDetach::Idle {
            drop(host.terminal_mut().idle_detach.step(IdleDetachEvent::Clear));
        }
        sync_wake(&host.terminal_untracked().dirty_flag, None, tx);
        return false;
    }

    // While waiting on an in-flight async save, skip intervening frames until `next_check`.
    if let IdleDetach::Flushing { next_check, deadline, .. } = &host.terminal().idle_detach
        && now < *next_check
        && now < *deadline
    {
        let due = to_tx_clock(now, (*next_check).min(*deadline), tx);
        sync_wake(&host.terminal_untracked().dirty_flag, due, tx);
        return false;
    }

    let (ready, more_ready, next_due) = scan_cold_workspaces(host, now);
    if ready.is_none() {
        match (&host.terminal().idle_detach, next_due) {
            (IdleDetach::Idle, None) => {
                sync_wake(&host.terminal_untracked().dirty_flag, None, tx);
                return false;
            }
            (IdleDetach::Waiting { due_at }, Some(next)) if *due_at == next => {
                let due = to_tx_clock(now, *due_at, tx);
                sync_wake(&host.terminal_untracked().dirty_flag, due, tx);
                return false;
            }
            _ => {}
        }
    }

    let effects = host
        .terminal_mut()
        .idle_detach
        .step(IdleDetachEvent::Tick { now, ready, more_ready, next_due });
    let mut changed = false;
    let mut wake_after = None;
    for effect in effects {
        match effect {
            IdleDetachEffect::QueueSave => persist::queue_terminal_save_impl(host),
            IdleDetachEffect::Detach { ws_key } => changed |= detach_workspace(host, &ws_key),
            IdleDetachEffect::Wake(after) => wake_after = Some(after),
        }
    }
    let raw_due = match (state_due(&host.terminal_untracked().idle_detach), wake_after) {
        (Some(d), _) if d.is_finite() && d > now => Some(d),
        (Some(_), Some(after)) => Some(now + after.as_secs_f64()),
        (Some(d), None) => Some(d),
        (None, _) => None,
    };
    sync_wake(&host.terminal_untracked().dirty_flag, raw_due.and_then(|d| to_tx_clock(now, d, tx)), tx);
    changed
}
