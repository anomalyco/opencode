//! Pieces of a drawn menu's rows: a submenu row's chevron, a change count's note, a row that
//! only tells, and the default server health mark.

use super::Indicator;
use rune::{El, Icon, TextStyle, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use crate::palette::{Pal, kit};
use crate::popover::Look;

/// `menu-v2-item-chevron`: a submenu row's end.
pub(super) static CHEVRON: Icon = Icon {
    name: "menu-v2-chevron",
    view: 16.0,
    body: r#"<path d="M6 4L10 8L6 12V4Z" fill="currentColor"/>"#,
};

/// `· +added -removed`: the separator muted, the counts in the diff's inks as `DiffChanges`
/// standard draws them (the mono face at 14, 8 apart).
pub(super) fn diff_note(p: &Pal, added: u32, removed: u32) -> El {
    let st = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
    let count = TextStyle::new(14.0, 440.0).mono().lh(21.0);
    row()
        .gap(8.0)
        .center_y()
        .child(text("·").font(st).color(p.muted))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(rune::el::text_fmt(format_args!("+{added}")).dir(rune::Direction::Ltr).font(count).color(p.diff_add))
                .child(rune::el::text_fmt(format_args!("-{removed}")).dir(rune::Direction::Ltr).font(count).color(p.diff_del)),
        )
}

/// A row that only tells (`SessionLocationDetail`): its 16 pt glyph in the muted ink and its
/// line, 13/440 in the base ink, 28 tall (40 tall under `touch_controls()`).
pub(super) fn detail_row(p: &Pal, look: Look, key: &str, i: &super::menu::Item) -> El {
    let st = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
    row()
        .key(key.to_owned())
        .w_full()
        .h(look.row_h_for_pointer())
        .pl(look.pad_l)
        .pr(look.pad_r)
        .gap(look.gap)
        .center_y()
        .children(i.glyph.as_ref().and_then(super::menu::Glyph::mono).map(|g| icon(g, 16.0).color(p.icon_muted)))
        .child(text(i.title.clone()).dir(rune::Direction::Auto).font(st).color(p.text).truncate_fade().shrink().min_w(0.0))
        // `ServerLabel`'s `gap-1`: 4 from the name.
        .children(i.hint.as_deref().map(|h| rune::el::text_fmt(format_args!("· {h}")).font(st).color(p.muted).ml(4.0 - look.gap)))
}

/// Desktop's default `ServerHealthIndicator` mark for [`super::Item::status`].
pub(super) fn status_mark(p: &Pal, indicator: Indicator) -> El {
    let dot = |color| el().size(6.0, 6.0).my(3.5).radius(3.0).fill(color);
    let slot = || row().w(6.0).h(14.0).center().role("status");
    match indicator {
        Indicator::Healthy => dot(crate::widgets::status_ink(p, "connected")),
        Indicator::Unreachable => dot(crate::widgets::status_ink(p, "failed")),
        Indicator::Unknown => dot(p.icon_faint),
        Indicator::Auth => slot().label_static(opencode_i18n::t!("server.status.authentication")).child(icon(&ic::LOCK, 12.0).color(p.icon_muted)),
        Indicator::Connecting => slot().label_static(opencode_i18n::t!("server.status.connecting")).child(rune_kit::Loader::new().size(12.0).build(&kit(p))),
        Indicator::Incompatible => icon(&ic::WARNING, 16.0).color(p.v1_icon_warning),
    }
}
