//! The sidebar's one section header look: Recent's automatic and user sections
//! (`navigation/list/section.rs`, `sections::header::recent`), side tabs' sections and project
//! groups (`sections/header.rs`) and the list's Sessions header (`list_header`) all wear it. A
//! 13 pt medium label in `p.muted` with no disclosure triangle, a count badge after the name while folded, and marks or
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

/// The end padding for `.pr` after a header's `tail`: its mark on the rows' status column.
pub(crate) const PAD_END: f32 = 4.0;

/// The list's own header, in either sort: Sessions with the List options button, on the rows'
/// status column (2 pt from the end), below the pins and above the sections. It stays put so the button never
/// lands on a section's or project's header, where it would read as theirs (`opencode#72857`).
pub(crate) fn list_header(s: &App, p: &Pal) -> El {
    row()
        .key("list-header")
        .w_full()
        .h(H)
        .pl(PAD_START)
        .pr(2.0)
        .center_y()
        .child(label(opencode_i18n::t!("navigation.view.sessions").to_owned(), p.muted, false))
        .child(el().grow(1.0))
        .child(crate::shell::navigation::customize::button(s, p))
}

/// [`count_badge`] while `collapsed`, unless List options › Show on row › Session count is off.
pub(crate) fn folded_count(s: &App, p: &Pal, collapsed: bool, count: usize) -> Option<El> {
    (collapsed && s.settings.new_navigation.show_count).then(|| count_badge(p, count))
}

/// How many sessions a folded section holds, in a badge after its name.
pub(crate) fn count_badge(p: &Pal, count: usize) -> El {
    el().key("count-badge").h(14.0).min_w(14.0).px(4.0).radius(7.0).fill(p.layer2).center().ml(2.0)
        .child(text(count.to_string()).font(COUNT).color(p.faint))
}