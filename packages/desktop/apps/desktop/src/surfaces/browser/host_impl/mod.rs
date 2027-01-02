//! Desktop host adapter implementing [`BrowserLinksHost`], [`BrowserSurfaceHost`],
//! [`BrowserFeature`], and inherent `App` forwarding wrappers for `surfaces/browser/**`.

#[cfg(not(target_arch = "wasm32"))]
mod app_methods;
#[cfg(not(target_arch = "wasm32"))]
mod helpers;
#[cfg(not(target_arch = "wasm32"))]
mod panels;
#[cfg(not(target_arch = "wasm32"))]
mod surface;
#[cfg(not(target_arch = "wasm32"))]
mod visible;
#[cfg(target_arch = "wasm32")]
mod web;

use browser_policy::AppSchemeSource;
use rune::Tx;

use crate::App;
use crate::panels::SessionPane;

use super::host::{BrowserLinksHost, BrowserPaneTarget};
use super::links::{LinkOpen, LinkSource};

/// Converts a desktop [`SessionPane`] into the decoupled [`BrowserPaneTarget`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn from_session_pane(pane: SessionPane) -> BrowserPaneTarget {
    match pane {
        SessionPane::Side => BrowserPaneTarget::Side,
        SessionPane::Split => BrowserPaneTarget::Split,
        SessionPane::Bottom => BrowserPaneTarget::Bottom,
    }
}

/// Converts a decoupled [`BrowserPaneTarget`] back into a desktop [`SessionPane`].
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn to_session_pane(pane: BrowserPaneTarget) -> SessionPane {
    match pane {
        BrowserPaneTarget::Side => SessionPane::Side,
        BrowserPaneTarget::Split => SessionPane::Split,
        BrowserPaneTarget::Bottom => SessionPane::Bottom,
    }
}

impl BrowserLinksHost for App {
    fn browser_links_in_opencode(&self) -> bool {
        App::browser_links_in_opencode(self)
    }

    fn browser_unsupported(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            App::browser_unsupported(self)
        }
        #[cfg(target_arch = "wasm32")]
        {
            true
        }
    }

    fn narrow(&self) -> bool {
        App::narrow(self)
    }

    fn external_url_allowed_for_session(&self, sid: Option<&str>, url: &str) -> bool {
        App::external_url_allowed_for_session(self, sid, url)
    }

    fn open_external_url(&mut self, tx: &mut Tx, url: &str) -> bool {
        crate::open_in::open_external(tx, url)
    }

    fn is_same_server_artifact_link(&self, sid: Option<&str>, url: &str) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            super::preview::preview_server_for(self, sid).is_some_and(|(_, srv)| {
                browser_policy::preview::artifact_link(url, &srv.base).is_some()
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (sid, url);
            false
        }
    }

    fn try_open_artifact_link_in_pane(&mut self, sid: &str, url: &str, tx: &mut Tx) -> bool {
        let was = crate::panels::panes_shown(self);
        if App::try_open_artifact_link(self, sid, url) {
            crate::panels::state::finish_show_pane_tab(self, was, tx);
            true
        } else {
            false
        }
    }

    fn open_web_link_in_pane(&mut self, sid: Option<&str>, url: &str, agent: bool, tx: &mut Tx) {
        self.show_pane_tab(tx, |s| {
            #[cfg(not(target_arch = "wasm32"))]
            if agent {
                s.open_new_agent_browser_tab_for_session(sid, url, None, true);
            } else {
                s.open_new_browser_tab_for_session(sid, url, None, true);
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = agent;
                s.open_new_browser_tab_for_session(sid, url, None, true);
            }
        });
    }

    fn queue_browser_app_link_review(
        &mut self,
        sid: &str,
        href: &str,
        source: AppSchemeSource,
    ) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            super::links::queue_browser_app_link_review(self, sid, href, source)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (sid, href, source);
            false
        }
    }

    fn clear_native_app_link_reviews(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        super::links::clear_native_app_link_reviews(self);
    }
}

impl App {
    pub fn route_web_or_app_link(
        &mut self,
        sid: Option<&str>,
        href: &str,
        source: LinkSource,
        open: LinkOpen,
        tx: &mut Tx,
    ) {
        super::links::route_web_or_app_link(self, sid, href, source, open, tx);
    }

    pub fn route_plugin_web_or_app_link(
        &mut self,
        sid: Option<&str>,
        href: &str,
        source: LinkSource,
        agent: bool,
        tx: &mut Tx,
    ) {
        super::links::route_plugin_web_or_app_link(self, sid, href, source, agent, tx);
    }

    pub(crate) fn links_open_in_pane(&self, sid: Option<&str>) -> bool {
        super::links::links_open_in_pane(self, sid)
    }

    pub(crate) fn clear_app_link_reviews(&mut self) {
        super::links::clear_app_link_reviews(self);
    }
}

/// Like [`super::keys::claims_app_shortcut`], also claiming non-modifier continuation strokes while `s`'s
/// own multi-stroke chord machine is pending.
#[cfg(not(target_arch = "wasm32"))]
pub fn claims_app_shortcut_for(s: &App, ev: &rune::KeyEvent, tx: &Tx) -> bool {
    if matches!(ev.key, rune::Key::Modifier { .. }) {
        return false;
    }
    crate::key_sequence::is_pending(s) || super::keys::claims_app_shortcut(ev, tx)
}

#[cfg(not(target_arch = "wasm32"))]
fn with_tooltip_surface(f: &mut dyn FnMut(&str)) {
    crate::plugin_host::ui::tooltip::with_current_surface(|s| f(s));
}

/// Shell feature wiring browser slots, modal key isolation, escape-layer dismissal, and hooks.
#[cfg(not(target_arch = "wasm32"))]
pub struct BrowserFeature;

#[cfg(not(target_arch = "wasm32"))]
impl opencode_kernel::Feature<App> for BrowserFeature {
    fn id(&self) -> &'static str {
        "browser-prompts"
    }

    fn register(&self, builder: &mut opencode_kernel::KernelBuilder<App>) {
        super::keys::configure(crate::shortcuts::claims_from_browser, crate::updater::build_channel);
        super::extensions::configure_dirs(crate::dirs::rooted, crate::dirs::data);
        super::view::configure_current_surface(with_tooltip_surface);
        builder.register_slot(&super::prompts::BROWSER_PROMPTS);
        builder.register_slot(&super::extensions::BROWSER_EXTENSIONS);
        // Page JS dialogs and HTTP auth challenges isolate keys inside the MODAL band so shell
        // shortcuts cannot leak behind them (`prompt-keys.ts`).
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::new("browser-page-prompt").with_key_in(
                crate::overlays::key_band::MODAL,
                |s, ev, tx| super::prompts::modal_key(s, ev, tx),
            ),
        );
        builder.register_escape_layer(opencode_kernel::EscapeLayer::new(
            "browser-page-bar",
            crate::overlays::escape_band::CHROME,
            |s| super::prompts::has_dismissible_bar(s),
            |s, ev, tx| super::prompts::dismiss_bar(s, ev, tx),
        ));
        builder.add_visibility("browser.visibility", |s, shown, _| {
            s.on_browser_window_visibility(shown);
        });
    }
}