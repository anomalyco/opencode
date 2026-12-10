//! Policy-first link routing into the embedded browser pane matching official `origin/dev`
//! `b9a60d9d` (`packages/app/src/runtime/plugin/{app-links.ts,render.tsx}`,
//! `packages/gui-plugins/src/browser/{refusal-notice.ts,refusal-bar.tsx,notice-actions.ts}`),
//! plus the host-owned 500 ms guarded app-link review state machine (60 s expiring 128-bit CSPRNG
//! token + live `fits()` full-visibility check).

use browser_policy::{
    AppSchemeAction, AppSchemeSource, classify_app_link, destination_origin, is_file_scheme,
    is_http_with_credentials,
};
use rune::{PointerButton, Tx};

use crate::App;

/// Where a clicked web or app-scheme link originated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkSource {
    Chat,
    FileViewer,
    Terminal,
}

/// How a web link was opened, which decides between the browser pane and the OS default browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkOpen {
    /// A click: the pointer's modifiers and button decide.
    Click,
    /// A click whose Shift state the caller read itself, as the terminal does.
    Shift(bool),
    /// Always the OS default browser, as a menu's "Open in default browser".
    External,
}

#[cfg(not(target_arch = "wasm32"))]
pub use self::review::AppLinkReview;

fn copy_link_with_toast(app: &mut App, tx: &mut Tx, text: String) {
    tx.copy(text);
    crate::status_toast::say(app, opencode_i18n::t!("common.copied").to_owned(), String::new());
}

impl App {
    /// Routes a web or app-scheme URL clicked in a session through `browser_policy` and
    /// `Settings > Browser` (`Open links in`), matching official `app-links.ts:22-29`,
    /// `render.tsx:212,229`, and `refusal-bar.tsx:18-63`.
    pub fn route_web_or_app_link(&mut self, sid: Option<&str>, href: &str, source: LinkSource, open: LinkOpen, tx: &mut Tx) {
        self.route_web_or_app_link_inner(sid, href, source, open, true, false, tx);
    }

    /// Routes a web/app link initiated by a third-party plugin or tool call (`Links:Open`),
    /// refusing `artifact://` and same-server `/api/experimental/artifacts/...` preview grants.
    pub fn route_plugin_web_or_app_link(&mut self, sid: Option<&str>, href: &str, source: LinkSource, agent: bool, tx: &mut Tx) {
        self.route_web_or_app_link_inner(sid, href, source, LinkOpen::Click, false, agent, tx);
    }

    #[allow(clippy::too_many_arguments)]
    fn route_web_or_app_link_inner(
        &mut self,
        sid: Option<&str>,
        href: &str,
        _source: LinkSource,
        open: LinkOpen,
        allow_artifacts: bool,
        agent: bool,
        tx: &mut Tx,
    ) {
        let trimmed = href.trim();
        if trimmed.is_empty()
            || is_file_scheme(trimmed)
            || browser_policy::preview::is_preview_scheme(trimmed)
            || browser_policy::preview::is_workspace_scheme(trimmed)
        {
            return;
        }
        if !allow_artifacts {
            if browser_policy::preview::is_artifact_scheme(trimmed) {
                return;
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let Some((_, srv)) = self.preview_server_for(sid)
                && browser_policy::preview::artifact_link(trimmed, &srv.base).is_some()
            {
                return;
            }
        }
        // Match official (`packages/app/src/runtime/plugin/{render.tsx,web-href.ts}`,
        // `packages/gui-plugins/src/browser/{link.ts,renderer.tsx}`): Shift opens a web link in the
        // other place than `Settings > Browser` (`Open links in`) picks, and skips the artifact
        // handler so Shift-click falls through; Ctrl, Cmd, Alt or a middle-click always opens in
        // the OS default browser.
        let (alternate, external) = match open {
            LinkOpen::Click => {
                let m = tx.mods();
                (m.shift, m.ctrl || m.cmd || m.alt || m.logo)
            }
            LinkOpen::Shift(shift) => (shift, false),
            LinkOpen::External => (false, true),
        };
        let middle = tx.button() == PointerButton::Middle;
        if allow_artifacts && !external && !alternate && !middle && let Some(sid) = sid {
            let was = crate::panels::panes_shown(self);
            if self.try_open_artifact_link(sid, trimmed) {
                crate::panels::state::finish_show_pane_tab(self, was, tx);
                return;
            }
        }
        let is_http = trimmed.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
            || trimmed.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"));
        if is_http {
            if is_http_with_credentials(trimmed) {
                crate::status_toast::fail(self, opencode_i18n::t!("plugin.browser.refused.credentials").to_owned(), String::new());
                return;
            }
            if destination_origin(trimmed).is_none() {
                return;
            }
            let open_in_pane = !external
                && !middle
                && sid.is_some()
                && !self.narrow()
                && self.browser_links_enabled() != alternate
                && !self.browser_unsupported_for_links();
            if open_in_pane {
                self.show_pane_tab(tx, |s| {
                    #[cfg(not(target_arch = "wasm32"))]
                    if agent {
                        s.open_new_agent_browser_tab_for_session(sid, trimmed, None, true);
                    } else {
                        s.open_new_browser_tab_for_session(sid, trimmed, None, true);
                    }
                    #[cfg(target_arch = "wasm32")]
                    {
                        let _ = agent;
                        s.open_new_browser_tab_for_session(sid, trimmed, None, true);
                    }
                });
            } else if !agent && self.live() {
                if self.external_url_allowed_for_session(sid, trimmed) {
                    crate::open_in::open_external(tx, trimmed);
                } else {
                    crate::status_toast::fail(self, opencode_i18n::t!("rune.browser.menu.pageUnavailable").to_owned(), String::new());
                }
            }
            return;
        }
        if agent {
            return;
        }
        // Non-HTTP(S) scheme: validate the ORIGINAL string without trimming away unsafe characters.
        match classify_app_link(href, AppSchemeSource::Conversation) {
            // Official `app-links.ts:22-29` & `render.tsx:212`: safe `mailto:` opens in OS mail client.
            Some(AppSchemeAction::Mail) => {
                if self.live() {
                    crate::open_in::open_external(tx, href);
                }
            }
            Some(AppSchemeAction::Open) => {
                if let Some(sid) = sid
                    && !self.narrow()
                    && !self.browser_unsupported_for_links()
                    && self.queue_browser_app_link_review(sid, href, AppSchemeSource::Conversation)
                {
                    return;
                }
                copy_link_with_toast(self, tx, href.to_owned());
            }
            Some(AppSchemeAction::Copy) => copy_link_with_toast(self, tx, href.to_owned()),
            None => {}
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn browser_unsupported_for_links(&self) -> bool { true }
    #[cfg(not(target_arch = "wasm32"))]
    fn browser_unsupported_for_links(&self) -> bool { self.browser_unsupported() }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn queue_browser_app_link_review(&mut self, _: &str, _: &str, _: AppSchemeSource) -> bool { false }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn observe_app_link_window_rect(&mut self, _: [f32; 4], _: &mut Tx) -> bool { false }

    /// Clears all active app-link reviews immediately (called on window blur).
    pub(crate) fn clear_app_link_reviews(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if !self.workspace_panes.browser.active_app_reviews.borrow().is_empty() {
            self.workspace_panes.browser.active_app_reviews.borrow_mut().clear();
            crate::plugin_host::bump();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod review {
    use std::time::Duration;

    use browser_policy::{
        AppSchemeAction, AppSchemeSource, classify_app_link, is_confirmed_app_scheme_url,
        is_strict_rfc3986_uri,
    };
    use rune::Tx;
    use rune::time::Instant;

    use super::copy_link_with_toast;
    use crate::App;

    const REVIEW_GUARD_MS: u64 = 500;
    const REVIEW_TTL_SECS: u64 = 60;

    /// Which review-bar buttons began a pointer press after the 500 ms stationary guard elapsed
    /// (`activation-delay.ts:13-53`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ArmedPress { None, Action, Dismiss, Both }

    impl ArmedPress {
        fn set(&mut self, is_action: bool, on: bool) {
            let (a, d) = (matches!(self, Self::Action | Self::Both), matches!(self, Self::Dismiss | Self::Both));
            *self = match if is_action { (on, d) } else { (a, on) } {
                (false, false) => Self::None,
                (true, false) => Self::Action,
                (false, true) => Self::Dismiss,
                (true, true) => Self::Both,
            };
        }

        fn take(&mut self, is_action: bool) -> bool {
            let had = matches!((*self, is_action), (Self::Action | Self::Both, true) | (Self::Dismiss | Self::Both, false));
            self.set(is_action, false);
            had
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum WindowBound { Unknown, Known([f32; 4]) }

    #[derive(Clone, Copy, Debug)]
    enum TargetMeasure {
        Unmeasured,
        BoxOnly([f32; 4]),
        TextOnly([f32; 2]),
        Clipped([f32; 4], [f32; 2]),
        Fits([f32; 4], [f32; 2]),
    }

    #[derive(Clone, Debug)]
    enum TabAnchor { UnsettledConversation, UnsettledPage(String), Settled(String) }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum TtlPhase { Unscheduled, WakeArmed, CopyOnly }

    /// Explicit visibility and 500 ms stationary activation-guard phase for [`AppLinkReview`].
    #[derive(Clone, Copy, Debug)]
    pub enum AppLinkPhase {
        /// Created, not yet drawn with positive visible bounds in the selected browser tab.
        Unshown,
        /// Previously visible, now obscured or unselected (dropped on tab/panel switch).
        HiddenAfterShow,
        /// Currently visible and stationary at `bar_rect` since `visible_since`.
        Guarding { bar_rect: [f32; 4], visible_since: Instant, press: ArmedPress },
    }

    /// Read-only `Deref` view exposing `target_fits` to render/hash callers without storing a
    /// redundant boolean field on [`AppLinkReview`].
    #[derive(Clone, Copy, Debug)]
    pub struct AppLinkFitView {
        pub target_fits: bool,
    }

    const FIT_TRUE: AppLinkFitView = AppLinkFitView { target_fits: true };
    const FIT_FALSE: AppLinkFitView = AppLinkFitView { target_fits: false };

    /// Host-owned single-use app-scheme review bound to one browser tab and the exact URL displayed
    /// on the native 500 ms guarded review bar (`prompts/app_link.rs`), matching official
    /// `notice-actions.ts:16-50` (60 s expiring random token) and `refusal-bar.tsx:18-63` (`fits()`).
    #[derive(Clone, Debug)]
    pub struct AppLinkReview {
        pub token: String,
        pub tab_id: u64,
        pub url: String,
        pub source: AppSchemeSource,
        pub action: AppSchemeAction,
        pub expires_at: Instant,
        anchor: TabAnchor,
        measure: TargetMeasure,
        win: WindowBound,
        ttl: TtlPhase,
        pub phase: AppLinkPhase,
    }

    impl AppLinkReview {
        fn fits(&self) -> bool { matches!(self.measure, TargetMeasure::Fits(..)) }
    }

    impl std::ops::Deref for AppLinkReview {
        type Target = AppLinkFitView;
        fn deref(&self) -> &Self::Target { if self.fits() { &FIT_TRUE } else { &FIT_FALSE } }
    }

    enum ReviewEvent<'a> {
        SyncTab { tab_url: &'a str, loading: bool, shows_owner: bool, side_open: bool, active: bool, now: Instant },
        BarLayout { rect: [f32; 4], visible_now: bool, now: Instant },
        PointerDown { is_action: bool, now: Instant },
        PointerCancel { is_action: bool },
        WindowRect { win_rect: [f32; 4], now: Instant },
        TargetBox { box_rect: [f32; 4], win_rect: Option<[f32; 4]>, now: Instant },
        TargetText { text_size: [f32; 2], now: Instant },
        TryActivate { is_action: bool, by_keys: bool, now: Instant },
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ReviewEffect { None, Destroy, Changed, BumpInstant, LiveOnly, WakeAfter(Duration), Activated }

    fn rects_stationary(a: [f32; 4], b: [f32; 4]) -> bool {
        (0..4).all(|i| (a[i] - b[i]).abs() <= 0.5)
    }

    fn update_fit(r: &mut AppLinkReview, next_box: Option<[f32; 4]>, next_text: Option<[f32; 2]>, strict_win: bool, now: Instant) -> ReviewEffect {
        let prev = r.fits();
        let (cur_box, cur_text) = match r.measure {
            TargetMeasure::Unmeasured => (None, None),
            TargetMeasure::BoxOnly(b) => (Some(b), None),
            TargetMeasure::TextOnly(t) => (None, Some(t)),
            TargetMeasure::Clipped(b, t) | TargetMeasure::Fits(b, t) => (Some(b), Some(t)),
        };
        r.measure = match (next_box.or(cur_box), next_text.or(cur_text)) {
            (Some(b), Some(t)) => {
                let ([bx, by, bw, bh], [tw, th]) = (b, t);
                let inside_box = bw > 0.5 && bh > 0.5 && tw <= bw + 0.5 && th <= bh + 0.5;
                let inside_win = match r.win {
                    WindowBound::Known([wx, wy, ww, wh]) if ww > 0.5 && wh > 0.5 => {
                        bx >= wx - 1.0 && by >= wy - 1.0 && bx + bw <= wx + ww + 1.0 && by + bh <= wy + wh + 1.0
                    }
                    _ => !strict_win,
                };
                if inside_box && inside_win { TargetMeasure::Fits(b, t) } else { TargetMeasure::Clipped(b, t) }
            }
            (Some(b), None) => TargetMeasure::BoxOnly(b),
            (None, Some(t)) => TargetMeasure::TextOnly(t),
            (None, None) => TargetMeasure::Unmeasured,
        };
        if r.fits() != prev {
            // Restart 500 ms activation delay whenever button flips Copy <-> Open (`refusal-bar.tsx:63`).
            if let AppLinkPhase::Guarding { visible_since, press, .. } = &mut r.phase {
                *visible_since = now;
                *press = ArmedPress::None;
            }
            ReviewEffect::BumpInstant
        } else {
            ReviewEffect::LiveOnly
        }
    }

    fn step_review(r: &mut AppLinkReview, ev: ReviewEvent<'_>) -> ReviewEffect {
        match ev {
            ReviewEvent::SyncTab { tab_url, loading, shows_owner, side_open, active, now } => {
                // Match official (`pane.ts:470-481`, `chromium.ts:886-890`): committed navigation
                // clears a settled notice; `about:blank`/mid-load tabs keep unsettled conversation reviews.
                match &r.anchor {
                    TabAnchor::UnsettledConversation => {
                        if !loading { r.anchor = TabAnchor::Settled(tab_url.to_owned()); }
                    }
                    TabAnchor::UnsettledPage(pinned) => {
                        if tab_url != pinned { return ReviewEffect::Destroy; }
                        if !loading { r.anchor = TabAnchor::Settled(pinned.clone()); }
                    }
                    TabAnchor::Settled(pinned) => {
                        if tab_url != pinned || (r.source == AppSchemeSource::Page && loading) {
                            return ReviewEffect::Destroy;
                        }
                    }
                }
                if !shows_owner || (!matches!(r.phase, AppLinkPhase::Unshown) && (!side_open || !active)) {
                    return ReviewEffect::Destroy;
                }
                if now >= r.expires_at && matches!(r.action, AppSchemeAction::Open | AppSchemeAction::Mail) {
                    r.action = AppSchemeAction::Copy;
                    r.ttl = TtlPhase::CopyOnly;
                    return ReviewEffect::Changed;
                }
                ReviewEffect::None
            }
            ReviewEvent::BarLayout { rect, visible_now, now } => {
                if !visible_now {
                    if !matches!(r.phase, AppLinkPhase::Unshown) { r.phase = AppLinkPhase::HiddenAfterShow; }
                    return ReviewEffect::None;
                }
                if !matches!(r.phase, AppLinkPhase::Guarding { bar_rect, .. } if rects_stationary(bar_rect, rect)) {
                    r.phase = AppLinkPhase::Guarding { bar_rect: rect, visible_since: now, press: ArmedPress::None };
                }
                if matches!(r.action, AppSchemeAction::Open | AppSchemeAction::Mail) {
                    if now >= r.expires_at {
                        r.action = AppSchemeAction::Copy;
                        r.ttl = TtlPhase::CopyOnly;
                        return ReviewEffect::BumpInstant;
                    }
                    if r.ttl == TtlPhase::Unscheduled {
                        r.ttl = TtlPhase::WakeArmed;
                        return ReviewEffect::WakeAfter(r.expires_at.saturating_duration_since(now));
                    }
                }
                ReviewEffect::None
            }
            ReviewEvent::PointerDown { is_action, now } => {
                if let AppLinkPhase::Guarding { visible_since, press, .. } = &mut r.phase {
                    press.set(is_action, now.saturating_duration_since(*visible_since) >= Duration::from_millis(REVIEW_GUARD_MS));
                }
                ReviewEffect::None
            }
            ReviewEvent::PointerCancel { is_action } => {
                if let AppLinkPhase::Guarding { press, .. } = &mut r.phase { press.set(is_action, false); }
                ReviewEffect::None
            }
            ReviewEvent::WindowRect { win_rect, now } => {
                r.win = WindowBound::Known(win_rect);
                update_fit(r, None, None, true, now)
            }
            ReviewEvent::TargetBox { box_rect, win_rect, now } => {
                if let Some(w) = win_rect { r.win = WindowBound::Known(w); }
                update_fit(r, Some(box_rect), None, false, now)
            }
            ReviewEvent::TargetText { text_size, now } => update_fit(r, None, Some(text_size), false, now),
            ReviewEvent::TryActivate { is_action, by_keys, now } => {
                let AppLinkPhase::Guarding { visible_since, press, .. } = &mut r.phase else { return ReviewEffect::None };
                let took = press.take(is_action);
                let armed = if by_keys {
                    now.saturating_duration_since(*visible_since) >= Duration::from_millis(REVIEW_GUARD_MS)
                } else {
                    took
                };
                if armed { ReviewEffect::Activated } else { ReviewEffect::None }
            }
        }
    }

    fn random_review_token() -> Option<String> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).ok()?;
        let mut out = String::with_capacity(32);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(out, "{b:02x}");
        }
        Some(out)
    }

    impl App {
        pub(crate) fn queue_browser_app_link_review(&mut self, sid: &str, href: &str, source: AppSchemeSource) -> bool {
            if classify_app_link(href, source).is_none() {
                return false;
            }
            // Never fall back to another session's focused browser tab (`review-rd-tools.md` §2).
            let existing = self.active_browser_tab_for_session(sid).or_else(|| {
                self.workspace_panes.browser.session_tabs.get(sid)?.iter().rev().copied()
                    .find(|&id| self.workspace_panes.browser.host.tab(id).is_some())
            });
            let tab_id = if let Some(id) = existing {
                let key = crate::panels::panel_key(super::super::PLUGIN, &id.to_string());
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
            crate::plugin_host::bump();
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

        pub(crate) fn is_browser_tab_currently_selected_and_open(&self, tab_id: u64) -> bool {
            !self.plugins.window_blurred.get()
                && self.side_open()
                && self.browser_tab_session(tab_id).is_some_and(|owner| self.panel_shows(owner))
                && self.active_browser_tab_id() == Some(tab_id)
        }

        /// Tears down reviews whose tab closed/navigated/loaded/hid or window blurred, and
        /// downgrades 60 s TTL-expired reviews (`notice-actions.ts:21-25`) to Copy-only.
        pub(crate) fn sync_app_link_reviews(&mut self) -> bool {
            if self.workspace_panes.browser.active_app_reviews.borrow().is_empty() {
                return false;
            }
            if self.plugins.window_blurred.get() {
                self.workspace_panes.browser.active_app_reviews.borrow_mut().clear();
                crate::plugin_host::bump();
                return true;
            }
            let (side_open, active_tab, now) = (self.side_open(), self.active_browser_tab_id(), Instant::now());
            let mut changed = false;
            let before = self.workspace_panes.browser.active_app_reviews.borrow().len();
            self.workspace_panes.browser.active_app_reviews.borrow_mut().retain(|&tab_id, r| {
                let Some(tab) = self.workspace_panes.browser.host.tab(tab_id) else { return false };
                let shows_owner = self.browser_tab_session(tab_id).is_some_and(|owner| self.panel_shows(owner));
                let eff = step_review(r, ReviewEvent::SyncTab {
                    tab_url: &tab.url, loading: tab.loading, shows_owner, side_open, active: active_tab == Some(tab_id), now,
                });
                if eff == ReviewEffect::Changed { changed = true; }
                eff != ReviewEffect::Destroy
            });
            changed |= self.workspace_panes.browser.active_app_reviews.borrow().len() != before;
            if changed { crate::plugin_host::bump(); }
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
                    crate::plugin_host::bump();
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
                crate::plugin_host::bump();
                tx.instant();
            }
            flipped
        }

        fn apply_fit_event(&mut self, token: &str, ev: ReviewEvent<'_>, tx: &mut Tx) {
            if matches!(self.step_by_token(token, |r| step_review(r, ev)), Some((_, ReviewEffect::BumpInstant))) {
                crate::plugin_host::bump();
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
            crate::plugin_host::bump();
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
                crate::plugin_host::bump();
                tx.instant();
            }
        }
    }
}
