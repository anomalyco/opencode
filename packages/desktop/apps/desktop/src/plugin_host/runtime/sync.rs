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

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::sync::Arc;

    use rune::Tx;

    use super::super::super::app_half;
    use crate::App;
    use crate::plugin_host::{Tier, server_sources};

    #[inline]
    pub(crate) fn poll_window(_app: &mut App, _tx: &mut Tx) -> bool {
        false
    }

    #[inline]
    pub(crate) fn has_pending_teardown(_id: &str) -> bool {
        false
    }

    #[inline]
    pub(crate) fn has_pending_package_teardown(_id: &str) -> bool {
        false
    }

    #[inline]
    pub(crate) fn broadcast_disable(_sender: &App, id: &str, _revoke_trust: bool) {
        app_half::stop(id);
        server_sources::forget(id);
    }

    #[inline]
    pub(crate) fn broadcast_enable(_sender: &App, _id: &str) -> bool {
        true
    }

    #[inline]
    pub(crate) fn broadcast_trust_granted(
        _sender: &App,
        _id: &str,
        _hash: String,
        _durable: bool,
        _files: Option<Arc<[(String, String)]>>,
    ) -> bool {
        true
    }

    #[inline]
    pub(crate) fn broadcast_trust_deferred(
        _sender: &App,
        _id: &str,
        _hash: Option<String>,
        _tier: Tier,
        _dir: Option<std::path::PathBuf>,
    ) {}

    #[inline]
    pub(crate) fn is_trust_deferred(
        _id: &str,
        _tier: Tier,
        _dir: Option<&std::path::Path>,
        _hash: &str,
    ) -> bool {
        false
    }

    #[inline]
    pub(crate) fn broadcast_trust_invalidated(
        _sender: &App,
        id: &str,
        _hash: String,
        _files: Option<Arc<[(String, String)]>>,
    ) {
        app_half::stop(id);
    }

    #[inline]
    pub(crate) fn broadcast_package_teardown(
        _sender: &App,
        id: &str,
        forget_server_sources: bool,
        had_package_window: bool,
    ) {
        let stopped = app_half::find(id).is_some_and(|a| a.half.tier == Tier::Package);
        if stopped {
            app_half::stop(id);
        }
        if forget_server_sources && (stopped || had_package_window) && app_half::find(id).is_none()
        {
            server_sources::forget(id);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use rune::{AppHandle, Tx};

    #[path = "../sync/apply.rs"]
    mod apply;
    use self::apply::{apply_settled_state, stop_plugin_in_window};
    use super::super::reap;
    use super::super::super::app_half;
    use crate::App;
    use crate::plugin_host::{Tier, bump, server_sources};

    pub(super) type DirFiles = Arc<[(String, String)]>;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct DeferredOwner {
        pub(super) tier: Tier,
        pub(super) dir: Option<std::path::PathBuf>,
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub(super) enum TrustSync {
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
    pub(super) struct PluginAuth {
        rev: u64,
        stop_rev: u64,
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
        handle: AppHandle<App>,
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
        fn is_empty(&self) -> bool {
            self.auth.is_empty() && self.packages.is_empty()
        }

        fn extend(&mut self, other: Self) {
            self.auth.extend(other.auth);
            self.packages.extend(other.packages);
        }
    }

    fn prune_closed_windows(state: &mut SyncState) -> CompletedBarriers {
        let mut dead = BTreeSet::new();
        state.windows.retain(|w| {
            let alive = crate::windows::handle(&w.id).is_some();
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

    fn finish_completed_teardowns(completed: CompletedBarriers, exclude_notify: Option<&str>) {
        let mut any_re_enable = false;
        for (plugin_id, barrier) in completed.auth {
            app_half::stop(&plugin_id);
            if barrier.forget_server_sources {
                server_sources::forget(&plugin_id);
            }
            any_re_enable |= barrier.pending_enable;
        }
        let any_package = !completed.packages.is_empty();
        for (plugin_id, td) in completed.packages {
            let stopped_app =
                app_half::find(&plugin_id).is_some_and(|a| a.half.tier == Tier::Package);
            if stopped_app {
                app_half::stop(&plugin_id);
            }
            if td.forget_server_sources
                && (stopped_app || td.had_package_window)
                && app_half::find(&plugin_id).is_none()
            {
                server_sources::forget(&plugin_id);
            }
        }
        if any_package {
            super::super::super::sidecar::on_package_teardown_completed();
        }
        if any_re_enable {
            notify_live_windows(exclude_notify);
        }
    }

    /// True while `id` has an active cross-window auth teardown barrier awaiting sibling VM stops.
    pub(crate) fn has_pending_teardown(id: &str) -> bool {
        SYNC.with_borrow(|state| {
            state.plugins.get(id).is_some_and(|auth| auth.teardown.is_some())
        })
    }

    /// True while `id` has an active `Tier::Package`-only teardown barrier awaiting sibling windows.
    pub(crate) fn has_pending_package_teardown(id: &str) -> bool {
        SYNC.with_borrow(|state| state.package_teardowns.contains_key(id))
    }

    /// Removes a closing window from cross-window sync targets and releases any teardown barriers
    /// waiting on it.
    pub(crate) fn unregister(window_id: &str) {
        if window_id.is_empty() {
            return;
        }
        let completed = SYNC.with_borrow_mut(|state| {
            state.windows.retain(|w| w.id != window_id);
            let mut gone = BTreeSet::new();
            gone.insert(window_id.to_owned());
            let mut done = release_windows_from_barriers(state, &gone);
            done.extend(prune_closed_windows(state));
            done
        });
        if !completed.is_empty() {
            finish_completed_teardowns(completed, Some(window_id));
        }
    }

    /// Ensures this window is registered and reconciles any per-plugin generation differences.
    pub(crate) fn poll_window(app: &mut App, tx: &mut Tx) -> bool {
        if app.window.id.is_empty() {
            return false;
        }
        reconcile_window(app, tx)
    }

    fn ensure_sender_registered(state: &mut SyncState, sender: &App) -> Option<usize> {
        let win_id = sender.window.id.as_str();
        if win_id.is_empty() {
            return None;
        }
        if let Some(idx) = state.windows.iter().position(|w| w.id == win_id) {
            return Some(idx);
        }
        let handle = sender.app_handle()?;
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
        sender: &App,
        id: &str,
        forget_server_sources: bool,
        mutate: impl FnOnce(&mut PluginAuth),
    ) {
        let sender_id = sender.window.id.as_str();
        let (completed_now, notify) = SYNC.with_borrow_mut(|state| {
            let mut completed = prune_closed_windows(state);
            let sender_idx = ensure_sender_registered(state, sender);
            state.global_rev = state.global_rev.wrapping_add(1);
            let auth = state.plugins.entry(id.to_owned()).or_default();
            auth.rev = auth.rev.wrapping_add(1);
            auth.stop_rev = auth.stop_rev.wrapping_add(1);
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
            finish_completed_teardowns(completed_now, Some(sender_id));
        }
        if notify {
            notify_live_windows(Some(sender_id));
        } else {
            bump();
            crate::windows::wake_all_windows();
        }
    }

    fn begin_enable_or_grant(
        sender: &App,
        id: &str,
        mutate: impl FnOnce(&mut PluginAuth),
    ) -> bool {
        let sender_id = sender.window.id.as_str();
        let (start_now, completed_now) = SYNC.with_borrow_mut(|state| {
            let completed = prune_closed_windows(state);
            let sender_idx = ensure_sender_registered(state, sender);
            state.global_rev = state.global_rev.wrapping_add(1);
            let auth = state.plugins.entry(id.to_owned()).or_default();
            auth.rev = auth.rev.wrapping_add(1);
            auth.disabled = false;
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
            finish_completed_teardowns(completed_now, None);
        }
        notify_live_windows(Some(sender_id));
        start_now
    }

    pub(crate) fn broadcast_disable(sender: &App, id: &str, revoke_trust: bool) {
        begin_stop_barrier(sender, id, true, |auth| {
            auth.disabled = true;
            if revoke_trust {
                auth.trust = TrustSync::Revoked;
            }
        });
    }

    /// Broadcasts plugin enable across sibling windows. Returns `true` when the sender should
    /// start immediately, or `false` if deferred behind an active teardown barrier.
    pub(crate) fn broadcast_enable(sender: &App, id: &str) -> bool {
        begin_enable_or_grant(sender, id, |auth| {
            if matches!(auth.trust, TrustSync::Revoked) {
                auth.trust = TrustSync::Unchanged;
            }
        })
    }

    /// Broadcasts third-party trust grant (`files` snapshot included so siblings refresh
    /// `Origin::Dir.files` and drop stale cached compilations before loading). Returns `true`
    /// when the sender should start immediately, or `false` if deferred behind a teardown barrier.
    pub(crate) fn broadcast_trust_granted(
        sender: &App,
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
    pub(crate) fn is_trust_deferred(
        id: &str,
        tier: Tier,
        dir: Option<&std::path::Path>,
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

    pub(crate) fn broadcast_trust_deferred(
        sender: &App,
        id: &str,
        hash: Option<String>,
        tier: Tier,
        dir: Option<std::path::PathBuf>,
    ) {
        let sender_id = sender.window.id.as_str();
        let completed_now = SYNC.with_borrow_mut(|state| {
            let completed = prune_closed_windows(state);
            let sender_idx = ensure_sender_registered(state, sender);
            state.global_rev = state.global_rev.wrapping_add(1);
            let auth = state.plugins.entry(id.to_owned()).or_default();
            auth.rev = auth.rev.wrapping_add(1);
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
            finish_completed_teardowns(completed_now, Some(sender_id));
        }
        notify_live_windows(Some(sender_id));
    }

    pub(crate) fn broadcast_trust_invalidated(
        sender: &App,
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
    pub(crate) fn broadcast_package_teardown(
        sender: &App,
        id: &str,
        forget_server_sources: bool,
        had_package_window: bool,
    ) {
        let sender_id = sender.window.id.as_str();
        let (completed_now, notify) = SYNC.with_borrow_mut(|state| {
            let mut completed = prune_closed_windows(state);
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
            finish_completed_teardowns(completed_now, Some(sender_id));
        }
        if notify {
            notify_live_windows(Some(sender_id));
        } else {
            bump();
            crate::windows::wake_all_windows();
        }
    }

    fn notify_live_windows(exclude_id: Option<&str>) {
        let targets: Vec<AppHandle<App>> = SYNC.with_borrow(|state| {
            state
                .windows
                .iter()
                .filter(|w| exclude_id != Some(w.id.as_str()))
                .map(|w| w.handle.clone())
                .collect()
        });
        for handle in targets {
            handle.update_if(|other, tx| reconcile_window(other, tx));
        }
        bump();
        crate::windows::wake_all_windows();
    }

    fn reconcile_window(app: &mut App, tx: &mut Tx) -> bool {
        let win_id = app.window.id.clone();
        if win_id.is_empty() {
            return false;
        }
        type Work = (
            u64,
            Vec<(String, AppliedPlugin, PluginAuth)>,
            Vec<(String, u64)>,
        );
        let work: Option<Work> = SYNC.with_borrow_mut(|state| {
            let idx = match state.windows.iter().position(|w| w.id == win_id) {
                Some(idx) => idx,
                None => {
                    let handle = app.app_handle()?;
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
                a.teardown
                    .as_ref()
                    .is_some_and(|b| b.pending_windows.contains(&win_id))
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
                let applied = state.windows[idx]
                    .applied
                    .get(plugin_id)
                    .copied()
                    .unwrap_or_default();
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
                let seen_rev = state.windows[idx]
                    .applied_pkg_rev
                    .get(plugin_id)
                    .copied()
                    .unwrap_or(0);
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
            let had_pkg = reap::remove_package_plugin(app, &plugin_id);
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
                finish_completed_teardowns(completed, Some(&win_id));
            }
        }

        for (plugin_id, applied, auth) in due_auth {
            if applied.stop_rev < auth.stop_rev
                || auth
                    .teardown
                    .as_ref()
                    .is_some_and(|b| b.pending_windows.contains(&win_id))
            {
                changed |= stop_plugin_in_window(app, &plugin_id, &auth);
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
                    finish_completed_teardowns(completed, Some(&win_id));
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
            changed |= apply_settled_state(app, &plugin_id, &latest);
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
            rune::Tracked::touch(&app.plugins);
            tx.instant();
        }
        changed
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use imp::unregister;
pub(crate) use imp::{
    broadcast_disable, broadcast_enable, broadcast_package_teardown, broadcast_trust_deferred,
    broadcast_trust_granted, broadcast_trust_invalidated, has_pending_package_teardown,
    has_pending_teardown, is_trust_deferred, poll_window,
};