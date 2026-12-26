//! Desktop host adapter for [`opencode_ui::popup`].

// `deny` instead of `forbid`: `split` expands `#[rune::split]` with `#[allow(unsafe_code)]` under
// `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

pub mod context;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod split;

use opencode_ui::popup::Indicator;
use rune::El;
use rune_knobs::Knobs;
use session_view::palette::Pal;

use crate::App;

pub type Popup = opencode_ui::popup::Popup<App>;

/// Monotonic tokens distinguishing the currently open Rune fallback pop-up menu
/// (`App::on_popup_menu`) and text-field context menu (`App::on_field_menu`) from an earlier one
/// closed while opening a replacement, so a stale dismissal callback never cancels a freshly
/// opened menu while cross-channel replacements still resolve the superseded request.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FallbackSeq {
    popup: u64,
    field: u64,
}

impl FallbackSeq {
    const fn is_active(self) -> bool {
        self.popup != 0 || self.field != 0
    }
}

pub(crate) static FALLBACK_SEQ: opencode_kernel::Slot<FallbackSeq> = opencode_kernel::Slot::new();

/// Whether a drawn Rune text-field context menu (`App::on_field_menu`) is currently open.
pub(crate) fn field_menu_open(s: &App) -> bool {
    s.kernel.slots.try_untracked(&FALLBACK_SEQ).is_some_and(|seq| seq.field != 0)
}

/// Dismisses the drawn popup menu only when it is serving an active Rune fallback
/// (`App::on_popup_menu` or `App::on_field_menu`), leaving ordinary app, toolbar, and sidebar
/// menus unaffected on window blur.
pub(crate) fn dismiss_rune_fallback(s: &mut App, tx: &mut rune::Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::cancel_pending_fallback(s, tx);
    if s.kernel.slots.untracked(&FALLBACK_SEQ).is_active() {
        dismiss(s, tx);
    }
}

fn menu_from_rune_popup(popup: &PopupMenu, min_width: f32) -> Menu {
    let enriched = with_default_edit_shortcuts(popup);
    let mut menu = Menu::from_popup_menu(opencode_i18n::t!("ui.message.moreActions"), &enriched);
    if min_width > 0.0 {
        menu = menu.min_width(min_width);
    }
    menu
}

/// Renders Rune's built-in pop-up and context menus (selectable-text Copy menus, default
/// link/image menus, and pop-up menus) in-window on platforms without native OS pop-up menus
/// (Linux).
pub(crate) fn on_rune_popup_menu(s: &mut App, req: rune::PopupMenuRequest, tx: &mut rune::Tx) {
    if req.menu().entries().is_empty() {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        split::clear_pending_fallback(s, true);
        if s.kernel.slots.untracked(&FALLBACK_SEQ).popup != 0 {
            s.kernel.slots.get_mut(&FALLBACK_SEQ).popup = 0;
            dismiss(s, tx);
        }
        tx.resolve_popup_menu(None);
        return;
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    on_rune_popup_menu_impl(s, req, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::on_rune_popup_menu(s, req, tx);
}

fn on_rune_popup_menu_impl(s: &mut App, req: rune::PopupMenuRequest, tx: &mut rune::Tx) {
    let menu = menu_from_rune_popup(req.menu(), req.min_width());
    let anchor = match req.anchor() {
        PopupAnchor::Key(key) => PopupAnchor::Key(key.clone()),
        PopupAnchor::Point(..) => PopupAnchor::Point(req.point().x, req.point().y),
    };
    let seq = s.kernel.slots.untracked(&FALLBACK_SEQ).popup.wrapping_add(1).max(1);
    s.kernel.slots.get_mut(&FALLBACK_SEQ).popup = seq;
    tx.instant();
    open_drawn(s, menu, anchor, tx, move |s: &mut App, picked: Option<&str>, tx: &mut rune::Tx| {
        if s.kernel.slots.untracked(&FALLBACK_SEQ).popup == seq {
            s.kernel.slots.get_mut(&FALLBACK_SEQ).popup = 0;
            tx.resolve_popup_menu(picked);
        }
    });
}

/// Renders Rune's text-field context menus (Undo, Redo, Cut, Copy, Paste, Select All, spelling
/// suggestions, Spellcheck, Spellcheck Languages, and field-specific items) in-window on platforms
/// where `rune::popup_menu_supported()` is `false` (Linux and Web/`wasm32`).
pub(crate) fn on_rune_field_menu(s: &mut App, req: rune::FieldMenuRequest, tx: &mut rune::Tx) {
    if req.menu().entries().is_empty() {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        split::clear_pending_fallback(s, false);
        if s.kernel.slots.untracked(&FALLBACK_SEQ).field != 0 {
            s.kernel.slots.get_mut(&FALLBACK_SEQ).field = 0;
            dismiss(s, tx);
        }
        tx.resolve_field_menu(None);
        return;
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    on_rune_field_menu_impl(s, req, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::on_rune_field_menu(s, req, tx);
}

fn on_rune_field_menu_impl(s: &mut App, req: rune::FieldMenuRequest, tx: &mut rune::Tx) {
    let menu = menu_from_rune_popup(req.menu(), 0.0);
    let anchor = PopupAnchor::Point(req.point().x, req.point().y);
    let seq = s.kernel.slots.untracked(&FALLBACK_SEQ).field.wrapping_add(1).max(1);
    s.kernel.slots.get_mut(&FALLBACK_SEQ).field = seq;
    tx.instant();
    let pick = move |s: &mut App, picked: Option<&str>, tx: &mut rune::Tx| {
        if s.kernel.slots.untracked(&FALLBACK_SEQ).field == seq {
            s.kernel.slots.get_mut(&FALLBACK_SEQ).field = 0;
            tx.resolve_field_menu(picked);
        }
    };
    // On touch the field menu must not take focus from the active field: blurring the hidden
    // input would dismiss the soft keyboard and cancel the selection that opened the menu.
    if opencode_ui::style::touch_controls() {
        open_drawn_passive(s, menu, anchor, tx, pick);
    } else {
        open_drawn(s, menu, anchor, tx, pick);
    }
}

/// Fills in standard platform shortcut labels on Rune's built-in edit items (`cut`, `copy`,
/// `paste`, `select-all`, `undo`, `redo`) when a field menu did not attach its own.
fn with_default_edit_shortcuts(popup: &PopupMenu) -> PopupMenu {
    let mut out = PopupMenu::new();
    for entry in popup.entries() {
        match entry {
            rune::PopupEntry::Item(item) => {
                let item = if item.key_equivalent_shortcut().is_none() {
                    let spec = match item.id() {
                        "undo" => Some("mod+z"),
                        "redo" => Some(if cfg!(target_os = "windows") { "ctrl+y" } else { "mod+shift+z" }),
                        "cut" => Some("mod+x"),
                        "copy" => Some("mod+c"),
                        "paste" => Some("mod+v"),
                        "select-all" => Some("mod+a"),
                        _ => None,
                    };
                    match spec.and_then(|s| s.parse::<rune::Shortcut>().ok()) {
                        Some(keys) => item.clone().key_equivalent(keys),
                        None => item.clone(),
                    }
                } else {
                    item.clone()
                };
                out = out.item(item);
            }
            rune::PopupEntry::Separator => out = out.separator(),
            rune::PopupEntry::Submenu { title, menu, enabled } => {
                out = out.submenu_enabled(title.clone(), with_default_edit_shortcuts(menu), *enabled);
            }
            _ => {}
        }
    }
    if let Some(id) = popup.selected_id() {
        out = out.selected(id);
    }
    out
}

#[allow(unused_imports)]
pub use opencode_ui::popup::{
    Align, Item, Menu, MenuButton, NATIVE, PRESS_ON_DOWN, PopupAnchor, PopupItem, PopupMenu, Side,
    dismiss, dismiss_by_keys, key, menu_button, open, open_drawn, open_drawn_passive, open_searchable, open_with_field, poll, view,
};

/// `menu` as a drawn surface, row `active` lit (specialized to [`App`] for storybook previews).
pub fn surface(p: &Pal, menu: &Menu, active: Option<usize>) -> El {
    opencode_ui::popup::surface::<App>(p, menu, active)
}

impl opencode_ui::popup::PopupHost for App {
    fn popup(&self) -> &Popup {
        &self.popup
    }

    fn popup_mut(&mut self) -> &mut Popup {
        &mut self.popup
    }

    fn knobs(&self) -> &Knobs {
        &self.diag.knobs
    }

    fn clock(&self) -> f64 {
        *self.clock
    }

    fn native_menus(&self) -> bool {
        cfg!(target_os = "macos") && !self.settings.styled_menus()
    }

    fn on_focus_taken(&mut self) {
        self.composer.focused = false;
    }

    fn max_width(&self) -> Option<f32> {
        self.narrow().then(|| (self.layout.narrow.width() - 8.0).max(1.0))
    }

    fn project_badge(&self, p: &Pal, dir: &str) -> Option<El> {
        let project = self.project_at(dir);
        Some(crate::icons::badge(self, p, project, &crate::view::project_or_dir(project, dir)))
    }

    fn app_icon(&self, p: &Pal, id: &str) -> Option<El> {
        crate::open_in::native_icon_el(self, p, id)
    }

    fn status_indicator(&self, p: &Pal, indicator: Indicator) -> El {
        crate::servers::indicator::mark_ui(p, indicator)
    }

    fn hairline(&self) -> f32 {
        crate::view::chrome().hairline
    }

    fn over_modal(&self) -> bool {
        modal_open_below_popup(self)
    }

    fn menu_footer(&self, p: &Pal, menu: &Menu) -> Vec<El> {
        let Some(tag) = menu.tag_str() else {
            return Vec::new();
        };
        if let Some(rest) = tag.strip_prefix("session.location\0")
            && let Some((session, dir)) = rest.split_once('\0')
        {
            return crate::plugin_host::location_menu_slots(self, p, session, dir);
        }
        let Some(rest) = tag.strip_prefix("session.message\0") else {
            return Vec::new();
        };
        let Some((session, message)) = rest.split_once('\0') else {
            return Vec::new();
        };
        let snap = self.kernel.slots.untracked(&context::MESSAGE_MENU_SNAPSHOT);
        if let Some(snap) = snap.as_ref().filter(|x| x.session == session && x.message == message) {
            return crate::plugin_host::message_menu_slots(self, p, &snap.session, &snap.message, snap.role, &snap.text, snap.text_hash);
        }
        Vec::new()
    }
}

/// Whether any Rune modal (`.modal` / `.modal_tx`) is currently mounted in an overlay layer below
/// `CHROME_POPUP` (dialogs, media lightboxes, tool details, model picker dialogs, and confirmation
/// prompts). Excludes full-page Settings, which is tracked on `kernel.overlays` for Escape
/// handling but does not mount a Rune modal element.
pub(crate) fn modal_open_below_popup(s: &App) -> bool {
    use crate::pickers::PickerHost as _;
    s.kernel.overlays.entries().iter().any(|e| e.id != crate::settings::OVERLAY_ID)
        || s.composer_ext.attach.store.viewing.is_some()
        || s.timeline_fx.diagram.is_open()
        || crate::files::split::ready_module(s).is_some_and(|m| (m.has_fullscreen_video)(s))
        || session_view::tools::details_open(s)
        || (!s.narrow() && !s.picker_uses_presets() && s.pickers().open() == Some(crate::pickers::Kind::Model))
        || s.pickers().manage.is_some()
        || crate::surfaces::automations::delete_modal_open(s)
        || crate::surfaces::automations::edit_modal_open(s)
        || crate::background_notice::is_open(s)
        || crate::deep_links::asking(s)
}

/// The drawn popup for the window's `CHROME_POPUP` layer. A hover-peeking sidebar is `.raise()`d
/// over the panel (`view::sidebar`), and a raised subtree paints and hit-tests above the
/// unraised overlay layers, so a row's context menu opened from the peek would sit under it
/// (opencode#73986). Raise the popup too while the sidebar peeks; over a modal the popup is
/// already lifted in its own raised modal scope.
pub(crate) fn layer(s: &App, p: &Pal) -> Vec<El> {
    let layer = view(s, p);
    if layer.is_empty() || !s.peek_state().shown() || modal_open_below_popup(s) {
        return layer;
    }
    layer.into_iter().map(El::raise).collect()
}
