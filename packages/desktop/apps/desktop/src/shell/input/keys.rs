use rune::{Key, KeyEvent, Tx};

use crate::pickers::PickerHost as _;
use crate::{App, Route, knobs};

pub(crate) fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let perf_spans = crate::shell::perf::active_span_handle(s);
    crate::shell::perf::spans::record_opt(
        perf_spans.as_ref(),
        crate::shell::perf::spans::INPUT_ON_KEY,
        Some("input.on_key"),
        || on_key_inner(s, ev, tx) || browser_page_modifier(s, ev, tx),
    )
}

/// A Shift, Control, Option or Command pressed on its own goes to the browser page that has the
/// keyboard: Rune offers a lone modifier's press to the window, not to the focused surface.
#[cfg(not(target_arch = "wasm32"))]
fn browser_page_modifier(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    matches!(ev.key, Key::Modifier { pressed: true, .. })
        && tx.focused() == Some("browser-surface")
        && s.workspace_panes.browser.host.surface_modifier_down("browser-surface", ev, tx)
}

#[cfg(target_arch = "wasm32")]
fn browser_page_modifier(_: &mut App, _: &KeyEvent, _: &mut Tx) -> bool {
    false
}

fn on_key_inner(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // A key chord in progress, or one this key starts, takes the key before anything else
    // (`createAppKeymap` reads keys on the document, in the capture phase).
    if crate::key_sequence::window_key(s, ev, tx) {
        return true;
    }
    if s.settings_is_capturing() && s.settings_key(ev, tx) {
        return true;
    }
    crate::tab_hints::key_down(s, ev, tx);
    // A key before the after-frame turn still finds the dormant built-ins' shortcuts.
    crate::plugin_host::doze_owed(s);
    if !yields_to_layout_text(ev, tx) {
        crate::status_toast::hotkey(s, ev, tx);
    }
    // A key from inside the side region (something there has the keyboard) wakes its tab's label.
    if s.kernel.slots.get(&crate::panels::SIDE).focus.is_quiet() && tx.focused().is_some() && !s.composer.focused {
        s.kernel.slots.get_mut(&crate::panels::SIDE).focus.wake_on_key();
    }
    if overlays_and_shortcuts(s, ev, tx, true) || global(s, ev, tx) {
        return true;
    }
    // ⌘Z and ⇧⌘Z that no text field took bring archives back and send them again.
    if crate::undo::key(s, ev, tx) {
        return true;
    }
    if ev.key == Key::Escape {
        return !is_bare_escape(ev, tx) && crate::escape::key(s, ev, tx);
    }
    if handoff_turn_heading_caret_key(s, ev, tx) {
        return true;
    }
    match &ev.key {
        // Unmodified Page Up and Page Down page the timeline wherever the pointer and focus are,
        // as a chat pages its messages from the composer; modified page keys and active IME
        // composition keep their native meaning (`session/composer/region.tsx:174-184`).
        Key::PageUp | Key::PageDown
            if !(ev.mods.shift || ev.mods.cmd || ev.mods.alt || ev.mods.ctrl) && !s.composer.is_composing() =>
        {
            match &*s.route {
                Route::Session { id, .. } => {
                    tx.scroll_page(format!("scroll-{id}"), if ev.key == Key::PageDown { 1 } else { -1 });
                    true
                }
                _ => false,
            }
        }
        Key::Up | Key::Down if assistive_arrow_key(s, ev, tx) => true,
        _ => crate::type_to_compose::key(s, ev, tx),
    }
}

/// Hands native caret-navigation keys from a focused assistive `turn-heading` to the enclosing
/// `timeline` caret-browsing host, placing the caret on the heading's mounted `text` child so
/// focus does not escape to an unrelated control and the caret does not reset to the top.
fn handoff_turn_heading_caret_key(s: &App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if cfg!(target_arch = "wasm32")
        || !crate::speech::assistive_active(s, tx)
        || tx.key_modifier_state().hyper()
        || tx.key_modifier_state().xkb_meta()
        || tx.focused() != Some("turn-heading")
        || covers_input(s)
    {
        return false;
    }
    let cmd = ev.edit_command_on(tx.key_platform());
    if cmd == Some('a') {
        tx.select_all_text("timeline");
        tx.focus("timeline", true);
        return true;
    }
    if !is_caret_key(ev, tx) || cmd == Some('c') || matches!(&ev.key, Key::Command('c')) {
        return false;
    }
    if let Some(text_path) = tx.focused_path().map(|p| format!("{p}/text")) {
        tx.select_text(text_path, 0..0);
    }
    tx.focus("timeline", true);
    true
}

/// Runs on the timeline's scroll viewport ahead of Rune's `caret_browse_key` when the chat
/// timeline holds focus (`tx.focused() == Some("timeline")`). Intercepts only keys that
/// `caret_browse_key` would otherwise consume so active overlays and window shortcuts (such as
/// `Alt+Up/Down`, `Alt+Home`, `Mod+Alt+Left/Right`) win while caret/selection keys
/// (`Shift+Arrow*`, `Arrow*`, `Home`/`End`, `PageUp`/`PageDown`, `Cmd/Ctrl+A/C`) reach Rune.
pub(crate) fn timeline_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if tx.focused() != Some("timeline") || !is_caret_key(ev, tx) {
        return false;
    }
    let perf_spans = crate::shell::perf::active_span_handle(s);
    crate::shell::perf::spans::record_opt(
        perf_spans.as_ref(),
        crate::shell::perf::spans::INPUT_ON_KEY,
        Some("input.timeline_key"),
        || {
            if crate::key_sequence::window_key(s, ev, tx) {
                return true;
            }
            if s.settings_is_capturing() && s.settings_key(ev, tx) {
                return true;
            }
            crate::tab_hints::key_down(s, ev, tx);
            crate::plugin_host::doze_owed(s);
            overlays_and_shortcuts(s, ev, tx, false) || global(s, ev, tx)
        },
    )
}

fn is_caret_key(ev: &KeyEvent, tx: &Tx) -> bool {
    matches!(
        &ev.key,
        Key::Left
            | Key::Right
            | Key::Up
            | Key::Down
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown
            | Key::Command('a' | 'c')
    ) || (!tx.key_modifier_state().hyper() && !tx.key_modifier_state().xkb_meta() && ev.edit_command_on(tx.key_platform()) == Some('c'))
        || matches!(ev.control_binding(), Some('a' | 'b' | 'e' | 'f' | 'p' | 'n'))
}

/// A popover can leave focus in an editor and decline a shortcut. That does
/// not give the microphone underneath it permission to take the shortcut.
pub(crate) fn covers_input(s: &App) -> bool {
    covers_input_inner(s, false)
}

fn covers_input_inner(s: &App, allow_settings_overlay: bool) -> bool {
    let other_overlay = if allow_settings_overlay {
        s.kernel.overlays.entries().iter().any(|e| e.id != crate::settings::OVERLAY_ID)
    } else {
        !s.kernel.overlays.is_empty()
    };
    s.popup.is_open()
        || s.plugins.overlay.is_open()
        || other_overlay
        || (!s.dock_shown() && s.kernel.slots.get(&crate::suggestions::SUGGEST).state.is_open())
        || s.pickers().open().is_some()
        || s.kernel.slots.get(&crate::add_menu::ADD_MENU).open()
        || (s.narrow() && (s.layout.narrow.tabs.is_open() || s.layout.narrow.more.is_open()))
}

/// The prompt and both question fields can keep focus under a popup. Dispatch
/// those keys in window order, without running window accelerators on plain typing.
pub(crate) fn field_overlay_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    (ev.key == Key::Escape || s.diag.knobs.open || covers_input(s) || crate::keymap::Bind::Dictate.matches_tx(ev, tx))
        && overlay_key(s, ev, tx)
}

fn overlay_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Every declared key band in `overlays::key_band::ALL` must be dispatched below.
    const _: () = assert!(crate::overlays::key_band::ALL.len() == 4);
    let overlays = s.kernel.overlay_dispatcher.clone();
    overlays.handle_key_band(crate::overlays::key_band::POPUP, s, ev, tx)
        || overlays.handle_key_band(crate::overlays::key_band::MODAL, s, ev, tx)
        || crate::glitch::key(s, ev, tx)
        || crate::demo::key(s, ev, tx)
        || overlays.handle_key_band(crate::overlays::key_band::MID, s, ev, tx)
        || knobs::key(s, ev, tx)
        || overlays.handle_key_band(crate::overlays::key_band::LOW, s, ev, tx)
        || (s.kernel.slots.get(&crate::add_menu::ADD_MENU).open() && s.add_key(ev, tx))
        || (s.pickers().open().is_some() && s.picker_key(ev, tx))
        || (!s.kernel.overlays.is_empty() && ev.key == Key::Escape && crate::escape::key(s, ev, tx))
}

fn overlays_and_shortcuts(s: &mut App, ev: &KeyEvent, tx: &mut Tx, include_panels: bool) -> bool {
    let bare_escape = is_bare_escape(ev, tx);
    if overlay_key(s, ev, tx)
        || (ev.key == Key::Escape && !s.dock_shown() && s.suggest_key(ev, tx))
        || ((!bare_escape || crate::dictation::is_active(s)) && crate::dictation::key(s, ev, tx))
    {
        return true;
    }
    if bare_escape {
        // Dismiss open panel menus/find bars and active questions, then page-level escape layers
        // (including `escape.permission`), strictly before user-overridable panel, add-menu,
        // draft-location, and window shortcuts. `add_key` still exits shell mode when the composer
        // is focused (its `file.attach` shortcut ignores bare Escape).
        return (include_panels && s.panels_escape_key(ev, tx))
            || (include_panels && s.opening.is_none() && s.question_key(ev, tx))
            || crate::escape::key(s, ev, tx)
            || s.add_key(ev, tx);
    }
    (include_panels && s.panels_key(ev, tx))
        || (include_panels && s.opening.is_none() && s.question_key(ev, tx))
        || s.add_key(ev, tx)
        || s.draft_location_key(ev, tx)
        || crate::shortcuts::run_window_accelerators(s, ev, tx)
        || s.shortcut_without_dictation(ev, tx)
        || (!yields_to_layout_text(ev, tx)
            && s.pickers().open().is_none()
            && !s.settings_open()
            && s.has_composer()
            && s.picker_key(ev, tx))
}

/// Dispatches a shortcut invoked after the terminal leader key: overlays, panel/window shortcuts,
/// global shortcuts, and undo — never falling back to `type_to_compose` or `escape`.
pub(crate) fn on_key_from_leader(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    crate::plugin_host::doze_owed(s);
    crate::status_toast::hotkey(s, ev, tx);
    overlays_and_shortcuts(s, ev, tx, true) || global(s, ev, tx) || crate::undo::key(s, ev, tx)
}

/// Whether `ev` is an `Option` (macOS) or `AltGr` (non-macOS) chord producing a printable ASCII
/// layout character inside a focused text field (for example `Option+2` -> `@` on Spanish macOS,
/// `Option+5..9` -> `[`/`]`/`|`/`{`/`}` on German macOS, or `AltGr+2` -> `@` / `AltGr+8` -> `[` on
/// Windows), distinct from the key's unmodified base character.
///
/// Mirrors `features/terminal-surface/src/input.rs`'s `layout_text` modifier rules while
/// restricting to printable ASCII so US macOS `Option+1..9` (`¡™£¢∞§¶•ª`) and `Option+<letter>`
/// shortcuts remain usable while typing.
pub(crate) fn yields_to_layout_text(ev: &KeyEvent, tx: &Tx) -> bool {
    if !tx.text_focused() {
        return false;
    }
    let Key::Text(s) = &ev.key else { return false };
    let m = ev.mods;
    let ext = tx.key_modifier_state();
    if m.logo || ext.hyper() || ext.xkb_meta() {
        return false;
    }
    let layout_mod = if tx.key_platform() == rune::KeyPlatform::Mac {
        m.alt && !m.ctrl && !m.cmd
    } else {
        ext.alt_graph() || (m.ctrl && m.alt)
    };
    if !layout_mod || s.is_empty() || !s.chars().all(|c| c.is_ascii_graphic()) {
        return false;
    }
    !tx.key_base().is_some_and(|b| {
        let mut chars = s.chars();
        chars.next().is_some_and(|c| c.eq_ignore_ascii_case(&b)) && chars.next().is_none()
    })
}

pub(crate) use crate::keymap::is_bare_escape;

/// The window's commands that a focused field doesn't keep for itself, as Desktop matches its
/// command keybinds on the document before the field (`command.tsx` `handleKeyDown`, capture):
/// the composer and Home search ask for them first too, so Alt+Home goes Home from them.
pub(crate) fn global(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    !is_bare_escape(ev, tx) && !yields_to_layout_text(ev, tx) && crate::shortcuts::run_global(s, ev, tx)
}

#[cfg(target_arch = "wasm32")]
fn assistive_arrow_key(_s: &App, _ev: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

/// Fallback arrow navigation for native assistive clients (such as NVDA/JAWS/Narrator/VoiceOver/Orca)
/// when unmodified `Up`/`Down` reaches `App::on_key` unclaimed. Runs only from `on_key_inner` (never
/// from `global`, `timeline_key`, or `on_key_from_leader`), strictly after focused `on_key` handlers,
/// `focus_key` (roving focus groups, sliders, comboboxes), `try_focused_key_edit`, and
/// `caret_browse_key`. Steps clamped across `"settings-page"` when the full-page Settings overlay
/// is the only active `kernel.overlays` entry (so focus cannot escape behind it), else across the
/// root `"zoom"` scope (which wraps main, narrow, settings, and connect windows;
/// `Tx::focus_next_in` ignores an empty scope).
#[cfg(not(target_arch = "wasm32"))]
fn assistive_arrow_key(s: &App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let settings_open = s.settings_open();
    if !crate::speech::assistive_active(s, tx)
        || ev.mods != rune::Mods::default()
        || tx.key_modifier_state().hyper()
        || tx.key_modifier_state().xkb_meta()
        || covers_input_inner(s, settings_open)
        || s.diag.knobs.open
        || s.composer.focused
        || s.composer.is_composing()
        || crate::plugin_host::field_focused(s)
        || s.kernel.slots.get(&crate::find::FIND).input.focused
        || s.search.focused
        || s.kernel.slots.get(&crate::session_menu::MENUS).renaming().is_some()
        || crate::tabs::sections::state(s).naming.editing().is_some()
        || s.kernel.slots.get(&crate::quote::QUOTE).comment.draft().is_some_and(|d| d.focused)
        || crate::files::split::ready_module(s).is_some_and(|m| (m.find_focused)(s))
        || s.focused_browser_pane(false).is_some()
        || s.workspace_panes.browser.host.popup_focused()
    {
        return false;
    }
    if let Some(focused) = tx.focused()
        && (focused == "timeline"
            || focused == "turn-heading"
            || focused.starts_with("scroll-")
            || focused == "browser-surface"
            || focused == crate::terminal::grid::SCREEN_KEY
            || tx.input_at_visual_edge(focused, true).is_some())
    {
        return false;
    }
    let scope = if settings_open { "settings-page" } else { "zoom" };
    if ev.key == Key::Up {
        tx.focus_previous_in(scope, true);
    } else {
        tx.focus_next_in(scope, true);
    }
    true
}
