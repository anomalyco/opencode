//! Per-window session ownership annotations (`Sessions.SetOwner`), stored in
//! `opencode_kernel::StateSlots` (zero `struct App` fields), indexed by `session_id` for O(1)
//! lookups and deterministic `plugin_id`-ordered badge selection.

use std::collections::BTreeMap;

use opencode_kernel::Slot;
use opencode_plugin_spec::SessionOwnerSpec;
use rustc_hash::FxHashMap;

use crate::App;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionOwner {
    pub vm: Option<u64>,
    pub hide_from_list: bool,
    pub icon: Option<String>,
    pub badge: Option<String>,
}

#[derive(Default)]
pub struct SessionOwners {
    /// Monotonic revision bumped on every effective ownership change (tracked by nav cache stamps).
    pub version: u64,
    /// `session_id -> (plugin_id -> SessionOwner)` so lookups are O(1) and badge order is deterministic.
    pub by_session: FxHashMap<String, BTreeMap<String, SessionOwner>>,
}

impl SessionOwners {
    fn bump(&mut self) {
        self.version = self.version.wrapping_add(1).max(1);
    }

    /// Approximate CPU-heap bytes retained by `by_session`.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self.by_session.capacity().saturating_mul(
            std::mem::size_of::<String>() + std::mem::size_of::<BTreeMap<String, SessionOwner>>() + 1,
        );
        for (sid, owners) in &self.by_session {
            total = total.saturating_add(sid.capacity());
            for (pid, o) in owners {
                total = total
                    .saturating_add(pid.capacity())
                    .saturating_add(std::mem::size_of::<(String, SessionOwner)>())
                    .saturating_add(o.icon.as_ref().map_or(0, String::capacity))
                    .saturating_add(o.badge.as_ref().map_or(0, String::capacity));
            }
        }
        total
    }
}

/// Kernel slot storing plugin session ownership metadata (`Sessions.SetOwner`).
pub static SESSION_OWNERS: Slot<SessionOwners> = Slot::new();

/// Current monotonic revision of `SESSION_OWNERS` (0 when never written).
#[inline]
pub fn version(app: &App) -> u64 {
    app.kernel.slots.try_untracked(&SESSION_OWNERS).map_or(0, |s| s.version)
}

pub fn set_owner(app: &mut App, plugin: &str, vm: Option<u64>, session_id: String, spec: Option<SessionOwnerSpec>) {
    // Reject queued updates emitted by a replaced or un-adopted VM generation.
    if let Some(expected_vm) = vm {
        let current = rune::Tracked::untracked(&app.plugins)
            .list
            .iter()
            .any(|p| p.manifest.id == plugin && p.half.adopted_vm.get() == Some(expected_vm));
        if !current {
            return;
        }
    }
    if spec.is_none()
        && app.kernel.slots.try_untracked(&SESSION_OWNERS).is_none_or(|slot| {
            slot.by_session.get(&session_id).is_none_or(|owners| !owners.contains_key(plugin))
        })
    {
        return;
    }
    let hide_from_list = matches!(&spec, Some(s) if s.hide_from_list == Some(true));
    let sid = session_id.clone();
    let changed = {
        let slot = app.kernel.slots.get_mut(&SESSION_OWNERS);
        let changed = match spec {
            None => {
                if let Some(owners) = slot.by_session.get_mut(&session_id) {
                    let removed = owners.remove(plugin).is_some();
                    if owners.is_empty() {
                        slot.by_session.remove(&session_id);
                    }
                    removed
                } else {
                    false
                }
            }
            Some(s) => {
                let next = SessionOwner {
                    vm,
                    hide_from_list: s.hide_from_list == Some(true),
                    icon: s.icon.filter(|v| !v.is_empty()),
                    badge: s.badge.filter(|v| !v.is_empty()),
                };
                let owners = slot.by_session.entry(session_id).or_default();
                if owners.get(plugin) == Some(&next) {
                    false
                } else {
                    owners.insert(plugin.to_owned(), next);
                    true
                }
            }
        };
        if changed {
            slot.bump();
            crate::plugin_host::bump();
        }
        changed
    };
    if changed && hide_from_list {
        crate::tabs::pins::unpin_session(app, &sid);
    }
}

pub fn reap_plugin(app: &mut App, plugin: &str, keep_vm: Option<u64>) {
    let Some(slot) = app.kernel.slots.try_get_mut(&SESSION_OWNERS) else { return };
    let mut changed = false;
    slot.by_session.retain(|_, owners| {
        if let Some(cur) = owners.get(plugin)
            && !(keep_vm.is_some() && cur.vm == keep_vm)
        {
            owners.remove(plugin);
            changed = true;
        }
        !owners.is_empty()
    });
    if changed {
        slot.bump();
        crate::plugin_host::bump();
    }
}

/// Returns true when any plugin owner marked `session_id` with `hideFromList: true`.
#[inline]
pub fn is_hidden(app: &App, session_id: &str) -> bool {
    let Some(slot) = app.kernel.slots.try_untracked(&SESSION_OWNERS) else { return false };
    slot.by_session
        .get(session_id)
        .is_some_and(|owners| owners.values().any(|o| o.hide_from_list))
}

/// Returns the deterministic badge label (lowest lexicographic `plugin_id`) for `session_id`.
#[inline]
pub fn badge_of<'a>(app: &'a App, session_id: &str) -> Option<&'a str> {
    let slot = app.kernel.slots.try_untracked(&SESSION_OWNERS)?;
    slot.by_session
        .get(session_id)?
        .values()
        .find_map(|o| o.badge.as_deref())
}

/// Approximate retained bytes for memory breakdown.
pub fn estimated_bytes(app: &App) -> usize {
    app.kernel
        .slots
        .try_untracked(&SESSION_OWNERS)
        .map_or(0, SessionOwners::estimated_bytes)
}