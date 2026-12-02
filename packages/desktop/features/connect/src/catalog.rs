//! The integrations and providers the connect dialog and Settings read, by location (Desktop's
//! `useIntegrations` and `useProviders`): `/api/integration` and `/api/provider` per folder, the
//! server's default one under `""`. A sync reads them again with the model list, which the
//! composer's pickers take too.

use std::collections::HashMap;
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::integration::{Integration, location_query};
use opencode_kit::path::{same as same_path, trim as trim_path};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use serde_json::Value;

use crate::{ConnectHost, ConnectJob, ConnectRequest, PickerList};

/// A provider the server runs (`/api/provider`).
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    /// The integration that connects it, where that isn't its own id (Console's providers).
    pub integration: Option<String>,
}

#[derive(Default)]
pub struct Catalogs {
    integrations: HashMap<(ServerKey, String), Vec<Integration>>,
    providers: HashMap<(ServerKey, String), Vec<ProviderInfo>>,
}

impl Catalogs {
    /// The integrations at `(server, dir)` (falling back to `server`'s own default slot `""`
    /// when `dir` is not yet cached, never another server's).
    pub fn integrations(&self, server: &ServerKey, dir: Option<&str>) -> Option<&[Integration]> {
        self.integrations
            .get(&(server.clone(), slot(dir)))
            .or_else(|| self.integrations.get(&(server.clone(), String::new())))
            .map(Vec::as_slice)
    }

    pub fn integration_of(&self, server: &ServerKey, dir: Option<&str>, id: &str) -> Option<&Integration> {
        self.integrations(server, dir)?.iter().find(|i| i.id == id)
    }

    /// The providers `server` runs at `dir` (falling back to `server`'s own default slot `""`
    /// when `dir` is not yet cached, never another server's).
    pub fn provider_infos(&self, server: &ServerKey, dir: Option<&str>) -> Option<&[ProviderInfo]> {
        self.providers
            .get(&(server.clone(), slot(dir)))
            .or_else(|| self.providers.get(&(server.clone(), String::new())))
            .map(Vec::as_slice)
    }

    /// Puts a scene's integrations and providers in `server`'s default slot, as a sync would.
    pub fn seed(&mut self, server: &ServerKey, integrations: Vec<Integration>, providers: Vec<ProviderInfo>) {
        self.integrations.insert((server.clone(), String::new()), integrations);
        self.providers.insert((server.clone(), String::new()), providers);
    }

    pub fn insert_integrations(&mut self, server: &ServerKey, dir: Option<&str>, list: Vec<Integration>) {
        self.integrations.insert((server.clone(), slot(dir)), list);
    }

    pub fn insert_providers(&mut self, server: &ServerKey, dir: Option<&str>, list: Vec<ProviderInfo>) {
        self.providers.insert((server.clone(), slot(dir)), list);
    }

    /// Updates `server`'s default-slot providers from a server-wide `/api/provider` read without
    /// clobbering per-directory entries (`packages/client/src/solid/data.ts:1489-1520`).
    pub fn sync_default_providers(&mut self, server: &ServerKey, list: Vec<ProviderInfo>) {
        self.providers.insert((server.clone(), String::new()), list);
    }

    /// Updates `server`'s default-slot integrations from a server-wide `/api/integration` read
    /// without clobbering per-directory entries.
    pub fn sync_default_integrations(&mut self, server: &ServerKey, list: Vec<Integration>) {
        self.integrations.insert((server.clone(), String::new()), list);
    }

    /// Drops cached integrations and providers for `server` at `dir` (or every slot of `server`
    /// when `dir` is `None`).
    pub fn invalidate(&mut self, server: &ServerKey, dir: Option<&str>) {
        match dir.filter(|d| !d.is_empty()) {
            Some(d) => {
                let same = |k: &str| !k.is_empty() && same_path(trim_path(k), trim_path(d));
                self.integrations.retain(|(s, k), _| s != server || !same(k));
                self.providers.retain(|(s, k), _| s != server || !same(k));
            }
            None => {
                self.integrations.retain(|(k, _), _| k != server);
                self.providers.retain(|(k, _), _| k != server);
            }
        }
    }
}

/// What one catalog sync read from the server; a part the server didn't answer stays as it was.
#[derive(Clone, Debug)]
pub struct CatalogRead {
    pub integrations: Option<Vec<Integration>>,
    pub providers: Option<Value>,
    pub models: Option<Value>,
    pub agents: Option<Value>,
}

/// Continuation run on the UI thread after a catalog sync completes.
#[derive(Clone, Debug)]
pub enum SyncAfter {
    None,
    AccountSettled {
        session: u32,
        attempt: u32,
    },
    ClaudeConfirm {
        session: u32,
        check: u32,
    },
    RefreshConnection {
        dir: Option<String>,
        provider: String,
        session: u32,
        attempt: u32,
        tries: Option<u32>,
    },
}

fn slot(dir: Option<&str>) -> String {
    dir.unwrap_or_default().to_owned()
}

pub fn parse_providers(v: &Value) -> Vec<ProviderInfo> {
    v["data"]
        .as_array()
        .or_else(|| v.as_array())
        .into_iter()
        .flatten()
        .map(|p| ProviderInfo {
            id: p["id"].as_str().unwrap_or_default().to_owned(),
            name: p["name"].as_str().unwrap_or_default().to_owned(),
            integration: p["integrationID"].as_str().map(str::to_owned),
        })
        .collect()
}

/// The integrations at `dir` (the active server's default when none), once read.
pub fn integrations<'a>(host: &'a dyn ConnectHost, dir: Option<&str>) -> Option<&'a [Integration]> {
    let server = host.server_key();
    host.catalogs().integrations(&server, dir)
}

pub fn integration_of<'a>(host: &'a dyn ConnectHost, dir: Option<&str>, id: &str) -> Option<&'a Integration> {
    let server = host.server_key();
    host.catalogs().integration_of(&server, dir, id)
}

/// The providers the active server runs at `dir`, once read.
pub fn provider_infos<'a>(host: &'a dyn ConnectHost, dir: Option<&str>) -> Option<&'a [ProviderInfo]> {
    let server = host.server_key();
    host.catalogs().provider_infos(&server, dir)
}

/// Puts a scene's integrations and providers in the active server's default slot, as a sync would.
pub fn seed_catalogs(host: &mut dyn ConnectHost, integrations: Vec<Integration>, providers: Vec<ProviderInfo>) {
    let server = host.server_key();
    host.catalogs_mut().seed(&server, integrations, providers);
}

/// Drops cached integrations and providers for the active server at `dir` (or all slots when `None`).
pub fn invalidate_catalogs(host: &mut dyn ConnectHost, dir: Option<&str>) {
    let server = host.server_key();
    host.catalogs_mut().invalidate(&server, dir);
}

/// Handles SSE `credential.updated`, `credential.switched`, and `integration.updated` events
/// (`packages/client/src/solid/data.ts:1489-1520, 1572-1588`): preserves cached default/active/open
/// entries until the debounced refetch lands so Settings and Connect never flash disconnected,
/// drops only an unaffected non-default directory entry when named, and schedules coalesced
/// refreshes of integrations, providers, and models.
pub fn on_credential_or_integration_updated(
    host: &mut dyn ConnectHost,
    loc: Option<&str>,
    server_dir: Option<&str>,
    active_dir: Option<&str>,
    now: f64,
    mut tx: Option<&mut Tx>,
) -> bool {
    let dir_eq = |a: &str, b: &str| same_path(trim_path(a), trim_path(b));
    let server = host.server_key();
    let open_dir = crate::connect_dir(host).filter(|d| !d.is_empty()).map(str::to_owned);
    if let Some(dir) = loc.filter(|d| !d.is_empty()) {
        let is_default = server_dir.is_some_and(|s| dir_eq(s, dir));
        let is_active = active_dir.is_some_and(|a| dir_eq(a, dir));
        let is_open = open_dir.as_deref().is_some_and(|o| dir_eq(o, dir));
        if !is_default && !is_active && !is_open {
            host.catalogs_mut().invalidate(&server, Some(dir));
        }
    }
    let mut armed = false;
    for list in [PickerList::Integrations, PickerList::Providers, PickerList::Models] {
        armed |= crate::picker_reads::on_updated(host, list, loc, server_dir, now, tx.as_deref_mut());
    }
    if let Some(dir) = open_dir
        && active_dir.is_none_or(|a| !dir_eq(a, &dir))
        && loc.is_none_or(|l| dir_eq(l, &dir))
    {
        sync_catalogs(host, Some(dir));
    }
    armed
}

/// Reads `dir`'s integrations, providers, and model list again.
pub fn sync_catalogs(host: &mut dyn ConnectHost, dir: Option<String>) {
    sync_catalogs_with(host, dir, SyncAfter::None);
}

pub(crate) fn sync_catalogs_with(host: &mut dyn ConnectHost, dir: Option<String>, after: SyncAfter) {
    host.spawn_job(ConnectJob::Server {
        delay: Duration::ZERO,
        request: ConnectRequest::SyncCatalogs { dir, after },
    });
}

/// Executes the off-thread reads for one catalog sync against `server`.
/// All four endpoints scope to `dir` via `?location[directory]=…`
/// (`packages/client/src/solid/data.ts:1067`, `packages/protocol/src/groups/model.ts`).
pub(crate) fn fetch_read(server: &Server, dir: Option<&str>) -> CatalogRead {
    let q = location_query(dir);
    CatalogRead {
        integrations: server.integrations(dir).ok(),
        providers: server.get(&format!("/api/provider{q}")).ok(),
        models: server.get(&format!("/api/model{q}")).ok(),
        agents: server.get(&format!("/api/agent{q}")).ok(),
    }
}

/// Applies one completed [`CatalogRead`] to the host's catalogs and pickers, returning whether
/// every part answered.
pub(crate) fn apply_read(host: &mut dyn ConnectHost, dir: Option<&str>, read: CatalogRead, tx: &mut Tx) -> bool {
    let server = host.server_key();
    let ok = read.integrations.is_some() && read.providers.is_some() && read.models.is_some();
    if let Some(list) = read.integrations {
        host.catalogs_mut().insert_integrations(&server, dir, list);
    }
    if let Some(p) = &read.providers {
        host.catalogs_mut().insert_providers(&server, dir, parse_providers(p));
        crate::picker_reads::seed(host, PickerList::Providers, dir, p);
    }
    if let Some(m) = &read.models {
        crate::picker_reads::seed(host, PickerList::Models, dir, m);
    }
    if let Some(agents) = &read.agents {
        crate::picker_reads::seed(host, PickerList::Agents, dir, agents);
    }
    tx.instant();
    crate::catalogs_changed(host, tx);
    host.on_models_changed(tx);
    ok
}