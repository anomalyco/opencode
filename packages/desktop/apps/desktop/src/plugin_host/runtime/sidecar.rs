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

    use super::super::sources_host::PluginSourcesHost;

    #[inline]
    pub(super) fn has_pending_work(_host: &dyn PluginSourcesHost) -> bool {
        false
    }

    #[inline]
    pub(super) fn next_retry_due_clock(_now_clock: f64) -> Option<f64> { None }

    #[inline]
    pub(super) fn poll_window(_host: &mut dyn PluginSourcesHost, _tx: &mut Tx) -> bool {
        false
    }

    #[inline]
    pub(super) fn request_package_reload(
        _host: &mut dyn PluginSourcesHost,
        _plugin_id: &str,
        _dir: Option<std::path::PathBuf>,
    ) {}

    #[inline]
    pub(crate) fn note_remote_gui_server(_server: &ServerKey) {}
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use opencode_kit::servers::ServerKey;
    use opencode_plugin_runtime::hot::DirResyncWatcher;
    use opencode_plugin_runtime::sidecar_gui::{
        PackageReloadRequest, SidecarGuiEffect, SidecarGuiEvent, SidecarGuiMachine,
        SidecarGuiState, UnavailableReason,
    };
    use rune::Tx;
    use rune::time::Instant;
    use rune_psychoscript::LogLevel;

    use super::super::sources_host::{
        self, PackageReplaceState, PluginSourcesEnv, PluginSourcesHost,
    };
    use super::fetch::{
        self, FetchOutcome, FetchTag, FetchedPackage, PackageSnapshot, ScopeTracker,
        require_home_dir, resolve_packages, retain_failed_scope_packages, retained_reload_ids,
        spawn_fetch, step_stale_or_superseded, take_outcomes,
    };
    use super::reconcile::reconcile_window_packages;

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
        /// Desired package directories discovered from the latest sidecar snapshot (tracked
        /// separately from `dir_watcher.registered_dirs()` so failed watch registrations retry).
        desired_watch_dirs: Vec<PathBuf>,
        dir_watcher: Option<DirResyncWatcher>,
        /// Remote server keys already logged once for unsupported remote GUI plugins.
        noted_remote_servers: BTreeSet<ServerKey>,
        /// Active local-sidecar directories merged across all live windows, with monotonic stamp.
        scopes: ScopeTracker,
    }

    thread_local! {
        static COORD: RefCell<Coordinator> = RefCell::new(Coordinator::default());
    }

    fn now_ms() -> u64 {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        let start = *EPOCH.get_or_init(Instant::now);
        u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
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

    fn scope_stamp(host: &dyn PluginSourcesHost, env: PluginSourcesEnv) -> u64 {
        let raw = (env.sidecar_stamp)();
        let update = host.try_sidecar_sync_untracked().and_then(|slot| {
            let ver = host.project_scope_version();
            let wid = slot.window_id.get();
            (wid == 0 || slot.scope_ver.get() != ver).then(|| {
                let home = (env.home_dir)();
                (slot, wid, ver, host.local_project_dirs(home.trim()))
            })
        });
        if let Some((slot, wid, ver, dirs)) = update {
            return COORD.with_borrow_mut(|c| {
                let wid = if wid != 0 {
                    wid
                } else {
                    let id = c.scopes.alloc_window_id();
                    slot.window_id.set(id);
                    id
                };
                c.scopes.set_window_dirs(wid, dirs);
                slot.scope_ver.set(ver);
                c.scopes.sync_sidecar_stamp(raw)
            });
        }
        COORD
            .with_borrow(|c| c.scopes.stamp_if_unchanged(raw))
            .unwrap_or_else(|| COORD.with_borrow_mut(|c| c.scopes.sync_sidecar_stamp(raw)))
    }

    pub(super) fn unregister_window(window_id: u64) {
        let _ = COORD.try_with(|cell| {
            if let Ok(mut c) = cell.try_borrow_mut() {
                c.scopes.remove_window(window_id);
            }
        });
    }

    fn inspect_sidecar_target(
        host: &dyn PluginSourcesHost,
        env: PluginSourcesEnv,
    ) -> SidecarTarget {
        let stamp = scope_stamp(host, env);
        if !(env.is_local_sidecar)(&ServerKey::sidecar()) {
            return SidecarTarget::Unavailable {
                stamp,
                reason: UnavailableReason::NoLocalSidecar,
            };
        }
        let Some(server) = (env.own_server)().filter(|s| s.is_local()) else {
            return SidecarTarget::Unavailable {
                stamp,
                reason: UnavailableReason::NoLocalSidecar,
            };
        };
        let Some(home_dir) = require_home_dir(env) else {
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

    pub(super) fn has_pending_work(host: &dyn PluginSourcesHost) -> bool {
        let env = sources_host::env();
        if (env.flag)("--no-plugins") || !host.is_live() || !host.window_ready_for_packages() {
            return false;
        }
        let stamp = scope_stamp(host, env);
        if fetch::has_pending_outcomes() {
            return true;
        }
        let Some(slot) = host.try_sidecar_sync_untracked() else {
            return false;
        };
        let ms = now_ms();
        COORD.with_borrow(|c| {
            c.dir_watcher.as_ref().is_some_and(DirResyncWatcher::has_dirty)
                || slot.applied_rev.get() != c.snapshot_rev
                || c.machine.needs_poll(stamp, ms)
        })
    }

    pub(super) fn next_retry_due_clock(now_clock: f64) -> Option<f64> {
        if !now_clock.is_finite() { return None; }
        let rem_ms = COORD.with_borrow(|c| match c.machine.state() {
            state @ SidecarGuiState::RetryWait { .. } => state.retry_wait_remaining_ms(now_ms()),
            _ => None,
        })?;
        Some(now_clock + Duration::from_millis(rem_ms).as_secs_f64())
    }

    pub(super) fn on_plugins_updated(host: &mut dyn PluginSourcesHost, server: &ServerKey) {
        let env = sources_host::env();
        if (env.flag)("--no-plugins") {
            return;
        }
        if (env.is_local_sidecar)(server) {
            request_resync(host, env);
        } else {
            log_remote_unsupported_once(server, env);
        }
    }

    pub(super) fn retry_if_failed(host: &mut dyn PluginSourcesHost, server: &ServerKey) {
        let env = sources_host::env();
        if (env.flag)("--no-plugins") || !(env.is_local_sidecar)(server) {
            return;
        }
        let failed = COORD.with_borrow(|c| matches!(c.machine.state(), SidecarGuiState::Failed { .. }));
        if failed {
            request_resync(host, env);
        }
    }

    /// Queues an explicit local-sidecar GUI resync (triggered by SSE `plugin.updated`, switching
    /// back to the local sidecar, or a discovered package directory changing on disk).
    fn request_resync(host: &mut dyn PluginSourcesHost, env: PluginSourcesEnv) {
        if (env.flag)("--no-plugins") {
            return;
        }
        COORD.with_borrow_mut(|c| {
            let _ = c.machine.step(SidecarGuiEvent::ResyncRequested);
        });
        host.mark_poll_dirty();
        host.wake_untracked();
        (env.wake_all_windows)();
    }

    pub(super) fn commit_applied_version(host: &dyn PluginSourcesHost, id: &str, ver: u64) {
        if let Some(slot) = host.try_sidecar_sync_untracked() {
            let mut applied = slot.applied_versions.borrow_mut();
            if applied.get(id).copied().unwrap_or(0) < ver {
                applied.insert(id.to_owned(), ver);
            }
        }
    }

    pub(super) fn request_package_reload(
        host: &mut dyn PluginSourcesHost,
        plugin_id: &str,
        dir: Option<PathBuf>,
    ) {
        let env = sources_host::env();
        if (env.flag)("--no-plugins") {
            return;
        }
        let adopted_ver = host
            .try_sidecar_sync_untracked()
            .and_then(|s| s.applied_versions.borrow().get(plugin_id).copied());
        let accepted = COORD.with_borrow_mut(|c| {
            let Some(generation) = adopted_ver else {
                return false;
            };
            let matches_owner = c.packages.get(plugin_id).is_some_and(|pkg| {
                pkg.version == generation && pkg.snapshot.origin.dir() == dir.as_deref()
            });
            if !matches_owner {
                return false;
            }
            let req = PackageReloadRequest {
                plugin_id: plugin_id.to_owned(),
                directory: dir,
                generation,
            };
            let _ = c.machine.step(SidecarGuiEvent::ReloadRequested(req));
            true
        });
        if accepted {
            host.mark_poll_dirty();
            host.wake_untracked();
            (env.wake_all_windows)();
        }
    }

    /// Logs a single diagnostic notice once per remote server key (must be called on the UI
    /// thread) when a remote server lists active `features.gui == true` plugins. Never fetches
    /// `/api/plugin/gui` remotely.
    pub(crate) fn note_remote_gui_server(server: &ServerKey) {
        let env = sources_host::env();
        if !(env.is_local_sidecar)(server) {
            log_remote_unsupported_once(server, env);
        }
    }

    /// Called by `sync::finish_completed_package_teardowns` once a package teardown barrier finishes
    /// across all live windows so waiting replacements adopt immediately.
    pub(crate) fn on_package_teardown_completed() {
        COORD.with_borrow_mut(|c| {
            c.snapshot_rev = c.snapshot_rev.wrapping_add(1).max(1);
        });
        (sources_host::env().wake_all_windows)();
    }

    fn log_remote_unsupported_once(server: &ServerKey, env: PluginSourcesEnv) {
        let first = COORD.with_borrow_mut(|c| c.noted_remote_servers.insert(server.clone()));
        if first {
            let msg = format!(
                "{} (server: {})",
                opencode_i18n::t!("rune.plugins.refused.remoteUnsupported"),
                server.as_str()
            );
            eprintln!("plugins: {msg}");
            (env.console_push)("opencode", LogLevel::Warn, &msg);
        }
    }

    fn sync_package_dir_watcher(
        c: &mut Coordinator,
        waker: Option<rune::Waker>,
        wake_all_windows: fn(),
    ) {
        let mut next_dirs: Vec<PathBuf> = c
            .fetched
            .values()
            .map(|p| PathBuf::from(&p.entry.directory))
            .collect();
        next_dirs.sort();
        next_dirs.dedup();
        if next_dirs.is_empty() {
            c.desired_watch_dirs.clear();
            c.dir_watcher = None;
            return;
        }
        if next_dirs == c.desired_watch_dirs
            && let Some(watcher) = &c.dir_watcher
        {
            if !watcher.all_registered() {
                watcher.retry_unwatched();
            }
            return;
        }
        c.desired_watch_dirs = next_dirs.clone();
        let wake: Option<rune::Waker> = Some(Arc::new(move || {
            if let Some(w) = &waker {
                w();
            }
            wake_all_windows();
        }));
        c.dir_watcher = DirResyncWatcher::spawn(next_dirs, wake);
    }

    pub(super) fn poll_window(host: &mut dyn PluginSourcesHost, tx: &mut Tx) -> bool {
        let env = sources_host::env();
        if (env.flag)("--no-plugins") || !host.is_live() || !host.window_ready_for_packages() {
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

        // 1. Observe the current sidecar, home-directory, and project-scope generation before
        //    draining outcomes so a fetch superseded by a newer scope is rejected without stalling.
        match inspect_sidecar_target(host, env) {
            SidecarTarget::Eligible { stamp, .. } => {
                let effects = COORD.with_borrow_mut(|c| {
                    c.machine
                        .step(SidecarGuiEvent::ObservedEligible { stamp, now_ms: ms })
                });
                changed |= run_effects(host, env, effects, None, tx);
            }
            SidecarTarget::Unavailable { stamp, reason } => {
                let effects = COORD.with_borrow_mut(|c| {
                    c.machine
                        .step(SidecarGuiEvent::ObservedUnavailable { stamp, reason })
                });
                changed |= run_effects(host, env, effects, Some(BTreeMap::new()), tx);
            }
        }

        // 2. Drain completed background fetches.
        for outcome in take_outcomes() {
            let current_scope_gen = scope_stamp(host, env);
            let superseded = COORD.with_borrow_mut(|c| {
                step_stale_or_superseded(&mut c.machine, outcome.tag(), current_scope_gen)
            });
            if let Some(effects) = superseded {
                changed |= run_effects(host, env, effects, None, tx);
                continue;
            }
            match outcome {
                FetchOutcome::Fetched {
                    tag,
                    mut packages,
                    failed_dirs,
                    partial_error,
                } => {
                    let (effects, fetched_map) = COORD.with_borrow_mut(|c| {
                        let deferred_reloads = if failed_dirs.is_empty() {
                            BTreeSet::new()
                        } else {
                            let retained = retain_failed_scope_packages(
                                &mut packages,
                                &c.fetched,
                                &failed_dirs,
                                &c.scopes,
                            );
                            retained_reload_ids(c.machine.state(), |id, req| {
                                c.packages.get(id).is_some_and(|pkg| {
                                    retained.contains(&pkg.snapshot.server_id)
                                        && pkg.version == req.generation
                                        && pkg.snapshot.origin.dir() == req.directory.as_deref()
                                })
                            })
                        };
                        let mut fetched_map = BTreeMap::new();
                        let mut entries = Vec::with_capacity(packages.len());
                        for pkg in packages {
                            entries.push(pkg.entry.clone());
                            fetched_map.insert(pkg.entry.server_id.clone(), pkg);
                        }
                        let ev = SidecarGuiEvent::Fetched {
                            attempt: tag.attempt,
                            sidecar_gen: tag.sidecar_gen,
                            entries,
                            partial_error,
                            deferred_reloads,
                            now_ms: ms,
                        };
                        (c.machine.step(ev), fetched_map)
                    });
                    let applied_diff = effects
                        .iter()
                        .any(|e| matches!(e, SidecarGuiEffect::ApplyDiff(_)));
                    changed |= run_effects(host, env, effects, Some(fetched_map), tx);
                    if !applied_diff {
                        let waker = host.waker();
                        COORD.with_borrow_mut(|c| {
                            if !c.desired_watch_dirs.is_empty()
                                && c.dir_watcher.as_ref().is_none_or(|w| !w.all_registered())
                            {
                                sync_package_dir_watcher(c, waker, env.wake_all_windows);
                            }
                        });
                    }
                }
                FetchOutcome::Unsupported { tag } => {
                    let ev = SidecarGuiEvent::Unsupported {
                        attempt: tag.attempt,
                        sidecar_gen: tag.sidecar_gen,
                    };
                    let effects = COORD.with_borrow_mut(|c| c.machine.step(ev));
                    changed |= run_effects(host, env, effects, Some(BTreeMap::new()), tx);
                }
                FetchOutcome::Failed { tag, error } => {
                    let ev = SidecarGuiEvent::FetchFailed {
                        attempt: tag.attempt,
                        sidecar_gen: tag.sidecar_gen,
                        error,
                        now_ms: ms,
                    };
                    let effects = COORD.with_borrow_mut(|c| c.machine.step(ev));
                    changed |= run_effects(host, env, effects, None, tx);
                }
            }
        }

        // 3. Reconcile this window's `Tier::Package` entries whenever coordinator snapshot moved.
        let target_rev = COORD.with_borrow(|c| c.snapshot_rev);
        let applied_rev = host.sidecar_sync_untracked().applied_rev.get();
        if applied_rev != target_rev {
            let desired: Vec<(String, PackageSnapshot, u64)> = COORD.with_borrow(|c| {
                c.packages
                    .iter()
                    .map(|(id, p)| (id.clone(), p.snapshot.clone(), p.version))
                    .collect()
            });
            changed |= reconcile_window_packages(host, desired);
            host.sidecar_sync_untracked().applied_rev.set(target_rev);
        }

        if changed {
            host.touch_plugins();
            tx.instant();
        }
        changed
    }

    fn run_effects(
        host: &mut dyn PluginSourcesHost,
        env: PluginSourcesEnv,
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
                } => match inspect_sidecar_target(host, env) {
                    SidecarTarget::Eligible {
                        server, home_dir, ..
                    } => {
                        let (projects, scope_gen) = COORD.with_borrow(|c| c.scopes.snapshot());
                        let tag = FetchTag {
                            attempt,
                            sidecar_gen,
                            scope_gen,
                        };
                        let waker = host.waker();
                        let managed = (env.is_managed_sidecar)();
                        spawn_fetch(server, home_dir, projects, managed, tag, waker, env.wake_all_windows);
                    }
                    SidecarTarget::Unavailable { stamp, reason } => {
                        let follow = COORD.with_borrow_mut(|c| {
                            c.machine
                                .step(SidecarGuiEvent::ObservedUnavailable { stamp, reason })
                        });
                        changed |= run_effects(host, env, follow, Some(BTreeMap::new()), tx);
                    }
                },
                SidecarGuiEffect::ApplyDiff(diff) => {
                    if let Some(next_fetched) = fetched.take() {
                        changed |=
                            apply_complete_snapshot(host, env, next_fetched, diff.force_reloads);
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

    struct ReplacedPackage {
        id: String,
        only_options: bool,
        now_refused: bool,
        forced_reload: bool,
    }

    fn apply_complete_snapshot(
        host: &mut dyn PluginSourcesHost,
        env: PluginSourcesEnv,
        next_fetched: BTreeMap<String, FetchedPackage>,
        force_reloads: Vec<PackageReloadRequest>,
    ) -> bool {
        let next_resolved = resolve_packages(&next_fetched, true, env);
        let forced: BTreeMap<String, PackageReloadRequest> = force_reloads
            .into_iter()
            .map(|req| (req.plugin_id.clone(), req))
            .collect();
        let mut removed_ids: Vec<String> = Vec::new();
        let mut replaced: Vec<ReplacedPackage> = Vec::new();
        let mut added_any = false;
        let waker = host.waker();

        COORD.with_borrow_mut(|c| {
            let prev_packages = std::mem::take(&mut c.packages);
            c.fetched = next_fetched;
            sync_package_dir_watcher(c, waker, env.wake_all_windows);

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
                        let force = forced.get(&id).is_some_and(|req| {
                            req.generation == prev.version
                                && req.directory.as_deref() == prev.snapshot.origin.dir()
                                && next_snap.error.is_none()
                        });
                        if force {
                            c.next_pkg_version = c.next_pkg_version.wrapping_add(1).max(1);
                            let version = c.next_pkg_version;
                            replaced.push(ReplacedPackage {
                                id: id.clone(),
                                only_options: false,
                                now_refused: false,
                                forced_reload: true,
                            });
                            updated_packages.insert(
                                id,
                                ActivePackage {
                                    snapshot: next_snap,
                                    version,
                                },
                            );
                        } else {
                            updated_packages.insert(
                                id,
                                ActivePackage {
                                    snapshot: prev.snapshot.clone(),
                                    version: prev.version,
                                },
                            );
                        }
                    }
                    Some(prev) => {
                        let only_options = prev.snapshot.only_options_changed(&next_snap);
                        let now_refused = next_snap.error.is_some();
                        c.next_pkg_version = c.next_pkg_version.wrapping_add(1).max(1);
                        let version = c.next_pkg_version;
                        replaced.push(ReplacedPackage {
                            id: id.clone(),
                            only_options,
                            now_refused,
                            forced_reload: false,
                        });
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
            if !removed_ids.is_empty() || !replaced.is_empty() || added_any {
                c.snapshot_rev = c.snapshot_rev.wrapping_add(1).max(1);
            }
        });

        (env.invalidate_local_options)();
        let mut changed = false;

        for id in &removed_ids {
            let had_local = host.remove_package_plugin(id);
            changed |= had_local;
            host.broadcast_package_teardown(id, true, had_local);
        }

        for r in &replaced {
            // Preserve `Trust::Deferred` / `AwaitingTrust` / `Disabled` without triggering a
            // cross-window teardown when only `options` changed on a non-running package.
            let skip_teardown = r.only_options
                && !r.forced_reload
                && !host.app_half_is_package(&r.id)
                && host.package_replace_state(&r.id) == Some(PackageReplaceState::IdleUnapproved);
            // Same-digest reload or options-only update on a trusted running package preserves
            // `BindHotState` by reloading in place inside `reconcile_window_packages`.
            let preserve_hot = !r.now_refused
                && (r.only_options || r.forced_reload)
                && !host.app_half_is_package(&r.id)
                && host.package_replace_state(&r.id) == Some(PackageReplaceState::RunningTrusted);
            if skip_teardown || preserve_hot {
                continue;
            }
            // Coordinate package-only teardown once across every live window without mutating
            // the owner's `PluginAuth` (preserves disabled switches, trust, and higher-priority owners).
            let had_local = host.remove_package_plugin(&r.id);
            changed |= had_local;
            let forget_sources = r.now_refused || (!r.only_options && !r.forced_reload);
            host.broadcast_package_teardown(&r.id, forget_sources, had_local);
        }

        if !removed_ids.is_empty() || !replaced.is_empty() || added_any {
            (env.wake_all_windows)();
        }
        changed
    }
}

pub(crate) use super::sources_host::SIDECAR_GUI_SYNC;
pub(crate) use imp::note_remote_gui_server;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use imp::on_package_teardown_completed;

// ── Desktop facade (preserves concrete `&App` / `&mut App` signatures) ──

/// Cheap O(1) check used by `poll_state/quiescence.rs` so sidecar GUI completions, directory
/// saves, retries, `sidecar_stamp` changes, or unapplied cross-window snapshots break
/// quiescence immediately, while settled `Synced` and `Unavailable` windows stay quiescent.
#[inline]
pub(crate) fn has_pending_work(app: &crate::App) -> bool {
    imp::has_pending_work(app)
}

/// Window-clock deadline for an active `SidecarGuiState::RetryWait`, if any.
#[inline]
pub(crate) fn next_retry_due_clock(app: &crate::App) -> Option<f64> {
    imp::next_retry_due_clock(*app.clock)
}

/// Polls local-sidecar GUI plugin synchronization and reconciles this window's `Tier::Package`
/// plugins with the coordinator's resolved snapshot.
#[inline]
pub(crate) fn poll_window(app: &mut crate::App, tx: &mut rune::Tx) -> bool {
    imp::poll_window(app, tx)
}

/// Queues an explicit manual Reload for an adopted `Tier::Package` plugin keyed to its
/// owner directory and coordinator generation so unchanged packages still restart/recover
/// after a fresh refresh while requests for obsolete owners/generations are discarded.
#[inline]
pub(crate) fn request_package_reload(
    app: &mut crate::App,
    plugin_id: &str,
    dir: Option<std::path::PathBuf>,
) {
    imp::request_package_reload(app, plugin_id, dir);
}

/// Called on SSE `"plugin.updated"` from `session/events/react.rs` and reconnects.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn on_plugins_updated(app: &mut crate::App, server: &opencode_kit::servers::ServerKey) {
    imp::on_plugins_updated(app, server);
}

/// Retries local-sidecar GUI plugin discovery when switching back to the local sidecar only
/// if discovery previously exhausted retries (`SidecarGuiState::Failed`), avoiding routine
/// HTTP resyncs on healthy tab switches while keeping failed-discovery recovery intact.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn retry_if_failed(app: &mut crate::App, server: &opencode_kit::servers::ServerKey) {
    imp::retry_if_failed(app, server);
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(in crate::plugin_host::runtime) fn commit_applied_version(
    app: &crate::App,
    id: &str,
    ver: u64,
) {
    imp::commit_applied_version(app, id, ver);
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(in crate::plugin_host::runtime) fn unregister_window(window_id: u64) {
    imp::unregister_window(window_id);
}
