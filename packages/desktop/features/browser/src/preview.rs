//! App-side `oc-preview://` routing and authenticated remote/artifact proxy runner (`#63002`).
//!
//! Responsibilities:
//! - Classify workspace `file://`, remote `workspace://<sid>/...`, `artifact://<id>/...`, and
//!   same-server `/api/experimental/artifacts/<id>/view/...` URLs into isolated [`PreviewSpec`]s.
//! - Reject direct `oc-preview://`, cross-session `workspace://`, outside-workspace `file://`,
//!   and (for agent requests) hidden/secret entry HTML documents.
//! - Fail closed on older engines once `Ready { preview: false }` is known (never failing during
//!   `Connecting`, never falling back to `file://`, and never sending `OpenTab("about:blank")`).
//! - Answer `EngineMsg::PreviewFetch` on a bounded worker pool (8 workers, 64 global slots,
//!   16/tab RAII permit, `catch_unwind`) using strictly the tab's bound owning session `Server`
//!   handle (`max_redirects(0)`, `Accept-Encoding: identity`, 15 s header / 30 s per-read
//!   streaming timeouts, immediate per-request & per-tab socket shutdown via `PreviewAbort`, bounded chunk back-pressure,
//!   exact status/length/range checks, single-encoded remote paths, and generation-guarded errors).

mod fetch;
mod reload;

use browser_pane::policy::preview::{
    artifact_address, artifact_link, encode_rel_path, is_artifact_scheme, is_hidden_or_secret_path,
    is_preview_scheme,
    is_workspace_scheme, local_display_url, parse_prefixed_path, preview_allowed,
    preview_path_valid, relative_to_root, root_is_windows, workspace_prefix,
};
use browser_pane::protocol::RemoteScope;
use browser_pane::{EngineStatus, PreviewAlive, PreviewSpec};
use opencode_kit::client::PreviewAbort;
use opencode_servers::ServerKey;

pub use fetch::{
    bind_preview_tab, bind_preview_tab_for, has_pending_preview_work, pump_preview_fetches,
    revoke_preview_binding,
};
pub use reload::{PreviewReload, can_navigate_preview_in_place, plan_preview_reload, preview_spec_display_url};

use super::activity::mark_browser_tab_unseen;
use super::host::{BrowserPaneTarget, BrowserSurfaceHost, browser_panel_key};

/// Tab-scoped binding pinning a preview tab strictly to the owning session's live server handle,
/// a monotonic generation, an atomic liveness flag, an HTTP socket abort group, and a per-tab
/// concurrent-fetch counter.
pub struct PreviewTabBinding {
    pub server_key: ServerKey,
    pub server: opencode_kit::client::Server,
    pub generation: u64,
    pub alive: PreviewAlive,
    pub abort: PreviewAbort,
}

pub enum PreviewTarget {
    NotPreview,
    Refused(&'static str),
    Preview {
        display_url: String,
        spec: PreviewSpec,
    },
}

/// Whether the active browser engine supports isolated `oc-preview://` tabs.
/// Returns `true` while disconnected OR still in `Connecting` (before `Ready` arrives) so
/// tabs wait cleanly in `pending_opens`; returns `false` ONLY once `Ready { preview: false }`
/// is known (`notes/review-rd281.md` PR 2 Blocker #4).
pub fn browser_preview_supported(app: &dyn BrowserSurfaceHost) -> bool {
    app.use_mock_browser()
        || !app.browser().host.engine_caps_known()
        || app.browser().host.engine_preview()
}

/// Resolves `(ServerKey, Server)` for `sid` using `App::browser_server_for_session`'s
/// active-first precedence (never substituting `active` for a known parked-only session).
pub fn preview_server_for(app: &dyn BrowserSurfaceHost, sid: Option<&str>) -> Option<(ServerKey, opencode_kit::client::Server)> {
    preview_server_for_owner(app, None, sid)
}

/// Resolves `(ServerKey, Server)` using explicit `owner` when provided, otherwise matching
/// `App::browser_server_for_session`'s active-first precedence.
pub fn preview_server_for_owner(
    app: &dyn BrowserSurfaceHost,
    owner: Option<&ServerKey>,
    sid: Option<&str>,
) -> Option<(ServerKey, opencode_kit::client::Server)> {
    let key = owner.cloned().unwrap_or_else(|| app.browser_server_for_session(sid));
    app.live_server_for_owner( &key).map(|srv| (key, srv))
}

/// Whether session `sid` lives on the local sidecar disk (`is_sidecar && server.is_local()`).
pub fn session_server_is_local(app: &dyn BrowserSurfaceHost, sid: Option<&str>) -> bool {
    session_server_is_local_for(app, None, sid)
}

/// Whether the session's owning server (explicit `owner` when given) lives on the local sidecar.
pub fn session_server_is_local_for(app: &dyn BrowserSurfaceHost, owner: Option<&ServerKey>, sid: Option<&str>) -> bool {
    if let Some((key, srv)) = preview_server_for_owner(app, owner, sid) {
        return key.is_sidecar() && srv.is_local();
    }
    let key = owner.cloned().unwrap_or_else(|| app.browser_server_for_session(sid));
    app.is_local_sidecar_key(&key)
}

/// Resolves `sid`'s workspace directory strictly on its owning server (never falling back to
/// `app.draft_dir()` for a parked server or an inactive live session).
#[allow(dead_code)]
pub fn browser_session_directory(app: &dyn BrowserSurfaceHost, sid: &str) -> String {
    browser_session_directory_for(app, None, sid, None)
}

/// Resolves `sid`'s workspace directory strictly on `owner` when provided (otherwise via
/// `App::browser_server_for_session`, never falling back to `app.draft_dir()` off-active),
/// consulting `fallback_dir` when the session is not yet indexed locally.
pub fn browser_session_directory_for(
    app: &dyn BrowserSurfaceHost,
    owner: Option<&ServerKey>,
    sid: &str,
    fallback_dir: Option<&str>,
) -> String {
    let inferred = owner.is_none().then(|| app.browser_server_for_session(Some(sid)));
    let resolved_owner = owner.or(inferred.as_ref());
    let active = app.active_server();
    let fallback = fallback_dir.filter(|d| !d.is_empty());
    if let Some(key) = resolved_owner
        && key != active
    {
        return app
            .parked_session_directory(key, sid)
            .or_else(|| fallback.map(str::to_owned))
            .or_else(|| app.open_tab_directory(key, sid))
            .unwrap_or_default();
    }
    app.session_untracked(sid)
        .map(|info| info.directory.as_str())
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
        .or_else(|| fallback.map(str::to_owned))
        .or_else(|| app.open_tab_directory(active, sid))
        .unwrap_or_else(|| {
            if owner.is_none() && (!app.is_live() || app.active_session_id() == Some(sid)) {
                app.draft_dir().to_owned()
            } else {
                String::new()
            }
        })
}

/// Whether session `sid` can open its workspace files in the pane (`policy.ts:398`).
pub fn browser_offers_workspace(app: &dyn BrowserSurfaceHost, sid: Option<&str>) -> bool {
    browser_offers_workspace_for(app, None, sid, None)
}

pub fn browser_offers_workspace_for(
    app: &dyn BrowserSurfaceHost,
    owner: Option<&ServerKey>,
    sid: Option<&str>,
    fallback_dir: Option<&str>,
) -> bool {
    !app.browser_file_roots_for(owner, sid, fallback_dir).is_empty()
        || sid.is_some_and(|id| {
            !session_server_is_local_for(app, owner, Some(id))
                && browser_pane::policy::is_valid_workspace_root(
                    &browser_session_directory_for(app, owner, id, fallback_dir),
                )
        })
}

/// Classifies `url` for session `sid` into either a normal web navigation, a refusal code,
/// or an isolated preview grant specification (`Local`, `Remote`, or `Artifact`).
/// When `agent` is `true`, hidden/dotfile entry HTML documents are strictly refused.
pub fn resolve_preview_target(app: &dyn BrowserSurfaceHost, sid: Option<&str>, url: &str, agent: bool) -> PreviewTarget {
    resolve_preview_target_for(app, None, sid, None, url, agent)
}

pub fn resolve_preview_target_for(
    app: &dyn BrowserSurfaceHost,
    owner: Option<&ServerKey>,
    sid: Option<&str>,
    fallback_dir: Option<&str>,
    url: &str,
    agent: bool,
) -> PreviewTarget {
    let trimmed = url.trim();
    let workspace_refusal = if browser_offers_workspace_for(app, owner, sid, fallback_dir) {
        "browser.address.workspace"
    } else {
        "browser.address.web"
    };
    let allow_hidden_entry = !agent;

    if is_preview_scheme(trimmed) {
        return PreviewTarget::Refused(workspace_refusal);
    }
    if is_artifact_scheme(trimmed) {
        return resolve_artifact_target(trimmed);
    }
    if let Some((_, srv)) = preview_server_for_owner(app, owner, sid)
        && let Some(addr) = artifact_link(trimmed, &srv.base)
    {
        return resolve_artifact_target(&addr);
    }
    if is_workspace_scheme(trimmed) {
        let Some(sid) = sid else {
            return PreviewTarget::Refused("browser.address.web");
        };
        let prefix = workspace_prefix(sid);
        let dir = browser_session_directory_for(app, owner, sid, fallback_dir);
        let Some(rel) = parse_prefixed_path(trimmed, &prefix, root_is_windows(&dir)) else {
            return PreviewTarget::Refused("browser.address.workspace");
        };
        let suffix = trimmed.find(['?', '#']).map(|i| &trimmed[i..]).unwrap_or("");
        return resolve_remote_workspace_target(app, owner, sid, fallback_dir, &rel, suffix, allow_hidden_entry);
    }
    if browser_pane::policy::is_file_scheme(trimmed) {
        let suffix = trimmed.find(['?', '#']).map(|i| &trimmed[i..]).unwrap_or("");
        let roots = app.browser_file_roots_for(owner, sid, fallback_dir);
        if browser_pane::policy::file_url_within(trimmed, &roots) {
            let Some(target) = browser_pane::policy::local_file_path(trimmed) else {
                return PreviewTarget::Refused(workspace_refusal);
            };
            let Some((root, rel)) = roots.iter().find_map(|r| relative_to_root(&target, r).map(|rel| (r.clone(), rel))) else {
                return PreviewTarget::Refused(workspace_refusal);
            };
            if (agent && is_hidden_or_secret_path(&rel, cfg!(windows)))
                || !preview_allowed(&root, &rel, &rel, allow_hidden_entry)
            {
                return PreviewTarget::Refused("browser.address.workspace");
            }
            let display_url = local_display_url(&root, &rel, suffix);
            return PreviewTarget::Preview {
                display_url,
                spec: PreviewSpec::Local { root, document: rel },
            };
        }
        // User-initiated local file opens on the user's own machine need no workspace confinement;
        // agent-driven navigations stay scoped to the session folder and remote sessions never
        // touch local disk.
        if !agent
            && session_server_is_local_for(app, owner, sid)
            && let Some(target) = browser_pane::policy::local_file_path(trimmed)
            && let Some((display_url, spec)) =
                resolve_local_file_target(&target, suffix, app.use_mock_browser(), false)
        {
            return PreviewTarget::Preview { display_url, spec };
        }
        return PreviewTarget::Refused(workspace_refusal);
    }
    PreviewTarget::NotPreview
}

fn resolve_artifact_target(address: &str) -> PreviewTarget {
    let Some(item) = artifact_address(address) else {
        return PreviewTarget::Refused("browser.address.web");
    };
    let decoded = if item.path.is_empty() {
        String::new()
    } else {
        let Some(d) = parse_prefixed_path(&item.path, "", true) else {
            return PreviewTarget::Refused("browser.address.web");
        };
        d
    };
    let display_url = format!("artifact://{}/{}", item.id, item.path);
    PreviewTarget::Preview {
        display_url,
        spec: PreviewSpec::Artifact { artifact_id: item.id, path: decoded },
    }
}

pub fn resolve_workspace_file_target(
    app: &dyn BrowserSurfaceHost,
    sid: &str,
    rel_path: &str,
    agent: bool,
) -> PreviewTarget {
    resolve_workspace_file_target_with_suffix(app, None, sid, None, rel_path, "", agent)
}

pub fn resolve_workspace_file_target_with_suffix(
    app: &dyn BrowserSurfaceHost,
    owner: Option<&ServerKey>,
    sid: &str,
    fallback_dir: Option<&str>,
    rel_path: &str,
    suffix: &str,
    agent: bool,
) -> PreviewTarget {
    let norm = rel_path.replace('\\', "/");
    let rel = norm.trim_start_matches('/');
    let allow_hidden_entry = !agent;
    if session_server_is_local_for(app, owner, Some(sid)) {
        let roots = app.browser_file_roots_for(owner, Some(sid), fallback_dir);
        let Some(root) = roots.first().cloned() else {
            return PreviewTarget::Refused("browser.address.web");
        };
        if !preview_path_valid(rel, cfg!(windows))
            || (agent && is_hidden_or_secret_path(rel, cfg!(windows)))
            || !preview_allowed(&root, rel, rel, allow_hidden_entry)
        {
            return PreviewTarget::Refused("browser.address.workspace");
        }
        let display_url = local_display_url(&root, rel, suffix);
        return PreviewTarget::Preview {
            display_url,
            spec: PreviewSpec::Local { root, document: rel.to_owned() },
        };
    }
    resolve_remote_workspace_target(app, owner, sid, fallback_dir, rel, suffix, allow_hidden_entry)
}

fn resolve_remote_workspace_target(
    app: &dyn BrowserSurfaceHost,
    owner: Option<&ServerKey>,
    sid: &str,
    fallback_dir: Option<&str>,
    rel: &str,
    suffix: &str,
    allow_hidden_entry: bool,
) -> PreviewTarget {
    let dir = browser_session_directory_for(app, owner, sid, fallback_dir);
    let is_win = root_is_windows(&dir);
    if dir.is_empty()
        || !preview_path_valid(rel, is_win)
        || (!allow_hidden_entry && is_hidden_or_secret_path(rel, is_win))
        || !preview_allowed(&dir, rel, rel, allow_hidden_entry)
    {
        return PreviewTarget::Refused("browser.address.workspace");
    }
    let prefix = workspace_prefix(sid);
    let display_url = format!("{prefix}{}{suffix}", encode_rel_path(rel));
    PreviewTarget::Preview {
        display_url,
        spec: PreviewSpec::Remote {
            root: dir,
            session_prefix: prefix,
            document: rel.to_owned(),
            scope: RemoteScope::Workspace,
        },
    }
}

/// Resolves a user-opened absolute local file path into an isolated `PreviewSpec::Local` anchored
/// at its verified parent directory (refusing UNC, device, and non-local/autofs paths before disk
/// access). Never called for agent-driven navigations or remote sessions.
fn resolve_local_file_target(
    target: &str,
    suffix: &str,
    mock: bool,
    require_existing_leaf: bool,
) -> Option<(String, PreviewSpec)> {
    let parent = opencode_kit::path::parent(target);
    let document = opencode_kit::path::basename(target);
    if parent.is_empty()
        || !opencode_kit::path::is_absolute(target)
        || browser_pane::policy::is_unc_or_device_path_for(target, cfg!(windows))
        || !preview_path_valid(document, cfg!(windows))
    {
        return None;
    }
    let root = if mock {
        parent.to_owned()
    } else {
        let root = browser_pane::policy::resolve_local_root(parent).ok()?.path;
        // Also verify the leaf itself is not a symlink/reparse point or non-local mount, since the
        // engine opens `PreviewSpec::Local` entries with `O_NOFOLLOW` / no-reparse handles.
        let candidate = format!("{}/{document}", root.trim_end_matches(['/', '\\']));
        browser_pane::policy::verify_within_root(&candidate, &root, require_existing_leaf)?;
        root
    };
    if !preview_allowed(&root, document, document, true) {
        return None;
    }
    let display_url = local_display_url(&root, document, suffix);
    Some((display_url, PreviewSpec::Local { root, document: document.to_owned() }))
}

/// Resolves an absolute HTML path outside the session's folder for a user-initiated preview
/// (inline in the Files viewer or in a browser-pane tab).
///
/// Local sessions prefer an isolated `PreviewSpec::Local` anchored at the file's verified parent
/// folder so sibling CSS/JS/assets load cleanly. When a local file cannot be opened directly as a
/// verified non-symlink local file (for example a symlinked HTML leaf or a network mount), and for
/// all remote sessions, this falls back to a single-document `GET /api/fs/read` preview through the
/// owning server (never touching local disk for remote sessions, and still refusing UNC/device paths).
pub fn resolve_outside_html_target(app: &dyn BrowserSurfaceHost, sid: &str, path: &str) -> PreviewTarget {
    if !browser_pane::policy::preview::is_html_path(path) || !opencode_kit::path::is_absolute(path) {
        return PreviewTarget::Refused("browser.address.workspace");
    }
    if session_server_is_local_for(app, None, Some(sid))
        && let Some((display_url, spec)) =
            resolve_local_file_target(path, "", app.use_mock_browser(), true)
    {
        return PreviewTarget::Preview { display_url, spec };
    }
    let root = opencode_kit::path::parent(path);
    let document = opencode_kit::path::basename(path);
    let windows = root_is_windows(root);
    if root.is_empty()
        || browser_pane::policy::is_unc_or_device_path_for(path, windows)
        || !preview_path_valid(document, windows)
        || !preview_allowed(root, document, document, true)
        || (!app.use_mock_browser() && preview_server_for(app, Some(sid)).is_none())
    {
        return PreviewTarget::Refused("browser.address.workspace");
    }
    // A distinct display authority keeps "Show source" and address-bar navigation
    // from resolving this basename against an unrelated file in the workspace.
    let session_prefix = workspace_prefix("outside");
    let display_url = format!("{session_prefix}{}", encode_rel_path(document));
    let spec = PreviewSpec::Remote {
        root: root.to_owned(),
        session_prefix,
        document: document.to_owned(),
        scope: RemoteScope::Document,
    };
    PreviewTarget::Preview { display_url, spec }
}

/// Resolves a user-clicked outside HTML link for a browser-pane tab when the pane is available.
pub fn outside_html_preview(app: &dyn BrowserSurfaceHost, sid: &str, path: &str) -> Option<(String, PreviewSpec)> {
    if !app.opens_as_page(path) {
        return None;
    }
    match resolve_outside_html_target(app, sid, path) {
        PreviewTarget::Preview { display_url, spec } => Some((display_url, spec)),
        PreviewTarget::Refused(_) | PreviewTarget::NotPreview => None,
    }
}

/// Opens a workspace HTML/file preview tab (local or remote) in its own isolated context.
/// Never falls back to `file://` on older engines lacking `Ready.preview`.
pub fn open_workspace_preview_tab(
    app: &mut dyn BrowserSurfaceHost,
    sid: &str,
    rel_path: &str,
    target_pane: Option<BrowserPaneTarget>,
    steal_focus: bool,
) -> u64 {
    if !browser_preview_supported(app) {
        return open_refused_browser_tab(app,
            Some(sid),
            "browser.preview.unsupported",
            target_pane,
            steal_focus,
        );
    }
    match resolve_workspace_file_target(app, sid, rel_path, false) {
        PreviewTarget::Preview { display_url, spec } => {
            open_resolved_preview_tab(app, Some(sid), &display_url, spec, target_pane, steal_focus, None)
        }
        PreviewTarget::Refused(code) => {
            open_refused_browser_tab(app, Some(sid), code, target_pane, steal_focus)
        }
        PreviewTarget::NotPreview => {
            open_refused_browser_tab(app, Some(sid), "browser.address.workspace", target_pane, steal_focus)
        }
    }
}

/// Opens an artifact preview tab if `href` names an artifact on the owning session's server or `artifact://`.
pub fn try_open_artifact_link(app: &mut dyn BrowserSurfaceHost, sid: &str, href: &str) -> bool {
    if !app.browser_plugin_ready() {
        return false;
    }
    if let PreviewTarget::Preview { display_url, spec: spec @ PreviewSpec::Artifact { .. } } =
        resolve_preview_target(app, Some(sid), href, false)
    {
        open_resolved_preview_tab(app, Some(sid), &display_url, spec, None, true, None);
        return true;
    }
    false
}

pub fn insert_mock_blank_tab(app: &mut dyn BrowserSurfaceHost, url: &str, title: &str) -> u64 {
    let id = app.browser_mut().host.insert_mock_tab(url, title, EngineStatus::Ready);
    app.browser_mut().host.set_mock_history(id, false, false);
    id
}

pub fn finish_opened_browser_tab_for(
    app: &mut dyn BrowserSurfaceHost, owner: Option<&ServerKey>, sid: Option<&str>, id: u64, target_pane: Option<BrowserPaneTarget>,
    steal_focus: bool, driver: Option<browser_pane::TabDriver>,
) -> u64 {
    let is_agent = matches!(driver, Some(browser_pane::TabDriver::Agent));
    if let Some(d) = driver {
        app.browser_mut().host.set_tab_driver(id, d);
    }
    attach_browser_tab_to_session_for(app, owner, sid, id, target_pane, steal_focus);
    if is_agent {
        mark_browser_tab_unseen(app, id);
    }
    crate::browse::pairing::on_new_browser_tab_opened(app);
    id
}

pub fn open_refused_with_driver_for(
    app: &mut dyn BrowserSurfaceHost, owner: Option<&ServerKey>, sid: Option<&str>, code: &str, target_pane: Option<BrowserPaneTarget>,
    steal_focus: bool, driver: Option<browser_pane::TabDriver>,
) -> u64 {
    let id = open_refused_browser_tab_for(app, owner, sid, code, target_pane, steal_focus);
    if let Some(d) = driver {
        app.browser_mut().host.set_tab_driver(id, d);
    }
    id
}

pub fn open_resolved_preview_tab(
    app: &mut dyn BrowserSurfaceHost, sid: Option<&str>, display_url: &str, spec: PreviewSpec,
    target_pane: Option<BrowserPaneTarget>, steal_focus: bool, driver: Option<browser_pane::TabDriver>,
) -> u64 {
    open_resolved_preview_tab_for(app, None, sid, display_url, spec, target_pane, steal_focus, driver)
}

#[allow(clippy::too_many_arguments)]
pub fn open_resolved_preview_tab_for(
    app: &mut dyn BrowserSurfaceHost, owner: Option<&ServerKey>, sid: Option<&str>, display_url: &str, spec: PreviewSpec,
    target_pane: Option<BrowserPaneTarget>, steal_focus: bool, driver: Option<browser_pane::TabDriver>,
) -> u64 {
    if !browser_preview_supported(app) {
        return open_refused_with_driver_for(app, owner, sid, "browser.preview.unsupported", target_pane, steal_focus, driver);
    }
    let id = if app.use_mock_browser() {
        let tag = spec.tag();
        let title = preview_title(display_url);
        let id = insert_mock_blank_tab(app, display_url, &title);
        app.browser_mut().host.set_mock_preview(id, tag, spec);
        id
    } else {
        app.browser_mut().host.open_preview_tab(display_url, spec, driver.is_some())
    };
    let resolved = owner.cloned().unwrap_or_else(|| app.browser_server_for_session(sid));
    bind_preview_tab_for(app, id, Some(&resolved), sid);
    finish_opened_browser_tab_for(app, Some(&resolved), sid, id, target_pane, steal_focus, driver)
}

#[allow(dead_code)]
pub fn reopen_resolved_preview_tab(app: &mut dyn BrowserSurfaceHost, id: u64, sid: Option<&str>, display_url: &str, spec: PreviewSpec) {
    reopen_resolved_preview_tab_for(app, id, None, sid, display_url, spec);
}

pub fn reopen_resolved_preview_tab_for(
    app: &mut dyn BrowserSurfaceHost, id: u64, owner: Option<&ServerKey>, sid: Option<&str>, display_url: &str, spec: PreviewSpec,
) {
    if !browser_preview_supported(app) {
        revoke_preview_binding(app, id);
        app.browser_mut().host.set_mock_refusal(id, "browser.preview.unsupported");
        return;
    }
    revoke_preview_binding(app, id);
    if app.use_mock_browser() {
        let tag = spec.tag();
        let title = preview_title(display_url);
        app.browser_mut().host.set_mock_page(id, display_url, &title);
        app.browser_mut().host.set_mock_preview(id, tag, spec);
    } else {
        app.browser_mut().host.reopen_tab_as_preview(id, display_url, spec);
    }
    bind_preview_tab_for(app, id, owner, sid);
}

/// Opens a locally refused tab WITHOUT sending any `HostMsg::OpenTab` to the engine.
pub fn open_refused_browser_tab(
    app: &mut dyn BrowserSurfaceHost, sid: Option<&str>, code: &str, target_pane: Option<BrowserPaneTarget>, steal_focus: bool,
) -> u64 {
    open_refused_browser_tab_for(app, None, sid, code, target_pane, steal_focus)
}

pub fn open_refused_browser_tab_for(
    app: &mut dyn BrowserSurfaceHost, owner: Option<&ServerKey>, sid: Option<&str>, code: &str, target_pane: Option<BrowserPaneTarget>, steal_focus: bool,
) -> u64 {
    let id = if app.use_mock_browser() {
        let id = insert_mock_blank_tab(app, "about:blank", "");
        app.browser_mut().host.set_mock_refusal(id, code);
        id
    } else {
        let ctx = app.browser_context_for_session_for(owner, sid);
        app.browser_mut().host.open_refused_tab(code, ctx)
    };
    attach_browser_tab_to_session_for(app, owner, sid, id, target_pane, steal_focus);
    id
}

pub fn attach_browser_tab_to_session_for(
    app: &mut dyn BrowserSurfaceHost,
    owner: Option<&ServerKey>,
    sid: Option<&str>,
    id: u64,
    target_pane: Option<BrowserPaneTarget>,
    steal_focus: bool,
) {
    if let Some(sid) = sid {
        let srv = owner
            .cloned()
            .unwrap_or_else(|| app.browser_server_for_session(Some(sid)));
        app.browser_mut().tabs_entry(&srv, sid).push(id);
        let key = browser_panel_key(id);
        if srv != *app.active_server() {
            app.append_off_checkout_side_tab(&srv, sid, &key);
        } else if steal_focus {
            app.open_side_tab_for_session(sid, &key, target_pane, false, false);
        } else {
            app.open_side_tab_for_session_keeping_keyboard(sid, &key, target_pane, false, false);
        }
    }
}

/// Normalizes a URL for agent tools (`Browser:NormalizeUrl`), allowing local workspace `file://`,
/// same-session `workspace://<sid>/...`, and `artifact://<id>/...` when supported and non-hidden.
pub fn normalize_browser_url_for_session(
    app: &dyn BrowserSurfaceHost,
    sid: Option<&str>,
    raw: &str,
    agent: bool,
) -> Result<String, String> {
    normalize_browser_url_for_session_for(app, None, sid, None, raw, agent)
}

pub fn normalize_browser_url_for_session_for(
    app: &dyn BrowserSurfaceHost,
    owner: Option<&ServerKey>,
    sid: Option<&str>,
    fallback_dir: Option<&str>,
    raw: &str,
    agent: bool,
) -> Result<String, String> {
    let candidate = browser_pane::with_scheme(raw);
    let live_no_preview = app.browser().host.engine_caps_known()
        && !app.browser().host.engine_preview();
    match resolve_preview_target_for(app, owner, sid, fallback_dir, &candidate, agent) {
        PreviewTarget::Preview { display_url, .. } => {
            if live_no_preview {
                Err("Previews require an updated browser engine.".to_owned())
            } else {
                Ok(display_url)
            }
        }
        PreviewTarget::Refused(code) => {
            let has_roots = !app.browser_file_roots_for(owner, sid, fallback_dir).is_empty();
            let why = match code {
                "browser.address.credentials" => browser_pane::policy::Refusal::Credentials,
                "browser.address.workspace" => browser_pane::policy::Refusal::Workspace,
                _ => browser_pane::policy::Refusal::Web,
            };
            Err(why.agent_message(has_roots).to_owned())
        }
        PreviewTarget::NotPreview => browser_pane::normalize_url(&candidate, &[]),
    }
}

fn preview_title(display_url: &str) -> String {
    let base = display_url.split(['?', '#']).next().unwrap_or(display_url);
    base.rsplit('/')
        .find(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| display_url.to_owned())
}
