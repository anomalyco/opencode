//! Strip status dot truth for browser tabs (`renderer.tsx:536-538` at `b9a60d9d`):
//! amber `prompt.tab` when waiting on the user while hidden, and blue `tab.activity` when an
//! agent opened or drove the tab while hidden.

#[cfg(not(target_arch = "wasm32"))]
use crate::{App, panels::panel_key};

#[cfg(not(target_arch = "wasm32"))]
use super::PLUGIN;

#[cfg(not(target_arch = "wasm32"))]
impl App {
    /// True when tab `id` is waiting on user input while not visible in the side panel
    /// (`prompt.tab` amber strip dot, `model.ts:900-904`).
    pub fn browser_tab_asking(&self, id: u64) -> bool {
        let key = panel_key(PLUGIN, &id.to_string());
        self.workspace_panes.browser.host.tab(id).is_some_and(|t| t.prompts.waiting_on_user())
            && !self.side_tab_visible(&key)
    }

    /// True when an agent opened or used tab `id` while it was not visible (`tab.activity` blue dot).
    pub fn browser_tab_unseen(&self, id: u64) -> bool {
        let key = panel_key(PLUGIN, &id.to_string());
        self.workspace_panes.browser.unseen_tabs.contains(&id) && !self.side_tab_visible(&key)
    }

    /// Marks tab `id` as having unseen agent activity when it is not currently visible to the user.
    pub fn mark_browser_tab_unseen(&mut self, id: u64) {
        let key = panel_key(PLUGIN, &id.to_string());
        if !self.side_tab_visible(&key) {
            self.workspace_panes.browser.unseen_tabs.insert(id);
        }
    }

    /// Drops unseen marks once a tab closes or becomes visible to the user.
    /// When `!hard_hidden`, `host.visible_tabs()` was just synced to the active pane tabs,
    /// avoiding per-frame `resolve_side_region()` and `String` key allocations.
    pub(super) fn prune_browser_unseen(&mut self, hard_hidden: bool) -> bool {
        let browser = rune::Tracked::untracked(&self.workspace_panes.browser);
        if browser.unseen_tabs.is_empty() {
            return false;
        }
        let side_closing = self.kernel.slots.untracked(&crate::panels::SIDE).closing.session().is_some();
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
            let b: &mut super::BrowserPane = &mut self.workspace_panes.browser;
            let host = &b.host;
            let super::poll::PaneTrack::Observed { visible, .. } = &b.visibility.track else { return false };
            let before = b.unseen_tabs.len();
            b.unseen_tabs.retain(|&id| host.tab(id).is_some() && !visible.contains(&id));
            return b.unseen_tabs.len() != before;
        }
        let embeds_empty = self
            .kernel
            .slots
            .untracked(&crate::plugin_host::native::embeds::EMBEDS)
            .entries
            .is_empty();
        let stamp_eligible = hard_hidden && !side_closing && is_idle && panel_surfaces_empty && embeds_empty;
        let stamp = stamp_eligible.then(|| super::poll_fast::vis_stamp(self));
        if let Some(s) = stamp && browser.visibility.cache.unseen_stamp.get() == Some(s) {
            return false;
        }
        let ids: Vec<u64> = browser.unseen_tabs.iter().copied().collect();
        let mut changed = false;
        for id in ids {
            let key = panel_key(PLUGIN, &id.to_string());
            if rune::Tracked::untracked(&self.workspace_panes.browser).host.tab(id).is_none()
                || self.side_tab_visible(&key)
            {
                self.workspace_panes.browser.unseen_tabs.remove(&id);
                changed = true;
            }
        }
        let provably_static = stamp_eligible && !changed && {
            let (side_open, bottom_open) = (self.side_stored_open(), self.bottom_stored_open());
            (!side_open && !bottom_open)
                || super::poll_fast::try_fast_visible_pane_tabs(self, side_open, bottom_open)
                    .is_some_and(|f| f.cacheable)
        };
        rune::Tracked::untracked(&self.workspace_panes.browser)
            .visibility
            .cache
            .unseen_stamp
            .set(if provably_static { stamp } else { None });
        changed
    }
}
