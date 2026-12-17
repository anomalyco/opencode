//! Bind review events and effects to browser tabs, window layout, and user input.

use std::time::Duration;

use browser_policy::{
    AppSchemeAction, AppSchemeSource, classify_app_link, is_confirmed_app_scheme_url,
    is_strict_rfc3986_uri,
};
use rune::Tx;
use rune::time::Instant;

use super::super::copy_link_with_toast;
use super::{
    AppLinkPhase, AppLinkReview, ReviewEffect, ReviewEvent, TabAnchor, TargetMeasure, TtlPhase,
    WindowBound, step_review,
};
use crate::App;
use crate::surfaces::browser::PLUGIN;

const REVIEW_TTL_SECS: u64 = 60;

fn random_review_token() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        write!(out, "{b:02x}").ok();
    }
    Some(out)
}

impl App {
    pub(crate) fn queue_browser_app_link_review(&mut self, sid: &str, href: &str, source: AppSchemeSource) -> bool {
        if classify_app_link(href, source).is_none() {
            return false;
        }
        // Never fall back to another session's focused browser tab (`review-rd-tools.md` §2).
        let active = crate::servers::runtime::active(self);
        let existing = self.active_browser_tab_for_session_on(active, sid).or_else(|| {
            self.workspace_panes.browser.tabs_for(active, sid)?.iter().rev().copied()
                .find(|&id| self.workspace_panes.browser.host.tab(id).is_some())
        });
        let tab_id = if let Some(id) = existing {
            let key = crate::panels::panel_key(PLUGIN, &id.to_string());
            self.open_side_tab_for_session(sid, &key, None, false, false);
            id
        } else {
            self.open_new_browser_tab_for_session(Some(sid), "about:blank", None, true)
        };
        self.queue_browser_app_link_review_for_tab(tab_id, href, source)
    }

    pub(crate) fn queue_browser_app_link_review_for_tab(&mut self, tab_id: u64, href: &str, source: AppSchemeSource) -> bool {
        let Some(tab) = self.workspace_panes.browser.host.tab(tab_id) else { return false };
        // Defense-in-depth (Finding 4): page-origin app links are permitted ONLY on default,
        // non-agent, non-preview tabs (never `RemoteServer`, `Private`, `Artifact`, or `Preview`).
        if source == AppSchemeSource::Page
            && (!matches!(tab.context, browser_pane::ContextKind::Default)
                || tab.prompts.agent_driven
                || tab.preview.is_some())
        {
            return false;
        }
        if !is_strict_rfc3986_uri(href) {
            return false;
        }
        let Some(mut action) = classify_app_link(href, source) else { return false };
        // Official (`refusal-notice.ts:52-54`, `chromium.ts:377,399,424,871,887,907`):
        // page editor schemes downgrade to Copy without direct user input on this document.
        if source == AppSchemeSource::Page
            && !tab.prompts.doc.document_input
            && browser_policy::is_page_only_app_scheme(href)
        {
            action = AppSchemeAction::Copy;
        }
        let Some(token) = random_review_token() else { return false };
        let anchor = if !tab.loading {
            TabAnchor::Settled(tab.url.clone())
        } else if source == AppSchemeSource::Conversation {
            TabAnchor::UnsettledConversation
        } else {
            TabAnchor::UnsettledPage(tab.url.clone())
        };
        let ttl = if matches!(action, AppSchemeAction::Open | AppSchemeAction::Mail) {
            TtlPhase::Unscheduled
        } else {
            TtlPhase::CopyOnly
        };
        self.workspace_panes.browser.active_app_reviews.borrow_mut().insert(
            tab_id,
            AppLinkReview {
                token,
                tab_id,
                url: href.to_owned(),
                source,
                action,
                expires_at: Instant::now() + Duration::from_secs(REVIEW_TTL_SECS),
                anchor,
                measure: TargetMeasure::Unmeasured,
                win: WindowBound::Unknown,
                ttl,
                phase: AppLinkPhase::Unshown,
            },
        );
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        true
    }

    /// Drains page-origin `EngineMsg::AppLinkBlocked` notices and prunes/expires active reviews.
    pub(crate) fn poll_app_link_reviews(&mut self) -> bool {
        let mut changed = false;
        if self.workspace_panes.browser.host.has_app_links() {
            let links: Vec<_> = self.workspace_panes.browser.host.drain_app_links().collect();
            for (tab_id, url) in links {
                if !crate::plugin_host::native::embeds::is_embed_tab(self, tab_id)
                    && self.queue_browser_app_link_review_for_tab(tab_id, &url, AppSchemeSource::Page)
                {
                    changed = true;
                }
            }
        }
        changed |= self.sync_app_link_reviews();
        changed
    }

    pub(crate) fn is_browser_tab_drawn_in_open_pane(&self, tab_id: u64) -> bool {
        if self.plugins.window_blurred.get()
            || self.narrow()
            || self.settings_open()
            || !self.browser_tab_owner(tab_id).is_some_and(|(srv, owner)| self.browser_panel_shows(srv, owner))
        {
            return false;
        }
        let key = crate::panels::panel_key(PLUGIN, &tab_id.to_string());
        if !self.side_tab_visible(&key) {
            return false;
        }
        let Some(sid) = self.panel_session_id() else { return false };
        let Some(pane) = self
            .kernel
            .slots
            .get(&crate::panels::SIDE)
            .sessions
            .get(sid)
            .map(|st| crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, &key))
        else {
            return false;
        };
        self.shown_new_tab(sid, pane, Some(&key)).is_none()
    }

    pub(crate) fn is_browser_tab_currently_selected_and_open(&self, tab_id: u64) -> bool {
        self.is_browser_tab_drawn_in_open_pane(tab_id)
    }

    /// Tears down reviews whose tab closed/navigated/loaded/hid or window blurred, and
    /// downgrades 60 s TTL-expired reviews (`notice-actions.ts:21-25`) to Copy-only.
    pub(crate) fn sync_app_link_reviews(&mut self) -> bool {
        if self.workspace_panes.browser.active_app_reviews.borrow().is_empty() {
            return false;
        }
        if self.plugins.window_blurred.get() {
            self.workspace_panes.browser.active_app_reviews.borrow_mut().clear();
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            return true;
        }
        let pane_open = !self.narrow() && !self.settings_open() && (self.side_open() || self.bottom_open());
        // Evaluate pane visibility before borrowing `active_app_reviews` mutably because
        // `side_tab_visible` resolves the side region without holding the RefCell guard.
        let tab_ids: Vec<u64> = self.workspace_panes.browser.active_app_reviews.borrow().keys().copied().collect();
        let states: Vec<(u64, bool, bool)> = tab_ids
            .into_iter()
            .map(|tab_id| {
                let shows_owner = self.browser_tab_owner(tab_id).is_some_and(|(srv, owner)| self.browser_panel_shows(srv, owner));
                let tab_visible = shows_owner && pane_open && self.is_browser_tab_drawn_in_open_pane(tab_id);
                (tab_id, shows_owner, tab_visible)
            })
            .collect();
        let now = Instant::now();
        let mut changed = false;
        let before = self.workspace_panes.browser.active_app_reviews.borrow().len();
        self.workspace_panes.browser.active_app_reviews.borrow_mut().retain(|&tab_id, r| {
            let Some(tab) = self.workspace_panes.browser.host.tab(tab_id) else { return false };
            let (shows_owner, tab_visible) = states
                .iter()
                .find_map(|&(id, owner, vis)| (id == tab_id).then_some((owner, vis)))
                .unwrap_or((false, false));
            let eff = step_review(r, ReviewEvent::SyncTab {
                tab_url: &tab.url, loading: tab.loading, shows_owner, pane_open, active: tab_visible, now,
            });
            if eff == ReviewEffect::Changed { changed = true; }
            eff != ReviewEffect::Destroy
        });
        changed |= self.workspace_panes.browser.active_app_reviews.borrow().len() != before;
        if changed { crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels); }
        changed
    }

    fn step_by_token(&self, token: &str, f: impl FnOnce(&mut AppLinkReview) -> ReviewEffect) -> Option<(u64, ReviewEffect)> {
        let mut reviews = self.workspace_panes.browser.active_app_reviews.borrow_mut();
        let r = reviews.values_mut().find(|r| r.token == token)?;
        Some((r.tab_id, f(r)))
    }

    /// Tracks the drawn screen rect of an active review bar so the 500 ms activation timer starts
    /// ONLY once the bar is visible AND stationary in the focused window.
    pub(crate) fn observe_app_link_review_layout(&mut self, token: &str, rect: [f32; 4], tx: &mut Tx) {
        tx.live_only();
        if self.plugins.window_blurred.get() {
            self.clear_app_link_reviews();
            return;
        }
        let tab_id = self.workspace_panes.browser.active_app_reviews.borrow().values().find(|r| r.token == token).map(|r| r.tab_id);
        let Some(tab_id) = tab_id else { return };
        let visible_now = self.is_browser_tab_currently_selected_and_open(tab_id) && rect[2] > 0.5 && rect[3] > 0.5;
        let eff = {
            let mut reviews = self.workspace_panes.browser.active_app_reviews.borrow_mut();
            let Some(r) = reviews.get_mut(&tab_id).filter(|r| r.token == token) else { return };
            step_review(r, ReviewEvent::BarLayout { rect, visible_now, now: Instant::now() })
        };
        match eff {
            ReviewEffect::WakeAfter(d) => tx.wake_after(d),
            ReviewEffect::BumpInstant => {
                crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
                tx.instant();
            }
            _ => {}
        }
    }

    /// Records pointer-down (`Phase::Down`) on Open/Copy or Dismiss (`activation-delay.ts:13-53`).
    pub(crate) fn note_app_link_pointer(&mut self, token: &str, is_action: bool, phase: rune::Phase, cancelled: bool, tx: &mut Tx) {
        tx.live_only();
        match phase {
            rune::Phase::Down => {
                let _ = self.step_by_token(token, |r| step_review(r, ReviewEvent::PointerDown { is_action, now: Instant::now() }));
            }
            rune::Phase::Up if cancelled => {
                let _ = self.step_by_token(token, |r| step_review(r, ReviewEvent::PointerCancel { is_action }));
            }
            _ => {}
        }
    }

    /// Re-evaluates `fits()` whenever the window viewport resizes while a review bar is active.
    pub(crate) fn observe_app_link_window_rect(&mut self, win_rect: [f32; 4], tx: &mut Tx) -> bool {
        let mut flipped = false;
        {
            let mut reviews = self.workspace_panes.browser.active_app_reviews.borrow_mut();
            if reviews.is_empty() { return false; }
            let now = Instant::now();
            for r in reviews.values_mut() {
                flipped |= step_review(r, ReviewEvent::WindowRect { win_rect, now }) == ReviewEffect::BumpInstant;
            }
        }
        if flipped {
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            tx.instant();
        }
        flipped
    }

    fn apply_fit_event(&mut self, token: &str, ev: ReviewEvent<'_>, tx: &mut Tx) {
        if matches!(self.step_by_token(token, |r| step_review(r, ev)), Some((_, ReviewEffect::BumpInstant))) {
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            tx.instant();
        } else {
            tx.live_only();
        }
    }

    pub(crate) fn observe_app_link_target_box(&mut self, token: &str, rect: [f32; 4], win_rect: Option<[f32; 4]>, tx: &mut Tx) {
        self.apply_fit_event(token, ReviewEvent::TargetBox { box_rect: rect, win_rect, now: Instant::now() }, tx);
    }

    pub(crate) fn observe_app_link_target_text(&mut self, token: &str, rect: [f32; 4], tx: &mut Tx) {
        self.apply_fit_event(token, ReviewEvent::TargetText { text_size: [rect[2], rect[3]], now: Instant::now() }, tx);
    }

    /// Handles a native click/key activation (`El::on_press`) on the review bar's Open/Copy button.
    pub(crate) fn confirm_app_link_review(&mut self, token: &str, tx: &mut Tx) {
        self.sync_app_link_reviews();
        if self.plugins.window_blurred.get() { return; }
        let by_keys = tx.by_keys();
        let Some((tab_id, ReviewEffect::Activated)) = self.step_by_token(token, |r| {
            step_review(r, ReviewEvent::TryActivate { is_action: true, by_keys, now: Instant::now() })
        }) else {
            return;
        };
        if !self.is_browser_tab_currently_selected_and_open(tab_id) { return; }
        let Some(review) = self.workspace_panes.browser.active_app_reviews.borrow_mut().remove(&tab_id) else { return };
        if review.token != token { return; }
        let can_open = matches!(review.action, AppSchemeAction::Open | AppSchemeAction::Mail)
            && review.target_fits
            && Instant::now() < review.expires_at;
        if can_open && self.live() && is_confirmed_app_scheme_url(&review.url, review.source) {
            crate::open_in::open_confirmed_app_url(tx, &review.url, review.source);
        } else {
            copy_link_with_toast(self, tx, review.url);
        }
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        tx.instant();
    }

    /// Handles a native click/key activation (`El::on_press`) on the review bar's Dismiss button.
    pub(crate) fn dismiss_app_link_review(&mut self, token: &str, tx: &mut Tx) {
        self.sync_app_link_reviews();
        let by_keys = tx.by_keys();
        if let Some((tab_id, ReviewEffect::Activated)) = self.step_by_token(token, |r| {
            step_review(r, ReviewEvent::TryActivate { is_action: false, by_keys, now: Instant::now() })
        }) {
            self.workspace_panes.browser.active_app_reviews.borrow_mut().remove(&tab_id);
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
            tx.instant();
        }
    }
}
