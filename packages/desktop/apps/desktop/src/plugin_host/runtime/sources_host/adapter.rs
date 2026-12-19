//! Desktop-only host adapter implementing [`PluginSourcesHost`] for [`App`], supplying
//! [`PluginSourcesEnv`] callbacks, and owning the [`SIDECAR_GUI_SYNC`] kernel slot.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::sources::Found;
use rune::Tx;
#[cfg(not(target_arch = "wasm32"))]
use rune::{Tracked, Waker};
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
    fn home_scope_key(&self) -> (usize, u64) {
        let home_ver = self.kernel.slots.version(&crate::projects::HOME_STATE);
        let key_ptr = std::ptr::from_ref(&self.plugins.shared.images).addr();
        (key_ptr, home_ver)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn local_project_dirs_hash(&self) -> u64 {
        let mut h = DefaultHasher::new();
        if let Some(home) = self
            .kernel
            .slots
            .try_untracked(&crate::projects::HOME_STATE)
        {
            for sv in &home.servers {
                if !sv.key.is_sidecar() {
                    continue;
                }
                for proj in &sv.projects {
                    proj.directory.hash(&mut h);
                }
            }
        }
        h.finish()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn local_project_dirs(&self, home_dir: &str) -> Vec<String> {
        let mut dirs = Vec::new();
        if let Some(home) = self
            .kernel
            .slots
            .try_untracked(&crate::projects::HOME_STATE)
        {
            for sv in &home.servers {
                if !sv.key.is_sidecar() {
                    continue;
                }
                for proj in &sv.projects {
                    let d = proj.directory.trim();
                    if !d.is_empty() && d != home_dir && Path::new(d).is_absolute() {
                        dirs.push(d.to_owned());
                    }
                }
            }
        }
        dirs.sort();
        dirs.dedup();
        dirs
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
