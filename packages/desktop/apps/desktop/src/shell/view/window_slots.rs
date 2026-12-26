//! Resolves global window edge slots (`window.bottom`, `window.left` and `window.right`) alongside
//! the native `PerfPanel` for both the main shell and popped-out Settings windows.

use opencode_plugin_spec::SlotName;
use rune::{Cx, col, row};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::WindowSlotRender;
use crate::shell::perf::SlotEdge;

/// Whether a global right-edge slot (`PerfPanel` or a running `window.right` plugin) currently
/// narrows `window-main`, so `shell()` keeps `window-main` measured before any side panel mounts.
pub(super) fn has_right_edge(s: &App) -> bool {
    crate::shell::perf::active_edge(s) == Some(SlotEdge::Right)
        || crate::plugin_host::has_running_slot(s, SlotName::WindowRight)
}

/// Whether a running `window.left` plugin currently narrows `window-main` from the leading edge.
pub(super) fn has_left_edge(s: &App) -> bool {
    crate::plugin_host::has_running_slot(s, SlotName::WindowLeft)
}

/// Resolves the global edge slots (`window.bottom`, `window.left` and `window.right`) plus the
/// native `PerfPanel`, reading layout sizes strictly when a running plugin or visible native panel
/// occupies that edge (zero resize cost while closed/dormant).
/// Resolves the global `window.top` strip slot without reading layout sizes when dormant/empty.
pub fn resolve_window_top(s: &App, p: &Pal, cx: &mut Cx<App>, include_route_session: bool) -> WindowSlotRender {
    let want = crate::plugin_host::has_running_slot(s, SlotName::WindowTop);
    let dims = want.then(|| cx.layout_size("zoom")).flatten().map(|[w, h]| [w.round(), h.round()]);
    crate::plugin_host::window_slot(s, p, SlotName::WindowTop, include_route_session, dims, col().key("plugin-window-top").w_full())
}

pub fn resolve_window_slots(
    s: &App,
    p: &Pal,
    cx: &mut Cx<App>,
    include_route_session: bool,
    right_top: f32,
    right_foot: f32,
    titlebar_h: f32,
) -> (WindowSlotRender, WindowSlotRender, WindowSlotRender) {
    let perf_edge = crate::shell::perf::active_edge(s);
    let want_bottom = crate::plugin_host::has_running_slot(s, SlotName::WindowBottom)
        || perf_edge == Some(SlotEdge::Bottom);
    let want_left = has_left_edge(s);
    let want_right = has_right_edge(s);
    let zoom_sz = (want_bottom || want_left || want_right).then(|| cx.layout_size("zoom")).flatten();
    let bottom_dims = want_bottom
        .then_some(zoom_sz)
        .flatten()
        .map(|[w, h]| [w.round(), (h - titlebar_h - right_top - right_foot).max(0.0).round()]);
    let body_layout_sz = (want_left || want_right).then(|| cx.layout_size("window-body")).flatten();
    let edge_dims = if want_left || want_right {
        let body_sz = body_layout_sz
            .or_else(|| zoom_sz.map(|[w, h]| [w, (h - titlebar_h).max(0.0)]));
        body_sz.map(|[w, h]| [w.round(), (h - right_top - right_foot).max(0.0).round()])
    } else {
        None
    };
    let bottom_host = col().key("plugin-window-bottom").w_full();
    let left_host = row().key("plugin-window-left").h_full().pt(right_top).pb(right_foot);
    let right_host = row().key("plugin-window-right").h_full().pt(right_top).pb(right_foot);
    let mut bottom = crate::plugin_host::window_slot(
        s,
        p,
        SlotName::WindowBottom,
        include_route_session,
        bottom_dims,
        bottom_host,
    );
    let left = crate::plugin_host::window_slot(
        s,
        p,
        SlotName::WindowLeft,
        include_route_session,
        edge_dims,
        left_host,
    );
    let mut right = crate::plugin_host::window_slot(
        s,
        p,
        SlotName::WindowRight,
        include_route_session,
        edge_dims,
        right_host,
    );
    if perf_edge == Some(SlotEdge::Bottom) {
        let bottom_h =
            crate::shell::perf::outer_extent(s, SlotEdge::Bottom, bottom_dims, zoom_sz, cx);
        let mut host = col().key("native-perf-bottom").shrink_by(0.0);
        host = match cx
            .layout_with("window-column", |r| r[2])
            .or_else(|| zoom_sz.map(|[w, _]| w))
        {
            Some(w) if w.is_finite() && w > 0.0 => host.w(w),
            _ => host.w_full(),
        };
        if let Some(h) = bottom_h {
            host = host.h(h);
        }
        if let Some(el) =
            crate::shell::perf::render_edge(s, SlotEdge::Bottom, bottom_dims, zoom_sz, host)
        {
            bottom.elements.push(el);
            bottom.visible = true;
        }
    }
    if perf_edge == Some(SlotEdge::Right) {
        let right_w =
            crate::shell::perf::outer_extent(s, SlotEdge::Right, edge_dims, zoom_sz, cx);
        let mut host = row().key("native-perf-right").shrink_by(0.0).pt(right_top).pb(right_foot);
        if let Some(w) = right_w {
            host = host.w(w);
        }
        host = match body_layout_sz {
            Some([_, h]) if h.is_finite() && h > 0.0 => host.h(h),
            _ => host.h_full(),
        };
        if let Some(el) =
            crate::shell::perf::render_edge(s, SlotEdge::Right, edge_dims, zoom_sz, host)
        {
            right.elements.push(el);
            right.visible = true;
        }
    }
    (left, bottom, right)
}
