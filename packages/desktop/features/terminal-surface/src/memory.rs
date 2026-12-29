//! Terminal memory accounting ([`TerminalPane::estimated_bytes`]) and explicit hidden `GRID_ROWS`
//! rest/idle trimming ([`GridTrim`]).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use rune::machine::Effects;
use rune::time::Instant;
use rune::{Tx, WakeKey};

use crate::poll::SideVisCache;
use crate::{TerminalPane, TerminalSurfaceHost, TerminalTab, TerminalWorkspace, grid, ops, persist};

/// Grace period a hidden terminal tab retains its shaped `GRID_ROWS` before automatic eviction.
pub const HIDDEN_GRID_TRIM_DELAY: Duration = Duration::from_secs(10);

/// Allocates unique even [`WakeKey`]s in `0x0300_...` (disjoint from `poll/state.rs`'s
/// `0x0100_...`, `request_reads`'s `0x0200_...`, `0x646f_...`, `0xD1..=0xD3`, static ASCII keys,
/// and `cold_pack`'s odd `| 1` keys) so multi-window and Storybook instances sharing a Rune
/// runtime never overwrite or cancel each other's wakes regardless of `Tx` merge order.
static NEXT_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0300_5445_524D_0000);

#[inline]
fn alloc_wake_key() -> WakeKey {
    WakeKey::new(NEXT_WAKE_KEY.fetch_add(2, Ordering::Relaxed))
}

#[derive(Clone, Copy)]
struct ArmedInstant {
    trim_at: Instant,
    due: f64,
}

struct ArmedEntry<T> {
    dirty: Weak<AtomicBool>,
    key: WakeKey,
    value: T,
}

thread_local! {
    static GRID_TRIM_WAKES: RefCell<Vec<ArmedEntry<ArmedInstant>>> = const { RefCell::new(Vec::new()) };
}

fn prune_window_wakes<T>(entries: &mut Vec<ArmedEntry<T>>) {
    entries.retain(|e| e.dirty.strong_count() > 0);
    if entries.capacity() > 16 && entries.len() <= 4 {
        entries.shrink_to(8);
    }
}

fn take_window_wake<T>(entries: &mut Vec<ArmedEntry<T>>, dirty: &Arc<AtomicBool>) -> Option<WakeKey> {
    if entries.is_empty() {
        return None;
    }
    prune_window_wakes(entries);
    let ptr = Arc::as_ptr(dirty);
    let pos = entries.iter().position(|e| std::ptr::eq(e.dirty.as_ptr(), ptr))?;
    Some(entries.swap_remove(pos).key)
}

/// Per-instance armed deadline tracker keyed by [`TerminalPane::dirty_flag`] (`Weak` keeps it
/// leak-free and ABA-safe across closed instances without adding fields to `TerminalPane`).
pub(crate) struct WindowWakes(RefCell<Vec<ArmedEntry<f64>>>);

impl WindowWakes {
    pub(crate) const fn new() -> Self {
        Self(RefCell::new(Vec::new()))
    }

    /// Reconciles `dirty`'s armed wake on `tx`. `_tag` is accepted for caller clarity; each newly
    /// armed entry receives its own even [`WakeKey`] from `NEXT_WAKE_KEY` so separate instances
    /// sharing a runtime (such as Storybook stages) never share a timer key.
    pub(crate) fn sync(&self, dirty: &Arc<AtomicBool>, _tag: WakeKey, due: Option<f64>, tx: &mut Tx) {
        let clock = tx.clock();
        let Some(at) = due.filter(|d| clock.is_finite() && d.is_finite()) else {
            let key = take_window_wake(&mut self.0.borrow_mut(), dirty);
            if let Some(key) = key {
                tx.cancel_wake(key);
            }
            return;
        };
        let arm_key = {
            let mut entries = self.0.borrow_mut();
            prune_window_wakes(&mut entries);
            let ptr = Arc::as_ptr(dirty);
            if let Some(entry) = entries.iter_mut().find(|e| std::ptr::eq(e.dirty.as_ptr(), ptr)) {
                if entry.value > clock && entry.value.to_bits() == at.to_bits() {
                    None
                } else {
                    entry.value = at;
                    Some(entry.key)
                }
            } else {
                let key = alloc_wake_key();
                entries.push(ArmedEntry { dirty: Arc::downgrade(dirty), key, value: at });
                Some(key)
            }
        };
        if let Some(key) = arm_key {
            tx.wake_at_key(key, at);
        }
    }
}

fn disarm_grid_trim_wake(dirty: &Arc<AtomicBool>, tx: &mut Tx) {
    let key = GRID_TRIM_WAKES.with(|cell| take_window_wake(&mut cell.borrow_mut(), dirty));
    if let Some(key) = key {
        tx.cancel_wake(key);
    }
}

fn sync_grid_trim_wake(dirty: &Arc<AtomicBool>, trim_at: Option<Instant>, now: Instant, tx: &mut Tx) {
    let Some(trim_at) = trim_at else {
        disarm_grid_trim_wake(dirty, tx);
        return;
    };
    let clock = tx.clock();
    let delay = trim_at.saturating_duration_since(now).as_secs_f64();
    let at = clock + delay;
    if !clock.is_finite() || !delay.is_finite() || !at.is_finite() {
        disarm_grid_trim_wake(dirty, tx);
        return;
    }
    let arm_key = GRID_TRIM_WAKES.with(|cell| {
        let mut entries = cell.borrow_mut();
        prune_window_wakes(&mut entries);
        let ptr = Arc::as_ptr(dirty);
        if let Some(entry) = entries.iter_mut().find(|e| std::ptr::eq(e.dirty.as_ptr(), ptr)) {
            if entry.value.trim_at == trim_at && entry.value.due > clock {
                None
            } else {
                entry.value = ArmedInstant { trim_at, due: at };
                Some(entry.key)
            }
        } else {
            let key = alloc_wake_key();
            entries.push(ArmedEntry {
                dirty: Arc::downgrade(dirty),
                key,
                value: ArmedInstant { trim_at, due: at },
            });
            Some(key)
        }
    });
    if let Some(key) = arm_key {
        tx.wake_at_key(key, at);
    }
}

/// Explicit rest/idle eviction machine for hidden `GRID_ROWS` caches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GridTrim {
    /// No hidden tabs in this window hold cached `GRID_ROWS`.
    #[default]
    Clean,
    /// At least one hidden tab holds cached `GRID_ROWS`; scheduled to wake and evict at `trim_at`.
    Waiting { trim_at: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridTrimEvent {
    /// Evaluated on poll with whether any hidden tab's grace window expired and the earliest
    /// expiry instant among remaining hidden tabs.
    Tick { has_expired: bool, next_future: Option<Instant>, now: Instant },
    /// Explicit rest/clear hook flushed hidden caches directly.
    Cleared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridTrimEffect {
    /// Evict hidden tabs owned by this window whose grace deadline has elapsed.
    TrimExpired,
    /// Schedule a one-shot wake so eviction still runs when the window goes idle.
    Wake(Duration),
}

impl GridTrim {
    pub fn step(&mut self, event: GridTrimEvent) -> Effects<GridTrimEffect> {
        match (*self, event) {
            (_, GridTrimEvent::Cleared)
            | (_, GridTrimEvent::Tick { has_expired: false, next_future: None, .. }) => {
                *self = Self::Clean;
                Effects::none()
            }
            (prev, GridTrimEvent::Tick { has_expired: false, next_future: Some(at), now }) => {
                *self = Self::Waiting { trim_at: at };
                if prev == (Self::Waiting { trim_at: at }) {
                    Effects::none()
                } else {
                    Effects::one(GridTrimEffect::Wake(at.saturating_duration_since(now)))
                }
            }
            (_, GridTrimEvent::Tick { has_expired: true, next_future: None, .. }) => {
                *self = Self::Clean;
                Effects::one(GridTrimEffect::TrimExpired)
            }
            (_, GridTrimEvent::Tick { has_expired: true, next_future: Some(at), now }) => {
                *self = Self::Waiting { trim_at: at };
                Effects::two(GridTrimEffect::TrimExpired, GridTrimEffect::Wake(at.saturating_duration_since(now)))
            }
        }
    }
}

/// Zero-allocation lookup of the host window's active terminal workspace.
fn active_workspace(host: &dyn TerminalSurfaceHost) -> Option<&TerminalWorkspace> {
    let pane = host.terminal_untracked();
    if host.is_story_stage() {
        return pane.workspaces.get(host.story_workspace_key());
    }
    let sid = host.active_session_id()?;
    let srv = ops::server_id_str(host);
    let root = host.panel_root(sid);
    pane.workspaces
        .iter()
        .find(|(k, _)| k.split_once('\0') == Some((srv, root)))
        .map(|(_, ws)| ws)
}

#[inline]
fn active_tab_id(ws: &TerminalWorkspace) -> Option<&str> {
    ws.active.as_deref().or_else(|| ws.tabs.first().map(|t| t.id.as_str()))
}

fn is_tab_visible(
    host: &dyn TerminalSurfaceHost,
    active_ws: Option<&TerminalWorkspace>,
    vis: &SideVisCache,
    story: bool,
    tab_id: &str,
    pkey: &str,
) -> bool {
    let Some(ws) = active_ws else { return false };
    if story {
        return active_tab_id(ws) == Some(tab_id);
    }
    ws.tabs.iter().any(|t| t.id == tab_id)
        && vis.peek(tab_id).unwrap_or_else(|| host.side_tab_visible(pkey))
}

/// Zero-allocation per-frame check that evicts hidden tabs' `GRID_ROWS` caches after
/// [`HIDDEN_GRID_TRIM_DELAY`] while keeping active visible tabs (including narrow-mode and
/// multi-window visible tabs) 100% warm. Schedules a one-shot wake so idle windows still trim.
pub(crate) fn poll_hidden_grid_trim(
    host: &mut dyn TerminalSurfaceHost,
    tx: &mut Tx,
    vis: &mut SideVisCache,
) {
    if !grid::has_cached_rows() {
        if host.terminal_untracked().grid_trim != GridTrim::Clean {
            drop(host.terminal_mut().grid_trim.step(GridTrimEvent::Cleared));
        }
        disarm_grid_trim_wake(&host.terminal_untracked().dirty_flag, tx);
        return;
    }
    let story = host.is_story_stage();
    // Fast path: when `GridTrim::Clean` and `GRID_ROWS` holds only a single wide/story-visible tab
    // of the active workspace, `scan_hidden_rows` would only refresh `TabVis::Shown { narrow: false }`
    // (whose timestamp is never read) and stay `Clean`. Skip `Instant::now()` and `pane_owns_tab`.
    if host.terminal_untracked().grid_trim == GridTrim::Clean
        && let Some(ws) = active_workspace(host)
    {
        let active_id = active_tab_id(ws);
        if story {
            if active_id.is_some_and(grid::only_cached_tab_is_shown) {
                disarm_grid_trim_wake(&host.terminal_untracked().dirty_flag, tx);
                return;
            }
        } else {
            let matches_focus = vis.focus_id().is_some_and(|fid| {
                ws.tabs.iter().any(|t| t.id == fid) && grid::only_cached_tab_is_shown(fid)
            });
            if matches_focus {
                disarm_grid_trim_wake(&host.terminal_untracked().dirty_flag, tx);
                return;
            }
            let same_as_focus = active_id.is_some() && active_id == vis.focus_id();
            if !same_as_focus
                && let Some(id) = active_id
                && grid::only_cached_tab_is_shown(id)
                && ws.tabs.iter().any(|t| t.id == id)
                && vis.is_visible(host, id)
            {
                disarm_grid_trim_wake(&host.terminal_untracked().dirty_flag, tx);
                return;
            }
        }
    }
    let now = Instant::now();
    let (has_expired, next_future) = {
        let active_ws = active_workspace(host);
        grid::scan_hidden_rows(
            host.terminal_untracked(),
            |tab_id, pkey| is_tab_visible(host, active_ws, vis, story, tab_id, pkey),
            now,
            HIDDEN_GRID_TRIM_DELAY,
        )
    };
    let cur = host.terminal_untracked().grid_trim;
    if !has_expired {
        match (cur, next_future) {
            (GridTrim::Clean, None) => {
                disarm_grid_trim_wake(&host.terminal_untracked().dirty_flag, tx);
                return;
            }
            (GridTrim::Waiting { trim_at }, Some(at)) if trim_at == at => {
                sync_grid_trim_wake(&host.terminal_untracked().dirty_flag, Some(trim_at), now, tx);
                return;
            }
            _ => {}
        }
    }
    let effects = host.terminal_mut().grid_trim.step(GridTrimEvent::Tick { has_expired, next_future, now });
    for effect in effects {
        match effect {
            GridTrimEffect::TrimExpired => {
                let _ = grid::evict_expired_rows(host.terminal_untracked(), now, HIDDEN_GRID_TRIM_DELAY);
            }
            GridTrimEffect::Wake(_) => {}
        }
    }
    let next_at = match host.terminal_untracked().grid_trim {
        GridTrim::Clean => None,
        GridTrim::Waiting { trim_at } => Some(trim_at),
    };
    sync_grid_trim_wake(&host.terminal_untracked().dirty_flag, next_at, now, tx);
}

impl TerminalPane {
    /// Approximate total heap bytes retained across live terminal sessions, unhydrated `stored`
    /// workspace metadata, `persist::CACHE`, and thread-local `GRID_ROWS` caches.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .workspaces
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, TerminalWorkspace)>() + 8);
        for (wk, ws) in &self.workspaces {
            total = total
                .saturating_add(wk.capacity())
                .saturating_add(ws.directory.capacity())
                .saturating_add(ws.active.as_ref().map_or(0, String::capacity))
                .saturating_add(ws.failure.as_ref().map_or(0, String::capacity))
                .saturating_add(ws.tabs.capacity().saturating_mul(std::mem::size_of::<TerminalTab>()));
            for tab in &ws.tabs {
                total = total
                    .saturating_add(tab.id.capacity())
                    .saturating_add(tab.title.capacity())
                    .saturating_add(tab.cwd.capacity())
                    .saturating_add(tab.preedit.as_ref().map_or(0, |p| p.text.capacity()))
                    .saturating_add(tab.find.as_ref().map_or(0, |f| f.text.capacity()))
                    .saturating_add(tab.session.estimated_bytes());
            }
        }

        total = total.saturating_add(
            self.stored
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, persist::StoredWorkspace)>() + 8),
        );
        for (wk, sw) in &self.stored {
            total = total
                .saturating_add(wk.capacity())
                .saturating_add(sw.estimated_bytes());
        }

        total = total.saturating_add(self.lru_order.capacity().saturating_mul(std::mem::size_of::<String>()));
        for k in &self.lru_order {
            total = total.saturating_add(k.capacity());
        }

        if let Ok(shells) = self.server_shells.try_borrow() {
            total = total.saturating_add(
                shells
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, Option<String>)>() + 8),
            );
            for (k, v) in shells.iter() {
                total = total
                    .saturating_add(k.capacity())
                    .saturating_add(v.as_ref().map_or(0, String::capacity));
            }
        }

        total
            .saturating_add(self.idle_detach.estimated_bytes())
            .saturating_add(persist::cache_estimated_bytes())
            .saturating_add(grid::grid_rows_estimated_bytes())
    }
}
