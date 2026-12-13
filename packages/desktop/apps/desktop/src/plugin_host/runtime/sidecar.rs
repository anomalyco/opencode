//! Local-sidecar Psychoscript `./gui-experimental` plugin discovery, adoption, hot-reload, and
//! teardown (`GET /api/plugin` + `GET /api/plugin/gui`).
//!
//! Strictly native-only and local-sidecar-only in V1:
//! - On `wasm32`, this module is a zero-cost no-op stub.
//! - On native builds, it queries `servers::runtime::own_server()` only when
//!   `servers::runtime::is_local_sidecar(&ServerKey::sidecar())`, `app.live()`, and
//!   `!flag("--no-plugins")`, passing the local user's home directory as `location[directory]` so
//!   an adopted `service.json` daemon started inside an untrusted repo never leaks project
//!   `.opencode/opencode.json` plugins into global GUI discovery.
//! - Remote servers never run `/api/plugin/gui`; observing `features.gui == true` or
//!   `plugin.updated` on a remote server logs a single diagnostic notice per server key.

#[cfg(not(target_arch = "wasm32"))]
mod fetch;
#[cfg(not(target_arch = "wasm32"))]
mod reconcile;

#[cfg(target_arch = "wasm32")]
mod imp {
    use opencode_kit::servers::ServerKey;
    use rune::Tx;

    use crate::App;

    #[derive(Default)]
    pub(crate) struct WindowSidecarSync;

    pub(crate) static SIDECAR_GUI_SYNC: opencode_kernel::Slot<WindowSidecarSync> =
        opencode_kernel::Slot::new();

    #[inline]
    pub(crate) fn has_pending_work(_app: &App) -> bool {
        false
    }

    #[inline]
    pub(crate) fn poll_window(_app: &mut App, _tx: &mut Tx) -> bool {
        false
    }

    #[inline]
    pub(crate) fn on_plugins_updated(_app: &mut App, _server: &ServerKey) {}

    #[inline]
    pub(crate) fn note_remote_gui_server(_server: &ServerKey) {}
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;
    use std::time::Duration;

    use opencode_kit::servers::ServerKey;
    use opencode_plugin_runtime::sidecar_gui::{
        SidecarGuiDiff, SidecarGuiEffect, SidecarGuiEvent, SidecarGuiMachine, SidecarGuiState,
    };
    use rune::Tx;
    use rune::time::Instant;
    use rune_psychoscript::LogLevel;

    use super::fetch::{
        self, FetchOutcome, PackageSnapshot, build_snapshot, read_package_folder, spawn_fetch,
        take_outcomes,
    };
    use super::reconcile::reconcile_window_packages;
    use super::super::lifecycle::{reap, sync};
    use super::super::{poll_state, sources};
    use crate::App;
    use crate::plugin_host::console;

    /// Per-window sync watermark stored in `opencode_kernel::StateSlots` (zero fields on `App`).
    #[derive(Default)]
    pub(crate) struct WindowSidecarSync {
        applied_rev: Cell<u64>,
        last_sidecar_stamp: Cell<u64>,
        initial_synced: Cell<bool>,
        pub(super) applied_versions: RefCell<BTreeMap<String, u64>>,
    }

    /// Registered in `PluginHostFeature::register`.
    pub(crate) static SIDECAR_GUI_SYNC: opencode_kernel::Slot<WindowSidecarSync> =
        opencode_kernel::Slot::new();

    struct ActivePackage {
        plugin_id: String,
        snapshot: PackageSnapshot,
        version: u64,
    }

    #[derive(Default)]
    struct Coordinator {
        machine: SidecarGuiMachine,
        snapshot_rev: u64,
        next_pkg_version: u64,
        /// `server_id -> ActivePackage`
        packages: BTreeMap<String, ActivePackage>,
        /// `manifest.id -> server_id` for collision detection across npm packages.
        claimed_ids: BTreeMap<String, String>,
        /// Next retry deadline armed by `SidecarGuiEffect::ScheduleRetry`.
        retry_due: Option<(u64, Instant)>,
        /// Remote server keys already logged once for unsupported remote GUI plugins.
        noted_remote_servers: BTreeSet<ServerKey>,
        /// Pending explicit resync requested via `plugin.updated`.
        resync_requested: bool,
    }

    thread_local! {
        static COORD: RefCell<Coordinator> = RefCell::new(Coordinator::default());
    }

    fn sidecar_eligible(app: &App) -> Option<(opencode_kit::client::Server, u64)> {
        if crate::flag("--no-plugins")
            || !app.live()
            || !app.plugins.boot.is_started()
            || !app.plugins.records_known
        {
            return None;
        }
        if !crate::servers::runtime::is_local_sidecar(&ServerKey::sidecar()) {
            return None;
        }
        let own = crate::servers::runtime::own_server()?;
        if !own.is_local() {
            return None;
        }
        Some((own, crate::servers::runtime::sidecar_stamp()))
    }

    /// Cheap O(1) check used by `poll_state/quiescence.rs` so sidecar GUI completions, retries,
    /// `sidecar_stamp` changes, or unapplied cross-window snapshots break quiescence immediately.
    pub(crate) fn has_pending_work(app: &App) -> bool {
        if crate::flag("--no-plugins") || !app.live() {
            return false;
        }
        if fetch::has_pending_outcomes() {
            return true;
        }
        let Some(slot) = app.kernel.slots.try_untracked(&SIDECAR_GUI_SYNC) else {
            return false;
        };
        let stamp = crate::servers::runtime::sidecar_stamp();
        let ready = rune::Tracked::untracked(&app.plugins).boot.is_started()
            && rune::Tracked::untracked(&app.plugins).records_known;
        if ready && (!slot.initial_synced.get() || slot.last_sidecar_stamp.get() != stamp) {
            return true;
        }
        COORD.with_borrow(|c| {
            c.resync_requested
                || slot.applied_rev.get() != c.snapshot_rev
                || c.retry_due.is_some_and(|(_, at)| Instant::now() >= at)
        })
    }

    /// Called on SSE `"plugin.updated"` from `session/events/react.rs`.
    pub(crate) fn on_plugins_updated(app: &mut App, server: &ServerKey) {
        if crate::flag("--no-plugins") {
            return;
        }
        if crate::servers::runtime::is_local_sidecar(server) {
            COORD.with_borrow_mut(|c| c.resync_requested = true);
            poll_state::mark_dirty(app);
            if let Some(w) = &app.plugins.waker {
                w();
            }
        } else {
            log_remote_unsupported_once(server);
        }
    }

    /// Logs a single diagnostic notice once per remote server key (must be called on the UI
    /// thread) when a remote server lists active `features.gui == true` plugins. Never fetches
    /// `/api/plugin/gui` remotely.
    pub(crate) fn note_remote_gui_server(server: &ServerKey) {
        if !crate::servers::runtime::is_local_sidecar(server) {
            log_remote_unsupported_once(server);
        }
    }

    fn log_remote_unsupported_once(server: &ServerKey) {
        let first = COORD.with_borrow_mut(|c| c.noted_remote_servers.insert(server.clone()));
        if first {
            let msg = format!(
                "{} (server: {})",
                opencode_i18n::t!("rune.plugins.refused.remoteUnsupported"),
                server.as_str()
            );
            eprintln!("plugins: {msg}");
            console::push("opencode", LogLevel::Warn, &msg);
        }
    }

    /// Polls local-sidecar GUI plugin synchronization and reconciles this window's `Tier::Package`
    /// plugins with the coordinator's active snapshot.
    pub(crate) fn poll_window(app: &mut App, tx: &mut Tx) -> bool {
        if crate::flag("--no-plugins")
            || !app.live()
            || !app.plugins.boot.is_started()
            || !app.plugins.records_known
        {
            return false;
        }
        let mut changed = false;

        // 1. Drain completed background fetches first.
        for outcome in take_outcomes() {
            match outcome {
                FetchOutcome::Fetched {
                    attempt,
                    sidecar_gen,
                    packages,
                } => {
                    let mut fetched_map: BTreeMap<String, sources::Found> = BTreeMap::new();
                    let mut entries = Vec::with_capacity(packages.len());
                    for pkg in packages {
                        fetched_map.insert(pkg.entry.server_id.clone(), pkg.found);
                        entries.push(pkg.entry);
                    }
                    let effects = COORD.with_borrow_mut(|c| {
                        c.retry_due = None;
                        c.machine.step(SidecarGuiEvent::Fetched {
                            attempt,
                            sidecar_gen,
                            entries,
                        })
                    });
                    changed |= run_effects(app, effects, Some(&mut fetched_map), tx);
                }
                FetchOutcome::Unsupported {
                    attempt,
                    sidecar_gen,
                } => {
                    let effects = COORD.with_borrow_mut(|c| {
                        c.retry_due = None;
                        c.machine.step(SidecarGuiEvent::Unsupported {
                            attempt,
                            sidecar_gen,
                        })
                    });
                    changed |= run_effects(app, effects, None, tx);
                }
                FetchOutcome::Failed {
                    attempt,
                    sidecar_gen,
                    error,
                } => {
                    let effects = COORD.with_borrow_mut(|c| {
                        c.machine.step(SidecarGuiEvent::FetchFailed {
                            attempt,
                            sidecar_gen,
                            error,
                        })
                    });
                    changed |= run_effects(app, effects, None, tx);
                }
            }
        }

        // 2. Check sidecar eligibility, generation changes, explicit resyncs, and retry timers.
        match sidecar_eligible(app) {
            Some((_own, stamp)) => {
                let (need_sync, due_retry) = {
                    let slot = app.kernel.slots.untracked(&SIDECAR_GUI_SYNC);
                    let first = !slot.initial_synced.get();
                    let stamp_moved = slot.last_sidecar_stamp.get() != stamp;
                    slot.initial_synced.set(true);
                    slot.last_sidecar_stamp.set(stamp);
                    COORD.with_borrow_mut(|c| {
                        let explicit = std::mem::take(&mut c.resync_requested);
                        let state_needs = match c.machine.state() {
                            SidecarGuiState::Idle => true,
                            SidecarGuiState::Synced { sidecar_gen, .. }
                            | SidecarGuiState::Backoff { sidecar_gen, .. }
                            | SidecarGuiState::Fetching { sidecar_gen, .. } => {
                                *sidecar_gen != stamp
                            }
                        };
                        let sync_now = explicit || ((first || stamp_moved) && state_needs);
                        let retry = if !sync_now {
                            match c.retry_due {
                                Some((retry_gen, at)) if Instant::now() >= at => {
                                    c.retry_due = None;
                                    Some(retry_gen)
                                }
                                Some((_, at)) => {
                                    tx.wake_after(at.saturating_duration_since(Instant::now()));
                                    None
                                }
                                None => None,
                            }
                        } else {
                            c.retry_due = None;
                            None
                        };
                        (sync_now, retry)
                    })
                };
                if need_sync {
                    let effects = COORD.with_borrow_mut(|c| {
                        c.machine
                            .step(SidecarGuiEvent::SyncRequested { sidecar_gen: stamp })
                    });
                    changed |= run_effects(app, effects, None, tx);
                } else if let Some(retry_gen) = due_retry {
                    let effects = COORD.with_borrow_mut(|c| {
                        c.machine
                            .step(SidecarGuiEvent::RetryDue { sidecar_gen: retry_gen })
                    });
                    changed |= run_effects(app, effects, None, tx);
                }
            }
            None => {
                let effects = COORD.with_borrow_mut(|c| {
                    c.retry_due = None;
                    c.resync_requested = false;
                    if matches!(c.machine.state(), SidecarGuiState::Idle) {
                        Vec::new()
                    } else {
                        c.machine.step(SidecarGuiEvent::Disconnected)
                    }
                });
                changed |= run_effects(app, effects, None, tx);
            }
        }

        // 3. Reconcile this window's `Tier::Package` entries whenever coordinator snapshot moved.
        let target_rev = COORD.with_borrow(|c| c.snapshot_rev);
        let applied_rev = app.kernel.slots.untracked(&SIDECAR_GUI_SYNC).applied_rev.get();
        if applied_rev != target_rev {
            let desired: Vec<(String, PackageSnapshot, u64)> = COORD.with_borrow(|c| {
                c.packages
                    .values()
                    .map(|p| (p.plugin_id.clone(), p.snapshot.clone(), p.version))
                    .collect()
            });
            changed |= reconcile_window_packages(app, desired);
            app.kernel
                .slots
                .untracked(&SIDECAR_GUI_SYNC)
                .applied_rev
                .set(target_rev);
        }

        if changed {
            rune::Tracked::touch(&app.plugins);
            tx.instant();
        }
        changed
    }

    fn run_effects(
        app: &mut App,
        effects: Vec<SidecarGuiEffect>,
        mut fetched: Option<&mut BTreeMap<String, sources::Found>>,
        tx: &mut Tx,
    ) -> bool {
        let mut changed = false;
        for effect in effects {
            match effect {
                SidecarGuiEffect::StartFetch {
                    attempt,
                    sidecar_gen,
                } => {
                    if let Some((own, _)) = sidecar_eligible(app) {
                        spawn_fetch(own, attempt, sidecar_gen, app.plugins.waker.clone());
                    }
                }
                SidecarGuiEffect::ApplyDiff(diff) => {
                    changed |= apply_diff(app, diff, fetched.as_deref_mut());
                }
                SidecarGuiEffect::ScheduleRetry {
                    sidecar_gen,
                    delay_ms,
                } => {
                    let dur = Duration::from_millis(delay_ms);
                    COORD.with_borrow_mut(|c| c.retry_due = Some((sidecar_gen, Instant::now() + dur)));
                    tx.wake_after(dur);
                }
                SidecarGuiEffect::Log(msg) => {
                    eprintln!("plugins: {msg}");
                }
            }
        }
        changed
    }

    fn apply_diff(
        app: &mut App,
        diff: SidecarGuiDiff,
        mut fetched: Option<&mut BTreeMap<String, sources::Found>>,
    ) -> bool {
        let mut removed_ids: Vec<String> = Vec::new();
        let mut added_or_updated_ids: Vec<String> = Vec::new();

        COORD.with_borrow_mut(|c| {
            for server_id in &diff.removed {
                if let Some(old) = c.packages.remove(server_id) {
                    if c.claimed_ids.get(&old.plugin_id).map(String::as_str)
                        == Some(server_id.as_str())
                    {
                        c.claimed_ids.remove(&old.plugin_id);
                    }
                    removed_ids.push(old.plugin_id);
                }
            }
            for entry in &diff.updated {
                let found = fetched
                    .as_deref_mut()
                    .and_then(|m| m.remove(&entry.server_id))
                    .unwrap_or_else(|| {
                        read_package_folder(
                            &entry.server_id,
                            &entry.provenance,
                            Path::new(&entry.directory),
                            &entry.options,
                        )
                    });
                let old_id = c.packages.get(&entry.server_id).map(|p| p.plugin_id.clone());
                if let Some(ref oid) = old_id
                    && c.claimed_ids.get(oid).map(String::as_str) == Some(entry.server_id.as_str())
                {
                    c.claimed_ids.remove(oid);
                }
                let (plugin_id, snapshot) = build_snapshot(entry, found, &mut c.claimed_ids);
                if let Some(oid) = old_id
                    && oid != plugin_id
                {
                    removed_ids.push(oid);
                }
                c.next_pkg_version = c.next_pkg_version.wrapping_add(1).max(1);
                let version = c.next_pkg_version;
                added_or_updated_ids.push(plugin_id.clone());
                c.packages.insert(
                    entry.server_id.clone(),
                    ActivePackage {
                        plugin_id,
                        snapshot,
                        version,
                    },
                );
            }
            for entry in &diff.added {
                let found = fetched
                    .as_deref_mut()
                    .and_then(|m| m.remove(&entry.server_id))
                    .unwrap_or_else(|| {
                        read_package_folder(
                            &entry.server_id,
                            &entry.provenance,
                            Path::new(&entry.directory),
                            &entry.options,
                        )
                    });
                let (plugin_id, snapshot) = build_snapshot(entry, found, &mut c.claimed_ids);
                c.next_pkg_version = c.next_pkg_version.wrapping_add(1).max(1);
                let version = c.next_pkg_version;
                added_or_updated_ids.push(plugin_id.clone());
                c.packages.insert(
                    entry.server_id.clone(),
                    ActivePackage {
                        plugin_id,
                        snapshot,
                        version,
                    },
                );
            }
            c.snapshot_rev = c.snapshot_rev.wrapping_add(1).max(1);
        });

        let mut changed = false;
        for id in &removed_ids {
            changed |= reap::remove_package_plugin(app, id);
            sync::broadcast_package_removed(app, id);
        }
        for id in &added_or_updated_ids {
            sync::clear_package_removed(id);
        }
        if !removed_ids.is_empty() || !added_or_updated_ids.is_empty() {
            crate::windows::wake_all_windows();
        }
        changed
    }
}

pub(crate) use imp::{
    SIDECAR_GUI_SYNC, has_pending_work, note_remote_gui_server, on_plugins_updated, poll_window,
};