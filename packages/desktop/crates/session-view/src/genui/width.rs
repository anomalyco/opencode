//! Timeline column and pane width readers for generative UI, diagrams, code blocks, and tables.

use std::rc::Rc;

use opencode_ui::virtual_key::with_prefixed_key;

use crate::TimelineHost;

/// Floor-bucket step for Mermaid diagram `max_width` when the chat column narrows below
/// `content_w`. Diagrams sit inside a horizontal scroll box and scale to fit `<= max_width`,
/// so flooring prevents spurious horizontal scrollbars while cutting full SVG re-layouts 16x.
const DIAGRAM_STEP: f32 = 16.0;
/// Floor-bucket step for table and wide-table bleed widths (matches `row_height::col_bucket`).
const TABLE_STEP: f32 = 4.0;

/// How a timeline width reader responds to in-flight drags and host-driven width transitions.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WidthMode {
    /// Hold the pre-flight width while a divider drag or width spring is active.
    Held,
    /// Jump to the host's target width during a non-drag transition; otherwise read live width.
    LiveOrTarget,
}

fn clamped_column_bits(r: [f32; 4]) -> u32 {
    let max_w = crate::style::content_w().max(0.0);
    (r[2] - crate::style::sides()).clamp(0.0, max_w).to_bits()
}

fn bucketed_diagram_bits(r: [f32; 4]) -> u32 {
    let max_w = crate::style::content_w().max(0.0);
    let w = (r[2] - crate::style::sides()).clamp(0.0, max_w);
    let snapped = if w >= max_w { max_w } else { (w / DIAGRAM_STEP).floor() * DIAGRAM_STEP };
    snapped.to_bits()
}

fn bucketed_block_bits(r: [f32; 4]) -> u32 {
    let max_w = crate::style::content_w().max(0.0);
    let w = (r[2] - crate::style::sides()).clamp(0.0, max_w);
    (if w >= max_w { max_w } else { (w / TABLE_STEP).floor() * TABLE_STEP }).to_bits()
}

fn pane_inner_bits(r: [f32; 4]) -> u32 {
    let w = (r[2] - crate::style::sides()).max(0.0);
    ((w / TABLE_STEP).floor() * TABLE_STEP).to_bits()
}

/// Whether `session` belongs to the host's primary timeline frame (`timeline_frame()`).
///
/// When `s.timeline_frame()` is `Some(_)`, global keys (`"timeline-area"`, `"timeline"`),
/// `timeline_frame()`, `timeline_target_width()`, and `held_width()` belong to the primary
/// session (`displayed_session_id` / `active_session_id`). Secondary timelines such as `/btw`
/// side threads mounted in a side panel measure their own `scroll-{session}` viewport instead.
pub(crate) fn is_primary_session<S: TimelineHost>(s: &S, session: Option<&str>) -> bool {
    if s.timeline_frame().is_none() {
        return true;
    }
    if let Some(id) = session {
        return s.displayed_session_id() == Some(id) || s.active_session_id() == Some(id);
    }
    match crate::recall::current_session_id() {
        Some(id) => s.displayed_session_id() == Some(&*id) || s.active_session_id() == Some(&*id),
        None => true,
    }
}

/// Keeps the timeline container rect warm in Rune's layout-read cache while returning a held or
/// target width, so landing avoids a `settle_layout_reads` Pass-1 discard.
fn keep_timeline_rect<S: TimelineHost>(s: &S, session: Option<&str>) {
    if !crate::timeline::keep_layout_rect("timeline-area") {
        if let Some(frame) = s.timeline_frame() {
            let _ = crate::timeline::keep_layout_rect(frame);
        } else if let Some(id) = session.or_else(|| s.active_session_id()) {
            let _ = with_prefixed_key("scroll-", id, crate::timeline::keep_layout_rect);
        }
    }
}

fn timeline_layout_bits<S: TimelineHost, F: Fn([f32; 4]) -> u32 + Copy + 'static>(
    s: &S,
    session: Option<&str>,
    mode: WidthMode,
    f: F,
) -> Option<u32> {
    if !is_primary_session(s, session) {
        let fallback = session.is_none().then(crate::recall::current_session_id).flatten();
        let id = session.or(fallback.as_deref())?;
        return with_prefixed_key("scroll-", id, |key| rune::memo::layout_with(key, f));
    }
    let override_w = match mode {
        WidthMode::Held => crate::timeline::held_width(),
        WidthMode::LiveOrTarget => s.timeline_target_width(),
    };
    if let Some(w) = override_w {
        keep_timeline_rect(s, session);
        return Some(f([0.0, 0.0, w, 0.0]));
    }
    rune::memo::layout_with("timeline-area", f).or_else(|| match s.timeline_frame() {
        Some(frame) => rune::memo::layout_with(frame, f),
        None => session
            .or_else(|| s.active_session_id())
            .and_then(|id| with_prefixed_key("scroll-", id, |key| rune::memo::layout_with(key, f))),
    })
}

/// Live inner width of the timeline pane (`pane_w - sides`), floor-bucketed to [`TABLE_STEP`] for
/// wide-table bleed modes (`Auto`, `BleedRight`, `BleedSymmetric`). Bypasses `held_width` so tables
/// reflow during divider drags instead of snapping on release, and uses the host's target width
/// during non-drag width transitions; `TABLE_STEP` skips subpixel ticks.
pub(crate) fn pane_width_for<S: TimelineHost>(s: &S, session: Option<&str>) -> f32 {
    let col_w = crate::style::content_w().max(0.0);
    timeline_layout_bits(s, session, WidthMode::LiveOrTarget, pane_inner_bits)
        .map_or(col_w, f32::from_bits)
}

/// Layout key of the timeline column container (`timeline_frame` when exposed, else `scroll-{id}`).
pub(crate) fn column_frame_key_for<S: TimelineHost>(
    s: &S,
    session: Option<&str>,
) -> Option<Rc<str>> {
    if is_primary_session(s, session)
        && let Some(frame) = s.timeline_frame()
    {
        return Some(Rc::from(frame));
    }
    let fallback = session.is_none().then(crate::recall::current_session_id).flatten();
    session
        .or(fallback.as_deref())
        .or_else(|| s.active_session_id())
        .map(|id| Rc::from(format!("scroll-{id}")))
}

pub(crate) fn column_frame_key<S: TimelineHost>(s: &S) -> Option<Rc<str>> {
    column_frame_key_for(s, None)
}

/// Like [`width`], preferring `session` over `active_session_id` when `timeline_frame` is absent.
pub(crate) fn width_for<S: TimelineHost>(s: &S, session: Option<&str>) -> f32 {
    timeline_layout_bits(s, session, WidthMode::Held, clamped_column_bits)
        .map_or_else(crate::style::content_w, f32::from_bits)
}

/// The width an outline lays out in: the timeline's content column, narrower in a narrow window.
/// Prefers the persistent host frame (`timeline_frame`, e.g. `"session"`) and clamps inside
/// `layout_with` so switching tabs never registers an uncached per-session `scroll-{id}` key
/// (which forces `settle_layout_reads` to discard Pass 1 and run a second full view pass) and
/// side-pane resizes while the chat pane stays wider than `content_w + sides` invalidate zero
/// row memos. Layout rects are in the zoomed shell's points already.
pub fn width<S: TimelineHost>(s: &S) -> f32 {
    width_for(s, None)
}

/// Like [`width_for`], floor-bucketed to [`DIAGRAM_STEP`] below `content_w` for Mermaid sizing.
pub(crate) fn diagram_width_for<S: TimelineHost>(s: &S, session: Option<&str>) -> f32 {
    timeline_layout_bits(s, session, WidthMode::Held, bucketed_diagram_bits)
        .map_or_else(crate::style::content_w, f32::from_bits)
}

/// Like [`width`], floor-bucketed to [`DIAGRAM_STEP`] below `content_w` for Mermaid diagram sizing.
pub fn diagram_width<S: TimelineHost>(s: &S) -> f32 {
    diagram_width_for(s, None)
}

/// Like [`width_for`], floor-bucketed to [`TABLE_STEP`] below `content_w` and held during drags.
pub(crate) fn block_width_for<S: TimelineHost>(s: &S, session: Option<&str>) -> f32 {
    timeline_layout_bits(s, session, WidthMode::Held, bucketed_block_bits)
        .map_or_else(crate::style::content_w, f32::from_bits)
}

/// Live [`block_width_for`] for tables, whose solved column widths come from `text_width`.
/// Uses the host's target width during non-drag width transitions.
pub(crate) fn table_width_for<S: TimelineHost>(s: &S, session: Option<&str>) -> f32 {
    timeline_layout_bits(s, session, WidthMode::LiveOrTarget, bucketed_block_bits)
        .map_or_else(crate::style::content_w, f32::from_bits)
}
