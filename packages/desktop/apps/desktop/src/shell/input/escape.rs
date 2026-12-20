//! Escape closes the topmost layer and nothing else, as Desktop's layer stacks do: its popover
//! stack dismisses only the top entry on `escape.pressed` (`ui/src/components/popover-machine.ts`
//! `transitionPopoverStack`) and its dialog stack only the top dialog on `dismiss`
//! (`ui/src/context/dialog-machine.ts`). With no layer open Escape does nothing: it never
//! leaves a session or takes focus out of the composer.
//!
//! Menus, pickers, the palette and Rune modals take Escape in their own keys first; dismissible
//! page layers register themselves into `opencode_kernel::OverlayDispatcher` with explicit
//! priorities from each feature's `Feature::register` (and `kernel.rs` for core shell layers).

use rune::{KeyEvent, Tx};

use crate::App;

/// Whether the session's permission dock currently renders an active request waiting on `Escape`.
///
/// Shared by `escape.permission` and `key_sequence::terminal_key` so both use the exact same
/// visibility predicate.
pub(crate) fn permission_waiting(s: &App) -> bool {
    session_view::dock::permission::rendered_id(s).is_some()
}

/// The suggestions popup sits above the inline secret field; both belong
/// only to the visible prompt, never to a question covering it.
pub(crate) fn secret(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != rune::Key::Escape || ev.mods.ctrl || ev.mods.cmd || ev.mods.alt || ev.mods.shift
        || s.dock_shown() || !crate::session::composer::secrets::has_open_draft(s)
    {
        return false;
    }
    crate::session::composer::secrets::cancel(s, tx);
    true
}

/// Escape in the window: true when an overlay or registered page layer took it.
pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.kernel.overlays.top().is_some_and(|top| top.dismiss_on_escape) {
        let effects = s.kernel.step_overlay(opencode_kernel::OverlayEvent::Escape);
        if !effects.is_empty() {
            let dispatcher = s.kernel.overlay_dispatcher.clone();
            dispatcher.apply_effects(&effects, s, tx);
            return true;
        }
    }
    let dispatcher = s.kernel.overlay_dispatcher.clone();
    if dispatcher.handle_escape(s, ev, tx) {
        return true;
    }
    if crate::files::split::cancel_on_escape(s) || crate::terminal::split::cancel_on_escape(s) { return true; }
    if secret(s, ev, tx) { return true; }
    #[cfg(not(target_arch = "wasm32"))]
    if !(ev.mods.ctrl || ev.mods.cmd || ev.mods.alt || ev.mods.shift) {
        if s.workspace_panes.browser.host.popup_tab_id().is_some() {
            crate::surfaces::browser::extensions::dismiss_popup_preserving_focus(s, tx.focused());
            tx.instant();
            return true;
        }
        if let Some(id) = s.active_browser_tab_id() {
            if s.workspace_panes.browser.host.tab(id).is_some_and(|t| t.inspecting) {
                s.workspace_panes.browser.host.toggle_inspect(id);
                tx.instant();
                return true;
            }
            if s.browser_overlay_active(id) {
                s.close_browser_overlay();
                tx.instant();
                return true;
            }
        }
    }
    false
}
