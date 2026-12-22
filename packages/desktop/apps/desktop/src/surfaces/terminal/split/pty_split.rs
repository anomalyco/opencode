//! Lazy WebAssembly code-splitting boundary (`#[rune::split("terminal_pty")]`) for background PTY
//! lifecycle, workspace persistence/hydration (`calls`, `persist`, `idle_detach`, `side_ops` event
//! dispatch), and headless plugin queries (`list`, `title`, `running`, `version`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)` so background SSE PTY
//! events, restored-tab hydration, and headless plugin operations never download the Ghostty
//! surface UI (`retained`, `links`, `poll/state`, `grid/*`, `narrow`, `paste`/`osc8`) hosted in
//! `terminal_surface.wasm`. Per-window state lives inside [`TERMINAL_SURFACE_SPLIT`] (`0` new `App`
//! fields, `0` extra `StateSlots` registrations, `0` new `WakeKey` constants).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use opencode_feature_terminal_surface::{self as feat, TerminalSurfaceHost, calls, persist};
use opencode_kit::persistent_pty::PersistentPtyInfo;
use opencode_kit::servers::ServerKey;
use rune::lazy::{LazyError, LazyState};
use rune::split::{SplitError, SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Tx, Waker};
use serde_json::Value;

use super::super::TERMINAL;
use super::vtable::{TerminalSurfaceModule, headless_from_pty};
use super::{PERSIST_FLUSH, TERMINAL_SURFACE_SPLIT};
use crate::App;
use crate::surfaces::split::{ActionOrigin, LoadPhase, push_bounded, slot_failed_stale, wake_app};

/// `Copy` vtable of plain function pointers returned across `#[rune::split("terminal_pty")]`.
#[derive(Clone, Copy)]
pub(super) struct TerminalPtyModule {
    init_state: fn(&mut App),
    pub(super) poll_background: fn(&mut App, &mut Tx) -> bool,
    invalidate_server_shell: fn(&App, Option<&str>),
    pub(super) close_terminal_tab: fn(&mut App, &str, &str, &mut Tx),
    pub(super) close_session_terminal_tab: fn(&mut App, &str, &str, &mut Tx),
    write_session_terminal: fn(&App, &str, &str, Vec<u8>),
    adopt_terminal: fn(&mut App, &str, PersistentPtyInfo),
    terminal_waker: fn(&App) -> Waker,
    apply_pty_event: fn(&mut App, &str, &Value) -> bool,
    load_persisted_terminals: fn(&mut App, &str),
    queue_terminal_save: fn(&mut App),
    ensure_terminal_workspace_hydrated: fn(&mut App, &str) -> bool,
    ensure_workspace_ready: fn(&mut App, &str),
    new_terminal_in: fn(&mut App, &str) -> Option<String>,
    pub(super) is_quiet: fn(&App) -> bool,
    pub(super) is_dirty: fn(&App) -> bool,
    bump_connections: fn(&mut App, u32),
    headless_surface: TerminalSurfaceModule,
}

enum PendingPtyAction {
    ApplyEvent { origin: ActionOrigin, ty: String, data: Value, pty_id: Option<String> },
    Adopt { origin: ActionOrigin, sid: String, info: PersistentPtyInfo },
    EnsureWorkspaceReady { origin: ActionOrigin, ws_key: String },
    EnsureHydrated { origin: ActionOrigin, ws_key: String },
    CloseSessionTab { origin: ActionOrigin, sid: String, id: String },
    CloseTab { origin: ActionOrigin, ws_key: String, id: String },
}

impl PendingPtyAction {
    fn origin(&self) -> &ActionOrigin {
        match self {
            Self::ApplyEvent { origin, .. }
            | Self::Adopt { origin, .. }
            | Self::EnsureWorkspaceReady { origin, .. }
            | Self::EnsureHydrated { origin, .. }
            | Self::CloseSessionTab { origin, .. }
            | Self::CloseTab { origin, .. } => origin,
        }
    }

    fn still_valid(&self, s: &App) -> bool {
        match self {
            Self::Adopt { origin, sid, .. } | Self::CloseSessionTab { origin, sid, .. } => {
                origin.matches_target_session(s, sid)
            }
            Self::ApplyEvent { origin, .. }
            | Self::EnsureWorkspaceReady { origin, .. }
            | Self::EnsureHydrated { origin, .. }
            | Self::CloseTab { origin, .. } => origin.matches_server(s),
        }
    }
}

mod loader {
    use super::{TerminalPtyModule, build_module};

    #[rune::split("terminal_pty")]
    pub(super) async fn load_terminal_pty_module() -> TerminalPtyModule {
        build_module()
    }
}

/// Per-window loader slot and FIFO pending PTY queue stored inside [`TERMINAL_SURFACE_SPLIT`].
pub(super) struct PtySplit {
    slot: SplitSlot<TerminalPtyModule>,
    pending: VecDeque<PendingPtyAction>,
    pending_persisted_server: Option<String>,
    pending_connections: u32,
    phase: LoadPhase,
}

impl Default for PtySplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_terminal_pty_module),
            pending: VecDeque::new(),
            pending_persisted_server: None,
            pending_connections: 0,
            phase: LoadPhase::Idle,
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; detach the slot waker on drop.
impl Drop for PtySplit {
    fn drop(&mut self) {
        self.slot.clear_waker();
    }
}

impl PtySplit {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        self.slot.set_waker(waker);
    }

    #[inline]
    pub(super) fn is_initialized(&self) -> bool {
        self.phase == LoadPhase::Initialized
    }

    #[inline]
    pub(super) fn needs_poll(&self) -> bool {
        self.slot.is_loading() || self.slot.is_waiting_retry() || self.phase.is_requested()
    }

    #[inline]
    pub(super) fn failed_stale(&self) -> Option<bool> {
        match self.phase {
            LoadPhase::Failed { stale } => Some(stale),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn failed_error(&self) -> Option<&LazyError<SplitError>> {
        match (self.phase, self.slot.state()) {
            (LoadPhase::Failed { .. }, LazyState::Failed(err)) => Some(err),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn is_settled(&self) -> bool {
        match self.phase {
            LoadPhase::Initialized | LoadPhase::Failed { .. } => true,
            LoadPhase::Idle => self.slot.value().is_some() || self.slot.is_failed(),
            LoadPhase::Requested { retry } => {
                self.slot.value().is_some() || (!retry && self.slot.is_failed())
            }
        }
    }

    fn clear_requested_if_idle(&mut self, surface_requested: bool) {
        if self.phase.is_requested()
            && self.pending.is_empty()
            && self.pending_persisted_server.is_none()
            && !surface_requested
            && !self.slot.is_loading()
            && !self.slot.is_waiting_retry()
        {
            self.phase = LoadPhase::Idle;
        }
    }
}

#[inline]
pub(super) fn ready_module(s: &App) -> Option<TerminalPtyModule> {
    let st = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT)?;
    (st.pty.phase == LoadPhase::Initialized).then(|| st.pty.slot.value().copied()).flatten()
}

#[inline]
pub(super) fn ready_headless_surface(s: &App) -> Option<TerminalSurfaceModule> {
    match ready_module(s) {
        Some(p) => Some(p.headless_surface),
        None => None,
    }
}

fn capture_origin(s: &App, target_sid: Option<&str>) -> ActionOrigin {
    let _paused = Paused::new();
    ActionOrigin::capture_for_session(s, target_sid)
}

fn is_recognized_pty_event(ty: &str) -> bool {
    matches!(
        ty,
        "persistent-pty.added"
            | "persistent-pty.removed"
            | "persistent-pty.updated"
            | "pty.exited"
            | "pty.updated"
    )
}

fn extract_event_pty_id(ty: &str, data: &Value) -> Option<String> {
    let id = match ty {
        "persistent-pty.added" | "persistent-pty.updated" => {
            let term = if data["terminal"].is_object() { &data["terminal"] } else { &data["properties"]["terminal"] };
            term["id"].as_str()
        }
        "persistent-pty.removed" => data["ptyID"].as_str().or_else(|| data["properties"]["ptyID"].as_str()),
        "pty.exited" => data["id"].as_str().or_else(|| data["properties"]["id"].as_str()),
        "pty.updated" => {
            let info = if data["info"].is_object() { &data["info"] } else { &data["properties"]["info"] };
            info["id"].as_str()
        }
        _ => None,
    };
    id.filter(|s| !s.is_empty()).map(str::to_owned)
}

pub(super) fn request_load(s: &mut App, action: Option<PendingPtyAction>, allow_retry: bool, mut tx: Option<&mut Tx>) {
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT);
        let pty = &mut st.pty;
        match pty.phase {
            LoadPhase::Failed { stale: true } => return,
            LoadPhase::Failed { stale: false } if !allow_retry => return,
            LoadPhase::Initialized => return,
            LoadPhase::Idle | LoadPhase::Requested { .. } | LoadPhase::Failed { stale: false } => {}
        }
        if let Some(act) = action {
            drop(push_bounded(&mut pty.pending, act));
        }
        let mut changed = false;
        match pty.phase {
            LoadPhase::Idle => {
                pty.phase = LoadPhase::Requested { retry: false };
                changed = true;
            }
            LoadPhase::Failed { stale: false } if allow_retry => {
                pty.phase = LoadPhase::Requested { retry: true };
                changed = true;
            }
            _ => {}
        }
        if let (LoadPhase::Requested { retry }, Some(tx)) = (pty.phase, tx.as_deref_mut()) {
            if pty.slot.is_idle() {
                pty.phase = LoadPhase::Requested { retry: false };
                changed |= pty.slot.load(tx);
            } else if retry && pty.slot.is_failed() {
                pty.phase = LoadPhase::Requested { retry: false };
                changed |= pty.slot.retry(tx);
            }
        }
        changed
    };
    if changed {
        s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT);
    }
    let settled = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT)
        .is_some_and(|st| st.pty.is_settled());
    if settled {
        match tx {
            Some(tx) => { let _polled = poll(s, tx); }
            None => { let _polled = poll(s, &mut Tx::default()); }
        }
    } else if changed {
        wake_app(s);
    }
}

fn has_restored_terminal_tabs(s: &App, server_base: Option<&str>) -> bool {
    let in_side = s.kernel.slots.try_untracked(&crate::panels::SIDE).is_some_and(|side| {
        side.sessions.values().any(|st| st.tab_state.tabs.all.iter().any(|k| k.starts_with("terminal:")))
    });
    if in_side { return true; }
    let Some(base) = server_base.filter(|b| !b.is_empty()) else { return false };
    crate::storage::items(persist::NAMESPACE).is_some_and(|rows| {
        rows.iter().any(|(k, _)| persist::split_workspace_row_key(k).is_some_and(|(owner, _)| owner == base))
    })
}

pub(crate) fn maybe_wake_for_restored_tabs(s: &mut App) {
    if ready_module(s).is_some() { return; }
    let base = match s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT) {
        Some(st) if st.pty.pending_persisted_server.is_some() => st.pty.pending_persisted_server.clone(),
        _ => s.live_server_ref().map(|srv| srv.base.clone()),
    };
    if has_restored_terminal_tabs(s, base.as_deref()) {
        request_load(s, None, false, None);
    }
}

pub(crate) fn load_persisted(s: &mut App, server_base: &str) {
    if let Some(p) = ready_module(s) {
        (p.load_persisted_terminals)(s, server_base);
        return;
    }
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT);
        if !matches!(st.pty.phase, LoadPhase::Failed { stale: true }) {
            st.pty.pending_persisted_server = Some(server_base.to_owned());
        }
    }
    if has_restored_terminal_tabs(s, Some(server_base)) {
        request_load(s, None, false, None);
    }
}

pub(crate) fn note_server_connected(s: &mut App) {
    if let Some(p) = ready_module(s) {
        (p.bump_connections)(s, 1);
        return;
    }
    let pty = &mut s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT).pty;
    pty.pending_connections = pty.pending_connections.saturating_add(1);
}

pub(crate) fn invalidate_server_shell(s: &App, base: Option<&str>) {
    if let Some(p) = ready_module(s) { (p.invalidate_server_shell)(s, base); }
}

pub(crate) fn terminal_waker(s: &App) -> Waker {
    if let Some(p) = ready_module(s) { return (p.terminal_waker)(s); }
    match rune::Tracked::untracked(&s.waker).clone() {
        Some(w) => w,
        None => Arc::new(|| {}),
    }
}

/// Starts a terminal synchronously on native; unsupported in the browser.
pub(crate) fn start_terminal(
    _s: &App, _sid: &str, _title: Option<String>, _cwd: Option<String>, _command: Option<String>, _args: Vec<String>,
) -> Result<PersistentPtyInfo, String> {
    Err("Terminal.Create is unsupported in the browser; use Terminal.OpenAsync or Terminal.New".to_owned())
}

pub(crate) fn write_session(s: &App, sid: &str, id: &str, bytes: Vec<u8>) {
    if let Some(p) = ready_module(s) { (p.write_session_terminal)(s, sid, id, bytes); }
}

pub(crate) fn queue_save(s: &mut App) {
    if let Some(p) = ready_module(s) { (p.queue_terminal_save)(s); }
}

pub(crate) fn apply_pty_event(s: &mut App, ty: &str, data: &Value) -> bool {
    if let Some(p) = ready_module(s) {
        return (p.apply_pty_event)(s, ty, data);
    }
    if !is_recognized_pty_event(ty) {
        return false;
    }
    let origin = capture_origin(s, None);
    let pty_id = extract_event_pty_id(ty, data);
    request_load(
        s,
        Some(PendingPtyAction::ApplyEvent { origin, ty: ty.to_owned(), data: data.clone(), pty_id }),
        false,
        None,
    );
    false
}

pub(crate) fn adopt(s: &mut App, sid: &str, info: PersistentPtyInfo) {
    if let Some(p) = ready_module(s) {
        (p.adopt_terminal)(s, sid, info);
        return;
    }
    let origin = capture_origin(s, Some(sid));
    request_load(s, Some(PendingPtyAction::Adopt { origin, sid: sid.to_owned(), info }), false, None);
}

pub(crate) fn ensure_workspace_ready(s: &mut App, ws_key: &str) {
    if let Some(p) = ready_module(s) {
        (p.ensure_workspace_ready)(s, ws_key);
        return;
    }
    let origin = capture_origin(s, None);
    request_load(s, Some(PendingPtyAction::EnsureWorkspaceReady { origin, ws_key: ws_key.to_owned() }), false, None);
}

pub(crate) fn ensure_hydrated(s: &mut App, ws_key: &str) -> bool {
    if let Some(p) = ready_module(s) {
        return (p.ensure_terminal_workspace_hydrated)(s, ws_key);
    }
    let origin = capture_origin(s, None);
    request_load(s, Some(PendingPtyAction::EnsureHydrated { origin, ws_key: ws_key.to_owned() }), false, None);
    false
}

pub(crate) fn new_in(s: &mut App, ws_key: &str) -> Option<String> {
    if let Some(p) = ready_module(s) {
        return (p.new_terminal_in)(s, ws_key);
    }
    request_load(s, None, false, None);
    match ready_module(s) {
        Some(p) => (p.new_terminal_in)(s, ws_key),
        None => None,
    }
}

pub(super) fn cancel_for_server(s: &mut App, key: &ServerKey, surface_requested: bool) {
    let live_base = s.live_server_ref().map(|srv| srv.base.clone());
    let changed = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&TERMINAL_SURFACE_SPLIT) else { return };
        let before = st.pty.pending.len();
        st.pty.pending.retain(|a| !a.origin().belongs_to_server(key));
        let mut dropped = st.pty.pending.len() != before;
        if st.pty.pending_persisted_server.as_deref().is_some_and(|b| live_base.as_deref() != Some(b)) {
            st.pty.pending_persisted_server = None;
            dropped = true;
        }
        if dropped {
            st.pty.clear_requested_if_idle(surface_requested);
        }
        dropped
    };
    if changed {
        s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT);
    }
}

pub(super) fn prune_dead(s: &mut App, surface_requested: bool) {
    let changed = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&TERMINAL_SURFACE_SPLIT) else { return };
        let before = st.pty.pending.len();
        st.pty.pending.retain(|a| a.origin().token_alive());
        let dropped = st.pty.pending.len() != before;
        if dropped {
            st.pty.clear_requested_if_idle(surface_requested);
        }
        dropped
    };
    if changed {
        s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT);
    }
}

pub(super) fn on_tab_closing(s: &mut App, sid: &str, id: &str, origin: ActionOrigin, surface_requested: bool) {
    if ready_module(s).is_some() { return; }
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&TERMINAL_SURFACE_SPLIT) else { return };
    st.pty.pending.retain(|a| match a {
        PendingPtyAction::Adopt { sid: a_sid, info, .. } => !(a_sid == sid && info.id == id),
        PendingPtyAction::ApplyEvent { pty_id: Some(pid), .. } => pid != id,
        _ => true,
    });
    let should_queue = st.pty.phase.is_requested() || st.pty.pending_persisted_server.is_some() || surface_requested;
    let dup = st.pty.pending.iter().any(|a| {
        matches!(a, PendingPtyAction::CloseSessionTab { sid: s0, id: i0, .. } if s0 == sid && i0 == id)
    });
    if should_queue && !dup {
        drop(push_bounded(
            &mut st.pty.pending,
            PendingPtyAction::CloseSessionTab { origin, sid: sid.to_owned(), id: id.to_owned() },
        ));
    }
}

pub(super) fn queue_close_tab(s: &mut App, wk: &str, id: &str, surface_requested: bool) {
    if ready_module(s).is_some() { return; }
    let should = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT).is_some_and(|st| {
        st.pty.phase.is_requested() || st.pty.pending_persisted_server.is_some() || surface_requested
    });
    let origin = should.then(|| capture_origin(s, None));
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&TERMINAL_SURFACE_SPLIT) else { return };
    st.pty.pending.retain(|a| !matches!(a, PendingPtyAction::ApplyEvent { pty_id: Some(pid), .. } if pid == id));
    let dup = st.pty.pending.iter().any(|a| {
        matches!(a, PendingPtyAction::CloseTab { ws_key: w0, id: i0, .. } if w0 == wk && i0 == id)
    });
    if let Some(origin) = origin && !dup {
        drop(push_bounded(
            &mut st.pty.pending,
            PendingPtyAction::CloseTab { origin, ws_key: wk.to_owned(), id: id.to_owned() },
        ));
    }
}

/// Polls the `terminal_pty` split loader, initializes `TERMINAL` and hooks, and replays FIFO actions.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    enum Outcome {
        Pending,
        Failed,
        Ready {
            became_ready: bool,
            module: TerminalPtyModule,
            persisted: Option<String>,
            conns: u32,
            actions: Vec<PendingPtyAction>,
        },
    }
    let (changed, outcome) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&TERMINAL_SURFACE_SPLIT) else { return false };
        let pty = &mut st.pty;
        if pty.phase == LoadPhase::Initialized && pty.pending.is_empty() && pty.pending_persisted_server.is_none() && pty.pending_connections == 0 {
            return false;
        }
        let mut changed = false;
        if let LoadPhase::Requested { retry } = pty.phase {
            if pty.slot.is_idle() {
                pty.phase = LoadPhase::Requested { retry: false };
                changed |= pty.slot.load(tx);
            } else if retry && pty.slot.is_failed() {
                pty.phase = LoadPhase::Requested { retry: false };
                changed |= pty.slot.retry(tx);
            }
        }
        changed |= pty.slot.poll(tx);
        if let Some(module) = pty.slot.value().copied() {
            let became_ready = pty.phase != LoadPhase::Initialized;
            if became_ready {
                pty.phase = LoadPhase::Initialized;
            }
            let persisted = pty.pending_persisted_server.take();
            let conns = std::mem::take(&mut pty.pending_connections);
            let actions = pty.pending.drain(..).collect();
            (changed || became_ready, Outcome::Ready { became_ready, module, persisted, conns, actions })
        } else if let Some(stale) = slot_failed_stale(&pty.slot) {
            let newly_failed = pty.phase != LoadPhase::Failed { stale } || !pty.pending.is_empty();
            if !newly_failed {
                (changed, Outcome::Pending)
            } else {
                pty.phase = LoadPhase::Failed { stale };
                pty.pending.clear();
                if stale {
                    pty.pending_persisted_server = None;
                }
                (true, Outcome::Failed)
            }
        } else {
            pty.pending.retain(|a| a.origin().token_alive());
            (changed, Outcome::Pending)
        }
    };
    if changed {
        s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT);
    }
    match outcome {
        Outcome::Pending => changed,
        Outcome::Failed => {
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            true
        }
        Outcome::Ready { became_ready, module: m, persisted, conns, actions } => {
            if became_ready {
                (m.init_state)(s);
            }
            if conns > 0 {
                (m.bump_connections)(s, conns);
            }
            if let Some(base) = persisted && s.live_server_ref().is_some_and(|srv| srv.base == base) {
                (m.load_persisted_terminals)(s, &base);
            }
            let mut applied = false;
            for action in actions {
                if !action.still_valid(s) { continue; }
                match action {
                    PendingPtyAction::ApplyEvent { ty, data, .. } => {
                        applied |= (m.apply_pty_event)(s, &ty, &data);
                    }
                    PendingPtyAction::Adopt { sid, info, .. } => {
                        (m.adopt_terminal)(s, &sid, info);
                        applied = true;
                    }
                    PendingPtyAction::EnsureWorkspaceReady { ws_key, .. } => {
                        (m.ensure_workspace_ready)(s, &ws_key);
                        applied = true;
                    }
                    PendingPtyAction::EnsureHydrated { ws_key, .. } => {
                        applied |= (m.ensure_terminal_workspace_hydrated)(s, &ws_key);
                    }
                    PendingPtyAction::CloseSessionTab { sid, id, .. } => {
                        (m.close_session_terminal_tab)(s, &sid, &id, tx);
                        applied = true;
                    }
                    PendingPtyAction::CloseTab { ws_key, id, .. } => {
                        (m.close_terminal_tab)(s, &ws_key, &id, tx);
                        applied = true;
                    }
                }
            }
            if became_ready || applied {
                crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            }
            if applied {
                tx.instant();
            }
            changed || became_ready || applied
        }
    }
}

#[inline(never)]
fn build_module() -> TerminalPtyModule {
    let _ = PERSIST_FLUSH.set(persist::flush);
    feat::split_bridge::install_pty_hooks();
    TerminalPtyModule {
        init_state: init_state_impl,
        poll_background: poll_background_impl,
        invalidate_server_shell: |s, base| calls::invalidate_server_shell(s, base),
        close_terminal_tab: close_tab_impl,
        close_session_terminal_tab: close_session_tab_impl,
        write_session_terminal: write_session_impl,
        adopt_terminal: |s, sid, info| feat::adopt_terminal(s, sid, info),
        terminal_waker: |s| feat::terminal_waker(s),
        apply_pty_event: |s, ty, data| feat::apply_pty_event(s, ty, data),
        load_persisted_terminals: |s, base| feat::load_persisted_terminals(s, base),
        queue_terminal_save: |s| feat::queue_terminal_save(s),
        ensure_terminal_workspace_hydrated: |s, wk| feat::ensure_terminal_workspace_hydrated(s, wk),
        ensure_workspace_ready: |s, wk| feat::ensure_workspace_ready(s, wk, calls::After::Nothing),
        new_terminal_in: |s, wk| feat::new_terminal_in(s, wk, calls::After::Nothing),
        is_quiet: is_quiet_impl,
        is_dirty: is_dirty_impl,
        bump_connections: |s, d| if let Some(t) = s.kernel.slots.try_get_mut(&TERMINAL) { t.connections = t.connections.saturating_add(d); },
        headless_surface: headless_from_pty(close_tab_impl, close_session_tab_impl, is_quiet_impl, is_dirty_impl),
    }
}

fn init_state_impl(s: &mut App) {
    if s.kernel.slots.try_untracked(&TERMINAL).is_none() {
        s.kernel.slots.insert(&TERMINAL, feat::TerminalPane::default());
    }
}

fn close_tab_impl(s: &mut App, wk: &str, id: &str, tx: &mut Tx) {
    let removed = feat::split_bridge::pty_remove_exited_in(s, Some(wk), id);
    if matches!(feat::live_terminals(s), Some((_, false))) && id.starts_with("pty_") {
        <App as TerminalSurfaceHost>::spawn_job(s, feat::TerminalJob::Remove { pty_id: id.to_owned() });
    }
    tx.instant();
    if !removed {
        feat::queue_terminal_save(s);
    }
}

fn close_session_tab_impl(s: &mut App, sid: &str, id: &str, tx: &mut Tx) {
    let wk = feat::terminal_workspace_key_for_session(s, sid);
    close_tab_impl(s, &wk, id, tx);
}

fn write_session_impl(s: &App, sid: &str, id: &str, bytes: Vec<u8>) {
    let wk = feat::terminal_workspace_key_for_session(s, sid);
    if let Some(tab) = s.kernel.slots.try_get(&TERMINAL)
        .and_then(|t| t.workspaces.get(&wk))
        .and_then(|w| w.tabs.iter().find(|t| t.id == id))
    {
        tab.session.write_bytes(bytes);
    }
}

fn is_dirty_impl(s: &App) -> bool {
    s.kernel.slots.try_untracked(&TERMINAL).is_some_and(|t| t.dirty_flag.load(Ordering::Acquire))
}

fn active_needs_hydrate(s: &App) -> Option<String> {
    if <App as TerminalSurfaceHost>::is_story_stage(s) { return None; }
    let sid = s.active_session_id()?;
    if !<App as TerminalSurfaceHost>::session_has_terminal_tabs(s, sid)
        || feat::ops::waits_for_folder(s, sid)
        || <App as TerminalSurfaceHost>::storage_namespace_pending(s, persist::NAMESPACE)
    {
        return None;
    }
    let wk = feat::terminal_workspace_key_for_session(s, sid);
    let t = s.kernel.slots.try_untracked(&TERMINAL)?;
    if t.workspaces.contains_key(&wk) { return None; }
    let has_source = t.stored.contains_key(&wk)
        || matches!(t.saved, persist::Saved::Waiting { .. })
        || feat::live_terminals(s).is_some();
    has_source.then_some(wk)
}

fn is_quiet_impl(s: &App) -> bool {
    !is_dirty_impl(s) && active_needs_hydrate(s).is_none()
}

fn poll_background_impl(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Some(wk) = active_needs_hydrate(s) {
        changed |= feat::ensure_terminal_workspace_hydrated(s, &wk);
        changed |= s.kernel.slots.try_untracked(&TERMINAL).is_some_and(|t| t.workspaces.contains_key(&wk));
    }
    let was_dirty = s.kernel.slots.try_untracked(&TERMINAL)
        .is_some_and(|t| t.dirty_flag.swap(false, Ordering::AcqRel));
    if was_dirty && !<App as TerminalSurfaceHost>::is_story_stage(s) {
        let mut titles = Vec::new();
        let mut exited = Vec::new();
        if let Some(t) = s.kernel.slots.try_untracked(&TERMINAL) {
            for (wk, ws) in &t.workspaces {
                for tab in &ws.tabs {
                    for ev in tab.session.drain_events() {
                        if let terminal::VtEvent::TitleChanged(title) = ev
                            && !tab.custom_title
                            && !title.is_empty()
                            && tab.title != title
                        {
                            titles.push((wk.clone(), tab.id.clone(), title));
                        }
                    }
                    if tab.session.is_attached()
                        && matches!(tab.session.status(), terminal::SessionStatus::Exited { .. })
                    {
                        exited.push((wk.clone(), tab.id.clone()));
                    }
                }
            }
        }
        if !titles.is_empty() {
            if let Some(t) = s.kernel.slots.try_get_mut(&TERMINAL) {
                for (wk, tid, title) in titles {
                    if let Some(tab) = t.workspaces.get_mut(&wk)
                        .and_then(|ws| ws.tabs.iter_mut().find(|x| x.id == tid))
                    {
                        tab.title = title;
                    }
                }
            }
            persist::queue_terminal_title_save(s);
            changed = true;
        }
        for (wk, tid) in exited {
            changed |= feat::split_bridge::pty_remove_exited_in(s, Some(wk.as_str()), &tid);
        }
    }
    if s.kernel.slots.try_untracked(&TERMINAL).is_some_and(|t| t.workspaces.len() > feat::MAX_MOUNTED_BG_WORKSPACES) {
        changed |= feat::split_bridge::pty_poll_idle_detach(s, tx);
    }
    if changed {
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    }
    changed
}
