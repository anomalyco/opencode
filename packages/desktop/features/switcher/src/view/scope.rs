//! The session tabs' project scope in the field (`scope.rs`): the project the search is narrowed
//! to as a chip before the query, and the project the query names offered at its end.

use opencode_i18n::t;
use opencode_ui::keycap;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI_SMALL;
use rune::{Color, Direction, El, Tx, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::{SwitcherHost, SwitcherPalette, scope};

const CHIP_H: f32 = 22.0;
/// A project's name ends in an ellipsis past this.
const CHIP_TEXT: f32 = 148.0;

fn shell(key: &'static str, said: String, lead: El, name: String, ink: Color) -> El {
    row()
        .key(key)
        .role("button")
        .label(said)
        .h(CHIP_H)
        .pl(3.0)
        .pr(5.0)
        .gap(6.0)
        .center_y()
        .radius(5.0)
        .preserve_focus_on_press(true)
        .child(lead)
        .child(text(name).font(UI_SMALL).color(ink).max_w(CHIP_TEXT).truncate().dir(Direction::Auto))
}

/// The project the search is narrowed to. A press, or Backspace in an empty field, searches
/// every project again.
pub(super) fn chip<H: SwitcherPalette>(s: &H, p: &Pal) -> Option<El> {
    let host: &dyn SwitcherHost = s;
    let filter = scope::active(host)?;
    let project = scope::chosen(host, filter);
    let name = scope::name(host, &filter.server, project, &filter.id);
    let lead = host.session_avatar(p, project, &name, false, false);
    Some(
        shell("switcher-scope", format!("{}: {name}", t!("ui.list.clearFilter")), lead, name, p.text)
            .fill(p.layer2)
            .hover(p.hover)
            .child(icon(&ic::XMARK_SMALL, 12.0).color(p.icon_muted))
            .on_press(|s: &mut H, tx: &mut Tx| scope::set(s, None, tx)),
    )
}

/// The project the query names, with the key that narrows the search to it.
pub(super) fn hint<H: SwitcherPalette>(s: &H, p: &Pal) -> Option<El> {
    let host: &dyn SwitcherHost = s;
    let found = scope::suggestion(host)?;
    let name = scope::name(host, &found.server, Some(found.project), &found.project.id);
    let lead = host.session_avatar(p, Some(found.project), &name, false, false);
    Some(
        shell("switcher-scope-hint", format!("{}: {name}", t!("sidebar.view.filter.project")), lead, name, p.muted)
            .hover(p.hover)
            .child(keycap::cap(p, t!("common.key.tab"), keycap::Size::Sm, keycap::Tone::Quiet))
            .on_press(|s: &mut H, tx: &mut Tx| {
                scope::accept(s, tx);
            }),
    )
}