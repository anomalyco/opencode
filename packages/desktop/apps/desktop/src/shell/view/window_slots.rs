//! Resolves global window edge slots (`window.bottom` and `window.right`) alongside the native
//! `PerfPanel` for both the main shell and popped-out Settings windows.

use opencode_plugin_spec::SlotName;
use rune::{Cx, col, row};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::WindowSlotRender;
use crate::shell::perf::SlotEdge;

/// Resolves both global edge slots (`window.bottom` and `window.right`) plus the native
/// `PerfPanel`, reading layout sizes strictly when a running plugin or visible native panel
/// occupies that edge (zero resize cost while closed/dormant).
pub fn resolve_window_slots(
    s: &App,
    p: &Pal,
    cx: &mut Cx<App>,
    include_route_session: bool,
    right_top: f32,
    right_foot: f32,
    titlebar_h: f32,
) -> (WindowSlotRender, WindowSlotRender) {
    let perf_edge = crate::shell::perf::active_edge(s);
    let want_bottom = crate::plugin_host::has_running_slot(s, SlotName::WindowBottom)
        || perf_edge == Some(SlotEdge::Bottom);
    let want_right = crate::plugin_host::has_running_slot(s, SlotName::WindowRight)
        || perf_edge == Some(SlotEdge::Right);
    let zoom_sz = (want_bottom || want_right).then(|| cx.layout_size("zoom")).flatten();
    let bottom_dims = want_bottom
        .then_some(zoom_sz)
        .flatten()
        .map(|[w, h]| [w.round(), (h - titlebar_h - right_top - right_foot).max(0.0).round()]);
    let right_dims = if want_right {
        let body_sz = cx
            .layout_size("window-body")
            .or_else(|| zoom_sz.map(|[w, h]| [w, (h - titlebar_h).max(0.0)]));
        body_sz.map(|[w, h]| [w.round(), (h - right_top - right_foot).max(0.0).round()])
    } else {
        None
    };
    let bottom_host = col().key("plugin-window-bottom").w_full();
    let right_host = row().key("plugin-window-right").h_full().pt(right_top).pb(right_foot);
    let mut bottom = crate::plugin_host::window_slot(
        s,
        p,
        SlotName::WindowBottom,
        include_route_session,
        bottom_dims,
        bottom_host,
    );
    let mut right = crate::plugin_host::window_slot(
        s,
        p,
        SlotName::WindowRight,
        include_route_session,
        right_dims,
        right_host,
    );
    if perf_edge == Some(SlotEdge::Bottom)
        && let Some(el) = crate::shell::perf::render_edge(
            s,
            SlotEdge::Bottom,
            bottom_dims,
            zoom_sz,
            col().key("native-perf-bottom").w_full(),
        )
    {
        bottom.elements.push(el);
        bottom.visible = true;
    }
    if perf_edge == Some(SlotEdge::Right)
        && let Some(el) = crate::shell::perf::render_edge(
            s,
            SlotEdge::Right,
            right_dims,
            zoom_sz,
            row().key("native-perf-right").h_full().pt(right_top).pb(right_foot),
        )
    {
        right.elements.push(el);
        right.visible = true;
    }
    (bottom, right)
}
