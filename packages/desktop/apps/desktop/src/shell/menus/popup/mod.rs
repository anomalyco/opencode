//! Desktop host adapter for [`opencode_ui::popup`].

pub mod context;

use opencode_ui::popup::Indicator;
use rune::El;
use rune_knobs::Knobs;
use session_view::palette::Pal;

use crate::App;

pub type Popup = opencode_ui::popup::Popup<App>;

/// Monotonic token distinguishing the currently open Rune fallback pop-up menu
/// (`App::on_popup_menu`) from an earlier one closed while opening a replacement, so a stale
/// dismissal callback never cancels a freshly opened menu.
pub(crate) static FALLBACK_SEQ: opencode_kernel::Slot<u64> = opencode_kernel::Slot::new();

/// Renders Rune's built-in pop-up and context menus (text-field Cut/Copy/Paste/Select All and
/// spellcheck menus, selectable-text Copy menus, default link/image menus) in-window on platforms
/// without native OS pop-up menus (Linux).
pub(crate) fn on_rune_popup_menu(s: &mut App, req: rune::PopupMenuRequest, tx: &mut rune::Tx) {
    if req.menu().entries().is_empty() {
        tx.resolve_popup_menu(None);
        return;
    }
    let enriched = with_default_edit_shortcuts(req.menu());
    let mut menu = Menu::from_popup_menu(rune::labels::label(rune::Label::ContextMenu), &enriched);
    if req.min_width() > 0.0 {
        menu = menu.min_width(req.min_width());
    }
    let anchor = match req.anchor() {
        PopupAnchor::Key(key) => PopupAnchor::Key(key.clone()),
        PopupAnchor::Point(..) => PopupAnchor::Point(req.point().x, req.point().y),
    };
    let seq = s.kernel.slots.untracked(&FALLBACK_SEQ).wrapping_add(1).max(1);
    *s.kernel.slots.get_mut(&FALLBACK_SEQ) = seq;
    tx.instant();
    open_drawn(s, menu, anchor, tx, move |s: &mut App, picked: Option<&str>, tx: &mut rune::Tx| {
        if *s.kernel.slots.untracked(&FALLBACK_SEQ) == seq {
            *s.kernel.slots.get_mut(&FALLBACK_SEQ) = 0;
            tx.resolve_popup_menu(picked);
        }
    });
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
    dismiss, key, menu_button, open, open_drawn, open_searchable, open_with_field, poll, view,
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

    fn app_icon(&self, _p: &Pal, id: &str) -> Option<El> {
        crate::open_in::native_icon_el(self, id)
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
        let Some(rest) = menu.tag_str().and_then(|t| t.strip_prefix("session.message\0")) else {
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
        || session_view::tools::details_open(s)
        || (!s.narrow() && !s.picker_model_presets() && s.pickers().open() == Some(crate::pickers::Kind::Model))
        || s.pickers().manage.is_some()
        || crate::surfaces::automations::delete_modal_open(s)
        || crate::background_notice::is_open(s)
        || crate::deep_links::asking(s)
}
