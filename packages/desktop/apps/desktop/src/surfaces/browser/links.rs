//! Policy-first link routing into the embedded browser pane matching official `origin/dev`
//! `b9a60d9d` (`packages/app/src/runtime/plugin/{app-links.ts,render.tsx}`,
//! `packages/gui-plugins/src/browser/{refusal-notice.ts,refusal-bar.tsx,notice-actions.ts}`),
//! plus the host-owned 500 ms guarded app-link review state machine (60 s expiring 128-bit CSPRNG
//! token + live `fits()` full-visibility check).

#[cfg(not(target_arch = "wasm32"))]
mod review;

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
    /// A click: where `Settings > Browser` (`Open links in`) picks, or the other one with Shift held.
    Click,
    /// A click whose Shift state the caller read itself, as the terminal does.
    Shift(bool),
    /// Always the OS default browser, as a link menu's "Open link".
    External,
    /// The browser pane where it can open, as a link menu's "Open in OpenCode's browser".
    Pane,
}

#[cfg(not(target_arch = "wasm32"))]
pub use self::review::AppLinkReview;

fn copy_link_with_toast(app: &mut App, tx: &mut Tx, text: String) {
    tx.copy(text);
    crate::status_toast::say(app, opencode_i18n::t!("common.copied").to_owned(), String::new());
}

impl App {
    /// Routes a web or app-scheme URL clicked in a session through `browser_policy`, matching
    /// official `app-links.ts:22-29`, `render.tsx:212,229`, and `refusal-bar.tsx:18-63`.
    pub fn route_web_or_app_link(&mut self, sid: Option<&str>, href: &str, source: LinkSource, open: LinkOpen, tx: &mut Tx) {
        self.route_web_or_app_link_inner(sid, href, source, open, true, false, tx);
    }

    /// Routes a web/app link initiated by a third-party plugin or tool call (`Links:Open`),
    /// refusing `artifact://` and same-server `/api/experimental/artifacts/...` preview grants.
    pub fn route_plugin_web_or_app_link(&mut self, sid: Option<&str>, href: &str, source: LinkSource, agent: bool, tx: &mut Tx) {
        self.route_web_or_app_link_inner(sid, href, source, LinkOpen::Pane, false, agent, tx);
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
        // A user's click opens a web link where `Settings > Browser` (`Open links in`) picks: the OS
        // default browser unless set to OpenCode. Shift opens it in the other one and skips the
        // artifact handler so Shift-click falls through; Ctrl, Cmd, Alt or a middle-click always
        // opens in the OS default browser. The link menu picks explicitly, and a plugin's or the
        // agent's `Links:Open` keeps the pane.
        let in_opencode = self.browser_links_in_opencode();
        let (pane, external, alternate) = match open {
            LinkOpen::Click => {
                let m = tx.mods();
                (in_opencode != m.shift, m.ctrl || m.cmd || m.alt || m.logo, m.shift)
            }
            LinkOpen::Shift(shift) => (in_opencode != shift, false, shift),
            LinkOpen::External => (false, true, true),
            LinkOpen::Pane => (true, false, true),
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
            let open_in_pane = pane && !external && !middle && self.links_open_in_pane(sid);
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
        // A server-relative artifact route has nowhere to open but the artifact preview, which didn't take it.
        if allow_artifacts && browser_policy::preview::artifact_link(trimmed, "").is_some() {
            crate::status_toast::fail(self, opencode_i18n::t!("plugin.browser.failed.unavailable.title").to_owned(), String::new());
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

    /// Whether a web link for session `sid` can open in the browser pane rather than the OS
    /// default browser.
    pub(crate) fn links_open_in_pane(&self, sid: Option<&str>) -> bool {
        sid.is_some() && !self.narrow() && !self.browser_unsupported_for_links()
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
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        }
    }
}
