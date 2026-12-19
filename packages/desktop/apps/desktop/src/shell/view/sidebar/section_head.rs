//! The sidebar's shared section header and row-tone helpers: `Sessions` header (`list_header`),
//! section headings (Recent's `navigation/list/section.rs` and
//! Manual's `sections/header.rs`), and the project-group badge slot and inline chevron.

use super::*;

/// Uniform 13 pt / 440 UI type shared across top nav, `Sessions`, section/project headers, and
/// session rows (`UI` from `opencode-ui`).
pub(crate) const LABEL: TextStyle = UI;
pub(crate) const H: f32 = 24.0;
pub(crate) const RADIUS: f32 = 4.0;
/// Whitespace separating global nav actions from `Sessions` (wider than `GROUP_GAP`).
pub(crate) const NAV_GAP: f32 = 20.0;
/// Space below the `Sessions` header (`list_header`), shared with Recent's virtualization offset.
pub(crate) const LIST_HEADER_GAP: f32 = 8.0;
/// Space above every section after the first (matching `opencode_runtime::sections::model::SECTION_GAP`).
pub(crate) const GROUP_GAP: f32 = 18.0;
/// Tight gap between a project header and its first session (9:1 proximity against `GROUP_GAP`).
pub(crate) const GROUP_BODY_GAP: f32 = 2.0;
/// The label's start, on the rows' own.
pub(crate) const PAD_START: f32 = 8.0;
pub(crate) const GAP: f32 = 4.0;
/// How wide text in the sidebar fades out where it doesn't fit (side tabs' titles), instead of an ellipsis.
pub(crate) const FADE: f32 = 16.0;
const COUNT: TextStyle = TextStyle::new(10.0, 440.0).lh(10.0);
const COUNT_H: f32 = 14.0;
const COUNT_OFFSET_CAP: usize = 128;

thread_local! {
    static COUNT_OFFSETS: opencode_ui::metrics_cache::StampCache<(usize, u32), (f32, f32), COUNT_OFFSET_CAP> =
        const { opencode_ui::metrics_cache::StampCache::new() };
}

fn clear_count_offsets_on_rest() {
    COUNT_OFFSETS.try_with(opencode_ui::metrics_cache::StampCache::clear).ok();
}

/// Optical `(dx, dy)` shift in points centering `label`'s rendered glyph ink inside its laid-out
/// text box at the active display scale (matching `session_view::tools::codemode`).
fn measure_count_offset(label: &str, scale: f32) -> Option<(f32, f32)> {
    let (w, h) = rune::text::measure(label, &[], COUNT, None);
    let f = scale / 8.0;
    let at_scale = TextStyle {
        size: COUNT.size * f,
        line_height: COUNT.line_height * f,
        tracking: COUNT.tracking * f,
        optical_size: rune::OpticalSize::Fixed(COUNT.size),
        ..COUNT
    };
    let [cx, cy] = rune::text::ink(label, at_scale)
        .map(|coarse| coarse.centre().map(|v| v / f))
        .or_else(|| rune::text::ink(label, COUNT).map(|fine| fine.centre()))?;
    let snap = |v: f32| (v * scale).round() / scale;
    Some((snap(w / 2.0 - cx), snap(h / 2.0 - cy)))
}

fn count_offset(count: usize, label: &str) -> (f32, f32) {
    let scale = opencode_ui::scroller::device_scale().max(1.0);
    let key = (count, scale.to_bits());
    COUNT_OFFSETS
        .try_with(|cache| {
            cache.get_or_measure(key, clear_count_offsets_on_rest, || {
                measure_count_offset(label, scale).map(|off| (off, true))
            })
        })
        .unwrap_or_else(|_| measure_count_offset(label, scale))
        .unwrap_or((0.0, 0.0))
}

/// Session row font: matches `UI` (`13 pt / 440`), nudging active white text down to `400` in dark
/// mode to offset linear-light antialias bloom and halation on `#fafafa`.
pub(crate) fn row_font(p: &Pal, active: bool) -> TextStyle {
    if p.dark && active {
        TextStyle { weight: 400.0, ..UI }
    } else {
        UI
    }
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

/// Collapsible section headers stay pill-free (badge lifts, label steps to `p.muted`, chevron fades in).
pub(crate) fn header_hover() -> Color {
    Color::TRANSPARENT
}

/// 16 pt leading slot for a project group: keeps `glyph` on the shared 16 pt icon grid, softening
/// it to `0.75` opacity at rest and lifting to `1.0` on hover.
pub(crate) fn project_badge_slot(glyph: El) -> El {
    el().key("avatar").size(16.0, 16.0).center().child(glyph).group_opacity(0.75, 1.0)
}

/// Inline 12 pt disclosure chevron placed right after a project name (visible on hover, while
/// `collapsed`, or at rest on touch devices where `hover_none` is true).
pub(crate) fn inline_chevron(p: &Pal, collapsed: bool, hover_none: bool) -> El {
    icon(&ic::CHEVRON_DOWN, 12.0)
        .key("inline-chev")
        .a11y_hidden()
        .color(p.icon_faint)
        .group_color(p.icon_muted)
        .icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
        .mirror_in_rtl()
        .group_opacity(if collapsed || hover_none { 1.0 } else { 0.0 }, 1.0)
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
        .hover_motion(INSTANT, INSTANT)
        .motion(super::row_motion::GLIDE)
        .transition(rune::Transition::opacity().springs(rune::SpringPair::new(super::row_motion::GLIDE, Spring::new(0.16, 0.0))))
}

/// A header's end cluster: the end slot (`sections::head_end_slot`).
pub(crate) fn tail(slot: El) -> El {
    row().key("tail").gap(3.0).center_y().child(slot)
}

/// The end padding for `.pr` after a header's `tail`: its mark on the rows' status column.
pub(crate) const PAD_END: f32 = 4.0;

/// The list's own header, in either sort: quiet `Sessions` landmark with the List options button,
/// on the rows' status column (2 pt from the end), below the pins and above the sections.
pub(crate) fn list_header(s: &App, p: &Pal) -> El {
    row()
        .key("list-header")
        .w_full()
        .h(H)
        .mb(LIST_HEADER_GAP)
        .pl(PAD_START)
        .pr(2.0)
        .center_y()
        .child(label(opencode_i18n::t!("navigation.view.sessions").to_owned(), heading_ink(p), false))
        .child(el().grow(1.0))
        .child(crate::shell::navigation::customize::button(s, p))
}

/// [`count_badge`] while `collapsed`, unless List options › Show on row › Session count is off.
pub(crate) fn folded_count(s: &App, p: &Pal, collapsed: bool, count: usize) -> Option<El> {
    (collapsed && s.settings.new_navigation.show_count).then(|| count_badge(p, count))
}

/// How many sessions a folded section holds, in a badge after its name.
/// Single-digit counts use a fixed `14 × 14 pt` circle (avoiding horizontal padding stretching
/// them into an oval); wider counts expand into a capsule with symmetric padding.
pub(crate) fn count_badge(p: &Pal, count: usize) -> El {
    let label = count.to_string();
    let (dx, dy) = count_offset(count, &label);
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
