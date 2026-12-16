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

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use browser_pane::policy::preview::{
    artifact_address, artifact_link, encode_rel_path, is_artifact_scheme, is_preview_scheme,
    is_workspace_scheme, local_display_url, parse_prefixed_path, preview_allowed,
    preview_path_valid, relative_to_root, root_is_windows, workspace_prefix,
};
use browser_pane::protocol::RemoteScope;
use browser_pane::{EngineStatus, PreviewSpec};
use opencode_kit::client::PreviewAbort;
use opencode_servers::ServerKey;

use super::PLUGIN;
use crate::App;
use crate::panels::{SessionPane, panel_key};

/// Tab-scoped binding pinning a preview tab strictly to the owning session's live server handle,
/// a monotonic generation, an atomic liveness flag, an HTTP socket abort group, and a per-tab
/// concurrent-fetch counter.
pub(crate) struct PreviewTabBinding {
    pub server_key: ServerKey,
    pub server: opencode_kit::client::Server,
    pub generation: u64,
    pub alive: Arc<AtomicBool>,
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

impl App {
    pub(crate) fn home_dir_opt(&self) -> Option<&str> {
        (!self.home.is_empty()).then_some(self.home.as_str())
    }

    /// Whether the active browser engine supports isolated `oc-preview://` tabs.
    /// Returns `true` while disconnected OR still in `Connecting` (before `Ready` arrives) so
    /// tabs wait cleanly in `pending_opens`; returns `false` ONLY once `Ready { preview: false }`
    /// is known (`notes/review-rd281.md` PR 2 Blocker #4).
    pub fn browser_preview_supported(&self) -> bool {
        self.use_mock_browser()
            || !self.workspace_panes.browser.host.engine_caps_known()
            || self.workspace_panes.browser.host.engine_preview()
    }

    /// Resolves `(ServerKey, Server)` strictly for `sid` (never substituting `active` for a parked
    /// session). Only falls back to `active` when `sid` is `None`.
    pub(crate) fn preview_server_for(&self, sid: Option<&str>) -> Option<(ServerKey, opencode_kit::client::Server)> {
        self.preview_server_for_owner(None, sid)
    }

    /// Resolves `(ServerKey, Server)` using explicit `owner` when provided (never consulting
    /// `session_server_key(sid)` or `BROWSER_RPC`), otherwise falling back to `sid` or `active`.
    pub(crate) fn preview_server_for_owner(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
    ) -> Option<(ServerKey, opencode_kit::client::Server)> {
        let key = if let Some(key) = owner {
            key.clone()
        } else if let Some(id) = sid {
            crate::servers::runtime::session_server_key(self, id)
                .or_else(|| crate::surfaces::browser::rpc::server_for_session(self, id))?
        } else {
            crate::servers::runtime::active(self).clone()
        };
        crate::servers::runtime::live_server_for_key(self, &key).map(|srv| (key, srv))
    }

    /// Whether session `sid` lives on the local sidecar disk (`is_sidecar && server.is_local()`).
    pub(crate) fn session_server_is_local(&self, sid: Option<&str>) -> bool {
        self.session_server_is_local_for(None, sid)
    }

    /// Whether the session's owning server (explicit `owner` when given) lives on the local sidecar.
    pub(crate) fn session_server_is_local_for(&self, owner: Option<&ServerKey>, sid: Option<&str>) -> bool {
        if let Some((key, srv)) = self.preview_server_for_owner(owner, sid) {
            return key.is_sidecar() && srv.is_local();
        }
        if let Some(key) = owner {
            return crate::servers::runtime::is_local_sidecar(key);
        }
        if let Some(id) = sid
            && let Some(key) = crate::servers::runtime::session_server_key(self, id)
                .or_else(|| crate::surfaces::browser::rpc::server_for_session(self, id))
        {
            return crate::servers::runtime::is_local_sidecar(&key);
        }
        crate::servers::runtime::is_local_sidecar(crate::servers::runtime::active(self))
    }

    /// Resolves `sid`'s workspace directory strictly on its owning server (never falling back to
    /// `self.draft_dir()` for a parked server or an inactive live session).
    #[allow(dead_code)]
    pub(crate) fn browser_session_directory(&self, sid: &str) -> String {
        self.browser_session_directory_for(None, sid, None)
    }

    /// Resolves `sid`'s workspace directory strictly on `owner` when provided (never calling
    /// `session_server_key(sid)` on an explicit `ServerKey` or falling back to `self.draft_dir()`),
    /// consulting `fallback_dir` (e.g. an in-flight RPC attachment's `location.directory`) while
    /// `BROWSER_RPC.sessions` is temporarily taken during poll dispatch.
    pub(crate) fn browser_session_directory_for(
        &self,
        owner: Option<&ServerKey>,
        sid: &str,
        fallback_dir: Option<&str>,
    ) -> String {
        let inferred = if owner.is_none() {
            crate::servers::runtime::session_server_key(self, sid)
                .or_else(|| crate::surfaces::browser::rpc::server_for_session(self, sid))
        } else {
            None
        };
        let resolved_owner = owner.or(inferred.as_ref());
        let active = crate::servers::runtime::active(self);
        let fallback = fallback_dir.filter(|d| !d.is_empty());
        let tab_dir = |key: &ServerKey| {
            self.tabs
                .iter()
                .find(|t| !t.is_draft() && t.server == *key && t.id == sid && !t.directory.is_empty())
                .map(|t| t.directory.clone())
        };
        if let Some(key) = resolved_owner
            && key != active
        {
            return crate::servers::runtime::with_parked_session_data(self, key, |sessions, _| {
                sessions
                    .iter()
                    .find(|info| info.id == sid && !info.directory.is_empty())
                    .map(|info| info.directory.clone())
            })
            .flatten()
            .or_else(|| self.browser_rpc_session_directory(key, sid))
            .or_else(|| fallback.map(str::to_owned))
            .or_else(|| tab_dir(key))
            .unwrap_or_default();
        }
        self.session_untracked(sid)
            .map(|info| info.directory.as_str())
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
            .or_else(|| self.browser_rpc_session_directory(active, sid))
            .or_else(|| fallback.map(str::to_owned))
            .or_else(|| tab_dir(active))
            .unwrap_or_else(|| {
                if owner.is_none() && (!self.live() || self.active_session_id() == Some(sid)) {
                    self.draft_dir().to_owned()
                } else {
                    String::new()
                }
            })
    }

    /// Whether session `sid` can open its workspace files in the pane (`policy.ts:398`).
    pub(crate) fn browser_offers_workspace(&self, sid: Option<&str>) -> bool {
        self.browser_offers_workspace_for(None, sid, None)
    }

    pub(crate) fn browser_offers_workspace_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
    ) -> bool {
        !self.browser_file_roots_for(owner, sid, fallback_dir).is_empty()
            || sid.is_some_and(|id| {
                !self.session_server_is_local_for(owner, Some(id))
                    && browser_pane::policy::is_safe_workspace_root(
                        &self.browser_session_directory_for(owner, id, fallback_dir),
                        None,
                    )
            })
    }

    /// Classifies `url` for session `sid` into either a normal web navigation, a refusal code,
    /// or an isolated preview grant specification (`Local`, `Remote`, or `Artifact`).
    /// When `agent` is `true`, hidden/dotfile entry HTML documents are strictly refused.
    pub fn resolve_preview_target(&self, sid: Option<&str>, url: &str, agent: bool) -> PreviewTarget {
        self.resolve_preview_target_for(None, sid, None, url, agent)
    }

    pub(crate) fn resolve_preview_target_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
        url: &str,
        agent: bool,
    ) -> PreviewTarget {
        let trimmed = url.trim();
        let workspace_refusal = if self.browser_offers_workspace_for(owner, sid, fallback_dir) {
            "browser.address.workspace"
        } else {
            "browser.address.web"
        };
        let allow_hidden_entry = !agent;

        if is_preview_scheme(trimmed) {
            return PreviewTarget::Refused(workspace_refusal);
        }
        if is_artifact_scheme(trimmed) {
            return self.resolve_artifact_target(trimmed);
        }
        if let Some((_, srv)) = self.preview_server_for_owner(owner, sid)
            && let Some(addr) = artifact_link(trimmed, &srv.base)
        {
            return self.resolve_artifact_target(&addr);
        }
        if is_workspace_scheme(trimmed) {
            let Some(sid) = sid else {
                return PreviewTarget::Refused("browser.address.web");
            };
            let prefix = workspace_prefix(sid);
            let dir = self.browser_session_directory_for(owner, sid, fallback_dir);
            let Some(rel) = parse_prefixed_path(trimmed, &prefix, root_is_windows(&dir)) else {
                return PreviewTarget::Refused("browser.address.workspace");
            };
            let suffix = trimmed.find(['?', '#']).map(|i| &trimmed[i..]).unwrap_or("");
            return self.resolve_remote_workspace_target(owner, sid, fallback_dir, &rel, suffix, allow_hidden_entry);
        }
        if browser_pane::policy::is_file_scheme(trimmed) {
            let roots = self.browser_file_roots_for(owner, sid, fallback_dir);
            if !browser_pane::policy::file_url_within(trimmed, &roots) {
                if let Some(target) = browser_pane::policy::local_file_path(trimmed)
                    && let Some(broad) = self.broad_workspace_refusal_for_path(owner, sid, fallback_dir, &target)
                {
                    return PreviewTarget::Refused(broad.code());
                }
                return PreviewTarget::Refused(workspace_refusal);
            }
            let Some(target) = browser_pane::policy::local_file_path(trimmed) else {
                return PreviewTarget::Refused(workspace_refusal);
            };
            let Some((root, rel)) = roots.iter().find_map(|r| relative_to_root(&target, r).map(|rel| (r.clone(), rel))) else {
                return PreviewTarget::Refused(workspace_refusal);
            };
            if !preview_allowed(&root, &rel, &rel, allow_hidden_entry, self.home_dir_opt()) {
                return PreviewTarget::Refused("browser.address.workspace");
            }
            let suffix = trimmed.find(['?', '#']).map(|i| &trimmed[i..]).unwrap_or("");
            let display_url = local_display_url(&root, &rel, suffix);
            return PreviewTarget::Preview {
                display_url,
                spec: PreviewSpec::Local { root, document: rel },
            };
        }
        PreviewTarget::NotPreview
    }

    fn resolve_artifact_target(&self, address: &str) -> PreviewTarget {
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

    pub(crate) fn resolve_workspace_file_target(
        &self,
        sid: &str,
        rel_path: &str,
        agent: bool,
    ) -> PreviewTarget {
        self.resolve_workspace_file_target_with_suffix(None, sid, None, rel_path, "", agent)
    }

    pub(crate) fn resolve_workspace_file_target_with_suffix(
        &self,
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
        if self.session_server_is_local_for(owner, Some(sid)) {
            let roots = self.browser_file_roots_for(owner, Some(sid), fallback_dir);
            let Some(root) = roots.first().cloned() else {
                let code = self.broad_workspace_refusal_for(owner, Some(sid), fallback_dir).map_or("browser.address.web", browser_pane::policy::Refusal::code);
                return PreviewTarget::Refused(code);
            };
            if !preview_path_valid(rel, cfg!(windows))
                || !preview_allowed(&root, rel, rel, allow_hidden_entry, self.home_dir_opt())
            {
                return PreviewTarget::Refused("browser.address.workspace");
            }
            let display_url = local_display_url(&root, rel, suffix);
            return PreviewTarget::Preview {
                display_url,
                spec: PreviewSpec::Local { root, document: rel.to_owned() },
            };
        }
        self.resolve_remote_workspace_target(owner, sid, fallback_dir, rel, suffix, allow_hidden_entry)
    }

    fn resolve_remote_workspace_target(
        &self,
        owner: Option<&ServerKey>,
        sid: &str,
        fallback_dir: Option<&str>,
        rel: &str,
        suffix: &str,
        allow_hidden_entry: bool,
    ) -> PreviewTarget {
        if let Some(broad) = self.broad_workspace_refusal_for(owner, Some(sid), fallback_dir) {
            return PreviewTarget::Refused(broad.code());
        }
        let dir = self.browser_session_directory_for(owner, sid, fallback_dir);
        let is_win = root_is_windows(&dir);
        if dir.is_empty()
            || !preview_path_valid(rel, is_win)
            || !preview_allowed(&dir, rel, rel, allow_hidden_entry, None)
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

    /// Clicked reports use the same server and parent/name split as Files
    /// (features/files/src/data.rs), even on the local sidecar. Never add their parent
    /// to the browser's roots or let a pasted URL or a tool request mint this grant.
    pub(crate) fn outside_html_preview(&self, sid: &str, path: &str) -> Option<(String, PreviewSpec)> {
        let root = opencode_kit::path::parent(path);
        let document = opencode_kit::path::basename(path);
        let windows = root_is_windows(root);
        if !self.opens_as_page(path)
            || !opencode_kit::path::is_absolute(path)
            || browser_pane::policy::is_unc_or_device_path_for(path, windows)
            || !preview_path_valid(document, windows)
            || !preview_allowed(root, document, document, true, None)
            || (!self.use_mock_browser() && self.preview_server_for(Some(sid)).is_none())
        {
            return None;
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
        Some((display_url, spec))
    }

    /// Opens a workspace HTML/file preview tab (local or remote) in its own isolated context.
    /// Never falls back to `file://` on older engines lacking `Ready.preview`.
    pub fn open_workspace_preview_tab(
        &mut self,
        sid: &str,
        rel_path: &str,
        target_pane: Option<SessionPane>,
        steal_focus: bool,
    ) -> u64 {
        if !self.browser_preview_supported() {
            return self.open_refused_browser_tab(
                Some(sid),
                "browser.preview.unsupported",
                target_pane,
                steal_focus,
            );
        }
        match self.resolve_workspace_file_target(sid, rel_path, false) {
            PreviewTarget::Preview { display_url, spec } => {
                self.open_resolved_preview_tab(Some(sid), &display_url, spec, target_pane, steal_focus, None)
            }
            PreviewTarget::Refused(code) => {
                self.open_refused_browser_tab(Some(sid), code, target_pane, steal_focus)
            }
            PreviewTarget::NotPreview => {
                self.open_refused_browser_tab(Some(sid), "browser.address.workspace", target_pane, steal_focus)
            }
        }
    }

    /// Opens an artifact preview tab if `href` names an artifact on the owning session's server or `artifact://`.
    pub fn try_open_artifact_link(&mut self, sid: &str, href: &str) -> bool {
        if !self.browser_plugin_ready() {
            return false;
        }
        if let PreviewTarget::Preview { display_url, spec: spec @ PreviewSpec::Artifact { .. } } =
            self.resolve_preview_target(Some(sid), href, false)
        {
            self.open_resolved_preview_tab(Some(sid), &display_url, spec, None, true, None);
            return true;
        }
        false
    }

    pub(crate) fn insert_mock_blank_tab(&mut self, url: &str, title: &str) -> u64 {
        let id = self.workspace_panes.browser.host.insert_mock_tab(url, title, EngineStatus::Ready);
        self.workspace_panes.browser.host.set_mock_history(id, false, false);
        id
    }

    pub(crate) fn finish_opened_browser_tab_for(
        &mut self, owner: Option<&ServerKey>, sid: Option<&str>, id: u64, target_pane: Option<SessionPane>,
        steal_focus: bool, driver: Option<browser_pane::TabDriver>,
    ) -> u64 {
        let is_agent = matches!(driver, Some(browser_pane::TabDriver::Agent));
        if let Some(d) = driver {
            self.workspace_panes.browser.host.set_tab_driver(id, d);
        }
        self.attach_browser_tab_to_session_for(owner, sid, id, target_pane, steal_focus);
        if is_agent {
            self.mark_browser_tab_unseen(id);
        }
        id
    }

    pub(crate) fn open_refused_with_driver_for(
        &mut self, owner: Option<&ServerKey>, sid: Option<&str>, code: &str, target_pane: Option<SessionPane>,
        steal_focus: bool, driver: Option<browser_pane::TabDriver>,
    ) -> u64 {
        let id = self.open_refused_browser_tab_for(owner, sid, code, target_pane, steal_focus);
        if let Some(d) = driver {
            self.workspace_panes.browser.host.set_tab_driver(id, d);
        }
        id
    }

    pub(crate) fn open_resolved_preview_tab(
        &mut self, sid: Option<&str>, display_url: &str, spec: PreviewSpec,
        target_pane: Option<SessionPane>, steal_focus: bool, driver: Option<browser_pane::TabDriver>,
    ) -> u64 {
        self.open_resolved_preview_tab_for(None, sid, display_url, spec, target_pane, steal_focus, driver)
    }

    pub(crate) fn open_resolved_preview_tab_for(
        &mut self, owner: Option<&ServerKey>, sid: Option<&str>, display_url: &str, spec: PreviewSpec,
        target_pane: Option<SessionPane>, steal_focus: bool, driver: Option<browser_pane::TabDriver>,
    ) -> u64 {
        if !self.browser_preview_supported() {
            return self.open_refused_with_driver_for(owner, sid, "browser.preview.unsupported", target_pane, steal_focus, driver);
        }
        let id = if self.use_mock_browser() {
            let tag = spec.tag();
            let title = preview_title(display_url);
            let id = self.insert_mock_blank_tab(display_url, &title);
            self.workspace_panes.browser.host.set_mock_preview(id, tag, spec);
            id
        } else {
            self.workspace_panes.browser.host.open_preview_tab(display_url, spec, driver.is_some())
        };
        self.bind_preview_tab_for(id, owner, sid);
        self.finish_opened_browser_tab_for(owner, sid, id, target_pane, steal_focus, driver)
    }

    #[allow(dead_code)]
    pub(crate) fn reopen_resolved_preview_tab(&mut self, id: u64, sid: Option<&str>, display_url: &str, spec: PreviewSpec) {
        self.reopen_resolved_preview_tab_for(id, None, sid, display_url, spec);
    }

    pub(crate) fn reopen_resolved_preview_tab_for(
        &mut self, id: u64, owner: Option<&ServerKey>, sid: Option<&str>, display_url: &str, spec: PreviewSpec,
    ) {
        if !self.browser_preview_supported() {
            self.revoke_preview_binding(id);
            self.workspace_panes.browser.host.set_mock_refusal(id, "browser.preview.unsupported");
            return;
        }
        self.revoke_preview_binding(id);
        if self.use_mock_browser() {
            let tag = spec.tag();
            let title = preview_title(display_url);
            self.workspace_panes.browser.host.set_mock_page(id, display_url, &title);
            self.workspace_panes.browser.host.set_mock_preview(id, tag, spec);
        } else {
            self.workspace_panes.browser.host.reopen_tab_as_preview(id, display_url, spec);
        }
        self.bind_preview_tab_for(id, owner, sid);
    }

    /// Opens a locally refused tab WITHOUT sending any `HostMsg::OpenTab` to the engine.
    pub(crate) fn open_refused_browser_tab(
        &mut self, sid: Option<&str>, code: &str, target_pane: Option<SessionPane>, steal_focus: bool,
    ) -> u64 {
        self.open_refused_browser_tab_for(None, sid, code, target_pane, steal_focus)
    }

    pub(crate) fn open_refused_browser_tab_for(
        &mut self, owner: Option<&ServerKey>, sid: Option<&str>, code: &str, target_pane: Option<SessionPane>, steal_focus: bool,
    ) -> u64 {
        let id = if self.use_mock_browser() {
            let id = self.insert_mock_blank_tab("about:blank", "");
            self.workspace_panes.browser.host.set_mock_refusal(id, code);
            id
        } else {
            let ctx = self.browser_context_for_session_for(owner, sid);
            self.workspace_panes.browser.host.open_refused_tab(code, ctx)
        };
        self.attach_browser_tab_to_session_for(owner, sid, id, target_pane, steal_focus);
        id
    }

    pub(crate) fn attach_browser_tab_to_session_for(
        &mut self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        id: u64,
        target_pane: Option<SessionPane>,
        steal_focus: bool,
    ) {
        if let Some(sid) = sid {
            let srv = owner
                .cloned()
                .unwrap_or_else(|| self.browser_server_for_session(Some(sid)));
            self.workspace_panes.browser.tabs_entry(&srv, sid).push(id);
            let key = panel_key(PLUGIN, &id.to_string());
            if srv != *crate::servers::runtime::active(self) {
                self.append_off_checkout_side_tab(&srv, sid, &key);
            } else if steal_focus {
                self.open_side_tab_for_session(sid, &key, target_pane, false, false);
            } else {
                self.keeping_keyboard(|s| {
                    s.open_side_tab_for_session(sid, &key, target_pane, false, false)
                });
            }
        }
    }

    /// Normalizes a URL for agent tools (`Browser:NormalizeUrl`), allowing local workspace `file://`,
    /// same-session `workspace://<sid>/...`, and `artifact://<id>/...` when supported and non-hidden.
    pub fn normalize_browser_url_for_session(
        &self,
        sid: Option<&str>,
        raw: &str,
        agent: bool,
    ) -> Result<String, String> {
        self.normalize_browser_url_for_session_for(None, sid, None, raw, agent)
    }

    pub(crate) fn normalize_browser_url_for_session_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
        raw: &str,
        agent: bool,
    ) -> Result<String, String> {
        let candidate = browser_pane::with_scheme(raw);
        let live_no_preview = self.workspace_panes.browser.host.engine_caps_known()
            && !self.workspace_panes.browser.host.engine_preview();
        match self.resolve_preview_target_for(owner, sid, fallback_dir, &candidate, agent) {
            PreviewTarget::Preview { display_url, .. } => {
                if live_no_preview {
                    Err("Previews require an updated browser engine.".to_owned())
                } else {
                    Ok(display_url)
                }
            }
            PreviewTarget::Refused(code) => {
                let has_roots = !self.browser_file_roots_for(owner, sid, fallback_dir).is_empty();
                let why = match code {
                    "browser.address.credentials" => browser_pane::policy::Refusal::Credentials,
                    "browser.address.home" => browser_pane::policy::Refusal::HomeWorkspace,
                    "browser.address.broad_workspace" => browser_pane::policy::Refusal::BroadWorkspace,
                    "browser.address.workspace" => browser_pane::policy::Refusal::Workspace,
                    _ => browser_pane::policy::Refusal::Web,
                };
                Err(why.agent_message(has_roots).to_owned())
            }
            PreviewTarget::NotPreview => browser_pane::normalize_url(&candidate, &[]),
        }
    }
}

fn preview_title(display_url: &str) -> String {
    let base = display_url.split(['?', '#']).next().unwrap_or(display_url);
    base.rsplit('/')
        .find(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| display_url.to_owned())
}
