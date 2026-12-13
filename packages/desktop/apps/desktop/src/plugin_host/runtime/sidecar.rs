//! Local-sidecar Psychoscript `./gui-experimental` plugin discovery, adoption, hot-reload, and
//! teardown (`GET /api/plugin` + `GET /api/plugin/gui`).
//!
//! Strictly native-only and local-sidecar-only in V1:
//! - On `wasm32`, this module is a zero-cost no-op stub.
//! - On native builds, it queries `servers::runtime::own_server()` only when
//!   `servers::runtime::is_local_sidecar(&ServerKey::sidecar())`, `app.live()`,
//!   `!flag("--no-plugins")`, and a valid absolute user home directory is available so an adopted
//!   `service.json` daemon started inside an untrusted repo never leaks project
//!   `.opencode/opencode.json` plugins into global GUI discovery.
//! - Per-window package adoption waits until higher-priority folder scans (`Dev`, `Override`,
//!   `Bundled`, `User`) and deferred boot entries have finished so a package plugin never races
//!   ahead of a higher-priority owner.
//! - A coordinator-owned resync-only watcher monitors all discovered package directories
//!   (including folders whose last read failed/refused) in both debug and release builds so
//!   fixing a broken or oversized script triggers rediscovery automatically.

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
    pub(crate) fn request_resync(_app: &mut App) {}

    #[inline]
    pub(crate) fn note_remote_gui_server(_server: &ServerKey) {}

    #[inline]
    pub(crate) fn on_package_teardown_completed() {}
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use opencode_kit::servers::ServerKey;
    use opencode_plugin_runtime::hot::DirResyncWatcher;
    use opencode_plugin_runtime::sidecar_gui::{
        SidecarGuiEffect, SidecarGuiEvent, SidecarGuiMachine, UnavailableReason,
    };
    use rune::Tx;
    use rune::time::Instant;
    use rune_psychoscript::LogLevel;

    use super::fetch::{
        self, FetchOutcome, FetchedPackage, PackageSnapshot, require_home_dir, resolve_packages,
        spawn_fetch, take_outcomes,
    };
    use super::reconcile::reconcile_window_packages;
    use super::super::lifecycle::{reap, sync};
    use super::super::{app_half, poll_state};
    use crate::App;
    use crate::plugin_host::{Life, Tier, Trust, console};

    /// Per-window reconciliation watermark stored in `opencode_kernel::StateSlots` (zero fields
    /// added to `struct App`).
    #[derive(Default)]
    pub(crate) struct WindowSidecarSync {
        applied_rev: Cell<u64>,
        pub(super) applied_versions: RefCell<BTreeMap<String, u64>>,
    }

    /// Registered in `PluginHostFeature::register`.
    pub(crate) static SIDECAR_GUI_SYNC: opencode_kernel::Slot<WindowSidecarSync> =
        opencode_kernel::Slot::new();

    struct ActivePackage {
        snapshot: PackageSnapshot,
        version: u64,
    }

    #[derive(Default)]
    struct Coordinator {
        machine: SidecarGuiMachine,
        snapshot_rev: u64,
        next_pkg_version: u64,
        /// Latest complete off-thread fetched set (`server_id -> FetchedPackage`).
        fetched: BTreeMap<String, FetchedPackage>,
        /// Stateless deterministic resolution of `fetched` (`plugin_id -> ActivePackage`).
        packages: BTreeMap<String, ActivePackage>,
        /// Coordinator-owned resync-only watcher over all discovered package directories
        /// (including failed/refused reads) in both debug and release builds.
        watched_dirs: Vec<PathBuf>,
        dir_watcher: Option<DirResyncWatcher>,
        /// Remote server keys already logged once for unsupported remote GUI plugins.
        noted_remote_servers: BTreeSet<ServerKey>,
    }

    thread_local! {
        static COORD: RefCell<Coordinator> = RefCell::new(Coordinator::default());
    }

    fn now_ms() -> u64 {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        let start = *EPOCH.get_or_init(Instant::now);
        u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// True once this window has finished higher-priority folder scanning (`Dev`, `Override`,
    /// `User`), drained higher-priority deferred boot entries, and loaded persisted plugin records.
    fn window_ready_for_packages(app: &App) -> bool {
        let plugins = rune::Tracked::untracked(&app.plugins);
        plugins.boot.folders_read()
            && !plugins.boot.has_higher_priority_later()
            && plugins.records_known
    }

    enum SidecarTarget {
        Eligible {
            server: opencode_kit::client::Server,
            home_dir: String,
            stamp: u64,
        },
        Unavailable {
            stamp: u64,
            reason: UnavailableReason,
        },
    }

    fn inspect_sidecar_target() -> SidecarTarget {
        let stamp = crate::servers::runtime::sidecar_stamp();
        if !crate::servers::runtime::is_local_sidecar(&ServerKey::sidecar()) {
            return SidecarTarget::Unavailable {
                stamp,
                reason: UnavailableReason::NoLocalSidecar,
            };
        }
        let Some(server) = crate::servers::runtime::own_server().filter(|s| s.is_local()) else {
            return SidecarTarget::Unavailable {
                stamp,
                reason: UnavailableReason::NoLocalSidecar,
            };
        };
        let Some(home_dir) = require_home_dir() else {
            return SidecarTarget::Unavailable {
                stamp,
                reason: UnavailableReason::NoHomeDir,
            };
        };
        SidecarTarget::Eligible {
            server,
            home_dir,
            stamp,
        }
    }

    /// Cheap O(1) check used by `poll_state/quiescence.rs` so sidecar GUI completions, directory
    /// saves, retries, `sidecar_stamp` changes, or unapplied cross-window snapshots break
    /// quiescence immediately, while settled `Synced` and `Unavailable` windows stay quiescent.
    pub(crate) fn has_pending_work(app: &App) -> bool {
        if crate::flag("--no-plugins") || !app.live() || !window_ready_for_packages(app) {
            return false;
        }
        if fetch::has_pending_outcomes() {
            return true;
        }
        let Some(slot) = app.kernel.slots.try_untracked(&SIDECAR_GUI_SYNC) else {
            return false;
        };
        let stamp = crate::servers::runtime::sidecar_stamp();
        let ms = now_ms();
        COORD.with_borrow(|c| {
            c.dir_watcher.as_ref().is_some_and(DirResyncWatcher::has_dirty)
                || slot.applied_rev.get() != c.snapshot_rev
                || c.machine.needs_poll(stamp, ms)
        })
    }

    /// Called on SSE `"plugin.updated"` from `session/events/react.rs`.
    pub(crate) fn on_plugins_updated(app: &mut App, server: &ServerKey) {
        if crate::flag("--no-plugins") {
            return;
        }
        if crate::servers::runtime::is_local_sidecar(server) {
            request_resync(app);
        } else {
            log_remote_unsupported_once(server);
        }
    }

    /// Queues an explicit local-sidecar GUI resync (triggered by SSE `plugin.updated`, manual
    /// Reload on a `Tier::Package` plugin, or a discovered package directory changing on disk).
    pub(crate) fn request_resync(app: &mut App) {
        if crate::flag("--no-plugins") {
            return;
        }
        COORD.with_borrow_mut(|c| {
            let _ = c.machine.step(SidecarGuiEvent::ResyncRequested);
        });
        poll_state::mark_dirty(app);
        if let Some(w) = &app.plugins.waker {
            w();
        }
        crate::windows::wake_all_windows();
    }

    /// Logs a single diagnostic notice once per remote server key (must be called on the UI
    /// thread) when a remote server lists active `features.gui == true` plugins. Never fetches
    /// `/api/plugin/gui` remotely.
    pub(crate) fn note_remote_gui_server(server: &ServerKey) {
        if !crate::servers::runtime::is_local_sidecar(server) {
            log_remote_unsupported_once(server);
        }
    }

    /// Called by `sync::finish_completed_package_teardowns` once a package teardown barrier finishes
    /// across all live windows so waiting replacements adopt immediately.
    pub(crate) fn on_package_teardown_completed() {
        COORD.with_borrow_mut(|c| {
            c.snapshot_rev = c.snapshot_rev.wrapping_add(1).max(1);
        });
        crate::windows::wake_all_windows();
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

    fn sync_package_dir_watcher(c: &mut Coordinator, waker: Option<rune::Waker>) {
        let mut next_dirs: Vec<PathBuf> = c
            .fetched
            .values()
            .map(|p| PathBuf::from(&p.entry.directory))
            .collect();
        next_dirs.sort();
        next_dirs.dedup();
        if next_dirs == c.watched_dirs {
            return;
        }
        c.watched_dirs = next_dirs.clone();
        let wake: Option<rune::Waker> = Some(Arc::new(move || {
            if let Some(w) = &waker {
                w();
            }
            crate::windows::wake_all_windows();
        }));
        c.dir_watcher = DirResyncWatcher::spawn(next_dirs, wake);
    }

    /// Polls local-sidecar GUI plugin synchronization and reconciles this window's `Tier::Package`
    /// plugins with the coordinator's resolved snapshot.
    pub(crate) fn poll_window(app: &mut App, tx: &mut Tx) -> bool {
        if crate::flag("--no-plugins") || !app.live() || !window_ready_for_packages(app) {
            return false;
        }
        let mut changed = false;
        let ms = now_ms();

        // 0. Drain coordinator-owned package directory watcher (covers valid AND failed/refused reads).
        let dir_changed = COORD.with_borrow_mut(|c| {
            let dirty = c
                .dir_watcher
                .as_ref()
                .is_some_and(DirResyncWatcher::take_dirty);
            if dirty {
                let _ = c.machine.step(SidecarGuiEvent::ResyncRequested);
            }
            dirty
        });
        if dir_changed {
            changed = true;
        }

        // 1. Drain completed background fetches first.
        for outcome in take_outcomes() {
            match outcome {
                FetchOutcome::Fetched {
                    attempt,
                    sidecar_gen,
                    packages,
                } => {
                    let mut fetched_map: BTreeMap<String, FetchedPackage> = BTreeMap::new();
                    let mut entries = Vec::with_capacity(packages.len());
                    for pkg in packages {
                        entries.push(pkg.entry.clone());
                        fetched_map.insert(pkg.entry.server_id.clone(), pkg);
                    }
                    let effects = COORD.with_borrow_mut(|c| {
                        c.machine.step(SidecarGuiEvent::Fetched {
                            attempt,
                            sidecar_gen,
                            entries,
                        })
                    });
                    changed |= run_effects(app, effects, Some(fetched_map), tx);
                }
                FetchOutcome::Unsupported {
                    attempt,
                    sidecar_gen,
                } => {
                    let effects = COORD.with_borrow_mut(|c| {
                        c.machine.step(SidecarGuiEvent::Unsupported {
                            attempt,
                            sidecar_gen,
                        })
                    });
                    changed |= run_effects(app, effects, Some(BTreeMap::new()), tx);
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
                            now_ms: ms,
                        })
                    });
                    changed |= run_effects(app, effects, None, tx);
                }
            }
        }

        // 2. Drive the explicit machine from the current sidecar & home-directory observation.
        match inspect_sidecar_target() {
            SidecarTarget::Eligible { stamp, .. } => {
                let effects = COORD.with_borrow_mut(|c| {
                    c.machine
                        .step(SidecarGuiEvent::ObservedEligible { stamp, now_ms: ms })
                });
                changed |= run_effects(app, effects, None, tx);
            }
            SidecarTarget::Unavailable { stamp, reason } => {
                let effects = COORD.with_borrow_mut(|c| {
                    c.machine
                        .step(SidecarGuiEvent::ObservedUnavailable { stamp, reason })
                });
                changed |= run_effects(app, effects, Some(BTreeMap::new()), tx);
            }
        }

        // 3. Reconcile this window's `Tier::Package` entries whenever coordinator snapshot moved.
        let target_rev = COORD.with_borrow(|c| c.snapshot_rev);
        let applied_rev = app.kernel.slots.untracked(&SIDECAR_GUI_SYNC).applied_rev.get();
        if applied_rev != target_rev {
            let desired: Vec<(String, PackageSnapshot, u64)> = COORD.with_borrow(|c| {
                c.packages
                    .iter()
                    .map(|(id, p)| (id.clone(), p.snapshot.clone(), p.version))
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
        mut fetched: Option<BTreeMap<String, FetchedPackage>>,
        tx: &mut Tx,
    ) -> bool {
        let mut changed = false;
        for effect in effects {
            match effect {
                SidecarGuiEffect::StartFetch {
                    attempt,
                    sidecar_gen,
                } => match inspect_sidecar_target() {
                    SidecarTarget::Eligible {
                        server, home_dir, ..
                    } => spawn_fetch(server, home_dir, attempt, sidecar_gen, app.plugins.waker.clone()),
                    SidecarTarget::Unavailable { stamp, reason } => {
                        let follow = COORD.with_borrow_mut(|c| {
                            c.machine
                                .step(SidecarGuiEvent::ObservedUnavailable { stamp, reason })
                        });
                        changed |= run_effects(app, follow, Some(BTreeMap::new()), tx);
                    }
                },
                SidecarGuiEffect::ApplyDiff(_) => {
                    if let Some(next_fetched) = fetched.take() {
                        changed |= apply_complete_snapshot(app, next_fetched);
                    }
                }
                SidecarGuiEffect::ScheduleRetry { delay_ms } => {
                    tx.wake_after(Duration::from_millis(delay_ms));
                }
                SidecarGuiEffect::Log(msg) => {
                    eprintln!("plugins: {msg}");
                }
            }
        }
        changed
    }

    fn apply_complete_snapshot(
        app: &mut App,
        next_fetched: BTreeMap<String, FetchedPackage>,
    ) -> bool {
        let next_resolved = resolve_packages(&next_fetched, true);
        let mut removed_ids: Vec<String> = Vec::new();
        let mut replaced: Vec<(String, bool, bool)> = Vec::new(); // (id, only_options, now_refused)
        let mut added_any = false;
        let waker = app.plugins.waker.clone();

        COORD.with_borrow_mut(|c| {
            let prev_packages = std::mem::take(&mut c.packages);
            c.fetched = next_fetched;
            sync_package_dir_watcher(c, waker);

            for id in prev_packages.keys() {
                if !next_resolved.contains_key(id) {
                    removed_ids.push(id.clone());
                }
            }

            let mut updated_packages = BTreeMap::new();
            for (id, next_snap) in next_resolved {
                match prev_packages.get(&id) {
                    None => {
                        c.next_pkg_version = c.next_pkg_version.wrapping_add(1).max(1);
                        let version = c.next_pkg_version;
                        added_any = true;
                        updated_packages.insert(
                            id,
                            ActivePackage {
                                snapshot: next_snap,
                                version,
                            },
                        );
                    }
                    Some(prev) if prev.snapshot.same_content(&next_snap) => {
                        updated_packages.insert(
                            id,
                            ActivePackage {
                                snapshot: prev.snapshot.clone(),
                                version: prev.version,
                            },
                        );
                    }
                    Some(prev) => {
                        let only_opts = prev.snapshot.only_options_changed(&next_snap);
                        let now_refused = next_snap.error.is_some();
                        c.next_pkg_version = c.next_pkg_version.wrapping_add(1).max(1);
                        let version = c.next_pkg_version;
                        replaced.push((id.clone(), only_opts, now_refused));
                        updated_packages.insert(
                            id,
                            ActivePackage {
                                snapshot: next_snap,
                                version,
                            },
                        );
                    }
                }
            }

            c.packages = updated_packages;
            c.snapshot_rev = c.snapshot_rev.wrapping_add(1).max(1);
        });

        let mut changed = false;

        for id in &removed_ids {
            let had_local = reap::remove_package_plugin(app, id);
            changed |= had_local;
            sync::broadcast_package_teardown(app, id, true, had_local);
        }

        for (id, only_opts, now_refused) in &replaced {
            // Preserve `Trust::Deferred` / `AwaitingTrust` / `Disabled` without triggering a
            // cross-window teardown when only `options` changed on a non-running package.
            let skip_teardown = *only_opts
                && app_half::find(id).is_none_or(|a| a.half.tier != Tier::Package)
                && app.plugins.find(id).is_some_and(|idx| {
                    app.plugins.list[idx].tier == Tier::Package
                        && matches!(
                            app.plugins.list[idx].life,
                            Life::AwaitingTrust | Life::Disabled
                        )
                        && matches!(
                            app.plugins.list[idx].trust,
                            Trust::Unknown { .. } | Trust::Deferred { .. }
                        )
                });
            if skip_teardown {
                continue;
            }
            // Coordinate package-only teardown once across every live window without mutating
            // the owner's `PluginAuth` (preserves disabled switches and higher-priority owners).
            let had_local = reap::remove_package_plugin(app, id);
            changed |= had_local;
            sync::broadcast_package_teardown(app, id, *now_refused || !*only_opts, had_local);
        }

        if !removed_ids.is_empty() || !replaced.is_empty() || added_any {
            crate::windows::wake_all_windows();
        }
        changed
    }
}

pub(crate) use imp::{
    SIDECAR_GUI_SYNC, has_pending_work, note_remote_gui_server, on_package_teardown_completed,
    on_plugins_updated, poll_window, request_resync,
};