//! Desktop host adapter implementing [`BrowseHost`] and [`Feature<App>`] for the native `browse`
//! relay integration (silent install, `/in-app` WS bridge, remote `client-mcp` bridge, and
//! pairing banner).

use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

use opencode_kernel::{Feature, KernelBuilder};
use opencode_kit::servers::ServerKey;
use rune::{Tracked, Tx};
use rustc_hash::FxHasher;

use crate::{App, Route, Source};

use super::browse::{BROWSE_BRIDGE, BrowseFolder, BrowseHost, BrowseWindowState};
use super::host::{AgentTabTarget, BrowserRpcHost};

pub struct BrowseBridgeFeature;

impl Feature<App> for BrowseBridgeFeature {
    fn id(&self) -> &'static str {
        "browse-bridge"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&BROWSE_BRIDGE);
        builder.add_setup("browse_bridge.waker", |s, w| {
            super::browse::setup(s, w);
        });
        builder
            .schedule(crate::tick::stage::REACT_PANELS, "browse_bridge.poll", |s, _, tx| {
                super::browse::poll(s, tx)
            })
            .after_all(&["browser.poll", "browser_rpc.poll"]);
    }
}

fn env_active(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| {
        let Some(text) = value.to_str() else { return true };
        let trimmed = text.trim();
        !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
    })
}

fn process_allows_browse() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| {
        if crate::headless()
            || crate::launch::drive::requested()
            || crate::demo::requested()
            || crate::arg("--fixture").is_some()
            || crate::dirs::rooted()
        {
            return false;
        }
        if std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == "--stage-warm" || arg == "--warm-gpu")
        {
            return false;
        }
        !["CI", "RUNE_HEADLESS", "RUNE_VERIFY", "RUNE_STAGE_WARM", "OPENCODE_STAGE_WARM"]
            .into_iter()
            .any(env_active)
    })
}

impl BrowseHost for App {
    fn browse_untracked(&self) -> &BrowseWindowState {
        self.kernel.slots.untracked(&BROWSE_BRIDGE)
    }

    fn browse_mut(&mut self) -> &mut BrowseWindowState {
        self.kernel.slots.get_mut(&BROWSE_BRIDGE)
    }

    fn browse_enabled(&self) -> bool {
        process_allows_browse()
            && self.fixture_run.stage.is_none()
            && self.live()
            && !self.browser_unsupported()
    }

    fn build_channel(&self) -> &'static str {
        crate::updater::build_channel()
    }

    fn find_session_owner(&self, sid: &str) -> Option<(ServerKey, String, String)> {
        let active = crate::servers::runtime::active(self);
        let route = Tracked::untracked(&self.route);
        let tabs = Tracked::untracked(&self.tabs);

        // Use session tables solely to locate the owning server for subagent root resolution;
        // `is_open` below strictly requires `sid` or its `root` to be open in this window.
        let on_active = matches!(route, Route::Session { server, id } if server == active && id == sid)
            || tabs.iter().any(|t| !t.is_draft() && t.server == *active && t.id == sid)
            || self.session_untracked(sid).is_some();

        let key = if on_active {
            active.clone()
        } else if let Some(k) = crate::servers::runtime::session_server_key(self, sid) {
            k
        } else {
            tabs.iter()
                .find(|t| !t.is_draft() && t.id == sid)
                .map(|t| t.server.clone())?
        };

        let root = if key == *active {
            App::panel_root(self, sid).to_owned()
        } else {
            crate::session_state::tab_root_of(self, &key, sid).into_owned()
        };
        let is_open = matches!(route, Route::Session { server, id } if *server == key && (id == sid || *id == root))
            || tabs.iter().any(|t| !t.is_draft() && t.server == key && (t.id == sid || t.id == root));
        if !is_open {
            return None;
        }
        let dir = self.browser_session_directory_for(Some(&key), sid, None);
        Some((key, root, dir))
    }

    fn browse_sessions_stamp(&self) -> u64 {
        let mut h = FxHasher::default();
        (Tracked::id(&self.route), Tracked::version(&self.route)).hash(&mut h);
        (Tracked::id(&self.tabs), Tracked::version(&self.tabs)).hash(&mut h);
        crate::session_cost::sessions_lineage_version(self).hash(&mut h);
        self.checkout.parked_browser_rpc_stamp().hash(&mut h);
        crate::plugin_host::services::store::store_version("browser", "preferences").hash(&mut h);
        h.finish()
    }

    fn open_sessions_snapshot(&self) -> Vec<(String, String)> {
        use std::collections::BTreeMap;
        use rustc_hash::FxHashMap;

        let active = crate::servers::runtime::active(self);
        // Maps `server -> (open_id_or_root -> canonical_root)`.
        let mut open_roots: BTreeMap<ServerKey, FxHashMap<String, String>> = BTreeMap::new();
        let mut out: BTreeMap<String, String> = BTreeMap::new();

        let mut add_open = |server: &ServerKey, id: &str| {
            let root = if server == active {
                App::panel_root(self, id).to_owned()
            } else {
                crate::session_state::tab_root_of(self, server, id).into_owned()
            };
            if !super::browse::is_valid_session_id(&root) {
                return;
            }
            if super::browse::is_valid_session_id(id) {
                out.insert(id.to_owned(), root.clone());
            }
            out.insert(root.clone(), root.clone());
            let map = open_roots.entry(server.clone()).or_default();
            map.insert(id.to_owned(), root.clone());
            map.insert(root.clone(), root);
        };

        if let Route::Session { server, id } = Tracked::untracked(&self.route) {
            add_open(server, id);
        }
        for t in Tracked::untracked(&self.tabs) {
            if !t.is_draft() {
                add_open(&t.server, &t.id);
            }
        }
        if open_roots.is_empty() {
            return Vec::new();
        }

        // Include known subagent/descendant sessions whose root is open in this window.
        if let Some(active_roots) = open_roots.get(active) {
            for s in Tracked::untracked(&self.sessions) {
                if s.parent.is_some()
                    && super::browse::is_valid_session_id(&s.id)
                    && let Some(root) = active_roots.get(App::panel_root(self, &s.id))
                {
                    out.insert(s.id.to_string(), root.clone());
                }
            }
        }
        for (key, roots) in &open_roots {
            if key == active {
                continue;
            }
            let _ = crate::servers::runtime::with_parked_session_data(self, key, |sessions, _| {
                let mut parents = FxHashMap::default();
                for s in sessions {
                    if let Some(p) = s.parent.as_deref() {
                        parents.insert(s.id.as_str(), p);
                    }
                }
                for s in sessions {
                    if s.parent.is_none() || !super::browse::is_valid_session_id(&s.id) {
                        continue;
                    }
                    let mut cur = s.id.as_str();
                    let mut matched_root: Option<&str> = None;
                    for _ in 0..32 {
                        let Some(&p) = parents.get(cur) else { break };
                        if let Some(root) = roots.get(p) {
                            matched_root = Some(root.as_str());
                            break;
                        }
                        cur = p;
                    }
                    if let Some(root) = matched_root {
                        out.insert(s.id.to_string(), root.to_owned());
                    }
                }
            });
        }

        out.into_iter().collect()
    }

    fn browse_folders_stamp(&self) -> u64 {
        let mut h = FxHasher::default();
        (Tracked::id(&self.source), Tracked::version(&self.source)).hash(&mut h);
        (Tracked::id(&self.route), Tracked::version(&self.route)).hash(&mut h);
        (Tracked::id(&self.tabs), Tracked::version(&self.tabs)).hash(&mut h);
        (Tracked::id(&self.running), Tracked::version(&self.running)).hash(&mut h);
        (Tracked::id(&self.inboxes), Tracked::version(&self.inboxes)).hash(&mut h);
        (Tracked::id(&self.pending), Tracked::version(&self.pending)).hash(&mut h);
        (Tracked::id(&self.launch), Tracked::version(&self.launch)).hash(&mut h);
        self.checkout.parked_browser_rpc_stamp().hash(&mut h);
        h.finish()
    }

    fn open_folders_snapshot(&self) -> Vec<BrowseFolder> {
        if crate::launch::waiting(self) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let active = crate::servers::runtime::active(self);
        let active_live = match Tracked::untracked(&self.source) {
            Source::Live { server, allow_send, .. } if *allow_send => Some(server.clone()),
            _ => None,
        };

        let mut push_folder = |key: &ServerKey, dir: &str| {
            if dir.is_empty() {
                return;
            }
            let srv = if key == active {
                active_live.clone()
            } else {
                crate::servers::runtime::live_server_for_key(self, key)
            };
            let Some(server) = srv else { return };
            let is_local = key.is_sidecar() && server.is_local();
            out.push(BrowseFolder {
                server,
                directory: dir.to_owned(),
                is_local,
            });
        };

        // 1. Active routed session or draft directory (matching `rune_mcp`).
        match Tracked::untracked(&self.route) {
            Route::Session { server, id } => {
                let dir = self.browser_session_directory_for(Some(server), id, None);
                push_folder(server, &dir);
            }
            Route::Draft(_) => {
                let dir = App::draft_dir(self);
                push_folder(active, dir);
            }
            Route::Home | Route::Automations => {}
        }

        // 2. Actively busy open tabs across active and parked servers (matching `rune_mcp`).
        let tabs = Tracked::untracked(&self.tabs);
        if !tabs.is_empty() {
            let busy_roots = self.busy_roots_untracked();
            for t in tabs {
                if t.is_draft() || t.directory.is_empty() {
                    continue;
                }
                let busy = if t.server == *active {
                    busy_roots.contains(t.id.as_str())
                } else {
                    self.checkout.snap_busy(&t.server, &t.id)
                };
                if busy {
                    push_folder(&t.server, &t.directory);
                }
            }
        }
        out
    }

    fn ensure_remote_tunnel(&mut self, server_key: &ServerKey) {
        super::rpc::ensure_remote_tunnel(self, server_key);
    }

    fn grant_remote_navigation(&self, server_key: &ServerKey, sid: Option<&str>, url: &str) {
        super::rpc::grant_remote_navigation_for(self, Some(server_key), sid, url);
    }

    fn open_browse_tab(
        &mut self,
        server: &ServerKey,
        sid: &str,
        target: AgentTabTarget,
        focus: bool,
    ) -> Option<u64> {
        <Self as BrowserRpcHost>::open_agent_tab(self, server, sid, target, focus, !focus, false)
    }

    fn close_browse_tab(&mut self, server: &ServerKey, sid: &str, tab_id: u64, tx: &mut Tx) {
        <Self as BrowserRpcHost>::close_silent_strip_tab(self, server, sid, tab_id, Some(tx));
    }

    fn has_legacy_rpc_sessions(&self) -> bool {
        self.kernel
            .slots
            .try_untracked(&super::rpc::BROWSER_RPC)
            .is_some_and(super::rpc::has_sessions)
    }
}

/// When direct children arrive for a session whose root is open in this window, requests each
/// child's own children once (bounded to depth 8, 32 per batch, 256 total per window) so
/// pre-existing depth >= 2 subagents join `self.sessions` after restart and appear in
/// `sessions.sync` / `find_session_owner`.
pub(crate) fn maybe_fetch_nested_children(
    s: &App,
    parent: &str,
    children: &[opencode_kit::model::SessionInfo],
) {
    const MAX_DESCENDANT_DEPTH: usize = 8;
    const MAX_PER_BATCH: usize = 32;
    if children.is_empty() || !s.live() {
        return;
    }
    let Some(st) = s.kernel.slots.try_untracked(&BROWSE_BRIDGE) else { return };
    let active = crate::servers::runtime::active(s);
    let root = App::panel_root(s, parent);
    let is_open = matches!(
        Tracked::untracked(&s.route),
        Route::Session { server, id } if server == active && (id == parent || id == root)
    ) || Tracked::untracked(&s.tabs)
        .iter()
        .any(|t| !t.is_draft() && t.server == *active && (t.id == parent || t.id == root));
    if !is_open {
        return;
    }
    // Count depth of `parent` from its root (0 for root itself).
    let mut depth = 0usize;
    let mut cur = parent;
    while let Some(info) = s.session_untracked(cur)
        && let Some(p) = info.parent.as_deref()
    {
        depth += 1;
        if depth >= MAX_DESCENDANT_DEPTH {
            return;
        }
        cur = p;
    }
    for child in children.iter().take(MAX_PER_BATCH) {
        if st.mark_children_queried(&child.id) {
            s.list_children(&child.id);
        }
    }
}
