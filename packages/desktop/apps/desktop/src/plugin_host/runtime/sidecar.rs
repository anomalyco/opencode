//! Local-sidecar Psychoscript `./gui-experimental` plugin discovery, adoption, hot-reload, and
//! teardown (`GET /api/plugin` + `GET /api/plugin/gui`).
//!
//! Scoped per active server across both native desktop and `wasm32`:
//! - On the native local sidecar, plugins are read straight from disk without fetching a bundle.
//! - On remote servers and `wasm32`, plugins are fetched as a tar from `/gui/bundle` (gated by
//!   `remote_gui_plugins`, skipping unchanged revisions) and scoped per active server. Only runs
//!   when `app.live()`,
//!   `!flag("--no-plugins")`, and a valid absolute user home directory is available so an adopted
//!   `service.json` daemon started inside an untrusted repo never leaks project
//!   `.opencode/opencode.json` plugins into global GUI discovery.
//! - Per-window package adoption waits until higher-priority folder scans (`Dev`, `Override`,
//!   `Bundled`, `User`) and deferred boot entries have finished so a package plugin never races
//!   ahead of a higher-priority owner.
//! - A coordinator-owned resync-only watcher monitors all discovered package directories
//!   (including folders whose last read failed/refused) in both debug and release builds so
//!   fixing a broken or oversized script triggers rediscovery automatically.

mod fetch;
mod reconcile;
mod staging;

mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    #[cfg(not(target_arch = "wasm32"))]
    use std::sync::Arc;
    use std::sync::OnceLock;
    use std::time::Duration;

    use opencode_kit::servers::ServerKey;
    #[cfg(not(target_arch = "wasm32"))]
    use opencode_plugin_runtime::hot::DirResyncWatcher;
    use opencode_plugin_runtime::sidecar_gui::{
        PackageReloadRequest, SidecarGuiEffect, SidecarGuiEvent, SidecarGuiMachine,
        SidecarGuiState, UnavailableReason,
    };
    use rune::Tx;
    use rune::time::Instant;
    use super::super::sources_host::{
        self, PackageReplaceState, PluginSourcesEnv, PluginSourcesHost, ResolvedServer,
    };
    use super::fetch::{
        self, CachedBundle, FetchOutcome, FetchRequest, FetchTag, FetchedPackage, PackageSnapshot,
        ScopeTracker, require_home_dir, resolve_packages, retain_failed_scope_packages,
        retained_reload_ids, spawn_fetch, step_stale_or_superseded, take_outcomes,
    };
    use super::reconcile::reconcile_window_packages;
    use super::staging::{StagedBundles, should_stage};

    struct ActivePackage {
        snapshot: PackageSnapshot,
        version: u64,
    }

    #[derive(Default)]
    struct ServerSlot {
        machine: SidecarGuiMachine,
        snapshot_rev: u64,
        /// Latest complete off-thread fetched set (`server_id -> FetchedPackage`).
        fetched: BTreeMap<String, FetchedPackage>,
        /// Stateless deterministic resolution of `fetched` (`plugin_id -> ActivePackage`).
        packages: BTreeMap<String, ActivePackage>,
        /// Desired package directories discovered from the latest snapshot (native local only).
        #[cfg(not(target_arch = "wasm32"))]
        desired_watch_dirs: Vec<PathBuf>,
        #[cfg(not(target_arch = "wasm32"))]
        dir_watcher: Option<DirResyncWatcher>,
        /// Active directories merged across all live windows on this server, with monotonic stamp.
        scopes: ScopeTracker,
    }

    #[derive(Default)]
    struct Coordinator {
        next_window_id: u64,
        next_pkg_version: u64,
        servers: BTreeMap<ServerKey, ServerSlot>,
        window_server: BTreeMap<u64, ServerKey>,
        staged: StagedBundles,
    }

    thread_local! {
        static COORD: RefCell<Coordinator> = RefCell::new(Coordinator::default());
        static REST_HOOK: Cell<bool> = const { Cell::new(false) };
    }

    fn ensure_rest_hook() { let _ = REST_HOOK.try_with(|r| { if !r.replace(true) { rune::register_thread_rest_hook(trim_rest); } }); }
    pub(super) fn trim_rest() { let _ = COORD.try_with(|cell| { if let Ok(mut c) = cell.try_borrow_mut() { c.staged.clear_all(); } }); }
    #[cfg(feature = "perf-monitor")]
    pub(super) fn staged_bundle_bytes() -> usize { COORD.try_with(|c| c.try_borrow().map_or(0, |g| g.staged.total_bytes())).unwrap_or(0) }
    fn update_staged<'a>(c: &mut Coordinator, key: &ServerKey, active: &ServerKey, stamp: u64, iter: impl IntoIterator<Item = &'a FetchedPackage>) {
        let is_active = *key == *active || key.is_sidecar() || c.window_server.values().any(|s| s == key);
        let Some(srv) = c.servers.get(key) else { c.staged.clear_server(key); return; };
        if !should_stage(srv.machine.state()) || !is_active { c.staged.clear_server(key); } else if srv.scopes.sidecar_stamp() == Some(stamp) && c.staged.stage(key, iter) { ensure_rest_hook(); }
    }

    fn now_ms() -> u64 {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        let start = *EPOCH.get_or_init(Instant::now);
        u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    enum SidecarTarget {
        Eligible { resolved: ResolvedServer, home_dir: Option<String>, include_home: bool, raw_stamp: u64, stamp: u64 },
        Unavailable { stamp: u64, reason: UnavailableReason },
    }

    fn combined_rev(c: &Coordinator, active: &ServerKey) -> u64 {
        let own = c.servers.get(&ServerKey::sidecar()).map_or(0, |s| s.snapshot_rev);
        if active.is_sidecar() {
            own
        } else {
            let act = c.servers.get(active).map_or(0, |s| s.snapshot_rev);
            own.rotate_left(32) ^ act.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        }
    }

    fn sync_window_scopes(host: &dyn PluginSourcesHost, env: PluginSourcesEnv) {
        let Some(slot) = host.try_sidecar_sync_untracked() else { return; };
        let active = host.active_server_key();
        let ver = host.project_scope_version();
        let wid = slot.window_id.get();
        if wid != 0 && slot.scope_ver.get() == ver && COORD.with_borrow(|c| c.window_server.get(&wid) == Some(&active)) {
            return;
        }
        let sidecar = ServerKey::sidecar();
        let own_home = if (env.is_local_sidecar)(&sidecar) && !cfg!(target_arch = "wasm32") { (env.home_dir)() } else { String::new() };
        let own_dirs = host.server_project_dirs(&sidecar, own_home.trim());
        let active_dirs = (!active.is_sidecar()).then(|| host.server_project_dirs(&active, ""));
        COORD.with_borrow_mut(|c| {
            let wid = if wid != 0 { wid } else {
                c.next_window_id = c.next_window_id.wrapping_add(1).max(1);
                slot.window_id.set(c.next_window_id);
                c.next_window_id
            };
            if let Some(prev) = c.window_server.insert(wid, active.clone()) && prev != active && !prev.is_sidecar() {
                if let Some(old) = c.servers.get_mut(&prev) { old.scopes.remove_window(wid); }
                if !c.window_server.values().any(|s| s == &prev) { c.staged.clear_server(&prev); }
            }
            c.servers.entry(sidecar).or_default().scopes.set_window_dirs(wid, own_dirs);
            if let Some(dirs) = active_dirs { c.servers.entry(active).or_default().scopes.set_window_dirs(wid, dirs); }
            slot.scope_ver.set(ver);
        });
    }

    fn scope_stamp(host: &dyn PluginSourcesHost, env: PluginSourcesEnv, key: &ServerKey, raw: u64) -> u64 {
        sync_window_scopes(host, env);
        COORD.with_borrow_mut(|c| {
            let (servers, staged) = (&mut c.servers, &mut c.staged);
            let srv = servers.entry(key.clone()).or_default();
            srv.scopes.stamp_if_unchanged(raw).unwrap_or_else(|| { staged.clear_server(key); srv.scopes.sync_sidecar_stamp(raw) })
        })
    }

    pub(super) fn unregister_window(window_id: u64) {
        let _ = COORD.try_with(|cell| {
            if let Ok(mut c) = cell.try_borrow_mut() {
                if let Some(prev) = c.window_server.remove(&window_id) {
                    if let Some(srv) = c.servers.get_mut(&prev) { srv.scopes.remove_window(window_id); }
                    if !prev.is_sidecar() && !c.window_server.values().any(|s| s == &prev) { c.staged.clear_server(&prev); }
                }
                if let Some(own) = c.servers.get_mut(&ServerKey::sidecar()) { own.scopes.remove_window(window_id); }
                if c.window_server.is_empty() { c.staged.clear_all(); }
            }
        });
    }

    /// Returns `(raw_stamp, include_home, allowed)` after `sync_window_scopes` has updated `key`.
    fn target_gate(host: &dyn PluginSourcesHost, resolved: &ResolvedServer, key: &ServerKey) -> (u64, bool, bool) {
        if resolved.is_local_sidecar && !cfg!(target_arch = "wasm32") { return (resolved.stamp, true, true); }
        let home_on = host.remote_gui_plugins_flag(key, None).unwrap_or(false);
        let mut raw = if home_on { resolved.stamp ^ 0x517c_c1b7_2722_0a95 } else { resolved.stamp };
        let any_dir = COORD.with_borrow(|c| c.servers.get(key).is_some_and(|srv| {
            srv.scopes.active_dirs().iter().enumerate().fold(false, |acc, (i, d)| {
                if !host.remote_gui_plugins_flag(key, Some(d)).unwrap_or(home_on) { return acc; }
                raw = raw.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (i as u64 + 1);
                true
            })
        }));
        (raw, home_on, home_on || any_dir)
    }

    fn inspect_sidecar_target(host: &dyn PluginSourcesHost, env: PluginSourcesEnv, key: &ServerKey) -> SidecarTarget {
        sync_window_scopes(host, env);
        let Some(resolved) = (env.resolve_server)(key) else {
            return SidecarTarget::Unavailable { stamp: scope_stamp(host, env, key, (env.sidecar_stamp)()), reason: UnavailableReason::NoLocalSidecar };
        };
        let (raw_stamp, include_home, allowed) = target_gate(host, &resolved, key);
        let stamp = scope_stamp(host, env, key, raw_stamp);
        if !allowed { return SidecarTarget::Unavailable { stamp, reason: UnavailableReason::FlagDisabled }; }
        let home_dir = if resolved.is_local_sidecar {
            let Some(h) = require_home_dir(env) else { return SidecarTarget::Unavailable { stamp, reason: UnavailableReason::NoHomeDir }; };
            Some(h)
        } else { None };
        SidecarTarget::Eligible { resolved, home_dir, include_home, raw_stamp, stamp }
    }

    pub(super) fn has_pending_work(host: &dyn PluginSourcesHost) -> bool {
        let env = sources_host::env();
        if (env.flag)("--no-plugins") || !host.is_live() || !host.window_ready_for_packages() { return false; }
        if fetch::has_pending_outcomes() { return true; }
        let Some(slot) = host.try_sidecar_sync_untracked() else { return false; };
        let active = host.active_server_key();
        if slot.applied_server.borrow().as_ref() != Some(&active) { return true; }
        sync_window_scopes(host, env);
        let (sidecar, ms) = (ServerKey::sidecar(), now_ms());
        for key in [&sidecar].into_iter().chain((!active.is_sidecar()).then_some(&active)) {
            let raw = (env.resolve_server)(key).map_or_else(|| (env.sidecar_stamp)(), |r| target_gate(host, &r, key).0);
            let stamp = scope_stamp(host, env, key, raw);
            if COORD.with_borrow(|c| {
                let Some(srv) = c.servers.get(key) else { return true; };
                #[cfg(not(target_arch = "wasm32"))]
                if srv.dir_watcher.as_ref().is_some_and(DirResyncWatcher::has_dirty) { return true; }
                srv.machine.needs_poll(stamp, ms)
            }) { return true; }
        }
        COORD.with_borrow(|c| slot.applied_rev.get() != combined_rev(c, &active))
    }

    pub(super) fn next_retry_due_clock(host: &dyn PluginSourcesHost, now_clock: f64) -> Option<f64> {
        if !now_clock.is_finite() { return None; }
        let active = host.active_server_key();
        let sidecar = ServerKey::sidecar();
        let ms = now_ms();
        let rem_ms = COORD.with_borrow(|c| {
            [&sidecar].into_iter().chain((!active.is_sidecar()).then_some(&active))
                .filter_map(|k| match c.servers.get(k)?.machine.state() {
                    state @ SidecarGuiState::RetryWait { .. } => state.retry_wait_remaining_ms(ms),
                    _ => None,
                })
                .min()
        })?;
        Some(now_clock + Duration::from_millis(rem_ms).as_secs_f64())
    }

    pub(super) fn on_plugins_updated(host: &mut dyn PluginSourcesHost, server: &ServerKey) {
        let env = sources_host::env();
        if (env.flag)("--no-plugins") { return; }
        request_resync(host, env, server);
    }

    pub(super) fn retry_if_failed(host: &mut dyn PluginSourcesHost, server: &ServerKey) {
        let env = sources_host::env();
        if (env.flag)("--no-plugins") { return; }
        let failed = COORD.with_borrow(|c| c.servers.get(server).is_some_and(|s| matches!(s.machine.state(), SidecarGuiState::Failed { .. })));
        if failed {
            request_resync(host, env, server);
        } else {
            host.mark_poll_dirty();
            host.wake_untracked();
        }
    }

    /// Queues an explicit GUI plugin resync for `server` (triggered by SSE `plugin.updated`,
    /// reconnect, or a watched local package directory changing on disk).
    fn request_resync(host: &mut dyn PluginSourcesHost, env: PluginSourcesEnv, server: &ServerKey) {
        if (env.flag)("--no-plugins") { return; }
        COORD.with_borrow_mut(|c| {
            if let Some(srv) = c.servers.get_mut(server) { let _ = srv.machine.step(SidecarGuiEvent::ResyncRequested); }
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
        let active = host.active_server_key();
        let accepted = COORD.with_borrow_mut(|c| {
            let Some(generation) = adopted_ver else { return false; };
            let sidecar = ServerKey::sidecar();
            for key in [&active].into_iter().chain((!active.is_sidecar()).then_some(&sidecar)) {
                if let Some(srv) = c.servers.get_mut(key) && srv.packages.get(plugin_id).is_some_and(|pkg| pkg.version == generation && pkg.snapshot.origin.dir() == dir.as_deref()) {
                    let _ = srv.machine.step(SidecarGuiEvent::ReloadRequested(PackageReloadRequest { plugin_id: plugin_id.to_owned(), directory: dir, generation }));
                    return true;
                }
            }
            false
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
    pub(crate) fn note_remote_gui_server(_server: &ServerKey) {}

    pub(crate) fn server_id_for(key: &ServerKey, manifest_id: &str) -> Option<String> {
        COORD.with_borrow(|c| c.servers.get(key)?.packages.get(manifest_id).map(|p| p.snapshot.server_id.clone()))
    }

    /// Called by `sync::finish_completed_package_teardowns` once a package teardown barrier finishes
    /// across all live windows so waiting replacements adopt immediately.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn on_package_teardown_completed() {
        COORD.with_borrow_mut(|c| {
            for srv in c.servers.values_mut() { srv.snapshot_rev = srv.snapshot_rev.wrapping_add(1).max(1); }
        });
        (sources_host::env().wake_all_windows)();
    }

    #[cfg(target_arch = "wasm32")]
    fn sync_package_dir_watcher(_c: &mut ServerSlot, _waker: Option<rune::Waker>, _wake_all_windows: fn()) {}

    #[cfg(not(target_arch = "wasm32"))]
    fn sync_package_dir_watcher(
        c: &mut ServerSlot,
        waker: Option<rune::Waker>,
        wake_all_windows: fn(),
    ) {
        let mut next_dirs: Vec<PathBuf> = c
            .fetched
            .values()
            .filter(|p| p.found.server.is_none())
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

        let active = host.active_server_key();
        let listed = (env.listed_server_keys)();
        let wid = host.try_sidecar_sync_untracked().map_or(0, |s| s.window_id.get());
        COORD.with_borrow_mut(|c| {
            c.servers.retain(|k, _| *k == active || k.is_sidecar() || listed.contains(k));
            let (servers, wins, staged) = (&c.servers, &c.window_server, &mut c.staged);
            staged.retain_servers(|k| servers.contains_key(k) && (*k == active || k.is_sidecar() || wins.iter().any(|(&w, s)| w != wid && s == k)));
        });

        // 0. Drain coordinator-owned package directory watchers (native local sidecar only).
        #[cfg(not(target_arch = "wasm32"))]
        COORD.with_borrow_mut(|c| {
            for srv in c.servers.values_mut() {
                if srv.dir_watcher.as_ref().is_some_and(DirResyncWatcher::take_dirty) {
                    let _ = srv.machine.step(SidecarGuiEvent::ResyncRequested);
                    changed = true;
                }
            }
        });

        // 1. Observe the own/sidecar server and (when different) the active server.
        let sidecar = ServerKey::sidecar();
        for key in [&sidecar].into_iter().chain((!active.is_sidecar()).then_some(&active)) {
            match inspect_sidecar_target(host, env, key) {
                SidecarTarget::Eligible { stamp, .. } => {
                    let effects = COORD.with_borrow_mut(|c| c.servers.entry(key.clone()).or_default().machine.step(SidecarGuiEvent::ObservedEligible { stamp, now_ms: ms }));
                    changed |= run_effects(host, env, key, effects, None, tx);
                }
                SidecarTarget::Unavailable { stamp, reason } => {
                    let effects = COORD.with_borrow_mut(|c| { c.staged.clear_server(key); c.servers.entry(key.clone()).or_default().machine.step(SidecarGuiEvent::ObservedUnavailable { stamp, reason }) });
                    changed |= run_effects(host, env, key, effects, Some(BTreeMap::new()), tx);
                }
            }
        }

        // 2. Drain completed background fetches, routed by `tag.server_key`.
        for outcome in take_outcomes() {
            let key = outcome.tag().server_key.clone();
            let outcome = match outcome {
                FetchOutcome::Superseded { tag, packages } => {
                    let effects = COORD.with_borrow_mut(|c| {
                        let fx = { let Some(srv) = c.servers.get_mut(&key) else { c.staged.clear_server(&key); return Vec::new(); }; let cur = srv.scopes.snapshot().1; step_stale_or_superseded(&mut srv.machine, &tag, cur).unwrap_or_else(|| srv.machine.step(SidecarGuiEvent::FetchSuperseded { attempt: tag.attempt, stamp: cur })) };
                        update_staged(c, &key, &active, tag.sidecar_stamp, &packages);
                        fx
                    });
                    changed |= run_effects(host, env, &key, effects, None, tx);
                    continue;
                }
                other => other,
            };
            let Some(superseded) = COORD.with_borrow_mut(|c| {
                let fx = { let srv = c.servers.get_mut(&key)?; step_stale_or_superseded(&mut srv.machine, outcome.tag(), srv.scopes.snapshot().1) };
                if fx.is_some() && let FetchOutcome::Fetched { packages, tag, .. } = &outcome { update_staged(c, &key, &active, tag.sidecar_stamp, packages); }
                else if fx.is_some() && c.servers.get(&key).is_some_and(|s| !should_stage(s.machine.state())) { c.staged.clear_server(&key); }
                Some(fx)
            }) else { continue; };
            if let Some(effects) = superseded {
                changed |= run_effects(host, env, &key, effects, None, tx);
                continue;
            }
            match outcome {
                FetchOutcome::Fetched { tag, mut packages, failed_dirs, failed_ids, partial_error } => {
                    let Some((effects, fetched_map, applied_diff)) = COORD.with_borrow_mut(|c| {
                        let (effects, fetched_map, applied_diff) = {
                        let srv = c.servers.get_mut(&key)?;
                        let deferred_reloads = if failed_dirs.is_empty() && failed_ids.is_empty() {
                            BTreeSet::new()
                        } else {
                            let retained = retain_failed_scope_packages(&mut packages, &srv.fetched, &failed_dirs, &failed_ids, &srv.scopes);
                            retained_reload_ids(srv.machine.state(), |id, req| {
                                srv.packages.get(id).is_some_and(|pkg| retained.contains(&pkg.snapshot.server_id) && pkg.version == req.generation && pkg.snapshot.origin.dir() == req.directory.as_deref())
                            })
                        };
                        let mut fetched_map = BTreeMap::new();
                        let mut entries = Vec::with_capacity(packages.len());
                        for pkg in packages {
                            entries.push(pkg.entry.clone());
                            fetched_map.insert(pkg.entry.server_id.clone(), pkg);
                        }
                        let ev = SidecarGuiEvent::Fetched { attempt: tag.attempt, sidecar_gen: tag.sidecar_gen, entries, partial_error, deferred_reloads, now_ms: ms };
                        let effects = srv.machine.step(ev);
                        let applied_diff = effects.iter().any(|e| matches!(e, SidecarGuiEffect::ApplyDiff(_)));
                        (effects, fetched_map, applied_diff) };
                        if !applied_diff { update_staged(c, &key, &active, tag.sidecar_stamp, fetched_map.values()); }
                        Some((effects, fetched_map, applied_diff))
                    }) else { continue; };
                    let _ = applied_diff;
                    changed |= run_effects(host, env, &key, effects, Some(fetched_map), tx);
                    #[cfg(not(target_arch = "wasm32"))]
                    if !applied_diff {
                        let waker = host.waker();
                        COORD.with_borrow_mut(|c| {
                            if let Some(srv) = c.servers.get_mut(&key) && !srv.desired_watch_dirs.is_empty() && srv.dir_watcher.as_ref().is_none_or(|w| !w.all_registered()) {
                                sync_package_dir_watcher(srv, waker, env.wake_all_windows);
                            }
                        });
                    }
                }
                FetchOutcome::Unsupported { tag } => {
                    let ev = SidecarGuiEvent::Unsupported { attempt: tag.attempt, sidecar_gen: tag.sidecar_gen };
                    let effects = COORD.with_borrow_mut(|c| { let Some(srv) = c.servers.get_mut(&key) else { c.staged.clear_server(&key); return Vec::new(); }; let fx = srv.machine.step(ev); if !should_stage(srv.machine.state()) { c.staged.clear_server(&key); } fx });
                    changed |= run_effects(host, env, &key, effects, Some(BTreeMap::new()), tx);
                }
                FetchOutcome::Failed { tag, error } => {
                    let ev = SidecarGuiEvent::FetchFailed { attempt: tag.attempt, sidecar_gen: tag.sidecar_gen, error, now_ms: ms };
                    let effects = COORD.with_borrow_mut(|c| { let Some(srv) = c.servers.get_mut(&key) else { c.staged.clear_server(&key); return Vec::new(); }; let fx = srv.machine.step(ev); if !should_stage(srv.machine.state()) { c.staged.clear_server(&key); } fx });
                    changed |= run_effects(host, env, &key, effects, None, tx);
                }
                FetchOutcome::Superseded { .. } => {}
            }
        }

        // 3. Reconcile this window's merged `Tier::Package` entries (own server + active server; active wins on ID collision).
        let (target_rev, desired): (u64, Vec<(String, PackageSnapshot, u64)>) = COORD.with_borrow(|c| {
            let mut merged: BTreeMap<String, (PackageSnapshot, u64)> = BTreeMap::new();
            for key in [&sidecar].into_iter().chain((!active.is_sidecar()).then_some(&active)) {
                if let Some(s) = c.servers.get(key) {
                    for (id, p) in &s.packages { merged.insert(id.clone(), (p.snapshot.clone(), p.version)); }
                }
            }
            (combined_rev(c, &active), merged.into_iter().map(|(id, (s, v))| (id, s, v)).collect())
        });
        let (prev_server, applied_rev, wid) = {
            let s = host.sidecar_sync_untracked();
            (s.applied_server.borrow().clone(), s.applied_rev.get(), s.window_id.get())
        };
        let switched = prev_server.as_ref() != Some(&active);
        if switched || applied_rev != target_rev {
            let stop_stale = switched && prev_server.as_ref().is_some_and(|prev| COORD.with_borrow(|c| !c.window_server.iter().any(|(&w, k)| w != wid && k == prev)));
            changed |= reconcile_window_packages(host, desired, stop_stale);
            let s = host.sidecar_sync_untracked();
            *s.applied_server.borrow_mut() = Some(active);
            s.applied_rev.set(target_rev);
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
        key: &ServerKey,
        effects: Vec<SidecarGuiEffect>,
        mut fetched: Option<BTreeMap<String, FetchedPackage>>,
        tx: &mut Tx,
    ) -> bool {
        let mut changed = false;
        for effect in effects {
            match effect {
                SidecarGuiEffect::StartFetch { attempt, sidecar_gen } => match inspect_sidecar_target(host, env, key) {
                    SidecarTarget::Eligible { resolved, home_dir, include_home, raw_stamp, .. } => {
                        let include_files = !resolved.is_local_sidecar || cfg!(target_arch = "wasm32");
                        let (mut project_dirs, scope_gen, cached, latest_scope_gen) = COORD.with_borrow_mut(|c| {
                            let (servers, staged) = (&mut c.servers, &c.staged);
                            let srv = servers.entry(key.clone()).or_default();
                            let (dirs, sgen) = srv.scopes.snapshot();
                            let mut cached: BTreeMap<String, CachedBundle> = if include_files {
                                srv.fetched.iter().filter(|(_, p)| p.found.error.is_none()).map(|(id, p)| (id.clone(), (p.entry.revision.clone(), p.found.origin.clone(), p.found.manifest.clone(), p.found.hash.clone()))).collect()
                            } else { BTreeMap::new() };
                            if include_files { staged.extend_cached(key, &mut cached); }
                            (dirs, sgen, cached, srv.scopes.latest_gen())
                        });
                        if include_files { project_dirs.retain(|d| host.remote_gui_plugins_flag(key, Some(d)).unwrap_or(include_home)); }
                        let managed = resolved.is_local_sidecar && (env.is_managed_sidecar)();
                        let tag = FetchTag { server_key: key.clone(), attempt, sidecar_gen, scope_gen, sidecar_stamp: raw_stamp };
                        spawn_fetch(FetchRequest { server: resolved.server, server_key: key.clone(), server_label: resolved.label, is_local: resolved.is_local_sidecar, include_files, include_home, home_dir, project_dirs, managed, cached, latest_scope_gen, tag }, host.waker(), env.wake_all_windows);
                    }
                    SidecarTarget::Unavailable { stamp, reason } => {
                        let follow = COORD.with_borrow_mut(|c| { c.staged.clear_server(key); c.servers.entry(key.clone()).or_default().machine.step(SidecarGuiEvent::ObservedUnavailable { stamp, reason }) });
                        changed |= run_effects(host, env, key, follow, Some(BTreeMap::new()), tx);
                    }
                },
                SidecarGuiEffect::ApplyDiff(diff) => {
                    if let Some(next_fetched) = fetched.take() {
                        changed |= apply_complete_snapshot(host, env, key, next_fetched, diff.force_reloads);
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
        same_dir: bool,
        has_app: bool,
    }

    fn apply_complete_snapshot(
        host: &mut dyn PluginSourcesHost,
        env: PluginSourcesEnv,
        key: &ServerKey,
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

        COORD.with_borrow_mut(|coord| {
            coord.staged.clear_server(key);
            let next_ver = &mut coord.next_pkg_version;
            let c = coord.servers.entry(key.clone()).or_default();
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
                        *next_ver = next_ver.wrapping_add(1).max(1);
                        let version = *next_ver;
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
                            *next_ver = next_ver.wrapping_add(1).max(1);
                            let version = *next_ver;
                            replaced.push(ReplacedPackage {
                                id: id.clone(),
                                only_options: false,
                                now_refused: false,
                                forced_reload: true,
                                same_dir: prev.snapshot.origin.dir().is_some(),
                                has_app: prev.snapshot.manifest.app.is_some() || next_snap.manifest.app.is_some(),
                            });
                            updated_packages.insert(id, ActivePackage { snapshot: next_snap, version });
                        } else {
                            updated_packages.insert(id, ActivePackage { snapshot: prev.snapshot.clone(), version: prev.version });
                        }
                    }
                    Some(prev) => {
                        let only_options = prev.snapshot.only_options_changed(&next_snap);
                        let now_refused = next_snap.error.is_some();
                        let same_dir = prev.snapshot.origin.dir().is_some()
                            && prev.snapshot.origin.dir() == next_snap.origin.dir();
                        let has_app = prev.snapshot.manifest.app.is_some() || next_snap.manifest.app.is_some();
                        *next_ver = next_ver.wrapping_add(1).max(1);
                        let version = *next_ver;
                        replaced.push(ReplacedPackage {
                            id: id.clone(), only_options, now_refused, forced_reload: false, same_dir, has_app,
                        });
                        updated_packages.insert(id, ActivePackage { snapshot: next_snap, version });
                    }
                }
            }

            c.packages = updated_packages;
            if !removed_ids.is_empty() || !replaced.is_empty() || added_any {
                c.snapshot_rev = c.snapshot_rev.wrapping_add(1).max(1);
            }
        });

        if (env.is_local_sidecar)(key) { (env.invalidate_local_options)(); }
        let mut changed = false;
        let active = host.active_server_key();
        if active != *key && !key.is_sidecar() {
            if !removed_ids.is_empty() || !replaced.is_empty() || added_any { (env.wake_all_windows)(); }
            return false;
        }
        let shadowed = |id: &str| key.is_sidecar() && !active.is_sidecar() && COORD.with_borrow(|c| c.servers.get(&active).is_some_and(|s| s.packages.contains_key(id)));

        for id in &removed_ids {
            if shadowed(id) { continue; }
            let had_local = host.remove_package_plugin(id);
            changed |= had_local;
            host.broadcast_package_teardown(id, true, had_local);
        }

        for r in &replaced {
            if shadowed(&r.id) { continue; }
            // Preserve `Disabled` without triggering a cross-window teardown when only `options`
            // changed on a non-running package.
            let skip_teardown = r.only_options
                && !r.forced_reload
                && !host.app_half_is_package(&r.id)
                && host.package_replace_state(&r.id) == Some(PackageReplaceState::Disabled);
            // Same-dir local update (file edit, options, or forced reload) on a running package
            // without an app half preserves `BindHotState` via in-place reload in reconcile.
            let preserve_hot = !r.now_refused
                && r.same_dir
                && !r.has_app
                && !host.app_half_is_package(&r.id)
                && host.package_replace_state(&r.id) == Some(PackageReplaceState::Running)
                && (env.is_local_sidecar)(key)
                && !cfg!(target_arch = "wasm32");
            if skip_teardown || preserve_hot {
                continue;
            }
            // Coordinate package-only teardown once across every live window without mutating
            // the owner's `PluginAuth` (preserves disabled switches and higher-priority owners).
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
pub(crate) use imp::{note_remote_gui_server, server_id_for};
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
    imp::next_retry_due_clock(app, *app.clock)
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
#[inline]
pub(crate) fn on_plugins_updated(app: &mut crate::App, server: &opencode_kit::servers::ServerKey) {
    imp::on_plugins_updated(app, server);
}

/// Retries local-sidecar GUI plugin discovery when switching back to the local sidecar only
/// if discovery previously exhausted retries (`SidecarGuiState::Failed`), avoiding routine
/// HTTP resyncs on healthy tab switches while keeping failed-discovery recovery intact.
#[inline]
pub(crate) fn retry_if_failed(app: &mut crate::App, server: &opencode_kit::servers::ServerKey) {
    imp::retry_if_failed(app, server);
}

#[inline]
pub(in crate::plugin_host::runtime) fn commit_applied_version(
    app: &crate::App,
    id: &str,
    ver: u64,
) {
    imp::commit_applied_version(app, id, ver);
}

#[inline]
pub(in crate::plugin_host::runtime) fn unregister_window(window_id: u64) { imp::unregister_window(window_id); }

/// Clears all staged (uncommitted) remote/web GUI plugin bundles on this UI thread.
pub(crate) fn trim_rest() { imp::trim_rest(); }

/// Estimated heap bytes held by staged (uncommitted) remote/web GUI plugin bundles.
#[cfg(feature = "perf-monitor")]
pub(crate) fn staged_bundle_bytes() -> usize { imp::staged_bundle_bytes() }
