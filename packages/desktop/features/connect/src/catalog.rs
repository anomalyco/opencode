//! The integrations and providers the connect dialog and Settings read, by location (Desktop's
//! `useIntegrations` and `useProviders`): `/api/integration` and `/api/provider` per folder, the
//! server's default one under `""`. A sync reads them again with the model list, which the
//! composer's pickers take too.

mod decode;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::integration::Integration;
use opencode_kit::path::{same as same_path, trim as trim_path};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use crate::picker_reads::{MAX_LOCATIONS, PreparsedCatalog, ResolvedStaged};
use crate::{ConnectHost, ConnectJob, ConnectRequest, PickerList};

pub use decode::parse_providers;
pub(crate) use decode::{read_integrations_array, read_providers_array};

/// A provider the server runs (`/api/provider`).
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    /// The integration that connects it, where that isn't its own id (Console's providers).
    pub integration: Option<String>,
}

struct SlotEntry<T> {
    list: Arc<[T]>,
    rev: u64,
}

struct ServerSlots<T> {
    rev: u64,
    entries: HashMap<String, SlotEntry<T>>,
}

impl<T> Default for ServerSlots<T> {
    fn default() -> Self {
        Self { rev: 0, entries: HashMap::new() }
    }
}

impl<T> ServerSlots<T> {
    fn get(&self, dir: Option<&str>) -> Option<&[T]> {
        let key = dir.unwrap_or_default();
        self.entries
            .get(key)
            .or_else(|| (!key.is_empty()).then(|| self.entries.get("")).flatten())
            .map(|e| e.list.as_ref())
    }

    fn contains_exact(&self, dir: Option<&str>) -> bool {
        self.entries.contains_key(dir.unwrap_or_default())
    }

    /// Evicts all non-protected entries sharing the oldest `rev` so `(dir, canon)` pairs stored
    /// together are never half-evicted in arbitrary `HashMap` iteration order.
    fn evict_if_full(&mut self, keep_a: &str, keep_b: Option<&str>, evicted: &mut Vec<String>) {
        while self.entries.len() >= MAX_LOCATIONS {
            let min_rev = self
                .entries
                .iter()
                .filter(|(k, _)| {
                    !k.is_empty() && k.as_str() != keep_a && keep_b != Some(k.as_str())
                })
                .map(|(_, e)| e.rev)
                .min();
            let Some(min_rev) = min_rev else { break };
            let start = evicted.len();
            self.entries.retain(|k, e| {
                let drop_it = !k.is_empty()
                    && k.as_str() != keep_a
                    && keep_b != Some(k.as_str())
                    && e.rev == min_rev;
                if drop_it {
                    evicted.push(k.clone());
                }
                !drop_it
            });
            evicted[start..].sort_unstable();
        }
    }

    fn put(&mut self, primary: &str, alias: Option<&str>, shared: Arc<[T]>) -> Vec<String> {
        self.rev = self.rev.wrapping_add(1);
        let rev = self.rev;
        let alias = alias.filter(|c| !c.is_empty() && *c != primary);
        let mut evicted = Vec::new();
        if let Some(canon) = alias {
            if let Some(slot) = self.entries.get_mut(canon) {
                *slot = SlotEntry { list: Arc::clone(&shared), rev };
            } else {
                self.evict_if_full(primary, Some(canon), &mut evicted);
                self.entries.insert(canon.to_owned(), SlotEntry { list: Arc::clone(&shared), rev });
            }
        }
        if let Some(slot) = self.entries.get_mut(primary) {
            *slot = SlotEntry { list: shared, rev };
        } else {
            self.evict_if_full(primary, alias, &mut evicted);
            self.entries.insert(primary.to_owned(), SlotEntry { list: shared, rev });
        }
        evicted
    }
}

/// Reuses an existing `Arc<[T]>` across all servers and locations when the parsed slice matches
/// exactly, skipping duplicate `Arc` pointers so shared slots are compared only once.
fn dedup_arc<T: PartialEq>(servers: &FxHashMap<ServerKey, ServerSlots<T>>, list: Vec<T>) -> Arc<[T]> {
    let slice = list.as_slice();
    let mut seen: Vec<&Arc<[T]>> = Vec::new();
    for slots in servers.values() {
        for entry in slots.entries.values() {
            if entry.list.len() != slice.len() {
                continue;
            }
            if seen.iter().any(|s| Arc::ptr_eq(s, &entry.list)) {
                continue;
            }
            if entry.list.as_ref() == slice {
                return Arc::clone(&entry.list);
            }
            seen.push(&entry.list);
        }
    }
    Arc::from(list)
}

/// Process-wide weak intern table deduplicating identical `Arc<Integration>` items across all
/// connected servers and windows (unconnected built-in integrations are stored once instead of N×).
static GLOBAL_INTEGRATIONS: OnceLock<Mutex<HashMap<String, Vec<Weak<Integration>>>>> = OnceLock::new();

fn global_integrations() -> &'static Mutex<HashMap<String, Vec<Weak<Integration>>>> {
    GLOBAL_INTEGRATIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn intern_integrations(list: Vec<Integration>) -> Vec<Arc<Integration>> {
    if list.is_empty() {
        return Vec::new();
    }
    let mut table = global_integrations().lock().unwrap_or_else(PoisonError::into_inner);
    let mut inserted_any = false;
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        if let Some(bucket) = table.get_mut(&item.id) {
            let mut found = None;
            bucket.retain(|w| match w.upgrade() {
                Some(entry) => {
                    if found.is_none() && *entry == item {
                        found = Some(entry);
                    }
                    true
                }
                None => false,
            });
            if let Some(hit) = found {
                out.push(hit);
                continue;
            }
        }
        let key = item.id.clone();
        let entry = Arc::new(item);
        table.entry(key).or_default().push(Arc::downgrade(&entry));
        inserted_any = true;
        out.push(entry);
    }
    if inserted_any {
        table.retain(|_, bucket| {
            bucket.retain(|w| w.strong_count() > 0);
            !bucket.is_empty()
        });
    }
    out
}

fn slots_bytes<T>(
    servers: &FxHashMap<ServerKey, ServerSlots<T>>,
    seen: &mut FxHashSet<usize>,
    mut item_bytes: impl FnMut(&T, &mut FxHashSet<usize>) -> usize,
) -> usize {
    let mut total = 0usize;
    for slots in servers.values() {
        for (k, e) in &slots.entries {
            total = total.saturating_add(k.capacity());
            if !e.list.is_empty() && seen.insert(Arc::as_ptr(&e.list).cast::<()>() as usize) {
                total = total.saturating_add(e.list.len().saturating_mul(std::mem::size_of::<T>()));
                for item in e.list.iter() {
                    total = total.saturating_add(item_bytes(item, seen));
                }
            }
        }
    }
    total
}

fn store_shared<T: PartialEq>(
    servers: &mut FxHashMap<ServerKey, ServerSlots<T>>,
    server: &ServerKey,
    dir: Option<&str>,
    canon: Option<&str>,
    list: Vec<T>,
) -> Vec<String> {
    let shared = dedup_arc(servers, list);
    let primary = dir.unwrap_or_default();
    let slots = match servers.get_mut(server) {
        Some(s) => s,
        None => servers.entry(server.clone()).or_default(),
    };
    slots.put(primary, canon, shared)
}

fn lookup_peer<'a, T>(
    servers: &'a FxHashMap<ServerKey, ServerSlots<T>>,
    server: &ServerKey,
    dir: Option<&str>,
    same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
) -> Option<&'a [T]> {
    if let Some(list) = servers.get(server).and_then(|s| s.get(dir)) {
        return Some(list);
    }
    servers
        .iter()
        .filter(|(k, _)| *k != server && same_peer(k, server))
        .find_map(|(_, s)| s.get(dir))
}

#[derive(Default)]
pub struct Catalogs {
    integrations: FxHashMap<ServerKey, ServerSlots<Arc<Integration>>>,
    providers: FxHashMap<ServerKey, ServerSlots<ProviderInfo>>,
}

impl Catalogs {
    /// The integrations at `(server, dir)` (falling back to `server`'s own default slot `""`
    /// when `dir` is not yet cached, never another server's).
    pub fn integrations(&self, server: &ServerKey, dir: Option<&str>) -> Option<&[Arc<Integration>]> {
        self.integrations.get(server)?.get(dir)
    }

    /// Like [`Self::integrations`], falling back to another cached key matching `same_peer` when
    /// `server` has no entry (such as aliased `wasm32` peer keys).
    pub fn integrations_matching(
        &self,
        server: &ServerKey,
        dir: Option<&str>,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> Option<&[Arc<Integration>]> {
        lookup_peer(&self.integrations, server, dir, same_peer)
    }

    /// Whether `server` holds a cached integrations slot specifically for `dir` (no `""` fallback).
    pub fn has_exact_integrations(&self, server: &ServerKey, dir: Option<&str>) -> bool {
        self.integrations.get(server).is_some_and(|s| s.contains_exact(dir))
    }

    pub fn integration_of(&self, server: &ServerKey, dir: Option<&str>, id: &str) -> Option<&Integration> {
        self.integrations(server, dir)?.iter().find(|i| i.id == id).map(Arc::as_ref)
    }

    /// The providers `server` runs at `dir` (falling back to `server`'s own default slot `""`
    /// when `dir` is not yet cached, never another server's).
    pub fn provider_infos(&self, server: &ServerKey, dir: Option<&str>) -> Option<&[ProviderInfo]> {
        self.providers.get(server)?.get(dir)
    }

    /// Like [`Self::provider_infos`], falling back to another cached key matching `same_peer` when
    /// `server` has no entry (such as aliased `wasm32` peer keys).
    pub fn provider_infos_matching(
        &self,
        server: &ServerKey,
        dir: Option<&str>,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> Option<&[ProviderInfo]> {
        lookup_peer(&self.providers, server, dir, same_peer)
    }

    /// Puts a scene's integrations and providers in `server`'s default slot, as a sync would.
    pub fn seed(&mut self, server: &ServerKey, integrations: Vec<Integration>, providers: Vec<ProviderInfo>) {
        let _ = store_shared(&mut self.integrations, server, None, None, intern_integrations(integrations));
        let _ = store_shared(&mut self.providers, server, None, None, providers);
    }

    /// Stores `list` under `dir` (or `""` when `None`) and optional canonical alias `canon`,
    /// interning individual `Arc<Integration>` items across servers/windows and deduplicating
    /// identical slices. Returns any directory keys evicted to satisfy `MAX_LOCATIONS`.
    pub(crate) fn store_integrations(
        &mut self,
        server: &ServerKey,
        dir: Option<&str>,
        canon: Option<&str>,
        list: Vec<Integration>,
    ) -> Vec<String> {
        store_shared(&mut self.integrations, server, dir, canon, intern_integrations(list))
    }

    /// Stores already-interned `Arc<Integration>` items under `dir` (or `""` when `None`) and
    /// optional canonical alias `canon`, avoiding UI-thread re-interning on streamed reads.
    pub(crate) fn store_interned_integrations(
        &mut self,
        server: &ServerKey,
        dir: Option<&str>,
        canon: Option<&str>,
        list: Vec<Arc<Integration>>,
    ) -> Vec<String> {
        store_shared(&mut self.integrations, server, dir, canon, list)
    }

    /// Stores `list` under `dir` (or `""` when `None`) and optional canonical alias `canon`,
    /// sharing one `Arc<[ProviderInfo]>` with zero cloning and deduplicating across servers.
    /// Returns any directory keys evicted to satisfy `MAX_LOCATIONS`.
    pub(crate) fn store_providers(
        &mut self,
        server: &ServerKey,
        dir: Option<&str>,
        canon: Option<&str>,
        list: Vec<ProviderInfo>,
    ) -> Vec<String> {
        store_shared(&mut self.providers, server, dir, canon, list)
    }

    /// Approximate heap bytes across cached integrations and providers, deduplicating shared
    /// `Arc<[T]>` slices and shared `Arc<Integration>` items across aliases and servers.
    pub fn estimated_bytes(&self) -> usize {
        let mut seen = FxHashSet::default();
        let integrations = slots_bytes(&self.integrations, &mut seen, |arc, seen| {
            if !seen.insert(Arc::as_ptr(arc).cast::<()>() as usize) {
                return 0;
            }
            let item = arc.as_ref();
            let mut n = std::mem::size_of::<Integration>()
                .saturating_add(item.id.capacity())
                .saturating_add(item.name.capacity())
                .saturating_add(item.source.as_ref().map_or(0, String::capacity))
                .saturating_add(item.status.as_ref().map_or(0, |st| {
                    std::mem::size_of::<opencode_kit::integration::ConnectionStatus>()
                        .saturating_add(st.message.capacity())
                        .saturating_add(st.url.as_ref().map_or(0, String::capacity))
                }));
            for m in &item.methods {
                n = n
                    .saturating_add(std::mem::size_of_val(m))
                    .saturating_add(m.id.as_ref().map_or(0, String::capacity))
                    .saturating_add(m.label.as_ref().map_or(0, String::capacity))
                    .saturating_add(m.form.capacity().saturating_mul(std::mem::size_of::<opencode_kit::integration::Field>()));
            }
            for c in &item.connections {
                n = n
                    .saturating_add(std::mem::size_of_val(c))
                    .saturating_add(c.id.capacity())
                    .saturating_add(c.label.capacity())
                    .saturating_add(c.method.capacity())
                    .saturating_add(c.identity.as_ref().map_or(0, String::capacity));
            }
            n
        });
        let providers = slots_bytes(&self.providers, &mut seen, |p, _| {
            p.id.capacity()
                .saturating_add(p.name.capacity())
                .saturating_add(p.integration.as_ref().map_or(0, String::capacity))
        });
        integrations.saturating_add(providers)
    }

    /// Drops cached integrations and providers for `server` at `dir` (or every slot of `server`
    /// when `dir` is `None`).
    pub fn invalidate(&mut self, server: &ServerKey, dir: Option<&str>) {
        match dir.filter(|d| !d.is_empty()) {
            Some(d) => {
                let same = |k: &str| !k.is_empty() && same_path(trim_path(k), trim_path(d));
                if let Some(s) = self.integrations.get_mut(server) {
                    s.entries.retain(|k, _| !same(k));
                }
                if let Some(s) = self.providers.get_mut(server) {
                    s.entries.retain(|k, _| !same(k));
                }
            }
            None => {
                self.integrations.remove(server);
                self.providers.remove(server);
            }
        }
    }

    /// Drops only the server-default (`""`) integrations and providers slots for `server`,
    /// keeping explicit-directory entries intact.
    pub(crate) fn invalidate_default(&mut self, server: &ServerKey) {
        if let Some(s) = self.integrations.get_mut(server) {
            s.entries.remove("");
        }
        if let Some(s) = self.providers.get_mut(server) {
            s.entries.remove("");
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

/// Result of reloading `/api/provider` and `/api/model` for one location (`chooseGo` in
/// `packages/app/src/session/composer/go-limit-tray.tsx`, `opencode#69823`).
#[derive(Clone, Debug)]
pub struct ProviderModelsRead {
    pub providers: Option<Value>,
    pub models: Option<Value>,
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

/// The integrations at `dir` (the active server's default when none), once read.
pub fn integrations<'a>(host: &'a dyn ConnectHost, dir: Option<&str>) -> Option<&'a [Arc<Integration>]> {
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

/// The integrations for the open Connect dialog's `(server, dir)` (falling back to the active
/// server's default slot when closed), matching equivalent peer keys.
pub fn dialog_integrations(host: &dyn ConnectHost) -> Option<&[Arc<Integration>]> {
    match host.connect().dialog() {
        Some(open) => host.catalogs().integrations_matching(&open.server, open.dir.as_deref(), |a, b| host.same_peer_key(a, b)),
        None => integrations(host, None),
    }
}

/// The integration `id` for the open Connect dialog's `(server, dir)`.
pub fn dialog_integration_of<'a>(host: &'a dyn ConnectHost, id: &str) -> Option<&'a Integration> {
    dialog_integrations(host)?.iter().find(|i| i.id == id).map(Arc::as_ref)
}

/// The providers for the open Connect dialog's `(server, dir)` (falling back to the active
/// server's default slot when closed), matching equivalent peer keys.
pub fn dialog_provider_infos(host: &dyn ConnectHost) -> Option<&[ProviderInfo]> {
    match host.connect().dialog() {
        Some(open) => host.catalogs().provider_infos_matching(&open.server, open.dir.as_deref(), |a, b| host.same_peer_key(a, b)),
        None => provider_infos(host, None),
    }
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
    let server = host.server_key();
    sync_catalogs_on(host, &server, dir);
}

pub(crate) fn sync_catalogs_on(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<String>) {
    sync_catalogs_with_on(host, server, dir, SyncAfter::None);
}

pub(crate) fn sync_catalogs_with_on(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<String>, after: SyncAfter) {
    host.spawn_job_on(server, ConnectJob::Server {
        delay: Duration::ZERO,
        request: ConnectRequest::SyncCatalogs { dir, after },
    });
}

/// Executes the off-thread streaming reads for one catalog sync against `server` without building
/// raw `serde_json::Value` DOMs (`packages/client/src/solid/data.ts:1067`, `packages/protocol/src/groups/model.ts`).
pub(crate) async fn fetch_read(server: &Server, dir: Option<&str>) -> CatalogRead {
    CatalogRead {
        integrations: crate::picker_reads::fetch_integrations(server, dir).await,
        providers: crate::picker_reads::fetch_staged(server, PickerList::Providers, dir).await,
        models: crate::picker_reads::fetch_staged(server, PickerList::Models, dir).await,
        agents: crate::picker_reads::fetch_staged(server, PickerList::Agents, dir).await,
    }
}

fn apply_providers_part(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<&str>, providers: Option<&Value>) -> bool {
    let Some(p) = providers else { return false };
    match crate::picker_reads::take_preparsed(PickerList::Providers, p) {
        ResolvedStaged::Staged(preparsed) => {
            let canon = preparsed.canon.as_deref();
            if let PreparsedCatalog::Providers(items) = preparsed.catalog {
                let evicted = host.catalogs_mut().store_providers(server, dir, canon, items);
                crate::picker_reads::drop_evicted(host, PickerList::Providers, &evicted);
            }
            crate::picker_reads::seed_preparsed(host, PickerList::Providers, dir, preparsed.stored, canon);
            true
        }
        // Expired/evicted ticket: never parse the ticket number as raw JSON (would wipe catalogs).
        ResolvedStaged::LostTicket => false,
        ResolvedStaged::Raw => {
            if !p.is_null() {
                let canon = crate::picker_reads::canonical_dir(Some(p));
                let evicted = host.catalogs_mut().store_providers(server, dir, canon, parse_providers(p));
                crate::picker_reads::drop_evicted(host, PickerList::Providers, &evicted);
                crate::picker_reads::seed(host, PickerList::Providers, dir, p);
            }
            true
        }
    }
}

fn apply_list_part(host: &mut dyn ConnectHost, list: PickerList, dir: Option<&str>, value: Option<&Value>) -> bool {
    let Some(v) = value else { return false };
    match crate::picker_reads::take_preparsed(list, v) {
        ResolvedStaged::Staged(preparsed) => {
            crate::picker_reads::seed_preparsed(host, list, dir, preparsed.stored, preparsed.canon.as_deref());
            true
        }
        ResolvedStaged::LostTicket => false,
        ResolvedStaged::Raw => {
            if !v.is_null() {
                crate::picker_reads::seed(host, list, dir, v);
            }
            true
        }
    }
}

/// Fetches `/api/provider` and `/api/model` off the UI thread for one location (`opencode#69823`).
pub async fn fetch_provider_models(server: &Server, dir: Option<&str>) -> ProviderModelsRead {
    ProviderModelsRead {
        providers: crate::picker_reads::fetch_staged(server, PickerList::Providers, dir).await,
        models: crate::picker_reads::fetch_staged(server, PickerList::Models, dir).await,
    }
}

/// Applies a completed [`ProviderModelsRead`] to the host's catalogs and pickers, returning `true`
/// only when both `/api/provider` and `/api/model` answered (`opencode#69823`).
pub fn apply_provider_models(host: &mut dyn ConnectHost, dir: Option<&str>, read: ProviderModelsRead, tx: &mut Tx) -> bool {
    let server = host.server_key();
    let providers_ok = apply_providers_part(host, &server, dir, read.providers.as_ref());
    let models_ok = apply_list_part(host, PickerList::Models, dir, read.models.as_ref());
    if providers_ok || models_ok {
        tx.instant();
        host.on_catalogs_changed(&server, tx);
        host.on_models_changed(tx);
    }
    providers_ok && models_ok
}

/// Applies one completed [`CatalogRead`] to the host's catalogs and pickers, returning whether
/// every part answered.
pub(crate) fn apply_read(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<&str>, read: CatalogRead, tx: &mut Tx) -> bool {
    let integrations_ok = read.integrations.is_some();
    if let Some(list) = read.integrations {
        let evicted = host.catalogs_mut().store_integrations(server, dir, None, list);
        crate::picker_reads::drop_evicted(host, PickerList::Integrations, &evicted);
    }
    let providers_ok = apply_providers_part(host, server, dir, read.providers.as_ref());
    let models_ok = apply_list_part(host, PickerList::Models, dir, read.models.as_ref());
    let _ = apply_list_part(host, PickerList::Agents, dir, read.agents.as_ref());
    tx.instant();
    host.on_catalogs_changed(server, tx);
    host.on_models_changed(tx);
    integrations_ok && providers_ok && models_ok
}
