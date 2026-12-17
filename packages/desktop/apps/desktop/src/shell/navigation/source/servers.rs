//! Shared eligible-server visibility and deterministic server ordering for New navigation.

use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashSet;

use super::super::view_model::NavServer;
use crate::App;

pub(super) struct Eligibility {
    local_disabled: bool,
    hidden_servers: std::collections::BTreeSet<ServerKey>,
    visible_keys: FxHashSet<ServerKey>,
}

impl Eligibility {
    pub(super) fn new(s: &App) -> Self {
        let local_disabled = crate::servers::local_server_disabled();
        let hidden_servers = crate::projects::home::hidden();
        let visible_keys: FxHashSet<ServerKey> =
            crate::servers::registry::visible(s).into_iter().map(|e| e.key()).collect();
        Self { local_disabled, hidden_servers, visible_keys }
    }

    pub(super) fn includes(&self, key: &ServerKey) -> bool {
        !(key.is_sidecar() && self.local_disabled)
            && !(self.hidden_servers.contains(key) && !self.visible_keys.contains(key))
            && !crate::servers::runtime::signed_out(key)
    }

    pub(super) fn servers_and_keys(&self, s: &App) -> (Vec<NavServer>, Vec<ServerKey>) {
        let here = crate::servers::runtime::active(s).clone();
        let visible_entries = crate::servers::registry::visible(s);
        let mut seen: FxHashSet<ServerKey> =
            FxHashSet::with_capacity_and_hasher(visible_entries.len() + 2, Default::default());
        let mut servers: Vec<NavServer> = Vec::with_capacity(visible_entries.len());
        let mut ordered_keys: Vec<ServerKey> = Vec::with_capacity(visible_entries.len());
        for entry in visible_entries {
            let key = entry.key();
            if !self.includes(&key) || !seen.insert(key.clone()) {
                continue;
            }
            servers.push(NavServer { key: key.clone(), name: crate::servers::registry::label(&entry.conn) });
            ordered_keys.push(key);
        }
        let mut extras: Vec<ServerKey> = std::iter::once(&here)
            .chain(s.checkout.keys_untracked_ref())
            .filter(|&k| self.includes(k) && seen.insert(k.clone()))
            .cloned()
            .collect();
        extras.sort_unstable();
        ordered_keys.extend(extras);
        (servers, ordered_keys)
    }

    #[allow(dead_code)]
    pub(super) fn count(&self, s: &App) -> usize {
        let mut seen: FxHashSet<ServerKey> = FxHashSet::default();
        let mut count = 0usize;
        for entry in crate::servers::registry::visible(s) {
            let key = entry.key();
            if self.includes(&key) && seen.insert(key) {
                count += 1;
            }
        }
        let here = crate::servers::runtime::active(s);
        for key in std::iter::once(here).chain(s.checkout.keys_untracked_ref()) {
            if self.includes(key) && seen.insert(key.clone()) {
                count += 1;
            }
        }
        count
    }
}

/// Shared eligible-server count for menus and Preferences so their choices match the list.
#[allow(dead_code)]
pub(crate) fn eligible_server_count(s: &App) -> usize {
    Eligibility::new(s).count(s)
}

/// Whether `key` is an eligible server in the list (visible, non-signed-out, enabled sidecar).
pub(crate) fn server_eligible(s: &App, key: &ServerKey) -> bool {
    Eligibility::new(s).includes(key)
}
