//! Safe reuse lookup for idle, unclaimed agent-opened tabs (`tabs.open` / `browser_open`).
//!
//! Prevents duplicate tab pileup when an agent repeatedly opens the same page or workspace preview
//! in the same session, while strictly refusing to hijack user-opened, user-claimed,
//! user-taken-over, busy/in-flight, isolated/private, cross-session, or cross-context tabs.

use browser_pane::policy::extension_origin;
use browser_pane::{ContextKind, PreviewSpec, TabDriver};
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use url::Url;

use super::super::BROWSER_RPC;
use super::super::session::SessionAttachment;
use super::close::{tab_has_active_rpc_work, tab_waiting_on_user};
use crate::App;

#[derive(PartialEq, Eq)]
struct WebUrlKey {
    scheme: String,
    host: Option<String>,
    port: Option<u16>,
    path: String,
    query: Option<String>,
    hash_route: Option<String>,
}

enum ReuseTarget<'a> {
    Web { key: WebUrlKey, expected_context: ContextKind },
    Preview { display_url: &'a str, spec: &'a PreviewSpec },
}

fn normalize_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn web_url_key(raw: &str) -> Option<WebUrlKey> {
    let parsed = Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str().map(str::to_owned);
    let hash_route = parsed
        .fragment()
        .filter(|f| f.starts_with('/'))
        .map(str::to_owned);
    Some(WebUrlKey {
        scheme: parsed.scheme().to_owned(),
        host,
        port: parsed.port_or_known_default(),
        path: normalize_path(parsed.path()),
        query: parsed.query().map(str::to_owned),
        hash_route,
    })
}

fn preview_url_key(raw: &str) -> (&str, Option<&str>) {
    let trimmed = raw.trim();
    let (base_and_query, frag) = match trimmed.split_once('#') {
        Some((before, f)) => (before, Some(f)),
        None => (trimmed, None),
    };
    let hash_route = frag.filter(|f| f.starts_with('/'));
    (base_and_query, hash_route)
}

fn web_context_matches(expected: &ContextKind, actual: &ContextKind) -> bool {
    match (expected, actual) {
        (ContextKind::Default, ContextKind::Default) => true,
        (
            ContextKind::RemoteServer { server_id: a, .. },
            ContextKind::RemoteServer { server_id: b, .. },
        ) => a.trim() == b.trim(),
        _ => false,
    }
}

fn find_matching_tab(
    app: &App,
    att: Option<&SessionAttachment>,
    server: &ServerKey,
    sid: &str,
    target: &ReuseTarget<'_>,
) -> Option<u64> {
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let session_tab_ids = browser.tabs_for(server, sid)?;
    if session_tab_ids.is_empty() {
        return None;
    }
    let host = &browser.host;
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let active_agent_wire = att.and_then(|a| a.agent_tab_id.as_deref());

    let mut best: Option<((bool, bool, usize), u64)> = None;
    for (idx, &tab_id) in session_tab_ids.iter().enumerate() {
        if let Some(a) = att
            && !a.host_to_wire.contains_key(&tab_id)
        {
            continue;
        }
        if app.browser_tab_owner(tab_id) != Some((server, sid))
            || crate::plugin_host::native::embeds::is_embed_tab(app, tab_id)
        {
            continue;
        }
        let opened_takeovers = match target {
            ReuseTarget::Web { .. } => st.agent_tabs.opened.get(&tab_id).copied(),
            ReuseTarget::Preview { .. } => st.agent_tabs.opened_previews.get(&tab_id).copied(),
        };
        let Some(opened_takeovers) = opened_takeovers else {
            continue;
        };
        if st.agent_tabs.is_user_claimed(tab_id) {
            continue;
        }
        let Some(t) = host.tab(tab_id) else {
            continue;
        };
        if t.prompts.driver != Some(TabDriver::Agent)
            || t.prompts.user_takeovers != opened_takeovers
            || t.inspecting
            || browser.overlay.active_for(tab_id)
            || t.loading
            || t.residency().is_waking()
            || (!app.use_mock_browser() && t.has_engine_tab() && !t.engine_confirmed())
            || st.active_trace_host == Some(tab_id)
            || browser.devtools.values().any(|p| p.tab_id == tab_id)
            || att.is_some_and(|a| tab_has_active_rpc_work(a, tab_id))
            || st.sessions.values().any(|other| tab_has_active_rpc_work(other, tab_id))
            || tab_waiting_on_user(browser, host, t, tab_id)
            || extension_origin(&t.url)
            || matches!(t.context, ContextKind::Private)
        {
            continue;
        }
        let matches_target = match target {
            ReuseTarget::Web { key, expected_context } => {
                t.preview.is_none()
                    && t.preview_spec.is_none()
                    && web_context_matches(expected_context, &t.context)
                    && web_url_key(&t.url).as_ref() == Some(key)
            }
            ReuseTarget::Preview { display_url, spec } => {
                !matches!(t.context, ContextKind::RemoteServer { .. })
                    && t.preview == Some(spec.tag())
                    && t.preview_spec.as_ref() == Some(spec)
                    && (app.use_mock_browser() || t.context == spec.context_kind(t.id))
                    && preview_url_key(&t.url) == preview_url_key(display_url)
            }
        };
        if !matches_target {
            continue;
        }
        let is_live = !t.residency().is_hibernated();
        let is_agent_tab = active_agent_wire.is_some_and(|want| {
            att.and_then(|a| a.host_to_wire.get(&tab_id)).map(String::as_str) == Some(want)
        });
        let rank = (is_live, is_agent_tab, idx);
        if best.is_none_or(|(best_rank, _)| rank > best_rank) {
            best = Some((rank, tab_id));
        }
    }
    best.map(|(_, id)| id)
}

/// Finds an idle, unclaimed, agent-opened tab in `att`'s session eligible for reuse by
/// `tabs.open` without hijacking user-opened/taken-over, busy, or cross-context tabs.
pub(in super::super) fn find_reusable_agent_tab_for_rpc(
    app: &App,
    att: &SessionAttachment,
    target_url: &str,
    preview: Option<&(String, PreviewSpec)>,
) -> Option<u64> {
    if let Some((display_url, spec)) = preview {
        let target = ReuseTarget::Preview { display_url, spec };
        return find_matching_tab(app, Some(att), &att.server_key, &att.session_id, &target);
    }
    let key = web_url_key(target_url)?;
    let expected_context = app.browser_context_for_session_for(Some(&att.server_key), Some(&att.session_id));
    let target = ReuseTarget::Web { key, expected_context };
    find_matching_tab(app, Some(att), &att.server_key, &att.session_id, &target)
}

/// Finds an idle, unclaimed, agent-opened tab in `sid` eligible for reuse by the built-in
/// browser MCP `browser_open` tool.
pub fn find_reusable_agent_tab(app: &App, sid: &str, target_url: &str) -> Option<u64> {
    let trimmed = target_url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return None;
    }
    let server = app.browser_server_for_session(Some(sid));
    match app.resolve_preview_target_for(Some(&server), Some(sid), None, trimmed, true) {
        crate::browser::preview::PreviewTarget::Preview { display_url, spec } => {
            let target = ReuseTarget::Preview { display_url: &display_url, spec: &spec };
            find_matching_tab(app, None, &server, sid, &target)
        }
        crate::browser::preview::PreviewTarget::Refused(_) => None,
        crate::browser::preview::PreviewTarget::NotPreview => {
            let key = web_url_key(trimmed)?;
            let expected_context = app.browser_context_for_session_for(Some(&server), Some(sid));
            let target = ReuseTarget::Web { key, expected_context };
            find_matching_tab(app, None, &server, sid, &target)
        }
    }
}