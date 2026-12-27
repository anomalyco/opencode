//! Refreshes tracked pane viewports and delegates unambiguous fast visible-tab resolution to the host.

use super::super::host::{BrowserPaneTarget, BrowserSurfaceHost, FastVisibleTabs};
use super::super::poll;

/// Refreshes `pane_viewports` via interior mutability and returns `true` when visibility state
/// is completely unchanged (read-only fast exit, zero `Tracked<BrowserPane>` write).
pub(in super::super) fn refresh_viewports_and_match_track<I>(
    app: &dyn BrowserSurfaceHost,
    panes: poll::OpenPanes,
    side_closing: bool,
    occluded_pane_tabs: &[u64],
    current: I,
) -> bool
where
    I: Iterator<Item = (Option<BrowserPaneTarget>, u64)> + Clone,
{
    let browser = app.browser_untracked();
    let host_vis = browser.host.visible_tabs();
    let mut vps = browser.visibility.pane_viewports.get();
    let mut updated = false;
    if let poll::PaneTrack::Observed { visible_panes, .. } = &browser.visibility.track {
        for &(p, id) in visible_panes {
            let slot_idx = poll::pane_index(p);
            if host_vis.contains(&id)
                && let Some(vp) =
                    browser.host.tab(id).and_then(browser_pane::BrowserTab::laid_viewport)
                && vps[slot_idx] != Some(vp)
            {
                vps[slot_idx] = Some(vp);
                updated = true;
            }
        }
    }
    for (pane, id) in current.clone() {
        if let Some(p) = pane {
            let slot_idx = poll::pane_index(p);
            if host_vis.contains(&id)
                && let Some(vp) =
                    browser.host.tab(id).and_then(browser_pane::BrowserTab::laid_viewport)
                && vps[slot_idx] != Some(vp)
            {
                vps[slot_idx] = Some(vp);
                updated = true;
            }
        }
    }
    if updated {
        browser.visibility.pane_viewports.set(vps);
    }
    let vis = &browser.visibility;
    let sid = app.panel_session_id();
    let same_track = matches!(
        &vis.track,
        poll::PaneTrack::Observed { session_id: ps, panes: pp, visible: pv, visible_panes: pvp }
            if ps.as_deref() == sid
                && *pp == panes
                && pv.iter().copied().eq(current.clone().map(|(_, id)| id))
                && pvp.iter().copied().eq(current.clone().filter_map(|(p, id)| p.map(|p| (p, id))))
    );
    matches!(vis.slide, poll::CloseSlide::Idle)
        && !side_closing
        && same_track
        && vis.occluded_pane_tabs == occluded_pane_tabs
        && host_vis.iter().copied().eq(current.map(|(_, id)| id))
}

/// Resolves visible browser tabs across open panes (`Side`, `Split`, `Bottom`) without calling
/// `resolve_side_region()` / `surfaces_version_for()` when every open pane that could display a
/// browser tab (or `ui.browserSurface`) has an unambiguous listed active tab.
#[inline]
pub(in super::super) fn try_fast_visible_pane_tabs(
    app: &dyn BrowserSurfaceHost,
    side_is_open: bool,
    bottom_is_open: bool,
) -> Option<FastVisibleTabs> {
    app.try_fast_visible_pane_tabs(side_is_open, bottom_is_open)
}