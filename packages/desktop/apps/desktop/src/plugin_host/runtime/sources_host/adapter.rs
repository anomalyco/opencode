//! Desktop-only host adapter implementing [`PluginSourcesHost`] for [`App`], supplying
//! [`PluginSourcesEnv`] callbacks, and owning the [`SIDECAR_GUI_SYNC`] kernel slot.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use opencode_kit::path::{same_directory_key, trim};
use opencode_kit::servers::ServerKey;
use opencode_kit::servers::link::Link;
use opencode_plugin_runtime::sources::Found;
use rune::{Tracked, Tx, Waker};
use serde_json::Value;

use super::super::boot;
use super::super::lifecycle::{self, reap, sync};
use super::super::{app_half, poll_state, sources};
use super::{
    PackageReplaceState, PackageUpdateKind, PluginSourcesEnv, PluginSourcesHost, ResolvedServer,
    TrustPrompt, TrustSaveCallback, WindowSidecarSync,
};
use crate::plugin_host::{Life, LifeEvent, Origin, PluginHost, Tier, Trust, console};
use crate::{App, Route};

/// Registered in `PluginHostFeature::register`.
pub(crate) static SIDECAR_GUI_SYNC: opencode_kernel::Slot<WindowSidecarSync> =
    opencode_kernel::Slot::new();

#[inline]
fn plugins_untracked(app: &App) -> &PluginHost {
    &**Tracked::untracked(&app.plugins)
}

fn is_absolute_any_os(d: &str) -> bool {
    let b = d.as_bytes();
    d.starts_with('/')
        || d.starts_with("\\\\")
        || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
}

fn sidecar_stamp_now() -> u64 {
    let base = crate::servers::runtime::sidecar_stamp();
    #[cfg(not(target_arch = "wasm32"))]
    if crate::servers::sidecar::managed() {
        let published = crate::servers::sidecar::published_version();
        return base.rotate_left(32) ^ published.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    base
}

fn endpoint_stamp(base: u64, url: &str, auth: Option<&str>) -> u64 {
    let mut h = DefaultHasher::new();
    base.hash(&mut h);
    url.hash(&mut h);
    auth.hash(&mut h);
    h.finish()
}

fn resolve_server(key: &ServerKey) -> Option<ResolvedServer> {
    let is_local = crate::servers::runtime::is_local_sidecar(key);
    if key.is_sidecar() {
        if crate::servers::runtime::signed_out(key) {
            return None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let srv = if crate::servers::sidecar::managed() { crate::servers::sidecar::current() } else { crate::servers::runtime::own_server() };
        #[cfg(target_arch = "wasm32")]
        let srv = crate::servers::runtime::own_server();
        if let Some(server) = srv {
            let stamp = endpoint_stamp(sidecar_stamp_now(), &server.base, server.auth_header());
            return Some(ResolvedServer { label: crate::servers::runtime::label(key), is_local_sidecar: is_local && server.is_local() && !cfg!(target_arch = "wasm32"), server, stamp });
        }
    }
    let listed = crate::servers::runtime::listed().into_iter().find(|l| !l.signed_out && crate::servers::runtime::same_peer_key(&l.key, key))?;
    let stamp = endpoint_stamp(u64::from(listed.attempt.0), &listed.server.base, listed.server.auth_header());
    let label = if listed.name.is_empty() { crate::servers::runtime::label(key) } else { listed.name };
    Some(ResolvedServer { label, is_local_sidecar: is_local && listed.server.is_local() && !cfg!(target_arch = "wasm32"), server: listed.server, stamp })
}

fn listed_server_keys() -> BTreeSet<ServerKey> {
    crate::servers::runtime::listed().into_iter().map(|l| l.key).collect()
}

#[inline]
pub(super) fn sources_env() -> PluginSourcesEnv {
    PluginSourcesEnv {
        console_push: console::push,
        #[cfg(not(target_arch = "wasm32"))]
        flag: crate::flag,
        #[cfg(target_arch = "wasm32")]
        flag: |_| false,
        #[cfg(not(target_arch = "wasm32"))]
        arg: crate::arg,
        #[cfg(not(target_arch = "wasm32"))]
        config_dir: crate::dirs::config,
        #[cfg(not(target_arch = "wasm32"))]
        data_dir: crate::dirs::data,
        #[cfg(not(target_arch = "wasm32"))]
        home_dir: crate::dirs::home,
        #[cfg(target_arch = "wasm32")]
        home_dir: String::new,
        #[cfg(not(target_arch = "wasm32"))]
        browser_engine_configured: browser_pane::BrowserHost::engine_configured,
        is_builtin_id: |id| sources::builtin_ids().any(|b| b == id),
        wake_all_windows: crate::windows::wake_all_windows,
        invalidate_local_options: crate::plugin_host::services::app_meta::invalidate_local_options,
        sidecar_stamp: sidecar_stamp_now,
        is_local_sidecar: crate::servers::runtime::is_local_sidecar,
        #[cfg(not(target_arch = "wasm32"))]
        is_managed_sidecar: crate::servers::sidecar::managed,
        #[cfg(target_arch = "wasm32")]
        is_managed_sidecar: || false,
        resolve_server,
        listed_server_keys,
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
        let key = self.plugins.record_key(id).into_owned();
        self.plugins.disabled.remove(&key);
        self.plugins.trusted.insert(key, hash);
        boot::save_record(
            self,
            id,
            Some(Box::new(move |app: &mut App, tx: &mut Tx, result| {
                on_saved(app, tx, result);
            })),
        );
    }

    fn forget_trust(&mut self, id: &str) {
        let key = self.plugins.record_key(id).into_owned();
        self.plugins.trusted.remove(&key);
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

    fn is_live(&self) -> bool {
        self.live()
    }

    fn window_ready_for_packages(&self) -> bool {
        let plugins = plugins_untracked(self);
        plugins.boot.folders_read()
            && !plugins.boot.has_higher_priority_later()
            && plugins.records_known
    }

    fn active_server_key(&self) -> ServerKey {
        self.checkout.active_untracked().clone()
    }

    fn remote_gui_plugins_enabled(&self, key: &ServerKey) -> bool {
        crate::session::meta::flags::server_flag_untracked(self, key, "remote_gui_plugins")
    }

    fn project_scope_version(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.checkout.active_untracked().hash(&mut h);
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
        Tracked::id(&self.services.session_states).hash(&mut h);
        Tracked::version(&self.services.session_states).hash(&mut h);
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

    fn server_project_dirs(&self, target: &ServerKey, home_dir: &str) -> Vec<String> {
        let home_trimmed = trim(home_dir.trim());
        let home_key = (!home_trimmed.is_empty()).then(|| same_directory_key(home_trimmed));
        let mut dirs: Vec<(String, String)> = Vec::new();
        let mut push_dir = |raw: &str| {
            let d = trim(raw.trim());
            if d.is_empty() || !is_absolute_any_os(d) {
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
        let same = |k: &ServerKey| crate::servers::runtime::same_peer_key(k, target);
        let active = self.checkout.active_untracked();
        let tabs = Tracked::untracked(&self.tabs);
        // Query only the routed session/draft and actively busy local-sidecar tabs (matching
        // `rune_mcp::sync`), never every `usedProjectIDs` entry or idle background tab, because
        // `GET /api/plugin?location[directory]=...` runs under `LocationMiddleware` and boots cold
        // server locations (and their configured stdio MCP servers).
        match Tracked::untracked(&self.route) {
            Route::Session { server, id } if same(server) => {
                let dir = same(active)
                    .then(|| {
                        self.session_untracked(id)
                            .map(|s| s.directory.as_str())
                            .filter(|d| !d.is_empty())
                    })
                    .flatten()
                    .or_else(|| {
                        tabs.iter()
                            .find(|t| !t.is_draft() && same(&t.server) && t.id == *id)
                            .map(|t| t.directory.as_str())
                            .filter(|d| !d.is_empty())
                    });
                if let Some(d) = dir {
                    push_dir(d);
                }
            }
            Route::Draft(id) => match tabs.iter().find(|t| t.is_draft() && t.id == *id) {
                Some(t) if same(&t.server) => push_dir(t.directory.as_str()),
                Some(_) => {}
                None if same(active) => {
                    push_dir(Tracked::untracked(&self.default_dir).as_str());
                }
                None => {}
            },
            Route::Session { .. } | Route::Home | Route::Automations => {}
        }
        if tabs.iter().any(|t| !t.is_draft() && same(&t.server)) {
            let busy_live = same(active)
                && Tracked::untracked(&self.services.server_links).state(active.as_str())
                    == Link::Online
                && Tracked::untracked(&self.stops).active_sync.synced();
            let busy_roots = busy_live.then(|| self.busy_roots_untracked());
            for t in tabs {
                if t.is_draft() || !same(&t.server) {
                    continue;
                }
                if same(active) {
                    if busy_roots
                        .as_ref()
                        .is_some_and(|roots| roots.contains(t.id.as_str()))
                    {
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

    fn try_sidecar_sync_untracked(&self) -> Option<&WindowSidecarSync> {
        self.kernel.slots.try_untracked(&SIDECAR_GUI_SYNC)
    }

    fn sidecar_sync_untracked(&self) -> &WindowSidecarSync {
        self.kernel.slots.untracked(&SIDECAR_GUI_SYNC)
    }

    fn waker(&self) -> Option<Waker> {
        self.plugins.waker.clone()
    }

    fn wake_untracked(&self) {
        if let Some(w) = &plugins_untracked(self).waker {
            w();
        }
    }

    fn mark_poll_dirty(&self) {
        poll_state::mark_dirty(self);
    }

    fn touch_plugins(&self) {
        Tracked::touch(&self.plugins);
    }

    fn app_half_is_package(&self, id: &str) -> bool {
        app_half::find(id).is_some_and(|a| a.half.tier == Tier::Package)
    }

    fn stop_package_app_half(&self, id: &str) {
        if self.app_half_is_package(id) {
            app_half::stop(id);
            crate::plugin_host::bridge::server_sources::forget(id);
        }
    }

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

    fn remove_package_plugin(&mut self, id: &str) -> bool {
        reap::remove_package_plugin(self, id)
    }

    fn broadcast_package_teardown(
        &self,
        id: &str,
        forget_server_sources: bool,
        had_package_window: bool,
    ) {
        sync::broadcast_package_teardown(self, id, forget_server_sources, had_package_window);
    }

    fn has_pending_package_teardown(&self, id: &str) -> bool {
        sync::has_pending_package_teardown(id)
    }

    fn visit_package_ids(&self, f: &mut dyn FnMut(&str)) {
        for p in &self.plugins.list {
            if p.tier == Tier::Package {
                f(&p.manifest.id);
            }
        }
    }

    fn find_plugin_tier(&self, id: &str) -> Option<(usize, Tier)> {
        let idx = self.plugins.find(id)?;
        Some((idx, self.plugins.list[idx].tier))
    }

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
        } else if p.running() && p.trust.allows() && p.half.server.is_none() && !cfg!(target_arch = "wasm32") {
            PackageUpdateKind::HotReloadSameDigest
        } else {
            PackageUpdateKind::Swap
        }
    }

    fn update_package_meta(&self, index: usize, provenance: String, options: Arc<Value>) {
        let p = &self.plugins.list[index];
        *p.half.provenance.borrow_mut() = Some(provenance);
        *p.half.options.borrow_mut() = options;
    }

    fn reload_package_same_digest(&mut self, index: usize, expected_hash: String, target_ver: u64) {
        #[cfg(not(target_arch = "wasm32"))]
        lifecycle::reload_package_same_digest(self, index, expected_hash, target_ver);
        #[cfg(target_arch = "wasm32")]
        let _ = (index, expected_hash, target_ver);
    }

    fn adopt_package(&mut self, found: Found) {
        boot::adopt_one(self, found, None, None);
    }
}
