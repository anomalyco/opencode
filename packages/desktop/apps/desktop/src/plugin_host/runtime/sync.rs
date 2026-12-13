//! Cross-window synchronization of plugin enable/disable and trust transitions.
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

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::sync::Arc;

    use rune::Tx;

    use super::super::super::app_half;
    use crate::App;
    use crate::plugin_host::server_sources;

    #[inline]
    pub(crate) fn poll_window(_app: &mut App, _tx: &mut Tx) -> bool {
        false
    }

    #[inline]
    pub(crate) fn has_pending_teardown(_id: &str) -> bool {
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
    pub(crate) fn broadcast_trust_deferred(_sender: &App, _id: &str, _hash: Option<String>) {}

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
    pub(crate) fn broadcast_package_removed(_sender: &App, id: &str) {
        app_half::stop(id);
        server_sources::forget(id);
    }

    #[inline]
    pub(crate) fn clear_package_removed(_id: &str) {}
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use rune::{AppHandle, Tx};

    use super::super::drive;
    use super::super::super::trust::step_trust_local;
    use super::super::super::{app_half, boot, dormant, poll_state, precompile, sources};
    use crate::App;
    use crate::plugin_host::{
        Life, LifeEvent, Origin, Tier, Trust, TrustEvent, bump, server_sources,
    };

    type DirFiles = Arc<[(String, String)]>;

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    enum TrustSync {
        #[default]
        Unchanged,
        Revoked,
        Granted { hash: String, durable: bool, files: Option<DirFiles> },
        Deferred { hash: Option<String> },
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
    struct PluginAuth {
        rev: u64,
        stop_rev: u64,
        disabled: bool,
        removed: bool,
        trust: TrustSync,
        teardown: Option<TeardownBarrier>,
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
    }

    #[derive(Default)]
    struct SyncState {
        global_rev: u64,
        plugins: BTreeMap<String, PluginAuth>,
        windows: Vec<LiveWindow>,
    }

    thread_local! {
        static SYNC: RefCell<SyncState> = RefCell::new(SyncState::default());
    }

    fn prune_closed_windows(state: &mut SyncState) -> Vec<(String, TeardownBarrier)> {
        let mut dead = BTreeSet::new();
        state.windows.retain(|w| {
            let alive = crate::windows::handle(&w.id).is_some();
            if !alive {
                dead.insert(w.id.clone());
            }
            alive
        });
        if dead.is_empty() { Vec::new() } else { release_windows_from_barriers(state, &dead) }
    }

    fn release_windows_from_barriers(
        state: &mut SyncState,
        gone: &BTreeSet<String>,
    ) -> Vec<(String, TeardownBarrier)> {
        let mut completed = Vec::new();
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
                    completed.push((plugin_id.clone(), done));
                }
            }
        }
        completed
    }

    fn finish_completed_teardowns(
        completed: Vec<(String, TeardownBarrier)>,
        exclude_notify: Option<&str>,
    ) {
        let mut any_re_enable = false;
        for (plugin_id, barrier) in completed {
            app_half::stop(&plugin_id);
            if barrier.forget_server_sources {
                server_sources::forget(&plugin_id);
            }
            any_re_enable |= barrier.pending_enable;
        }
        if any_re_enable {
            notify_live_windows(exclude_notify);
        }
    }

    /// True while `id` has an active cross-window teardown barrier awaiting sibling VM stops.
    pub(crate) fn has_pending_teardown(id: &str) -> bool {
        SYNC.with_borrow(|state| state.plugins.get(id).is_some_and(|auth| auth.teardown.is_some()))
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
                completed.push((id.to_owned(), barrier));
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

    pub(crate) fn broadcast_trust_deferred(sender: &App, id: &str, hash: Option<String>) {
        let sender_id = sender.window.id.as_str();
        let completed_now = SYNC.with_borrow_mut(|state| {
            let completed = prune_closed_windows(state);
            let sender_idx = ensure_sender_registered(state, sender);
            state.global_rev = state.global_rev.wrapping_add(1);
            let auth = state.plugins.entry(id.to_owned()).or_default();
            auth.rev = auth.rev.wrapping_add(1);
            auth.trust = TrustSync::Deferred { hash };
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

    /// Coordinates removal of a `Tier::Package` plugin across all live sibling windows before
    /// stopping its shared `app_half` and forgetting its server sources.
    pub(crate) fn broadcast_package_removed(sender: &App, id: &str) {
        begin_stop_barrier(sender, id, true, |auth| {
            auth.removed = true;
            auth.disabled = false;
            auth.trust = TrustSync::Unchanged;
        });
    }

    /// Clears a previous package-removal marker when a package plugin with the same id is added back.
    pub(crate) fn clear_package_removed(id: &str) {
        SYNC.with_borrow_mut(|state| {
            if let Some(auth) = state.plugins.get_mut(id)
                && auth.removed
            {
                auth.removed = false;
                state.global_rev = state.global_rev.wrapping_add(1);
                auth.rev = auth.rev.wrapping_add(1);
            }
        });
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
        let work: Option<(u64, Vec<(String, AppliedPlugin, PluginAuth)>)> =
            SYNC.with_borrow_mut(|state| {
                let idx = match state.windows.iter().position(|w| w.id == win_id) {
                    Some(idx) => idx,
                    None => {
                        let handle = app.app_handle()?;
                        state.windows.push(LiveWindow {
                            id: win_id.clone(),
                            handle,
                            synced_global_rev: 0,
                            applied: BTreeMap::new(),
                        });
                        state.windows.len() - 1
                    }
                };
                let any_barrier = state.plugins.values().any(|a| {
                    a.teardown
                        .as_ref()
                        .is_some_and(|b| b.pending_windows.contains(&win_id))
                });
                if state.windows[idx].synced_global_rev == state.global_rev && !any_barrier {
                    return None;
                }
                let target_global = state.global_rev;
                let mut due = Vec::new();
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
                    if applied.stop_rev < auth.stop_rev || applied.rev < auth.rev || barrier_waiting
                    {
                        due.push((plugin_id.clone(), applied, auth.clone()));
                    }
                }
                if due.is_empty() {
                    state.windows[idx].synced_global_rev = target_global;
                    return None;
                }
                Some((target_global, due))
            });
        let Some((target_global, due)) = work else {
            return false;
        };
        let mut changed = false;
        let mut all_settled = true;
        for (plugin_id, applied, auth) in due {
            // Step 1: Any unseen stop_rev MUST stop & forget the old window_half VM first, even if
            // a later enable already flipped `auth.disabled` back to `false`.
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
                    let mut done = Vec::new();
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
                            done.push((plugin_id.clone(), finished));
                        }
                    }
                    done
                });
                if !completed.is_empty() {
                    finish_completed_teardowns(completed, Some(&win_id));
                }
            }
            // Step 2: Re-read current authoritative state after any barrier completion.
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

    fn transition_stopped(app: &mut App, idx: usize, awaiting_trust: bool) -> bool {
        let already = if awaiting_trust {
            matches!(app.plugins.list[idx].life, Life::AwaitingTrust | Life::Refused(_))
        } else {
            matches!(app.plugins.list[idx].life, Life::Disabled | Life::Refused(_))
        };
        if already {
            return false;
        }
        if matches!(app.plugins.list[idx].life, Life::Loading) {
            app.plugins.list[idx].life =
                if awaiting_trust { Life::AwaitingTrust } else { Life::Disabled };
            crate::plugin_host::contrib::bump();
            bump();
            poll_state::mark_dirty(app);
        } else {
            drive(app, idx, if awaiting_trust { LifeEvent::NeedTrust } else { LifeEvent::Disable });
        }
        true
    }

    fn sync_dir_origin(app: &mut App, idx: usize, files: Option<&DirFiles>) -> bool {
        let Some(new_files) = files else {
            return false;
        };
        let differs = match &app.plugins.list[idx].origin {
            Origin::Dir { files: cur, .. } => !Arc::ptr_eq(cur, new_files),
            Origin::Embedded { .. } => false,
        };
        if differs {
            let id = app.plugins.list[idx].manifest.id.clone();
            if let Err(e) = app.plugins.list[idx].adopt_dir_snapshot(Arc::clone(new_files), None) {
                crate::plugin_host::console::push(&id, rune_psychoscript::LogLevel::Error, &e);
                return false;
            }
            app.plugins.list[idx].precompiled = None;
            precompile::clear(app, &id);
        }
        differs
    }

    fn stop_plugin_in_window(app: &mut App, id: &str, auth: &PluginAuth) -> bool {
        if auth.removed {
            return super::super::reap::remove_package_plugin(app, id);
        }
        let mut changed = false;
        let invalidated = matches!(auth.trust, TrustSync::Invalidated { .. });
        if auth.disabled {
            changed |= app.plugins.disabled.insert(id.to_owned());
        }
        if matches!(auth.trust, TrustSync::Revoked | TrustSync::Invalidated { .. }) {
            changed |= app.plugins.trusted.remove(id).is_some();
        }
        if let Some(idx) = app.plugins.find(id) {
            if let TrustSync::Invalidated { hash, files } = &auth.trust {
                changed |= sync_dir_origin(app, idx, files.as_ref());
                if app.plugins.list[idx].tier.needs_trust() {
                    step_trust_local(app, idx, TrustEvent::FilesChanged(hash.clone()));
                }
            }
            dormant::forget(app, id);
            changed |= transition_stopped(app, idx, invalidated && !auth.disabled);
            if matches!(auth.trust, TrustSync::Revoked) {
                step_trust_local(app, idx, TrustEvent::Revoke);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if id == crate::surfaces::browser::PLUGIN {
            crate::surfaces::browser::rpc::on_browser_plugin_changed(app);
        }
        changed
    }

    fn apply_settled_state(app: &mut App, id: &str, auth: &PluginAuth) -> bool {
        if auth.removed {
            return super::super::reap::remove_package_plugin(app, id);
        }
        if auth.disabled {
            return stop_plugin_in_window(app, id, auth);
        }
        let mut changed = app.plugins.disabled.remove(id);
        match &auth.trust {
            TrustSync::Granted { hash, durable, files } => {
                if app.plugins.trusted.get(id).map(String::as_str) != Some(hash.as_str()) {
                    app.plugins.trusted.insert(id.to_owned(), hash.clone());
                    changed = true;
                }
                if app.plugins.find(id).is_none() {
                    changed |= boot::adopt_later_id(app, id);
                }
                if let Some(idx) = app.plugins.find(id) {
                    if sync_dir_origin(app, idx, files.as_ref()) {
                        step_trust_local(app, idx, TrustEvent::FilesChanged(hash.clone()));
                        changed = true;
                    }
                    if trust_hash(&app.plugins.list[idx].trust) == Some(hash.as_str()) {
                        let next_trust = if *durable {
                            Trust::Granted { hash: hash.clone() }
                        } else {
                            Trust::GrantedThisRun { hash: hash.clone() }
                        };
                        if app.plugins.list[idx].trust != next_trust {
                            app.plugins.list[idx].trust = next_trust;
                            changed = true;
                        }
                        if matches!(
                            app.plugins.list[idx].life,
                            Life::AwaitingTrust | Life::Disabled | Life::Discovered
                        ) {
                            start_or_doze_enabled(app, idx);
                            changed = true;
                        }
                    }
                }
            }
            TrustSync::Deferred { hash } => {
                if let Some(idx) = app.plugins.find(id)
                    && matches!(&app.plugins.list[idx].trust, Trust::Unknown { hash: cur } if hash.as_deref().is_none_or(|h| h == cur.as_str()))
                {
                    step_trust_local(app, idx, TrustEvent::Later);
                    changed = true;
                }
            }
            TrustSync::Invalidated { hash, files } => {
                changed |= app.plugins.trusted.remove(id).is_some();
                if let Some(idx) = app.plugins.find(id)
                    && app.plugins.list[idx].tier.needs_trust()
                {
                    changed |= sync_dir_origin(app, idx, files.as_ref());
                    step_trust_local(app, idx, TrustEvent::FilesChanged(hash.clone()));
                    if !app.plugins.list[idx].trust.allows() {
                        dormant::forget(app, id);
                        changed |= transition_stopped(app, idx, true);
                    }
                }
            }
            TrustSync::Unchanged | TrustSync::Revoked => {
                if app.plugins.find(id).is_none() {
                    changed |= boot::adopt_later_id(app, id);
                }
                if let Some(idx) = app.plugins.find(id)
                    && app.plugins.list[idx].trust.allows()
                    && matches!(
                        app.plugins.list[idx].life,
                        Life::Disabled | Life::AwaitingTrust | Life::Discovered
                    )
                {
                    start_or_doze_enabled(app, idx);
                    changed = true;
                }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if id == crate::surfaces::browser::PLUGIN {
            crate::surfaces::browser::rpc::on_browser_plugin_changed(app);
        }
        changed
    }

    fn trust_hash(trust: &Trust) -> Option<&str> {
        match trust {
            Trust::NotNeeded => None,
            Trust::Unknown { hash }
            | Trust::Deferred { hash }
            | Trust::Granting { hash }
            | Trust::Granted { hash }
            | Trust::GrantedThisRun { hash } => Some(hash.as_str()),
        }
    }

    fn start_or_doze_enabled(other: &mut App, idx: usize) {
        if other.window.is_settings() {
            let (id, hash) = {
                let p = &other.plugins.list[idx];
                let hash = (p.tier == Tier::Bundled)
                    .then(|| sources::files_hash(&p.manifest.id, &p.origin, p.tier))
                    .flatten();
                (p.manifest.id.clone(), hash)
            };
            if let Some(record) = hash.and_then(|h| other.plugins.dormant.record(&id, &h)) {
                other.plugins.list[idx].life = Life::Discovered;
                dormant::doze(other, idx, record, false);
                return;
            }
        }
        drive(other, idx, LifeEvent::Load);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use imp::unregister;
pub(crate) use imp::{
    broadcast_disable, broadcast_enable, broadcast_package_removed, broadcast_trust_deferred,
    broadcast_trust_granted, broadcast_trust_invalidated, clear_package_removed,
    has_pending_teardown, poll_window,
};
