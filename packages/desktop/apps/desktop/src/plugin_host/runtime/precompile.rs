//! Off-thread module precompilation and catalog warming for speculative dormant plugin wakes
//! (`Wait::Next` and `Wait::Idle`). For `Origin::Embedded`, uses `compile_lazy()` to warm the
//! entry module off-thread while non-entry `.psbc` modules decode on first `require()`; for disk
//! plugins, compiles JS and warms active-locale `Arc`-shared `Catalogs` off-thread so
//! `dormant::poll` never stalls frames inside `poll.plugins.media_req`.
//!
//! State lives behind `RefCell` inside `Dormant` and is accessed via `Tracked::untracked` so
//! worker completion never invalidates `Tracked<PluginHost>` before the plugin actually wakes.

use std::time::Duration;

use rune_psychoscript::{Compiled, Sources};

use super::lifecycle;
use crate::App;
use crate::plugin_host::{Catalogs, Origin};

/// Precompiled bytecode bundle, assembled script sources, and warmed message catalogs prepared
/// off-thread so `start_app_half` and `start_loaded` share them via O(1) `Catalogs::clone`
/// (`Table(&'static [u8]) | Folder(Arc<Folder>)`) without building or parsing locale maps on UI.
#[derive(Clone)]
pub(super) struct Prepared {
    pub(super) bundle: Compiled,
    pub(super) sources: Sources,
    pub(super) catalogs: Catalogs,
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::time::Duration;

    use rune::Tx;
    use rune::time::Instant;
    #[cfg(feature = "perf-monitor")]
    use rune_psychoscript::Compiled;

    use super::Prepared;
    use super::super::app_half::{self, OriginKey};
    use super::super::lifecycle;
    use crate::App;
    use crate::plugin_host::{Life, Origin, tasks};

    /// Cap concurrent off-thread dormant precompiles so the 4-worker `tasks` pool stays free for I/O.
    const MAX_IN_FLIGHT: usize = 2;
    /// Maximum wait for a `Wait::Next` precompile before falling back to lazy sync start, so 30 s
    /// network/health jobs sharing `tasks::run` cannot starve hover/surface wakes.
    const NEXT_WAIT_TIMEOUT: Duration = Duration::from_millis(100);

    #[cfg(feature = "perf-monitor")]
    type CompiledReady = (Prepared, usize);
    #[cfg(not(feature = "perf-monitor"))]
    type CompiledReady = Prepared;

    struct FinishOnDrop<F: FnOnce(Option<CompiledReady>)>(Option<F>);
    impl<F: FnOnce(Option<CompiledReady>)> Drop for FinishOnDrop<F> {
        fn drop(&mut self) {
            if let Some(f) = self.0.take() {
                f(None);
            }
        }
    }

    /// Whether a native `stores::load` completion is waiting on an in-flight precompile.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LoadingWait {
        Idle,
        Armed,
    }

    /// Outcome of checking whether a native `Life::Loading` plugin should wait for an in-flight
    /// precompile after `stores::load` finishes.
    pub(in crate::plugin_host::runtime) enum LoadingWaitAction {
        StartNow,
        AlreadyArmed,
        ArmTimer { token: u64, remaining: Duration },
    }

    enum State {
        InFlight { token: u64, started: Instant, key: OriginKey, wait: LoadingWait },
        Ready {
            key: OriginKey,
            prepared: Prepared,
            #[cfg(feature = "perf-monitor")]
            bytes: usize,
        },
        Failed,
    }

    /// Estimates retained heap bytes for a precompiled `Prepared` bundle (decoded bytecode,
    /// retained disk source/JSON strings, warmed locale catalog maps, and module slot metadata).
    /// Uses `compiled.entry()` so `DEFAULT_ENTRIES` fallback resolution matches the actually
    /// decoded module, and omits `&'static` embedded JSON/catalog assets that do not live on heap.
    #[cfg(feature = "perf-monitor")]
    fn estimate_compiled_bytes(origin: &Origin, compiled: &Compiled, locale: &str) -> usize {
        let resolved_entry = compiled.entry();
        match origin {
            Origin::Embedded { psbc, .. } => {
                let psbc_bytes: usize = psbc
                    .iter()
                    .filter(|(p, _)| *p == resolved_entry)
                    .map(|(_, b)| b.len().saturating_mul(2))
                    .sum();
                let slots = psbc.len().max(compiled.compiled_module_count()).saturating_mul(128);
                psbc_bytes.saturating_add(slots)
            }
            Origin::Dir { files, .. } => {
                let mut total = 0usize;
                for (path, body) in files.iter() {
                    let mult = if opencode_plugin_runtime::sources::is_script(path) {
                        3
                    } else if let Some(rel) = path.strip_prefix("locales/").and_then(|s| s.strip_suffix(".json")) {
                        let base = rel.strip_prefix("fill/").unwrap_or(rel);
                        if base == locale || base == "en" { 2 } else { 0 }
                    } else if path.ends_with(".json") {
                        1
                    } else {
                        0
                    };
                    if mult > 0 {
                        total = total
                            .saturating_add(path.len())
                            .saturating_add(body.len().saturating_mul(mult));
                    }
                }
                total.saturating_add(files.len().saturating_mul(128))
            }
        }
    }

    #[derive(Default)]
    pub(in crate::plugin_host::runtime) struct Precompiler {
        states: RefCell<BTreeMap<String, State>>,
        next_gen: Cell<u64>,
    }

    impl Precompiler {
        pub(in crate::plugin_host::runtime) fn clear_all(&self) {
            self.states.borrow_mut().clear();
        }

        pub(in crate::plugin_host::runtime) fn clear(&self, id: &str) {
            self.states.borrow_mut().remove(id);
        }

        pub(in crate::plugin_host::runtime) fn is_in_flight(&self, id: &str) -> bool {
            matches!(self.states.borrow().get(id), Some(State::InFlight { .. }))
        }

        pub(in crate::plugin_host::runtime) fn remaining_wait(&self, id: &str, now: Instant) -> Option<Duration> {
            let started = self.states.borrow().get(id).and_then(|s| match s {
                State::InFlight { started, .. } => Some(*started),
                _ => None,
            })?;
            NEXT_WAIT_TIMEOUT.checked_sub(now.saturating_duration_since(started)).filter(|d| !d.is_zero())
        }

        pub(in crate::plugin_host::runtime) fn available_slots(&self) -> usize {
            let active = self.states.borrow().values().filter(|s| matches!(s, State::InFlight { .. })).count();
            MAX_IN_FLIGHT.saturating_sub(active)
        }

        /// Shortest remaining `NEXT_WAIT_TIMEOUT` among any active in-flight precompile (including
        /// `Wait::Idle` jobs), or `None` when every occupied slot has already exceeded the budget.
        pub(in crate::plugin_host::runtime) fn pool_wait(&self, now: Instant) -> Option<Duration> {
            self.states
                .borrow()
                .values()
                .filter_map(|s| match s {
                    State::InFlight { started, .. } => {
                        NEXT_WAIT_TIMEOUT.checked_sub(now.saturating_duration_since(*started)).filter(|d| !d.is_zero())
                    }
                    _ => None,
                })
                .min()
        }

        pub(in crate::plugin_host::runtime) fn peek(&self, id: &str, origin: &Origin) -> Option<Prepared> {
            self.states.borrow().get(id).and_then(|s| match s {
                State::Ready { key, prepared, .. } if key.matches(origin) => Some(prepared.clone()),
                _ => None,
            })
        }

        pub(in crate::plugin_host::runtime) fn take(&self, id: &str, origin: &Origin) -> Option<Prepared> {
            // The `RefMut` drops with this statement, so a mismatched state drops outside it.
            let removed = self.states.borrow_mut().remove(id);
            match removed {
                Some(State::Ready { key, prepared, .. }) if key.matches(origin) => Some(prepared),
                _ => None,
            }
        }

        /// Drops `State::Ready` compiled bundles for plugins not matched by `keep`, preserving
        /// active `InFlight` worker tokens and `Failed` markers.
        pub(in crate::plugin_host::runtime) fn evict_ready(&self, keep: impl Fn(&str) -> bool) -> usize {
            let mut states = self.states.borrow_mut();
            let before = states.len();
            states.retain(|id, state| !matches!(state, State::Ready { .. }) || keep(id));
            before.saturating_sub(states.len())
        }

        #[cfg(feature = "perf-monitor")]
        pub(in crate::plugin_host::runtime) fn estimated_bytes(&self) -> usize {
            let Ok(states) = self.states.try_borrow() else { return 0 };
            let mut total = states
                .len()
                .saturating_mul(std::mem::size_of::<(String, State)>());
            for (id, state) in states.iter() {
                total = total.saturating_add(id.capacity());
                if let State::Ready { bytes, .. } = state {
                    total = total.saturating_add(*bytes);
                }
            }
            total
        }
    }

    fn needs_entry(states: &BTreeMap<String, State>, id: &str, p: &crate::plugin_host::Plugin) -> bool {
        if p.precompiled.is_some() || app_half::compiled_for(id, &p.origin).is_some() {
            return false;
        }
        states.get(id).is_none_or(|s| match s {
            State::Ready { key, .. } | State::InFlight { key, .. } => !key.matches(&p.origin),
            State::Failed => false,
        })
    }

    pub(super) fn needs(app: &App, id: &str) -> bool {
        if crate::headless() {
            return false;
        }
        let plugins = rune::Tracked::untracked(&app.plugins);
        let Some(p) = plugins.find(id).map(|i| &plugins.list[i]) else { return false };
        matches!(p.life, Life::Dormant) && needs_entry(&plugins.dormant.precompile.states.borrow(), id, p)
    }

    pub(super) fn start(app: &App, id: &str, now: Instant) {
        start_inner(app, id, now, false);
    }

    pub(super) fn start_for_loading(app: &App, id: &str, now: Instant) {
        start_inner(app, id, now, true);
    }

    pub(super) fn arm_loading_wait(
        app: &App,
        id: &str,
        origin_key: &OriginKey,
        now: Instant,
    ) -> LoadingWaitAction {
        let plugins = rune::Tracked::untracked(&app.plugins);
        let Some(p) = plugins.find(id).map(|i| &plugins.list[i]) else {
            return LoadingWaitAction::StartNow;
        };
        if !origin_key.matches(&p.origin) {
            return LoadingWaitAction::StartNow;
        }
        let mut map = plugins.dormant.precompile.states.borrow_mut();
        let Some(State::InFlight { token, started, key, wait }) = map.get_mut(id) else {
            return LoadingWaitAction::StartNow;
        };
        if !key.matches(&p.origin) {
            return LoadingWaitAction::StartNow;
        }
        let Some(remaining) = NEXT_WAIT_TIMEOUT
            .checked_sub(now.saturating_duration_since(*started))
            .filter(|d| !d.is_zero())
        else {
            return LoadingWaitAction::StartNow;
        };
        match *wait {
            LoadingWait::Armed => LoadingWaitAction::AlreadyArmed,
            LoadingWait::Idle => {
                *wait = LoadingWait::Armed;
                LoadingWaitAction::ArmTimer { token: *token, remaining }
            }
        }
    }

    pub(super) fn take_armed_in_flight(
        app: &App,
        id: &str,
        token: u64,
        origin_key: &OriginKey,
    ) -> bool {
        let plugins = rune::Tracked::untracked(&app.plugins);
        if !plugins.find(id).is_some_and(|i| origin_key.matches(&plugins.list[i].origin)) {
            return false;
        }
        let mut map = plugins.dormant.precompile.states.borrow_mut();
        let should_remove = matches!(
            map.get(id),
            Some(State::InFlight { token: t, wait: LoadingWait::Armed, .. }) if *t == token
        );
        if should_remove {
            map.remove(id);
        }
        should_remove
    }

    fn start_inner(app: &App, id: &str, now: Instant, priority: bool) {
        if crate::headless() {
            return;
        }
        let plugins = rune::Tracked::untracked(&app.plugins);
        let pre = &plugins.dormant.precompile;
        if !priority && pre.available_slots() == 0 {
            return;
        }
        let Some(p) = plugins.find(id).map(|i| &plugins.list[i]) else { return };
        let expected_life = if priority {
            matches!(p.life, Life::Loading)
        } else {
            matches!(p.life, Life::Dormant)
        };
        if !expected_life {
            return;
        }
        let origin = p.origin.clone();
        let origin_key = OriginKey::from_origin(&origin);
        let token = {
            let mut states = pre.states.borrow_mut();
            if !needs_entry(&states, id, p) {
                // Re-entering `Life::Loading` (e.g. disable then re-enable mid-precompile) must
                // clear any prior cycle's `Armed` marker so its completion or timeout timer cannot
                // resume startup before the new `stores::load` callback arrives.
                if priority
                    && let Some(State::InFlight { key, wait, .. }) = states.get_mut(id)
                    && key.matches(&p.origin)
                {
                    *wait = LoadingWait::Idle;
                }
                return;
            }
            let token = pre.next_gen.get().wrapping_add(1).max(1);
            pre.next_gen.set(token);
            states.insert(
                id.to_owned(),
                State::InFlight { token, started: now, key: origin_key.clone(), wait: LoadingWait::Idle },
            );
            token
        };

        let entry = p.manifest.entry.clone();
        let folder = lifecycle::plugin_folder(&origin, id);
        let locale = opencode_i18n::locale().id().to_owned();
        let id_owned = id.to_owned();
        let deliver = app.deliverer();
        let finish = move |compiled: Option<CompiledReady>| {
            deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
                let notify_loading = {
                    let plugins = rune::Tracked::untracked(&app.plugins);
                    let mut map = plugins.dormant.precompile.states.borrow_mut();
                    let Some(State::InFlight { token: t, wait, .. }) = map.get(&id_owned) else {
                        return;
                    };
                    if *t != token {
                        return;
                    }
                    let was_armed = *wait == LoadingWait::Armed;
                    let Some(is_loading) = plugins
                        .find(&id_owned)
                        .map(|i| &plugins.list[i])
                        .filter(|p| {
                            matches!(p.life, Life::Dormant | Life::Loading)
                                && origin_key.matches(&p.origin)
                        })
                        .map(|p| matches!(p.life, Life::Loading))
                    else {
                        map.remove(&id_owned);
                        return;
                    };
                    let notify = (was_armed && is_loading)
                        .then(|| (id_owned.clone(), origin_key.clone()));
                    let next = match compiled {
                        #[cfg(feature = "perf-monitor")]
                        Some((prepared, bytes)) => State::Ready { key: origin_key, prepared, bytes },
                        #[cfg(not(feature = "perf-monitor"))]
                        Some(prepared) => State::Ready { key: origin_key, prepared },
                        None => State::Failed,
                    };
                    map.insert(id_owned, next);
                    tx.wake_after(Duration::ZERO);
                    notify
                };
                if let Some((id, key)) = notify_loading {
                    lifecycle::adapter::on_native_loading_ready(app, &id, &key, tx);
                }
            }));
        };
        let mut guard = FinishOnDrop(Some(finish));
        let embedded = matches!(origin, Origin::Embedded { .. });
        #[cfg(all(bundle_assets, not(disk_builtins)))]
        let id_work = id.to_owned();
        let work = move || {
            #[cfg(all(bundle_assets, not(disk_builtins)))]
            let resolved_origin = if matches!(origin, Origin::Embedded { psbc, .. } if psbc.is_empty()) {
                super::super::sources::resolve_bundled_origin(&id_work, &origin).ok()
            } else {
                None
            };
            #[cfg(all(bundle_assets, not(disk_builtins)))]
            let script_origin = resolved_origin.as_ref().unwrap_or(&origin);
            #[cfg(not(all(bundle_assets, not(disk_builtins))))]
            let script_origin = &origin;
            let sources = script_origin.own_scripts(&folder, &entry);
            let catalogs = origin.own_catalogs();
            // Warm active locale + English fallback off-thread so `Origin::Dir` plugins never
            // parse locale JSON maps synchronously on the UI thread during wake.
            let _ = catalogs.get(&locale, "");
            if locale != "en" {
                let _ = catalogs.get("en", "");
            }
            let compiled = if embedded { sources.compile_lazy() } else { sources.compile() }
                .ok()
                .map(|bundle| {
                    #[cfg(feature = "perf-monitor")]
                    {
                        let bytes = estimate_compiled_bytes(script_origin, &bundle, &locale);
                        (Prepared { bundle, sources, catalogs }, bytes)
                    }
                    #[cfg(not(feature = "perf-monitor"))]
                    {
                        Prepared { bundle, sources, catalogs }
                    }
                });
            if let Some(f) = guard.0.take() {
                f(compiled);
            }
        };
        if priority {
            tasks::run_foreground(work);
        } else {
            tasks::run(work);
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::time::Duration;

    use opencode_plugin_runtime::dormant::Wait;
    use rune::time::Instant;

    use super::Prepared;
    use super::super::psbc_web;
    use crate::App;
    use crate::plugin_host::{Life, Origin};

    const MAX_IN_FLIGHT: usize = 2;

    #[derive(Default)]
    pub(in crate::plugin_host::runtime) struct Precompiler;

    impl Precompiler {
        pub(in crate::plugin_host::runtime) fn clear_all(&self) {}
        pub(in crate::plugin_host::runtime) fn clear(&self, _id: &str) {}
        pub(in crate::plugin_host::runtime) fn is_in_flight(&self, id: &str) -> bool {
            psbc_web::is_loading(id)
        }
        pub(in crate::plugin_host::runtime) fn remaining_wait(&self, _id: &str, _now: Instant) -> Option<Duration> { None }
        pub(in crate::plugin_host::runtime) fn available_slots(&self) -> usize {
            MAX_IN_FLIGHT.saturating_sub(psbc_web::in_flight_count())
        }
        pub(in crate::plugin_host::runtime) fn pool_wait(&self, _now: Instant) -> Option<Duration> { None }
        pub(in crate::plugin_host::runtime) fn peek(&self, _id: &str, _origin: &Origin) -> Option<Prepared> { None }
        pub(in crate::plugin_host::runtime) fn take(&self, _id: &str, _origin: &Origin) -> Option<Prepared> { None }
        pub(in crate::plugin_host::runtime) fn evict_ready(&self, _keep: impl Fn(&str) -> bool) -> usize { 0 }
        #[cfg(feature = "perf-monitor")]
        pub(in crate::plugin_host::runtime) fn estimated_bytes(&self) -> usize { 0 }
    }

    /// Prefetch only `Wait::Next` dormant externalized packs (never during initial idle settle)
    /// and never automatically retry failed fetches.
    pub(super) fn needs(app: &App, id: &str) -> bool {
        let plugins = rune::Tracked::untracked(&app.plugins);
        let Some(i) = plugins.find(id) else { return false };
        let p = &plugins.list[i];
        matches!(p.life, Life::Dormant)
            && plugins.dormant.asleep.get(id).is_some_and(|a| a.wait == Wait::Next)
            && psbc_web::needs_pack(app, i)
            && psbc_web::is_unloaded(id)
    }

    pub(super) fn start(app: &App, id: &str, _now: Instant) {
        if !needs(app, id) {
            return;
        }
        let waker = rune::Tracked::untracked(&app.plugins).waker.clone();
        psbc_web::prefetch(id, waker);
    }
}

pub(super) use imp::Precompiler;

fn peek(app: &App, id: &str, origin: &Origin) -> Option<Prepared> {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.peek(id, origin)
}

fn take(app: &App, id: &str, origin: &Origin) -> Option<Prepared> {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.take(id, origin)
}

/// Resolves `(catalogs, sources, compiled)` for `lifecycle::start_app_half`, sharing any
/// off-thread `Prepared` `Catalogs`, sources, and compiled bundle without consuming them so
/// the following `start_loaded` turn reuses the same warmed `Catalogs`.
pub(super) fn resolve_app_half(
    app: &App,
    id: &str,
    origin: &Origin,
    precompiled: Option<Compiled>,
    entry: &str,
) -> (Catalogs, Sources, Option<Compiled>) {
    let prepared = peek(app, id, origin);
    let catalogs = prepared
        .as_ref()
        .map(|prep| prep.catalogs.clone())
        .unwrap_or_else(|| origin.own_catalogs());
    let compiled = precompiled
        .or_else(|| prepared.as_ref().map(|prep| prep.bundle.clone()))
        .and_then(|c| c.with_entry(entry).ok());
    let sources = match (compiled.is_some(), prepared) {
        (true, Some(prep)) => prep.sources.entry(entry),
        _ => origin_scripts(id, origin, &lifecycle::plugin_folder(origin, id), entry),
    };
    (catalogs, sources, compiled)
}

/// Assembles `Sources` for `id` from `origin`, attaching any lazily fetched `.psbcpack` modules
/// on `wasm32` or lazily mapped `.psbcpack` modules on packaged macOS (`cfg(bundle_assets)`).
pub(super) fn origin_scripts(
    #[cfg_attr(
        not(any(target_arch = "wasm32", all(bundle_assets, not(disk_builtins)))),
        allow(unused_variables)
    )]
    id: &str,
    origin: &Origin,
    folder: &str,
    entry: &str,
) -> Sources {
    #[cfg(target_arch = "wasm32")]
    if matches!(origin, Origin::Embedded { psbc, .. } if psbc.is_empty())
        && let Some(pack) = super::psbc_web::get_loaded(id)
    {
        return origin.own_scripts_with_psbc(folder, entry, &pack);
    }
    #[cfg(all(bundle_assets, not(disk_builtins)))]
    if matches!(origin, Origin::Embedded { psbc, .. } if psbc.is_empty())
        && let Ok(resolved) = super::sources::resolve_bundled_origin(id, origin)
    {
        return resolved.own_scripts(folder, entry);
    }
    origin.own_scripts(folder, entry)
}

/// Takes any off-thread `Prepared` bundle for `lifecycle::start_loaded`, returning `(catalogs,
/// sources, precompiled)` with zero redundant UI-thread script/catalog setup when precompiled.
pub(super) fn take_for_start(
    app: &App,
    id: &str,
    origin: &Origin,
    precompiled: Option<Compiled>,
    folder: &str,
    entry: &str,
) -> (Catalogs, Sources, Option<Compiled>) {
    if let Some(prep) = take(app, id, origin) {
        (prep.catalogs, prep.sources, precompiled.or(Some(prep.bundle)))
    } else {
        (origin.own_catalogs(), origin_scripts(id, origin, folder, entry), precompiled)
    }
}

pub(super) fn clear(app: &App, id: &str) {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.clear(id);
}

pub(super) fn is_in_flight(app: &App, id: &str) -> bool {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.is_in_flight(id)
}

pub(super) fn remaining_wait(app: &App, id: &str, now: rune::time::Instant) -> Option<Duration> {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.remaining_wait(id, now)
}

pub(super) fn available_slots(app: &App) -> usize {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.available_slots()
}

pub(super) fn pool_wait(app: &App, now: rune::time::Instant) -> Option<Duration> {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.pool_wait(now)
}

pub(super) fn needs(app: &App, id: &str) -> bool {
    imp::needs(app, id)
}

pub(super) fn start(app: &App, id: &str, now: rune::time::Instant) {
    imp::start(app, id, now);
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) use imp::LoadingWaitAction;

/// Starts a priority off-thread precompile for a `Life::Loading` plugin (bypassing `MAX_IN_FLIGHT`
/// on the foreground plugin lane) so bytecode compilation overlaps `stores::load`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn start_for_loading(app: &App, id: &str, now: rune::time::Instant) {
    imp::start_for_loading(app, id, now);
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn arm_loading_wait(
    app: &App,
    id: &str,
    origin_key: &super::app_half::OriginKey,
    now: rune::time::Instant,
) -> LoadingWaitAction {
    imp::arm_loading_wait(app, id, origin_key, now)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn take_armed_in_flight(
    app: &App,
    id: &str,
    token: u64,
    origin_key: &super::app_half::OriginKey,
) -> bool {
    imp::take_armed_in_flight(app, id, token, origin_key)
}

/// Drops `State::Ready` compiled bundles whose plugin has already loaded/booted (no longer
/// `Life::Dormant` or `Life::Loading`).
pub(super) fn evict_loaded(app: &App) -> usize {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.dormant.precompile.evict_ready(|id| {
        plugins
            .find(id)
            .map(|i| &plugins.list[i])
            .is_some_and(|p| matches!(p.life, crate::plugin_host::Life::Dormant | crate::plugin_host::Life::Loading))
    })
}

/// Drops unused `State::Ready` compiled bundles during `SweepMode::Maintenance` (retaining only
/// loading plugins or dormant plugins actively queued as `Wait::Next` in `asleep` or `asked`) or
/// `SweepMode::FullRest` (evicting all ready bytecode so resting windows retain zero speculative
/// precompile buffers).
pub(crate) fn evict_unused_ready(app: &App, full_rest: bool) -> usize {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let asked = (!full_rest).then(|| plugins.dormant.asked.try_borrow().ok()).flatten();
    plugins.dormant.precompile.evict_ready(|id| {
        if full_rest {
            return false;
        }
        let Some(p) = plugins.find(id).map(|i| &plugins.list[i]) else {
            return false;
        };
        if matches!(p.life, crate::plugin_host::Life::Loading) {
            return true;
        }
        if !matches!(p.life, crate::plugin_host::Life::Dormant) {
            return false;
        }
        let wait_next = plugins
            .dormant
            .asleep
            .get(id)
            .is_some_and(|a| a.wait == opencode_plugin_runtime::dormant::Wait::Next);
        let asked_next = asked.as_ref().is_some_and(|q| {
            q.iter()
                .any(|(aid, wait)| aid == id && *wait == opencode_plugin_runtime::dormant::Wait::Next)
        });
        wait_next || asked_next
    })
}
