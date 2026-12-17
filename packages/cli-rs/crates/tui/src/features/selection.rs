//! Selection and clipboard handling. The focused editor keeps its own selection; Ctrl+C copies or clears a selection
//! before the exit binding runs.

use opencode_local::cli_config::TerminalCopy;

use crate::prelude::*;

/// Install selection handling before the keymap so copying a selection takes priority.
pub fn install(tui: &Rc<Tui>) {
    let weak = tui.weak();
    tui.app.on_key_capture(bind!(weak, |tui, cx, key| handle_key(&tui, cx, key)));
    let weak = tui.weak();
    tui.app.on_selection(move |cx, text| {
        // The library would copy without the toast or the NUL rule.
        cx.prevent_default();
        let Some(tui) = weak.upgrade() else { return };
        let mode = copy_mode(&tui);
        let text = match mode {
            TerminalCopy::Manual => return,
            TerminalCopy::Select | TerminalCopy::Primary | TerminalCopy::Both => {
                crate::prompt::paste::clipboard_text(&tui, text)
            }
        };
        if matches!(mode, TerminalCopy::Select | TerminalCopy::Both) {
            copy(&tui, &text, "Copied to clipboard");
        }
        if matches!(mode, TerminalCopy::Primary | TerminalCopy::Both) {
            put_primary(&tui.app, &text);
        }
    });
    tui.app.on_mouse(bind!(tui, |tui, cx, event| {
        if event.kind != MouseEventKind::Down(MouseButton::Right) || copy_on_select(&tui) {
            return;
        }
        if copy_selection(&tui) {
            cx.prevent_default();
            cx.stop_propagation();
        }
    }));
}

/// Configured `terminal.copy`, or the platform default (`TerminalCopy::default_for_os`).
pub fn copy_mode(tui: &Tui) -> TerminalCopy {
    tui.settings.info().terminal.and_then(|terminal| terminal.copy).unwrap_or_else(TerminalCopy::default_for_os)
}

/// Whether releasing a selection copies it to the clipboard (`select` or `both`).
pub fn copy_on_select(tui: &Tui) -> bool {
    matches!(copy_mode(tui), TerminalCopy::Select | TerminalCopy::Both)
}

/// Copies the mouse selection (`Selection.copy`). The selection stays: clearing it would also reset the
/// double- and triple-click count.
pub fn copy_selection(tui: &Tui) -> bool {
    let Some(text) = tui.app.selected_text() else { return false };
    copy(tui, &crate::prompt::paste::clipboard_text(tui, &text), "Copied to clipboard");
    true
}

pub fn copy(tui: &Tui, text: &str, message: &str) -> bool {
    let written = write(tui, text);
    if written {
        tui.toasts.show(ToastOptions::new(Variant::Info, message));
    }
    written
}

pub fn write(tui: &Tui, text: &str) -> bool {
    let written = put(&tui.app, text);
    if !written {
        tui.toasts.error("Clipboard write failed");
    }
    written
}

pub fn put(app: &App, text: &str) -> bool {
    // OpenTUI rejects NUL before any destination; host clipboard text cannot hold it.
    let text = text.replace('\0', "");
    match crate::features::links::testing::sink() {
        Some(sink) => {
            sink.copied.borrow_mut().push(text);
            true
        }
        None => app.copy_to_clipboard(&text),
    }
}

/// Writes `text` to the primary selection via OSC 52 `p` (best effort; see
/// `parity/deviations/OT-primary-host-clipboard.md`).
pub fn put_primary(app: &App, text: &str) -> bool {
    let text = text.replace('\0', "");
    if text.is_empty() {
        return false;
    }
    if let Some(sink) = crate::features::links::testing::sink() {
        sink.primary.borrow_mut().push(text);
        return true;
    }
    if app.is_headless() {
        return false;
    }
    app.session().set_clipboard(opentui::native::ClipboardSelection::Primary, text.as_bytes()).unwrap_or(false)
}

fn handle_key(tui: &Tui, cx: &mut Cx<'_>, key: &KeyEvent) {
    // A keyboard selection in the prompt takes precedence over the mouse selection. `App::selected_text` holds only
    // the mouse selection, so the prompt's own selection is read from the focused editor.
    let editing = tui.textarea.borrow().as_ref().and_then(|textarea| {
        let focused = tui.app.focused().is_some_and(|widget| widget.id() == textarea.id());
        Some(textarea.selected_text()).filter(|text| focused && !text.is_empty())
    });
    // Shortcuts match Kitty's base-layout key, so a non-Latin layout's C counts too.
    if key.matches("ctrl+c") {
        let Some(text) = editing.clone().or_else(|| tui.app.selected_text()) else { return };
        if copy_on_select(tui) && editing.is_none() {
            tui.app.clear_selection();
            return;
        }
        copy(tui, &crate::prompt::paste::clipboard_text(tui, &text), "Copied to clipboard");
        cx.prevent_default();
        cx.stop_propagation();
        return;
    }
    // The other keys act only on a mouse selection; the prompt handles its own.
    if tui.app.selected_text().is_none() {
        return;
    }
    if key.matches("escape") {
        tui.app.clear_selection();
        cx.prevent_default();
        cx.stop_propagation();
        return;
    }
    if editing.is_none() {
        tui.app.clear_selection();
    }
}
