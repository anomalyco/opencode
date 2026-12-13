//! Per-window reconciliation of `Tier::Package` plugins against the process-wide sidecar GUI
//! snapshot: adoption, hot-reload on revision/options/file changes, trust re-gating, and removal.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use rune_psychoscript::LogLevel;

use super::super::lifecycle::{self, drive, reap, sync};
use super::super::trust::step_trust_local;
use super::super::{app_half, boot, precompile};
use super::fetch::PackageSnapshot;
use super::SIDECAR_GUI_SYNC;
use crate::App;
use crate::plugin_host::{Life, LifeEvent, Origin, Tier, TrustEvent, console};

pub(super) fn reconcile_window_packages(
    app: &mut App,
    desired: Vec<(String, PackageSnapshot, u64)>,
) -> bool {
    let desired_ids: BTreeSet<&str> = desired.iter().map(|(id, _, _)| id.as_str()).collect();
    let mut changed = false;
    let mut watcher_dirty = false;

    // Remove any `Tier::Package` plugins in this window that are no longer in `desired`.
    let stale: Vec<String> = app
        .plugins
        .list
        .iter()
        .filter(|p| p.tier == Tier::Package && !desired_ids.contains(p.manifest.id.as_str()))
        .map(|p| p.manifest.id.clone())
        .collect();
    for id in stale {
        changed |= reap::remove_package_plugin(app, &id);
        app.kernel
            .slots
            .untracked(&SIDECAR_GUI_SYNC)
            .applied_versions
            .borrow_mut()
            .remove(&id);
    }

    // Adopt new packages or apply updates to existing `Tier::Package` plugins.
    for (id, snap, ver) in desired {
        let prev_ver = app
            .kernel
            .slots
            .untracked(&SIDECAR_GUI_SYNC)
            .applied_versions
            .borrow()
            .get(&id)
            .copied();
        let existing = app.plugins.find(&id);
        match existing {
            None => {
                boot::adopt_one(app, snap.into_found(), None, None);
                watcher_dirty = true;
                changed = true;
            }
            Some(idx) if app.plugins.list[idx].tier != Tier::Package => {
                // Higher-priority Dev / Override / Bundled / User tier owns this ID.
            }
            Some(idx) if prev_ver != Some(ver) => {
                let (upd_changed, dir_changed) = update_existing_package(app, idx, &id, &snap);
                changed |= upd_changed;
                watcher_dirty |= dir_changed;
            }
            Some(_) => {}
        }
        app.kernel
            .slots
            .untracked(&SIDECAR_GUI_SYNC)
            .applied_versions
            .borrow_mut()
            .insert(id, ver);
    }

    if watcher_dirty {
        boot::refresh_watcher(app);
    }
    changed
}

fn update_existing_package(
    app: &mut App,
    idx: usize,
    id: &str,
    snap: &PackageSnapshot,
) -> (bool, bool) {
    if snap.error.is_some() || matches!(app.plugins.list[idx].life, Life::Refused(_)) {
        let _ = reap::remove_package_plugin(app, id);
        boot::adopt_one(app, snap.into_found(), None, None);
        return (true, true);
    }
    let old_dir = app.plugins.list[idx].origin.dir().map(Path::to_path_buf);
    let new_dir = snap.origin.dir().map(Path::to_path_buf);
    let dir_changed = old_dir != new_dir;

    let options_changed = *app.plugins.list[idx].half.options.borrow() != snap.options;
    *app.plugins.list[idx].half.provenance.borrow_mut() = Some(snap.provenance.clone());
    *app.plugins.list[idx].half.options.borrow_mut() = Arc::clone(&snap.options);

    let old_hash = app.plugins.list[idx].origin.content_hash();
    let new_hash = snap.hash.clone().unwrap_or_else(|| snap.origin.content_hash());
    let files_changed = dir_changed || old_hash != new_hash;

    if files_changed {
        let new_files = match &snap.origin {
            Origin::Dir { files, .. } => Some(Arc::clone(files)),
            Origin::Embedded { .. } => None,
        };
        if dir_changed {
            app.plugins.list[idx].origin = snap.origin.clone();
            app.plugins.list[idx].half.set_capabilities(&snap.manifest);
            app.plugins.list[idx].manifest = snap.manifest.clone();
        } else if let Some(ref files) = new_files
            && let Err(e) = app.plugins.list[idx]
                .adopt_dir_snapshot(Arc::clone(files), Some(snap.manifest.clone()))
        {
            console::push(id, LogLevel::Error, &e);
            return (false, false);
        }
        app.plugins.list[idx].precompiled = None;
        precompile::clear(app, id);

        if app.plugins.list[idx].tier.needs_trust() {
            step_trust_local(app, idx, TrustEvent::FilesChanged(new_hash.clone()));
            if !app.plugins.list[idx].trust.allows() {
                if !matches!(
                    app.plugins.list[idx].life,
                    Life::AwaitingTrust | Life::Disabled | Life::Refused(_)
                ) {
                    drive(app, idx, LifeEvent::NeedTrust);
                }
                sync::broadcast_trust_invalidated(app, id, new_hash, new_files);
                return (true, dir_changed);
            }
        }
        let restart_app = app_half::runs(id);
        if restart_app {
            app_half::stop(id);
            restart_app_half(app, idx, id, snap);
        }
        if app.plugins.list[idx].running()
            || matches!(app.plugins.list[idx].life, Life::Errored { .. })
        {
            lifecycle::reload(app, idx, None);
        } else if matches!(app.plugins.list[idx].life, Life::AwaitingTrust)
            && app.plugins.list[idx].trust.allows()
        {
            drive(app, idx, LifeEvent::Load);
        }
        return (true, dir_changed);
    }

    if options_changed {
        if app_half::runs(id) {
            app_half::stop(id);
            restart_app_half(app, idx, id, snap);
        }
        if app.plugins.list[idx].running() {
            lifecycle::reload(app, idx, None);
        }
        return (true, false);
    }

    (false, false)
}

fn restart_app_half(app: &App, idx: usize, id: &str, snap: &PackageSnapshot) {
    if let Some(entry) = app.plugins.list[idx].manifest.app.clone() {
        let p = &app.plugins.list[idx];
        let folder = lifecycle::plugin_folder(&p.origin, id);
        let sources = p.origin.own_scripts(&folder, &entry);
        let catalogs = p.origin.own_catalogs();
        app_half::ensure(
            app,
            p.tier,
            &p.manifest,
            catalogs,
            &p.origin,
            sources,
            None,
            Arc::clone(&snap.options),
            Some(snap.provenance.clone()),
        );
    }
}