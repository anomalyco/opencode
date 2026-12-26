//! Cross-window synchronization of plugin enable/disable, trust transitions, and package teardown.
//!
//! Uses a per-plugin authoritative generation table (`plugin_id -> PluginAuth`) rather than a
//! bounded event ring so:
//! - Unrelated plugins can never be skipped by a shared sequence watermark or evicted by churn.
//! - Every disable or trust invalidation bumps `stop_rev`, forcing every sibling window with
//!   `applied_stop_rev < current.stop_rev` to stop & forget its old `window_half` VM first even
//!   across rapid `Enable -> Disable -> Enable` sequences.
//! - Shared `app_half::stop` / `server_sources::forget` is coordinated behind a generation-scoped
//!   teardown barrier until all live sibling windows acknowledge stopping (or close), and any
//!   intervening enable waits until teardown finishes cleanly.
//! - Third-party trust invalidation and grant refresh `Origin::Dir.files` and drop stale cached
//!   compilations before allowing a sibling window to load.
//! - `Tier::Package` removals and same-ID replacements run through a completely separate
//!   `package_teardowns` table keyed by monotonic `pkg_rev` so package teardowns never overwrite
//!   the owner's `PluginAuth` (`disabled` switch or trust state) and never touch higher-priority
//!   `Dev`, `Override`, `Bundled`, or `User` plugins.
//!
//! All window handles, liveness checks, and shared-service effects route through
//! [`super::host::PluginLifecycleHost`]; only `apply_stop_in_app` and `apply_settled_in_app`
//! bridge the untouched `sync/apply.rs` sibling in PR 1 of 2.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    use opencode_plugin_runtime::sources::Tier;
    use rune::Tx;

    use super::super::host::{DirFiles, PluginLifecycleHost, RoAction as R};

    type DeferKey = (String, Tier, Option<PathBuf>);
    thread_local! {
        static DEFERRED: RefCell<Vec<(DeferKey, Option<String>)>> = const { RefCell::new(Vec::new()) };
    }
    fn clear_deferred(id: &str) { DEFERRED.with_borrow_mut(|m| m.retain(|((k, ..), _)| k != id)); }

    #[inline] pub(in crate::plugin_host::runtime) fn poll_window(_host: &mut dyn PluginLifecycleHost, _tx: &mut Tx) -> bool { false }
    #[inline] pub(in crate::plugin_host::runtime) fn has_pending_teardown(_id: &str) -> bool { false }
    #[inline] pub(in crate::plugin_host::runtime) fn has_pending_package_teardown(_id: &str) -> bool { false }
    #[inline] pub(in crate::plugin_host::runtime) fn broadcast_package_teardown(sender: &dyn PluginLifecycleHost, id: &str, forget_server_sources: bool, _had_package_window: bool) {
        sender.run_ro(R::StopAppHalf(id));
        if forget_server_sources { sender.run_ro(R::ForgetServerSources(id)); }
    }
    #[inline] pub(in crate::plugin_host::runtime) fn broadcast_disable(sender: &dyn PluginLifecycleHost, id: &str, _revoke_trust: bool) {
        clear_deferred(id);
        sender.run_ro(R::StopAppHalf(id));
        sender.run_ro(R::ForgetServerSources(id));
    }
    #[inline] pub(in crate::plugin_host::runtime) fn broadcast_enable(_sender: &dyn PluginLifecycleHost, id: &str) -> bool { clear_deferred(id); true }
    #[inline] pub(in crate::plugin_host::runtime) fn broadcast_trust_granted(_sender: &dyn PluginLifecycleHost, id: &str, _hash: String, _durable: bool, _files: Option<DirFiles>) -> bool { clear_deferred(id); true }
    #[inline] pub(in crate::plugin_host::runtime) fn broadcast_trust_deferred(_sender: &dyn PluginLifecycleHost, id: &str, hash: Option<String>, tier: Tier, dir: Option<PathBuf>) {
        DEFERRED.with_borrow_mut(|m| {
            if let Some((_, slot)) = m.iter_mut().find(|((k, t, d), _)| k == id && *t == tier && d.as_deref() == dir.as_deref()) {
                *slot = hash;
            } else {
                m.push(((id.to_owned(), tier, dir), hash));
            }
        });
    }
    #[inline] pub(in crate::plugin_host::runtime) fn is_trust_deferred(id: &str, tier: Tier, dir: Option<&Path>, hash: &str) -> bool {
        DEFERRED.with_borrow(|m| {
            m.iter().any(|((k, t, d), h)| k == id && *t == tier && d.as_deref() == dir && h.as_deref().is_none_or(|x| x == hash))
        })
    }
    #[inline] pub(in crate::plugin_host::runtime) fn broadcast_trust_invalidated(sender: &dyn PluginLifecycleHost, id: &str, _hash: String, _files: Option<DirFiles>) {
        clear_deferred(id);
        sender.run_ro(R::StopAppHalf(id));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[path = "sync"]
mod imp {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use opencode_plugin_runtime::sources::Tier;
    use rune::Tx;

    mod apply;
    pub(super) use super::super::host::DirFiles;
    use super::super::host::{
        HostQuery as Q, HostText, PluginLifecycleHost, RoAction as R, WindowPeer,
    };
    use super::super::reap;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(in crate::plugin_host::runtime) struct DeferredOwner {
        pub(super) tier: Tier,
        pub(super) dir: Option<PathBuf>,
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub(in crate::plugin_host::runtime) enum TrustSync {
        #[default]
        Unchanged,
        Revoked,
        Granted { hash: String, durable: bool, files: Option<DirFiles> },
        Deferred { hash: Option<String>, owner: DeferredOwner },
        Invalidated { hash: String, files: Option<DirFiles> },
    }

    #[derive(Clone, Debug)]
    struct TeardownBarrier {
        stop_rev: u64,
        forget_server_sources: bool,
        pending_windows: BTreeSet<String>,
        pending_enable: bool,
    }

    #[derive(Clone, Debug, Default)]
    pub(in crate::plugin_host::runtime) struct PluginAuth {
        rev: u64,
        stop_rev: u64,
        pub(super) server: Option<String>,
        pub(super) disabled: bool,
        pub(super) trust: TrustSync,
        teardown: Option<TeardownBarrier>,
    }

    /// Package-only teardown barrier kept completely separate from `PluginAuth` so package
    /// removals and same-ID replacements never alter a plugin's `disabled` switch or trust state,
    /// and never stop higher-priority `Dev`/`Override`/`Bundled`/`User` owners.
    #[derive(Clone, Debug)]
    struct PackageTeardown {
        pkg_rev: u64,
        forget_server_sources: bool,
        had_package_window: bool,
        pending_windows: BTreeSet<String>,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct AppliedPlugin {
        rev: u64,
        stop_rev: u64,
    }

    struct LiveWindow {
        id: String,
        handle: WindowPeer,
        synced_global_rev: u64,
        applied: BTreeMap<String, AppliedPlugin>,
        applied_pkg_rev: BTreeMap<String, u64>,
    }

    #[derive(Default)]
    struct SyncState {
        global_rev: u64,
        next_pkg_rev: u64,
        plugins: BTreeMap<String, PluginAuth>,
        package_teardowns: BTreeMap<String, PackageTeardown>,
        windows: Vec<LiveWindow>,
    }

    thread_local! {
        static SYNC: RefCell<SyncState> = RefCell::new(SyncState::default());
    }

    struct CompletedBarriers {
        auth: Vec<(String, TeardownBarrier)>,
        packages: Vec<(String, PackageTeardown)>,
    }

    impl CompletedBarriers {
        fn is_empty(&self) -> bool { self.auth.is_empty() && self.packages.is_empty() }

        fn extend(&mut self, other: Self) {
            self.auth.extend(other.auth);
            self.packages.extend(other.packages);
        }
    }

    /// Compatibility forwarders for untouched `sync/apply.rs` in PR 1 of 2.
    pub(in crate::plugin_host::runtime::lifecycle) fn apply_stop_in_app(app: &mut crate::App, id: &str, auth: &PluginAuth) -> bool { apply::stop_plugin_in_window(app, id, auth) }
    pub(in crate::plugin_host::runtime::lifecycle) fn apply_settled_in_app(app: &mut crate::App, id: &str, auth: &PluginAuth) -> bool { apply::apply_settled_state(app, id, auth) }
    #[inline] fn window_id(host: &dyn PluginLifecycleHost) -> &str { host.text(HostText::WindowId).unwrap_or("") }

    fn prune_closed_windows(
        state: &mut SyncState,
        host: &dyn PluginLifecycleHost,
    ) -> CompletedBarriers {
        let mut dead = BTreeSet::new();
        state.windows.retain(|w| {
            let alive = host.query(Q::WindowAlive(&w.id));
            if !alive {
                dead.insert(w.id.clone());
            }
            alive
        });
        if dead.is_empty() {
            CompletedBarriers { auth: Vec::new(), packages: Vec::new() }
        } else {
            release_windows_from_barriers(state, &dead)
        }
    }

    fn release_windows_from_barriers(
        state: &mut SyncState,
        gone: &BTreeSet<String>,
    ) -> CompletedBarriers {
        let mut auth_done = Vec::new();
        for (plugin_id, auth) in &mut state.plugins {
            if let Some(barrier) = auth.teardown.as_mut() {
                for id in gone {
                    barrier.pending_windows.remove(id);
                }
                if barrier.pending_windows.is_empty()
                    && let Some(done) = auth.teardown.take()
                {
                    state.global_rev = state.global_rev.wrapping_add(1);
                    auth.rev = auth.rev.wrapping_add(1);
                    auth_done.push((plugin_id.clone(), done));
                }
            }
        }
        let mut pkg_done = Vec::new();
        let finished_pkg_ids: Vec<String> = state
            .package_teardowns
            .iter_mut()
            .filter_map(|(plugin_id, td)| {
                for id in gone {
                    td.pending_windows.remove(id);
                }
                td.pending_windows.is_empty().then(|| plugin_id.clone())
            })
            .collect();
        for plugin_id in finished_pkg_ids {
            if let Some(td) = state.package_teardowns.remove(&plugin_id) {
                state.global_rev = state.global_rev.wrapping_add(1);
                pkg_done.push((plugin_id, td));
            }
        }
        CompletedBarriers { auth: auth_done, packages: pkg_done }
    }

    fn finish_completed_teardowns(
        host: &dyn PluginLifecycleHost,
        completed: CompletedBarriers,
        exclude_notify: Option<&str>,
    ) {
        let mut any_re_enable = false;
        for (plugin_id, barrier) in completed.auth {
            host.run_ro(R::StopAppHalf(&plugin_id));
            if barrier.forget_server_sources {
                host.run_ro(R::ForgetServerSources(&plugin_id));
            }
            any_re_enable |= barrier.pending_enable;
        }
        let any_package = !completed.packages.is_empty();
        for (plugin_id, td) in completed.packages {
            let stopped_app = host.query(Q::AppHalfIsPackage(&plugin_id));
            if stopped_app {
                host.run_ro(R::StopAppHalf(&plugin_id));
            }
            if td.forget_server_sources
                && (stopped_app || td.had_package_window)
                && !host.query(Q::AppHalfExists(&plugin_id))
            {
                host.run_ro(R::ForgetServerSources(&plugin_id));
            }
        }
        if any_package {
            host.run_ro(R::OnPackageTeardownCompleted);
        }
        if any_re_enable {
            notify_live_windows(host, exclude_notify);
        }
    }

    /// True while `id` has an active cross-window auth teardown barrier awaiting sibling VM stops.
    pub(in crate::plugin_host::runtime) fn has_pending_teardown(id: &str) -> bool {
        SYNC.with_borrow(|state| state.plugins.get(id).is_some_and(|auth| auth.teardown.is_some()))
    }

    /// True while `id` has an active `Tier::Package`-only teardown barrier awaiting sibling windows.
    pub(in crate::plugin_host::runtime) fn has_pending_package_teardown(id: &str) -> bool {
        SYNC.with_borrow(|state| state.package_teardowns.contains_key(id))
    }

    /// Removes a closing window from cross-window sync targets and releases any teardown barriers
    /// waiting on it.
    pub(in crate::plugin_host::runtime) fn unregister(host: &dyn PluginLifecycleHost) {
        let win_id = window_id(host);
        if win_id.is_empty() {
            return;
        }
        let completed = SYNC.with_borrow_mut(|state| {
            state.windows.retain(|w| w.id != win_id);
            let mut gone = BTreeSet::new();
            gone.insert(win_id.to_owned());
            let mut done = release_windows_from_barriers(state, &gone);
            done.extend(prune_closed_windows(state, host));
            done
        });
        if !completed.is_empty() {
            finish_completed_teardowns(host, completed, Some(win_id));
        }
    }

    /// Ensures this window is registered and reconciles any per-plugin generation differences.
    pub(in crate::plugin_host::runtime) fn poll_window(host: &mut dyn PluginLifecycleHost, tx: &mut Tx) -> bool {
        !window_id(host).is_empty() && reconcile_window(host, tx)
    }

    fn ensure_sender_registered(
        state: &mut SyncState,
        sender: &dyn PluginLifecycleHost,
    ) -> Option<usize> {
        let win_id = window_id(sender);
        if win_id.is_empty() {
            return None;
        }
        if let Some(idx) = state.windows.iter().position(|w| w.id == win_id) {
            return Some(idx);
        }
        let handle = sender.window_peer()?;
        state.windows.push(LiveWindow {
            id: win_id.to_owned(),
            handle,
            synced_global_rev: 0,
            applied: BTreeMap::new(),
            applied_pkg_rev: BTreeMap::new(),
        });
        Some(state.windows.len() - 1)
    }

    fn begin_stop_barrier(
        sender: &dyn PluginLifecycleHost,
        id: &str,
        forget_server_sources: bool,
        mutate: impl FnOnce(&mut PluginAuth),
    ) {
        let sender_id = window_id(sender);
        let (completed_now, notify) = SYNC.with_borrow_mut(|state| {
            let mut completed = prune_closed_windows(state, sender);
            let sender_idx = ensure_sender_registered(state, sender);
            state.global_rev = state.global_rev.wrapping_add(1);
            let auth = state.plugins.entry(id.to_owned()).or_default();
            auth.rev = auth.rev.wrapping_add(1);
            auth.stop_rev = auth.stop_rev.wrapping_add(1);
            auth.server = sender.plugin_server(id);
            mutate(auth);
            let (rev, stop_rev) = (auth.rev, auth.stop_rev);
            let pending_windows: BTreeSet<String> = state
                .windows
                .iter()
                .filter(|w| w.id != sender_id)
                .map(|w| w.id.clone())
                .collect();
            let barrier = TeardownBarrier {
                stop_rev,
                forget_server_sources,
                pending_windows,
                pending_enable: false,
            };
            let notify = !barrier.pending_windows.is_empty();
            if notify {
                auth.teardown = Some(barrier);
            } else {
                auth.teardown = None;
                completed.auth.push((id.to_owned(), barrier));
            }
            if let Some(idx) = sender_idx {
                state.windows[idx]
                    .applied
                    .insert(id.to_owned(), AppliedPlugin { rev, stop_rev });
            }
            (completed, notify)
        });
        if !completed_now.is_empty() {
            finish_completed_teardowns(sender, completed_now, Some(sender_id));
        }
        if notify {
            notify_live_windows(sender, Some(sender_id));
        } else {
            sender.run_ro(R::BumpAndWakeAllWindows);
        }
    }

    fn begin_enable_or_grant(
        sender: &dyn PluginLifecycleHost,
        id: &str,
        mutate: impl FnOnce(&mut PluginAuth),
    ) -> bool {
        let sender_id = window_id(sender);
        let (start_now, completed_now) = SYNC.with_borrow_mut(|state| {
            let completed = prune_closed_windows(state, sender);
            let sender_idx = ensure_sender_registered(state, sender);
            state.global_rev = state.global_rev.wrapping_add(1);
            let auth = state.plugins.entry(id.to_owned()).or_default();
            auth.rev = auth.rev.wrapping_add(1);
            auth.disabled = false;
            auth.server = sender.plugin_server(id);
            mutate(auth);
            let (rev, stop_rev) = (auth.rev, auth.stop_rev);
            let deferred = if let Some(barrier) = auth.teardown.as_mut() {
                barrier.pending_enable = true;
                true
            } else {
                false
            };
            if !deferred && let Some(idx) = sender_idx {
                state.windows[idx]
                    .applied
                    .insert(id.to_owned(), AppliedPlugin { rev, stop_rev });
            }
            (!deferred, completed)
        });
        if !completed_now.is_empty() {
            finish_completed_teardowns(sender, completed_now, None);
        }
        notify_live_windows(sender, Some(sender_id));
        start_now
    }

    pub(in crate::plugin_host::runtime) fn broadcast_disable(sender: &dyn PluginLifecycleHost, id: &str, revoke_trust: bool) {
        begin_stop_barrier(sender, id, true, |auth| { auth.disabled = true; if revoke_trust { auth.trust = TrustSync::Revoked; } });
    }

    /// Broadcasts plugin enable across sibling windows. Returns `true` when the sender should
    /// start immediately, or `false` if deferred behind an active teardown barrier.
    pub(in crate::plugin_host::runtime) fn broadcast_enable(sender: &dyn PluginLifecycleHost, id: &str) -> bool {
        begin_enable_or_grant(sender, id, |auth| if matches!(auth.trust, TrustSync::Revoked) { auth.trust = TrustSync::Unchanged; })
    }

    /// Broadcasts third-party trust grant (`files` snapshot included so siblings refresh
    /// `Origin::Dir.files` and drop stale cached compilations before loading). Returns `true`
    /// when the sender should start immediately, or `false` if deferred behind a teardown barrier.
    pub(in crate::plugin_host::runtime) fn broadcast_trust_granted(
        sender: &dyn PluginLifecycleHost,
        id: &str,
        hash: String,
        durable: bool,
        files: Option<DirFiles>,
    ) -> bool {
        begin_enable_or_grant(sender, id, |auth| {
            auth.trust = TrustSync::Granted { hash, durable, files };
        })
    }

    /// True when the cross-window auth table holds a non-disabled "Not now" deferral matching
    /// `(id, tier, dir, hash)` so newly opened windows adopting an unchanged deferred plugin do
    /// not re-prompt while changed hashes or different owners still prompt.
    pub(in crate::plugin_host::runtime) fn is_trust_deferred(
        id: &str,
        tier: Tier,
        dir: Option<&Path>,
        hash: &str,
    ) -> bool {
        SYNC.with_borrow(|state| {
            state.plugins.get(id).is_some_and(|auth| {
                !auth.disabled
                    && matches!(
                        &auth.trust,
                        TrustSync::Deferred { hash: deferred_hash, owner }
                            if owner.tier == tier
                                && owner.dir.as_deref() == dir
                                && deferred_hash.as_deref().is_none_or(|h| h == hash)
                    )
            })
        })
    }

    pub(in crate::plugin_host::runtime) fn broadcast_trust_deferred(
        sender: &dyn PluginLifecycleHost,
        id: &str,
        hash: Option<String>,
        tier: Tier,
        dir: Option<PathBuf>,
    ) {
        let sender_id = window_id(sender);
        let completed_now = SYNC.with_borrow_mut(|state| {
            let completed = prune_closed_windows(state, sender);
            let sender_idx = ensure_sender_registered(state, sender);
            state.global_rev = state.global_rev.wrapping_add(1);
            let auth = state.plugins.entry(id.to_owned()).or_default();
            auth.rev = auth.rev.wrapping_add(1);
            auth.server = sender.plugin_server(id);
            auth.trust = TrustSync::Deferred { hash, owner: DeferredOwner { tier, dir } };
            let (rev, stop_rev) = (auth.rev, auth.stop_rev);
            if let Some(idx) = sender_idx {
                state.windows[idx]
                    .applied
                    .insert(id.to_owned(), AppliedPlugin { rev, stop_rev });
            }
            completed
        });
        if !completed_now.is_empty() {
            finish_completed_teardowns(sender, completed_now, Some(sender_id));
        }
        notify_live_windows(sender, Some(sender_id));
    }

    pub(in crate::plugin_host::runtime) fn broadcast_trust_invalidated(
        sender: &dyn PluginLifecycleHost,
        id: &str,
        hash: String,
        files: Option<DirFiles>,
    ) {
        begin_stop_barrier(sender, id, false, |auth| {
            auth.trust = TrustSync::Invalidated { hash, files };
        });
    }

    /// Coordinates `Tier::Package`-only teardown across all live sibling windows without touching
    /// `PluginAuth` (`disabled` or `trust`) or any higher-priority `Dev`/`Override`/`Bundled`/`User`
    /// owner sharing `id`.
    pub(in crate::plugin_host::runtime) fn broadcast_package_teardown(
        sender: &dyn PluginLifecycleHost,
        id: &str,
        forget_server_sources: bool,
        had_package_window: bool,
    ) {
        let sender_id = window_id(sender);
        let (completed_now, notify) = SYNC.with_borrow_mut(|state| {
            let mut completed = prune_closed_windows(state, sender);
            let sender_idx = ensure_sender_registered(state, sender);
            let pending_windows: BTreeSet<String> = state
                .windows
                .iter()
                .filter(|w| w.id != sender_id)
                .map(|w| w.id.clone())
                .collect();
            let prev = state.package_teardowns.remove(id);
            let merged_had =
                had_package_window || prev.as_ref().is_some_and(|p| p.had_package_window);
            let merged_forget =
                forget_server_sources || prev.as_ref().is_some_and(|p| p.forget_server_sources);
            state.next_pkg_rev = state.next_pkg_rev.wrapping_add(1).max(1);
            let pkg_rev = state.next_pkg_rev;
            state.global_rev = state.global_rev.wrapping_add(1);
            let td = PackageTeardown {
                pkg_rev,
                forget_server_sources: merged_forget,
                had_package_window: merged_had,
                pending_windows,
            };
            let notify = !td.pending_windows.is_empty();
            if notify {
                state.package_teardowns.insert(id.to_owned(), td);
            } else {
                completed.packages.push((id.to_owned(), td));
            }
            if let Some(idx) = sender_idx {
                state.windows[idx].applied_pkg_rev.insert(id.to_owned(), pkg_rev);
            }
            (completed, notify)
        });
        if !completed_now.is_empty() {
            finish_completed_teardowns(sender, completed_now, Some(sender_id));
        }
        if notify {
            notify_live_windows(sender, Some(sender_id));
        } else {
            sender.run_ro(R::BumpAndWakeAllWindows);
        }
    }

    fn notify_live_windows(host: &dyn PluginLifecycleHost, exclude_id: Option<&str>) {
        let targets: Vec<WindowPeer> = SYNC.with_borrow(|state| {
            state
                .windows
                .iter()
                .filter(|w| exclude_id != Some(w.id.as_str()))
                .map(|w| w.handle.clone())
                .collect()
        });
        for handle in targets {
            handle.update_if(reconcile_window);
        }
        host.run_ro(R::BumpAndWakeAllWindows);
    }

    fn reconcile_window(host: &mut dyn PluginLifecycleHost, tx: &mut Tx) -> bool {
        let win_id = window_id(host).to_owned();
        if win_id.is_empty() {
            return false;
        }
        type Work = (u64, Vec<(String, AppliedPlugin, PluginAuth)>, Vec<(String, u64)>);
        let work: Option<Work> = SYNC.with_borrow_mut(|state| {
            let idx = match state.windows.iter().position(|w| w.id == win_id) {
                Some(idx) => idx,
                None => {
                    let handle = host.window_peer()?;
                    state.windows.push(LiveWindow {
                        id: win_id.clone(),
                        handle,
                        synced_global_rev: 0,
                        applied: BTreeMap::new(),
                        applied_pkg_rev: BTreeMap::new(),
                    });
                    state.windows.len() - 1
                }
            };
            let any_barrier = state.plugins.values().any(|a| {
                a.teardown.as_ref().is_some_and(|b| b.pending_windows.contains(&win_id))
            }) || state
                .package_teardowns
                .values()
                .any(|td| td.pending_windows.contains(&win_id));
            if state.windows[idx].synced_global_rev == state.global_rev && !any_barrier {
                return None;
            }
            let target_global = state.global_rev;
            let mut due_auth = Vec::new();
            for (plugin_id, auth) in &state.plugins {
                let applied = state.windows[idx].applied.get(plugin_id).copied().unwrap_or_default();
                let barrier_waiting = auth
                    .teardown
                    .as_ref()
                    .is_some_and(|b| b.pending_windows.contains(&win_id));
                if applied.stop_rev < auth.stop_rev || applied.rev < auth.rev || barrier_waiting {
                    due_auth.push((plugin_id.clone(), applied, auth.clone()));
                }
            }
            let mut due_pkg = Vec::new();
            for (plugin_id, td) in &state.package_teardowns {
                let seen_rev = state.windows[idx].applied_pkg_rev.get(plugin_id).copied().unwrap_or(0);
                if seen_rev < td.pkg_rev || td.pending_windows.contains(&win_id) {
                    due_pkg.push((plugin_id.clone(), td.pkg_rev));
                }
            }
            if due_auth.is_empty() && due_pkg.is_empty() {
                state.windows[idx].synced_global_rev = target_global;
                return None;
            }
            Some((target_global, due_auth, due_pkg))
        });
        let Some((target_global, due_auth, due_pkg)) = work else {
            return false;
        };
        let mut changed = false;
        let mut all_settled = true;

        // Apply package-only teardowns first (never mutates `PluginAuth`).
        for (plugin_id, pkg_rev) in due_pkg {
            let had_pkg = reap::remove_package_plugin(host, &plugin_id);
            changed |= had_pkg;
            let completed = SYNC.with_borrow_mut(|state| {
                if let Some(w) = state.windows.iter_mut().find(|w| w.id == win_id) {
                    w.applied_pkg_rev.insert(plugin_id.clone(), pkg_rev);
                }
                let mut packages = Vec::new();
                let finished = if let Some(td) = state.package_teardowns.get_mut(&plugin_id)
                    && td.pkg_rev <= pkg_rev
                {
                    if had_pkg {
                        td.had_package_window = true;
                    }
                    td.pending_windows.remove(&win_id);
                    td.pending_windows.is_empty()
                } else {
                    false
                };
                if finished && let Some(done) = state.package_teardowns.remove(&plugin_id) {
                    state.global_rev = state.global_rev.wrapping_add(1);
                    packages.push((plugin_id.clone(), done));
                } else if state.package_teardowns.contains_key(&plugin_id) {
                    all_settled = false;
                }
                CompletedBarriers { auth: Vec::new(), packages }
            });
            if !completed.is_empty() {
                finish_completed_teardowns(host, completed, Some(&win_id));
            }
        }

        for (plugin_id, applied, auth) in due_auth {
            if applied.stop_rev < auth.stop_rev
                || auth.teardown.as_ref().is_some_and(|b| b.pending_windows.contains(&win_id))
            {
                changed |= host.stop_plugin_sync(&plugin_id, &auth);
                let completed = SYNC.with_borrow_mut(|state| {
                    if let Some(w) = state.windows.iter_mut().find(|w| w.id == win_id) {
                        w.applied.entry(plugin_id.clone()).or_default().stop_rev = auth.stop_rev;
                    }
                    let mut auth_done = Vec::new();
                    if let Some(cur) = state.plugins.get_mut(&plugin_id)
                        && let Some(barrier) = cur.teardown.as_mut()
                        && barrier.stop_rev <= auth.stop_rev
                    {
                        barrier.pending_windows.remove(&win_id);
                        if barrier.pending_windows.is_empty()
                            && let Some(finished) = cur.teardown.take()
                        {
                            state.global_rev = state.global_rev.wrapping_add(1);
                            cur.rev = cur.rev.wrapping_add(1);
                            auth_done.push((plugin_id.clone(), finished));
                        }
                    }
                    CompletedBarriers { auth: auth_done, packages: Vec::new() }
                });
                if !completed.is_empty() {
                    finish_completed_teardowns(host, completed, Some(&win_id));
                }
            }
            let latest = SYNC.with_borrow(|state| state.plugins.get(&plugin_id).cloned());
            let Some(latest) = latest else {
                continue;
            };
            if latest.teardown.is_some() {
                all_settled = false;
                continue;
            }
            changed |= host.apply_settled_sync(&plugin_id, &latest);
            SYNC.with_borrow_mut(|state| {
                if let Some(w) = state.windows.iter_mut().find(|w| w.id == win_id) {
                    w.applied.insert(
                        plugin_id.clone(),
                        AppliedPlugin { rev: latest.rev, stop_rev: latest.stop_rev },
                    );
                }
            });
        }
        if all_settled {
            SYNC.with_borrow_mut(|state| {
                if let Some(w) = state.windows.iter_mut().find(|w| w.id == win_id)
                    && state.global_rev == target_global
                {
                    w.synced_global_rev = target_global;
                }
            });
        }
        if changed {
            host.run_ro(R::TouchPlugins);
            tx.instant();
        }
        changed
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(in crate::plugin_host::runtime) use imp::{PluginAuth, unregister};
pub(in crate::plugin_host::runtime) use imp::{
    broadcast_package_teardown, has_pending_package_teardown,
};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use imp::{apply_settled_in_app, apply_stop_in_app};
pub(in crate::plugin_host::runtime) use imp::{
    broadcast_disable, broadcast_enable, broadcast_trust_deferred, broadcast_trust_granted,
    broadcast_trust_invalidated, has_pending_teardown, is_trust_deferred, poll_window,
};
