//! Placement geometry and popup spec for the native floating card.

use rune::popup::{
    MAX_POPUP_SHADOW_INSETS, PopupAnchorEdge, PopupAnchorRect, PopupGrabPolicy, PopupGravity,
    PopupPlacement, PopupSpec,
};
use rune::{Direction, WindowHandle};

use super::super::card::{
    ANCHOR_GAP, CardContent, FLOATING_SHADOW_INSET, GAP, INNER_W, PAD, PROJECT, SERVER, TITLE, W,
};

/// Whether native popup shadow bleed is known to composite transparently on `parent`.
///
/// Pinned Rune's X11 backend (`x11/window.rs`) treats any 32-bit TrueColor ARGB visual as
/// translucent without querying `_NET_WM_CM_S<screen>`, which paints a solid black margin on
/// uncomposited X11. On non-Apple Unix, return `Some(true)` only when confirmed to be running on
/// Wayland, `Some(false)` on X11, and `None` while no display has been reported yet (callers fail
/// closed to `false` without caching until a display arrives).
pub(in super::super) fn supports_shadow_bleed(parent: &WindowHandle) -> Option<bool> {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    {
        if let Some(id) = parent.display().and_then(|d| d.native_id()) {
            return Some(matches!(id, rune::NativeDisplayId::Wayland(_)));
        }
        let backend = rune::env::var("RUNE_UNIX_BACKEND")
            .or_else(|| rune::env::var("WINIT_UNIX_BACKEND"));
        match backend.as_deref().map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("wayland") => Some(true),
            Some(v) if v.eq_ignore_ascii_case("x11") => Some(false),
            _ => None,
        }
    }
    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
    {
        let _ = parent;
        Some(true)
    }
}

/// Symmetric shadow bleed (in window logical points) requested from `PopupHost` at `zoom`,
/// rounded up to whole points for Wayland integer geometry and capped at `MAX_POPUP_SHADOW_INSETS`.
/// Returns `0.0` when `allow_bleed` is `false` (for example X11 without a verified compositor).
pub(in super::super) fn requested_shadow_insets(zoom: f32, allow_bleed: bool) -> f32 {
    if !allow_bleed {
        return 0.0;
    }
    let z = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    (FLOATING_SHADOW_INSET * z).ceil().min(MAX_POPUP_SHADOW_INSETS)
}

pub(in super::super) fn build_spec(
    placement: PopupPlacement,
    zoom: f32,
    allow_bleed: bool,
) -> PopupSpec {
    PopupSpec::new(placement)
        .grab(PopupGrabPolicy::None)
        .passive(true)
        .native_shadow(false)
        .shadow_insets(requested_shadow_insets(zoom, allow_bleed))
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
    (W, total_h.max(1.0))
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
    let gap = (ANCHOR_GAP * zoom).max(0.0);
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
