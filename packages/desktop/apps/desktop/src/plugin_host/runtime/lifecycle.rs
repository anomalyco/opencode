//! Plugin runtime lifecycle: stepping `Life`, `Trust`, and `Hot`, starting/stopping/reloading
//! PsychoScript VMs, delivering host signals, and the per-frame `poll` loop.

pub(super) mod reap;
mod signals;
pub(super) mod start;
#[path = "sync.rs"]
pub(super) mod sync;

pub(super) use self::reap::adopt_card_reload;
pub use self::signals::fire_named;
pub(super) use self::signals::fire_named_impl;
use self::signals::{VmDispatchCtx, dispatch_vm_work, fire_disposing, half_matches_any_event};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use self::start::compile_sources;
use self::start::start;
pub(super) use self::start::{plugin_folder, start_app_half};

use opencode_plugin_runtime::machines::LiveVm;
use rune::Tx;
use rune_psychoscript::LogLevel;

use std::sync::atomic::Ordering;

use super::boot::save_record;
use super::engine::PollVmsArgs;
use super::trust::{step_trust, step_trust_local};
use super::{dormant, engine, hot, plugin, poll_state, sources};
use crate::App;
use crate::plugin_host::{
    FlyoutEvent, Life, LifeEffect, LifeEvent, Origin, Overlay, Trust, TrustEvent, bump, console,
    cx, epoch, mark, project_request, requests, servers, services, tasks,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::{Hot, HotEffect};
use crate::shell::perf::spans;

/// Steps plugin `i`'s life with `event` and carries out what the step asks for.
pub fn drive(app: &mut App, i: usize, event: LifeEvent) {
    let sleeping = matches!(event, LifeEvent::Sleep);
    let start_failed = matches!(event, LifeEvent::StartFailed(_, _));
    #[cfg(target_arch = "wasm32")]
    let was_loading = matches!(app.plugins.list[i].life, Life::Loading);
    let life = std::mem::replace(&mut app.plugins.list[i].life, Life::Discovered);
    let (life, effects) = life.step(event);
    app.plugins.list[i].life = life;
    if start_failed {
        let id = app.plugins.list[i].manifest.id.clone();
        app.plugins.clear_model_badges(&id, None);
    }
    #[cfg(target_arch = "wasm32")]
    if was_loading && !matches!(app.plugins.list[i].life, Life::Loading | Life::Running(_)) {
        let id = app.plugins.list[i].manifest.id.clone();
        let reason = if start_failed { "plugin failed to load" } else { "plugin stopped loading" };
        super::psbc_web::cancel_loading(app, &id, reason);
    }
    for effect in effects {
        match effect {
            LifeEffect::Start => start(app, i),
            LifeEffect::Stop(script) => {
                if let Some(eng) = engine::ready(app) {
                    (eng.stop_vm)(app, i, script, sleeping);
                }
            }
            LifeEffect::Report(e) => console::push(&app.plugins.list[i].manifest.id, LogLevel::Error, &e),
        }
    }
    crate::plugin_host::contrib::bump();
    bump();
    poll_state::mark_dirty(app);
    services::composer_state::refresh_composer_text_observers(app);
}



/// How long a plugin whose start ran out of time shows its error card before it starts again, in s.
const RESTART_AFTER: f64 = 2.0;
/// Restarts a plugin gets after its start ran out of time, per window, never reset: one. It repairs
/// a false positive of our own watchdog (a busy machine at boot); official has no such watchdog and
/// restarts nothing by itself. A start that times out again stays on its error card with Reload.
const RESTARTS: u32 = 1;

/// The window's plugins whose start ran out of time: each restart still to come (the plugin, and
/// when it is due on `app.clock`), and how many each plugin had. Leaving the error card any other
/// way (Reload, disable, trust) stops its script, which drops the plugin's pending restart.
#[derive(Default)]
pub struct Restarts {
    pub(super) due: Vec<(String, f64)>,
    count: std::collections::BTreeMap<String, u32>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Restarts {
    /// The window is closing or the app is quitting: no plugin starts again on the way out.
    pub fn cancel_all(&mut self) { self.due.clear(); }
}

/// Plugin `id`'s start ran past the watchdog: it starts again in [`RESTART_AFTER`], up to
/// [`RESTARTS`] time; meanwhile its surfaces show the error card and the console says so.
pub(super) fn restart_later(app: &mut App, id: &str) {
    let at = *app.clock + RESTART_AFTER;
    let restarts = &mut app.plugins.restarts;
    let n = restarts.count.entry(id.to_owned()).or_insert(0);
    if *n >= RESTARTS { return; }
    *n += 1;
    restarts.due.push((id.to_owned(), at));
    console::push(id, LogLevel::Warn, "its start ran out of time; starting it again");
    if let Some(w) = app.plugins.waker.clone() { w(); }
}

/// Starts again one plugin whose restart came due ([`restart_later`]) and wakes for the next. One a
/// frame: plugins that timed out together in a busy boot don't all start again in one frame.
fn poll_restarts(app: &mut App, tx: &mut Tx) -> bool {
    let now = *app.clock;
    let id = app.plugins.restarts.due.iter().position(|(_, at)| *at <= now).map(|k| app.plugins.restarts.due.remove(k).0);
    if let Some(next) = app.plugins.restarts.due.iter().map(|(_, at)| *at).min_by(f64::total_cmp) { tx.wake_at(next.max(now)); }
    let Some(i) = id.and_then(|id| app.plugins.find(&id)).filter(|&i| matches!(app.plugins.list[i].life, Life::Errored { .. })) else { return false };
    drive(app, i, LifeEvent::Load);
    true
}

/// Explicit per-window disposal state machine so `ctx.Disposing` fires at most once per window.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowDisposePhase { #[default] Running, Disposed }

/// Registered in `PluginHostFeature::register`.
#[cfg(not(target_arch = "wasm32"))]
pub static WINDOW_DISPOSE: opencode_kernel::Slot<WindowDisposePhase> = opencode_kernel::Slot::new();

/// Fires `ctx.Disposing(reason)` on every running window-half plugin as the host window closes or
/// the application quits, then reaps non-detached resources and flushes detached child spawns.
#[cfg(not(target_arch = "wasm32"))]
pub fn dispose_window(app: &mut App, reason: opencode_plugin_spec::DisposeReason) {
    let slot = app.kernel.slots.get_mut(&WINDOW_DISPOSE);
    if *slot == WindowDisposePhase::Disposed { return; }
    *slot = WindowDisposePhase::Disposed;
    sync::unregister(&app.window.id);
    #[cfg(target_os = "macos")]
    if reason == opencode_plugin_spec::DisposeReason::WindowClose && !app.any_other_live_window() { super::app_half::ensure_menubar_halves(app); }
    if let Some(eng) = engine::ready(app) {
        for i in 0..app.plugins.list.len() {
            (eng.dispose_window_vm)(app, i, reason);
        }
    }
    services::composer_state::refresh_composer_text_observers(app);
    #[cfg(not(target_arch = "wasm32"))]
    opencode_plugin_runtime::process::flush_detached(std::time::Duration::from_millis(300));
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn dispose_window_vm_impl(app: &mut App, i: usize, reason: opencode_plugin_spec::DisposeReason) {
    let half = app.plugins.list[i].half.clone();
    let vm = app.plugins.list[i].script().and_then(LiveVm::vm_id).or_else(|| half.adopted_vm.get());
    if let Some(script) = app.plugins.list[i].script().and_then(engine::as_script) {
        fire_disposing(app, &half, script, reason);
        script.close_completions();
    }
    services::reap(&half, None);
    if let Some(vm) = vm { services::store::withdraw_vm(&half.id, plugin::Kind::Window, vm); }
    services::browser_contract::revoke_half(&half.token, None);
    services::shaders::reap_plugin(app, &half.id, None);
    half.clear_stopped_vm();
}

/// [`LifeEffect::Stop`]: fires `Disposing("disable")` in `script`, then withdraws what plugin `i`
/// contributed and reaps its processes; the script goes with this call.
pub(super) fn stop_impl(app: &mut App, i: usize, script: Box<dyn LiveVm>, sleeping: bool) {
    // Off its error card some other way first (Reload, disable, trust): no restart comes after.
    let id = app.plugins.list[i].manifest.id.clone();
    app.plugins.restarts.due.retain(|(k, _)| *k != id);
    let half = app.plugins.list[i].half.clone();
    let vm = script.vm_id().or_else(|| half.adopted_vm.get());
    if let Some(raw) = engine::as_script(&*script) {
        fire_disposing(app, &half, raw, opencode_plugin_spec::DisposeReason::Disable);
        raw.close_completions();
    }
    half.clear_stopped_vm();
    drop(script);
    crate::plugin_host::contrib::bump();
    reap::reap_plugin_surfaces(app, &half.id, &half, None);
    if let Some(vm) = vm {
        services::store::withdraw_vm(&half.id, plugin::Kind::Window, vm);
    }
    if !sleeping {
        app.plugins.clear_model_badges(&half.id, None);
        services::shaders::reap_plugin(app, &half.id, None);
    }
    app.plugins.shared.images.borrow_mut().forget(&half.id);
    app.plugins.shared.videos.borrow_mut().forget(&half.id);
    app.plugins.shared.audio.borrow_mut().forget(&half.id);
    crate::plugin_host::icons::clear_plugin(&half.id);
    app.plugins.overlay.close_for(&half.id);
    crate::plugin_host::ui::titlebar_pill::clear_plugin(app, &half.id);
    reap::clear_transient_ui(app, &half.id, false, None);
    services::ui::clear_plugin_scroll(app, &half.id);
    opencode_ui::themes::unregister_plugin(&half.id);
    crate::plugin_host::contrib::invalidate_themes();
    if app.settings.theme.starts_with(&format!("{}:", half.id)) {
        opencode_ui::themes::set_active(opencode_ui::themes::DEFAULT);
    }
    reap::close_plugin_dialog_if(app, |plugin, _| plugin == &*half.id);
}

/// Reloads plugin `i` without referencing `hot::Prepared` from `main.wasm`.
pub fn reload_plugin(app: &mut App, i: usize) {
    let Some(p) = app.plugins.list.get(i) else { return };
    if matches!(p.life, Life::Errored { script: None, .. }) {
        if engine::is_stale(app) && engine::reload_browser_page() {
            return;
        }
        engine::mark_explicit(app);
        return drive(app, i, LifeEvent::Reload);
    }
    if let Some(eng) = engine::ready(app) {
        (eng.reload_plugin)(app, i, None);
    } else if engine::is_stale(app) {
        let _ = engine::reload_browser_page();
    }
}

/// Reloads plugin `i` from its files now (`prepared`, when the watcher compiled them), keeping
/// hot state. A failed compile or setup keeps the running VM; a failed plugin starts again.
/// Reloads a trusted running `Tier::Package` plugin in place while its SHA-256 digest still
/// matches `expected_hash`, preserving `ctx.BindHotState`. Falls back to full sidecar teardown
/// when the digest changed on disk concurrently so SHA-256 re-trust is never bypassed.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn reload_package_same_digest(app: &mut App, i: usize, expected_hash: String, target_ver: u64) {
    let Some(p) = app.plugins.list.get(i) else { return };
    if p.tier != crate::plugin_host::Tier::Package || !p.running() || !p.trust.allows() {
        return;
    }
    let origin_dir = p.origin.dir().map(std::path::Path::to_path_buf);
    let half_instance = p.half.instance_id;
    let (origin, manifest, id, deliver) = (p.origin.clone(), p.manifest.clone(), p.manifest.id.clone(), app.deliverer());
    tasks::run(move || {
        let prepared = hot::prepare(&origin, &manifest);
        deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
            let Some(i) = app.plugins.list.iter().position(|p| {
                p.manifest.id == id
                    && p.tier == crate::plugin_host::Tier::Package
                    && p.half.instance_id == half_instance
                    && p.running()
                    && p.trust.allows()
                    && p.origin.dir() == origin_dir.as_deref()
            }) else {
                return;
            };
            match prepared {
                Ok(prep) if prep.hash == expected_hash => {
                    reload_inner(app, i, Some(prep), true);
                    super::sidecar::commit_applied_version(app, &id, target_ver);
                }
                Ok(_) => super::sidecar::request_package_reload(app, &id, origin_dir),
                Err(e) => console::push(&id, LogLevel::Error, &e),
            }
            tx.instant();
        }));
    });
}

pub fn reload(app: &mut App, i: usize, prepared: Option<hot::Prepared>) {
    reload_inner(app, i, prepared, false);
}

fn reload_inner(app: &mut App, i: usize, prepared: Option<hot::Prepared>, allow_package_in_place: bool) {
    let p = &app.plugins.list[i];
    if !p.running() && !matches!(p.life, Life::Errored { .. }) {
        return;
    }
    #[cfg(target_arch = "wasm32")]
    if matches!(p.life, Life::Errored { .. }) && super::psbc_web::has_pack(&p.manifest.id) {
        return drive(app, i, LifeEvent::Reload);
    }
    services::app_meta::invalidate_local_options();
    if p.tier == crate::plugin_host::Tier::Package && !allow_package_in_place {
        let id = p.manifest.id.clone();
        let dir = p.origin.dir().map(std::path::Path::to_path_buf);
        super::sidecar::request_package_reload(app, &id, dir);
        return;
    }
    let prepared = match prepared {
        Some(prep) => prep,
        // A folder is read again on a worker, never on the app's thread.
        None if p.origin.dir().is_some() => {
            let origin_dir = p.origin.dir().map(std::path::Path::to_path_buf);
            let half_instance = p.half.instance_id;
            let (origin, manifest, id, deliver) = (p.origin.clone(), p.manifest.clone(), p.manifest.id.clone(), app.deliverer());
            tasks::run(move || {
                let prepared = hot::prepare(&origin, &manifest);
                deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
                    let Some(i) = app.plugins.list.iter().position(|p| {
                        p.manifest.id == id
                            && p.half.instance_id == half_instance
                            && !matches!(p.life, Life::Refused(_))
                            && p.origin.dir() == origin_dir.as_deref()
                    }) else {
                        return;
                    };
                    match prepared { Ok(prep) => reload(app, i, Some(prep)), Err(e) => console::push(&id, LogLevel::Error, &e) }
                    tx.instant();
                }));
            });
            return;
        }
        #[cfg(target_arch = "wasm32")]
        None if super::psbc_web::has_pack(&p.manifest.id) => match super::psbc_web::prepare_reload(&p.origin, &p.manifest) {
            Ok(prep) => prep,
            Err(e) => return console::push(&p.manifest.id, LogLevel::Error, &e),
        },
        None => match hot::prepare(&p.origin, &p.manifest) {
            Ok(prep) => prep,
            Err(e) => return console::push(&p.manifest.id, LogLevel::Error, &e),
        },
    };
    // A folder plugin runs from what was read now; validate and adopt files, manifest, and
    // capabilities atomically so a bad candidate never replaces the running snapshot.
    if p.origin.dir().is_some()
        && let Err(e) = app.plugins.list[i].adopt_dir_snapshot(prepared.files.clone().into(), prepared.manifest)
    {
        console::push(&app.plugins.list[i].manifest.id, LogLevel::Error, &e);
        return;
    }
    app.plugins.list[i].precompiled = None;
    super::precompile::clear(app, &app.plugins.list[i].manifest.id);
    if app.plugins.list[i].tier.needs_trust() {
        step_trust_local(app, i, TrustEvent::FilesChanged(prepared.hash.clone()));
        if !app.plugins.list[i].trust.allows() {
            let id = app.plugins.list[i].manifest.id.clone();
            let files = match &app.plugins.list[i].origin {
                Origin::Dir { files, .. } => Some(files.clone()),
                Origin::Embedded { .. } => None,
            };
            drive(app, i, LifeEvent::NeedTrust);
            sync::broadcast_trust_invalidated(app, &id, prepared.hash.clone(), files);
            return;
        }
    }
    let p = &app.plugins.list[i];
    if matches!(p.life, Life::Errored { .. }) {
        return drive(app, i, LifeEvent::Reload);
    }
    *p.half.catalogs.borrow_mut() = prepared.catalogs;
    sources::intern_icons(&p.manifest.id, &prepared.files);
    drive(app, i, LifeEvent::Reload);
    let p = &app.plugins.list[i];
    let Some(script) = p.script().and_then(engine::as_script) else { return };
    let half = p.half.clone();
    let prev_vm = half.adopted_vm.get();
    let result = cx::enter(app, || script.reload_compiled(prepared.sources, prepared.compiled, prepared.compile));
    let vm = script.vm_id();
    let id = app.plugins.list[i].manifest.id.clone();
    let outcome = match result {
        Ok(report) => {
            half.adopt(vm);
            reap::finish_adopted(app, i, vm, None);
            console::reloaded(&id, report);
            let allow_app_reconcile = crate::flag("--plugin-hot")
                || app.plugins.list[i].tier == crate::plugin_host::Tier::Dev
                || cfg!(debug_assertions);
            if allow_app_reconcile {
                let wants_app = app.plugins.list[i].manifest.app.is_some();
                let running_app = super::app_half::runs(&id);
                if running_app {
                    super::app_half::stop(&id);
                }
                if wants_app {
                    let _ = start::start_app_half(app, &id);
                }
            }
            Ok(())
        }
        Err(e) => {
            // `Inner::swap` rolls `script.vm_id()` back to `prev_vm` on failure, so inspect
            // `half.made` as well to withdraw contracts/resources registered by the aborted VM
            // (leaving `prev_vm`'s stacked contract provider intact in `contracts::CONTRACTS`).
            let made_vm = half.made.borrow_mut().take().map(|(v, _)| v);
            #[cfg(all(feature = "office", not(target_arch = "wasm32")))]
            services::office::reap(&half, prev_vm);
            if [made_vm, vm]
                .into_iter()
                .flatten()
                .any(|v| Some(v) != prev_vm)
            {
                services::shaders::reap_plugin(app, &id, prev_vm);
                services::session::owners::reap_plugin(app, &id, prev_vm);
            }
            let scope = services::store::window_scope(app);
            services::store::withdraw_owner(
                &id,
                plugin::Kind::Window,
                scope,
                prev_vm.filter(|_| vm == prev_vm),
            );
            Err(e.message)
        }
    };
    drive(app, i, LifeEvent::Reloaded(outcome));
}



#[derive(Clone, Copy, PartialEq, Eq)]
struct BadgeScopeKey {
    route: (u64, u64),
    tabs: (u64, u64),
    default_dir: (u64, u64),
    source: (u64, u64),
    sessions: (u64, u64),
    checkout: (u64, u64),
}

/// Per-window untracked badge-scope & running-VM count cache (registered in `PluginHostFeature::register`).
#[derive(Default)]
pub(crate) struct BadgeScopeStamp {
    badge: std::cell::Cell<Option<BadgeScopeKey>>,
    /// Cached `(plugins_id, plugins_ver, contrib_epoch, running_vm_count)`.
    running_vms: std::cell::Cell<(u64, u64, u64, u32)>,
}

pub(crate) static BADGE_SCOPE_STAMP: opencode_kernel::Slot<BadgeScopeStamp> = opencode_kernel::Slot::new();

/// O(1) cached count of running window-half plugin VMs for this window.
#[inline]
pub(crate) fn running_vm_count(app: &App) -> u32 {
    let (id, ver, cep) = (rune::Tracked::id(&app.plugins), rune::Tracked::version(&app.plugins), crate::plugin_host::contrib::epoch());
    if let Some(slot) = app.kernel.slots.try_untracked(&BADGE_SCOPE_STAMP) {
        let (cid, cver, ccep, count) = slot.running_vms.get();
        if cid == id && cver == ver && ccep == cep { return count; }
        let count = rune::Tracked::untracked(&app.plugins).list.iter()
            .filter(|p| p.half.adopted_vm.get().is_some() || p.script().and_then(LiveVm::vm_id).is_some())
            .count() as u32;
        slot.running_vms.set((id, ver, cep, count));
        return count;
    }
    rune::Tracked::untracked(&app.plugins).list.iter()
        .filter(|p| p.half.adopted_vm.get().is_some() || p.script().and_then(LiveVm::vm_id).is_some())
        .count() as u32
}

#[inline]
pub(super) fn metrics_flag_enabled() -> bool {
    static HAS_FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS_FLAG.get_or_init(|| crate::arg("--plugin-metrics-from").is_some())
}

/// Runs what is due in every plugin: finished work, timers, process output, server events,
/// store and contract changes, saved files, and steps their servers' sign-ins. At rest it enters
/// no VM. `fresh`: app state may have moved since last poll (`App::poll_panels`).
pub fn poll(app: &mut App, fresh: bool, transcript_fresh: bool, watched_stamp: u64, transcript_stamp: (u64, u64), tx: &mut Tx) -> bool {
    let now = *app.clock;
    // True zero-VM O(1) fast exit via `PluginPollState::ZeroVmQuiescent` before
    // `servers::poll_actions`, `dormant::readiness`, `host_queues_clean`, `app_half::probe_idle`,
    // and `tooltip::poll`.
    if !fresh && poll_state::check_zero_vm_quiescent(app, now, tx) {
        app.plugins.clock.set(now);
        return false;
    }
    let sync_changed = sync::poll_window(app, tx) | super::sidecar::poll_window(app, tx);
    let (entry_epoch, entry_store_gen) = (epoch(), services::store::generation());
    let entry_wake_seq = rune::Tracked::untracked(&app.plugins).wake_seq.load(Ordering::Acquire);
    let poll_snap = poll_state::PollSnap { now, watched_stamp, transcript_stamp, entry_epoch, entry_store_gen, entry_wake_seq };
    if fresh {
        if let Some(slot) = app.kernel.slots.try_untracked(&BADGE_SCOPE_STAMP) { slot.badge.set(None); }
        dormant::prune_mismatched_badges(app);
    } else if !rune::Tracked::untracked(&app.plugins).dormant.active.badge_scopes.borrow().is_empty() {
        let scope = BadgeScopeKey {
            route: (rune::Tracked::id(&app.route), rune::Tracked::version(&app.route)),
            tabs: (rune::Tracked::id(&app.tabs), rune::Tracked::version(&app.tabs)),
            default_dir: (rune::Tracked::id(&app.default_dir), rune::Tracked::version(&app.default_dir)),
            source: (rune::Tracked::id(&app.source), rune::Tracked::version(&app.source)),
            sessions: (rune::Tracked::id(&app.sessions), rune::Tracked::version(&app.sessions)),
            checkout: (rune::Tracked::id(app.checkout.tracked()), app.checkout.version()),
        };
        let changed = app.kernel.slots.try_untracked(&BADGE_SCOPE_STAMP)
            .is_none_or(|slot| slot.badge.replace(Some(scope)) != Some(scope));
        if changed { dormant::prune_mismatched_badges(app); }
    }
    servers::poll_actions(app, tx);
    if metrics_flag_enabled() { mark(&app.plugins, now); }
    let asked = app.plugins.asked.replace(false);
    let mut changed = sync_changed;
    let focused_pill = tx.focused().and_then(|k| k.strip_prefix("plugin-titlebar-"));
    if app.plugins.titlebar_focus.as_deref() != focused_pill {
        app.plugins.titlebar_focus = focused_pill.map(str::to_owned);
        changed = true;
    }
    if !changed && !asked && !fresh && poll_state::check_quiescent(app, poll_snap, tx) {
        let ui_changed = crate::plugin_host::ui::tooltip::poll(app, tx)
            | crate::plugin_host::services::composer_state::poll_route(app)
            | crate::plugin_host::ui::slots::reconcile_pill_menu(app, tx);
        if ui_changed {
            poll_state::mark_dirty(app);
            rune::Tracked::touch(&app.plugins);
        }
        app.plugins.clock.set(now);
        return ui_changed;
    }
    let perf_spans = crate::shell::perf::active_span_handle(app);
    let dormant_state = dormant::readiness(app, tx.input_waiting());
    let dormant_serviced = matches!(dormant_state, dormant::DormantReadiness::ReadyNow);
    let dormant_woke = if dormant_serviced {
        spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_MEDIA_REQ, Some("plugin_host.dormant"), || dormant::poll(app, tx))
    } else {
        let _ = dormant::sync_idle_wake(app, dormant_state, tx);
        false
    };
    changed |= dormant_woke | poll_restarts(app, tx);
    if cfg!(target_arch = "wasm32") || app.plugins.boot.later().is_empty() { dormant::save(app); }
    if let Some(eng) = engine::ready(app) {
        changed |= spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_VM, Some("plugin:app_half"), || (eng.poll_app_half)(app, now, tx));
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        if crate::menubar::is_active() && let Some(eng) = engine::ensure_ready(app, Some(tx)) {
            changed |= spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_VM, Some("plugin:app_half"), || (eng.poll_app_half)(app, now, tx));
        }
    }
    #[cfg(feature = "alloc-sites")]
    super::memory::publish_vms(app);
    project_request::poll(app, tx);
    // In non-realtime headless `--snap` runs only, settle pending async SVG decodes with a
    // bounded barrier before polling (without holding the image-store borrow across yields).
    #[cfg(not(target_arch = "wasm32"))]
    if crate::headless() && !crate::realtime() {
        let pending = app.plugins.shared.images.borrow().pending_decodes();
        if !pending.is_empty() {
            let deadline = rune::time::now() + std::time::Duration::from_millis(2500);
            while !pending.iter().all(rune::Image::is_ready) && rune::time::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
    }
    // Images, videos, and audio clips that landed or settled: dependent surfaces read them again.
    let changed_before_images = changed;
    let (img_changed, media_changed, post_img_changed, audio_levels, video_changes, embed_messages) =
        spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_MEDIA_REQ, Some("plugin_host.media"), || {
            let (img_c, media_c, audio_lv, video_c) = poll_state::poll_media(rune::Tracked::untracked(&app.plugins).as_ref());
            let mut post_c = crate::plugin_host::ui::tooltip::poll(app, tx) | crate::plugin_host::native::embeds::poll(app, tx);
            let embed_m = crate::plugin_host::native::embeds::take_messages(app);
            post_c |= crate::plugin_host::services::timeline::poll(app, tx) | crate::plugin_host::services::composer_state::poll_route(app);
            // A flyout row's aim came due: the row under the resting pointer takes over.
            if let Overlay::Popover { flyout, .. } = &app.plugins.overlay
                && let Some((attempt, due)) = flyout.due()
                && now + 1e-9 >= due
            {
                requests::step_flyout(app, None, FlyoutEvent::AimDue { attempt }, tx);
                post_c = true;
            }
            #[cfg(not(target_arch = "wasm32"))]
            if app.plugins.watcher.as_ref().is_some_and(hot::Watcher::has_ready)
                && let Some(eng) = engine::ready(app)
            {
                post_c |= (eng.poll_watcher)(app);
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                post_c |= super::boot::poll_root_watcher(app);
            }
            (img_c, media_c, post_c, audio_lv, video_c, embed_m)
        });
    changed |= img_changed | media_changed | post_img_changed;
    const MAX_DRAIN_PER_POLL: usize = 64;
    let bounded = !crate::headless() || crate::harness_writes();
    let events = {
        let mut q = app.plugins.events.borrow_mut();
        if bounded && q.len() > MAX_DRAIN_PER_POLL {
            tx.wake_after(std::time::Duration::ZERO);
            q.drain(..MAX_DRAIN_PER_POLL).collect()
        } else {
            std::mem::take(&mut *q)
        }
    };
    let proc_limit = bounded.then_some(MAX_DRAIN_PER_POLL);
    let pre_loop_dirty = changed_before_images || post_img_changed;
    let loop_entry_epoch = epoch();
    let loop_entry_store_gen = services::store::generation();
    if let Some(eng) = engine::ready(app) {
        changed |= (eng.poll_window_vms)(app, PollVmsArgs {
            now, fresh, transcript_fresh, pre_loop_dirty, entry_wake_seq, entry_store_gen, loop_entry_epoch,
            #[cfg(not(target_arch = "wasm32"))] proc_limit,
            events, video_changes, audio_levels, embed_messages,
        }, tx);
    } else {
        if let Some(sl) = app.kernel.slots.try_untracked(&poll_state::PLUGIN_POLL_STATE) {
            sl.last_polled_wake_seq.set(entry_wake_seq);
        }
        for (_, _, data) in events {
            crate::plugin_host::drop_arc_value_off_ui(data);
        }
    }
    if services::store::generation() != loop_entry_store_gen {
        tx.wake_after(std::time::Duration::ZERO);
    }
    if !app.plugins.pending_requests.borrow().is_empty() {
        spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_MEDIA_REQ, Some("plugin_host.requests"), || requests::carry_out_bounded(app, tx, proc_limit));
    }
    changed |= crate::plugin_host::ui::slots::reconcile_pill_menu(app, tx);
    #[cfg(not(target_arch = "wasm32"))]
    let sync_changed = crate::plugin_host::aux_windows::has_open(app)
        && engine::ready(app).is_some_and(|eng| spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_MEDIA_REQ, Some("plugin_host.aux_windows"), || (eng.aux_sync_renders)(app, tx)));
    #[cfg(target_arch = "wasm32")]
    let sync_changed = false;
    let slept = !dormant_woke && dormant::poll_active_sleep(app, tx);
    let exit_store_gen = services::store::generation();
    let store_changed = app.plugins.last_store_gen.replace(exit_store_gen) != exit_store_gen;
    changed |= slept || sync_changed || entry_epoch != epoch() || store_changed;
    // What a plugin shows lives in its VM, which `Tracked` can't see: a poll that changed what
    // plugins draw marks the host written, so the regions that show plugin surfaces build again.
    if changed { rune::Tracked::touch(&app.plugins); }
    app.plugins.clock.set(now);
    let contrib_ep = crate::plugin_host::contrib::epoch();
    if app.plugins.boot.is_started() && app.plugins.synced.get() != contrib_ep {
        app.plugins.synced.set(contrib_ep);
        spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_MEDIA_REQ, Some("plugin_host.contrib_sync"), || crate::plugin_host::contrib::sync(app));
    }
    poll_state::settle(app, poll_snap, changed, asked, dormant_serviced, tx);
    changed || asked
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn poll_watcher_impl(app: &mut App) -> bool {
    let mut changed = false;
    for (plugin_id, watched_dir, event) in app.plugins.watcher.as_ref().map(hot::Watcher::take).unwrap_or_default() {
        let Some(i) = app.plugins.list.iter().position(|p| {
            p.manifest.id == plugin_id && !matches!(p.life, Life::Refused(_)) && p.origin.dir() == Some(watched_dir.as_path())
        }) else { continue };
        if app.plugins.list[i].tier == crate::plugin_host::Tier::Package { continue; }
        let hot = std::mem::replace(&mut app.plugins.list[i].hot, Hot::Idle);
        let (hot, effects) = hot.step(event);
        app.plugins.list[i].hot = hot;
        for effect in effects {
            match effect {
                HotEffect::Prewarm => if let Some(s) = app.plugins.list[i].script().and_then(engine::as_script) { cx::enter(app, || s.prewarm()); },
                HotEffect::Swap(prepared) => reload(app, i, Some(*prepared)),
                HotEffect::Report(e) => console::push(&app.plugins.list[i].manifest.id, LogLevel::Error, &e),
            }
            changed = true;
        }
    }
    changed
}

pub(super) fn poll_window_vms_impl(app: &mut App, args: PollVmsArgs, tx: &mut Tx) -> bool {
    let perf_spans = crate::shell::perf::active_span_handle(app);
    let has_any_catch_up = !app.plugins.dormant.catch_up.is_empty();
    let active_srv = (!args.events.is_empty() || has_any_catch_up).then(|| services::session::server_id(crate::servers::runtime::active(app)));
    let cur_closed_seq = services::app_meta::host_window_closed_seq();
    let cur_removed_seq = services::app_meta::workspace_removed_seq();
    let mut changed = false;
    for i in 0..app.plugins.list.len() {
        let (vm, before, label, broadcast_pending, run_watches, has_catch_up, has_work) = {
            let p = &app.plugins.list[i];
            let Some(vm) = p.script().and_then(LiveVm::vm_id) else { continue };
            let half = &p.half;
            let label = perf_spans.as_ref().map(|_| spans::bundled_plugin_label(p.tier, &p.manifest.id));
            let broadcast_pending = half.host_window_closed_seq.get() != cur_closed_seq || half.workspace_removed_seq.get() != cur_removed_seq;
            let run_watches = !half.signals.borrow().is_empty()
                && (args.fresh || (args.transcript_fresh && half.watches_transcript()) || args.pre_loop_dirty || epoch() != args.loop_entry_epoch || services::store::generation() != args.entry_store_gen || broadcast_pending);
            let has_catch_up = has_any_catch_up && app.plugins.dormant.catch_up.contains_key(&*half.id);
            #[cfg(not(target_arch = "wasm32"))] let procs_pending = half.procs.has_pending();
            #[cfg(target_arch = "wasm32")] let procs_pending = false;
            let has_work = run_watches || procs_pending || half.watchers.has_pending()
                || half.sockets.has_pending() || has_catch_up
                || half_matches_any_event(half, vm, &args.events, active_srv.as_deref())
                || args.video_changes.iter().any(|(id, _)| *id == *half.id)
                || args.audio_levels.iter().any(|lv| lv.plugin == *half.id && lv.vm == Some(vm))
                || args.embed_messages.iter().any(|(id, mvm, _, _)| *id == half.id && *mvm == Some(vm));
            (vm, half.epoch.get(), label, broadcast_pending, run_watches, has_catch_up, has_work)
        };
        let mut ran = if has_work {
            let dctx = VmDispatchCtx {
                perf_spans: perf_spans.as_ref(), label,
                #[cfg(not(target_arch = "wasm32"))] proc_limit: args.proc_limit,
                active_srv: active_srv.as_deref(), events: &args.events, video_changes: &args.video_changes,
                audio_levels: &args.audio_levels, embed_messages: &args.embed_messages,
            };
            dispatch_vm_work(app, i, vm, run_watches, has_catch_up, &dctx, tx)
        } else { false };
        if broadcast_pending {
            let half = &app.plugins.list[i].half;
            half.host_window_closed_seq.set(cur_closed_seq);
            half.workspace_removed_seq.set(cur_removed_seq);
        }
        let p = &app.plugins.list[i];
        let Some(script) = p.script().and_then(engine::as_script) else { continue };
        let poll_slot = app.kernel.slots.try_untracked(&poll_state::PLUGIN_POLL_STATE);
        let cur_ver = script.version();
        let last_ver = poll_slot.and_then(|sl| sl.last_vm_version(vm));
        let wake_bumped = poll_slot.is_none_or(|sl| {
            sl.last_polled_wake_seq.get() != args.entry_wake_seq || app.plugins.wake_seq.load(Ordering::Acquire) != args.entry_wake_seq
        });
        let deadline_due = script.next_deadline().is_some_and(|due| args.now + 1e-6 >= due);
        if has_work || wake_bumped || app.plugins.waker.is_none() || last_ver != Some(cur_ver) || deadline_due {
            ran |= spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_VM, label, || cx::enter(app, || script.poll(args.now, tx)));
            if let Some(sl) = poll_slot { sl.set_vm_version(vm, script.version()); }
        }
        changed |= p.half.epoch.get() != before || (!p.half.owns_redraw && ran);
    }
    if let Some(sl) = app.kernel.slots.try_untracked(&poll_state::PLUGIN_POLL_STATE) {
        sl.last_polled_wake_seq.set(args.entry_wake_seq);
        sl.retain_vms(|vm_id| app.plugins.list.iter().any(|p| p.script().and_then(LiveVm::vm_id) == Some(vm_id)));
    }
    for (_, _, data) in args.events { crate::plugin_host::drop_arc_value_off_ui(data); }
    changed
}

/// Settings › Plugins' switch: turns plugin `id` off, or on (asking for trust first when its
/// files need an OK the user hasn't given).
pub fn toggle(app: &mut App, id: &str, tx: &mut Tx) {
    tx.instant();
    let Some(i) = app.plugins.find(id) else { return };
    let p = &app.plugins.list[i];
    match &p.life {
        // Running, Reloading, Dormant, and Errored plugins are enabled (switch ON): clicking
        // disables them cleanly (stopping any errored script and revoking third-party trust).
        Life::Running(_) | Life::Reloading(_) | Life::Errored { .. } | Life::Dormant => {
            let revoke_trust = p.tier.needs_trust();
            dormant::forget(app, id);
            drive(app, i, LifeEvent::Disable);
            app.plugins.disabled.insert(id.to_owned());
            // A plugin from outside the app: the OK goes with the switch, so on again asks again.
            step_trust_local(app, i, TrustEvent::Revoke);
            // Coordinate sibling window disables before stopping the shared app half + server sources.
            sync::broadcast_disable(app, id, revoke_trust);
        }
        // Deferred after "Not now" (switch OFF): the first click re-opens the trust prompt.
        Life::AwaitingTrust => {
            if matches!(p.trust, Trust::Granting { .. }) { return; }
            let allows = p.trust.allows();
            app.plugins.disabled.remove(id);
            if allows {
                if sync::broadcast_enable(app, id) {
                    drive(app, i, LifeEvent::Load);
                }
            } else {
                step_trust(app, i, TrustEvent::Ask);
            }
        }
        Life::Disabled => {
            let allows = p.trust.allows();
            app.plugins.disabled.remove(id);
            if allows {
                if sync::broadcast_enable(app, id) {
                    drive(app, i, LifeEvent::Load);
                }
            } else {
                step_trust(app, i, TrustEvent::Ask);
                drive(app, i, LifeEvent::NeedTrust);
            }
        }
        Life::Discovered | Life::Loading | Life::Refused(_) => return,
    }
    save_record(app, id, None);
    #[cfg(not(target_arch = "wasm32"))]
    if id == crate::surfaces::browser::PLUGIN { crate::surfaces::browser::rpc::on_browser_plugin_changed(app); }
}
