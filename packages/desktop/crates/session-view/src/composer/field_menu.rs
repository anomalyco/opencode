//! Composer text-field context menu (`El::field_menu`): extends Rune's built-in text field menu
//! (spelling suggestions, Cut, Copy, Paste, Select All, Spellcheck, Spellcheck Languages) with
//! Undo, Redo, Paste as plain text, platform keyboard shortcut hints, and localized labels across
//! every platform (native macOS/Windows menus, Linux in-window fallback, and web).

use opencode_i18n::t;
use rune::{FieldMenuContext, PopupEntry, PopupItem, PopupMenu, Shortcut, Tx};

use super::ComposerHost;

const UNDO_ID: &str = "composer-undo";
const REDO_ID: &str = "composer-redo";
#[cfg(not(target_arch = "wasm32"))]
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

/// Customizes Rune's built-in field menu for the session composer while preserving spelling
/// suggestions, Rune's Cut/Copy/Paste selection-aware enablement, and Spellcheck entries.
#[inline]
pub(super) fn build<S: ComposerHost>(s: &mut S, _ctx: &FieldMenuContext, base: PopupMenu) -> PopupMenu {
    let edit = s.composer_edit();
    let (undo_len, redo_len) = edit.history_len();
    build_menu(base, undo_len > 0 || edit.preedit().is_some(), redo_len > 0, !edit.text.is_empty())
}

#[inline(never)]
fn build_menu(base: PopupMenu, can_undo: bool, can_redo: bool, has_text: bool) -> PopupMenu {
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
                #[cfg(not(target_arch = "wasm32"))]
                let paste_item = PopupItem::new(PASTE_ID, t!("desktop.menu.paste")).enabled(can_paste);
                #[cfg(target_arch = "wasm32")]
                let paste_item = item.clone();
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

mod ops {
    use rune::{TextEdit, Tx};

    use super::ComposerHost;
    use super::paste_plain_text;

    pub(super) trait FieldMenuOps: 'static {
        fn composer_edit_mut(&mut self) -> &mut TextEdit;
        fn composer_on_change(&mut self, tx: &mut Tx);
        #[cfg(not(target_arch = "wasm32"))]
        fn composer_request_paste(&mut self, tx: &mut Tx);
        fn read_clipboard_plain(&self, tx: &mut Tx);
    }

    const _: Option<&dyn FieldMenuOps> = None;

    impl<S: ComposerHost> FieldMenuOps for S {
        fn composer_edit_mut(&mut self) -> &mut TextEdit {
            <S as ComposerHost>::composer_edit_mut(self)
        }

        fn composer_on_change(&mut self, tx: &mut Tx) {
            <S as ComposerHost>::composer_on_change(self, tx);
        }

        #[cfg(not(target_arch = "wasm32"))]
        fn composer_request_paste(&mut self, tx: &mut Tx) {
            <S as ComposerHost>::composer_request_paste(self, tx);
        }

        fn read_clipboard_plain(&self, tx: &mut Tx) {
            tx.read_clipboard(|s: &mut S, content, tx| {
                paste_plain_text(s, content.text(), tx);
            });
        }
    }
}

#[inline(never)]
fn paste_plain_text(s: &mut dyn ops::FieldMenuOps, text: &str, tx: &mut Tx) {
    if !text.is_empty() {
        let e = s.composer_edit_mut();
        e.paste(text);
        e.mark_edited();
        tx.animated();
        s.composer_on_change(tx);
    }
}

/// Runs custom composer field-menu items; Rune handles Cut, Copy, Paste, Select All, and
/// Spellcheck natively before delegating here.
#[inline]
pub(super) fn pick<S: ComposerHost>(s: &mut S, id: &str, _ctx: &FieldMenuContext, tx: &mut Tx) {
    pick_inner(s, id, tx);
}

#[inline(never)]
fn pick_inner(s: &mut dyn ops::FieldMenuOps, id: &str, tx: &mut Tx) {
    match id {
        UNDO_ID => {
            let e = s.composer_edit_mut();
            e.undo();
            e.mark_edited();
            // A menu pick is the only way in, so without this the growth lands as an
            // unprompted snap. A suggestion menu opening or closing still overrides with
            // tx.instant(), the same order PASTE_PLAIN_ID relies on.
            tx.animated();
            s.composer_on_change(tx);
        }
        REDO_ID => {
            let e = s.composer_edit_mut();
            e.redo();
            e.mark_edited();
            tx.animated();
            s.composer_on_change(tx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        PASTE_ID => {
            s.composer_request_paste(tx);
        }
        PASTE_PLAIN_ID => {
            s.read_clipboard_plain(tx);
        }
        _ => {}
    }
}