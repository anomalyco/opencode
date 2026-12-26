//! Policy-first link routing into the embedded browser pane matching official `origin/dev`
//! `b9a60d9d` (`packages/app/src/runtime/plugin/{app-links.ts,render.tsx}`,
//! `packages/gui-plugins/src/browser/{refusal-notice.ts,refusal-bar.tsx,notice-actions.ts}`),
//! plus the host-owned 500 ms guarded app-link review state machine (60 s expiring 128-bit CSPRNG
//! token + live `fits()` full-visibility check).

#[cfg(not(target_arch = "wasm32"))]
mod review;

use browser_policy::{
    AppSchemeAction, AppSchemeSource, classify_app_link, destination_origin, is_file_scheme,
    is_http_with_credentials, is_safe_os_external_url,
};
use opencode_kernel::AppFeedback;
use rune::{PointerButton, Tx};

use super::host::BrowserLinksHost;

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
pub use self::review::{
    AppLinkReview, clear_native_app_link_reviews, confirm_app_link_review, dismiss_app_link_review,
    is_browser_tab_currently_selected_and_open, is_browser_tab_drawn_in_open_pane,
    note_app_link_pointer, observe_app_link_review_layout, observe_app_link_target_box,
    observe_app_link_target_text, observe_app_link_window_rect, poll_app_link_reviews,
    queue_browser_app_link_review, queue_browser_app_link_review_for_tab, sync_app_link_reviews,
};

pub(super) fn copy_link_with_toast(app: &mut dyn AppFeedback, tx: &mut Tx, text: String) {
    tx.copy(text);
    app.toast_say(opencode_i18n::t!("common.copied").to_owned(), String::new());
}

/// Routes a web or app-scheme URL clicked in a session through `browser_policy`, matching
/// official `app-links.ts:22-29`, `render.tsx:212,229`, and `refusal-bar.tsx:18-63`.
pub fn route_web_or_app_link(
    app: &mut dyn BrowserLinksHost,
    sid: Option<&str>,
    href: &str,
    source: LinkSource,
    open: LinkOpen,
    tx: &mut Tx,
) {
    route_web_or_app_link_inner(app, sid, href, source, open, true, false, tx);
}

/// Routes a web/app link initiated by a third-party plugin or tool call (`Links:Open`),
/// refusing `artifact://` and same-server `/api/experimental/artifacts/...` preview grants.
/// Non-tool plugin calls follow [`LinkOpen::Click`] (`Settings > Browser` and click modifiers),
/// while tool-scoped (`agent`) calls stay in the browser pane.
pub fn route_plugin_web_or_app_link(
    app: &mut dyn BrowserLinksHost,
    sid: Option<&str>,
    href: &str,
    source: LinkSource,
    agent: bool,
    tx: &mut Tx,
) {
    let open = if agent { LinkOpen::Pane } else { LinkOpen::Click };
    route_web_or_app_link_inner(app, sid, href, source, open, false, agent, tx);
}

#[allow(clippy::too_many_arguments)]
fn route_web_or_app_link_inner(
    app: &mut dyn BrowserLinksHost,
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
    if !allow_artifacts
        && (browser_policy::preview::is_artifact_scheme(trimmed)
            || app.is_same_server_artifact_link(sid, trimmed))
    {
        return;
    }
    // A user's click opens a web link where `Settings > Browser` (`Open links in`) picks: the OS
    // default browser unless set to OpenCode. Shift opens it in the other one and skips the
    // artifact handler so Shift-click falls through; Ctrl, Cmd, Alt or a middle-click always
    // opens in the OS default browser. The link menu picks explicitly, and an agent's tool-scoped
    // `Links:Open` keeps the pane.
    let in_opencode = app.browser_links_in_opencode();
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
    if allow_artifacts
        && !external
        && !alternate
        && !middle
        && let Some(sid) = sid
        && app.try_open_artifact_link_in_pane(sid, trimmed, tx)
    {
        return;
    }
    let is_http = trimmed.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        || trimmed.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"));
    if is_http {
        if is_http_with_credentials(trimmed) {
            app.toast_fail(
                opencode_i18n::t!("plugin.browser.refused.credentials").to_owned(),
                String::new(),
            );
            return;
        }
        if destination_origin(trimmed).is_none() {
            return;
        }
        let open_in_pane = pane && !external && !middle && links_open_in_pane(app, sid);
        if open_in_pane {
            app.open_web_link_in_pane(sid, trimmed, agent, tx);
        } else if !agent && app.is_live() {
            if !is_safe_os_external_url(trimmed) {
                // The OS-open path would drop it silently: say which address can't open.
                app.toast_fail(
                    opencode_i18n::t!("rune.browser.menu.pageUnavailable").to_owned(),
                    trimmed.to_owned(),
                );
            } else if app.external_url_allowed_for_session(sid, trimmed) {
                app.open_external_url(tx, trimmed);
            } else {
                app.toast_fail(
                    opencode_i18n::t!("rune.browser.menu.pageUnavailable").to_owned(),
                    String::new(),
                );
            }
        }
        return;
    }
    if agent {
        return;
    }
    // A server-relative artifact route has nowhere to open but the artifact preview, which didn't take it.
    if allow_artifacts && browser_policy::preview::artifact_link(trimmed, "").is_some() {
        app.toast_fail(
            opencode_i18n::t!("plugin.browser.failed.unavailable.title").to_owned(),
            String::new(),
        );
        return;
    }
    // Non-HTTP(S) scheme: validate the ORIGINAL string without trimming away unsafe characters.
    match classify_app_link(href, AppSchemeSource::Conversation) {
        // Official `app-links.ts:22-29` & `render.tsx:212`: safe `mailto:` opens in OS mail client.
        Some(AppSchemeAction::Mail) => {
            if app.is_live() {
                app.open_external_url(tx, href);
            }
        }
        Some(AppSchemeAction::Open) => {
            if let Some(sid) = sid
                && !app.narrow()
                && !app.browser_unsupported()
                && app.queue_browser_app_link_review(sid, href, AppSchemeSource::Conversation)
            {
                return;
            }
            copy_link_with_toast(app, tx, href.to_owned());
        }
        Some(AppSchemeAction::Copy) => copy_link_with_toast(app, tx, href.to_owned()),
        None => {}
    }
}

/// Whether a web link for session `sid` can open in the browser pane rather than the OS
/// default browser.
pub fn links_open_in_pane(app: &dyn BrowserLinksHost, sid: Option<&str>) -> bool {
    sid.is_some() && !app.narrow() && !app.browser_unsupported()
}

/// Clears all active app-link reviews immediately (called on window blur).
pub fn clear_app_link_reviews(app: &mut dyn BrowserLinksHost) {
    app.clear_native_app_link_reviews();
}