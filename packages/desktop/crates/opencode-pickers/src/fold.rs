//! Provider groups that fold shut in the model dialog ([`super::dialog`]) and the preset menu
//! ([`super::presets`]). [`super::ModelPrefs`] keeps which are shut.

use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use rune::{Color, El, TextStyle, Transition, Tx, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::hover::{self, ModelHover as _};
use super::{FAVORITES, PickerHost, Pickers, RECENT};

/// How tall [`face`] is.
pub(crate) const FACE_H: f32 = 18.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fold {
    /// Always lists its models: Favorites, Recent, and every group of a search or of a dialog
    /// opened for one provider.
    Fixed,
    Open,
    Shut,
}

/// How the group `id` stands in the open picker.
pub(crate) fn of(pk: &Pickers, id: &str) -> Fold {
    if id == FAVORITES || id == RECENT || pk.provider_filter.is_some() || !pk.search.text.trim().is_empty() {
        Fold::Fixed
    } else if pk.prefs.is_collapsed(id) {
        Fold::Shut
    } else {
        Fold::Open
    }
}

/// Folds the model dialog's group `id` shut, or lists its models again.
pub(super) fn toggle<S: PickerHost>(s: &mut S, id: &str, tx: &mut Tx) {
    tx.instant();
    // The lit row's flyout may be about to lose its row.
    s.flyout_event(hover::machine::Event::Keyboard { id: None }, tx);
    let pk = s.pickers_mut();
    pk.hover.suppress_reopen();
    pk.prefs.toggle_collapsed(id);
    // Folded from its stuck header, the group's own place is above the list.
    if pk.prefs.is_collapsed(id) {
        tx.scroll_into_view_in("picker-scroll", ["group-", id].concat());
    }
}

/// The button in a group's header: its name, how many models it has, and a chevron. A press
/// leaves the keys in the search.
#[inline(never)]
pub(crate) fn face(p: &Pal, name: &str, count: usize, open: bool, font: TextStyle, color: Color) -> El {
    let label = if open {
        opencode_i18n::t!("navigation.section.collapse", name = name)
    } else {
        opencode_i18n::t!("navigation.section.expand", name = name)
    };
    let chevron = opencode_ui::style::turn_icon(
        icon(&ic::CHEVRON_DOWN, 14.0).key("chevron").color(p.icon_muted),
        if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 },
    )
    .mirror_in_rtl()
    .a11y_hidden();
    row()
        .key("fold")
        .role("button")
        .expanded(open)
        .label(label)
        .h(FACE_H)
        .ml(-4.0)
        .px(4.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .shrink()
        .min_w(0.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .transition(Transition::none())
        .preserve_focus_on_press(true)
        .child(text(name.to_owned()).font(font).color(color).help_when_truncated(name).truncate().shrink().min_w(0.0))
        .child(text(count.to_string()).key("count").font(font).color(p.faint))
        .child(chevron)
}
