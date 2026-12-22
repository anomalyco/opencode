//! Plugin runtime lifecycle: stepping `Life` and `Hot`, starting/stopping/reloading PsychoScript
//! VMs, delivering host signals, and the per-frame `poll` loop.
//!
//! All orchestration runs behind [`host::PluginLifecycleHost`] (main-chunk / frame-0 safe) and
//! [`host::PluginLifecycleVmHost`] (`psychoscript` split-chunk extension); the bottom facade keeps
//! every external `plugin_host::runtime::lifecycle::*` `App`-taking signature unchanged.

#![forbid(unsafe_code)]

pub(super) mod adapter;
pub(super) mod host;
pub(super) mod reap;
mod signals;
pub(super) mod start;
#[path = "sync.rs"]
pub(super) mod sync;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use opencode_plugin_runtime::hot::Prepared;
use opencode_plugin_runtime::icons;
use opencode_plugin_runtime::machines::{LifeEvent, LiveVm, TrustEvent};
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::process::flush_detached;
use opencode_plugin_runtime::sources::Tier;
use opencode_plugin_spec::DisposeReason;
use rune::Tx;
use rune_psychoscript::{Data, LogLevel};

#[cfg(not(target_arch = "wasm32"))]
pub use self::adapter::WINDOW_DISPOSE;
pub(crate) use self::adapter::BADGE_SCOPE_STAMP;
pub(super) use self::adapter::metrics_flag_enabled;
#[cfg(not(target_arch = "wasm32"))]
use self::host::PackageReloadTarget;
use self::host::{
    FindPlugin, HostAction as A, HostBoolAction as B, HostQuery as Q, HostText, HostU64 as U,
    PerfSpan, PluginLifeKind, PluginLifecycleHost, PluginLifecycleVmHost, PollSnap, PollVmsInput,
    RoAction as R, RoBoolAction as RB, VmAction as VA, VmOptU64, VmQuery as VQ, VmRoAction as VR,
};
use self::signals::{VmDispatchCtx, dispatch_vm_work, half_matches_any_event};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use self::start::compile_sources;
use self::start::start;
pub(super) use self::start::{plugin_folder, start_app_half};
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::HotEffect;
use crate::plugin_host::{LifeEffect, console};

thread_local! {
    /// Last start-failure message surfaced as a toast per plugin id; cleared on start, disable, or trust prompt.
    static NOTIFIED_START_FAILURES: RefCell<BTreeMap<String, String>> = const { RefCell::new(BTreeMap::new()) };
}

/// Steps plugin `i`'s life with `event` and carries out what the step asks for.
pub(super) fn drive_host(host: &mut dyn PluginLifecycleHost, i: usize, event: LifeEvent) {
    drive_host_inner(host, i, event, true);
}

pub(super) fn drive_host_inner(host: &mut dyn PluginLifecycleHost, i: usize, event: LifeEvent, notify_failure: bool) {
    let sleeping = matches!(event, LifeEvent::Sleep);
    let start_failed = matches!(event, LifeEvent::StartFailed(_, _));
    let clear_notified = matches!(event, LifeEvent::Started(_) | LifeEvent::Disable | LifeEvent::NeedTrust);
    let stepped = host.step_life(i, event);
    if clear_notified {
        NOTIFIED_START_FAILURES.with_borrow_mut(|m| {
            m.remove(host.plugin_id(i));
        });
    }
    if start_failed {
        host.run(A::ClearModelBadgesAt(i));
    }
    #[cfg(target_arch = "wasm32")]
    if stepped.cancel_loading {
        host.run(A::CancelPsbcLoading { index: i, start_failed });
    }
    for effect in stepped.effects {
        match effect {
            LifeEffect::Start => start(host, i),
            LifeEffect::Stop(script) => host.stop_vm_engine(i, script, sleeping),
            LifeEffect::Report(e) => {
                console::push(host.plugin_id(i), LogLevel::Error, &e);
                if start_failed && notify_failure {
                    let id = host.plugin_id(i).to_owned();
                    let already = NOTIFIED_START_FAILURES
                        .with_borrow(|m| m.get(&id).is_some_and(|prev| prev == &e));
                    if !already && host.run_bool(B::NotifyStartFailed(i)) {
                        NOTIFIED_START_FAILURES.with_borrow_mut(|m| {
                            m.insert(id, e);
                        });
                    }
                }
            }
        }
    }
    host.run(A::MarkLifecycleDirty);
    host.run(A::RefreshComposerTextObservers);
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
    count: BTreeMap<String, u32>,
}

impl Restarts {
    /// Whether plugin `id` still has an automatic restart left after a start timeout.
    pub(super) fn can_restart(&self, id: &str) -> bool {
        self.count.get(id).copied().unwrap_or(0) < RESTARTS
    }

    /// The window is closing or the app is quitting: no plugin starts again on the way out.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn cancel_all(&mut self) { self.due.clear(); }
}

/// Plugin `id`'s start ran past the watchdog: it starts again in [`RESTART_AFTER`], up to
/// [`RESTARTS`] time; meanwhile its surfaces show the error card and the console says so.
pub(super) fn restart_later(host: &mut dyn PluginLifecycleHost, id: &str) {
    let at = host.clock() + RESTART_AFTER;
    let restarts = host.restarts_mut();
    let n = restarts.count.entry(id.to_owned()).or_insert(0);
    if *n >= RESTARTS {
        return;
    }
    *n += 1;
    restarts.due.push((id.to_owned(), at));
    console::push(id, LogLevel::Warn, "its start ran out of time; starting it again");
    host.run_ro(R::WakePlugin);
}

/// Starts again one plugin whose restart came due ([`restart_later`]) and wakes for the next. One a
/// frame: plugins that timed out together in a busy boot don't all start again in one frame.
fn poll_restarts(host: &mut dyn PluginLifecycleHost, tx: &mut Tx) -> bool {
    let now = host.clock();
    let due_idx = host.restarts().due.iter().position(|(_, at)| *at <= now);
    let id = due_idx.map(|k| host.restarts_mut().due.remove(k).0);
    if let Some(next) = host.restarts().due.iter().map(|(_, at)| *at).min_by(f64::total_cmp) {
        tx.wake_at(next.max(now));
    }
    let Some(id) = id else { return false };
    let Some(i) = host.find_plugin_by(FindPlugin::Id(&id)) else { return false };
    if !host.plugin_summary(i).is_some_and(|s| matches!(s.life, PluginLifeKind::Errored { .. })) {
        return false;
    }
    drive_host(host, i, LifeEvent::Load);
    true
}

/// Explicit per-window disposal state machine so `ctx.Disposing` fires at most once per window.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowDisposePhase { #[default] Running, Disposed }

#[cfg(not(target_arch = "wasm32"))]
fn dispose_window_host(host: &mut dyn PluginLifecycleHost, reason: DisposeReason) {
    if !host.run_bool(B::MarkWindowDisposed) {
        return;
    }
    sync::unregister(host);
    #[cfg(target_os = "macos")]
    if reason == DisposeReason::WindowClose && !host.query(Q::AnyOtherLiveWindow) {
        host.run(A::EnsureMenubarHalves);
    }
    if host.query(Q::EngineReady) {
        let count = host.scalar(U::PluginCount) as usize;
        for i in 0..count {
            host.run(A::DisposeWindowVm { index: i, reason });
        }
    }
    host.run(A::RefreshComposerTextObservers);
    flush_detached(Duration::from_millis(300));
}

#[cfg(not(target_arch = "wasm32"))]
fn dispose_window_vm_host(host: &mut dyn PluginLifecycleVmHost, i: usize, reason: DisposeReason) {
    let half_id = host.half_id(i).to_owned();
    let vm = host.dispose_window_script(i, reason);
    host.vm_run_ro(VR::ReapServices(i));
    if let Some(vm) = vm {
        host.vm_run_ro(VR::WithdrawWindowStoreVm { id: &half_id, vm });
    }
    host.vm_run_ro(VR::RevokeBrowserContract(i));
    host.vm_run(VA::ReapShaders { id: &half_id, keep_vm: None });
    host.vm_run_ro(VR::ClearStoppedVm(i));
}

/// [`LifeEffect::Stop`]: fires `Disposing("disable")` in `script`, then withdraws what plugin `i`
/// contributed and reaps its processes; the script goes with this call.
fn stop_host(host: &mut dyn PluginLifecycleVmHost, i: usize, script: Box<dyn LiveVm>, sleeping: bool) {
    // Off its error card some other way first (Reload, disable, trust): no restart comes after.
    let id = host.plugin_id(i).to_owned();
    host.run(A::CancelRestart(&id));
    let half_id = host.half_id(i).to_owned();
    let vm = host.dispose_script(i, &*script, DisposeReason::Disable);
    drop(script);
    host.run_ro(R::BumpContribEpoch);
    reap::reap_plugin_surfaces(host, i, &half_id, None);
    if let Some(vm) = vm {
        host.vm_run_ro(VR::WithdrawWindowStoreVm { id: &half_id, vm });
    }
    if !sleeping {
        host.run(A::ClearModelBadges { id: &half_id, keep_vm: None });
        host.vm_run(VA::ReapShaders { id: &half_id, keep_vm: None });
    }
    host.vm_run_ro(VR::ForgetMedia(&half_id));
    icons::clear_plugin(&half_id);
    host.vm_run(VA::CloseOverlayFor(&half_id));
    host.vm_run(VA::ClearTitlebarPill(&half_id));
    reap::clear_transient_ui(host, i, false, None);
    host.vm_run(VA::ClearPluginScroll(&half_id));
    host.vm_run_ro(VR::UnregisterPluginTheme(&half_id));
    reap::close_plugin_dialog_if(host, |_, plugin, _| plugin == half_id);
}

fn reload_plugin_host(host: &mut dyn PluginLifecycleHost, i: usize) {
    let Some(summary) = host.plugin_summary(i) else { return };
    if matches!(summary.life, PluginLifeKind::Errored { has_script: false }) {
        if host.query(Q::EngineStale) && host.run_bool_ro(RB::ReloadBrowserPage) {
            return;
        }
        if summary.tier == Tier::Package && host.query(Q::EngineReady) {
            return host.run(A::RequestPackageReloadAt(i));
        }
        host.run(A::MarkEngineExplicit);
        return drive_host(host, i, LifeEvent::Reload);
    }
    if host.query(Q::EngineReady) {
        host.run(A::ReloadPluginEngine(i));
    } else if host.query(Q::EngineStale) {
        let _ = host.run_bool_ro(RB::ReloadBrowserPage);
    }
}

/// Reloads a trusted running `Tier::Package` plugin in place while its SHA-256 digest still
/// matches `expected_hash`, preserving `ctx.BindHotState`. Falls back to full sidecar teardown
/// when the digest changed on disk concurrently so SHA-256 re-trust is never bypassed.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn reload_package_same_digest(
    host: &mut dyn PluginLifecycleHost,
    i: usize,
    expected_hash: String,
    target_ver: u64,
) {
    let Some(s) = host.plugin_summary(i) else { return };
    if s.tier != Tier::Package || !s.life.is_running() || !s.trust_allows {
        return;
    }
    host.spawn_package_same_digest_reload(i, expected_hash, target_ver);
}

#[cfg(not(target_arch = "wasm32"))]
fn finish_package_same_digest_reload(
    host: &mut dyn PluginLifecycleVmHost,
    target: PackageReloadTarget,
    prepared: Result<Prepared, String>,
    tx: &mut Tx,
) {
    let Some(i) = host.find_plugin_by(FindPlugin::PackageInstance {
        id: &target.id,
        half_instance: target.half_instance,
        origin_dir: target.origin_dir.as_deref(),
    }) else {
        return;
    };
    match prepared {
        Ok(prep) if prep.hash == target.expected_hash => {
            reload_inner(host, i, Some(prep), true);
            host.run_ro(R::CommitAppliedPackageVersion { id: &target.id, target_ver: target.target_ver });
        }
        Ok(_) => host.request_package_reload(&target.id, target.origin_dir),
        Err(e) => console::push(&target.id, LogLevel::Error, &e),
    }
    tx.instant();
}

fn finish_dir_reload(
    host: &mut dyn PluginLifecycleVmHost,
    id: &str,
    half_instance: u64,
    origin_dir: Option<&Path>,
    prepared: Result<Prepared, String>,
    tx: &mut Tx,
) {
    let Some(i) = host.find_plugin_by(FindPlugin::Instance { id, half_instance, origin_dir }) else {
        return;
    };
    match prepared {
        Ok(prep) => reload_inner(host, i, Some(prep), false),
        Err(e) => console::push(id, LogLevel::Error, &e),
    }
    tx.instant();
}

/// Reloads plugin `i` from its files now (`prepared`, when the watcher compiled them), keeping
/// hot state. A failed compile or setup keeps the running VM; a failed plugin starts again.
fn reload_inner(
    host: &mut dyn PluginLifecycleVmHost,
    i: usize,
    prepared: Option<Prepared>,
    allow_package_in_place: bool,
) {
    let Some(s) = host.plugin_summary(i) else { return };
    if !s.life.is_running() && !matches!(s.life, PluginLifeKind::Errored { .. }) {
        return;
    }
    #[cfg(target_arch = "wasm32")]
    if matches!(s.life, PluginLifeKind::Errored { .. }) && host.query(Q::HasPsbcPackAt(i)) {
        return drive_host(host.as_lifecycle_mut(), i, LifeEvent::Reload);
    }
    host.run_ro(R::InvalidateLocalOptions);
    if s.tier == Tier::Package && !allow_package_in_place {
        host.run(A::RequestPackageReloadAt(i));
        return;
    }
    let prepared = match prepared {
        Some(prep) => prep,
        // A folder is read again on a worker, never on the app's thread.
        None if s.has_origin_dir => {
            host.spawn_dir_reload(i);
            return;
        }
        None => match host.prepare_reload_sync(i) {
            Ok(prep) => prep,
            Err(e) => return console::push(host.plugin_id(i), LogLevel::Error, &e),
        },
    };
    // A folder plugin runs from what was read now; validate and adopt files, manifest, and
    // capabilities atomically so a bad candidate never replaces the running snapshot.
    if s.has_origin_dir
        && let Err(e) = host.adopt_dir_snapshot(i, prepared.files.clone().into(), prepared.manifest)
    {
        console::push(host.plugin_id(i), LogLevel::Error, &e);
        return;
    }
    host.run(A::ClearPrecompiledAt(i));
    if s.tier.needs_trust() {
        host.run(A::StepTrustLocal { index: i, event: TrustEvent::FilesChanged(prepared.hash.clone()) });
        if !host.plugin_summary(i).is_some_and(|cur| cur.trust_allows) {
            let (id, files) = host.plugin_id_and_dir_files(i);
            drive_host(host.as_lifecycle_mut(), i, LifeEvent::NeedTrust);
            sync::broadcast_trust_invalidated(host.as_lifecycle(), &id, prepared.hash, files);
            return;
        }
    }
    if host.plugin_summary(i).is_some_and(|cur| matches!(cur.life, PluginLifeKind::Errored { .. })) {
        return drive_host(host.as_lifecycle_mut(), i, LifeEvent::Reload);
    }
    host.install_reload_assets(i, prepared.catalogs, &prepared.files);
    drive_host(host.as_lifecycle_mut(), i, LifeEvent::Reload);
    let Some(reloaded) = host.reload_plugin_script(i, prepared.sources, prepared.compiled, prepared.compile) else {
        return;
    };
    let id = host.plugin_id(i).to_owned();
    let outcome = match reloaded.result {
        Ok(report) => {
            let _ = host.adopt_half(i, reloaded.vm);
            reap::finish_adopted(host, i, reloaded.vm, None);
            console::reloaded(&id, report);
            let allow_app_reconcile = host.query(Q::PluginHotFlag)
                || host.plugin_summary(i).is_some_and(|cur| cur.tier == Tier::Dev)
                || cfg!(debug_assertions);
            if allow_app_reconcile {
                let wants_app = host.plugin_summary(i).is_some_and(|cur| cur.has_app_manifest);
                if host.query(Q::AppHalfRuns(&id)) {
                    host.run_ro(R::StopAppHalf(&id));
                }
                if wants_app {
                    let _ = start::start_app_half(host.as_lifecycle_mut(), &id);
                }
            }
            Ok(())
        }
        Err(message) => {
            // `Inner::swap` rolls `script.vm_id()` back to `prev_vm` on failure, so inspect
            // `half.made` as well to withdraw contracts/resources registered by the aborted VM
            // (leaving `prev_vm`'s stacked contract provider intact in `contracts::CONTRACTS`).
            let made_vm = host.vm_opt_u64(VmOptU64::TakeMadeVm(i));
            #[cfg(all(feature = "office", not(target_arch = "wasm32")))]
            host.vm_run_ro(VR::ReapOffice { index: i, keep_vm: reloaded.prev_vm });
            if [made_vm, reloaded.vm].into_iter().flatten().any(|v| Some(v) != reloaded.prev_vm) {
                host.vm_run(VA::ReapShadersAndSessionOwners { id: &id, keep_vm: reloaded.prev_vm });
            }
            host.vm_run_ro(VR::WithdrawWindowStoreOwner {
                id: &id,
                keep_vm: reloaded.prev_vm.filter(|_| reloaded.vm == reloaded.prev_vm),
            });
            Err(message)
        }
    };
    drive_host(host.as_lifecycle_mut(), i, LifeEvent::Reloaded(outcome));
}

fn poll_host(
    host: &mut dyn PluginLifecycleHost,
    fresh: bool,
    transcript_fresh: bool,
    watched_stamp: u64,
    transcript_stamp: (u64, u64),
    tx: &mut Tx,
) -> bool {
    let now = host.clock();
    // True zero-VM O(1) fast exit via `PluginPollState::ZeroVmQuiescent` before
    // `servers::poll_actions`, `dormant::readiness`, `host_queues_clean`, `app_half::probe_idle`,
    // and `tooltip::poll`.
    if !fresh && host.check_zero_vm_quiescent(now, tx) {
        host.run_ro(R::SetPluginsClock(now));
        return false;
    }
    let sync_poll = sync::poll_window(host, tx);
    let sync_changed = sync_poll | host.run_bool(B::PollSidecar(tx));
    let entry_epoch = host.scalar(U::Epoch);
    let entry_store_gen = host.scalar(U::StoreGeneration);
    let entry_wake_seq = host.scalar(U::WakeSeqUntracked);
    let poll_snap = PollSnap { now, watched_stamp, transcript_stamp, entry_epoch, entry_store_gen, entry_wake_seq };
    if fresh {
        host.run_ro(R::ClearBadgeScopeStamp);
        host.run(A::PruneMismatchedBadges);
    } else if host.query(Q::HasBadgeScopesUntracked) && host.run_bool_ro(RB::BadgeScopeChanged) {
        host.run(A::PruneMismatchedBadges);
    }
    host.run(A::PollServerActions(tx));
    if host.query(Q::MetricsFlagEnabled) {
        host.run_ro(R::MarkMetrics(now));
    }
    let asked = host.run_bool_ro(RB::TakeAsked);
    let mut changed = sync_changed;
    let focused_pill = tx.focused().and_then(|k| k.strip_prefix("plugin-titlebar-"));
    let focus_changed = host.text(HostText::TitlebarFocus) != focused_pill;
    if focus_changed {
        host.run(A::SetTitlebarFocus(focused_pill));
        changed = true;
    }
    if !changed && !asked && !fresh && host.check_quiescent(poll_snap, tx) {
        let ui_a = host.run_bool(B::PollTooltip(tx));
        let ui_b = host.run_bool(B::PollComposerRoute);
        let ui_changed = ui_a | ui_b | host.run_bool(B::ReconcilePillMenu(tx));
        if ui_changed {
            host.run_ro(R::MarkPollDirty);
            host.run_ro(R::TouchPlugins);
        }
        host.run_ro(R::SetPluginsClock(now));
        return ui_changed;
    }
    let perf_spans = host.active_span_recorder();
    let dormant_serviced = host.run_bool_ro(RB::DormantReadyOrSyncIdle(tx));
    let dormant_woke = dormant_serviced
        && perf_spans.record(PerfSpan::MediaReq, Some("plugin_host.dormant"), || host.run_bool(B::PollDormant(tx)));
    let restarts_changed = poll_restarts(host, tx);
    changed |= dormant_woke | restarts_changed;
    #[cfg(target_arch = "wasm32")]
    host.run(A::DormantSave);
    #[cfg(not(target_arch = "wasm32"))]
    if host.query(Q::BootLaterEmpty) {
        host.run(A::DormantSave);
    }
    if host.query(Q::EngineReady) {
        changed |= perf_spans.record(PerfSpan::Vm, Some("plugin:app_half"), || {
            host.run_bool_ro(RB::PollAppHalf { now, tx })
        });
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        if host.query(Q::MenubarActive) && host.run_bool(B::EnsureEngineReadyTx(tx)) {
            changed |= perf_spans.record(PerfSpan::Vm, Some("plugin:app_half"), || {
                host.run_bool_ro(RB::PollAppHalf { now, tx })
            });
        }
    }
    #[cfg(feature = "alloc-sites")]
    host.run_ro(R::PublishMemoryVms);
    host.run(A::PollProjectRequest(tx));
    // In non-realtime headless `--snap` runs only, settle pending async SVG decodes with a
    // bounded barrier before polling (without holding the image-store borrow across yields).
    #[cfg(not(target_arch = "wasm32"))]
    if host.query(Q::Headless) && !host.query(Q::Realtime) {
        host.run_ro(R::SettlePendingImageDecodes);
    }
    // Images, videos, and audio clips that landed or settled: dependent surfaces read them again.
    let changed_before_images = changed;
    let (media, post_img_changed, embed_messages) =
        perf_spans.record(PerfSpan::MediaReq, Some("plugin_host.media"), || {
            let media = host.poll_media_untracked();
            let tip_c = host.run_bool(B::PollTooltip(tx));
            let mut post_c = tip_c | host.run_bool(B::PollEmbeds(tx));
            let embed_m = host.take_embed_messages();
            let tl_c = host.run_bool(B::PollTimeline(tx));
            post_c |= tl_c | host.run_bool(B::PollComposerRoute);
            // A flyout row's aim came due: the row under the resting pointer takes over.
            if let Some((attempt, due)) = host.flyout_due()
                && now + 1e-9 >= due
            {
                host.run(A::StepFlyoutAimDue { attempt, tx });
                post_c = true;
            }
            #[cfg(not(target_arch = "wasm32"))]
            if host.query(Q::WatcherHasReady) && host.query(Q::EngineReady) {
                post_c |= host.run_bool(B::PollWatcherEngine);
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                post_c |= host.run_bool(B::PollRootWatcher);
            }
            (media, post_c, embed_m)
        });
    changed |= media.img_changed | media.media_changed | post_img_changed;
    const MAX_DRAIN_PER_POLL: usize = 64;
    let bounded = !host.query(Q::Headless) || host.query(Q::HarnessWrites);
    let proc_limit = bounded.then_some(MAX_DRAIN_PER_POLL);
    let (events, events_more) = host.drain_events(proc_limit);
    if events_more {
        tx.wake_after(Duration::ZERO);
    }
    let pre_loop_dirty = changed_before_images || post_img_changed;
    let loop_entry_epoch = host.scalar(U::Epoch);
    let loop_entry_store_gen = host.scalar(U::StoreGeneration);
    if host.query(Q::EngineReady) {
        let input = PollVmsInput {
            now, fresh, transcript_fresh, pre_loop_dirty, entry_wake_seq, entry_store_gen, loop_entry_epoch,
            #[cfg(not(target_arch = "wasm32"))] proc_limit,
            events,
            video_changes: media.video_changes,
            audio_levels: media.audio_levels,
            embed_messages,
        };
        changed |= host.poll_window_vms_engine(input, tx);
    } else {
        host.run_ro(R::SetLastPolledWakeSeqUntracked(entry_wake_seq));
        for (_, _, data) in events {
            host.run_ro(R::DropEventValue(data));
        }
    }
    if host.scalar(U::StoreGeneration) != loop_entry_store_gen {
        tx.wake_after(Duration::ZERO);
    }
    if host.query(Q::HasPendingRequests) {
        perf_spans.record(PerfSpan::MediaReq, Some("plugin_host.requests"), || {
            host.run(A::CarryOutRequests { tx, limit: proc_limit });
        });
    }
    changed |= host.run_bool(B::ReconcilePillMenu(tx));
    #[cfg(not(target_arch = "wasm32"))]
    let aux_changed = host.query(Q::AuxWindowsOpen)
        && host.query(Q::EngineReady)
        && perf_spans.record(PerfSpan::MediaReq, Some("plugin_host.aux_windows"), || {
            host.run_bool(B::AuxSyncRenders(tx))
        });
    #[cfg(target_arch = "wasm32")]
    let aux_changed = false;
    let slept = !dormant_woke && host.run_bool(B::PollActiveSleep(tx));
    let exit_store_gen = host.scalar(U::StoreGeneration);
    let store_changed = host.replace_last_store_gen(exit_store_gen) != exit_store_gen;
    changed |= slept || aux_changed || entry_epoch != host.scalar(U::Epoch) || store_changed;
    // What a plugin shows lives in its VM, which `Tracked` can't see: a poll that changed what
    // plugins draw marks the host written, so the regions that show plugin surfaces build again.
    if changed {
        host.run_ro(R::TouchPlugins);
    }
    host.run_ro(R::SetPluginsClock(now));
    let contrib_ep = host.scalar(U::ContribEpoch);
    if host.query(Q::BootStarted) && host.scalar(U::SyncedContribEpoch) != contrib_ep {
        host.run_ro(R::SetSyncedContribEpoch(contrib_ep));
        perf_spans.record(PerfSpan::MediaReq, Some("plugin_host.contrib_sync"), || {
            host.run(A::SyncContrib);
        });
    }
    host.settle_poll(poll_snap, changed, asked, dormant_serviced, tx);
    changed || asked
}

#[cfg(not(target_arch = "wasm32"))]
fn poll_watcher_host(host: &mut dyn PluginLifecycleVmHost) -> bool {
    let mut changed = false;
    for (plugin_id, watched_dir, event) in host.take_watcher_events() {
        let Some(i) = host.find_plugin_by(FindPlugin::Dir { id: &plugin_id, dir: &watched_dir }) else {
            continue;
        };
        if host.plugin_summary(i).is_some_and(|s| s.tier == Tier::Package) {
            continue;
        }
        for effect in host.step_hot(i, event) {
            match effect {
                HotEffect::Prewarm => host.vm_run_ro(VR::PrewarmScript(i)),
                HotEffect::Swap(prepared) => reload_inner(host, i, Some(*prepared), false),
                HotEffect::Report(e) => console::push(host.plugin_id(i), LogLevel::Error, &e),
            }
            changed = true;
        }
    }
    changed
}

fn poll_window_vms_host(host: &mut dyn PluginLifecycleVmHost, args: PollVmsInput, tx: &mut Tx) -> bool {
    let perf_spans = host.active_span_recorder();
    let has_any_catch_up = host.vm_query(VQ::HasAnyCatchUp);
    let active_srv = (!args.events.is_empty() || has_any_catch_up).then(|| host.active_server_id());
    let cur_closed_seq = host.scalar(U::HostWindowClosedSeq);
    let cur_removed_seq = host.scalar(U::WorkspaceRemovedSeq);
    let count = host.scalar(U::PluginCount) as usize;
    let mut changed = false;
    for i in 0..count {
        let probe = {
            let ro: &dyn PluginLifecycleVmHost = &*host;
            let Some(vm) = ro.vm_opt_u64(VmOptU64::ScriptVmId(i)) else { continue };
            let label = perf_spans.is_active().then(|| ro.plugin_span_label(i));
            let (h_closed, h_removed, before) = ro.half_poll_watermarks(i);
            let broadcast_pending = h_closed != cur_closed_seq || h_removed != cur_removed_seq;
            let run_watches = ro.vm_query(VQ::HasSignals(i))
                && (args.fresh
                    || (args.transcript_fresh && ro.vm_query(VQ::WatchesTranscript(i)))
                    || args.pre_loop_dirty
                    || ro.scalar(U::Epoch) != args.loop_entry_epoch
                    || ro.scalar(U::StoreGeneration) != args.entry_store_gen
                    || broadcast_pending);
            let has_catch_up = has_any_catch_up && ro.vm_query(VQ::HasCatchUp(i));
            let half_id = ro.half_id(i);
            let has_work = run_watches
                || ro.vm_query(VQ::HasPendingIo(i))
                || has_catch_up
                || half_matches_any_event(ro, i, vm, &args.events, active_srv.as_deref())
                || args.video_changes.iter().any(|(id, _)| id.as_str() == half_id)
                || args.audio_levels.iter().any(|lv| lv.plugin.as_str() == half_id && lv.vm == Some(vm))
                || args.embed_messages.iter().any(|(id, mvm, _, _)| id.as_ref() == half_id && *mvm == Some(vm));
            (vm, before, label, broadcast_pending, run_watches, has_catch_up, has_work)
        };
        let (vm, before, label, broadcast_pending, run_watches, has_catch_up, has_work) = probe;
        let mut ran = if has_work {
            let dctx = VmDispatchCtx {
                perf_spans: &perf_spans,
                label,
                #[cfg(not(target_arch = "wasm32"))] proc_limit: args.proc_limit,
                active_srv: active_srv.as_deref(),
                events: &args.events,
                video_changes: &args.video_changes,
                audio_levels: &args.audio_levels,
                embed_messages: &args.embed_messages,
            };
            dispatch_vm_work(host, i, vm, run_watches, has_catch_up, &dctx, tx)
        } else {
            false
        };
        if broadcast_pending {
            host.vm_run_ro(VR::SetBroadcastWatermarks { index: i, closed_seq: cur_closed_seq, removed_seq: cur_removed_seq });
        }
        let Some((cur_ver, next_deadline)) = host.plugin_script_poll_meta(i) else { continue };
        let last_ver = host.vm_opt_u64(VmOptU64::LastVmVersion(vm));
        let wake_bumped = host.vm_query(VQ::WakeBumped(args.entry_wake_seq));
        let deadline_due = next_deadline.is_some_and(|due| args.now + 1e-6 >= due);
        if has_work || wake_bumped || host.query(Q::WakerMissing) || last_ver != Some(cur_ver) || deadline_due {
            let (polled, new_ver) = perf_spans.record(PerfSpan::Vm, label, || host.poll_plugin_script(i, args.now, tx));
            ran |= polled;
            host.vm_run_ro(VR::SetVmVersionUntracked { vm, version: new_ver });
        }
        let (after_epoch, owns_redraw) = host.half_post_poll(i);
        changed |= after_epoch != before || (!owns_redraw && ran);
    }
    host.vm_run_ro(VR::FinishPollVmsSlot { entry_wake_seq: args.entry_wake_seq });
    for (_, _, data) in args.events {
        host.run_ro(R::DropEventValue(data));
    }
    changed
}

fn toggle_host(host: &mut dyn PluginLifecycleHost, id: &str, tx: &mut Tx) {
    tx.instant();
    let Some(i) = host.find_plugin_by(FindPlugin::Id(id)) else { return };
    let Some(s) = host.plugin_summary(i) else { return };
    match s.life {
        // Running, Reloading, Dormant, and Errored plugins are enabled (switch ON): clicking
        // disables them cleanly (stopping any errored script and revoking third-party trust).
        PluginLifeKind::Running
        | PluginLifeKind::Reloading
        | PluginLifeKind::Errored { .. }
        | PluginLifeKind::Dormant => {
            let revoke_trust = s.tier.needs_trust();
            host.run(A::DormantForget(id));
            drive_host(host, i, LifeEvent::Disable);
            host.run(A::InsertDisabled(id));
            // A plugin from outside the app: the OK goes with the switch, so on again asks again.
            host.run(A::StepTrustLocal { index: i, event: TrustEvent::Revoke });
            // Coordinate sibling window disables before stopping the shared app half + server sources.
            sync::broadcast_disable(host, id, revoke_trust);
        }
        // Deferred after "Not now" (switch OFF): the first click re-opens the trust prompt.
        PluginLifeKind::AwaitingTrust => {
            if s.trust_granting { return; }
            host.run(A::RemoveDisabled(id));
            if s.trust_allows {
                if sync::broadcast_enable(host, id) { drive_host(host, i, LifeEvent::Load); }
            } else {
                host.run(A::StepTrust { index: i, event: TrustEvent::Ask });
            }
        }
        PluginLifeKind::Disabled => {
            host.run(A::RemoveDisabled(id));
            if s.trust_allows {
                if sync::broadcast_enable(host, id) { drive_host(host, i, LifeEvent::Load); }
            } else {
                host.run(A::StepTrust { index: i, event: TrustEvent::Ask });
                drive_host(host, i, LifeEvent::NeedTrust);
            }
        }
        PluginLifeKind::Discovered | PluginLifeKind::Loading | PluginLifeKind::Refused => return,
    }
    host.run_ro(R::SaveRecord(id));
    #[cfg(not(target_arch = "wasm32"))]
    host.run(A::NotifyBrowserPluginChanged(id));
}

// ── Desktop facade (preserves concrete `&App` / `&mut App` signatures & `engine.rs` fn pointers) ──

/// Steps plugin `i`'s life with `event` and carries out what the step asks for.
pub fn drive(app: &mut App, i: usize, event: LifeEvent) { drive_host(app, i, event); }
/// Steps plugin `i`'s life without raising a start-failure toast (covered by a bulk runtime notice).
#[cfg(target_arch = "wasm32")]
pub(super) fn drive_quiet(app: &mut App, i: usize, event: LifeEvent) { drive_host_inner(app, i, event, false); }
/// Fires plugin `i`'s host signal `name` with `payload`, if its running VM made it.
pub fn fire_named(app: &App, i: usize, name: &str, payload: Data) -> bool { signals::fire_named(app, i, name, payload) }
pub(super) fn fire_named_impl(app: &App, i: usize, name: &str, payload: Data) -> bool { signals::fire_named_impl(app, i, name, payload) }
/// Fires `ctx.Disposing(reason)` on every running window-half plugin as the host window closes or quits.
#[cfg(not(target_arch = "wasm32"))]
pub fn dispose_window(app: &mut App, reason: DisposeReason) { dispose_window_host(app, reason); }
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn dispose_window_vm_impl(app: &mut App, i: usize, reason: DisposeReason) { dispose_window_vm_host(app, i, reason); }
pub(super) fn stop_impl(app: &mut App, i: usize, script: Box<dyn LiveVm>, sleeping: bool) { stop_host(app, i, script, sleeping); }
/// Reloads plugin `i` without referencing `hot::Prepared` from `main.wasm`.
pub fn reload_plugin(app: &mut App, i: usize) { reload_plugin_host(app, i); }
/// Reloads plugin `i` from its files now (`prepared`, when the watcher compiled them).
pub fn reload(app: &mut App, i: usize, prepared: Option<Prepared>) { reload_inner(app, i, prepared, false); }
/// O(1) cached count of running window-half plugin VMs for this window.
pub(crate) fn running_vm_count(app: &App) -> u32 { adapter::running_vm_count(app) }
/// Runs what is due in every plugin. `fresh`: app state may have moved since last poll.
pub fn poll(app: &mut App, fresh: bool, transcript_fresh: bool, watched_stamp: u64, transcript_stamp: (u64, u64), tx: &mut Tx) -> bool {
    poll_host(app, fresh, transcript_fresh, watched_stamp, transcript_stamp, tx)
}
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn poll_watcher_impl(app: &mut App) -> bool { poll_watcher_host(app) }
pub(super) fn poll_window_vms_impl(app: &mut App, args: super::engine::PollVmsArgs, tx: &mut Tx) -> bool {
    poll_window_vms_host(app, adapter::into_poll_vms_input(args), tx)
}
/// Settings › Plugins' switch: turns plugin `id` off, or on.
pub fn toggle(app: &mut App, id: &str, tx: &mut Tx) { toggle_host(app, id, tx); }
pub(super) fn adopt_card_reload(app: &mut App, half: &Rc<super::plugin::Half>, tx: Option<&mut Tx>) {
    adapter::adopt_card_reload(app, half, tx);
}
