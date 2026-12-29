//! The sidebar's shared section header and row-tone helpers: `Sessions` header (`list_header`),
//! section headings (Recent's `navigation/list/section.rs` and
//! Manual's `sections/header.rs`), and the project-group badge slot.

use super::*;

/// Uniform 13 pt / 440 UI type shared across top nav, `Sessions`, section/project headers, and
/// session rows (`UI` from `opencode-ui`).
pub(crate) const LABEL: TextStyle = UI;
pub(crate) const H: f32 = 28.0;
pub(crate) const RADIUS: f32 = 6.0;
/// Whitespace separating global nav actions from `Sessions` (wider than `GROUP_GAP`).
pub(crate) const NAV_GAP: f32 = 20.0;
/// Space below `list_header` (`Sessions` / `Projects`), matching `ROW_GAP` and Recent's
/// `Projects` header gap so Manual and Recent lay out identically.
pub(crate) const LIST_HEADER_GAP: f32 = 3.0;
/// Space above every section after the first (matching `opencode_runtime::sections::model::SECTION_GAP`).
pub(crate) const GROUP_GAP: f32 = 18.0;
/// Gap between a project header and its first session (matches `ROW_GAP` so toggling grouping
/// keeps row spacing steady).
pub(crate) const GROUP_BODY_GAP: f32 = 3.0;
/// The label's start, on the rows' own.
pub(crate) const PAD_START: f32 = 8.0;
/// Indent for rows nested under a leading-icon group header (project/server): aligns row text
/// (`24 + 8 = 32 pt`) with the header's label (`8 + 16 + 4 + 4 = 32 pt`) clear of the guide rail.
pub(crate) const GROUP_INDENT: f32 = 24.0;
pub(crate) const GAP: f32 = 4.0;
/// How wide text in the sidebar fades out where it doesn't fit (side tabs' titles), instead of an ellipsis.
pub(crate) const FADE: f32 = 16.0;
const COUNT: TextStyle = TextStyle::new(10.0, 440.0).lh(10.0);
const COUNT_H: f32 = 14.0;

/// Session row font: uniform `UI` (`13 pt / 440`) across active and inactive rows so selecting
/// a session never changes glyph widths or shifts text.
pub(crate) fn row_font(_p: &Pal, _active: bool) -> TextStyle {
    UI
}

/// Strictly two resting session inks: `p.muted` for inactive rows (idle, working, unread),
/// `p.text` for the active row (and pointer hover).
pub(crate) fn row_ink(p: &Pal, active: bool) -> Color {
    if active { p.text } else { p.muted }
}

/// Heading ink on `p.bg_deep`: `p.faint` in dark mode (`5.07:1`), darkened toward `p.muted` in
/// light mode when `p.faint` (`#808080`, `3.78:1`) falls below WCAG AA (`4.5:1`), yielding
/// `#737373` (`4.54:1`) on the default light theme while staying hue-true on tinted light themes.
pub(crate) fn heading_ink(p: &Pal) -> Color {
    if p.dark || p.forced {
        return p.faint;
    }
    let target = (p.bg_deep.luminance() + 0.05) / 4.55 - 0.05;
    let l_faint = p.faint.luminance();
    let l_muted = p.muted.luminance();
    if l_faint <= target || l_muted >= l_faint {
        return p.faint;
    }
    let t = ((l_faint - target) / (l_faint - l_muted)).clamp(0.0, 1.0);
    Color {
        r: p.faint.r + (p.muted.r - p.faint.r) * t,
        g: p.faint.g + (p.muted.g - p.faint.g) * t,
        b: p.faint.b + (p.muted.b - p.faint.b) * t,
        a: p.faint.a,
    }
}

/// 16 pt leading slot for a project group: keeps `glyph` on the shared 16 pt icon grid.
pub(crate) fn project_badge_slot(glyph: El) -> El {
    el().key("avatar").size(16.0, 16.0).center().child(glyph)
}

pub(crate) fn project_origin(server: &opencode_kit::servers::ServerKey) -> &'static str {
    use crate::servers::runtime;

    let listed_local = runtime::with_runtime_listed(|listed, _| {
        listed.iter().find(|entry| entry.key == *server).map(|entry| entry.server.is_local())
    });
    if listed_local.unwrap_or_else(|| runtime::is_local_sidecar(server)) {
        opencode_i18n::t!("rune.navigation.project.local")
    } else {
        opencode_i18n::t!("rune.navigation.project.remote")
    }
}

pub(crate) fn project_origin_badge(p: &Pal, origin: &'static str) -> El {
    row()
        .key("project-origin")
        .h(16.0)
        .px(5.0)
        .radius(4.0)
        .fill(p.layer2)
        .center_y()
        .child(text(origin).font(COUNT).color(p.muted))
}

/// `t` on one line, fading out over `FADE` where it runs past its box.
pub(crate) fn fade(t: El, font: TextStyle) -> El {
    t.truncate_fade_width(FADE / font.size)
}

/// A header's name in `color`, optionally brightening to `hover` when its row's hover group lights;
/// `lead` adds 4 pt when a 16 pt leading slot precedes it (`8 + 16 + 4 + 4 = 32 pt`).
pub(crate) fn heading(name: String, color: Color, hover: Option<Color>, lead: bool) -> El {
    let t = text(name).key("name").font(LABEL).color(color);
    let t = if let Some(h) = hover { t.group_color(h) } else { t };
    let label = fade(t.shrink().min_w(0.0), LABEL).dir(rune::Direction::Auto);
    if lead { label.ml(4.0) } else { label }
}

/// Non-hover-changing header label in `color`.
pub(crate) fn label(name: String, color: Color, lead: bool) -> El {
    heading(name, color, None, lead)
}

/// How a section header's row moves and answers the pointer, in either sort: it glides on
/// `GLIDE`, fades in and out, and lights at once under the pointer.
pub(crate) fn motion(head: El) -> El {
    head.hover_group_focus()
        .motion(super::row_motion::GLIDE)
        .transition(rune::Transition::opacity().springs(rune::SpringPair::new(super::row_motion::GLIDE, Spring::new(0.16, 0.0))))
}

/// A header's end cluster: the end slot (`sections::head_end_slot`).
pub(crate) fn tail(slot: El) -> El {
    row().key("tail").gap(3.0).center_y().child(slot)
}

/// The end padding for `.pr` after a header's `tail`: its mark on the rows' status column.
pub(crate) const PAD_END: f32 = 4.0;

/// A header's status end entering or leaving the status column: moves the same distance and on
/// the same spring as the options button's shift to make room for it, so the pair keeps pace.
/// The header clip trims it at the section's inline-end edge until it slides in; nothing under
/// Reduce Motion.
fn status_in(s: &App) -> rune::Transition {
    if *s.appearance_state.reduced_motion {
        return rune::Transition::none();
    }
    let dx = super::sections::SLOT + GAP + 2.0;
    let dx = match crate::view::ui_direction() {
        rune::Direction::Rtl => -dx,
        _ => dx,
    };
    rune::Transition::offset(dx, 0.0).springs(rune::SpringPair::new(super::row_motion::GLIDE, super::row_motion::GLIDE))
}

/// Puts `end` (`tail`) and, with `options` (the list's first header), the List options button at
/// `head`'s end, returning it and the end padding for `.pr`. The button goes before a `marked`
/// end so the mark stays on the rows' status column; with none, the button takes that column
/// (2 pt from the end) and the end, empty at rest, goes before it. Folded, the button shows only
/// while the header is hovered or its menu is open.
pub(crate) fn end(s: &App, p: &Pal, head: El, end: El, marked: bool, options: bool, collapsed: bool) -> (El, f32) {
    use crate::shell::navigation::customize;
    let on_hover = options && collapsed && !session_view::style::hover_none() && !s.popup.open_at(customize::ANCHOR);
    let btn = options.then(|| if on_hover { customize::revealed_button(s, p).group_opacity(0.0, 1.0) } else { customize::button(s, p) });
    // With the options button, distinct keys per placement let a mark mount in the status column
    // instead of reusing the pre-button node and gliding across under the button; the status tail
    // exits back to the inline end in step. Headers without it keep the stable tail key so hover
    // actions (project new-session +, remove ✕) do not remount or slide with status changes.
    let (lead_end, options, trail_end, pad_end) = match btn {
        Some(btn) if marked => (None, Some(btn), Some(end.key("tail-status").transition(status_in(s))), PAD_END),
        Some(btn) => (Some(end.key("tail-lead")), Some(btn), None, 2.0),
        None => (None, None, Some(end), PAD_END),
    };
    let with_options = options.is_some();
    let head = head.children(lead_end).children(options).children(trail_end);
    (if with_options { head.clip_soft(0.0) } else { head }, pad_end)
}

/// The list's own header (Manual sort, and Recent when no section header is present): quiet
/// `Sessions` (or `Projects` when grouped by Project) landmark with the List options button,
/// on the rows' status column (2 pt from the end), below the pins and above the sections.
pub(crate) fn list_header(s: &App, p: &Pal) -> El {
    let nav = &s.settings.new_navigation;
    let by_project = if nav.recent_list() {
        nav.group_by == opencode_feature_settings::new_navigation::GroupBy::Project
    } else {
        nav.manual_group_by == opencode_feature_settings::new_navigation::ManualGroupBy::Project
    };
    let title = if by_project {
        opencode_i18n::t!("home.projects")
    } else {
        opencode_i18n::t!("navigation.view.sessions")
    };
    row()
        .key("list-header")
        .w_full()
        .h(H)
        .mb(LIST_HEADER_GAP)
        .pl(PAD_START)
        .pr(2.0)
        .center_y()
        .child(label(title.to_owned(), heading_ink(p), false))
        .child(el().grow(1.0))
        .child(crate::shell::navigation::customize::button(s, p))
}

/// Collapsible `Pinned` section header at the top of `pinned_area`, folded via `navigation::state`.
pub(crate) fn pinned_header(s: &App, p: &Pal, collapsed: bool, count: usize) -> El {
    motion(
        row()
            .key("pinned-header")
            .role("button")
            .label_static(opencode_i18n::t!("sidebar.recent.pinned"))
            .expanded(!collapsed)
            .w_full()
            .h(H)
            .pl(PAD_START)
            .pr(PAD_END)
            .gap(GAP)
            .center_y()
            .radius(RADIUS)
            .hover(p.hover)
            .focus_inset(p),
    )
    .on_press(|s: &mut App, _: &mut Tx| {
        let c = &mut crate::shell::navigation::state_mut(s).collapsed;
        if !c.remove("pinned") {
            c.insert("pinned".to_owned());
        }
    })
    .child(heading(opencode_i18n::t!("sidebar.recent.pinned").to_owned(), heading_ink(p), Some(p.muted), false))
    .children(folded_count(s, p, collapsed, count))
}

/// [`count_badge`] while `collapsed`, unless List options › Show › Session count is off.
pub(crate) fn folded_count(s: &App, p: &Pal, collapsed: bool, count: usize) -> Option<El> {
    (collapsed && s.settings.new_navigation.show_count).then(|| count_badge(p, count))
}

/// How many sessions a folded section holds, in a badge after its name.
/// Single-digit counts use a fixed `14 × 14 pt` circle (avoiding horizontal padding stretching
/// them into an oval); wider counts expand into a capsule with symmetric padding.
pub(crate) fn count_badge(p: &Pal, count: usize) -> El {
    let label = count.to_string();
    let (dx, dy) = opencode_ui::keycap::badge_optical_offset(&label, COUNT);
    let pill = if label.len() == 1 {
        row().size(COUNT_H, COUNT_H)
    } else {
        row().h(COUNT_H).min_w(COUNT_H).px(4.0)
    };
    pill.key("count-badge")
        .radius(COUNT_H * 0.5)
        .fill(p.layer2)
        .center()
        .ml(2.0)
        .child(text(label).font(COUNT).color(p.faint).offset(dx, dy))
}
