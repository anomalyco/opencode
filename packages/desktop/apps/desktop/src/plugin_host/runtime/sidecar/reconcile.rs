//! Per-window reconciliation of `Tier::Package` plugins against the coordinator's resolved
//! snapshot.
//!
//! All cross-window teardowns (removals, invalidations, file/manifest changes, and active
//! options replacements) are coordinated once per package generation through `sync::TeardownBarrier`,
//! so this module never stops or restarts `app_half` per window while siblings are still running.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::super::boot;
use super::super::lifecycle::{reap, sync};
use super::SIDECAR_GUI_SYNC;
use super::fetch::PackageSnapshot;
use crate::App;
use crate::plugin_host::{Life, Tier, Trust};

pub(super) fn reconcile_window_packages(
    app: &mut App,
    desired: Vec<(String, PackageSnapshot, u64)>,
) -> bool {
    let desired_ids: BTreeSet<&str> = desired.iter().map(|(id, _, _)| id.as_str()).collect();
    let mut changed = false;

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

    // Adopt new packages or apply settled updates to existing `Tier::Package` plugins.
    for (id, snap, ver) in desired {
        if sync::has_pending_package_teardown(&id) {
            // Wait until every live sibling window has released the previous generation and the
            // shared `Tier::Package` app half has stopped once; `on_package_teardown_completed`
            // bumps `snapshot_rev` and wakes every window as soon as the barrier completes.
            continue;
        }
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
                changed = true;
            }
            Some(idx) if app.plugins.list[idx].tier != Tier::Package => {
                // Higher-priority Dev / Override / Bundled / User tier owns this ID.
            }
            Some(idx) if prev_ver != Some(ver) => {
                // If the package is still awaiting trust / deferred / disabled and only `options`
                // or `provenance` changed (same files/hash, no error), update in place so a
                // user's "Not now" deferral or disabled state is preserved without re-prompting.
                let same_files_and_valid = snap.error.is_none()
                    && !matches!(app.plugins.list[idx].life, Life::Refused(_))
                    && app.plugins.list[idx].origin.dir() == snap.origin.dir()
                    && app.plugins.list[idx].origin.content_hash()
                        == snap.hash.as_deref().unwrap_or_default();
                let idle_for_options_only = same_files_and_valid
                    && matches!(
                        app.plugins.list[idx].life,
                        Life::AwaitingTrust | Life::Disabled
                    )
                    && matches!(
                        app.plugins.list[idx].trust,
                        Trust::Unknown { .. } | Trust::Deferred { .. }
                    );
                let hot_reload_same_digest = same_files_and_valid
                    && app.plugins.list[idx].running()
                    && app.plugins.list[idx].trust.allows();
                if idle_for_options_only {
                    *app.plugins.list[idx].half.provenance.borrow_mut() =
                        Some(snap.provenance.clone());
                    *app.plugins.list[idx].half.options.borrow_mut() = Arc::clone(&snap.options);
                    changed = true;
                } else if hot_reload_same_digest {
                    let expected_hash = snap.hash.clone().unwrap_or_default();
                    *app.plugins.list[idx].half.provenance.borrow_mut() =
                        Some(snap.provenance.clone());
                    *app.plugins.list[idx].half.options.borrow_mut() = Arc::clone(&snap.options);
                    super::super::lifecycle::reload_package_same_digest(app, idx, expected_hash, ver);
                    changed = true;
                    continue;
                } else {
                    // Barrier already drained any previous running generation; swap cleanly.
                    let _ = reap::remove_package_plugin(app, &id);
                    boot::adopt_one(app, snap.into_found(), None, None);
                    changed = true;
                }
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

    changed
}