//! The sidebar's one section header look: Recent's automatic and user sections
//! (`navigation/list/section.rs`, `sections::header::recent`) and side tabs' sections, project
//! groups and Sessions header (`sections/header.rs`) all wear it. A 13 pt medium label in
//! `p.muted` with no disclosure triangle, a count badge after the name while folded, and marks or
//! buttons at the end, on the rows' status column.

use super::*;

/// Classic Electron sidebar headings (SectionHeader / GroupHeader): medium weight in text-muted.
pub(crate) const LABEL: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);
pub(crate) const H: f32 = 24.0;
pub(crate) const RADIUS: f32 = 4.0;
/// The label's start, on the rows' own.
pub(crate) const PAD_START: f32 = 8.0;
pub(crate) const GAP: f32 = 4.0;
/// How wide text in the sidebar fades out where it doesn't fit (side tabs' titles), instead of an ellipsis.
pub(crate) const FADE: f32 = 16.0;
const COUNT: TextStyle = TextStyle::new(10.0, 530.0).lh(10.0).features("\"tnum\"");

/// `t` on one line, fading out over `FADE` where it runs past its box.
pub(crate) fn fade(t: El, font: TextStyle) -> El {
    t.truncate_fade_width(FADE / font.size)
}

/// A header's name in `color`; `lead` when an avatar comes before it.
pub(crate) fn label(name: String, color: Color, lead: bool) -> El {
    let label = fade(text(name).key("name").font(LABEL).color(color).shrink().min_w(0.0), LABEL).dir(rune::Direction::Auto);
    if lead { label.ml(4.0) } else { label }
}

/// How many sessions a folded section holds, in a badge after its name.
pub(crate) fn count_badge(p: &Pal, count: usize) -> El {
    el().key("count-badge").h(14.0).min_w(14.0).px(4.0).radius(7.0).fill(p.layer2).center().ml(2.0)
        .child(text(count.to_string()).font(COUNT).color(p.faint))
}