//! Off-thread local-sidecar `/api/plugin` + `/api/plugin/gui` fetching, required home-directory
//! scoping, `sources::read` snapshot loading, provenance formatting, and stateless deterministic
//! ID collision resolution over the complete fetched set.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use opencode_kit::async_task::sleep_async;
use opencode_kit::client::{PluginEndpoint, Server};
use opencode_kit::model::{PluginInfo, PluginSource, PluginState};
use opencode_kit::path::same_directory_key;
use opencode_kit::wire_error::WireError;
use opencode_plugin_runtime::sidecar_gui::{
    PackageReloadRequest, SidecarGuiContent, SidecarGuiEffect, SidecarGuiEntry, SidecarGuiEvent,
    SidecarGuiMachine, SidecarGuiState,
};
use opencode_plugin_runtime::sources::Found;
use opencode_plugin_spec::Manifest;
use rune_psychoscript::LogLevel;

use super::super::sources_host::PluginSourcesEnv;
use crate::plugin_host::{Origin, Tier, tasks};

#[derive(Clone, Copy)]
pub(super) struct FetchTag {
    pub(super) attempt: u64,
    pub(super) sidecar_gen: u64,
    pub(super) scope_gen: u64,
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
        partial_error: Option<String>,
    },
    Unsupported {
        tag: FetchTag,
    },
    Failed {
        tag: FetchTag,
        error: String,
    },
}

impl FetchOutcome {
    pub(super) fn tag(&self) -> FetchTag {
        match *self {
            Self::Fetched { tag, .. } | Self::Unsupported { tag } | Self::Failed { tag, .. } => tag,
        }
    }
}

/// Returns `Some(effects)` when `tag` no longer matches the active fetch attempt/generation
/// (empty effects: ignore and keep the latest fetch) or was superseded by `current_scope_gen`
/// (emits `FetchSuperseded` to start the latest fetch without touching the current inventory).
pub(super) fn step_stale_or_superseded(
    machine: &mut SidecarGuiMachine,
    tag: FetchTag,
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
        }
    }

    pub(super) fn same_content(&self, other: &Self) -> bool {
        self.server_id == other.server_id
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
        self.server_id == other.server_id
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
    next_window_id: u64,
    scope_gen: u64,
    last_sidecar_stamp: Option<u64>,
    window_dirs: BTreeMap<u64, Vec<String>>,
    active_dirs: Vec<String>,
    active_keys: BTreeSet<String>,
}

impl ScopeTracker {
    pub(super) fn alloc_window_id(&mut self) -> u64 {
        self.next_window_id = self.next_window_id.wrapping_add(1).max(1);
        self.next_window_id
    }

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

    pub(super) fn sync_sidecar_stamp(&mut self, raw: u64) -> u64 {
        if self.last_sidecar_stamp != Some(raw) {
            self.last_sidecar_stamp = Some(raw);
            self.scope_gen = self.scope_gen.wrapping_add(1).max(1);
        }
        self.scope_gen
    }

    pub(super) fn snapshot(&self) -> (Vec<String>, u64) {
        (self.active_dirs.clone(), self.scope_gen)
    }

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
    scopes: &ScopeTracker,
) -> BTreeSet<String> {
    let seen: BTreeSet<String> = packages.iter().map(|p| p.entry.server_id.clone()).collect();
    let mut retained = BTreeSet::new();
    for (sid, prev) in prev_fetched {
        if !seen.contains(sid)
            && prev
                .project_scope_key
                .as_deref()
                .is_some_and(|key| failed_dirs.contains(key) && scopes.contains_dir_key(key))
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
    dir: &str,
    retry_idx: &mut usize,
) -> Result<PluginEndpoint<Vec<PluginInfo>>, WireError> {
    let mut res = server.list_plugins(Some(dir)).await;
    while *retry_idx < EMPTY_INVENTORY_DELAYS_MS.len() {
        if !matches!(&res, Ok(PluginEndpoint::Supported(list)) if list.is_empty()) {
            return res;
        }
        let delay_ms = EMPTY_INVENTORY_DELAYS_MS[*retry_idx];
        *retry_idx += 1;
        sleep_async(Duration::from_millis(delay_ms)).await;
        res = server.list_plugins(Some(dir)).await;
    }
    res
}

pub(super) fn spawn_fetch(
    server: Server,
    home_dir: String,
    project_dirs: Vec<String>,
    managed: bool,
    tag: FetchTag,
    waker: Option<rune::Waker>,
    wake_all_windows: fn(),
) {
    tasks::run_async(async move {
        let outcome = fetch_on_worker(&server, &home_dir, &project_dirs, managed, tag).await;
        push_outcome(outcome, waker.as_ref(), wake_all_windows);
    });
}

async fn fetch_on_worker(
    server: &Server,
    home_dir: &str,
    project_dirs: &[String],
    managed: bool,
    tag: FetchTag,
) -> FetchOutcome {
    let mut retry_idx = if managed { 0 } else { EMPTY_INVENTORY_DELAYS_MS.len() };
    let plugins = match list_plugins_ready(server, home_dir, &mut retry_idx).await {
        Ok(PluginEndpoint::Supported(list)) => list,
        Ok(PluginEndpoint::Unsupported) => {
            return FetchOutcome::Unsupported { tag };
        }
        Err(err) => {
            return FetchOutcome::Failed {
                tag,
                error: err.to_string(),
            };
        }
    };
    // Collect active GUI plugin candidates starting with `home_dir`, then active local-sidecar
    // directories (routed session/draft and busy tabs, always absolute and never `None`).
    // Deduplicate by `server_id` first (home wins over duplicate) and by canonical `desc.directory`
    // once fetched.
    let mut candidates: Vec<(String, String, String)> = plugins
        .iter()
        .filter(|p| p.features.gui && matches!(p.state, PluginState::Active))
        .filter_map(|p| {
            let id = p.id.as_deref().filter(|s| !s.is_empty())?;
            Some((id.to_owned(), home_dir.to_owned(), format_provenance(p, id)))
        })
        .collect();
    let mut failed_dirs: BTreeSet<String> = BTreeSet::new();
    let mut first_error: Option<String> = None;
    for dir in project_dirs.iter().take(64) {
        let list = match list_plugins_ready(server, dir.as_str(), &mut retry_idx).await {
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
                dir.clone(),
                format!("{} · project ({dir})", format_provenance(p, id)),
            ));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.dedup_by(|a, b| a.0 == b.0);

    let mut seen_dirs: BTreeSet<std::path::PathBuf> = BTreeSet::new();
    let mut packages = Vec::with_capacity(candidates.len());
    for (server_id, scope_dir, provenance) in candidates {
        let is_home = scope_dir == home_dir;
        match server.plugin_gui(Some(scope_dir.as_str()), &server_id).await {
            Ok(PluginEndpoint::Unsupported) => {
                if is_home {
                    return FetchOutcome::Unsupported { tag };
                }
                continue;
            }
            Ok(PluginEndpoint::Supported(None)) => {
                // 404 PluginNotFoundError: removed mid-flight or unsupported (e.g. legacy .cjs).
                continue;
            }
            Ok(PluginEndpoint::Supported(Some(desc))) => {
                let canon = std::fs::canonicalize(&desc.directory)
                    .unwrap_or_else(|_| std::path::PathBuf::from(&desc.directory));
                if !seen_dirs.insert(canon) {
                    continue;
                }
                let found = read_package_folder(
                    &server_id,
                    &provenance,
                    Path::new(&desc.directory),
                    &desc.options,
                );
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
                    project_scope_key: (!is_home).then(|| same_directory_key(&scope_dir)),
                });
            }
            Err(err) => {
                if !is_home {
                    failed_dirs.insert(same_directory_key(&scope_dir));
                    first_error.get_or_insert_with(|| {
                        format!("GET /api/plugin/gui ({server_id}, {scope_dir}): {err}")
                    });
                    continue;
                }
                return FetchOutcome::Failed {
                    tag,
                    error: format!("GET /api/plugin/gui ({server_id}): {err}"),
                };
            }
        }
    }
    let partial_error = first_error.map(|first| {
        let extra = failed_dirs.len().saturating_sub(1);
        if extra == 0 {
            first
        } else {
            format!("{first} (+{extra} more project directories)")
        }
    });
    FetchOutcome::Fetched {
        tag,
        packages,
        failed_dirs,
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

fn read_package_folder(
    server_id: &str,
    provenance: &str,
    dir: &Path,
    options: &serde_json::Value,
) -> Found {
    if let Some(mut found) = opencode_plugin_runtime::sources::read(Tier::Package, dir) {
        if found.error.is_none() && found.tier.needs_trust() {
            found.hash = Some(found.origin.content_hash());
        }
        found.options = Some(options.clone());
        found.provenance = Some(provenance.to_owned());
        return found;
    }
    Found {
        manifest: opencode_plugin_runtime::sources::placeholder_manifest(
            &sanitize_id(server_id),
            server_id,
        ),
        origin: Origin::Dir {
            dir: dir.to_owned(),
            files: Arc::from([]),
        },
        tier: Tier::Package,
        error: Some("plugin.toml is missing in ./gui-experimental directory".to_owned()),
        hash: None,
        options: Some(options.clone()),
        provenance: Some(provenance.to_owned()),
    }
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
            },
        );
    }

    resolved
}