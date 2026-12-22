//! `Copy` vtable and chunk-side helpers for the `terminal_surface` Wasm split chunk.

use opencode_feature_terminal_surface as feat;
#[cfg(any(not(all(target_arch = "wasm32", rune_wasm_split)), feature = "perf-monitor"))]
use opencode_feature_terminal_surface::TerminalPane;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_feature_terminal_surface::calls;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_kit::persistent_pty::PersistentPtyInfo;
use opencode_plugin_spec::TerminalInfo;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use rune::Waker;
use rune::{Cx, El, Ime, KeyEvent, Tx};
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use serde_json::Value;
use session_view::palette::Pal;

use super::super::{TERMINAL, from_session_pane};
use super::{SpeechRow, SpeechSnap, TerminalOverlay, register_global_hooks};
use crate::App;
use crate::panels::SessionPane;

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
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) invalidate_server_shell: fn(&App, Option<&str>),
    pub(crate) dispatch_leader_chrome: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) select_session_terminal: fn(&mut App, &str, &str, bool),
    pub(crate) open_terminal_for_session: fn(&mut App, &str, bool) -> Option<String>,
    pub(crate) focus_terminal_surface: fn(&mut App),
    pub(crate) select_terminal_tab: fn(&mut App, &str, &str),
    pub(crate) select_adjacent_terminal_tab: fn(&mut App, &str, i32, &mut Tx) -> bool,
    pub(crate) close_terminal_tab: fn(&mut App, &str, &str, &mut Tx),
    pub(crate) close_session_terminal_tab: fn(&mut App, &str, &str, &mut Tx),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) write_session_terminal: fn(&App, &str, &str, Vec<u8>),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) start_terminal: fn(&App, &str, Option<String>, Option<String>, Option<String>, Vec<String>) -> Result<PersistentPtyInfo, String>,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) adopt_terminal: fn(&mut App, &str, PersistentPtyInfo),
    pub(crate) terminal_focus: fn(&App) -> Option<(String, String)>,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) terminal_waker: fn(&App) -> Waker,
    pub(crate) toggle_terminal: fn(&mut App, &mut Tx),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) apply_pty_event: fn(&mut App, &str, &Value) -> bool,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) load_persisted_terminals: fn(&mut App, &str),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) queue_terminal_save: fn(&mut App),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) ensure_terminal_workspace_hydrated: fn(&mut App, &str) -> bool,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) ensure_workspace_ready: fn(&mut App, &str),
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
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
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) bump_connections: fn(&mut App, u32),
    pub(crate) set_a11y_active: fn(&App, bool),
    pub(crate) clear_held_keys: fn(&App),
    #[cfg(target_arch = "wasm32")]
    pub(crate) blur_find: fn(&mut App) -> bool,
    pub(crate) speech_generation: fn(&App, &str, &str) -> Option<u64>,
    pub(crate) speech_snapshot: fn(&App, &str, &str) -> Option<SpeechSnap>,
    pub(crate) speech_cursor_row: fn(&App, &str, &str) -> Option<u128>,
    #[cfg(feature = "perf-monitor")]
    pub(crate) estimated_bytes: fn(&App) -> usize,
}


pub(super) fn build() -> TerminalSurfaceModule {
    register_global_hooks();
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
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        invalidate_server_shell: |s, base| calls::invalidate_server_shell(s, base),
        dispatch_leader_chrome: |s, ev, tx| feat::dispatch_terminal_leader_chrome(s, ev, tx),
        select_session_terminal: |s, sid, id, focus| feat::select_session_terminal(s, sid, id, focus),
        open_terminal_for_session: |s, sid, new_tab| feat::open_terminal_for_session(s, sid, new_tab),
        focus_terminal_surface: |s| feat::focus_terminal_surface(s),
        select_terminal_tab: |s, wk, id| feat::select_terminal_tab(s, wk, id),
        select_adjacent_terminal_tab: |s, wk, off, tx| feat::select_adjacent_terminal_tab(s, wk, off, tx),
        close_terminal_tab: |s, wk, id, tx| feat::close_terminal_tab(s, wk, id, tx),
        close_session_terminal_tab: close_session_terminal_tab_impl,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        write_session_terminal: write_session_terminal_impl,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        start_terminal: |s, sid, title, cwd, cmd, args| feat::start_terminal(s, sid, title, cwd, cmd, args),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        adopt_terminal: |s, sid, info| feat::adopt_terminal(s, sid, info),
        terminal_focus: |s| feat::terminal_focus(s),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        terminal_waker: |s| feat::terminal_waker(s),
        toggle_terminal: |s, tx| feat::toggle_terminal(s, tx),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        apply_pty_event: |s, ty, data| feat::apply_pty_event(s, ty, data),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        load_persisted_terminals: |s, base| feat::load_persisted_terminals(s, base),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        queue_terminal_save: |s| feat::queue_terminal_save(s),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        ensure_terminal_workspace_hydrated: |s, wk| feat::ensure_terminal_workspace_hydrated(s, wk),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        ensure_workspace_ready: |s, wk| feat::ensure_workspace_ready(s, wk, calls::After::Nothing),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        new_terminal_in: |s, wk| feat::new_terminal_in(s, wk, calls::After::Nothing),
        create_terminal_tab: |s, pane, tx| feat::create_terminal_tab(s, pane.map(from_session_pane), tx),
        first_terminal: |s, tx| feat::side_ops::first_terminal(s, tx),
        list_terminals: crate::plugin_host::native::terminal::list_impl,
        terminal_title: crate::plugin_host::native::terminal::title_impl,
        terminal_running: crate::plugin_host::native::terminal::running_impl,
        version: crate::plugin_host::native::terminal::version_impl,
        screen_version: screen_version_impl,
        is_quiet: is_quiet_impl,
        is_dirty: |s| s.kernel.slots.try_untracked(&TERMINAL).is_some_and(|t| t.dirty_flag.load(std::sync::atomic::Ordering::Acquire)),
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        bump_connections: |s, d| if let Some(t) = s.kernel.slots.try_get_mut(&TERMINAL) { t.connections = t.connections.saturating_add(d); },
        set_a11y_active: |s, a| if let Some(t) = s.kernel.slots.try_untracked(&TERMINAL) { t.a11y_active.set(a); },
        clear_held_keys: |s| if let Some(t) = s.kernel.slots.try_untracked(&TERMINAL) { t.clear_held_keys(); },
        #[cfg(target_arch = "wasm32")]
        blur_find: blur_find_impl,
        speech_generation: speech_generation_impl,
        speech_snapshot: speech_snapshot_impl,
        speech_cursor_row: speech_cursor_row_impl,
        #[cfg(feature = "perf-monitor")]
        estimated_bytes: |s| s.kernel.slots.try_untracked(&TERMINAL).map_or(0, TerminalPane::estimated_bytes),
    }
}

/// Builds a headless [`TerminalSurfaceModule`] backed by `terminal_pty` (called solely inside
/// `#[rune::split("terminal_pty")]`) so plugin `list`/`title`/`running`/`version` queries stay
/// live without linking `terminal_surface`'s Ghostty UI modules.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn headless_from_pty(
    close_tab: fn(&mut App, &str, &str, &mut Tx),
    close_session_tab: fn(&mut App, &str, &str, &mut Tx),
    is_quiet: fn(&App) -> bool,
    is_dirty: fn(&App) -> bool,
) -> TerminalSurfaceModule {
    TerminalSurfaceModule {
        init_state: |_| {},
        poll_panel: |_, _| false,
        key_terminal: |_, _, _| false,
        ime_terminal: |_, _| false,
        render_overlay: |_, _, _, _| Vec::new(),
        dismiss_overlay: |_, _, _| {},
        render_surface: |_, _, _, _, _, _, _| rune::el(),
        render_narrow: |_, _, _| rune::el(),
        render_tab_label: |_, p, _, title, sel| {
            rune::text(title.to_owned())
                .font(crate::view::UI_SMALL)
                .color(if sel { p.text } else { p.muted })
                .truncate()
        },
        dispatch_leader_chrome: |_, _, _| false,
        select_session_terminal: |_, _, _, _| {},
        open_terminal_for_session: |_, _, _| None,
        focus_terminal_surface: |_| {},
        select_terminal_tab: |_, _, _| {},
        select_adjacent_terminal_tab: |_, _, _, _| false,
        close_terminal_tab: close_tab,
        close_session_terminal_tab: close_session_tab,
        terminal_focus: |_| None,
        toggle_terminal: |_, _| {},
        create_terminal_tab: |_, _, _| {},
        first_terminal: |_, _| {},
        list_terminals: crate::plugin_host::native::terminal::list_impl,
        terminal_title: crate::plugin_host::native::terminal::title_impl,
        terminal_running: crate::plugin_host::native::terminal::running_impl,
        version: crate::plugin_host::native::terminal::version_impl,
        screen_version: |s, session| {
            crate::plugin_host::native::terminal::version_impl(s, session)
                ^ super::split_version(s).rotate_left(17)
        },
        is_quiet,
        is_dirty,
        set_a11y_active: |_, _| {},
        clear_held_keys: |_| {},
        blur_find: |_| false,
        speech_generation: |_, _, _| None,
        speech_snapshot: |_, _, _| None,
        speech_cursor_row: |_, _, _| None,
        #[cfg(feature = "perf-monitor")]
        estimated_bytes: |_| 0,
    }
}

fn init_state_impl(s: &mut App) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    if s.kernel.slots.try_untracked(&TERMINAL).is_none() {
        s.kernel.slots.insert(&TERMINAL, TerminalPane::default());
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(t) = s.kernel.slots.try_untracked(&TERMINAL) {
        t.dirty_flag.store(true, std::sync::atomic::Ordering::Release);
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

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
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

fn screen_version_impl(s: &App, session: &str) -> u64 {
    let base = crate::plugin_host::native::terminal::screen_version_impl(s, session);
    #[cfg(target_arch = "wasm32")]
    {
        base ^ feat::split_bridge::version().wrapping_mul(0x9e37_79b9_7f4a_7c15)
    }
    #[cfg(not(target_arch = "wasm32"))]
    base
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
