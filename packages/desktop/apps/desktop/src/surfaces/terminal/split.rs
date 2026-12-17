//! Lazy WebAssembly code-splitting boundary (`#[rune::split("terminal_surface")]`) for
//! `opencode-feature-terminal-surface` and `crates/terminal`.
//!
//! Lightweight constants (`TERM_FONT`, `PASTE_OVERLAY_ID`, `osc8::OSC8_OVERLAY_ID`,
//! `grid::SCREEN_KEY`, `TerminalKeyIntercept`) stay in `main.wasm`. On split `wasm32` builds,
//! `TERMINAL` is inserted into `StateSlots` only once this chunk loads so `TerminalPane` and
//! `TerminalSession` drop glue stay out of `app_bg.wasm`. On native desktop and unsplit `-Dev`
//! web builds, [`SplitSlot::load`] resolves synchronously in zero frames.

use std::collections::VecDeque;
use std::sync::OnceLock;

use opencode_feature_terminal_surface::{self as feat, TerminalPane, calls};
use opencode_kernel::Slot;
use opencode_kit::client::Server;
use opencode_kit::persistent_pty::PersistentPtyInfo;
use opencode_plugin_spec::TerminalInfo;
use rune::lazy::LazyView;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, Ime, KeyEvent, Tx, Waker};
use serde_json::Value;
use session_view::palette::Pal;

use super::{TERMINAL, from_session_pane};
use crate::App;
use crate::panels::SessionPane;
use crate::surfaces::split::{LoadPhase, ServerOrigin, failed_pane, loading_pane, push_bounded};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::surfaces::split::wake_app;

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

pub(crate) type OpenAsyncCallback = Box<dyn FnOnce(Option<String>, String)>;

enum PendingTerminalAction {
    Toggle { origin: ServerOrigin },
    CreateTab { origin: ServerOrigin, pane: Option<SessionPane> },
    FirstTerminal { origin: ServerOrigin },
    Select { origin: ServerOrigin, sid: String, id: String, focus: bool },
    OpenAsync { origin: ServerOrigin, sid: String, new_terminal: bool, done: OpenAsyncCallback },
    Adopt { origin: ServerOrigin, sid: String, info: PersistentPtyInfo },
    EnsureWorkspaceReady { origin: ServerOrigin, ws_key: String },
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("terminal_surface")]`.
#[derive(Clone, Copy)]
pub(crate) struct TerminalSurfaceModule {
    pub(crate) init_state: fn(&mut App),
    pub(crate) poll_panel: fn(&mut App, &mut Tx) -> bool,
    pub(crate) key_terminal: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) ime_terminal: fn(&mut App, &Ime) -> bool,
    pub(crate) render_overlay: fn(&App, &Pal, &mut Cx<App>, TerminalOverlay) -> Vec<El>,
    pub(crate) dismiss_overlay: fn(&mut App, &mut Tx, TerminalOverlay),
    pub(crate) render_surface: fn(&App, &Pal, &str, &str, (f32, f32), f32, bool) -> El,
    pub(crate) render_narrow: fn(&App, &Pal, &str) -> El,
    pub(crate) render_tab_label: fn(&App, &Pal, &str, &str, bool) -> El,
    pub(crate) invalidate_server_shell: fn(&App, Option<&str>),
    pub(crate) dispatch_leader_chrome: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) select_session_terminal: fn(&mut App, &str, &str, bool),
    pub(crate) open_terminal_for_session: fn(&mut App, &str, bool) -> Option<String>,
    pub(crate) focus_terminal_surface: fn(&mut App),
    pub(crate) select_terminal_tab: fn(&mut App, &str, &str),
    pub(crate) select_adjacent_terminal_tab: fn(&mut App, &str, i32, &mut Tx) -> bool,
    pub(crate) close_terminal_tab: fn(&mut App, &str, &str, &mut Tx),
    pub(crate) close_session_terminal_tab: fn(&mut App, &str, &str, &mut Tx),
    pub(crate) write_session_terminal: fn(&App, &str, &str, Vec<u8>),
    pub(crate) start_terminal: fn(&App, &str, Option<String>, Option<String>, Option<String>, Vec<String>) -> Result<PersistentPtyInfo, String>,
    pub(crate) adopt_terminal: fn(&mut App, &str, PersistentPtyInfo),
    pub(crate) terminal_focus: fn(&App) -> Option<(String, String)>,
    pub(crate) toggle_terminal: fn(&mut App, &mut Tx),
    pub(crate) apply_pty_event: fn(&mut App, &str, &Value) -> bool,
    pub(crate) load_persisted_terminals: fn(&mut App, &str),
    pub(crate) queue_terminal_save: fn(&mut App),
    pub(crate) ensure_terminal_workspace_hydrated: fn(&mut App, &str) -> bool,
    pub(crate) ensure_workspace_ready: fn(&mut App, &str),
    pub(crate) new_terminal_in: fn(&mut App, &str) -> Option<String>,
    pub(crate) create_terminal_tab: fn(&mut App, Option<SessionPane>, &mut Tx),
    pub(crate) first_terminal: fn(&mut App, &mut Tx),
    pub(crate) list_terminals: fn(&App, &str, &[String]) -> Vec<TerminalInfo>,
    pub(crate) terminal_title: fn(&App, &str, &str) -> String,
    pub(crate) terminal_running: fn(&App, &str, &str) -> bool,
    pub(crate) version: fn(&App, &str) -> u64,
    pub(crate) screen_version: fn(&App, &str) -> u64,
    pub(crate) is_quiet: fn(&App) -> bool,
    pub(crate) is_dirty: fn(&App) -> bool,
    pub(crate) bump_connections: fn(&mut App, u32),
    pub(crate) set_a11y_active: fn(&App, bool),
    #[cfg(target_arch = "wasm32")]
    pub(crate) blur_find: fn(&mut App) -> bool,
    pub(crate) speech_generation: fn(&App, &str, &str) -> Option<u64>,
    pub(crate) speech_snapshot: fn(&App, &str, &str) -> Option<SpeechSnap>,
    pub(crate) speech_cursor_row: fn(&App, &str, &str) -> Option<u128>,
    #[cfg(feature = "perf-monitor")]
    pub(crate) estimated_bytes: fn(&App) -> usize,
}

/// Per-window loader slot and queued actions stored in [`TERMINAL_SURFACE_SPLIT`].
pub(crate) struct TerminalSurfaceSplit {
    pub(crate) slot: SplitSlot<TerminalSurfaceModule>,
    pending: VecDeque<PendingTerminalAction>,
    pending_persisted_server: Option<String>,
    pending_connections: u32,
    phase: LoadPhase,
}

impl Default for TerminalSurfaceSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_terminal_surface_module),
            pending: VecDeque::new(),
            pending_persisted_server: None,
            pending_connections: 0,
            phase: LoadPhase::Idle,
        }
    }
}

impl TerminalSurfaceSplit {
    pub(crate) fn set_waker(&mut self, waker: Waker) { self.slot.set_waker(waker); }
    fn needs_poll(&self) -> bool {
        self.slot.is_loading() || !self.pending.is_empty() || self.phase == LoadPhase::Requested
    }
}

#[rune::split("terminal_surface")]
pub(crate) async fn load_terminal_surface_module() -> TerminalSurfaceModule {
    let _ = PERSIST_FLUSH.set(feat::persist::flush);
    let _ = SET_CUSTOM_FONT.set(feat::set_custom_font);
    TerminalSurfaceModule {
        init_state: init_state_impl,
        poll_panel: |s, tx| feat::poll_panel(s, tx),
        key_terminal: |s, ev, tx| feat::key_terminal(s, ev, tx),
        ime_terminal: |s, ime| feat::ime_terminal(s, ime),
        render_overlay: render_overlay_impl,
        dismiss_overlay: dismiss_overlay_impl,
        render_surface: |s, p, sid, id, sz, scale, focused| feat::surface(s, p, sid, id, sz, scale, focused),
        render_narrow: |s, p, sid| feat::narrow::view(s, p, sid),
        render_tab_label: |s, p, id, title, sel| feat::tab_label(s, p, id, title, sel),
        invalidate_server_shell: |s, base| calls::invalidate_server_shell(s, base),
        dispatch_leader_chrome: |s, ev, tx| feat::dispatch_terminal_leader_chrome(s, ev, tx),
        select_session_terminal: |s, sid, id, focus| feat::select_session_terminal(s, sid, id, focus),
        open_terminal_for_session: |s, sid, new_tab| feat::open_terminal_for_session(s, sid, new_tab),
        focus_terminal_surface: |s| feat::focus_terminal_surface(s),
        select_terminal_tab: |s, wk, id| feat::select_terminal_tab(s, wk, id),
        select_adjacent_terminal_tab: |s, wk, off, tx| feat::select_adjacent_terminal_tab(s, wk, off, tx),
        close_terminal_tab: |s, wk, id, tx| feat::close_terminal_tab(s, wk, id, tx),
        close_session_terminal_tab: close_session_terminal_tab_impl,
        write_session_terminal: write_session_terminal_impl,
        start_terminal: |s, sid, title, cwd, cmd, args| feat::start_terminal(s, sid, title, cwd, cmd, args),
        adopt_terminal: |s, sid, info| feat::adopt_terminal(s, sid, info),
        terminal_focus: |s| feat::terminal_focus(s),
        toggle_terminal: |s, tx| feat::toggle_terminal(s, tx),
        apply_pty_event: |s, ty, data| feat::apply_pty_event(s, ty, data),
        load_persisted_terminals: |s, base| feat::load_persisted_terminals(s, base),
        queue_terminal_save: |s| feat::queue_terminal_save(s),
        ensure_terminal_workspace_hydrated: |s, wk| feat::ensure_terminal_workspace_hydrated(s, wk),
        ensure_workspace_ready: |s, wk| feat::ensure_workspace_ready(s, wk, calls::After::Nothing),
        new_terminal_in: |s, wk| feat::new_terminal_in(s, wk, calls::After::Nothing),
        create_terminal_tab: |s, pane, tx| feat::create_terminal_tab(s, pane.map(from_session_pane), tx),
        first_terminal: |s, tx| feat::side_ops::first_terminal(s, tx),
        list_terminals: crate::plugin_host::native::terminal::list_impl,
        terminal_title: crate::plugin_host::native::terminal::title_impl,
        terminal_running: crate::plugin_host::native::terminal::running_impl,
        version: crate::plugin_host::native::terminal::version_impl,
        screen_version: crate::plugin_host::native::terminal::screen_version_impl,
        is_quiet: is_quiet_impl,
        is_dirty: |s| s.kernel.slots.try_untracked(&TERMINAL).is_some_and(|t| t.dirty_flag.load(std::sync::atomic::Ordering::Acquire)),
        bump_connections: |s, d| if let Some(t) = s.kernel.slots.try_get_mut(&TERMINAL) { t.connections = t.connections.saturating_add(d); },
        set_a11y_active: |s, a| if let Some(t) = s.kernel.slots.try_untracked(&TERMINAL) { t.a11y_active.set(a); },
        #[cfg(target_arch = "wasm32")]
        blur_find: blur_find_impl,
        speech_generation: speech_generation_impl,
        speech_snapshot: speech_snapshot_impl,
        speech_cursor_row: speech_cursor_row_impl,
        #[cfg(feature = "perf-monitor")]
        estimated_bytes: |s| s.kernel.slots.try_untracked(&TERMINAL).map_or(0, TerminalPane::estimated_bytes),
    }
}

fn init_state_impl(s: &mut App) {
    if s.kernel.slots.try_untracked(&TERMINAL).is_none() {
        s.kernel.slots.insert(&TERMINAL, TerminalPane::default());
    }
    let font_name = rune::Tracked::untracked(&s.settings).terminal_font_name.clone();
    feat::set_custom_font(&font_name);
}

fn render_overlay_impl(s: &App, p: &Pal, cx: &mut Cx<App>, which: TerminalOverlay) -> Vec<El> {
    match which {
        TerminalOverlay::Paste => feat::paste::dialog(s, p, cx),
        TerminalOverlay::Osc8 => feat::osc8::dialog(s, p, cx),
    }
}

fn dismiss_overlay_impl(s: &mut App, tx: &mut Tx, which: TerminalOverlay) {
    match which {
        TerminalOverlay::Paste => feat::paste::answer_paste(s, false, tx),
        TerminalOverlay::Osc8 => feat::osc8::answer(s, false, tx),
    }
}

fn close_session_terminal_tab_impl(s: &mut App, sid: &str, id: &str, tx: &mut Tx) {
    let wk = feat::terminal_workspace_key_for_session(s, sid);
    feat::close_terminal_tab(s, &wk, id, tx);
}

fn write_session_terminal_impl(s: &App, sid: &str, id: &str, bytes: Vec<u8>) {
    let wk = feat::terminal_workspace_key_for_session(s, sid);
    if let Some(tab) = s.kernel.slots.try_get(&TERMINAL).and_then(|t| t.workspaces.get(&wk)).and_then(|w| w.tabs.iter().find(|t| t.id == id)) {
        tab.session.write_bytes(bytes);
    }
}

fn is_quiet_impl(s: &App) -> bool {
    let sl = &s.kernel.slots;
    sl.try_untracked(&TERMINAL).is_none_or(|t| {
        if t.focus_claim.is_pending()
            || t.dirty_flag.load(std::sync::atomic::Ordering::Acquire)
            || t.asked.is_some()
            || !matches!(t.bell, feat::Bell::Quiet)
            || t.renaming.needs_poll()
        {
            return false;
        }
        t.workspaces.is_empty()
            || !sl.try_untracked(&crate::panels::SIDE).is_some_and(|side| side.focus.is_focused())
            || rune::Tracked::untracked(&s.composer).focused
    })
}

#[cfg(target_arch = "wasm32")]
fn blur_find_impl(s: &mut App) -> bool {
    let has = s.kernel.slots.try_untracked(&TERMINAL).is_some_and(|t| {
        t.workspaces.values().any(|ws| ws.tabs.iter().any(|tab| tab.find.as_ref().is_some_and(|e| e.focused)))
    });
    if !has { return false; }
    if let Some(t) = s.kernel.slots.try_get_mut(&TERMINAL) {
        for ws in t.workspaces.values_mut() {
            for tab in &mut ws.tabs {
                if let Some(find) = &mut tab.find { find.focused = false; }
            }
        }
        return true;
    }
    false
}

fn speech_generation_impl(s: &App, wk: &str, id: &str) -> Option<u64> {
    s.kernel.slots.try_untracked(&TERMINAL)?.workspaces.get(wk)?.tabs.iter().find(|t| t.id == id).map(|t| t.session.generation())
}

fn speech_snapshot_impl(s: &App, wk: &str, id: &str) -> Option<SpeechSnap> {
    let snap = s.kernel.slots.try_untracked(&TERMINAL)?.workspaces.get(wk)?.tabs.iter().find(|t| t.id == id)?.session.snapshot();
    Some(SpeechSnap {
        alt_screen: snap.alt_screen,
        at_bottom: snap.scrollbar.at_bottom,
        cursor_row: usize::from(snap.cursor.row),
        rows: snap.screen_rows.iter().map(|r| SpeechRow { id: r.id, content_hash: r.content_hash, trimmed_text: r.trimmed_text().trim().to_owned() }).collect(),
    })
}

fn speech_cursor_row_impl(s: &App, wk: &str, id: &str) -> Option<u128> {
    let snap = s.kernel.slots.try_untracked(&TERMINAL)?.workspaces.get(wk)?.tabs.iter().find(|t| t.id == id)?.session.snapshot();
    snap.screen_rows.get(usize::from(snap.cursor.row)).map(|r| r.id)
}

#[inline]
pub(crate) fn ready_module(s: &App) -> Option<TerminalSurfaceModule> {
    let st = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

pub(crate) fn split_needs_poll(s: &App) -> bool {
    s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT).is_some_and(TerminalSurfaceSplit::needs_poll)
}

#[inline]
pub(crate) fn split_version(s: &App) -> u64 { s.kernel.slots.version(&TERMINAL_SURFACE_SPLIT) }

fn drain_with_opt_tx(s: &mut App, tx: Option<&mut Tx>) {
    match tx { Some(tx) => { poll(s, tx); } None => { poll(s, &mut Tx::default()); } }
}

fn request_load_inner(s: &mut App, action: Option<PendingTerminalAction>, mut tx: Option<&mut Tx>) {
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT);
        if let Some(act) = action { push_bounded(&mut st.pending, act); }
        if st.phase == LoadPhase::Idle { st.phase = LoadPhase::Requested; }
        match tx.as_deref_mut() {
            Some(tx) if st.slot.is_idle() => st.slot.load(tx),
            Some(tx) if st.slot.is_failed() => st.slot.retry(tx),
            _ => false,
        }
    };
    if changed { s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    drain_with_opt_tx(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT).is_some_and(|st| st.slot.value().is_some()) {
        drain_with_opt_tx(s, tx);
    } else {
        wake_app(s);
    }
}

pub(crate) fn ensure_loaded(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_none() { request_load_inner(s, None, Some(tx)); }
}

pub(crate) fn request_load_from_render(s: &App) {
    let should = s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT)
        .is_none_or(|st| st.phase == LoadPhase::Idle && st.slot.is_idle());
    if should { s.later(Box::new(|app: &mut App, tx: &mut Tx| ensure_loaded(app, tx))); }
}

fn retry_load(s: &mut App, tx: &mut Tx) {
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT);
        if st.phase == LoadPhase::Idle { st.phase = LoadPhase::Requested; }
        st.slot.retry(tx)
    };
    if changed { s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT); }
    if s.kernel.slots.try_untracked(&TERMINAL_SURFACE_SPLIT).is_some_and(|st| st.slot.value().is_some()) {
        poll(s, tx);
    }
}

/// Polls the split loader, initializes `TERMINAL` once ready, and drains queued actions.
pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let (changed, became_ready, module, persisted, conns, actions) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT);
        let mut changed = false;
        if st.phase == LoadPhase::Requested && st.slot.is_idle() { changed |= st.slot.load(tx); }
        changed |= st.slot.poll(tx);
        let module = st.slot.value().copied();
        let became_ready = module.is_some() && st.phase != LoadPhase::Initialized;
        if became_ready { st.phase = LoadPhase::Initialized; }
        let persisted = if module.is_some() { st.pending_persisted_server.take() } else { None };
        let conns = if module.is_some() { std::mem::take(&mut st.pending_connections) } else { 0 };
        let actions: Vec<_> = if module.is_some() { st.pending.drain(..).collect() } else { Vec::new() };
        (changed, became_ready, module, persisted, conns, actions)
    };
    if changed || became_ready { s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT); }
    let Some(m) = module else { return changed; };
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
            PendingTerminalAction::Toggle { origin } if origin.matches(s) => (m.toggle_terminal)(s, tx),
            PendingTerminalAction::CreateTab { origin, pane } if origin.matches(s) => (m.create_terminal_tab)(s, pane, tx),
            PendingTerminalAction::FirstTerminal { origin } if origin.matches(s) => (m.first_terminal)(s, tx),
            PendingTerminalAction::Select { origin, sid, id, focus } if origin.matches(s) => (m.select_session_terminal)(s, &sid, &id, focus),
            PendingTerminalAction::OpenAsync { origin, sid, new_terminal, done } => {
                let id = origin.matches(s).then(|| (m.open_terminal_for_session)(s, &sid, new_terminal)).flatten();
                done(id, s.dock_placement().name().to_owned());
            }
            PendingTerminalAction::Adopt { origin, sid, info } if origin.matches(s) => (m.adopt_terminal)(s, &sid, info),
            PendingTerminalAction::EnsureWorkspaceReady { origin, ws_key } if origin.matches(s) => (m.ensure_workspace_ready)(s, &ws_key),
            _ => {}
        }
    }
    changed || became_ready || drained
}

/// Combined tick handler for `"terminal.poll"`.
pub(crate) fn poll_system(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = poll(s, tx);
    if let Some(m) = ready_module(s) { changed |= (m.poll_panel)(s, tx); }
    changed
}

/// Renders the terminal surface through [`LazyView`], showing a loading skeleton until initialized.
pub(crate) fn render_lazy(s: &App, p: &Pal, key: &str, f: impl FnOnce(TerminalSurfaceModule) -> El) -> El {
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

pub(crate) fn flush_persisted() { if let Some(f) = PERSIST_FLUSH.get() { f(); } }
pub(crate) fn set_custom_font_hook(name: &str) { if let Some(f) = SET_CUSTOM_FONT.get() { f(name); } }
pub(crate) fn invalidate_server_shell(s: &App, base: Option<&str>) { if let Some(m) = ready_module(s) { (m.invalidate_server_shell)(s, base); } }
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

pub(crate) fn toggle(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.toggle_terminal)(s, tx); return; }
    let cancelled = s.kernel.slots.try_get_mut_untracked(&TERMINAL_SURFACE_SPLIT).is_some_and(|st| {
        let before = st.pending.len();
        st.pending.retain(|a| !matches!(a, PendingTerminalAction::Toggle { .. }));
        let removed = st.pending.len() != before;
        if removed && st.pending.is_empty() && st.phase == LoadPhase::Requested { st.phase = LoadPhase::Idle; }
        removed
    });
    if cancelled { s.kernel.slots.touch(&TERMINAL_SURFACE_SPLIT); return; }
    let origin = ServerOrigin::capture(s);
    request_load_inner(s, Some(PendingTerminalAction::Toggle { origin }), Some(tx));
}

pub(crate) fn create_tab(s: &mut App, pane: Option<SessionPane>, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.create_terminal_tab)(s, pane, tx); return; }
    let origin = ServerOrigin::capture(s);
    request_load_inner(s, Some(PendingTerminalAction::CreateTab { origin, pane }), Some(tx));
}

pub(crate) fn first_terminal(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.first_terminal)(s, tx); return; }
    let origin = ServerOrigin::capture(s);
    request_load_inner(s, Some(PendingTerminalAction::FirstTerminal { origin }), Some(tx));
}

pub(crate) fn select_session(s: &mut App, sid: &str, id: &str, focus: bool) {
    if let Some(m) = ready_module(s) { (m.select_session_terminal)(s, sid, id, focus); return; }
    let origin = ServerOrigin::capture(s);
    request_load_inner(s, Some(PendingTerminalAction::Select { origin, sid: sid.to_owned(), id: id.to_owned(), focus }), None);
}

pub(crate) fn open_async(s: &mut App, sid: String, new_terminal: bool, tx: &mut Tx, done: OpenAsyncCallback) {
    if let Some(m) = ready_module(s) {
        done((m.open_terminal_for_session)(s, &sid, new_terminal), s.dock_placement().name().to_owned());
        return;
    }
    let origin = ServerOrigin::capture(s);
    request_load_inner(s, Some(PendingTerminalAction::OpenAsync { origin, sid, new_terminal, done }), Some(tx));
}

pub(crate) fn adopt(s: &mut App, sid: &str, info: PersistentPtyInfo) {
    if let Some(m) = ready_module(s) { (m.adopt_terminal)(s, sid, info); return; }
    let origin = ServerOrigin::capture(s);
    request_load_inner(s, Some(PendingTerminalAction::Adopt { origin, sid: sid.to_owned(), info }), None);
}

pub(crate) fn ensure_workspace_ready(s: &mut App, ws_key: &str) {
    if let Some(m) = ready_module(s) { (m.ensure_workspace_ready)(s, ws_key); return; }
    let origin = ServerOrigin::capture(s);
    request_load_inner(s, Some(PendingTerminalAction::EnsureWorkspaceReady { origin, ws_key: ws_key.to_owned() }), None);
}

pub(crate) fn load_persisted(s: &mut App, server_base: &str) {
    if let Some(m) = ready_module(s) { (m.load_persisted_terminals)(s, server_base); return; }
    s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT).pending_persisted_server = Some(server_base.to_owned());
}

pub(crate) fn live_terminals(s: &App) -> Option<(Server, bool)> {
    if s.fixture_run.stage.is_some() { return None; }
    match &*s.source {
        crate::Source::Live { server, allow_send, .. } => Some((server.clone(), !*allow_send)),
        crate::Source::Fixture => None,
    }
}

pub(crate) fn start_terminal(s: &App, sid: &str, title: Option<String>, cwd: Option<String>, command: Option<String>, args: Vec<String>) -> Result<PersistentPtyInfo, String> {
    if let Some(m) = ready_module(s) { return (m.start_terminal)(s, sid, title, cwd, command, args); }
    request_load_from_render(s);
    Err("Terminal is loading; retry once ready".to_owned())
}

pub(crate) fn close_session_tab(s: &mut App, sid: &str, id: &str, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.close_session_terminal_tab)(s, sid, id, tx); }
}
pub(crate) fn write_session(s: &App, sid: &str, id: &str, bytes: Vec<u8>) {
    if let Some(m) = ready_module(s) { (m.write_session_terminal)(s, sid, id, bytes); }
}
pub(crate) fn speech_generation(s: &App, wk: &str, id: &str) -> Option<u64> { ready_module(s).and_then(|m| (m.speech_generation)(s, wk, id)) }
pub(crate) fn speech_snapshot(s: &App, wk: &str, id: &str) -> Option<SpeechSnap> { ready_module(s).and_then(|m| (m.speech_snapshot)(s, wk, id)) }
pub(crate) fn speech_cursor_row(s: &App, wk: &str, id: &str) -> Option<u128> { ready_module(s).and_then(|m| (m.speech_cursor_row)(s, wk, id)) }
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes(s: &App) -> usize { ready_module(s).map_or(0, |m| (m.estimated_bytes)(s)) }

#[inline]
pub(crate) fn sync_or_ready(s: &mut App) -> Option<TerminalSurfaceModule> {
    ready_module(s).or_else(|| { request_load_inner(s, None, None); ready_module(s) })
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
pub(crate) fn close_tab(s: &mut App, wk: &str, id: &str, tx: &mut Tx) { if let Some(m) = ready_module(s) { (m.close_terminal_tab)(s, wk, id, tx); } }
#[inline]
pub(crate) fn ensure_hydrated(s: &mut App, wk: &str) -> bool { sync_or_ready(s).is_some_and(|m| (m.ensure_terminal_workspace_hydrated)(s, wk)) }
#[inline]
pub(crate) fn open_for_session(s: &mut App, sid: &str, new_tab: bool) -> Option<String> { sync_or_ready(s).and_then(|m| (m.open_terminal_for_session)(s, sid, new_tab)) }
#[inline]
pub(crate) fn new_in(s: &mut App, wk: &str) -> Option<String> { sync_or_ready(s).and_then(|m| (m.new_terminal_in)(s, wk)) }
#[inline]
pub(crate) fn poll_panel_only(s: &mut App, tx: &mut Tx) -> bool { ready_module(s).is_some_and(|m| (m.poll_panel)(s, tx)) }