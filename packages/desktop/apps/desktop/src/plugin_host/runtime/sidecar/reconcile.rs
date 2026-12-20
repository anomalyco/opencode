//! Per-window reconciliation of `Tier::Package` plugins against the coordinator's resolved
//! snapshot.
//!
//! All cross-window teardowns (removals, invalidations, file/manifest changes, and active
//! options replacements) are coordinated once per package generation through `sync::TeardownBarrier`,
//! so this module never stops or restarts `app_half` per window while siblings are still running.

use std::collections::BTreeSet;

use super::super::sources_host::{PackageUpdateKind, PluginSourcesHost};
use super::fetch::PackageSnapshot;
use crate::plugin_host::Tier;

pub(super) fn reconcile_window_packages(
    host: &mut dyn PluginSourcesHost,
    desired: Vec<(String, PackageSnapshot, u64)>,
    stop_stale_app_half: bool,
) -> bool {
    let desired_ids: BTreeSet<&str> = desired.iter().map(|(id, _, _)| id.as_str()).collect();
    let mut changed = false;

    // Remove any `Tier::Package` plugins in this window that are no longer in `desired`.
    let mut stale: Vec<String> = Vec::new();
    host.visit_package_ids(&mut |id| {
        if !desired_ids.contains(id) {
            stale.push(id.to_owned());
        }
    });
    for id in stale {
        changed |= host.remove_package_plugin(&id);
        if stop_stale_app_half {
            host.stop_package_app_half(&id);
        }
        host.sidecar_sync_untracked()
            .applied_versions
            .borrow_mut()
            .remove(&id);
    }

    // Adopt new packages or apply settled updates to existing `Tier::Package` plugins.
    for (id, snap, ver) in desired {
        if host.has_pending_package_teardown(&id) {
            // Wait until every live sibling window has released the previous generation and the
            // shared `Tier::Package` app half has stopped once; `on_package_teardown_completed`
            // bumps `snapshot_rev` and wakes every window as soon as the barrier completes.
            continue;
        }
        let prev_ver = host
            .sidecar_sync_untracked()
            .applied_versions
            .borrow()
            .get(&id)
            .copied();
        match host.find_plugin_tier(&id) {
            None => {
                host.adopt_package(snap.into_found());
                changed = true;
            }
            Some((_, tier)) if tier != Tier::Package => {
                // Higher-priority Dev / Override / Bundled / User tier owns this ID.
            }
            Some((idx, _)) if prev_ver != Some(ver) => {
                // If the package is still awaiting trust / deferred / disabled and only `options`
                // or `provenance` changed (same files/hash, no error), update in place so a
                // user's "Not now" deferral or disabled state is preserved without re-prompting.
                let update = if snap.error.is_none() {
                    host.classify_package_update(
                        idx,
                        snap.origin.dir(),
                        snap.hash.as_deref().unwrap_or_default(),
                    )
                } else {
                    PackageUpdateKind::Swap
                };
                match update {
                    PackageUpdateKind::IdleOptionsOnly => {
                        host.update_package_meta(idx, snap.provenance, snap.options);
                        changed = true;
                    }
                    PackageUpdateKind::HotReloadSameDigest => {
                        let expected_hash = snap.hash.unwrap_or_default();
                        host.update_package_meta(idx, snap.provenance, snap.options);
                        host.reload_package_same_digest(idx, expected_hash, ver);
                        changed = true;
                        continue;
                    }
                    PackageUpdateKind::Swap => {
                        let _ = host.remove_package_plugin(&id);
                        if stop_stale_app_half {
                            host.stop_package_app_half(&id);
                        }
                        host.adopt_package(snap.into_found());
                        changed = true;
                    }
                }
            }
            Some(_) => {}
        }
        host.sidecar_sync_untracked()
            .applied_versions
            .borrow_mut()
            .insert(id, ver);
    }

    changed
}
