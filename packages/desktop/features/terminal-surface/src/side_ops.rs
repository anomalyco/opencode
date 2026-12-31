//! The terminal as a side panel (Desktop's terminal plugin, `renderer.tsx`): one tab per
//! terminal of the session in the side region's shared strip, grouped so the view stays mounted
//! between them; key and IME dispatch to the terminal that has the keyboard, and the server's
//! `pty.*` events.

use opencode_kit::persistent_pty::parse_persistent_pty_info;
use opencode_ui::keymap::{Bind, overrides, sequence};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Drag, El, Ime, Key, KeyEvent, KeyPlatform, PointerPress, Tx, icon, row, text};
use serde_json::Value;
use opencode_ui::palette::Pal;
use terminal::ScrollOp;

use crate::{
    PaneTarget, TAB_UI, TerminalKeyIntercept, TerminalSurfaceHost, calls, find, grid, input, ops,
    panel_key, paste, persist, poll, rename, touch_keys,
};

/// Every terminal tab's key starts so: `terminal:{pty id}`.
pub const PLUGIN: &str = "terminal";

/// A terminal's label (`TerminalTabLabel`): Desktop's prompt glyph, then its title, at most 160
/// wide; a double-click on the title or the label's own menu renames it in a field over it.
pub fn tab_label<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    id: &str,
    title: &str,
    active: bool,
) -> El {
    let field = {
        #[cfg(target_arch = "wasm32")]
        {
            crate::split_bridge::rename_field::<H>(s, p, id)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            rename::field::<H>(s, p, id)
        }
    };
    let (rename_id, menu_id) = (id.to_owned(), id.to_owned());
    let (drag_key, drag_title) = (panel_key(id), title.to_owned());
    let shown = active && s.is_side_focused();
    with_prefixed_key("terminal-label-", id, |k| row().key(k))
        .gap(6.0)
        .center_y()
        .min_w(0.0)
        .on_secondary_press(move |s: &mut H, press: PointerPress, tx: &mut Tx| {
            #[cfg(target_arch = "wasm32")]
            crate::split_bridge::rename_menu(s, &menu_id, press, tx);
            #[cfg(not(target_arch = "wasm32"))]
            rename::menu(s, &menu_id, press, tx);
        })
        // At the strip's narrowest the glyph gives way with the title, each by its share of
        // their width, as Desktop's `<Icon>` and `truncate` span shrink in their flex row: a
        // 72-wide tab shows a dot and "C…".
        .child(icon(&grid::TERMINAL_ICON, 16.0).shrink().min_w(0.0).color(if active { p.icon } else { p.icon_muted }))
        .child(
            text(title.to_owned())
                .key("terminal-tab-title")
                // `terminal-tab-title` is tabular too (`tabs.css:313`).
                .font(TAB_UI)
                .color(if active { p.text } else { p.muted })
                .truncate()
                .max_w(160.0)
                .shrink()
                .opacity(if field.is_some() { 0.0 } else { 1.0 })
                .on_double_press(move |s: &mut H, tx: &mut Tx| {
                    #[cfg(target_arch = "wasm32")]
                    crate::split_bridge::rename_start(s, &rename_id, rename::Source::Pointer, tx);
                    #[cfg(not(target_arch = "wasm32"))]
                    rename::start(s, &rename_id, rename::Source::Pointer, tx);
                })
                // The title takes the press for its double-click, so it carries the tab's drag too:
                // the whole tab drags, as Desktop's does.
                .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| s.side_tab_gesture(&drag_key, &drag_title, true, shown, d, tx)),
        )
        .children(field)
}

/// Terminal `id` of session `sid` filling a pane `size` big, at `scale` device pixels a point.
pub fn surface<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    sid: &str,
    id: &str,
    size: (f32, f32),
    scale: f32,
    focused: bool,
) -> El {
    s.terminal().painted_dark.set(Some(p.dark));
    let ws_key = ops::terminal_workspace_key_for_session(s, sid);
    // A plugin's stream workspace is not a side-panel tab: it is shown wherever its surface is.
    let shown = s.side_tab_visible(&panel_key(id))
        || s.terminal_untracked().workspaces.get(&ws_key).is_some_and(|ws| ws.plugin_stream);
    grid::render_terminal_pane(s, p, &ws_key, Some(id), size, scale, focused && !s.is_composer_focused(), shown)
}

/// A selected terminal tab selects its terminal, and takes the keyboard unless restored.
pub fn on_focus(host: &mut dyn TerminalSurfaceHost, session_id: &str, tab_id: &str, restored: bool) {
    let wk = ops::terminal_workspace_key_for_session(host, session_id);
    persist::ensure_terminal_workspace_hydrated(host, &wk);
    let needs_select = host
        .terminal_untracked()
        .workspaces
        .get(&wk)
        .is_some_and(|ws| ws.tabs.iter().any(|t| t.id == tab_id) && ws.active.as_deref() != Some(tab_id));
    if needs_select {
        if let Some(ws) = host.terminal_mut().workspaces.get_mut(&wk) {
            ws.tabs.iter().for_each(|t| t.retained.clear_held_keys());
            ws.active = Some(tab_id.to_owned());
        }
        #[cfg(target_arch = "wasm32")]
        crate::split_bridge::cancel_on_tab_change(&wk);
        let _ = touch_keys::reset_ctrl_latch(host);
        persist::queue_terminal_save(host);
    }
    if !restored {
        ops::focus_terminal_surface(host);
    }
}

pub fn poll_panel(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    let renamed = {
        #[cfg(target_arch = "wasm32")]
        {
            crate::split_bridge::rename_poll(host, tx)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            rename::poll(host, tx)
        }
    };
    poll_asked(host, tx) | renamed | poll::poll_terminal(host, tx) | crate::grid::poll_edge_scroll(host, tx)
}

fn close_focused_terminal_tab(host: &mut dyn TerminalSurfaceHost, id: &str, tx: &mut Tx) {
    host.close_side_tab_from_key(&panel_key(id), tx);
    // The keyboard stays somewhere: on the terminal the pane shows next, else back in the
    // prompt, as Desktop's composer takes focus when its terminal closes.
    let h: &dyn TerminalSurfaceHost = &*host;
    match terminal_focus(h).filter(|(_, next)| h.side_tab_visible(&panel_key(next))) {
        Some(_) => tx.focus(grid::SCREEN_KEY, tx.focus_visible()),
        None => tx.focus("prompt", tx.focus_visible()),
    }
}

/// Dispatches terminal-chrome shortcuts invoked via the terminal leader key (`TabClose`,
/// Terminal Find, and OSC 133 prompt jumps).
pub fn dispatch_terminal_leader_chrome(
    host: &mut dyn TerminalSurfaceHost,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    let Some((wk, id)) = terminal_focus(host) else { return false };
    if Bind::TabClose.matches_tx(ev, tx) {
        close_focused_terminal_tab(host, &id, tx);
        return true;
    }
    let m = ev.mods;
    let primary = input::primary_mod(m, tx.key_platform());
    let find_shift_fallback =
        !overrides::is_overridden(Bind::Find) && primary && !m.alt && m.shift && ev.is_command('f');
    if Bind::Find.matches_tx(ev, tx) || find_shift_fallback {
        tx.instant();
        find::open(host, &wk, &id);
        return true;
    }
    if primary
        && !m.alt
        && !m.shift
        && matches!(ev.key, Key::Up | Key::Down)
        && let Some(ws) = host.terminal().workspaces.get(&wk)
        && let Some(tab) = ws.tabs.iter().find(|t| t.id == id)
    {
        tab.session.scroll(ScrollOp::Prompt(if ev.key == Key::Up { -1 } else { 1 }));
        return true;
    }
    false
}

pub fn key_terminal(host: &mut dyn TerminalSurfaceHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    key_terminal_in(host, None, ev, tx)
}

pub(crate) fn key_terminal_in(
    host: &mut dyn TerminalSurfaceHost,
    target: Option<(&str, &str)>,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    // The terminal has the keys only while keyboard focus is on its viewport (which a click, a
    // toggle or Tab puts there): anywhere else, Tab, F6 and typing are that control's, so the
    // keyboard is never trapped in the shell.
    if tx.focused() != Some(grid::SCREEN_KEY) {
        return false;
    }
    let _ = host.terminal_untracked().sync_screen_focus(true);
    let force_send = match host.intercept_terminal_key(ev, tx) {
        TerminalKeyIntercept::Pass => false,
        TerminalKeyIntercept::Consumed => return true,
        TerminalKeyIntercept::SendToTerminal => true,
        TerminalKeyIntercept::SkipTerminal => return false,
    };
    let Some((wk, id)) = target
        .map(|(w, i)| (w.to_owned(), i.to_owned()))
        .or_else(|| terminal_focus(host))
    else {
        return false;
    };
    #[cfg(target_arch = "wasm32")]
    if !force_send
        && opencode_ui::keymap::is_bare_escape(ev, tx)
        && crate::split_bridge::cancel_pending_ephemeral(host, tx)
    {
        return true;
    }
    host.speech_terminal_key(&wk, &id);

    let leader_active = host.terminal_leader_key().is_some();
    let mode = if force_send {
        input::DispatchMode::ForceTerminal
    } else if leader_active {
        input::DispatchMode::LeaderActive
    } else {
        input::DispatchMode::Standard
    };
    let is_fired_chord = sequence::fired_is("").is_some();
    let mac_legacy_logo = tx.key_platform() == KeyPlatform::Mac
        && input::logo_held_on(ev.mods, KeyPlatform::Mac)
        && host
            .terminal()
            .workspaces
            .get(&wk)
            .and_then(|ws| ws.tabs.iter().find(|t| t.id == id))
            .is_some_and(|tab| tab.session.snapshot().kitty_keyboard_flags == 0);

    // ⌘W closes the terminal (Desktop's scoped `terminal.close`); the strip's tab keys stay the strip's.
    // With a terminal leader key active, let Ctrl+W (and Kitty ⌘W) pass straight to the PTY.
    if mode != input::DispatchMode::ForceTerminal && (!leader_active || mac_legacy_logo || is_fired_chord) {
        if Bind::TabClose.matches_tx(ev, tx) {
            close_focused_terminal_tab(host, &id, tx);
            return true;
        }
        if [Bind::PaneTabPrev, Bind::PaneTabNext].iter().any(|b| b.matches_tx(ev, tx)) {
            return false;
        }
    }

    let option_meta = host.terminal_option_meta();
    let plugin_takes_chord = host.plugin_takes_chord(ev, tx);
    let ctrl_latched = if touch_keys::is_bar_active(host) {
        host.terminal().ctrl_latch.is_active()
    } else {
        let _ = touch_keys::reset_ctrl_latch(host);
        false
    };
    let blink = {
        let Some(ws) = host.terminal().workspaces.get(&wk) else { return false };
        let Some(tab) = ws.tabs.iter().find(|t| t.id == id) else { return false };
        let rows = tab.session.snapshot().rows.max(1);
        input::dispatch_key(
            tab,
            tab.backend.fixture_stream().map(|st| (st, ws.directory.as_str())),
            ev,
            input::DispatchCtx {
                viewport_rows: rows,
                option_meta,
                plugin_takes_chord,
                mode,
                ctrl_latched,
            },
            tx,
        )
    };
    match blink {
        input::KeyOutcome::Ignored => false,
        input::KeyOutcome::Consumed => true,
        input::KeyOutcome::OpenFind => {
            find::open(host, &wk, &id);
            true
        }
        input::KeyOutcome::Paste => {
            host.read_clipboard_for_paste(wk, id, tx);
            true
        }
        input::KeyOutcome::ConsumedResetBlink => {
            let now = host.clock();
            host.terminal_mut().reset_blink(now);
            true
        }
        input::KeyOutcome::ConsumedCtrlLatch => {
            let now = host.clock();
            let pane = host.terminal_mut();
            drop(pane.ctrl_latch.step(touch_keys::CtrlEvent::Consume));
            pane.reset_blink(now);
            true
        }
    }
}

fn ws_active_matches(host: &dyn TerminalSurfaceHost, ws_key: &str, tab_id: &str) -> bool {
    host.terminal_untracked()
        .workspaces
        .get(ws_key)
        .and_then(|ws| ws.active.as_deref().or_else(|| ws.tabs.first().map(|t| t.id.as_str())))
        == Some(tab_id)
}

/// Forwards a key-up event as Kitty `KeyAction::Release` when `(ws_key, tab_id)` still owns the
/// press, retains keyboard focus, and has `report_event_types` enabled. Never touches scroll,
/// selection, blink, speech, or the touch-bar `Ctrl` latch, and returns `false` when unhandled so
/// ancestor release listeners (such as dictation hold-to-talk) still observe the event.
pub(crate) fn key_up_terminal_in(
    host: &mut dyn TerminalSurfaceHost,
    ws_key: &str,
    tab_id: &str,
    narrow: bool,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if ops::terminal_tab_untracked(host, ws_key, tab_id)
        .is_none_or(|tab| tab.retained.held_keys_empty())
    {
        return false;
    }
    let focused_here = tx.focused() == Some(grid::SCREEN_KEY)
        && !host.is_window_blurred()
        && if host.is_story_stage() {
            host.terminal_untracked().story.is_focused()
                && ws_key == host.story_workspace_key()
                && ws_active_matches(host, ws_key, tab_id)
        } else if narrow {
            host.narrow_terminal_active()
                && !host.is_composer_focused()
                && ops::active_terminal_workspace_key(host).as_deref() == Some(ws_key)
                && ws_active_matches(host, ws_key, tab_id)
        } else {
            terminal_focus(host).is_some_and(|(wk, id)| wk == ws_key && id == tab_id)
        };
    if !focused_here {
        if let Some(tab) = ops::terminal_tab_untracked(host, ws_key, tab_id) {
            tab.retained.clear_held_keys();
        }
        return false;
    }
    let option_meta = host.terminal_option_meta();
    let platform = tx.key_platform();
    let Some(tab) = ops::terminal_tab_untracked(host, ws_key, tab_id) else {
        return false;
    };
    let Some(ki) = input::take_release_key(tab, ev, option_meta, platform, tx) else {
        return false;
    };
    tab.session.send_key(ki);
    tx.live_only();
    true
}

pub fn ime_terminal(host: &mut dyn TerminalSurfaceHost, ime: &Ime) -> bool {
    if !host.terminal_untracked().is_screen_focused() {
        return false;
    }
    let Some((wk, id)) = terminal_focus(host) else { return false };
    let has_preedit = host
        .terminal()
        .workspaces
        .get(&wk)
        .and_then(|ws| ws.tabs.iter().find(|t| t.id == id))
        .is_some_and(|t| t.preedit.is_some());
    let needs_dispatch = match ime {
        Ime::Preedit(text, ..) => !text.is_empty() || has_preedit,
        Ime::Commit(text) => !text.is_empty(),
        Ime::Disabled => has_preedit,
        _ => false,
    };
    if !needs_dispatch {
        return false;
    }
    host.speech_terminal_key(&wk, &id);
    let ctrl_latched = if touch_keys::is_bar_active(host) {
        host.terminal().ctrl_latch.is_active()
    } else {
        let _ = touch_keys::reset_ctrl_latch(host);
        false
    };
    let now = host.clock();
    let Some(tab) = ops::terminal_tab_mut(host, &wk, &id) else { return false };
    match input::dispatch_ime(tab, ime, ctrl_latched) {
        input::ImeOutcome::Ignored => false,
        input::ImeOutcome::Consumed => {
            host.terminal_mut().reset_blink(now);
            true
        }
        input::ImeOutcome::ConsumedCtrlLatch => {
            let pane = host.terminal_mut();
            drop(pane.ctrl_latch.step(touch_keys::CtrlEvent::Consume));
            pane.reset_blink(now);
            true
        }
        input::ImeOutcome::Paste(text) => {
            if ctrl_latched {
                drop(host.terminal_mut().ctrl_latch.step(touch_keys::CtrlEvent::Consume));
            }
            paste::paste_into_terminal(host, &wk, &id, text, &mut Tx::default());
            true
        }
    }
}

/// Pastes `content` into the terminal that has the keyboard, if one does.
pub fn paste_focused_terminal(
    host: &mut dyn TerminalSurfaceHost,
    content: &rune::ClipboardContent,
    tx: &mut Tx,
) -> bool {
    let text = content.text();
    if text.is_empty() {
        return false;
    }
    // A plugin stream's surface is not a side-strip key, so `terminal_focus` cannot resolve it;
    // while the terminal's screen holds the keyboard, the last plugin viewport that took focus
    // (a key or a press there) is the paste's target.
    let focused = terminal_focus(host).or_else(|| {
        if tx.focused() != Some(grid::SCREEN_KEY) {
            return None;
        }
        let target = host.terminal_untracked().plugin_focus.borrow().clone();
        // The record can outlive the stream (exit, reap, hot reload): paste only where the tab
        // still is, else the paste falls through as it did before.
        target.filter(|(wk, id)| {
            host.terminal_untracked()
                .workspaces
                .get(wk)
                .is_some_and(|ws| ws.tabs.iter().any(|t| t.id == *id))
        })
    });
    let Some((wk, id)) = focused else {
        return false;
    };
    paste::paste_into_terminal(host, &wk, &id, text.to_owned(), tx);
    true
}

/// The terminal that has the keyboard: the one the focused pane shows (or the active narrow
/// mobile terminal while the narrow Terminal view is live), while on screen and the composer
/// isn't focused.
pub fn terminal_focus(host: &dyn TerminalSurfaceHost) -> Option<(String, String)> {
    if !host.is_side_focused() || host.is_composer_focused() {
        return None;
    }
    let sid = host.active_session_id()?;
    let wk = ops::terminal_workspace_key_for_session(host, sid);
    if let Some(key) = host.focused_pane_shown_tab() {
        let id = key.strip_prefix(PLUGIN)?.strip_prefix(':')?;
        return Some((wk, id.to_owned()));
    }
    if !host.narrow_terminal_active() {
        return None;
    }
    let ws = host.terminal_untracked().workspaces.get(&wk)?;
    let id = ws.active.as_deref().or_else(|| ws.tabs.first().map(|t| t.id.as_str()))?;
    Some((wk, id.to_owned()))
}

/// A terminal asked for (a toggle, a new tab, a plugin's open) before the server listed its
/// session (`ops::waits_for_folder`). It's done once the session is listed, while the page
/// still shows that session; the newest ask replaces an older one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Toggle { server: String, session: String },
    Create { server: String, session: String, pane: Option<PaneTarget> },
    Open { server: String, session: String, new_tab: bool },
    /// A terminal when the session has none (the narrow window's Terminal view).
    First { server: String, session: String },
}

/// Does the terminal asked for while its session wasn't listed, now that it is; forgets it
/// when the page moved to another session or server.
pub fn poll_asked(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    let Some(asked) = host.terminal_untracked().asked.clone() else { return false };
    let (Asked::Toggle { server, session }
    | Asked::Create { server, session, .. }
    | Asked::Open { server, session, .. }
    | Asked::First { server, session }) = &asked;
    if !host.is_checked_out_server_routed()
        || server.as_str() != ops::server_id_str(host)
        || host.active_session_id() != Some(session.as_str())
    {
        host.terminal_mut().asked = None;
        return false;
    }
    if ops::waits_for_folder(host, session) || calls::listing(host, &ops::terminal_workspace_key_for_session(host, session)) {
        return false;
    }
    host.terminal_mut().asked = None;
    match asked {
        Asked::Toggle { .. } => toggle_terminal(host, tx),
        Asked::Create { pane, .. } => create_terminal_tab(host, pane, tx),
        Asked::Open { session, new_tab, .. } => drop(ops::open_terminal_for_session(host, &session, new_tab)),
        Asked::First { .. } => first_terminal(host, tx),
    }
    true
}

/// Starts the routed session's first terminal when it has none and this window may (the narrow
/// window's Terminal view); with its terminals still being listed, once they are.
pub fn first_terminal(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    let wk = ops::terminal_workspace_key_for_session(host, &sid);
    if !ops::waits_for_folder(host, &sid) {
        persist::ensure_terminal_workspace_hydrated(host, &wk);
    }
    if ops::waits_for_folder(host, &sid) || calls::listing(host, &wk) {
        let server = ops::server_id_str(host).to_owned();
        host.terminal_mut().asked = Some(Asked::First { server, session: sid });
        return;
    }
    let empty = host.terminal().workspaces.get(&wk).is_none_or(|w| w.tabs.is_empty() && w.failure.is_none());
    if empty && ops::live_terminals(host).is_some_and(|(_, observer)| !observer) {
        create_terminal_tab(host, None, tx);
    }
}

/// Starts a terminal in the routed session and opens its tab, in `pane` or beside its other
/// terminals (Desktop's `create`).
pub fn create_terminal_tab(host: &mut dyn TerminalSurfaceHost, pane: Option<PaneTarget>, tx: &mut Tx) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    if ops::waits_for_folder(host, &sid) {
        let server = ops::server_id_str(host).to_owned();
        host.terminal_mut().asked = Some(Asked::Create { server, session: sid, pane });
        return;
    }
    let wk = ops::terminal_workspace_key_for_session(host, &sid);
    persist::ensure_terminal_workspace_hydrated(host, &wk);
    // Its number comes from the terminals it has: asked again when the server has listed them.
    if calls::listing(host, &wk) {
        let server = ops::server_id_str(host).to_owned();
        host.terminal_mut().asked = Some(Asked::Create { server, session: sid, pane });
        return;
    }
    // On a live server its tab shows when the server has started it (`calls::After::Pane`).
    let after = calls::After::Pane { session: sid.clone(), pane };
    let Some(id) = ops::new_terminal_in(host, &wk, after) else { return };
    let key = panel_key(&id);
    host.show_pane_tab(&sid, &key, pane, tx);
    ops::focus_terminal_surface(host);
}

/// `terminal.toggle` (⌃`): a new terminal when the session has none; its active terminal's
/// pane hides while that tab shows; otherwise the tab opens and shows.
pub fn toggle_terminal(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    if ops::waits_for_folder(host, &sid) {
        let server = ops::server_id_str(host).to_owned();
        host.terminal_mut().asked = Some(Asked::Toggle { server, session: sid });
        return;
    }
    let wk = ops::terminal_workspace_key_for_session(host, &sid);
    persist::ensure_terminal_workspace_hydrated(host, &wk);
    // Whether it has a terminal to show isn't known yet: asked again when the server has listed them.
    if calls::listing(host, &wk) {
        let server = ops::server_id_str(host).to_owned();
        host.terminal_mut().asked = Some(Asked::Toggle { server, session: sid });
        return;
    }
    let active = host
        .terminal()
        .workspaces
        .get(&wk)
        .and_then(|ws| ws.active.clone().or_else(|| ws.tabs.first().map(|t| t.id.clone())));
    let Some(id) = active else {
        return create_terminal_tab(host, None, tx);
    };
    let key = panel_key(&id);
    if host.side_tab_visible(&key) {
        return host.hide_side_tab(&key, tx);
    }
    ops::select_terminal_tab(host, &wk, &id);
    host.show_pane_tab(&sid, &key, None, tx);
    ops::focus_terminal_surface(host);
}

/// Handles server SSE `persistent-pty.*`, `pty.exited`, and `pty.updated` events (`packages/schema/src/pty.ts`).
pub fn apply_pty_event(host: &mut dyn TerminalSurfaceHost, ty: &str, data: &Value) -> bool {
    let terminal = if data["terminal"].is_object() { &data["terminal"] } else { &data["properties"]["terminal"] };
    match ty {
        // Another client's terminal joins the session's strip at the end.
        "persistent-pty.added" => {
            let Some(info) = parse_persistent_pty_info(terminal) else { return false };
            let wk = ops::terminal_workspace_key_for_session(host, &info.session_id);
            let Some((srv, _)) = ops::live_terminals(host) else { return false };
            let known = host.terminal().workspaces.get(&wk).map(|ws| ws.tabs.iter().any(|t| t.id == info.id));
            if known != Some(false) {
                return false;
            }
            let Ok(tab) = ops::persistent_tab(host, srv, info) else { return false };
            if let Some(ws) = host.terminal_mut().workspaces.get_mut(&wk) {
                ws.failure = None;
                ws.active.get_or_insert_with(|| tab.id.clone());
                ws.tabs.push(tab);
            }
            true
        }
        "persistent-pty.removed" => {
            let id = data["ptyID"].as_str().or_else(|| data["properties"]["ptyID"].as_str()).unwrap_or_default();
            !id.is_empty() && remove_exited_pty(host, id)
        }
        "persistent-pty.updated" => {
            let Some(info) = parse_persistent_pty_info(terminal) else { return false };
            let custom = info.user_title.is_some();
            let next_title = info
                .user_title
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| (!info.title.is_empty()).then_some(info.title.as_str()));
            let tab_changes = |tab: &crate::TerminalTab| {
                tab.id == info.id
                    && (next_title.is_some_and(|t| tab.title != t) || tab.custom_title != custom)
            };
            let has_match = {
                let srv = ops::server_id_str(host);
                host.terminal_untracked().workspaces.iter().any(|(wk, ws)| {
                    wk_matches_server(wk, srv) && ws.tabs.iter().any(&tab_changes)
                })
            };
            if !has_match {
                return false;
            }
            let srv = ops::server_id_str(host).to_owned();
            let mut changed = false;
            for (wk, ws) in &mut host.terminal_mut().workspaces {
                if !wk_matches_server(wk, &srv) {
                    continue;
                }
                for tab in &mut ws.tabs {
                    if tab_changes(tab) {
                        if let Some(title) = next_title
                            && tab.title != title
                        {
                            title.clone_into(&mut tab.title);
                        }
                        tab.custom_title = custom;
                        changed = true;
                    }
                }
            }
            changed
        }
        "pty.exited" => {
            let Some(pty_id) = data["id"]
                .as_str()
                .or_else(|| data["properties"]["id"].as_str())
                .filter(|s| !s.is_empty())
            else {
                return false;
            };
            remove_exited_pty(host, pty_id)
        }
        "pty.updated" => {
            let info = if data["info"].is_object() { &data["info"] } else { &data["properties"]["info"] };
            let Some(pty_id) = info["id"].as_str().filter(|s| !s.is_empty()) else {
                return false;
            };
            let Some(new_title) = info["title"].as_str().filter(|s| !s.is_empty()) else {
                return false;
            };
            let has_match = {
                let srv = ops::server_id_str(host);
                host.terminal_untracked().workspaces.iter().any(|(wk, ws)| {
                    wk_matches_server(wk, srv)
                        && ws.tabs.iter().any(|tab| tab.id == pty_id && tab.title != new_title)
                })
            };
            if !has_match {
                return false;
            }
            let srv = ops::server_id_str(host).to_owned();
            let mut changed = false;
            for (wk, ws) in &mut host.terminal_mut().workspaces {
                if !wk_matches_server(wk, &srv) {
                    continue;
                }
                for tab in &mut ws.tabs {
                    if tab.id == pty_id && tab.title != new_title {
                        new_title.clone_into(&mut tab.title);
                        changed = true;
                    }
                }
            }
            if changed {
                persist::queue_terminal_save(host);
            }
            changed
        }
        _ => false,
    }
}

#[inline]
fn wk_matches_server(wk: &str, srv: &str) -> bool {
    wk.split_once('\0').is_some_and(|(s, _)| s == srv)
}

pub(crate) fn remove_exited_pty(host: &mut dyn TerminalSurfaceHost, pty_id: &str) -> bool {
    remove_exited_pty_in(host, None, pty_id)
}

pub(crate) fn remove_exited_pty_in(host: &mut dyn TerminalSurfaceHost, wk: Option<&str>, pty_id: &str) -> bool {
    let has_match = {
        let srv = ops::server_id_str(host);
        let matches = |k: &str| wk.map_or_else(|| wk_matches_server(k, srv), |target| k == target);
        let pane = host.terminal_untracked();
        pane.workspaces.iter().any(|(k, ws)| matches(k) && ws.tabs.iter().any(|t| t.id == pty_id))
            || pane.stored.iter().any(|(k, sw)| matches(k) && sw.all.iter().any(|p| p.id == pty_id))
    };
    if !has_match {
        return false;
    }
    let track_latch = host.terminal_untracked().ctrl_latch.is_active()
        && (host.is_story_stage() || host.is_checked_out_server_routed());
    let active_ws = track_latch.then(|| ops::active_terminal_workspace_key(host)).flatten();
    let focused_pane_shown = active_ws.as_ref().and_then(|_| host.focused_pane_shown_tab());
    let srv = wk.is_none().then(|| ops::server_id_str(host).to_owned());
    let matches = |k: &str| match (wk, srv.as_deref()) {
        (Some(target), _) => k == target,
        (None, Some(srv)) => wk_matches_server(k, srv),
        (None, None) => false,
    };
    let mut removed = false;
    let mut affected_active = false;
    {
        let pane = host.terminal_mut();
        for (k, ws) in &mut pane.workspaces {
            if !matches(k) {
                continue;
            }
            if let Some(idx) = ws.tabs.iter().position(|t| t.id == pty_id) {
                let was_active = ws.active.as_deref() == Some(pty_id);
                let was_effective_active = was_active || (ws.active.is_none() && idx == 0);
                if active_ws.as_deref() == Some(k.as_str())
                    && match focused_pane_shown.as_deref() {
                        Some(key) => key.strip_prefix(PLUGIN).and_then(|r| r.strip_prefix(':')) == Some(pty_id),
                        None => was_effective_active,
                    }
                {
                    affected_active = true;
                }
                ws.tabs.remove(idx);
                #[cfg(target_arch = "wasm32")]
                if was_effective_active {
                    crate::split_bridge::cancel_on_tab_change(k);
                } else {
                    crate::split_bridge::cancel_for_tab(k, pty_id);
                }
                if was_active {
                    ws.active = if idx > 0 {
                        ws.tabs.get(idx - 1).map(|t| t.id.clone())
                    } else {
                        ws.tabs.first().map(|t| t.id.clone())
                    };
                }
                removed = true;
            }
        }
        for (k, sw) in &mut pane.stored {
            if !matches(k) {
                continue;
            }
            if let Some(idx) = sw.all.iter().position(|p| p.id == pty_id) {
                sw.all.remove(idx);
                if sw.active.as_deref() == Some(pty_id) {
                    sw.active = sw.all.first().map(|p| p.id.clone());
                }
                removed = true;
            }
        }
    }

    // An exited terminal's tab leaves the strip with the panel's listing (it's transient).
    if removed {
        if affected_active {
            let _ = touch_keys::reset_ctrl_latch(host);
        }
        crate::grid::evict_tab_rows(pty_id);
        // A plugin stream's exit leaves its workspace empty; nothing else would remove it.
        ops::prune_empty_plugin_workspaces(host);
        if wk.is_none_or(|k| wk_matches_server(k, ops::server_id_str(host))) {
            persist::queue_terminal_save(host);
        }
    }
    removed
}
