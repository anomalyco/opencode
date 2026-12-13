//! Off-thread local-sidecar `/api/plugin` + `/api/plugin/gui` fetching, `sources::read` snapshot
//! loading, provenance formatting, and deterministic ID collision handling.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use opencode_kit::client::PluginEndpoint;
use opencode_kit::model::{PluginInfo, PluginSource, PluginState};
use opencode_plugin_runtime::sidecar_gui::SidecarGuiEntry;
use opencode_plugin_spec::Manifest;
use rune_psychoscript::LogLevel;

use super::super::sources;
use crate::plugin_host::{Origin, Tier, console, tasks};

pub(super) struct FetchedPackage {
    pub(super) entry: SidecarGuiEntry,
    pub(super) found: sources::Found,
}

pub(super) enum FetchOutcome {
    Fetched {
        attempt: u64,
        sidecar_gen: u64,
        packages: Vec<FetchedPackage>,
    },
    Unsupported {
        attempt: u64,
        sidecar_gen: u64,
    },
    Failed {
        attempt: u64,
        sidecar_gen: u64,
        error: String,
    },
}

#[derive(Clone)]
pub(super) struct PackageSnapshot {
    pub(super) manifest: Manifest,
    pub(super) origin: Origin,
    pub(super) error: Option<String>,
    pub(super) hash: Option<String>,
    pub(super) options: Arc<serde_json::Value>,
    pub(super) provenance: String,
}

impl PackageSnapshot {
    pub(super) fn into_found(&self) -> sources::Found {
        sources::Found {
            manifest: self.manifest.clone(),
            origin: self.origin.clone(),
            tier: Tier::Package,
            error: self.error.clone(),
            hash: self.hash.clone(),
            options: Some((*self.options).clone()),
            provenance: Some(self.provenance.clone()),
        }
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

fn push_outcome(outcome: FetchOutcome, waker: Option<&rune::Waker>) {
    {
        let mut q = outcomes_queue().lock().unwrap_or_else(|e| e.into_inner());
        q.push(outcome);
        PENDING_FLAG.store(true, Ordering::Release);
    }
    if let Some(w) = waker {
        w();
    }
    crate::windows::wake_all_windows();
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

pub(super) fn spawn_fetch(
    server: opencode_kit::client::Server,
    attempt: u64,
    sidecar_gen: u64,
    waker: Option<rune::Waker>,
) {
    // Always scope discovery to the user's home directory so an adopted `service.json` daemon
    // whose `process.cwd()` is an untrusted repo never leaks project `.opencode/opencode.json`
    // plugins into global GUI discovery.
    let home = crate::dirs::home();
    let dir = (!home.is_empty()).then_some(home);
    tasks::run(move || {
        let outcome = fetch_on_worker(&server, dir.as_deref(), attempt, sidecar_gen);
        push_outcome(outcome, waker.as_ref());
    });
}

fn fetch_on_worker(
    server: &opencode_kit::client::Server,
    dir: Option<&str>,
    attempt: u64,
    sidecar_gen: u64,
) -> FetchOutcome {
    let plugins = match server.list_plugins(dir) {
        Ok(PluginEndpoint::Supported(list)) => list,
        Ok(PluginEndpoint::Unsupported) => {
            return FetchOutcome::Unsupported {
                attempt,
                sidecar_gen,
            };
        }
        Err(err) => {
            return FetchOutcome::Failed {
                attempt,
                sidecar_gen,
                error: err.to_string(),
            };
        }
    };
    let mut candidates: Vec<(String, String)> = plugins
        .iter()
        .filter(|p| p.features.gui && matches!(p.state, PluginState::Active))
        .filter_map(|p| {
            let id = p.id.as_deref().filter(|s| !s.is_empty())?;
            Some((id.to_owned(), format_provenance(p, id)))
        })
        .collect();
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.dedup_by(|a, b| a.0 == b.0);

    let mut packages = Vec::with_capacity(candidates.len());
    for (server_id, provenance) in candidates {
        match server.plugin_gui(dir, &server_id) {
            Ok(PluginEndpoint::Unsupported) => {
                return FetchOutcome::Unsupported {
                    attempt,
                    sidecar_gen,
                };
            }
            Ok(PluginEndpoint::Supported(None)) => {
                // 404 PluginNotFoundError: removed mid-flight or unsupported (e.g. legacy .cjs).
                continue;
            }
            Ok(PluginEndpoint::Supported(Some(desc))) => {
                let found = read_package_folder(
                    &server_id,
                    &provenance,
                    Path::new(&desc.directory),
                    &desc.options,
                );
                packages.push(FetchedPackage {
                    entry: SidecarGuiEntry {
                        server_id,
                        provenance,
                        directory: desc.directory,
                        manifest: desc.manifest,
                        revision: desc.revision,
                        options: desc.options,
                    },
                    found,
                });
            }
            Err(err) => {
                return FetchOutcome::Failed {
                    attempt,
                    sidecar_gen,
                    error: format!("GET /api/plugin/gui ({server_id}): {err}"),
                };
            }
        }
    }
    FetchOutcome::Fetched {
        attempt,
        sidecar_gen,
        packages,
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

pub(super) fn read_package_folder(
    server_id: &str,
    provenance: &str,
    dir: &Path,
    options: &serde_json::Value,
) -> sources::Found {
    if let Some(mut found) = opencode_plugin_runtime::sources::read(Tier::Package, dir) {
        if found.error.is_none() && found.tier.needs_trust() {
            found.hash = Some(found.origin.content_hash());
        }
        found.options = Some(options.clone());
        found.provenance = Some(provenance.to_owned());
        return found;
    }
    sources::Found {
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

fn conflict_plugin_id(server_id: &str, claimed: &BTreeMap<String, String>) -> String {
    let base = format!("pkg-conflict-{}", sanitize_id(server_id));
    if !claimed.contains_key(&base) && !sources::builtin_ids().any(|b| b == base) {
        return base;
    }
    for n in 2usize.. {
        let candidate = format!("{base}-{n}");
        if !claimed.contains_key(&candidate) && !sources::builtin_ids().any(|b| b == candidate) {
            return candidate;
        }
    }
    base
}

pub(super) fn build_snapshot(
    entry: &SidecarGuiEntry,
    found: sources::Found,
    claimed_ids: &mut BTreeMap<String, String>,
) -> (String, PackageSnapshot) {
    let raw_id = found.manifest.id.clone();
    let is_builtin =
        raw_id == "opencode" || sources::builtin_ids().any(|b| b == raw_id.as_str());
    let dup_owner = claimed_ids
        .get(&raw_id)
        .filter(|owner| owner.as_str() != entry.server_id.as_str())
        .cloned();

    let (plugin_id, manifest, error, hash) = if is_builtin {
        let cid = conflict_plugin_id(&entry.server_id, claimed_ids);
        let msg = format!(
            "Package {} declared id {:?}, which conflicts with a built-in plugin",
            entry.provenance, raw_id
        );
        console::push(&cid, LogLevel::Error, &msg);
        let mut m = found.manifest;
        m.id = cid.clone();
        (cid, m, Some(msg), None)
    } else if let Some(owner) = dup_owner {
        let cid = conflict_plugin_id(&entry.server_id, claimed_ids);
        let msg = format!(
            "Package {} declared duplicate id {:?} (already claimed by {owner})",
            entry.provenance, raw_id
        );
        console::push(&cid, LogLevel::Error, &msg);
        let mut m = found.manifest;
        m.id = cid.clone();
        (cid, m, Some(msg), None)
    } else {
        claimed_ids.insert(raw_id.clone(), entry.server_id.clone());
        (raw_id, found.manifest, found.error, found.hash)
    };

    let options = Arc::new(
        found
            .options
            .unwrap_or_else(|| serde_json::Value::Object(Default::default())),
    );
    let provenance = found.provenance.unwrap_or_else(|| entry.provenance.clone());
    let snapshot = PackageSnapshot {
        manifest,
        origin: found.origin,
        error,
        hash,
        options,
        provenance,
    };
    (plugin_id, snapshot)
}