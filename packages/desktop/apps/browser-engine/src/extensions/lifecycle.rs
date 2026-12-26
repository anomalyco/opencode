//! Extension startup verification, runtime reload/uninstall, toolbar click, context-menu click,
//! and desktop notification event dispatch.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use serde_json::json;

use super::integrity::{self, StartupExtensions, verify_extension_dir_and_stage};
use super::manifest::{ExtensionManifest, is_extension_scheme, is_private_url};
use super::{ExtEffect, ExtensionHost, LoadedExt, context_menus};

fn prepare_ext_load_path(
    ext_id: &str,
    ext_dir: &Path,
    load_dir: &Path,
    file_access_err: &'static str,
) -> Result<(Option<PathBuf>, String), &'static str> {
    let staged_dir = (load_dir != ext_dir).then(|| load_dir.to_path_buf());
    let fail = |msg: &'static str| {
        if let Some(dir) = &staged_dir {
            integrity::cleanup_staged_dir(dir);
        }
        Err(msg)
    };
    let Some(path_str) = crate::context::canonical_extension_load_path(load_dir) else {
        return fail("Could not resolve extension path.");
    };
    if !crate::context::disallow_extension_file_access(ext_id, &path_str) {
        return fail(file_access_err);
    }
    Ok((staged_dir, path_str))
}

impl ExtensionHost {
    fn loaded_ext_with_perm(&self, ext_id: &str, perm: &str) -> Option<&LoadedExt> {
        self.is_loaded_extension(ext_id)
            .then(|| self.extensions.get(ext_id).filter(|e| e.manifest.has_permission(perm)))
            .flatten()
    }

    /// Delivers the background parallel SHA-256 verification outcome once `cef::initialize()`
    /// finishes: upgrades & uninstalls inert stubs for tampered extensions, and asynchronously
    /// upgrades verified extensions via `Extensions.loadUnpacked` (DNR filter extensions first).
    pub fn on_startup_verified(&mut self, startup: StartupExtensions) -> Vec<ExtEffect> {
        let mut effects = Vec::new();
        for bad_id in startup.rejected_ids {
            self.sw_wake.remove_extension(&bad_id, true);
            self.uninstall_inert_stub(&bad_id);
            effects.push(ExtEffect::IntegrityFailed { ext_id: bad_id });
        }

        // Load DNR filter extensions first so ad-blockers become active ahead of large extensions.
        let mut ordered = startup.verified;
        ordered.sort_by_key(|item| !item.manifest.is_filter_extension());

        for item in ordered {
            let is_filter = item.manifest.is_filter_extension();
            let id = item.id.clone();
            // Fail closed if Chromium refuses to revoke `ALLOW_FILE_ACCESS` before load
            // (hashes the exact single `path_str` passed to `loadUnpacked`; `review-rd274.md` Round-3 §1).
            let Ok((staged_dir, path_str)) = prepare_ext_load_path(&id, &item.dir, &item.load_dir, "") else {
                self.sw_wake.remove_extension(&id, true);
                self.uninstall_inert_stub(&id);
                effects.push(ExtEffect::IntegrityFailed { ext_id: id });
                continue;
            };
            if is_filter {
                self.pending_filter_ids.insert(id.clone());
            }
            self.verified_startup.insert(id.clone(), item.clone());
            self.register_extension(id.clone(), item.dir, staged_dir, item.sha256, item.manifest, false, false);
            let cmd_id = self.send_cdp("Extensions.loadUnpacked", json!({ "path": path_str }), None);
            self.pending_startup_loads.insert(cmd_id, id);
        }

        if self.pending_filter_ids.is_empty() && !self.filters_ready_emitted {
            self.filters_ready_emitted = true;
            effects.push(ExtEffect::FiltersReady);
        }
        effects
    }

    /// Upgrades a `kCommandLine` inert stub dir to `kUnpacked` so `Extensions.uninstall` removes
    /// it cleanly (Chromium rejects `Extensions.uninstall` directly on `kCommandLine` extensions).
    pub(super) fn uninstall_inert_stub(&mut self, bad_id: &str) {
        if let Some(stub_dir) = self.stub_dirs_by_id.get(bad_id).cloned()
            && let Some(path_str) = crate::context::canonical_extension_load_path(&stub_dir)
        {
            let _ = crate::context::disallow_extension_file_access(bad_id, &path_str);
            let cid = self.send_cdp("Extensions.loadUnpacked", json!({ "path": path_str }), None);
            self.pending_stub_cleanup.insert(cid, bad_id.to_owned());
        } else {
            let _ = self.send_cdp("Extensions.uninstall", json!({ "id": bad_id }), None);
        }
    }

    pub fn click_extension(&mut self, ext_id: &str) -> Vec<ExtEffect> {
        if self.is_uninstalling(ext_id) {
            return Vec::new();
        }
        let Some(ext_entry) = self.extensions.get(ext_id) else {
            return Vec::new();
        };
        if !ext_entry.loaded {
            if !self.queued_clicks.iter().any(|id| id == ext_id) {
                self.queued_clicks.push(ext_id.to_owned());
            }
            return Vec::new();
        }
        // As official's `click`: the tab the click is about counts as activated before the popup
        // opens or the extension hears the click.
        self.announce_active_tab_for(ext_id);
        let Some(snap) = self.action_snapshot(ext_id).filter(|s| s.enabled) else {
            return Vec::new();
        };
        if let Some(popup_url) = snap.popup {
            return vec![ExtEffect::OpenPopup { ext_id: ext_id.to_owned(), url: popup_url }];
        }
        let active_tab = self
            .tabs
            .iter()
            .find(|t| t.active)
            .or_else(|| self.tabs.iter().rev().find(|t| !t.agent_driven));
        if let Some(tab) = active_tab.filter(|t| !t.agent_driven).cloned()
            && !is_private_url(&tab.url)
            && let Some(ext) = self.extensions.get(ext_id).cloned()
        {
            // Reveal active tab URL/title on toolbar click ONLY if the extension has `activeTab`
            // (and never reveal another extension's `chrome-extension://` page; `review-rd274.md` §6).
            let reveal_via_active_tab =
                ext.manifest.has_permission("activeTab") && !is_extension_scheme(&tab.url);
            let info = self.tab_json(ext_id, &tab, &ext.manifest, reveal_via_active_tab);
            return self.emit_or_wake_event("action.onClicked", vec![info], ext_id).into_iter().collect();
        }
        Vec::new()
    }

    /// Runtime disable / uninstall with ZERO engine restart.
    pub fn uninstall_extension(&mut self, ext_id: &str) -> Vec<ExtEffect> {
        // Immediately drop any queued clicks, wake events & listener records so a disable-in-flight
        // extension can never be woken or receive a late click while uninstalling.
        self.queued_clicks.retain(|id| id != ext_id);
        self.sw_wake.remove_extension(ext_id, true);
        let Some(ext) = self.extensions.get(ext_id).cloned() else {
            return vec![ExtEffect::uninstall_err(ext_id, "Extension not loaded")];
        };
        if ext.is_unpacked {
            let id = self.send_cdp("Extensions.uninstall", json!({ "id": ext_id }), None);
            self.pending_uninstall_cmd.insert(id, ext_id.to_owned());
        } else {
            let Some((_, load_dir)) =
                verify_extension_dir_and_stage(&ext.dir, ext_id, &ext.sha256, self.stub_root.as_deref())
            else {
                return vec![ExtEffect::uninstall_err(ext_id, "Extension files changed on disk; restart required.")];
            };
            let (staged_dir, path_str) = match prepare_ext_load_path(
                ext_id, &ext.dir, &load_dir, "Could not disable file:// access before uninstall upgrade.",
            ) {
                Ok(v) => v,
                Err(err) => return vec![ExtEffect::uninstall_err(ext_id, err)],
            };
            if let Some(cur) = self.extensions.get_mut(ext_id)
                && let Some(old) = std::mem::replace(&mut cur.staged_dir, staged_dir)
                && !old.as_os_str().is_empty()
            {
                integrity::cleanup_staged_dir(&old);
            }
            let id = self.send_cdp("Extensions.loadUnpacked", json!({ "path": path_str }), None);
            self.pending_uninstall_upgrade.insert(id, ext_id.to_owned());
        }
        Vec::new()
    }

    /// Runtime reload / re-enable of a previously verified startup-exempt extension by ID.
    /// Re-verifies SHA-256 tree digest & parses manifest from hashed bytes, pre-registers
    /// `ext_id` BEFORE `Extensions.loadUnpacked` so `Target.attachedToTarget` never detaches the
    /// reloaded service worker unshimmed (`review-rd274.md` §7).
    pub fn reload_extension(&mut self, ext_id: &str) -> Vec<ExtEffect> {
        let Some(item) = self.verified_startup.get(ext_id).cloned() else {
            return vec![ExtEffect::reload_err(
                ext_id,
                "Extension was not exempted at engine startup; restart required.",
            )];
        };
        let Some((manifest, load_dir)) =
            verify_extension_dir_and_stage(&item.dir, &item.id, &item.sha256, self.stub_root.as_deref())
        else {
            self.sw_wake.remove_extension(ext_id, true);
            return vec![ExtEffect::reload_err(ext_id, "Extension integrity digest mismatch.")];
        };
        let (staged_dir, path_str) = match prepare_ext_load_path(
            &item.id, &item.dir, &load_dir, "Could not disable file:// access for extension.",
        ) {
            Ok(v) => v,
            Err(err) => return vec![ExtEffect::reload_err(ext_id, err)],
        };
        self.register_extension(item.id.clone(), item.dir, staged_dir, item.sha256, manifest, true, false);
        let id = self.send_cdp("Extensions.loadUnpacked", json!({ "path": path_str }), None);
        self.pending_reload_cmd.insert(id, item.id);
        Vec::new()
    }

    pub(super) fn is_uninstalling(&self, ext_id: &str) -> bool {
        self.pending_uninstall_upgrade.values().any(|id| id == ext_id)
            || self.pending_uninstall_cmd.values().any(|id| id == ext_id)
    }

    pub fn is_loaded_extension(&self, ext_id: &str) -> bool {
        self.extensions.get(ext_id).is_some_and(|e| e.loaded) && !self.is_uninstalling(ext_id)
    }

    pub(super) fn register_extension(
        &mut self,
        id: String,
        dir: PathBuf,
        staged_dir: Option<PathBuf>,
        sha256: String,
        manifest: ExtensionManifest,
        is_unpacked: bool,
        loaded: bool,
    ) {
        self.context_menus.lock().unwrap().configure_extension(
            &id, &manifest.name, &manifest.version, manifest.has_permission("contextMenus"),
        );
        self.sw_wake.configure_extension(&id, &manifest.version);
        if let Some(prev) = self.extensions.insert(
            id,
            LoadedExt { dir, staged_dir, sha256, manifest, is_unpacked, loaded, boot_count: 0 },
        ) && let Some(old_staged) = prev.staged_dir
        {
            integrity::cleanup_staged_dir(&old_staged);
        }
    }

    /// Dispatches a user click on a page context-menu extension item (`context-menus.ts:206-233`).
    pub fn on_context_menu_clicked(
        &mut self,
        engine_tab_id: u64,
        ext_id: &str,
        item_id: &str,
        target: &context_menus::MenuTarget,
    ) -> Vec<ExtEffect> {
        let Some(ext) = self.loaded_ext_with_perm(ext_id, "contextMenus").cloned() else {
            return Vec::new();
        };
        let Some(tab) = self
            .tabs
            .iter()
            .find(|t| t.engine_tab_id == engine_tab_id && !t.agent_driven)
            .cloned()
        else {
            return Vec::new();
        };
        if is_private_url(&tab.url) || is_extension_scheme(&tab.url) || target.has_private_url() {
            return Vec::new();
        }
        let Some(info) = self
            .context_menus
            .lock()
            .unwrap()
            .choose_and_build_click_info(ext_id, item_id, target)
        else {
            return Vec::new();
        };
        let reveal_via_active_tab =
            ext.manifest.has_permission("activeTab") && target.page_url == tab.url && !is_extension_scheme(&tab.url);
        let tab_info = self.tab_json(ext_id, &tab, &ext.manifest, reveal_via_active_tab);
        self.emit_or_wake_event("contextMenus.onClicked", vec![info, tab_info], ext_id)
            .into_iter()
            .collect()
    }

    /// Delivers a desktop OS notification click or dismissal back to the owning extension
    /// (`extension-api/notifications.ts:43-48`).
    pub fn on_notification_event(
        &mut self,
        ext_id: &str,
        notif_id: &str,
        clicked: bool,
        by_user: bool,
    ) -> Vec<ExtEffect> {
        if self.loaded_ext_with_perm(ext_id, "notifications").is_none() {
            return Vec::new();
        }
        let existed = self.notifications.get_mut(ext_id).is_some_and(|list| {
            let before = list.len();
            list.retain(|id| id != notif_id);
            list.len() != before
        });
        let mut wake = clicked
            .then(|| self.emit_or_wake_event("notifications.onClicked", vec![json!(notif_id)], ext_id))
            .flatten();
        if existed || clicked {
            let w2 = self.emit_or_wake_event("notifications.onClosed", vec![json!(notif_id), json!(by_user)], ext_id);
            wake = wake.or(w2);
        }
        wake.into_iter().collect()
    }
}