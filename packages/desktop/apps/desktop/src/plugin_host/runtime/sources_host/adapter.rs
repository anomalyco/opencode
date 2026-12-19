//! Desktop-only host adapter implementing [`PluginSourcesHost`] for [`App`], supplying
//! [`PluginSourcesEnv`] callbacks, and owning the [`SIDECAR_GUI_SYNC`] kernel slot.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::model::Pending;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::path::{same_directory_key, trim};
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::servers::link::Link;
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::sources::Found;
use rune::Tx;
#[cfg(not(target_arch = "wasm32"))]
use rune::{Tracked, Waker};
#[cfg(not(target_arch = "wasm32"))]
use rustc_hash::FxHashSet;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::Value;

use super::super::boot;
#[cfg(not(target_arch = "wasm32"))]
use super::super::lifecycle::reap;
use super::super::lifecycle::{self, sync};
#[cfg(not(target_arch = "wasm32"))]
use super::super::{app_half, poll_state, sources};
#[cfg(not(target_arch = "wasm32"))]
use super::{PackageReplaceState, PackageUpdateKind};
use super::{
    PluginSourcesEnv, PluginSourcesHost, TrustPrompt, TrustSaveCallback, WindowSidecarSync,
};
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::Route;
use crate::plugin_host::{Life, LifeEvent, Origin, Trust, console};
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::{PluginHost, Tier};

/// Registered in `PluginHostFeature::register`.
pub(crate) static SIDECAR_GUI_SYNC: opencode_kernel::Slot<WindowSidecarSync> =
    opencode_kernel::Slot::new();

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn plugins_untracked(app: &App) -> &PluginHost {
    &**Tracked::untracked(&app.plugins)
}

#[inline]
pub(super) fn sources_env() -> PluginSourcesEnv {
    PluginSourcesEnv {
        console_push: console::push,
        #[cfg(not(target_arch = "wasm32"))]
        flag: crate::flag,
        #[cfg(not(target_arch = "wasm32"))]
        arg: crate::arg,
        #[cfg(not(target_arch = "wasm32"))]
        config_dir: crate::dirs::config,
        #[cfg(not(target_arch = "wasm32"))]
        data_dir: crate::dirs::data,
        #[cfg(not(target_arch = "wasm32"))]
        home_dir: crate::dirs::home,
        #[cfg(not(target_arch = "wasm32"))]
        browser_engine_configured: browser_pane::BrowserHost::engine_configured,
        #[cfg(not(target_arch = "wasm32"))]
        is_builtin_id: |id| sources::builtin_ids().any(|b| b == id),
        #[cfg(not(target_arch = "wasm32"))]
        wake_all_windows: crate::windows::wake_all_windows,
        #[cfg(not(target_arch = "wasm32"))]
        invalidate_local_options: crate::plugin_host::services::app_meta::invalidate_local_options,
        #[cfg(not(target_arch = "wasm32"))]
        sidecar_stamp: crate::servers::runtime::sidecar_stamp,
        #[cfg(not(target_arch = "wasm32"))]
        is_local_sidecar: crate::servers::runtime::is_local_sidecar,
        #[cfg(not(target_arch = "wasm32"))]
        own_server: crate::servers::runtime::own_server,
    }
}

impl PluginSourcesHost for App {
    fn find_plugin(&self, id: &str) -> Option<usize> {
        self.plugins.find(id)
    }

    fn plugin_id(&self, index: usize) -> &str {
        &self.plugins.list[index].manifest.id
    }

    fn effective_zoom(&self) -> f32 {
        App::effective_zoom(self)
    }

    fn pending_trust_prompt(&self) -> Option<TrustPrompt<'_>> {
        let plugin = self.plugins.list.iter().find(|p| {
            matches!(p.life, Life::AwaitingTrust) && matches!(p.trust, Trust::Unknown { .. })
        })?;
        Some(TrustPrompt {
            manifest: &plugin.manifest,
            origin: &plugin.origin,
            tier: plugin.tier,
            provenance: plugin.half.provenance.borrow().clone(),
        })
    }

    fn take_trust(&mut self, index: usize) -> Trust {
        std::mem::replace(&mut self.plugins.list[index].trust, Trust::NotNeeded)
    }

    fn set_trust(&mut self, index: usize, trust: Trust) {
        self.plugins.list[index].trust = trust;
    }

    fn broadcast_trust_deferred(&self, index: usize, id: &str, hash: String) {
        let plugin = &self.plugins.list[index];
        sync::broadcast_trust_deferred(
            self,
            id,
            Some(hash),
            plugin.tier,
            plugin.origin.dir().map(Path::to_path_buf),
        );
    }

    fn save_trust_grant(&mut self, id: &str, hash: String, on_saved: TrustSaveCallback) {
        self.plugins.disabled.remove(id);
        self.plugins.trusted.insert(id.to_owned(), hash);
        boot::save_record(
            self,
            id,
            Some(Box::new(move |app: &mut App, tx: &mut Tx, result| {
                on_saved(app, tx, result);
            })),
        );
    }

    fn forget_trust(&mut self, id: &str) {
        self.plugins.trusted.remove(id);
    }

    fn broadcast_trust_granted(&self, index: usize, id: &str) -> bool {
        let plugin = &self.plugins.list[index];
        let files = match &plugin.origin {
            Origin::Dir { files, .. } => Some(files.clone()),
            Origin::Embedded { .. } => None,
        };
        match &plugin.trust {
            Trust::Granted { hash } => {
                sync::broadcast_trust_granted(self, id, hash.clone(), true, files)
            }
            Trust::GrantedThisRun { hash } => {
                sync::broadcast_trust_granted(self, id, hash.clone(), false, files)
            }
            _ => true,
        }
    }

    fn drive_load(&mut self, index: usize) {
        lifecycle::drive(self, index, LifeEvent::Load);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_live(&self) -> bool {
        self.live()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn window_ready_for_packages(&self) -> bool {
        let plugins = plugins_untracked(self);
        plugins.boot.folders_read()
            && !plugins.boot.has_higher_priority_later()
            && plugins.records_known
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn project_scope_version(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.checkout.active_untracked().is_sidecar().hash(&mut h);
        Tracked::id(&self.source).hash(&mut h);
        Tracked::version(&self.source).hash(&mut h);
        Tracked::id(&self.route).hash(&mut h);
        Tracked::version(&self.route).hash(&mut h);
        Tracked::id(&self.default_dir).hash(&mut h);
        Tracked::version(&self.default_dir).hash(&mut h);
        Tracked::id(&self.tabs).hash(&mut h);
        Tracked::version(&self.tabs).hash(&mut h);
        self.checkout.version().hash(&mut h);
        crate::session_cost::sessions_lineage_version(self).hash(&mut h);
        Tracked::id(&self.running).hash(&mut h);
        Tracked::version(&self.running).hash(&mut h);
        Tracked::id(&self.inboxes).hash(&mut h);
        Tracked::version(&self.inboxes).hash(&mut h);
        Tracked::id(&self.pending).hash(&mut h);
        Tracked::version(&self.pending).hash(&mut h);
        Tracked::id(&self.stops).hash(&mut h);
        Tracked::version(&self.stops).hash(&mut h);
        Tracked::id(&self.services.server_links).hash(&mut h);
        Tracked::version(&self.services.server_links).hash(&mut h);
        h.finish()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn local_project_dirs(&self, home_dir: &str) -> Vec<String> {
        let home_trimmed = trim(home_dir.trim());
        let home_key = (!home_trimmed.is_empty()).then(|| same_directory_key(home_trimmed));
        let mut dirs: Vec<(String, String)> = Vec::new();
        let mut push_dir = |raw: &str| {
            let d = trim(raw.trim());
            if d.is_empty() || !Path::new(d).is_absolute() {
                return;
            }
            let key = same_directory_key(d);
            if home_key.as_deref() == Some(key.as_str()) {
                return;
            }
            if !dirs.iter().any(|(seen, _)| *seen == key) {
                dirs.push((key, d.to_owned()));
            }
        };
        let active = self.checkout.active_untracked();
        let tabs = Tracked::untracked(&self.tabs);
        // Query only the routed session/draft and actively busy local-sidecar tabs (matching
        // `rune_mcp::sync`), never every `usedProjectIDs` entry or idle background tab, because
        // `GET /api/plugin?location[directory]=...` runs under `LocationMiddleware` and boots cold
        // server locations (and their configured stdio MCP servers).
        match Tracked::untracked(&self.route) {
            Route::Session { server, id } if server.is_sidecar() => {
                let dir = active
                    .is_sidecar()
                    .then(|| {
                        self.session_untracked(id)
                            .map(|s| s.directory.as_str())
                            .filter(|d| !d.is_empty())
                    })
                    .flatten()
                    .or_else(|| {
                        tabs.iter()
                            .find(|t| !t.is_draft() && t.server.is_sidecar() && t.id == *id)
                            .map(|t| t.directory.as_str())
                            .filter(|d| !d.is_empty())
                    });
                if let Some(d) = dir {
                    push_dir(d);
                }
            }
            Route::Draft(id) => match tabs.iter().find(|t| t.is_draft() && t.id == *id) {
                Some(t) if t.server.is_sidecar() => push_dir(t.directory.as_str()),
                Some(_) => {}
                None if active.is_sidecar() => {
                    push_dir(Tracked::untracked(&self.default_dir).as_str());
                }
                None => {}
            },
            Route::Session { .. } | Route::Home | Route::Automations => {}
        }
        if tabs.iter().any(|t| !t.is_draft() && t.server.is_sidecar()) {
            let busy_live = active.is_sidecar()
                && Tracked::untracked(&self.services.server_links).state(active.as_str())
                    == Link::Online
                && Tracked::untracked(&self.stops).active_sync.synced();
            let busy_roots: FxHashSet<&str> = if busy_live {
                let running = Tracked::untracked(&self.running);
                let inboxes = Tracked::untracked(&self.inboxes);
                let pending = Tracked::untracked(&self.pending);
                if running.is_empty() && inboxes.is_empty() && pending.is_empty() {
                    FxHashSet::default()
                } else {
                    let mut roots = FxHashSet::default();
                    for id in running {
                        roots.insert(self.root_of(id));
                    }
                    for (id, inbox) in inboxes {
                        if !inbox.items.is_empty() || inbox.compaction.is_some() {
                            roots.insert(self.root_of(id));
                        }
                    }
                    for p in pending {
                        if matches!(p, Pending::Permission { .. }) {
                            roots.insert(self.root_of(p.session()));
                        }
                    }
                    roots
                }
            } else {
                FxHashSet::default()
            };
            for t in tabs {
                if t.is_draft() || !t.server.is_sidecar() {
                    continue;
                }
                if active.is_sidecar() {
                    if busy_live && busy_roots.contains(t.id.as_str()) {
                        let dir = self
                            .session_untracked(&t.id)
                            .map(|info| info.directory.as_str())
                            .filter(|d| !d.is_empty())
                            .unwrap_or(t.directory.as_str());
                        push_dir(dir);
                    }
                } else if self.checkout.snap_busy(&t.server, &t.id) {
                    push_dir(t.directory.as_str());
                }
            }
        }
        dirs.sort_by(|a, b| a.0.cmp(&b.0));
        dirs.into_iter().map(|(_, d)| d).collect()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn try_sidecar_sync_untracked(&self) -> Option<&WindowSidecarSync> {
        self.kernel.slots.try_untracked(&SIDECAR_GUI_SYNC)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn sidecar_sync_untracked(&self) -> &WindowSidecarSync {
        self.kernel.slots.untracked(&SIDECAR_GUI_SYNC)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn waker(&self) -> Option<Waker> {
        self.plugins.waker.clone()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wake_untracked(&self) {
        if let Some(w) = &plugins_untracked(self).waker {
            w();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn mark_poll_dirty(&self) {
        poll_state::mark_dirty(self);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn touch_plugins(&self) {
        Tracked::touch(&self.plugins);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn app_half_is_package(&self, id: &str) -> bool {
        app_half::find(id).is_some_and(|a| a.half.tier == Tier::Package)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn package_replace_state(&self, id: &str) -> Option<PackageReplaceState> {
        let idx = self.plugins.find(id)?;
        let p = &self.plugins.list[idx];
        if p.tier != Tier::Package {
            return None;
        }
        if matches!(p.life, Life::AwaitingTrust | Life::Disabled)
            && matches!(p.trust, Trust::Unknown { .. } | Trust::Deferred { .. })
        {
            Some(PackageReplaceState::IdleUnapproved)
        } else if p.running() && p.trust.allows() {
            Some(PackageReplaceState::RunningTrusted)
        } else {
            None
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn remove_package_plugin(&mut self, id: &str) -> bool {
        reap::remove_package_plugin(self, id)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn broadcast_package_teardown(
        &self,
        id: &str,
        forget_server_sources: bool,
        had_package_window: bool,
    ) {
        sync::broadcast_package_teardown(self, id, forget_server_sources, had_package_window);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn has_pending_package_teardown(&self, id: &str) -> bool {
        sync::has_pending_package_teardown(id)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn visit_package_ids(&self, f: &mut dyn FnMut(&str)) {
        for p in &self.plugins.list {
            if p.tier == Tier::Package {
                f(&p.manifest.id);
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn find_plugin_tier(&self, id: &str) -> Option<(usize, Tier)> {
        let idx = self.plugins.find(id)?;
        Some((idx, self.plugins.list[idx].tier))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn classify_package_update(
        &self,
        index: usize,
        origin_dir: Option<&Path>,
        expected_hash: &str,
    ) -> PackageUpdateKind {
        let p = &self.plugins.list[index];
        let same_files_and_valid = !matches!(p.life, Life::Refused(_))
            && p.origin.dir() == origin_dir
            && p.origin.content_hash() == expected_hash;
        if !same_files_and_valid {
            return PackageUpdateKind::Swap;
        }
        if matches!(p.life, Life::AwaitingTrust | Life::Disabled)
            && matches!(p.trust, Trust::Unknown { .. } | Trust::Deferred { .. })
        {
            PackageUpdateKind::IdleOptionsOnly
        } else if p.running() && p.trust.allows() {
            PackageUpdateKind::HotReloadSameDigest
        } else {
            PackageUpdateKind::Swap
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn update_package_meta(&self, index: usize, provenance: String, options: Arc<Value>) {
        let p = &self.plugins.list[index];
        *p.half.provenance.borrow_mut() = Some(provenance);
        *p.half.options.borrow_mut() = options;
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn reload_package_same_digest(&mut self, index: usize, expected_hash: String, target_ver: u64) {
        lifecycle::reload_package_same_digest(self, index, expected_hash, target_ver);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn adopt_package(&mut self, found: Found) {
        boot::adopt_one(self, found, None, None);
    }
}
