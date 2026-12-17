//! Placement geometry and popup spec for the native floating card.

use rune::popup::{
    PopupAnchorEdge, PopupAnchorRect, PopupGrabPolicy, PopupGravity, PopupPlacement, PopupSpec,
};
use rune::Direction;

use super::super::card::{
    ANCHOR_GAP, CardContent, GAP, INNER_W, NATIVE_ELEVATION_PAD, PAD, PROJECT, SERVER, TITLE, W,
};

pub(in super::super) fn build_spec(placement: PopupPlacement) -> PopupSpec {
    PopupSpec::new(placement)
        .grab(PopupGrabPolicy::None)
        .passive(true)
        .return_focus_on_dismiss(false)
        .dismiss_on_escape(false)
        .dismiss_on_outside_click(false)
        .dismiss_on_parent_deactivate(true)
}

pub(in super::super) fn measure_card_view_size(content: &CardContent, dir: Direction) -> (f32, f32) {
    let wrap = rune::text::RichLayoutOptions::new()
        .wrap_anywhere()
        .direction(dir);
    let project_h = (!content.project.is_empty())
        .then(|| rune::text::measure_with(&content.project, &[], PROJECT, Some(INNER_W), wrap).1);
    let title_h = (!content.title.is_empty())
        .then(|| rune::text::measure_with(&content.title, &[], TITLE, Some(INNER_W), wrap).1);
    let header_h = match (project_h, title_h) {
        (Some(p), Some(t)) => p + GAP + t,
        (Some(p), None) => p,
        (None, Some(t)) => t,
        (None, None) => 0.0,
    };
    let mut total_h = PAD * 2.0 + header_h;
    if !content.detail.is_empty() {
        total_h +=
            GAP + rune::text::measure_with(&content.detail, &[], PROJECT, Some(INNER_W), wrap).1;
    }
    if let Some(server) = &content.server {
        total_h += GAP + rune::text::measure(server, &[], SERVER, None).1;
    }
    // Include the transparent elevation pad so outer floating drops fit inside the panel.
    let pad = NATIVE_ELEVATION_PAD * 2.0;
    (W + pad, total_h.max(1.0) + pad)
}

pub(in super::super) fn build_placement(
    anchor_view: [f32; 4],
    card_view_size: (f32, f32),
    win_view_size: (f32, f32),
    zoom: f32,
    vertical: bool,
    dir: Direction,
) -> Option<PopupPlacement> {
    if !anchor_view.iter().all(|v| v.is_finite())
        || anchor_view[2] <= 0.0
        || anchor_view[3] <= 0.0
        || !zoom.is_finite()
        || zoom <= 0.0
    {
        return None;
    }
    let anchor_rect = PopupAnchorRect::new(
        anchor_view[0] * zoom,
        anchor_view[1] * zoom,
        anchor_view[2] * zoom,
        anchor_view[3] * zoom,
    );
    let size = (
        (card_view_size.0 * zoom).ceil().max(1.0),
        (card_view_size.1 * zoom).ceil().max(1.0),
    );
    // The measured size already includes NATIVE_ELEVATION_PAD on the anchor-facing edge; keep
    // the visible gap near ANCHOR_GAP by subtracting that pad from the placement gap.
    let gap = ((ANCHOR_GAP - NATIVE_ELEVATION_PAD) * zoom).max(0.0);
    let rtl = dir.is_rtl();
    let mut placement = match (vertical, rtl) {
        (true, false) => PopupPlacement::right_of(anchor_rect, size, gap),
        (true, true) => PopupPlacement::left_of(anchor_rect, size, gap),
        (false, false) => PopupPlacement::below(anchor_rect, size, gap),
        (false, true) => PopupPlacement::new(anchor_rect, size)
            .anchor(PopupAnchorEdge::BottomRight)
            .gravity(PopupGravity::BottomLeft)
            .gap_xy(0.0, gap),
    }
    .reactive(true);
    let (pw, ph) = (win_view_size.0 * zoom, win_view_size.1 * zoom);
    if pw.is_finite() && ph.is_finite() && pw > 0.0 && ph > 0.0 {
        placement = placement.parent_size(pw, ph);
    }
    placement.is_valid().then_some(placement)
}
