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

/// How a section header's row moves and answers the pointer, in either sort: it glides on
/// `GLIDE`, fades in and out, and lights at once under the pointer.
pub(crate) fn motion(head: El) -> El {
    head.hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .motion(super::row_motion::GLIDE)
        .transition(rune::Transition::opacity().springs(rune::SpringPair::new(super::row_motion::GLIDE, Spring::new(0.16, 0.0))))
}

/// A header's end cluster: an unsent draft's mark, then the end slot (`sections::head_end_slot`).
pub(crate) fn tail(draft: Option<El>, slot: El) -> El {
    row().key("tail").gap(3.0).center_y().children(draft).child(slot)
}

/// Puts `end` (`tail`) and, with `options` (the list's first header), the List options button at
/// `head`'s end, returning it and the end padding for `.pr`. The button goes before a `marked`
/// end so the mark stays on the rows' status column; with none, the button takes that column
/// (2 pt from the end) and the end, empty at rest, goes before it. Folded, the button shows only
/// while the header is hovered or its menu is open.
pub(crate) fn end(s: &App, p: &Pal, head: El, end: El, marked: bool, options: bool, collapsed: bool) -> (El, f32) {
    use crate::shell::navigation::customize;
    let on_hover = options && collapsed && !s.popup.open_at(customize::ANCHOR);
    let head = if on_hover { head.hover_group() } else { head };
    let btn = options.then(|| if on_hover { customize::revealed_button(s, p).group_opacity(0.0, 1.0) } else { customize::button(s, p) });
    let (lead_end, options, trail_end, pad_end) = match btn {
        Some(btn) if marked => (None, Some(btn), Some(end), 4.0),
        Some(btn) => (Some(end), Some(btn), None, 2.0),
        None => (None, None, Some(end), 4.0),
    };
    (head.children(lead_end).children(options).children(trail_end), pad_end)
}

/// How many sessions a folded section holds, in a badge after its name.
pub(crate) fn count_badge(p: &Pal, count: usize) -> El {
    el().key("count-badge").h(14.0).min_w(14.0).px(4.0).radius(7.0).fill(p.layer2).center().ml(2.0)
        .child(text(count.to_string()).font(COUNT).color(p.faint))
}