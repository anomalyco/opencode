//! Strip status dot truth for browser tabs (`renderer.tsx:536-538` at `b9a60d9d`):
//! amber `prompt.tab` when waiting on the user while hidden, and blue `tab.activity` when an
//! agent opened or drove the tab while hidden.

#[cfg(not(target_arch = "wasm32"))]
use super::host::BrowserSurfaceHost;

/// True when tab `id` is waiting on user input while not visible in the side panel
/// (`prompt.tab` amber strip dot, `model.ts:900-904`).
#[cfg(not(target_arch = "wasm32"))]
pub fn browser_tab_asking(app: &dyn BrowserSurfaceHost, id: u64) -> bool {
    app.browser().host.tab(id).is_some_and(|t| t.prompts.waiting_on_user())
        && !app.is_browser_side_tab_visible(id)
}

/// True when an agent opened or used tab `id` while it was not visible (`tab.activity` blue dot).
#[cfg(not(target_arch = "wasm32"))]
pub fn browser_tab_unseen(app: &dyn BrowserSurfaceHost, id: u64) -> bool {
    app.browser().unseen_tabs.contains(&id) && !app.is_browser_side_tab_visible(id)
}

/// Marks tab `id` as having unseen agent activity when it is not currently visible to the user.
#[cfg(not(target_arch = "wasm32"))]
pub fn mark_browser_tab_unseen(app: &mut dyn BrowserSurfaceHost, id: u64) {
    if !app.is_browser_side_tab_visible(id) {
        app.browser_mut().unseen_tabs.insert(id);
    }
}

/// Drops unseen marks once a tab closes or becomes visible to the user.
/// When `!hard_hidden`, `host.visible_tabs()` was just synced to the active pane tabs,
/// avoiding per-frame `resolve_side_region()` and `String` key allocations.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn prune_browser_unseen(app: &mut dyn BrowserSurfaceHost, hard_hidden: bool) -> bool {
    let browser = app.browser_untracked();
    if browser.unseen_tabs.is_empty() {
        return false;
    }
    let side_closing = app.side_closing_active();
    let is_idle = matches!(browser.visibility.slide, super::poll::CloseSlide::Idle);
    let panel_surfaces_empty = browser.panel_surfaces.borrow().is_empty();
    if !hard_hidden
        && !side_closing
        && is_idle
        && panel_surfaces_empty
        && let super::poll::PaneTrack::Observed { visible, .. } = &browser.visibility.track
    {
        let host = &browser.host;
        if !browser.unseen_tabs.iter().any(|&id| host.tab(id).is_none() || visible.contains(&id)) {
            return false;
        }
        let b = app.browser_mut();
        let host = &b.host;
        let super::poll::PaneTrack::Observed { visible, .. } = &b.visibility.track else {
            return false;
        };
        let before = b.unseen_tabs.len();
        b.unseen_tabs.retain(|&id| host.tab(id).is_some() && !visible.contains(&id));
        return b.unseen_tabs.len() != before;
    }
    let embeds_empty = app.embeds_entries_empty();
    let stamp_eligible =
        hard_hidden && !side_closing && is_idle && panel_surfaces_empty && embeds_empty;
    let stamp = stamp_eligible.then(|| super::poll_fast::vis_stamp(app));
    if let Some(s) = stamp
        && browser.visibility.cache.unseen_stamp.get() == Some(s)
    {
        return false;
    }
    let ids: Vec<u64> = browser.unseen_tabs.iter().copied().collect();
    let mut changed = false;
    for id in ids {
        if app.browser_untracked().host.tab(id).is_none() || app.is_browser_side_tab_visible(id) {
            app.browser_mut().unseen_tabs.remove(&id);
            changed = true;
        }
    }
    let provably_static = stamp_eligible && !changed && {
        let (side_open, bottom_open) = (app.side_stored_open(), app.bottom_stored_open());
        (!side_open && !bottom_open)
            || super::poll_fast::try_fast_visible_pane_tabs(app, side_open, bottom_open)
                .is_some_and(|f| f.cacheable)
    };
    app.browser_untracked()
        .visibility
        .cache
        .unseen_stamp
        .set(if provably_static { stamp } else { None });
    changed
}