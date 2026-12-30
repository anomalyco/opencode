//! Off-thread local-sidecar `/api/plugin` + `/api/plugin/gui` fetching, required home-directory
//! scoping, `sources::read` snapshot loading, provenance formatting, and stateless deterministic
//! ID collision resolution over the complete fetched set.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use opencode_kit::async_task::sleep_async;
use opencode_kit::client::{PluginEndpoint, Server};
use opencode_kit::model::{PluginInfo, PluginSource, PluginState};
use opencode_kit::path::same_directory_key;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::{WireError, WireKind};
use opencode_plugin_runtime::sidecar_gui::{
    PackageReloadRequest, SidecarGuiContent, SidecarGuiEffect, SidecarGuiEntry, SidecarGuiEvent,
    SidecarGuiMachine, SidecarGuiState,
};
use opencode_plugin_runtime::sources::Found;
use opencode_plugin_spec::Manifest;
use rune_psychoscript::LogLevel;

use super::super::sources_host::PluginSourcesEnv;
use crate::plugin_host::{Origin, Tier, tasks};

pub(super) type CachedBundle = (String, Origin, Manifest, Option<String>);

#[derive(Clone)]
pub(super) struct FetchTag {
    pub(super) server_key: ServerKey,
    pub(super) attempt: u64,
    pub(super) sidecar_gen: u64,
    pub(super) scope_gen: u64,
    pub(super) sidecar_stamp: u64,
}

pub(super) struct FetchRequest {
    pub(super) server: Server,
    pub(super) server_key: ServerKey,
    pub(super) server_label: String,
    pub(super) is_local: bool,
    pub(super) include_files: bool,
    pub(super) include_home: bool,
    pub(super) home_dir: Option<String>,
    pub(super) project_dirs: Vec<String>,
    pub(super) managed: bool,
    pub(super) cached: BTreeMap<String, CachedBundle>,
    pub(super) latest_scope_gen: Arc<AtomicU64>,
    pub(super) tag: FetchTag,
}

#[derive(Clone)]
pub(super) struct FetchedPackage {
    pub(super) entry: SidecarGuiEntry,
    pub(super) found: Found,
    /// Normalized project scope directory key (`same_directory_key`), or `None` for `home_dir`.
    pub(super) project_scope_key: Option<String>,
}

pub(super) enum FetchOutcome {
    Fetched {
        tag: FetchTag,
        packages: Vec<FetchedPackage>,
        failed_dirs: BTreeSet<String>,
        failed_ids: BTreeSet<String>,
        partial_error: Option<String>,
    },
    Superseded { tag: FetchTag, packages: Vec<FetchedPackage> },
    Unsupported { tag: FetchTag },
    Failed { tag: FetchTag, error: String },
}

impl FetchOutcome {
    pub(super) fn tag(&self) -> &FetchTag {
        match self {
            Self::Fetched { tag, .. } | Self::Superseded { tag, .. } | Self::Unsupported { tag } | Self::Failed { tag, .. } => tag,
        }
    }
}

/// Returns `Some(effects)` when `tag` no longer matches the active fetch attempt/generation
/// (empty effects: ignore and keep the latest fetch) or was superseded by `current_scope_gen`
/// (emits `FetchSuperseded` to start the latest fetch without touching the current inventory).
pub(super) fn step_stale_or_superseded(
    machine: &mut SidecarGuiMachine,
    tag: &FetchTag,
    current_scope_gen: u64,
) -> Option<Vec<SidecarGuiEffect>> {
    let active = match machine.state() {
        SidecarGuiState::Fetching {
            attempt,
            sidecar_gen,
            ..
        } => Some((*attempt, *sidecar_gen)),
        _ => None,
    };
    if active != Some((tag.attempt, tag.sidecar_gen)) {
        Some(Vec::new())
    } else if tag.scope_gen != current_scope_gen || tag.sidecar_gen != current_scope_gen {
        Some(machine.step(SidecarGuiEvent::FetchSuperseded {
            attempt: tag.attempt,
            stamp: current_scope_gen,
        }))
    } else {
        None
    }
}

/// Returns the active manual-reload plugin IDs whose exact owner was retained from a failed dir.
pub(super) fn retained_reload_ids(
    state: &SidecarGuiState,
    mut matches_retained: impl FnMut(&str, &PackageReloadRequest) -> bool,
) -> BTreeSet<String> {
    let SidecarGuiState::Fetching { active_reloads, .. } = state else {
        return BTreeSet::new();
    };
    active_reloads
        .iter()
        .filter(|(id, req)| matches_retained(id, req))
        .map(|(id, _)| id.clone())
        .collect()
}

/// Resolved, immutable snapshot of one `Tier::Package` plugin after deterministic collision
/// resolution across the full sidecar inventory.
#[derive(Clone)]
pub(super) struct PackageSnapshot {
    pub(super) server_id: String,
    pub(super) manifest: Manifest,
    pub(super) origin: Origin,
    pub(super) error: Option<String>,
    pub(super) hash: Option<String>,
    pub(super) options: Arc<serde_json::Value>,
    pub(super) provenance: String,
    pub(super) server: Option<String>,
}

impl PackageSnapshot {
    pub(super) fn into_found(&self) -> Found {
        Found {
            manifest: self.manifest.clone(),
            origin: self.origin.clone(),
            tier: Tier::Package,
            error: self.error.clone(),
            hash: self.hash.clone(),
            options: Some((*self.options).clone()),
            provenance: Some(self.provenance.clone()),
            server: self.server.clone(),
        }
    }

    pub(super) fn same_content(&self, other: &Self) -> bool {
        self.server == other.server
            && self.server_id == other.server_id
            && self.provenance == other.provenance
            && self.error == other.error
            && self.hash == other.hash
            && self.origin.dir() == other.origin.dir()
            && self.manifest.id == other.manifest.id
            && self.manifest.version == other.manifest.version
            && self.manifest.entry == other.manifest.entry
            && self.manifest.app == other.manifest.app
            && self.manifest.capabilities == other.manifest.capabilities
            && *self.options == *other.options
    }

    pub(super) fn only_options_changed(&self, other: &Self) -> bool {
        self.server == other.server
            && self.server_id == other.server_id
            && self.error == other.error
            && self.error.is_none()
            && self.hash == other.hash
            && self.origin.dir() == other.origin.dir()
            && self.manifest.id == other.manifest.id
            && self.manifest.version == other.manifest.version
            && self.manifest.entry == other.manifest.entry
            && self.manifest.app == other.manifest.app
            && self.manifest.capabilities == other.manifest.capabilities
            && *self.options != *other.options
    }
}

static PENDING_FLAG: AtomicBool = AtomicBool::new(false);
static PENDING_OUTCOMES: OnceLock<Mutex<Vec<FetchOutcome>>> = OnceLock::new();

fn outcomes_queue() -> &'static Mutex<Vec<FetchOutcome>> {
    PENDING_OUTCOMES.get_or_init(|| Mutex::new(Vec::new()))
}

#[inline]
pub(super) fn has_pending_outcomes() -> bool {
    PENDING_FLAG.load(Ordering::Acquire)
}

fn push_outcome(outcome: FetchOutcome, waker: Option<&rune::Waker>, wake_all_windows: fn()) {
    {
        let mut q = outcomes_queue().lock().unwrap_or_else(|e| e.into_inner());
        q.push(outcome);
        PENDING_FLAG.store(true, Ordering::Release);
    }
    if let Some(w) = waker {
        w();
    }
    wake_all_windows();
}

pub(super) fn take_outcomes() -> Vec<FetchOutcome> {
    if !PENDING_FLAG.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut q = outcomes_queue().lock().unwrap_or_else(|e| e.into_inner());
    let out = std::mem::take(&mut *q);
    PENDING_FLAG.store(false, Ordering::Release);
    out
}

/// Resolves a required absolute user home directory for global-only sidecar discovery.
/// Returns `None` if unavailable so discovery never falls back to an unscoped `dir: None`
/// request that could leak an adopted daemon's working-directory `.opencode/opencode.json`.
pub(super) fn require_home_dir(env: PluginSourcesEnv) -> Option<String> {
    let home = (env.home_dir)();
    let trimmed = home.trim();
    if trimmed.is_empty() || !Path::new(trimmed).is_absolute() {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Tracks the active local-sidecar directories contributed by each live window so the
/// process-wide coordinator merges them into a single sorted, deduplicated set with a strictly
/// monotonic generation counter (preventing sibling windows on different projects from
/// ping-ponging `SidecarGuiMachine`).
#[derive(Default)]
pub(super) struct ScopeTracker {
    scope_gen: u64,
    shared_gen: Arc<AtomicU64>,
    last_sidecar_stamp: Option<u64>,
    window_dirs: BTreeMap<u64, Vec<String>>,
    active_dirs: Vec<String>,
    active_keys: BTreeSet<String>,
}

impl ScopeTracker {
    pub(super) fn set_window_dirs(&mut self, window_id: u64, dirs: Vec<String>) {
        let changed = if dirs.is_empty() {
            self.window_dirs.remove(&window_id).is_some()
        } else if self.window_dirs.get(&window_id) == Some(&dirs) {
            false
        } else {
            self.window_dirs.insert(window_id, dirs);
            true
        };
        if changed {
            self.rebuild_active_dirs();
        }
    }

    pub(super) fn remove_window(&mut self, window_id: u64) {
        if self.window_dirs.remove(&window_id).is_some() {
            self.rebuild_active_dirs();
        }
    }

    pub(super) fn stamp_if_unchanged(&self, raw: u64) -> Option<u64> {
        (self.last_sidecar_stamp == Some(raw)).then_some(self.scope_gen)
    }

    pub(super) fn latest_gen(&self) -> Arc<AtomicU64> { Arc::clone(&self.shared_gen) }

    pub(super) fn sidecar_stamp(&self) -> Option<u64> { self.last_sidecar_stamp }

    pub(super) fn sync_sidecar_stamp(&mut self, raw: u64) -> u64 {
        if self.last_sidecar_stamp != Some(raw) {
            self.last_sidecar_stamp = Some(raw);
            self.scope_gen = self.scope_gen.wrapping_add(1).max(1);
            self.shared_gen.store(self.scope_gen, Ordering::Release);
        }
        self.scope_gen
    }

    pub(super) fn active_dirs(&self) -> &[String] { &self.active_dirs }
    pub(super) fn snapshot(&self) -> (Vec<String>, u64) { (self.active_dirs.clone(), self.scope_gen) }

    pub(super) fn contains_dir_key(&self, key: &str) -> bool {
        self.active_keys.contains(key)
    }

    fn rebuild_active_dirs(&mut self) {
        let mut by_key: BTreeMap<String, String> = BTreeMap::new();
        for dirs in self.window_dirs.values() {
            for d in dirs {
                by_key
                    .entry(same_directory_key(d))
                    .or_insert_with(|| d.clone());
            }
        }
        let next_keys: BTreeSet<String> = by_key.keys().cloned().collect();
        let next: Vec<String> = by_key.into_values().collect();
        if next != self.active_dirs || next_keys != self.active_keys {
            self.active_dirs = next;
            self.active_keys = next_keys;
            self.scope_gen = self.scope_gen.wrapping_add(1).max(1);
            self.shared_gen.store(self.scope_gen, Ordering::Release);
        }
    }
}

/// Preserves previously fetched packages whose normalized project scope directory failed during
/// this fetch and remains in the active scope, while letting packages from dropped or
/// successfully scanned directories be removed. Returns the retained `server_id`s.
pub(super) fn retain_failed_scope_packages(
    packages: &mut Vec<FetchedPackage>,
    prev_fetched: &BTreeMap<String, FetchedPackage>,
    failed_dirs: &BTreeSet<String>,
    failed_ids: &BTreeSet<String>,
    scopes: &ScopeTracker,
) -> BTreeSet<String> {
    let seen: BTreeSet<String> = packages.iter().map(|p| p.entry.server_id.clone()).collect();
    let mut retained = BTreeSet::new();
    for (sid, prev) in prev_fetched {
        if !seen.contains(sid)
            && (failed_ids.contains(sid)
                || prev
                    .project_scope_key
                    .as_deref()
                    .is_some_and(|key| failed_dirs.contains(key) && scopes.contains_dir_key(key)))
        {
            retained.insert(sid.clone());
            packages.push(prev.clone());
        }
    }
    retained
}

/// Shared off-thread backoff budget for cold managed-sidecar locations whose initial
/// `GET /api/plugin` returns empty before server-side plugin activation populates `inventory`
/// (3.1 s total max across `home_dir` and all project directories in one fetch).
const EMPTY_INVENTORY_DELAYS_MS: [u64; 5] = [100, 200, 400, 800, 1_600];

async fn list_plugins_ready(
    server: &Server,
    dir: Option<&str>,
    retry_idx: &mut usize,
) -> Result<PluginEndpoint<Vec<PluginInfo>>, WireError> {
    let mut res = server.list_plugins(dir).await;
    while *retry_idx < EMPTY_INVENTORY_DELAYS_MS.len() {
        if !matches!(&res, Ok(PluginEndpoint::Supported(list)) if list.is_empty()) {
            return res;
        }
        let delay_ms = EMPTY_INVENTORY_DELAYS_MS[*retry_idx];
        *retry_idx += 1;
        sleep_async(Duration::from_millis(delay_ms)).await;
        res = server.list_plugins(dir).await;
    }
    res
}

pub(super) fn spawn_fetch(req: FetchRequest, waker: Option<rune::Waker>, wake_all_windows: fn()) {
    tasks::run_async(async move {
        let outcome = fetch_on_worker(req).await;
        push_outcome(outcome, waker.as_ref(), wake_all_windows);
    });
}

async fn fetch_on_worker(req: FetchRequest) -> FetchOutcome {
    let FetchRequest { server, server_key, server_label, is_local, include_files, include_home, home_dir, project_dirs, managed, cached, latest_scope_gen, tag } = req;
    let mut retry_idx = if managed { 0 } else { EMPTY_INVENTORY_DELAYS_MS.len() };
    let plugins = if !include_home { Vec::new() } else { match list_plugins_ready(&server, home_dir.as_deref(), &mut retry_idx).await {
        Ok(PluginEndpoint::Supported(list)) => list,
        Ok(PluginEndpoint::Unsupported) => return FetchOutcome::Unsupported { tag },
        Err(err) => return FetchOutcome::Failed { tag, error: err.to_string() },
    } };
    // Collect active GUI plugin candidates starting with `home_dir`, then active local-sidecar
    // directories (routed session/draft and busy tabs, always absolute and never `None`).
    // Deduplicate by `server_id` first (home wins over duplicate) and by canonical `desc.directory`
    // once fetched.
    let mut candidates: Vec<(String, Option<String>, String)> = plugins
        .iter()
        .filter(|p| p.features.gui && matches!(p.state, PluginState::Active))
        .filter_map(|p| {
            let id = p.id.as_deref().filter(|s| !s.is_empty())?;
            Some((id.to_owned(), home_dir.clone(), format_provenance(p, id)))
        })
        .collect();
    let mut failed_dirs: BTreeSet<String> = BTreeSet::new();
    let mut failed_ids: BTreeSet<String> = BTreeSet::new();
    let mut first_error: Option<String> = None;
    for dir in project_dirs.iter().take(64) {
        if latest_scope_gen.load(Ordering::Acquire) != tag.scope_gen {
            return FetchOutcome::Superseded { tag, packages: Vec::new() };
        }
        let list = match list_plugins_ready(&server, Some(dir.as_str()), &mut retry_idx).await {
            Ok(PluginEndpoint::Supported(list)) => list,
            Ok(PluginEndpoint::Unsupported) => continue,
            Err(err) => {
                failed_dirs.insert(same_directory_key(dir));
                first_error.get_or_insert_with(|| format!("GET /api/plugin ({dir}): {err}"));
                continue;
            }
        };
        for p in list.iter().filter(|p| p.features.gui && matches!(p.state, PluginState::Active)) {
            let Some(id) = p.id.as_deref().filter(|s| !s.is_empty()) else { continue };
            if candidates.iter().any(|(seen, _, _)| seen == id) {
                continue;
            }
            candidates.push((
                id.to_owned(),
                Some(dir.clone()),
                format!("{} · project ({dir})", format_provenance(p, id)),
            ));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.dedup_by(|a, b| a.0 == b.0);

    let mut seen_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut packages = Vec::with_capacity(candidates.len());
    for (server_id, scope_dir, base_prov) in candidates {
        if latest_scope_gen.load(Ordering::Acquire) != tag.scope_gen {
            return FetchOutcome::Superseded { tag, packages };
        }
        let is_home = scope_dir == home_dir;
        let provenance = if is_local { base_prov } else { format!("{base_prov} · {server_label}") };
        match server.plugin_gui(scope_dir.as_deref(), &server_id).await {
            Ok(PluginEndpoint::Unsupported) if is_home => return FetchOutcome::Unsupported { tag },
            Ok(PluginEndpoint::Unsupported | PluginEndpoint::Supported(None)) => continue,
            Ok(PluginEndpoint::Supported(Some(desc))) => {
                let prev_hit = cached.get(&server_id).filter(|(r, ..)| *r == desc.revision);
                let (files, files_error) = if include_files && prev_hit.is_none() {
                    match server.plugin_gui_bundle(scope_dir.as_deref(), &server_id).await {
                        Ok(PluginEndpoint::Supported(None)) => continue,
                        Ok(PluginEndpoint::Unsupported) => (Vec::new(), Some("Server does not support GUI plugin bundles (upgrade server)".to_owned())),
                        Ok(PluginEndpoint::Supported(Some(raw))) => (raw.into_iter().filter_map(|(p, b)| String::from_utf8(b).ok().map(|s| (p, s))).collect(), None),
                        Err(err) if matches!(err.kind, WireKind::Status { status: 400, .. } | WireKind::Shape(_)) => (Vec::new(), Some(err.to_string())),
                        Err(err) => {
                            let label = scope_dir.as_deref().unwrap_or_default();
                            if !is_home { failed_dirs.insert(same_directory_key(label)); first_error.get_or_insert_with(|| format!("GET gui/bundle ({server_id}, {label}): {err}")); continue; }
                            failed_ids.insert(server_id.clone());
                            first_error.get_or_insert_with(|| format!("GET gui/bundle ({server_id}): {err}"));
                            if cached.contains_key(&server_id) { continue; }
                            (Vec::new(), Some(err.to_string()))
                        }
                    }
                } else { (Vec::new(), None) };
                let (canon, found) = load_descriptor(&server_id, &provenance, &server_key, &server.base, include_files, &desc.directory, files, files_error, prev_hit, &desc.options);
                if !seen_dirs.insert(canon) {
                    continue;
                }
                let content = match &found.error {
                    Some(err) => SidecarGuiContent::Unreadable { error: err.clone() },
                    None => SidecarGuiContent::Ready {
                        manifest_id: found.manifest.id.clone(),
                        content_hash: found
                            .hash
                            .clone()
                            .unwrap_or_else(|| found.origin.content_hash()),
                    },
                };
                packages.push(FetchedPackage {
                    entry: SidecarGuiEntry {
                        server_id,
                        provenance,
                        directory: desc.directory,
                        manifest: desc.manifest,
                        revision: desc.revision,
                        options: desc.options,
                        content,
                    },
                    found,
                    project_scope_key: (!is_home).then(|| scope_dir.as_deref().map(same_directory_key)).flatten(),
                });
            }
            Err(err) => {
                if !is_home {
                    let label = scope_dir.as_deref().unwrap_or_default();
                    failed_dirs.insert(same_directory_key(label));
                    first_error.get_or_insert_with(|| {
                        format!("GET /api/plugin/gui ({server_id}, {label}): {err}")
                    });
                    continue;
                }
                let msg = format!("GET /api/plugin/gui ({server_id}): {err}");
                failed_ids.insert(server_id.clone());
                first_error.get_or_insert_with(|| msg.clone());
                if include_files && !cached.contains_key(&server_id) {
                    let (_, found) = load_descriptor(&server_id, &provenance, &server_key, &server.base, true, &server_id, Vec::new(), Some(err.to_string()), None, &serde_json::Value::Null);
                    packages.push(FetchedPackage {
                        entry: SidecarGuiEntry { server_id, provenance, directory: String::new(), manifest: String::new(), revision: String::new(), options: serde_json::Value::Null, content: SidecarGuiContent::Unreadable { error: err.to_string() } },
                        found,
                        project_scope_key: None,
                    });
                }
                continue;
            }
        }
    }
    let partial_error = first_error.map(|first| {
        let extra = failed_dirs.len().saturating_add(failed_ids.len()).saturating_sub(1);
        if extra == 0 { first } else { format!("{first} (+{extra} more)") }
    });
    FetchOutcome::Fetched {
        tag,
        packages,
        failed_dirs,
        failed_ids,
        partial_error,
    }
}

fn format_provenance(info: &PluginInfo, server_id: &str) -> String {
    match &info.source {
        PluginSource::Package {
            target, version, ..
        } => {
            let base = if target.is_empty() { server_id } else { target.as_str() };
            match version.as_deref().filter(|v| !v.is_empty()) {
                Some(v) if !base.ends_with(&format!("@{v}")) => format!("{base}@{v}"),
                _ => base.to_owned(),
            }
        }
        PluginSource::Local { path } if !path.is_empty() => format!("{server_id} ({path})"),
        _ => server_id.to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn load_descriptor(
    server_id: &str,
    provenance: &str,
    server_key: &ServerKey,
    server_base: &str,
    include_files: bool,
    directory: &str,
    files: Vec<(String, String)>,
    files_error: Option<String>,
    prev_hit: Option<&CachedBundle>,
    options: &serde_json::Value,
) -> (PathBuf, Found) {
    #[cfg(not(target_arch = "wasm32"))]
    if !include_files {
        let canon = std::fs::canonicalize(directory).unwrap_or_else(|_| PathBuf::from(directory));
        return (canon, read_package_folder(server_id, provenance, Path::new(directory), options));
    }
    let _ = include_files;
    // Key remote `--server` / web host targets by their URL rather than `"sidecar"` so trust
    // records never collide across different `--server` hosts sharing one SQLite store.
    let origin_id = if server_key.is_sidecar() { server_base } else { server_key.as_str() }.trim_end_matches('/');
    let dir = PathBuf::from(format!("{origin_id}/{}", directory.trim_start_matches(['/', '\\'])));
    let err = files_error.or_else(|| (files.is_empty() && prev_hit.is_none()).then(|| {
        "Server did not return GUI plugin files (upgrade server to support web/remote GUI plugins)".to_owned()
    }));
    let mut found = if let Some(error) = err {
        Found {
            manifest: opencode_plugin_runtime::sources::placeholder_manifest(&sanitize_id(server_id), server_id),
            origin: Origin::Dir { dir: dir.clone(), files: Arc::from([]) },
            tier: Tier::Package, error: Some(error), hash: None, options: None, provenance: None, server: None,
        }
    } else if files.is_empty() && let Some((_, origin, manifest, hash)) = prev_hit {
        Found {
            manifest: manifest.clone(), origin: origin.clone(), tier: Tier::Package,
            error: None, hash: hash.clone(), options: None, provenance: None, server: None,
        }
    } else {
        opencode_plugin_runtime::sources::from_files(Tier::Package, dir.clone(), files, &sanitize_id(server_id))
    };
    if found.error.is_none() && found.tier.needs_trust() {
        found.hash = Some(found.origin.content_hash());
    }
    found.options = Some(options.clone());
    found.provenance = Some(provenance.to_owned());
    found.server = Some(origin_id.to_owned());
    (dir, found)
}

#[cfg(not(target_arch = "wasm32"))]
fn read_package_folder(server_id: &str, provenance: &str, dir: &Path, options: &serde_json::Value) -> Found {
    let mut found = opencode_plugin_runtime::sources::read(Tier::Package, dir).unwrap_or_else(|| Found {
        manifest: opencode_plugin_runtime::sources::placeholder_manifest(&sanitize_id(server_id), server_id),
        origin: Origin::Dir { dir: dir.to_owned(), files: Arc::from([]) },
        tier: Tier::Package,
        error: Some("plugin.toml is missing in ./gui-experimental directory".to_owned()),
        hash: None, options: None, provenance: None, server: None,
    });
    if found.error.is_none() && found.tier.needs_trust() { found.hash = Some(found.origin.content_hash()); }
    found.options = Some(options.clone());
    found.provenance = Some(provenance.to_owned());
    found
}

fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() || !trimmed.starts_with(|c: char| c.is_ascii_lowercase()) {
        format!("pkg-{trimmed}")
    } else {
        trimmed.chars().take(64).collect()
    }
}

const MAX_MANIFEST_ID_LEN: usize = 64;

fn alloc_refusal_id(
    server_id: &str,
    claimed_real: &BTreeMap<String, String>,
    reserved_refusals: &mut BTreeSet<String>,
    is_builtin_id: fn(&str) -> bool,
) -> String {
    let prefix = "pkg-conflict-";
    let slug = sanitize_id(server_id);
    let max_slug = MAX_MANIFEST_ID_LEN - prefix.len();
    let trimmed_slug = slug
        .chars()
        .take(max_slug)
        .collect::<String>()
        .trim_end_matches('-')
        .to_owned();
    let base = if trimmed_slug.is_empty() {
        format!("{prefix}plugin")
    } else {
        format!("{prefix}{trimmed_slug}")
    };
    let is_free = |cand: &str, real: &BTreeMap<String, String>, refused: &BTreeSet<String>| {
        !real.contains_key(cand)
            && !refused.contains(cand)
            && cand != "opencode"
            && !is_builtin_id(cand)
    };
    if is_free(&base, claimed_real, reserved_refusals) {
        reserved_refusals.insert(base.clone());
        return base;
    }
    for n in 2usize.. {
        let suffix = format!("-{n}");
        let keep = MAX_MANIFEST_ID_LEN.saturating_sub(suffix.len());
        let stem = base
            .chars()
            .take(keep)
            .collect::<String>()
            .trim_end_matches('-')
            .to_owned();
        let candidate = format!("{stem}{suffix}");
        if is_free(&candidate, claimed_real, reserved_refusals) {
            reserved_refusals.insert(candidate.clone());
            return candidate;
        }
    }
    base
}

/// Resolves plugin ID ownership deterministically from the complete current fetched set in
/// sorted `server_id` order (completely independent of discovery history).
///
/// Pass 1 reserves every valid real manifest ID across the complete inventory; Pass 2 allocates
/// unique refusal IDs (strictly within the 64-byte manifest ID limit) against that full reserved
/// set and previously allocated refusal IDs so a later valid package can never collide with or
/// overwrite an earlier refusal ID.
pub(super) fn resolve_packages(
    fetched: &BTreeMap<String, FetchedPackage>,
    log_conflicts: bool,
    env: PluginSourcesEnv,
) -> BTreeMap<String, PackageSnapshot> {
    // Pass 1: reserve every valid, non-builtin real manifest ID across the entire set.
    let mut claimed_real: BTreeMap<String, String> = BTreeMap::new();
    for (server_id, pkg) in fetched {
        if pkg.found.error.is_some() {
            continue;
        }
        let raw_id = pkg.found.manifest.id.as_str();
        if raw_id == "opencode" || (env.is_builtin_id)(raw_id) {
            continue;
        }
        claimed_real
            .entry(raw_id.to_owned())
            .or_insert_with(|| server_id.clone());
    }

    // Pass 2: build resolved entries and allocate conflict-free refusal IDs against `claimed_real`.
    let mut reserved_refusals: BTreeSet<String> = BTreeSet::new();
    let mut resolved: BTreeMap<String, PackageSnapshot> = BTreeMap::new();

    for (server_id, pkg) in fetched {
        let found = &pkg.found;
        let entry = &pkg.entry;
        let raw_id = found.manifest.id.as_str();
        let is_builtin = raw_id == "opencode" || (env.is_builtin_id)(raw_id);

        let (plugin_id, manifest, error, hash) = if let Some(ref read_err) = found.error {
            let cid = alloc_refusal_id(
                server_id,
                &claimed_real,
                &mut reserved_refusals,
                env.is_builtin_id,
            );
            let mut m = found.manifest.clone();
            m.id = cid.clone();
            (cid, m, Some(read_err.clone()), None)
        } else if is_builtin {
            let cid = alloc_refusal_id(
                server_id,
                &claimed_real,
                &mut reserved_refusals,
                env.is_builtin_id,
            );
            let msg = format!(
                "Package {} declared id {:?}, which conflicts with a built-in plugin",
                entry.provenance, raw_id
            );
            if log_conflicts {
                (env.console_push)(&cid, LogLevel::Error, &msg);
            }
            let mut m = found.manifest.clone();
            m.id = cid.clone();
            (cid, m, Some(msg), None)
        } else if let Some(owner) = claimed_real
            .get(raw_id)
            .filter(|owner| owner.as_str() != server_id.as_str())
        {
            let cid = alloc_refusal_id(
                server_id,
                &claimed_real,
                &mut reserved_refusals,
                env.is_builtin_id,
            );
            let msg = format!(
                "Package {} declared duplicate id {:?} (already claimed by {owner})",
                entry.provenance, raw_id
            );
            if log_conflicts {
                (env.console_push)(&cid, LogLevel::Error, &msg);
            }
            let mut m = found.manifest.clone();
            m.id = cid.clone();
            (cid, m, Some(msg), None)
        } else {
            (
                raw_id.to_owned(),
                found.manifest.clone(),
                None,
                found.hash.clone(),
            )
        };

        let options = Arc::new(
            found
                .options
                .clone()
                .unwrap_or_else(|| serde_json::Value::Object(Default::default())),
        );
        let provenance = found
            .provenance
            .clone()
            .unwrap_or_else(|| entry.provenance.clone());
        resolved.insert(
            plugin_id,
            PackageSnapshot {
                server_id: server_id.clone(),
                manifest,
                origin: found.origin.clone(),
                error,
                hash,
                options,
                provenance,
                server: found.server.clone(),
            },
        );
    }

    resolved
}