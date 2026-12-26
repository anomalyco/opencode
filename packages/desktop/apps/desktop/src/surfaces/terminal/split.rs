//! Lazy WebAssembly code-splitting boundary (`#[rune::split("terminal_surface")]`) for
//! `opencode-feature-terminal-surface` and `crates/terminal`.
//!
//! Lightweight constants (`TERM_FONT`, `PASTE_OVERLAY_ID`, `osc8::OSC8_OVERLAY_ID`,
//! `grid::SCREEN_KEY`, `TerminalKeyIntercept`) stay in `main.wasm`. On split `wasm32` builds,
//! `TERMINAL` is inserted into `StateSlots` only once this chunk loads so `TerminalPane` and
//! `TerminalSession` drop glue stay out of `app_bg.wasm`. On native desktop and unsplit `-Dev`
//! web builds, [`ready_module`] returns the eagerly built `Copy` vtable synchronously in zero frames.

mod vtable;

pub(crate) use self::vtable::TerminalSurfaceModule;

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};

use opencode_feature_terminal_surface::{self as feat, persist};
use opencode_kernel::Slot;
use opencode_kit::client::Server;
use opencode_kit::persistent_pty::PersistentPtyInfo;
use opencode_kit::servers::ServerKey;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::lazy::LazyView;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, Ime, KeyEvent, Tx, Waker};
use serde_json::Value;
use session_view::palette::Pal;

use crate::App;
use crate::panels::SessionPane;
use crate::surfaces::split::{ActionOrigin, LoadPhase, push_bounded};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::surfaces::split::{failed_pane, loading_pane, slot_failed_stale, toast_load_failure, wake_app};

/// Per-window split slot and queued actions for the `terminal_surface` Wasm chunk (`0` new `App` fields).
pub(crate) static TERMINAL_SURFACE_SPLIT: Slot<TerminalSurfaceSplit> = Slot::new_untracked_mut();

static PERSIST_FLUSH: OnceLock<fn()> = OnceLock::new();
static SET_CUSTOM_FONT: OnceLock<fn(&str)> = OnceLock::new();

/// Decoupled terminal screen row passed to `speech.rs` so `terminal::TerminalSnapshot` stays in the split chunk.
pub(crate) struct SpeechRow {
    pub(crate) id: u128,
    pub(crate) content_hash: u64,
    pub(crate) trimmed_text: String,
}

/// Decoupled terminal snapshot passed to `speech.rs` so `terminal::TerminalSnapshot` stays in the split chunk.
pub(crate) struct SpeechSnap {
    pub(crate) alt_screen: bool,
    pub(crate) at_bottom: bool,
    pub(crate) cursor_row: usize,
    pub(crate) rows: Vec<SpeechRow>,
}

/// Overlays hosted inside the `terminal_surface` split chunk.
#[derive(Clone, Copy)]
pub(crate) enum TerminalOverlay { Paste, Osc8 }

pub(crate) type OpenAsyncCallback = Box<dyn FnOnce(Result<(Option<String>, String), String>)>;

#[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
enum PendingTerminalAction {
    Toggle { origin: ActionOrigin },
    CreateTab { origin: ActionOrigin, pane: Option<SessionPane> },
    FirstTerminal { origin: ActionOrigin },
    Select { origin: ActionOrigin, sid: String, id: String, focus: bool },
    OpenAsync { origin: ActionOrigin, sid: String, new_terminal: bool, done: OpenAsyncCallback },
    Adopt { origin: ActionOrigin, sid: String, info: PersistentPtyInfo },
    EnsureWorkspaceReady { origin: ActionOrigin, ws_key: String },
    CloseSessionTab { origin: ActionOrigin, sid: String, id: String },
    CloseTab { origin: ActionOrigin, ws_key: String, id: String },
}

impl PendingTerminalAction {
    fn origin(&self) -> &ActionOrigin {
        match self {
            Self::Toggle { origin }
            | Self::CreateTab { origin, .. }
            | Self::FirstTerminal { origin }
            | Self::Select { origin, .. }
            | Self::OpenAsync { origin, .. }
            | Self::Adopt { origin, .. }
            | Self::EnsureWorkspaceReady { origin, .. }
            | Self::CloseSessionTab { origin, .. }
            | Self::CloseTab { origin, .. } => origin,
        }
    }

    fn is_foreground_open(&self) -> bool {
        matches!(self, Self::Toggle { .. } | Self::CreateTab { .. } | Self::FirstTerminal { .. })
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn is_explicit_user(&self) -> bool {
        matches!(self, Self::Toggle { .. } | Self::CreateTab { .. } | Self::FirstTerminal { .. } | Self::Select { .. })
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn still_valid(&self, s: &App) -> bool {
        match self {
            Self::Toggle { origin } | Self::CreateTab { origin, .. } | Self::FirstTerminal { origin } => {
                origin.matches_foreground(s)
            }
            Self::Select { origin, sid, .. }
            | Self::OpenAsync { origin, sid, .. }
            | Self::Adopt { origin, sid, .. }
            | Self::CloseSessionTab { origin, sid, .. } => origin.matches_target_session(s, sid),
            Self::EnsureWorkspaceReady { origin, .. } | Self::CloseTab { origin, .. } => {
                origin.matches_server(s)
            }
        }
    }

    fn reject_if_async(self, reason: &str) {
        if let Self::OpenAsync { done, .. } = self {
            done(Err(reason.to_owned()));
        }
    }
}

/// Per-window loader slot and queued actions stored in [`TERMINAL_SURFACE_SPLIT`].
pub(crate) struct TerminalSurfaceSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    pub(crate) slot: SplitSlot<TerminalSurfaceModule>,
    pending: VecDeque<PendingTerminalAction>,
    pending_persisted_server: Option<String>,
    pending_connections: u32,
    failure_toast_shown: bool,
    phase: LoadPhase,
}

impl Default for TerminalSurfaceSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_terminal_surface_module),
            pending: VecDeque::new(),
            pending_persisted_server: None,
            pending_connections: 0,
            failure_toast_shown: false,
            phase: LoadPhase::Idle,
        }
    }
}

impl TerminalSurfaceSplit {
    pub(crate) fn set_waker(&mut self, waker: Waker) {
        self.slot.set_waker(waker);
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn needs_poll(&self) -> bool {
        self.slot.is_loading() || self.phase.is_requested()
    }

    fn clear_requested_if_idle(&mut self) {
        if self.phase.is_requested() && self.pending.is_empty() && !self.slot.is_loading() {
            self.phase = LoadPhase::Idle;
        }
    }
}

#[rune::split("terminal_surface")]
pub(crate) async fn load_terminal_surface_module() -> TerminalSurfaceModule {
    vtable::build()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn eager_module() -> TerminalSurfaceModule {
    static MOD: OnceLock<TerminalSurfaceModule> = OnceLock::new();
    *MOD.get_or_init(vtable::build)
}

/// Synchronously initializes hooks and `TERMINAL` state on native desktop and unsplit `-Dev` builds.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn init_eager(s: &mut App) {
    let m = eager_module();
    (m.init_state)(s);
    s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT).phase = LoadPhase::Initialized;
}

pub(super) fn register_global_hooks() {
    let _ = PERSIST_FLUSH.set(feat::persist::flush);
    let _ = SET_CUSTOM_FONT.set(feat::set_custom_font);
    #[cfg(target_arch = "wasm32")]
    feat::split_bridge::install_for::<App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<TerminalSurfaceModule> {
    let st = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn ready_module(_s: &App) -> Option<TerminalSurfaceModule> {
    Some(eager_module())
}

pub(crate) fn split_needs_poll(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ = s; return false; }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT).is_some_and(TerminalSurfaceSplit::needs_poll)
    }
}

#[inline]
pub(crate) fn split_version(s: &App) -> u64 { s.kernel.slots.version(&TERMINAL_SURFACE_SPLIT) }

fn drain_with_opt_tx(s: &mut App, tx: Option<&mut Tx>) {
    match tx { Some(tx) => { poll(s, tx); } None => { poll(s, &mut Tx::default()); } }
}

fn request_load_inner(s: &mut App, action: Option<PendingTerminalAction>, allow_retry: bool, mut tx: Option<&mut Tx>) {
    let (changed, evicted) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT);
        let evicted = action.and_then(|act| push_bounded(&mut st.pending, act));
        let mut changed = false;
        match st.phase {
            LoadPhase::Idle => {
                st.phase = LoadPhase::Requested { retry: false };
                changed = true;
            }
            LoadPhase::Failed { .. } if allow_retry => {
                st.failure_toast_shown = false;
                st.phase = LoadPhase::Requested { retry: true };
                changed = true;
            }
            _ => {}
        }
        if let (LoadPhase::Requested { retry }, Some(tx)) = (st.phase, tx.as_deref_mut()) {
            if st.slot.is_idle() {
                changed |= st.slot.load(tx);
            } else if retry && st.slot.is_failed() {
                st.phase = LoadPhase::Requested { retry: false };
                changed |= st.slot.retry(tx);
            }
        }
        (changed, evicted)
    };
    if let Some(old) = evicted {
        old.reject_if_async("Too many queued terminal requests");
    }
    if changed { s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    drain_with_opt_tx(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let settled = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT)
            .is_some_and(|st| st.slot.value().is_some() || st.slot.is_failed());
        if settled { drain_with_opt_tx(s, tx); } else if changed { wake_app(s); }
    }
}

pub(crate) fn ensure_loaded(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_none() { request_load_inner(s, None, false, Some(tx)); }
}

pub(crate) fn request_load_from_render(s: &App) {
    if ready_module(s).is_some() { return; }
    let should = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT)
        .is_none_or(|st| st.phase == LoadPhase::Idle && st.slot.is_idle());
    if should { s.later(Box::new(|app: &mut App, tx: &mut Tx| ensure_loaded(app, tx))); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn retry_load(s: &mut App, tx: &mut Tx) {
    request_load_inner(s, None, true, Some(tx));
}

fn retain_pending(s: &mut App, reason: &str, mut keep: impl FnMut(&PendingTerminalAction) -> bool) -> usize {
    let mut dropped = Vec::new();
    let changed = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&TERMINAL_SURFACE_SPLIT) else { return 0; };
        if st.pending.is_empty() { return 0; }
        let old = std::mem::take(&mut st.pending);
        for act in old {
            if keep(&act) { st.pending.push_back(act); } else { dropped.push(act); }
        }
        let had_drop = !dropped.is_empty();
        if had_drop { st.clear_requested_if_idle(); }
        had_drop
    };
    let count = dropped.len();
    for act in dropped { act.reject_if_async(reason); }
    if changed { s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT); }
    count
}

/// Cancels pending foreground terminal opens while retaining targeted `OpenAsync` / `Select`
/// actions whose server checkout is still alive (active or parked).
pub(crate) fn cancel_pending_opens(s: &mut App, reason: &str) {
    let alive: Vec<bool> = s
        .kernel
        .slots
        .try_untracked(&TERMINAL_SURFACE_SPLIT)
        .map_or_else(Vec::new, |st| {
            st.pending
                .iter()
                .map(|a| !a.is_foreground_open() && a.origin().is_server_alive(s))
                .collect()
        });
    let mut idx = 0;
    let _ = retain_pending(s, reason, |_| {
        let keep = alive.get(idx).copied().unwrap_or(false);
        idx += 1;
        keep
    });
}

/// Cancels pending foreground opens on Escape when no other overlay/layer consumed it.
pub(crate) fn cancel_on_escape(s: &mut App) -> bool {
    retain_pending(s, "Terminal open cancelled", |a| !a.is_foreground_open()) > 0
}

/// Cancels all pending terminal actions tied to a removed/replaced server.
pub(crate) fn cancel_for_server(s: &mut App, key: &ServerKey, reason: &str) {
    let _ = retain_pending(s, reason, |a| !a.origin().belongs_to_server(key));
    let live_base = s.live_server_ref().map(|srv| srv.base.clone());
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&TERMINAL_SURFACE_SPLIT) {
        if st.pending_persisted_server.as_deref().is_some_and(|b| live_base.as_deref() != Some(b)) {
            st.pending_persisted_server = None;
        }
        st.clear_requested_if_idle();
    }
}

/// Drops pending opens for a closing terminal tab and queues its close if the chunk is loading/restoring.
pub(crate) fn on_tab_closing(s: &mut App, sid: &str, id: &str) {
    let origin = ActionOrigin::capture_for_session(s, Some(sid));
    on_tab_closing_with_origin(s, sid, id, origin);
}

fn on_tab_closing_with_origin(s: &mut App, sid: &str, id: &str, origin: ActionOrigin) {
    if ready_module(s).is_some() { return; }
    let _ = retain_pending(s, "Terminal tab closed", |a| match a {
        PendingTerminalAction::Select { sid: a_sid, id: a_id, .. }
        | PendingTerminalAction::Adopt { sid: a_sid, info: PersistentPtyInfo { id: a_id, .. }, .. } => {
            !(a_sid == sid && a_id == id)
        }
        _ => true,
    });
    let should_queue = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT)
        .is_some_and(|st| st.phase.is_requested() || st.pending_persisted_server.is_some());
    let dup = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT).is_some_and(|st| {
        st.pending.iter().any(|a| matches!(a, PendingTerminalAction::CloseSessionTab { sid: s0, id: i0, .. } if s0 == sid && i0 == id))
    });
    if should_queue && !dup {
        let evicted = push_bounded(
            &mut s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT).pending,
            PendingTerminalAction::CloseSessionTab { origin, sid: sid.to_owned(), id: id.to_owned() },
        );
        if let Some(old) = evicted { old.reject_if_async("Too many queued terminal requests"); }
    }
}

/// Polls the split loader, settles permanent failures, initializes `TERMINAL`, and drains valid queued actions.
pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ = (s, tx); return false; }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let mut stale_dropped = Vec::new();
        enum Outcome {
            Pending,
            Failed { stale: bool, show_toast: bool, dropped: Vec<PendingTerminalAction> },
            Ready { became_ready: bool, module: TerminalSurfaceModule, persisted: Option<String>, conns: u32, actions: Vec<PendingTerminalAction> },
        }
        let (changed, outcome) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT);
            let mut changed = false;
            if let LoadPhase::Requested { retry } = st.phase {
                if st.slot.is_idle() {
                    changed |= st.slot.load(tx);
                } else if retry && st.slot.is_failed() {
                    st.phase = LoadPhase::Requested { retry: false };
                    changed |= st.slot.retry(tx);
                }
            }
            changed |= st.slot.poll(tx);
            if let Some(module) = st.slot.value().copied() {
                let became_ready = st.phase != LoadPhase::Initialized;
                if became_ready {
                    st.phase = LoadPhase::Initialized;
                    st.failure_toast_shown = false;
                }
                let persisted = st.pending_persisted_server.take();
                let conns = std::mem::take(&mut st.pending_connections);
                let actions = st.pending.drain(..).collect();
                (changed || became_ready, Outcome::Ready { became_ready, module, persisted, conns, actions })
            } else if let Some(stale) = slot_failed_stale(&st.slot) {
                let newly_failed = st.phase != LoadPhase::Failed { stale } || !st.pending.is_empty();
                if !newly_failed {
                    (changed, Outcome::Pending)
                } else {
                    st.phase = LoadPhase::Failed { stale };
                    let dropped: Vec<_> = st.pending.drain(..).collect();
                    let had_explicit = dropped.iter().any(PendingTerminalAction::is_explicit_user);
                    let show_toast = had_explicit && !st.failure_toast_shown;
                    if show_toast { st.failure_toast_shown = true; }
                    (true, Outcome::Failed { stale, show_toast, dropped })
                }
            } else {
                // Prune any queued actions whose server token already expired while downloading.
                let mut i = 0;
                while i < st.pending.len() {
                    if st.pending[i].origin().token_alive() {
                        i += 1;
                    } else if let Some(act) = st.pending.remove(i) {
                        stale_dropped.push(act);
                    }
                }
                (changed, Outcome::Pending)
            }
        };
        for act in stale_dropped { act.reject_if_async("Terminal request cancelled: server changed"); }
        if changed { s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT); }
        match outcome {
            Outcome::Pending => changed,
            Outcome::Failed { stale, show_toast, dropped } => {
                let msg = if stale {
                    "A newer build is available; reload the page to open Terminal"
                } else {
                    "Couldn't load Terminal; check your connection and try again"
                };
                for act in dropped { act.reject_if_async(msg); }
                if show_toast { toast_load_failure(s, "Terminal", stale); }
                crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
                true
            }
            Outcome::Ready { became_ready, module: m, persisted, conns, actions } => {
                if became_ready {
                    (m.init_state)(s);
                    crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
                }
                if conns > 0 { (m.bump_connections)(s, conns); }
                if let Some(base) = persisted && s.live_server_ref().is_some_and(|srv| srv.base == base) {
                    (m.load_persisted_terminals)(s, &base);
                }
                let drained = !actions.is_empty();
                for action in actions {
                    match action {
                        PendingTerminalAction::OpenAsync { origin, sid, new_terminal, done } => {
                            let mut done = Some(done);
                            let ran = origin.run_on_target_session(s, &sid, |s| {
                                let id = (m.open_terminal_for_session)(s, &sid, new_terminal);
                                if let Some(done) = done.take() {
                                    done(Ok((id, s.dock_placement().name().to_owned())));
                                }
                            });
                            if ran.is_none()
                                && let Some(done) = done.take()
                            {
                                done(Err("Terminal request cancelled: session or server changed".to_owned()));
                            }
                        }
                        PendingTerminalAction::Select { origin, sid, id, focus } => {
                            let _ = origin.run_on_target_session(s, &sid, |s| {
                                let focus = focus && s.is_checked_out_server_routed();
                                (m.select_session_terminal)(s, &sid, &id, focus);
                            });
                        }
                        other => {
                            if !other.still_valid(s) {
                                other.reject_if_async("Terminal request cancelled: session or server changed");
                                continue;
                            }
                            match other {
                                PendingTerminalAction::Toggle { .. } => (m.toggle_terminal)(s, tx),
                                PendingTerminalAction::CreateTab { pane, .. } => (m.create_terminal_tab)(s, pane, tx),
                                PendingTerminalAction::FirstTerminal { .. } => (m.first_terminal)(s, tx),
                                PendingTerminalAction::Adopt { sid, info, .. } => (m.adopt_terminal)(s, &sid, info),
                                PendingTerminalAction::EnsureWorkspaceReady { ws_key, .. } => (m.ensure_workspace_ready)(s, &ws_key),
                                PendingTerminalAction::CloseSessionTab { sid, id, .. } => (m.close_session_terminal_tab)(s, &sid, &id, tx),
                                PendingTerminalAction::CloseTab { ws_key, id, .. } => (m.close_terminal_tab)(s, &ws_key, &id, tx),
                                PendingTerminalAction::OpenAsync { .. } | PendingTerminalAction::Select { .. } => {}
                            }
                        }
                    }
                }
                changed || became_ready || drained
            }
        }
    }
}

/// Combined tick handler for `"terminal.poll"`.
pub(crate) fn poll_system(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = poll(s, tx);
    if let Some(m) = ready_module(s) {
        changed |= (m.poll_panel)(s, tx);
    }
    changed
}

/// Renders the terminal surface directly on native/`-Dev`, or through [`LazyView`] on split web.
pub(crate) fn render_lazy(s: &App, p: &Pal, key: &str, f: impl FnOnce(TerminalSurfaceModule) -> El) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ = (s, p, key); return f(eager_module()); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let split = s.kernel.slots.get(&TERMINAL_SURFACE_SPLIT);
        let initialized = split.phase == LoadPhase::Initialized;
        LazyView::new(&split.slot)
            .region(key.to_owned(), "Terminal")
            .placeholder(|| loading_pane(p, key, false))
            .failed(|err| failed_pane(p, "terminal-split", "Terminal", err, retry_load))
            .ready(|m| if initialized { f(*m) } else { loading_pane(p, key, false) })
            .finish()
            .w_full().h_full().grow(1.0).shrink().min_h(0.0)
    }
}

fn has_restored_terminal_tabs(s: &App, server_base: Option<&str>) -> bool {
    let in_side = s.kernel.slots.try_untracked(&crate::panels::SIDE).is_some_and(|side| {
        side.sessions.values().any(|st| st.tab_state.tabs.all.iter().any(|k| k.starts_with("terminal:")))
    });
    if in_side { return true; }
    let Some(base) = server_base.filter(|b| !b.is_empty()) else { return false; };
    crate::storage::items(persist::NAMESPACE).is_some_and(|rows| {
        rows.iter().any(|(k, _)| persist::split_workspace_row_key(k).is_some_and(|(owner, _)| owner == base))
    })
}

/// Wakes `terminal_surface` when restored side/dock state contains persisted `terminal:*` tabs
/// so hidden placeholder tabs are hydrated instead of leaving the bottom dock hidden.
pub(crate) fn maybe_wake_for_restored_tabs(s: &mut App) {
    if ready_module(s).is_some() { return; }
    let base = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT)
        .and_then(|st| st.pending_persisted_server.clone())
        .or_else(|| s.live_server_ref().map(|srv| srv.base.clone()));
    if has_restored_terminal_tabs(s, base.as_deref()) {
        request_load_inner(s, None, false, None);
    }
}

pub(crate) fn load_persisted(s: &mut App, server_base: &str) {
    if let Some(m) = ready_module(s) { (m.load_persisted_terminals)(s, server_base); return; }
    s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT).pending_persisted_server = Some(server_base.to_owned());
    if has_restored_terminal_tabs(s, Some(server_base)) {
        request_load_inner(s, None, false, None);
    }
}

pub(crate) fn flush_persisted() { if let Some(f) = PERSIST_FLUSH.get() { f(); } }
pub(crate) fn set_custom_font_hook(name: &str) { if let Some(f) = SET_CUSTOM_FONT.get() { f(name); } }
pub(crate) fn invalidate_server_shell(s: &App, base: Option<&str>) { if let Some(m) = ready_module(s) { (m.invalidate_server_shell)(s, base); } }
pub(crate) fn clear_held_keys(s: &App) { if let Some(m) = ready_module(s) { (m.clear_held_keys)(s); } }
pub(crate) fn render_overlay(s: &App, cx: &mut Cx<App>, which: TerminalOverlay) -> Vec<El> {
    ready_module(s).map_or_else(Vec::new, |m| (m.render_overlay)(s, &crate::palette::pal(s.dark(cx)), cx, which))
}
pub(crate) fn dismiss_overlay(s: &mut App, tx: &mut Tx, which: TerminalOverlay) {
    if let Some(m) = ready_module(s) { (m.dismiss_overlay)(s, tx, which); }
}
pub(crate) fn is_quiet(s: &App) -> bool { !split_needs_poll(s) && ready_module(s).is_none_or(|m| (m.is_quiet)(s)) }
pub(crate) fn is_dirty(s: &App) -> bool { split_needs_poll(s) || ready_module(s).is_some_and(|m| (m.is_dirty)(s)) }
pub(crate) fn note_server_connected(s: &mut App) {
    if let Some(m) = ready_module(s) { (m.bump_connections)(s, 1); return; }
    let st = s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT);
    st.pending_connections = st.pending_connections.saturating_add(1);
}
pub(crate) fn set_a11y_active(s: &App, active: bool) { if let Some(m) = ready_module(s) { (m.set_a11y_active)(s, active); } }
#[cfg(target_arch = "wasm32")]
pub(crate) fn blur_find(s: &mut App) -> bool { ready_module(s).is_some_and(|m| (m.blur_find)(s)) }
pub(crate) fn dispatch_leader_chrome(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    ready_module(s).is_some_and(|m| (m.dispatch_leader_chrome)(s, ev, tx))
}

pub(crate) fn terminal_waker(s: &App) -> Waker {
    if let Some(m) = ready_module(s) { return (m.terminal_waker)(s); }
    rune::Tracked::untracked(&s.waker).clone().unwrap_or_else(|| Arc::new(|| {}))
}

pub(crate) fn toggle(s: &mut App, tx: &mut Tx) { toggle_with_origin(s, ActionOrigin::capture(s), tx); }
pub(crate) fn toggle_with_origin(s: &mut App, origin: ActionOrigin, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.toggle_terminal)(s, tx); return; }
    if retain_pending(s, "Terminal open cancelled", |a| !a.is_foreground_open()) > 0 { return; }
    request_load_inner(s, Some(PendingTerminalAction::Toggle { origin }), true, Some(tx));
}

pub(crate) fn create_tab(s: &mut App, pane: Option<SessionPane>, tx: &mut Tx) { create_tab_with_origin(s, pane, ActionOrigin::capture(s), tx); }
pub(crate) fn create_tab_with_origin(s: &mut App, pane: Option<SessionPane>, origin: ActionOrigin, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.create_terminal_tab)(s, pane, tx); return; }
    request_load_inner(s, Some(PendingTerminalAction::CreateTab { origin, pane }), true, Some(tx));
}

pub(crate) fn first_terminal(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.first_terminal)(s, tx); return; }
    let origin = ActionOrigin::capture(s);
    request_load_inner(s, Some(PendingTerminalAction::FirstTerminal { origin }), true, Some(tx));
}

pub(crate) fn select_session_with_origin(s: &mut App, sid: &str, id: &str, focus: bool, origin: ActionOrigin) {
    if let Some(m) = ready_module(s) { (m.select_session_terminal)(s, sid, id, focus); return; }
    request_load_inner(s, Some(PendingTerminalAction::Select { origin, sid: sid.to_owned(), id: id.to_owned(), focus }), true, None);
}

pub(crate) fn open_async_with_origin(s: &mut App, sid: String, new_terminal: bool, origin: ActionOrigin, tx: &mut Tx, done: OpenAsyncCallback) {
    if let Some(m) = ready_module(s) {
        done(Ok(((m.open_terminal_for_session)(s, &sid, new_terminal), s.dock_placement().name().to_owned())));
        return;
    }
    request_load_inner(s, Some(PendingTerminalAction::OpenAsync { origin, sid, new_terminal, done }), true, Some(tx));
}

pub(crate) fn adopt(s: &mut App, sid: &str, info: PersistentPtyInfo) {
    if let Some(m) = ready_module(s) { (m.adopt_terminal)(s, sid, info); return; }
    let origin = ActionOrigin::capture_for_session(s, Some(sid));
    request_load_inner(s, Some(PendingTerminalAction::Adopt { origin, sid: sid.to_owned(), info }), false, None);
}

pub(crate) fn ensure_workspace_ready(s: &mut App, ws_key: &str) {
    if let Some(m) = ready_module(s) { (m.ensure_workspace_ready)(s, ws_key); return; }
    let origin = ActionOrigin::capture(s);
    request_load_inner(s, Some(PendingTerminalAction::EnsureWorkspaceReady { origin, ws_key: ws_key.to_owned() }), false, None);
}

pub(crate) fn live_terminals(s: &App) -> Option<(Server, bool)> {
    if s.fixture_run.stage.is_some() { return None; }
    match &*s.source {
        crate::Source::Live { server, allow_send, .. } => Some((server.clone(), !*allow_send)),
        crate::Source::Fixture => None,
    }
}

/// Starts a terminal synchronously on native; unsupported in the browser, where callers must use
/// `Terminal.OpenAsync` or `Terminal.New`.
pub(crate) fn start_terminal(s: &App, sid: &str, title: Option<String>, cwd: Option<String>, command: Option<String>, args: Vec<String>) -> Result<PersistentPtyInfo, String> {
    if let Some(m) = ready_module(s) { return (m.start_terminal)(s, sid, title, cwd, command, args); }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (sid, title, cwd, command, args);
        Err("Terminal.Create is unsupported in the browser; use Terminal.OpenAsync or Terminal.New".to_owned())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        request_load_from_render(s);
        Err("Terminal is loading; retry once ready or use Terminal.OpenAsync".to_owned())
    }
}

pub(crate) fn close_session_tab_with_origin(s: &mut App, sid: &str, id: &str, origin: ActionOrigin, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.close_session_terminal_tab)(s, sid, id, tx); return; }
    on_tab_closing_with_origin(s, sid, id, origin);
}

pub(crate) fn write_session(s: &App, sid: &str, id: &str, bytes: Vec<u8>) {
    if let Some(m) = ready_module(s) { (m.write_session_terminal)(s, sid, id, bytes); }
}

pub(crate) fn close_tab(s: &mut App, wk: &str, id: &str, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.close_terminal_tab)(s, wk, id, tx); return; }
    let should_queue = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT)
        .is_some_and(|st| st.phase.is_requested() || st.pending_persisted_server.is_some());
    let dup = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT).is_some_and(|st| {
        st.pending.iter().any(|a| matches!(a, PendingTerminalAction::CloseTab { ws_key: w0, id: i0, .. } if w0 == wk && i0 == id))
    });
    if should_queue && !dup {
        let origin = ActionOrigin::capture(s);
        let evicted = push_bounded(
            &mut s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT).pending,
            PendingTerminalAction::CloseTab { origin, ws_key: wk.to_owned(), id: id.to_owned() },
        );
        if let Some(old) = evicted { old.reject_if_async("Too many queued terminal requests"); }
    }
}

pub(crate) fn speech_generation(s: &App, wk: &str, id: &str) -> Option<u64> { ready_module(s).and_then(|m| (m.speech_generation)(s, wk, id)) }
pub(crate) fn speech_snapshot(s: &App, wk: &str, id: &str) -> Option<SpeechSnap> { ready_module(s).and_then(|m| (m.speech_snapshot)(s, wk, id)) }
pub(crate) fn speech_cursor_row(s: &App, wk: &str, id: &str) -> Option<u128> { ready_module(s).and_then(|m| (m.speech_cursor_row)(s, wk, id)) }
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes(s: &App) -> usize { ready_module(s).map_or(0, |m| (m.estimated_bytes)(s)) }
#[cfg(all(target_arch = "wasm32", feature = "perf-monitor"))]
pub(crate) fn guest_scratch_bytes(s: &App) -> usize { ready_module(s).map_or(0, |m| (m.guest_scratch_bytes)()) }

#[inline]
pub(crate) fn sync_or_ready(s: &mut App) -> Option<TerminalSurfaceModule> {
    ready_module(s).or_else(|| { request_load_inner(s, None, false, None); ready_module(s) })
}
#[inline]
pub(crate) fn key_terminal(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool { ready_module(s).is_some_and(|m| (m.key_terminal)(s, ev, tx)) }
#[inline]
pub(crate) fn ime_terminal(s: &mut App, ime: &Ime) -> bool { ready_module(s).is_some_and(|m| (m.ime_terminal)(s, ime)) }
#[inline]
pub(crate) fn workspace_key_for_session(s: &App, sid: &str) -> String {
    let base = match &*s.source { crate::Source::Live { server, .. } => server.base.as_str(), crate::Source::Fixture => "fixture" };
    format!("{base}\0{}", s.panel_root(sid))
}
#[inline]
pub(crate) fn terminal_focus(s: &App) -> Option<(String, String)> { ready_module(s).and_then(|m| (m.terminal_focus)(s)) }
#[inline]
pub(crate) fn apply_pty_event(s: &mut App, ty: &str, data: &Value) -> bool { ready_module(s).is_some_and(|m| (m.apply_pty_event)(s, ty, data)) }
#[inline]
pub(crate) fn queue_save(s: &mut App) { if let Some(m) = ready_module(s) { (m.queue_terminal_save)(s); } }
#[inline]
pub(crate) fn focus_surface(s: &mut App) { if let Some(m) = ready_module(s) { (m.focus_terminal_surface)(s); } }
#[inline]
pub(crate) fn select_tab(s: &mut App, wk: &str, id: &str) { if let Some(m) = ready_module(s) { (m.select_terminal_tab)(s, wk, id); } }
#[inline]
pub(crate) fn select_adjacent_tab(s: &mut App, wk: &str, offset: i32, tx: &mut Tx) -> bool { ready_module(s).is_some_and(|m| (m.select_adjacent_terminal_tab)(s, wk, offset, tx)) }
#[inline]
pub(crate) fn ensure_hydrated(s: &mut App, wk: &str) -> bool { sync_or_ready(s).is_some_and(|m| (m.ensure_terminal_workspace_hydrated)(s, wk)) }
#[inline]
pub(crate) fn open_for_session(s: &mut App, sid: &str, new_tab: bool) -> Option<String> { sync_or_ready(s).and_then(|m| (m.open_terminal_for_session)(s, sid, new_tab)) }
#[inline]
pub(crate) fn new_in(s: &mut App, wk: &str) -> Option<String> { sync_or_ready(s).and_then(|m| (m.new_terminal_in)(s, wk)) }
#[inline]
pub(crate) fn poll_panel_only(s: &mut App, tx: &mut Tx) -> bool { ready_module(s).is_some_and(|m| (m.poll_panel)(s, tx)) }