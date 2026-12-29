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
        let on_active = matches!(
            Tracked::untracked(&self.route),
            Route::Session { server, id } if server == active && id == sid
        ) || Tracked::untracked(&self.tabs)
            .iter()
            .any(|t| !t.is_draft() && t.server == *active && t.id == sid)
            || self.session_untracked(sid).is_some();

        let key = if on_active {
            active.clone()
        } else if let Some(k) = crate::servers::runtime::session_server_key(self, sid) {
            k
        } else if let Some(k) = Tracked::untracked(&self.tabs)
            .iter()
            .find(|t| !t.is_draft() && t.id == sid)
            .map(|t| t.server.clone())
        {
            k
        } else {
            return None;
        };

        let root = if key == *active {
            App::panel_root(self, sid).to_owned()
        } else {
            crate::session_state::tab_root_of(self, &key, sid).into_owned()
        };
        let dir = self.browser_session_directory_for(Some(&key), sid, None);
        Some((key, root, dir))
    }

    fn active_session_target(&self) -> Option<(ServerKey, String, String, String)> {
        let (key, sid) = match Tracked::untracked(&self.route) {
            Route::Session { server, id } => (server.clone(), id.clone()),
            _ => return None,
        };
        let active = crate::servers::runtime::active(self);
        let root = if key == *active {
            App::panel_root(self, &sid).to_owned()
        } else {
            crate::session_state::tab_root_of(self, &key, &sid).into_owned()
        };
        let dir = self.browser_session_directory_for(Some(&key), &sid, None);
        Some((key, sid, root, dir))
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
        <Self as BrowserRpcHost>::open_agent_tab(self, server, sid, target, focus, !focus, true)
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
