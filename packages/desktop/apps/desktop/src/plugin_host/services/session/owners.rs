//! Per-window session ownership annotations (`Sessions.SetOwner`), stored in
//! `opencode_kernel::StateSlots` (zero `struct App` fields) and automatically reaped when the
//! owning plugin stops or reloads.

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
    /// Keyed by `(plugin_id, session_id)`.
    pub map: FxHashMap<(String, String), SessionOwner>,
}

/// Kernel slot storing plugin session ownership metadata (`Sessions.SetOwner`).
pub static SESSION_OWNERS: Slot<SessionOwners> = Slot::new();

pub fn set_owner(app: &mut App, plugin: &str, vm: Option<u64>, session_id: String, spec: Option<SessionOwnerSpec>) {
    let slot = app.kernel.slots.get_mut(&SESSION_OWNERS);
    let key = (plugin.to_owned(), session_id);
    match spec {
        None => {
            if slot.map.remove(&key).is_some() {
                crate::plugin_host::bump();
            }
        }
        Some(s) => {
            let next = SessionOwner {
                vm,
                hide_from_list: s.hide_from_list == Some(true),
                icon: s.icon.filter(|v| !v.is_empty()),
                badge: s.badge.filter(|v| !v.is_empty()),
            };
            slot.map.insert(key, next);
            crate::plugin_host::bump();
        }
    }
}

pub fn reap_plugin(app: &mut App, plugin: &str, keep_vm: Option<u64>) {
    let Some(slot) = app.kernel.slots.try_get_mut(&SESSION_OWNERS) else { return };
    let before = slot.map.len();
    slot.map.retain(|(p, _), v| p != plugin || (keep_vm.is_some() && v.vm == keep_vm));
    if slot.map.len() != before {
        crate::plugin_host::bump();
    }
}

/// Returns true when any plugin owner marked `session_id` with `hideFromList: true`.
pub fn is_hidden(app: &App, session_id: &str) -> bool {
    let Some(slot) = app.kernel.slots.try_untracked(&SESSION_OWNERS) else { return false };
    if slot.map.is_empty() {
        return false;
    }
    slot.map.iter().any(|((_, sid), owner)| sid == session_id && owner.hide_from_list)
}

/// Returns `(plugin_id, owner)` for `session_id`, if any plugin currently claims ownership.
pub fn owner_of<'a>(app: &'a App, session_id: &str) -> Option<(&'a str, &'a SessionOwner)> {
    let slot = app.kernel.slots.try_untracked(&SESSION_OWNERS)?;
    if slot.map.is_empty() {
        return None;
    }
    slot.map
        .iter()
        .find(|((_, sid), _)| sid == session_id)
        .map(|((p, _), o)| (p.as_str(), o))
}