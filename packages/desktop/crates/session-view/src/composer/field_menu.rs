//! Composer text-field context menu (`El::field_menu`): extends Rune's built-in text field menu
//! (spelling suggestions, Cut, Copy, Paste, Select All, Spellcheck, Spellcheck Languages) with
//! Undo, Redo, Paste as plain text, platform keyboard shortcut hints, and localized labels across
//! every platform (native macOS/Windows menus, Linux in-window fallback, and web).

use opencode_i18n::t;
use rune::{El, PopupEntry, PopupItem, PopupMenu, Shortcut, TextEdit, Tx};

const UNDO_ID: &str = "composer-undo";
const REDO_ID: &str = "composer-redo";
const PASTE_ID: &str = "composer-paste";
const PASTE_PLAIN_ID: &str = "composer-paste-plain";

fn shortcut(spec: &str) -> Option<Shortcut> {
    spec.parse().ok()
}

fn with_shortcut(item: PopupItem, keys: Option<Shortcut>) -> PopupItem {
    match keys {
        Some(keys) => item.key_equivalent(keys),
        None => item,
    }
}

fn redo_shortcut() -> Option<Shortcut> {
    shortcut(if cfg!(target_os = "windows") { "ctrl+y" } else { "mod+shift+z" })
}

fn paste_plain_shortcut() -> Option<Shortcut> {
    opencode_ui::keymap::Bind::PastePlain.shortcut().or_else(|| shortcut("mod+shift+v"))
}

/// Bind the shared editing menu to `field` in window type `S`. `editor`
/// returns the originating draft, or `None` if the field has been reused.
/// `changed` publishes an edit to that draft. `native_paste` optionally
/// overrides Rune's field-local paste for hosts with extra clipboard formats.
pub fn with_field_menu<S: 'static>(
    field: El,
    editor: impl Fn(&mut S) -> Option<&mut TextEdit> + Clone + 'static,
    changed: impl Fn(&mut S, &mut Tx) + Clone + 'static,
    native_paste: Option<fn(&mut S, &mut Tx)>,
) -> El {
    let source = editor.clone();
    field.field_menu(
        move |s: &mut S, _, base| {
            let Some(edit) = source(s) else { return PopupMenu::new() };
            build(edit, base, native_paste.is_some() && !cfg!(target_arch = "wasm32"))
        },
        move |s: &mut S, id, _, tx| {
            match id {
                UNDO_ID | REDO_ID => {
                    let Some(edit) = editor(s) else { return };
                    if id == UNDO_ID { edit.undo(); } else { edit.redo(); }
                    edit.mark_edited();
                    // Let suggestion changes override the height animation.
                    tx.animated();
                    let cause = if id == UNDO_ID { rune::InputCause::Undo } else { rune::InputCause::Redo };
                    tx.with_input_cause(cause, |tx| changed(s, tx));
                }
                PASTE_ID => {
                    if let Some(paste) = native_paste { paste(s, tx); }
                }
                PASTE_PLAIN_ID => {
                    let editor = editor.clone();
                    let changed = changed.clone();
                    tx.read_clipboard(move |s: &mut S, content, tx| {
                        if content.text().is_empty() { return; }
                        let Some(edit) = editor(s) else { return };
                        edit.paste(content.text());
                        edit.mark_edited();
                        tx.animated();
                        changed(s, tx);
                    });
                }
                _ => {}
            }
        },
    )
}

/// Extend Rune's `base` menu with history for `edit` and shortcut labels.
/// `custom_paste` routes the ordinary Paste item to the host instead of Rune.
fn build(edit: &TextEdit, base: PopupMenu, custom_paste: bool) -> PopupMenu {
    let (undo_len, redo_len) = edit.history_len();
    build_menu(base, undo_len > 0 || edit.preedit().is_some(), redo_len > 0, !edit.text.is_empty(), custom_paste)
}

#[inline(never)]
fn build_menu(base: PopupMenu, can_undo: bool, can_redo: bool, has_text: bool, custom_paste: bool) -> PopupMenu {
    let has_select_all = base.find("select-all").is_some();

    let mut out = PopupMenu::new();
    let mut inserted_undo_redo = false;
    for entry in base.entries() {
        match entry {
            PopupEntry::Item(item) if item.id() == "cut" => {
                if !inserted_undo_redo {
                    out = out
                        .item(with_shortcut(PopupItem::new(UNDO_ID, t!("desktop.menu.undo")).enabled(can_undo), shortcut("mod+z")))
                        .item(with_shortcut(PopupItem::new(REDO_ID, t!("desktop.menu.redo")).enabled(can_redo), redo_shortcut()))
                        .separator();
                    inserted_undo_redo = true;
                }
                out = out.item(with_shortcut(item.clone(), shortcut("mod+x")));
            }
            PopupEntry::Item(item) if item.id() == "copy" => {
                out = out.item(with_shortcut(item.clone(), shortcut("mod+c")));
            }
            PopupEntry::Item(item) if item.id() == "paste" => {
                let can_paste = item.is_enabled();
                let paste_item = if custom_paste {
                    PopupItem::new(PASTE_ID, t!("desktop.menu.paste")).enabled(can_paste)
                } else {
                    item.clone()
                };
                out = out
                    .item(with_shortcut(paste_item, shortcut("mod+v")))
                    .item(with_shortcut(
                        PopupItem::new(PASTE_PLAIN_ID, t!("rune.command.edit.pastePlain")).enabled(can_paste),
                        paste_plain_shortcut(),
                    ));
                if !has_select_all {
                    out = out.item(with_shortcut(
                        PopupItem::new("select-all", t!("desktop.menu.selectAll")).enabled(has_text),
                        shortcut("mod+a"),
                    ));
                }
            }
            PopupEntry::Item(item) if item.id() == "select-all" => {
                out = out.item(with_shortcut(item.clone().enabled(has_text), shortcut("mod+a")));
            }
            PopupEntry::Item(item) => {
                out = out.item(item.clone());
            }
            PopupEntry::Separator => {
                out = out.separator();
            }
            PopupEntry::Submenu { title, menu, enabled } => {
                out = out.submenu_enabled(title.clone(), menu.clone(), *enabled);
            }
            _ => {}
        }
    }
    if let Some(id) = base.selected_id() {
        out = out.selected(id);
    }
    out
}