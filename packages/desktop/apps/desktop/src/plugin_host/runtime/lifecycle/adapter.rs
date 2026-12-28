//! Desktop-only host adapter implementing [`PluginLifecycleHost`] and [`PluginLifecycleVmHost`]
//! for [`App`], plus per-window lifecycle kernel slots (`WINDOW_DISPOSE`, `BADGE_SCOPE_STAMP`).

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use opencode_kit::model::Message;
use opencode_plugin_runtime::catalogs::Catalogs;
use opencode_plugin_runtime::dormant::Record;
use opencode_plugin_runtime::hot::Prepared;
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::machines::{Hot, HotEffect, HotEvent};
use opencode_plugin_runtime::machines::{Life, LifeEvent, LiveVm, Trust};
use opencode_plugin_runtime::sources::{Found, Origin, Tier};
use opencode_plugin_runtime::websocket::WsPayload;
use opencode_plugin_spec::{DisposeReason, Manifest};
use opencode_storage::Lookup;
use rune::{Tracked, Tx};
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Compiled, Data, ErrorKind, JsVal, Script, Sources};

use super::super::boot::{self, save_record};
use super::super::engine::{self, PollVmsArgs};
#[cfg(feature = "alloc-sites")]
use super::super::memory;
#[cfg(target_arch = "wasm32")]
use super::super::psbc_web;
use super::super::trust::{step_trust, step_trust_local};
use super::super::{app_half, dormant, dormant_sweep, hot, plugin, poll_state, precompile, sidecar, sources, vm};
#[cfg(not(target_arch = "wasm32"))]
use super::WindowDisposePhase;
#[cfg(not(target_arch = "wasm32"))]
use super::host::{PackageReloadTarget, WatcherEvent, WindowPeer};
use super::host::{
    ActiveRoute, AppHalfEnsure, DirFiles, EmbedMessage, FindPlugin, FirstScreenPanes,
    HostAction as A, HostBoolAction as B, HostQuery as Q, HostText, HostU64, PluginLifeKind,
    PerfSpan, PluginLifecycleHost, PluginLifecycleVmHost, PluginSummary, PollMediaBatch, PollSnap,
    PollVmsInput, ReadMode, ResolvedStart, RoAction as R, RoBoolAction as RB, ScriptReloadOutcome,
    ServerEvent, SpanRecorder, SpanRunner, SpawnedScript, StartInputs, StepLifeResult,
    VmAction as VA,
    VmOptU64, VmQuery as VQ, VmRoAction as VR,
};
use super::Restarts;
#[cfg(not(target_arch = "wasm32"))]
use super::sync::{self, PluginAuth};
use crate::App;
use crate::panels::{SessionPane, SessionSideState};
use crate::plugin_host::{
    FlyoutEvent, Overlay, Plugin, PluginHost, aux_windows, bump, contrib, cx, drop_arc_value_off_ui,
    epoch, mark, native, project_request, requests, server_sources, servers, services, stores,
    tasks, ui,
};
use crate::route::Route;

/// Registered in `PluginHostFeature::register`.
#[cfg(not(target_arch = "wasm32"))]
pub static WINDOW_DISPOSE: opencode_kernel::Slot<WindowDisposePhase> = opencode_kernel::Slot::new();

#[derive(Clone, Copy, PartialEq, Eq)]
struct BadgeScopeKey {
    route: (u64, u64), tabs: (u64, u64), default_dir: (u64, u64),
    source: (u64, u64), sessions: (u64, u64), checkout: (u64, u64),
}

/// Unique even ASCII `WakeKey` (`b"askp_rtp"`, LSB `0`) for deferred `askpass` wake retries.
#[cfg(not(target_arch = "wasm32"))]
const ASKPASS_RETRY_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x6173_6b70_5f72_7470);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Default)]
enum AskpassRetryWake {
    #[default]
    Idle,
    Armed { due: rune::time::Instant, due_clock: f64 },
    ArmedRelative,
}

/// Per-window untracked badge-scope, running-VM count, and `askpass` retry-wake state
/// (registered in `PluginHostFeature::register`).
#[derive(Default)]
pub(crate) struct BadgeScopeStamp {
    badge: Cell<Option<BadgeScopeKey>>,
    /// Cached `(plugins_id, plugins_ver, contrib_epoch, running_vm_count)`.
    running_vms: Cell<(u64, u64, u64, u32)>,
    /// Per-window armed state for [`ASKPASS_RETRY_WAKE_KEY`].
    #[cfg(not(target_arch = "wasm32"))]
    askpass_retry_wake: Cell<AskpassRetryWake>,
}

pub(crate) static BADGE_SCOPE_STAMP: opencode_kernel::Slot<BadgeScopeStamp> = opencode_kernel::Slot::new();

#[inline] fn plugins_untracked(app: &App) -> &PluginHost { &**Tracked::untracked(&app.plugins) }
#[inline] fn cell_tv<T>(cell: &Tracked<T>) -> (u64, u64) { (Tracked::id(cell), Tracked::version(cell)) }
fn to_poll_snap(s: PollSnap) -> poll_state::PollSnap {
    poll_state::PollSnap { now: s.now, watched_stamp: s.watched_stamp, transcript_stamp: s.transcript_stamp, entry_epoch: s.entry_epoch, entry_store_gen: s.entry_store_gen, entry_wake_seq: s.entry_wake_seq }
}

macro_rules! map_poll_vms {
    ($dst:ident, $a:expr) => {
        $dst {
            now: $a.now, fresh: $a.fresh, transcript_fresh: $a.transcript_fresh, pre_loop_dirty: $a.pre_loop_dirty,
            entry_wake_seq: $a.entry_wake_seq, entry_store_gen: $a.entry_store_gen, loop_entry_epoch: $a.loop_entry_epoch,
            #[cfg(not(target_arch = "wasm32"))] proc_limit: $a.proc_limit,
            events: $a.events, video_changes: $a.video_changes, audio_levels: $a.audio_levels, embed_messages: $a.embed_messages,
        }
    };
}
pub(super) fn into_poll_vms_input(a: PollVmsArgs) -> PollVmsInput { map_poll_vms!(PollVmsInput, a) }

fn plugin_summary(p: &Plugin) -> PluginSummary {
    let life = match &p.life {
        Life::Discovered => PluginLifeKind::Discovered, Life::Refused(_) => PluginLifeKind::Refused,
        Life::AwaitingTrust => PluginLifeKind::AwaitingTrust, Life::Disabled => PluginLifeKind::Disabled,
        Life::Dormant => PluginLifeKind::Dormant, Life::Loading => PluginLifeKind::Loading,
        Life::Running(_) => PluginLifeKind::Running, Life::Reloading(_) => PluginLifeKind::Reloading,
        Life::Errored { script, .. } => PluginLifeKind::Errored { has_script: script.is_some() },
    };
    PluginSummary {
        tier: p.tier, life, trust_allows: p.trust.allows(), trust_granting: matches!(p.trust, Trust::Granting { .. }),
        has_app_manifest: p.manifest.app.is_some(), has_stores: !p.manifest.stores.is_empty(), has_origin_dir: p.origin.dir().is_some() && p.half.server.is_none(),
    }
}

#[inline]
pub(in crate::plugin_host::runtime) fn metrics_flag_enabled() -> bool {
    static HAS_FLAG: OnceLock<bool> = OnceLock::new();
    *HAS_FLAG.get_or_init(|| crate::arg("--plugin-metrics-from").is_some())
}

/// O(1) cached count of running window-half plugin VMs for this window.
#[inline]
pub(super) fn running_vm_count(app: &App) -> u32 {
    let (id, ver, cep) = (Tracked::id(&app.plugins), Tracked::version(&app.plugins), contrib::epoch());
    let count_live = || plugins_untracked(app).list.iter().filter(|p| p.half.adopted_vm.get().is_some() || p.script().and_then(LiveVm::vm_id).is_some()).count() as u32;
    if let Some(slot) = app.kernel.slots.try_untracked(&BADGE_SCOPE_STAMP) {
        let (cid, cver, ccep, count) = slot.running_vms.get();
        if cid == id && cver == ver && ccep == cep { return count; }
        let count = count_live();
        slot.running_vms.set((id, ver, cep, count));
        return count;
    }
    count_live()
}

/// Whether the debug bar is up at launch: `true` only when `plugin.debug`'s saved `bar` value is
/// loaded and sets `visible: true`. Its default is hidden (`plugins/debug/init.js`), so returning
/// `false` while `Lookup::Pending` avoids falsely waking the `debug` VM between stage B dropping
/// the boot packet and `stores::load` hydrating `plugin.debug` (which wakes `debug` in
/// `boot::start_later` if `visible: true` was saved).
pub(in crate::plugin_host::runtime) fn debug_bar_shown() -> bool {
    // Matches `opencode_storage::plugin_namespace("debug")` without allocating.
    const DEBUG_NS: &str = "plugin.debug";
    #[cfg(not(target_arch = "wasm32"))]
    static ENV_MEMORY_LOG: OnceLock<bool> = OnceLock::new();
    #[derive(serde::Deserialize)]
    struct BarVisible {
        #[serde(default)]
        visible: bool,
    }
    if services::diag::memory_log_active() { return true; }
    #[cfg(not(target_arch = "wasm32"))]
    if *ENV_MEMORY_LOG.get_or_init(|| {
        std::env::var_os("OPENCODE_DESKTOP_MEMORY_LOG").is_some_and(|v| !v.is_empty())
    }) {
        return true;
    }
    let value = match crate::storage::plugin_value(DEBUG_NS, "bar") {
        Lookup::Pending => crate::storage::boot_packet().map_or(Lookup::Pending, |b| b.plugin_value(DEBUG_NS, "bar")),
        ready => ready,
    };
    match value {
        Lookup::Pending => false,
        Lookup::Ready(v) => v.is_some_and(|v| {
            v.trim_ascii_start().starts_with('{')
                && serde_json::from_str::<BarVisible>(&v).is_ok_and(|bar| bar.visible)
        }),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn sync_askpass_retry_wake(app: &App, due: Option<rune::time::Instant>, tx: &mut Tx) {
    let cell = app.kernel.slots.try_untracked(&BADGE_SCOPE_STAMP).map(|s| &s.askpass_retry_wake);
    let Some(due) = due else {
        match cell {
            Some(c) if matches!(c.get(), AskpassRetryWake::Idle) => {}
            Some(c) => {
                c.set(AskpassRetryWake::Idle);
                tx.cancel_wake(ASKPASS_RETRY_WAKE_KEY);
            }
            None => tx.cancel_wake(ASKPASS_RETRY_WAKE_KEY),
        }
        return;
    };
    let now = rune::time::Instant::now();
    let clock = tx.clock();
    let delay = due.saturating_duration_since(now);
    let due_clock = clock + delay.as_secs_f64();
    let finite = clock.is_finite() && due_clock.is_finite();
    if let Some(c) = cell
        && finite
        && due > now
        && let AskpassRetryWake::Armed { due: prev_due, due_clock: prev_clock } = c.get()
        && prev_due == due
        && prev_clock > clock
    {
        return;
    }
    if finite {
        if let Some(c) = cell {
            c.set(AskpassRetryWake::Armed { due, due_clock });
        }
        tx.wake_at_key(ASKPASS_RETRY_WAKE_KEY, due_clock);
    } else {
        if let Some(c) = cell {
            c.set(AskpassRetryWake::ArmedRelative);
        }
        tx.wake_after_key(ASKPASS_RETRY_WAKE_KEY, delay);
    }
}

fn side_pane_open<'a>(app: &'a App, session: &str, tracked: bool) -> (Option<&'a SessionSideState>, bool) {
    let side_state = if tracked { app.kernel.slots.get(&crate::panels::SIDE) } else { app.kernel.slots.untracked(&crate::panels::SIDE) };
    let side = side_state.sessions.get(App::panel_root(app, session));
    let shared = if tracked { app.settings.shared_side_panel } else { Tracked::untracked(&app.settings).shared_side_panel };
    let side_open = if shared { side_state.shared_open.unwrap_or(false) } else { side.is_some_and(|st| st.visibility.open()) };
    (side, side_open)
}

/// Resolves `half`'s slot in `app.plugins` and runs card-reload adoption inside `psychoscript`.
pub(super) fn adopt_card_reload(app: &mut App, half: &Rc<plugin::Half>, tx: Option<&mut Tx>) {
    let Some(i) = app.plugins.list.iter().position(|p| Rc::ptr_eq(&p.half, half)) else {
        if let Some((failed_vm, _)) = half.made.borrow_mut().take() { services::store::withdraw_vm(&half.id, plugin::Kind::Window, failed_vm); }
        return;
    };
    super::reap::adopt_card_reload_at(app, i, tx);
}

fn fire_signal_on(app: &App, half: &plugin::Half, script: &Script, signal: JsVal, push: impl FnOnce(&mut HostCtx<'_>, &mut Vec<Val>)) -> bool {
    let Some(vm_id) = script.vm_id() else { return false };
    let Some(fire) = half.fire.borrow().get(&vm_id).cloned() else { return false };
    poll_state::mark_dirty(app);
    cx::enter(app, || script.spawn_fn_with(&fire, move |ctx| { let mut vals = vec![signal.val(ctx)]; push(ctx, &mut vals); vals }, None).is_ok())
}

fn fire_disposing_script(app: &App, half: &plugin::Half, script: &Script, reason: DisposeReason) {
    let Some(vm_id) = script.vm_id() else { return };
    let Some(signal) = half.signal(vm_id, "ctx.Disposing") else { return };
    let reason_str = reason.as_str();
    let _ = fire_signal_on(app, half, script, signal, |ctx, vals| vals.push(ctx.new_str(reason_str)));
}

/// Resumes native `Life::Loading` startup once `stores::load` and any overlapped precompile settle,
/// waiting up to `precompile`'s bounded `NEXT_WAIT_TIMEOUT` if the worker is still running.
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::plugin_host::runtime) fn on_native_loading_ready(app: &mut App, id: &str, origin_key: &app_half::OriginKey, tx: &mut Tx) {
    let plugins = plugins_untracked(app);
    let Some(i) = plugins.find(id) else { return };
    let p = &plugins.list[i];
    if !matches!(p.life, Life::Loading) || !origin_key.matches(&p.origin) { return; }
    let can_start = !plugins.is_disabled(id)
        && !sync::has_pending_teardown(id)
        && p.trust.allows()
        && (p.manifest.stores.is_empty() || stores::answers_for(&plugins.store_key(id)));
    if can_start {
        match precompile::arm_loading_wait(app, id, origin_key, rune::time::now()) {
            precompile::LoadingWaitAction::StartNow => {}
            precompile::LoadingWaitAction::AlreadyArmed => return,
            precompile::LoadingWaitAction::ArmTimer { token, remaining } => {
                let (deliver, pid, key) = (App::deliverer(app), id.to_owned(), origin_key.clone());
                if rune::task::spawn_after("plugin-precompile-wait", remaining, move || {
                    deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
                        if precompile::take_armed_in_flight(app, &pid, token, &key) {
                            super::start::on_native_store_loaded(app, &pid, tx);
                        }
                    }));
                })
                .is_ok()
                {
                    return;
                }
                let _ = precompile::take_armed_in_flight(app, id, token, origin_key);
            }
        }
    }
    super::start::on_native_store_loaded(app, id, tx);
}

fn spawn_prepare(app: &App, index: usize, on_done: impl FnOnce(String, u64, Option<PathBuf>, Result<Prepared, String>) -> crate::jobs::Apply + Send + 'static) {
    let p = &app.plugins.list[index];
    let (origin_dir, half_instance) = (p.origin.dir().map(Path::to_path_buf), p.half.instance_id);
    let (origin, manifest, id, deliver) = (p.origin.clone(), p.manifest.clone(), p.manifest.id.clone(), App::deliverer(app));
    tasks::run(move || { deliver(on_done(id, half_instance, origin_dir, hot::prepare(&origin, &manifest))); });
}

fn eval_query(app: &App, query: Q<'_>) -> bool {
    match query {
        Q::EngineReady => engine::ready(app).is_some(),
        Q::EngineStale => engine::is_stale(app),
        Q::HasBadgeScopesUntracked => !plugins_untracked(app).dormant.active.badge_scopes.borrow().is_empty(),
        Q::MetricsFlagEnabled => metrics_flag_enabled(),
        #[cfg(not(target_arch = "wasm32"))] Q::BootLaterEmpty => app.plugins.boot.later().is_empty(),
        Q::BootStarted => app.plugins.boot.is_started(),
        #[cfg(not(target_arch = "wasm32"))] Q::MenubarActive => crate::menubar::is_active(),
        Q::Headless => crate::headless(),
        #[cfg(not(target_arch = "wasm32"))] Q::Realtime => crate::realtime(),
        Q::HarnessWrites => crate::harness_writes(),
        #[cfg(not(target_arch = "wasm32"))] Q::WatcherHasReady => app.plugins.watcher.as_ref().is_some_and(hot::Watcher::has_ready),
        Q::HasPendingRequests => !app.plugins.pending_requests.borrow().is_empty(),
        #[cfg(not(target_arch = "wasm32"))] Q::AuxWindowsOpen => aux_windows::has_open(app),
        Q::WakerMissing => app.plugins.waker.is_none(),
        Q::PluginHotFlag => crate::flag("--plugin-hot"),
        Q::PluginsEagerFlag => crate::flag("--plugins-eager"),
        #[cfg(target_os = "macos")] Q::AnyOtherLiveWindow => App::any_other_live_window(app),
        Q::IsDisabled(id) => app.plugins.is_disabled(id),
        Q::StoreAnswersFor(id) => stores::answers_for(&app.plugins.store_key(id)),
        Q::StoreAnswersForAt(i) => stores::answers_for(&app.plugins.store_key(&app.plugins.list[i].manifest.id)),
        Q::StoreHasKey { plugin, ns, key } => stores::text(plugin, ns, key).is_some(),
        Q::AppHalfRuns(id) => app_half::runs(id),
        #[cfg(not(target_arch = "wasm32"))] Q::AppHalfIsPackage(id) => app_half::find(id).is_some_and(|a| a.half.tier == Tier::Package),
        #[cfg(not(target_arch = "wasm32"))] Q::AppHalfExists(id) => app_half::find(id).is_some(),
        #[cfg(not(target_arch = "wasm32"))] Q::WindowAlive(id) => crate::windows::handle(id).is_some(),
        Q::WindowIsSettings => app.window.is_settings(),
        Q::SettingsOpen => App::settings_open(app),
        Q::KeepScreenActive => app.settings.keep_screen_active,
        Q::AnyPaneOpen(session) => !App::narrow(app) && { let (s, open) = side_pane_open(app, session, false); open || s.is_some_and(|st| st.bottom_open) },
        Q::ServerSourceRemembers(id) => server_sources::remembers(id),
        Q::DebugBarShown => debug_bar_shown(),
        Q::HasColdTranscript(session) => app.launch.cold_transcripts.contains_key(session),
        Q::IsActiveServer(server) => crate::servers::runtime::active(app).as_str() == server,
        Q::RecordMatchesActiveSettingsPage { id, record } => dormant_sweep::record_matches_active_settings_page(app, id, record),
        Q::RouteOnNonReadyServerCover { id, record } => dormant_sweep::route_on_non_ready_server_cover(app, id, record),
        Q::LauncherNeeds { id, bundled, record } => crate::plugin_host::bridge::command_flags::launcher_needs_wake(id, bundled, record),
        #[cfg(target_arch = "wasm32")] Q::HasPsbcPackAt(i) => psbc_web::has_pack(&app.plugins.list[i].manifest.id),
        #[cfg(target_arch = "wasm32")] Q::NeedsPsbcPackAt(i) => psbc_web::needs_pack(app, i),
    }
}

impl PluginLifecycleHost for App {
    fn clock(&self) -> f64 { *self.clock }
    fn restarts(&self) -> &Restarts { &self.plugins.restarts }
    fn restarts_mut(&mut self) -> &mut Restarts { &mut self.plugins.restarts }
    fn query(&self, query: Q<'_>) -> bool { eval_query(self, query) }
    fn text(&self, query: HostText) -> Option<&str> {
        match query {
            HostText::OpenDialogPlugin => self.plugins.dialog.as_ref().map(|d| &*d.plugin),
            HostText::TitlebarFocus => self.plugins.titlebar_focus.as_deref(),
            #[cfg(not(target_arch = "wasm32"))] HostText::WindowId => Some(self.window.id.as_str()),
        }
    }
    fn scalar(&self, query: HostU64) -> u64 {
        match query {
            HostU64::Epoch => epoch(), HostU64::StoreGeneration => services::store::generation(),
            HostU64::WakeSeqUntracked => plugins_untracked(self).wake_seq.load(Ordering::Acquire),
            HostU64::ContribEpoch => contrib::epoch(), HostU64::SyncedContribEpoch => self.plugins.synced.get(),
            HostU64::HostWindowClosedSeq => services::app_meta::host_window_closed_seq(),
            HostU64::WorkspaceRemovedSeq => services::app_meta::workspace_removed_seq(),
            HostU64::PluginCount => self.plugins.list.len() as u64,
        }
    }
    fn run(&mut self, action: A<'_>) {
        match action {
            A::ClearModelBadges { id, keep_vm } => self.plugins.clear_model_badges(id, keep_vm),
            A::ClearModelBadgesAt(index) => { let h: &mut PluginHost = &mut self.plugins; let id = h.list[index].manifest.id.clone(); h.clear_model_badges(&id, None); }
            #[cfg(target_arch = "wasm32")] A::CancelPsbcLoading { index, start_failed } => {
                let id = self.plugins.list[index].manifest.id.clone();
                psbc_web::cancel_loading(self, &id, if start_failed { "plugin failed to load" } else { "plugin stopped loading" });
            }
            A::MarkLifecycleDirty => { contrib::bump(); bump(); poll_state::mark_dirty(self); }
            A::RefreshComposerTextObservers => services::composer_state::refresh_composer_text_observers(self),
            #[cfg(target_os = "macos")] A::EnsureMenubarHalves => app_half::ensure_menubar_halves(self),
            #[cfg(not(target_arch = "wasm32"))] A::DisposeWindowVm { index, reason } => if let Some(eng) = engine::ready(self) { (eng.dispose_window_vm)(self, index, reason); },
            A::MarkEngineExplicit => engine::mark_explicit(self),
            A::ReloadPluginEngine(i) => if let Some(eng) = engine::ready(self) { (eng.reload_plugin)(self, i, None); },
            A::PruneMismatchedBadges => dormant::prune_mismatched_badges(self),
            A::PollServerActions(tx) => servers::poll_actions(self, tx),
            A::SetTitlebarFocus(pill) => self.plugins.titlebar_focus = pill.map(str::to_owned),
            A::DormantSave => dormant::save(self),
            A::PollProjectRequest(tx) => project_request::poll(self, tx),
            A::StepFlyoutAimDue { attempt, tx } => requests::step_flyout(self, None, FlyoutEvent::AimDue { attempt }, tx),
            A::CarryOutRequests { tx, limit } => requests::carry_out_bounded(self, tx, limit),
            A::SyncContrib => { contrib::sync(self); crate::keymap::sync_ignored_overrides(self); }
            A::DormantForget(id) => dormant::forget(self, id),
            A::DormantNoteStarted(i) => dormant::note_started(self, i),
            A::WakeDormantUse(id) => { let _ = dormant::wake(self, id, dormant::Why::Use); }
            A::InsertDisabled(id) => { let k = self.plugins.record_key(id).into_owned(); self.plugins.disabled.insert(k); }
            A::RemoveDisabled(id) => { let k = self.plugins.record_key(id).into_owned(); self.plugins.disabled.remove(&k); }
            A::StepTrust { index, event } => step_trust(self, index, event),
            A::StepTrustLocal { index, event } => step_trust_local(self, index, event),
            A::SetLifeDisabled(i) => self.plugins.list[i].life = Life::Disabled,
            A::SetLifeAwaitingTrust(i) => self.plugins.list[i].life = Life::AwaitingTrust,
            A::CancelRestart(id) => self.plugins.restarts.due.retain(|(k, _)| k != id),
            A::RemovePlugin(i) => { self.plugins.list.remove(i); }
            #[cfg(not(target_arch = "wasm32"))] A::NotifyBrowserPluginChanged(id) => if id == crate::surfaces::browser::PLUGIN { crate::surfaces::browser::rpc::on_browser_plugin_changed(self); },
            A::ClearPrecompiledAt(i) => { let h: &mut PluginHost = &mut self.plugins; h.list[i].precompiled = None; h.dormant.precompile.clear(&h.list[i].manifest.id); }
            A::RequestPackageReloadAt(i) => { let p = &self.plugins.list[i]; let (id, dir) = (p.manifest.id.clone(), p.origin.dir().map(Path::to_path_buf)); sidecar::request_package_reload(self, &id, dir); }
            #[cfg(target_arch = "wasm32")] A::RequestEngineLoad => engine::request_load(self, None),
            #[cfg(target_arch = "wasm32")] A::StartLoadedIfReady(i) => if let Some(eng) = engine::ready(self) { (eng.start_loaded)(self, i); },
            #[cfg(not(target_arch = "wasm32"))] A::EnsureEngineAndStartLoaded { index, tx } => if let Some(eng) = engine::ensure_ready(self, tx) { (eng.start_loaded)(self, index); },
        }
    }
    fn run_bool(&mut self, action: B<'_>) -> bool {
        match action {
            #[cfg(not(target_arch = "wasm32"))] B::MarkWindowDisposed => {
                let slot = self.kernel.slots.get_mut(&WINDOW_DISPOSE);
                if *slot == WindowDisposePhase::Disposed { return false; }
                *slot = WindowDisposePhase::Disposed; true
            }
            B::PollSidecar(tx) => sidecar::poll_window(self, tx),
            B::PollTooltip(tx) => ui::tooltip::poll(self, tx),
            B::PollComposerRoute => services::composer_state::poll_route(self),
            B::ReconcilePillMenu(tx) => ui::slots::reconcile_pill_menu(self, tx),
            B::PollDormant(tx) => dormant::poll(self, tx),
            #[cfg(not(target_arch = "wasm32"))] B::EnsureEngineReadyTx(tx) => engine::ensure_ready(self, Some(tx)).is_some(),
            #[cfg(target_arch = "wasm32")] B::EnsureEngineReady => engine::ensure_ready(self, None).is_some(),
            B::PollEmbeds(tx) => native::embeds::poll(self, tx),
            B::PollTimeline(tx) => services::timeline::poll(self, tx),
            #[cfg(not(target_arch = "wasm32"))] B::PollWatcherEngine => engine::ready(self).is_some_and(|eng| (eng.poll_watcher)(self)),
            #[cfg(not(target_arch = "wasm32"))] B::PollRootWatcher => boot::poll_root_watcher(self),
            #[cfg(not(target_arch = "wasm32"))] B::AuxSyncRenders(tx) => engine::ready(self).is_some_and(|eng| (eng.aux_sync_renders)(self, tx)),
            B::PollActiveSleep(tx) => dormant::poll_active_sleep(self, tx),
            B::StartAppHalfEngine(id) => engine::ensure_ready(self, None).is_some_and(|eng| (eng.start_app_half)(self, id)),
            B::NotifyStartFailed(i) => crate::plugin_host::ui::view::notify_start_failed(self, i),
        }
    }
    fn run_ro(&self, action: R<'_>) {
        match action {
            R::SetPluginsClock(now) => self.plugins.clock.set(now),
            R::SetSyncedContribEpoch(ep) => self.plugins.synced.set(ep),
            R::SetLastPolledWakeSeqUntracked(seq) => if let Some(sl) = self.kernel.slots.try_untracked(&poll_state::PLUGIN_POLL_STATE) { sl.last_polled_wake_seq.set(seq); },
            R::ClearBadgeScopeStamp => if let Some(slot) = self.kernel.slots.try_untracked(&BADGE_SCOPE_STAMP) { slot.badge.set(None); },
            R::MarkMetrics(now) => mark(&self.plugins, now),
            R::MarkPollDirty => poll_state::mark_dirty(self),
            R::TouchPlugins => Tracked::touch(&self.plugins),
            R::BumpEpoch => bump(),
            R::BumpContribEpoch => contrib::bump(),
            R::WakePlugin => if let Some(w) = self.plugins.waker.clone() { w(); },
            R::DropEventValue(val) => drop_arc_value_off_ui(val),
            R::StopAppHalf(id) => app_half::stop(id),
            R::ForgetServerSources(id) => server_sources::forget(id),
            #[cfg(not(target_arch = "wasm32"))] R::OnPackageTeardownCompleted => sidecar::on_package_teardown_completed(),
            #[cfg(not(target_arch = "wasm32"))] R::BumpAndWakeAllWindows => { bump(); crate::windows::wake_all_windows(); }
            R::ClearPrecompile(id) => precompile::clear(self, id),
            #[cfg(not(target_arch = "wasm32"))] R::CommitAppliedPackageVersion { id, target_ver } => sidecar::commit_applied_version(self, id, target_ver),
            #[cfg(not(target_arch = "wasm32"))] R::SettlePendingImageDecodes => {
                let pending = self.plugins.shared.images.borrow().pending_decodes();
                if !pending.is_empty() { services::images::wait_for_decodes(&pending); }
            }
            #[cfg(feature = "alloc-sites")] R::PublishMemoryVms => memory::publish_vms(self),
            R::SaveRecord(id) => save_record(self, id, None),
            R::InvalidateLocalOptions => services::app_meta::invalidate_local_options(),
            R::SetStore { ns, key, json } => { stores::set(ns, key, json.to_owned()); }
        }
    }
    fn run_bool_ro(&self, action: RB<'_>) -> bool {
        match action {
            RB::ReloadBrowserPage => engine::reload_browser_page(),
            RB::BadgeScopeChanged => {
                let scope = BadgeScopeKey { route: cell_tv(&self.route), tabs: cell_tv(&self.tabs), default_dir: cell_tv(&self.default_dir), source: cell_tv(&self.source), sessions: cell_tv(&self.sessions), checkout: (Tracked::id(self.checkout.tracked()), self.checkout.version()) };
                self.kernel.slots.try_untracked(&BADGE_SCOPE_STAMP).is_none_or(|slot| slot.badge.replace(Some(scope)) != Some(scope))
            }
            RB::TakeAsked => self.plugins.asked.replace(false),
            RB::DormantReadyOrSyncIdle(tx) => {
                let state = dormant::readiness(self, tx.input_waiting());
                if matches!(state, dormant::DormantReadiness::ReadyNow) { true } else { let _ = dormant::sync_idle_wake(self, state, tx); false }
            }
            RB::PollAppHalf { now, tx } => engine::ready(self).is_some_and(|eng| (eng.poll_app_half)(self, now, tx)),
        }
    }
    fn find_plugin_by(&self, query: FindPlugin<'_>) -> Option<usize> {
        let list = &self.plugins.list;
        match query {
            FindPlugin::Id(id) => self.plugins.find(id),
            FindPlugin::Package(id) => list.iter().position(|p| p.manifest.id == id && p.tier == Tier::Package),
            #[cfg(not(target_arch = "wasm32"))] FindPlugin::Dir { id, dir } => list.iter().position(|p| p.manifest.id == id && !matches!(p.life, Life::Refused(_)) && p.origin.dir() == Some(dir)),
            FindPlugin::Instance { id, half_instance, origin_dir } => list.iter().position(|p| p.manifest.id == id && p.half.instance_id == half_instance && !matches!(p.life, Life::Refused(_)) && p.origin.dir() == origin_dir),
            #[cfg(not(target_arch = "wasm32"))] FindPlugin::PackageInstance { id, half_instance, origin_dir } => list.iter().position(|p| p.manifest.id == id && p.tier == Tier::Package && p.half.instance_id == half_instance && p.running() && p.trust.allows() && p.origin.dir() == origin_dir),
        }
    }
    fn plugin_id(&self, index: usize) -> &str { &self.plugins.list[index].manifest.id }
    #[cfg(not(target_arch = "wasm32"))] fn plugin_server(&self, id: &str) -> Option<String> { self.plugins.find(id).and_then(|i| self.plugins.list[i].half.server.as_deref()).map(str::to_owned) }
    fn plugin_summary(&self, index: usize) -> Option<PluginSummary> { self.plugins.list.get(index).map(plugin_summary) }
    fn step_life(&mut self, index: usize, event: LifeEvent) -> StepLifeResult {
        #[cfg(target_arch = "wasm32")] let was_loading = matches!(self.plugins.list[index].life, Life::Loading);
        let (life, effects) = std::mem::replace(&mut self.plugins.list[index].life, Life::Discovered).step(event);
        #[cfg(target_arch = "wasm32")] let cancel_loading = was_loading && !matches!(life, Life::Loading | Life::Running(_));
        self.plugins.list[index].life = life;
        StepLifeResult { effects, #[cfg(target_arch = "wasm32")] cancel_loading }
    }
    fn stop_vm_engine(&mut self, index: usize, script: Box<dyn LiveVm>, sleeping: bool) { if let Some(eng) = engine::ready(self) { (eng.stop_vm)(self, index, script, sleeping); } }
    fn fire_named_engine(&self, index: usize, name: &str, payload: Data) -> bool { engine::ready(self).is_some_and(|eng| (eng.fire_named)(self, index, name, payload)) }
    fn active_span_recorder(&self) -> SpanRecorder {
        SpanRecorder::new(crate::shell::perf::active_span_handle(self).map(|handle| {
            let runner: SpanRunner = Rc::new(move |span, label, f: &mut dyn FnMut()| {
                let id = match span { PerfSpan::Events => crate::shell::perf::spans::POLL_PLUGINS_EVENTS, PerfSpan::Vm => crate::shell::perf::spans::POLL_PLUGINS_VM, PerfSpan::MediaReq => crate::shell::perf::spans::POLL_PLUGINS_MEDIA_REQ };
                crate::shell::perf::spans::record_opt(Some(&handle), id, label, f);
            });
            runner
        }))
    }
    fn check_zero_vm_quiescent(&self, now: f64, tx: &Tx) -> bool { poll_state::check_zero_vm_quiescent(self, now, tx) }
    fn check_quiescent(&self, snap: PollSnap, tx: &mut Tx) -> bool { poll_state::check_quiescent(self, to_poll_snap(snap), tx) }
    fn settle_poll(&self, snap: PollSnap, changed: bool, asked: bool, dormant_serviced: bool, tx: &mut Tx) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(due) = services::askpass::next_retry_deadline()
            && due <= rune::time::Instant::now()
        {
            services::askpass::retry_pending_wakes();
        }
        poll_state::settle(self, to_poll_snap(snap), changed, asked, dormant_serviced, tx);
        #[cfg(not(target_arch = "wasm32"))]
        sync_askpass_retry_wake(self, services::askpass::next_retry_deadline(), tx);
    }
    fn poll_media_untracked(&self) -> PollMediaBatch {
        let (img_changed, media_changed, audio_levels, video_changes) = poll_state::poll_media(plugins_untracked(self));
        PollMediaBatch { img_changed, media_changed, audio_levels, video_changes }
    }
    fn take_embed_messages(&mut self) -> Vec<EmbedMessage> { native::embeds::take_messages(self) }
    fn flyout_due(&self) -> Option<(u32, f64)> { if let Overlay::Popover { flyout, .. } = &self.plugins.overlay { flyout.due() } else { None } }
    fn drain_events(&self, limit: Option<usize>) -> (Vec<ServerEvent>, bool) {
        let mut q = self.plugins.events.borrow_mut();
        if let Some(max) = limit && q.len() > max { (q.drain(..max).collect(), true) } else { (std::mem::take(&mut *q), false) }
    }
    fn poll_window_vms_engine(&mut self, input: PollVmsInput, tx: &mut Tx) -> bool { engine::ready(self).is_some_and(|eng| (eng.poll_window_vms)(self, map_poll_vms!(PollVmsArgs, input), tx)) }
    fn replace_last_store_gen(&self, gen_id: u64) -> u64 { self.plugins.last_store_gen.replace(gen_id) }
    fn route(&self, mode: ReadMode) -> ActiveRoute<'_> {
        let route = match mode { ReadMode::Tracked => &*self.route, ReadMode::Untracked => Tracked::untracked(&self.route) };
        match route { Route::Home | Route::Automations => ActiveRoute::Other, Route::Draft(_) => ActiveRoute::Draft, Route::Session { server, id } => ActiveRoute::Session { server: server.as_str(), id: id.as_str() } }
    }
    fn visit_asleep_untracked(&self, f: &mut dyn FnMut(&str, &Record)) { for (id, a) in &plugins_untracked(self).dormant.asleep { f(id, &a.record); } }
    fn visit_plugins(&self, f: &mut dyn FnMut(&str, PluginSummary)) { for p in &self.plugins.list { f(&p.manifest.id, plugin_summary(p)); } }
    fn shown_panel_tabs(&self, session: &str) -> Vec<(&str, &str)> {
        if App::narrow(self) { return Vec::new(); }
        let (Some(side), side_open) = side_pane_open(self, session, false) else { return Vec::new(); };
        let tabs = &side.tab_state.tabs;
        tabs.all.iter().filter(|k| match tabs.panes.get(*k).copied().unwrap_or(SessionPane::Side) { SessionPane::Bottom => side.bottom_open, _ => side_open }).filter_map(|k| crate::panels::tabs::split_panel_key(k)).collect()
    }
    fn session_pane_state(&self, session: &str) -> FirstScreenPanes<'_> {
        let narrow = App::narrow(self);
        let (side, side_open) = side_pane_open(self, session, true);
        let has_side_tab = side.is_some_and(|st| st.tab_state.tabs.all.iter().any(|k| st.tab_state.tabs.panes.get(k).copied().unwrap_or(SessionPane::Side) != SessionPane::Bottom));
        let narrow_tab = narrow.then(|| crate::panels::tabs::split_panel_key(App::narrow_view(self))).flatten();
        FirstScreenPanes { narrow, side_open, has_side_tab, narrow_tab }
    }
    fn store_text(&self, plugin: &str, ns: &str, key: &str) -> Option<Arc<str>> { stores::text(plugin, ns, key) }
    fn builtin_ids(&self) -> Vec<&'static str> { sources::builtin_ids().collect() }
    fn source_contributions(&self, id: &str) -> &'static [&'static str] { sources::contributions(id) }
    fn source_code_languages(&self, id: &str) -> Option<&'static [&'static str]> { sources::code_languages(id) }
    fn kept_dormant_record(&self, id: &str, origin: &Origin, tier: Tier) -> Option<&Record> {
        let hash = sources::files_hash(id, origin, tier)?;
        self.plugins.dormant.kept(id, &hash)
    }
    fn record_code_block_languages<'a>(&self, record: &'a Record) -> Option<Vec<&'a str>> { dormant::code_block_languages(record) }
    fn transcript_messages_untracked(&self, session: &str) -> Option<&[Message]> { Tracked::untracked(&self.transcripts).get(session).map(|t| t.messages.as_slice()) }
    fn boot_preview_bytes(&self, server: &str, session: &str) -> Option<Vec<u8>> { crate::storage::boot_preview(server, session).map(|(_, b)| b) }
    fn take_boot_later(&mut self) -> Vec<Found> { self.plugins.boot.take_later() }
    fn push_boot_later(&mut self, found: Found) { self.plugins.boot.push_later(found); }
    fn adopt_one_dormant(&mut self, found: Found, record: Record) { boot::adopt_one(self, found, Some(record), None); }
    #[cfg(not(target_arch = "wasm32"))] fn window_peer(&self) -> Option<WindowPeer> { let h = App::app_handle(self)?; Some(WindowPeer::new(move |f| { h.update_if(move |o, tx| f(o, tx)); })) }
    #[cfg(not(target_arch = "wasm32"))] fn stop_plugin_sync(&mut self, id: &str, auth: &PluginAuth) -> bool { sync::apply_stop_in_app(self, id, auth) }
    #[cfg(not(target_arch = "wasm32"))] fn apply_settled_sync(&mut self, id: &str, auth: &PluginAuth) -> bool { sync::apply_settled_in_app(self, id, auth) }
    #[cfg(not(target_arch = "wasm32"))] fn load_store_native_async(&self, id: String) {
        let plugins = plugins_untracked(self);
        let origin_key = plugins.find(&id).map(|i| app_half::OriginKey::from_origin(&plugins.list[i].origin));
        if origin_key.is_some() { precompile::start_for_loading(self, &id, rune::time::now()); }
        let store_key = plugins.store_key(&id).into_owned();
        stores::load(self, vec![store_key], false, move |app, tx| match origin_key {
            Some(key) => on_native_loading_ready(app, &id, &key, tx),
            None => super::start::on_native_store_loaded(app, &id, tx),
        });
    }
    #[cfg(not(target_arch = "wasm32"))] fn spawn_package_same_digest_reload(&self, index: usize, expected_hash: String, target_ver: u64) {
        spawn_prepare(self, index, move |id, half_instance, origin_dir, prepared| {
            let target = PackageReloadTarget { id, half_instance, origin_dir, expected_hash, target_ver };
            Box::new(move |app, tx| super::finish_package_same_digest_reload(app, target, prepared, tx))
        });
    }
    #[cfg(target_arch = "wasm32")] fn begin_psbc_load(&mut self, id: &str) -> u64 { psbc_web::begin_load(self, id) }
    #[cfg(target_arch = "wasm32")] fn load_store_wasm_async(&self, id: String, activation_gen: u64) {
        let store_key = self.plugins.store_key(&id).into_owned();
        stores::load(self, vec![store_key], false, move |app, tx| psbc_web::on_async_ready(app, &id, activation_gen, None, tx));
    }
    #[cfg(target_arch = "wasm32")] fn ensure_psbc_loaded_async(&self, id: String, activation_gen: u64) {
        let (deliver, pid) = (App::deliverer(self), id.clone());
        let _ = psbc_web::ensure_loaded(&id, move |res| { deliver(Box::new(move |app, tx| psbc_web::on_async_ready(app, &pid, activation_gen, res.err(), tx))); });
    }
}

impl PluginLifecycleVmHost for App {
    fn as_lifecycle(&self) -> &dyn PluginLifecycleHost { self }
    fn as_lifecycle_mut(&mut self) -> &mut dyn PluginLifecycleHost { self }
    fn vm_query(&self, query: VQ<'_>) -> bool {
        match query {
            VQ::HasAnyCatchUp => !self.plugins.dormant.catch_up.is_empty(),
            VQ::HasCatchUp(i) => self.plugins.dormant.catch_up.contains_key(&*self.plugins.list[i].half.id),
            VQ::HasSignals(i) => !self.plugins.list[i].half.signals.borrow().is_empty(),
            VQ::HasSignalForVm(i, vm_id) => self.plugins.list[i].half.signals.borrow().contains_key(&vm_id),
            VQ::WatchesTranscript(i) => self.plugins.list[i].half.watches_transcript(),
            VQ::HasPendingIo(i) => {
                let h = &self.plugins.list[i].half;
                #[cfg(not(target_arch = "wasm32"))] if h.procs.has_pending() { return true; }
                h.watchers.has_pending() || h.sockets.has_pending()
            }
            VQ::HasEventListeners(i) => !self.plugins.list[i].half.events.borrow().is_empty(),
            VQ::WakeBumped(seq) => self.kernel.slots.try_untracked(&poll_state::PLUGIN_POLL_STATE).is_none_or(|sl| sl.last_polled_wake_seq.get() != seq || self.plugins.wake_seq.load(Ordering::Acquire) != seq),
            VQ::HalfHasDialog(i, did) => self.plugins.list[i].half.contribs.borrow().dialogs.iter().any(|c| c.spec.id == did),
            VQ::HalfHasComposerPill(i, pid) => self.plugins.list[i].half.contribs.borrow().composer_pills.iter().any(|c| c.spec.id == pid),
            VQ::CanStartAppHalf(i) => { let p = &self.plugins.list[i]; p.life.listed() && opencode_plugin_runtime::boot::runs_here(&p.manifest, services::app::channel()) }
        }
    }
    fn vm_opt_u64(&self, query: VmOptU64) -> Option<u64> {
        match query {
            VmOptU64::ScriptVmId(i) => self.plugins.list.get(i).and_then(Plugin::script).and_then(LiveVm::vm_id),
            VmOptU64::PeekMadeVm(i) => self.plugins.list[i].half.made.borrow().as_ref().map(|(v, _)| *v),
            VmOptU64::TakeMadeVm(i) => self.plugins.list[i].half.made.borrow_mut().take().map(|(v, _)| v),
            VmOptU64::LastVmVersion(vm_id) => self.kernel.slots.try_untracked(&poll_state::PLUGIN_POLL_STATE).and_then(|sl| sl.last_vm_version(vm_id)),
        }
    }
    fn vm_run(&mut self, action: VA<'_>) {
        match action {
            VA::ReapPluginSurfaces { index, id, keep_vm } => {
                let half = self.plugins.list[index].half.clone();
                services::reap(&half, keep_vm);
                services::notifications::reap_window(self, id, keep_vm);
                services::browser_contract::revoke_half(&half.token, keep_vm);
                native::embeds::reap_plugin(self, id, keep_vm);
                aux_windows::reap_plugin(self, id, keep_vm);
                services::composer_state::reap_plugin(self, id, keep_vm);
                native::custom_diff::reap_plugin(self, id, keep_vm);
                services::session::owners::reap_plugin(self, id, keep_vm);
                services::mentions::clear_plugin(self, id);
                native::tree::reap_plugin(self, id, keep_vm);
                if keep_vm.is_none() { native::sidebar::reap_plugin(self, id); }
            }
            VA::ClearTransientUi { index, only_prompts, tx } => {
                let id = self.plugins.list[index].half.id.clone();
                ui::tooltip::clear_plugin(self, &id);
                if let Some(eng) = engine::ready(self) {
                    (eng.dnd_clear_plugin)(self, &id);
                    (eng.frame_layout_clear_plugin)(self, &id);
                    (eng.split_pane_clear_plugin)(self, &id);
                }
                cx::cancel_plugin_requests(self, &id, only_prompts);
                ui::prompt_dialog::cancel_plugin(self, &id, tx);
            }
            VA::ClosePluginDialog => { self.plugins.dialog = None; opencode_kernel::AppOverlays::on_overlay_closed(self, "plugin.dialog"); }
            VA::CloseOverlay => self.plugins.overlay = Overlay::Closed,
            VA::CloseOverlayFor(id) => self.plugins.overlay.close_for(id),
            VA::ClearTitlebarPill(id) => ui::titlebar_pill::clear_plugin(self, id),
            VA::ClearPluginScroll(id) => { services::ui::clear_plugin_scroll(self, id); if id == ui::panel_scroll::PLUGIN_ID { ui::panel_scroll::forget_media_scroll(self); } }
            VA::ReapShaders { id, keep_vm } => services::shaders::reap_plugin(self, id, keep_vm),
            VA::ReapShadersAndSessionOwners { id, keep_vm } => { services::shaders::reap_plugin(self, id, keep_vm); services::session::owners::reap_plugin(self, id, keep_vm); }
        }
    }
    fn vm_run_ro(&self, action: VR<'_>) {
        match action {
            VR::ReapMediaVm { id, keep_vm } => {
                let s = &self.plugins.shared;
                s.images.borrow_mut().reap_vm(id, keep_vm); s.videos.borrow_mut().reap_vm(id, keep_vm); s.audio.borrow_mut().reap_vm(id, keep_vm);
                if id == ui::panel_scroll::PLUGIN_ID { ui::panel_scroll::forget_media_scroll(self); }
            }
            VR::ForgetMedia(id) => { let s = &self.plugins.shared; s.images.borrow_mut().forget(id); s.videos.borrow_mut().forget(id); s.audio.borrow_mut().forget(id); }
            VR::WithdrawWindowStoreOwner { id, keep_vm } => services::store::withdraw_owner(id, plugin::Kind::Window, services::store::window_scope(self), keep_vm),
            VR::WithdrawWindowStoreVm { id, vm: vm_id } => services::store::withdraw_vm(id, plugin::Kind::Window, vm_id),
            VR::UnregisterPluginTheme(id) => {
                opencode_ui::themes::unregister_plugin(id);
                contrib::invalidate_themes();
                if self.settings.theme.strip_prefix(id).is_some_and(|r| r.starts_with(':')) { opencode_ui::themes::set_active(opencode_ui::themes::DEFAULT); }
            }
            #[cfg(not(target_arch = "wasm32"))] VR::ReapServices(i) => services::reap(&self.plugins.list[i].half, None),
            #[cfg(not(target_arch = "wasm32"))] VR::RevokeBrowserContract(i) => services::browser_contract::revoke_half(&self.plugins.list[i].half.token, None),
            #[cfg(not(target_arch = "wasm32"))] VR::ClearStoppedVm(i) => self.plugins.list[i].half.clear_stopped_vm(),
            #[cfg(all(feature = "office", not(target_arch = "wasm32")))] VR::ReapOffice { index, keep_vm } => services::office::reap(&self.plugins.list[index].half, keep_vm),
            #[cfg(not(target_arch = "wasm32"))] VR::PrewarmScript(i) => if let Some(s) = self.plugins.list[i].script().and_then(engine::as_script) { cx::enter(self, || s.prewarm()); },
            VR::SetBroadcastWatermarks { index, closed_seq, removed_seq } => { let h = &self.plugins.list[index].half; h.host_window_closed_seq.set(closed_seq); h.workspace_removed_seq.set(removed_seq); }
            VR::SetVmVersionUntracked { vm: vm_id, version } => if let Some(sl) = self.kernel.slots.try_untracked(&poll_state::PLUGIN_POLL_STATE) { sl.set_vm_version(vm_id, version); },
            VR::FinishPollVmsSlot { entry_wake_seq } => if let Some(sl) = self.kernel.slots.try_untracked(&poll_state::PLUGIN_POLL_STATE) {
                sl.last_polled_wake_seq.set(entry_wake_seq);
                sl.retain_vms(|vm_id| self.plugins.list.iter().any(|p| p.script().and_then(LiveVm::vm_id) == Some(vm_id)));
            },
        }
    }
    fn half_id(&self, index: usize) -> &str { &self.plugins.list[index].half.id }
    fn plugin_id_and_dir_files(&self, index: usize) -> (String, Option<DirFiles>) {
        let p = &self.plugins.list[index];
        let files = match &p.origin { Origin::Dir { files, .. } => Some(files.clone()), Origin::Embedded { .. } => None };
        (p.manifest.id.clone(), files)
    }
    fn adopt_dir_snapshot(&mut self, index: usize, files: DirFiles, manifest: Option<Manifest>) -> Result<(), String> { self.plugins.list[index].adopt_dir_snapshot(files, manifest) }
    fn prepare_reload_sync(&self, index: usize) -> Result<Prepared, String> {
        let p = &self.plugins.list[index];
        #[cfg(target_arch = "wasm32")] if psbc_web::has_pack(&p.manifest.id) { return psbc_web::prepare_reload(&p.origin, &p.manifest); }
        hot::prepare(&p.origin, &p.manifest)
    }
    fn spawn_dir_reload(&self, index: usize) {
        spawn_prepare(self, index, |id, half_instance, origin_dir, prepared| Box::new(move |app, tx| super::finish_dir_reload(app, &id, half_instance, origin_dir.as_deref(), prepared, tx)));
    }
    fn install_reload_assets(&self, index: usize, catalogs: Catalogs, files: &[(String, String)]) {
        let p = &self.plugins.list[index]; *p.half.catalogs.borrow_mut() = catalogs; sources::intern_icons(&p.manifest.id, files);
    }
    fn reload_plugin_script(&self, index: usize, sources: Sources, compiled: Compiled, compile: Duration) -> Option<ScriptReloadOutcome> {
        let p = &self.plugins.list[index];
        let script = p.script().and_then(engine::as_script)?;
        let prev_vm = p.half.adopted_vm.get();
        let result = cx::enter(self, || script.reload_compiled(sources, compiled, compile)).map_err(|e| e.message);
        Some(ScriptReloadOutcome { prev_vm, vm: script.vm_id(), result })
    }
    fn adopt_half(&self, index: usize, vm_id: Option<u64>) -> bool { self.plugins.list[index].half.adopt(vm_id) }
    fn dispose_script(&self, index: usize, script: &dyn LiveVm, reason: DisposeReason) -> Option<u64> {
        let half = self.plugins.list[index].half.clone();
        let vm_id = script.vm_id().or_else(|| half.adopted_vm.get());
        if let Some(raw) = engine::as_script(script) { fire_disposing_script(self, &half, raw, reason); raw.close_completions(); }
        half.clear_stopped_vm(); vm_id
    }
    fn open_dialog_key(&self) -> Option<(&str, &str)> { self.plugins.dialog.as_ref().map(|d| (&*d.plugin, d.id.as_str())) }
    fn open_pill_menu_key_untracked(&self) -> Option<(&str, &str)> { if let Overlay::PillMenu { plugin, id, .. } = &plugins_untracked(self).overlay { Some((&**plugin, id.as_str())) } else { None } }
    fn half_signal(&self, index: usize, vm_id: u64, name: &str) -> Option<JsVal> { self.plugins.list[index].half.signal(vm_id, name) }
    fn spawn_plugin_signal(&self, index: usize, signal: JsVal, push: &mut dyn FnMut(&mut HostCtx<'_>, &mut Vec<Val>)) -> bool {
        let p = &self.plugins.list[index];
        p.script().and_then(engine::as_script).is_some_and(|s| fire_signal_on(self, &p.half, s, signal, push))
    }
    fn visit_half_event_listeners(&self, index: usize, f: &mut dyn FnMut(u64, &str, Option<&str>, &JsVal) -> bool) -> bool {
        self.plugins.list[index].half.events.borrow().iter().any(|(lvm, prefix, srv, sig)| f(*lvm, prefix, srv.as_deref(), sig))
    }
    fn drain_watchers(&self, index: usize, vm_id: u64) -> (Vec<(JsVal, Data)>, bool) { services::workspace::drain(&self.plugins.list[index].half, vm_id) }
    fn drain_websockets(&self, index: usize, vm_id: u64) -> (Vec<(JsVal, WsPayload)>, bool) { services::websocket::drain(&self.plugins.list[index].half, vm_id) }
    fn take_catch_up(&mut self, id: &str) -> Vec<ServerEvent> { self.plugins.dormant.catch_up.remove(id).unwrap_or_default() }
    fn fire_watched(&self, index: usize, vm_id: u64) -> bool { services::fire_watched(self, index, vm_id) }
    fn active_server_id(&self) -> String { services::session::server_id(crate::servers::runtime::active(self)) }
    fn plugin_span_label(&self, index: usize) -> &'static str { let p = &self.plugins.list[index]; crate::shell::perf::spans::bundled_plugin_label(p.tier, &p.manifest.id) }
    fn half_poll_watermarks(&self, index: usize) -> (u64, u64, u64) { let h = &self.plugins.list[index].half; (h.host_window_closed_seq.get(), h.workspace_removed_seq.get(), h.epoch.get()) }
    fn plugin_script_poll_meta(&self, index: usize) -> Option<(u64, Option<f64>)> { let s = self.plugins.list[index].script().and_then(engine::as_script)?; Some((s.version(), s.next_deadline())) }
    fn poll_plugin_script(&self, index: usize, now: f64, tx: &mut Tx) -> (bool, u64) {
        let Some(s) = self.plugins.list[index].script().and_then(engine::as_script) else { return (false, 0); };
        (cx::enter(self, || s.poll(now, tx)), s.version())
    }
    fn half_post_poll(&self, index: usize) -> (u64, bool) { let h = &self.plugins.list[index].half; (h.epoch.get(), h.owns_redraw) }
    fn plugin_app_entry(&self, index: usize) -> Option<String> { self.plugins.list[index].manifest.app.clone() }
    fn clone_start_inputs(&mut self, index: usize, take_precompiled: bool) -> StartInputs {
        let precompiled = if take_precompiled { self.plugins.list[index].precompiled.take().and_then(|c| engine::clone_compiled(&c)) } else { self.plugins.list[index].precompiled.as_ref().and_then(engine::clone_compiled) };
        let p = &self.plugins.list[index];
        StartInputs { manifest: p.manifest.clone(), origin: p.origin.clone(), tier: p.tier, precompiled, options: p.half.options.borrow().clone(), provenance: p.half.provenance.borrow().clone(), server: p.half.server.clone() }
    }
    fn resolve_app_half(&self, id: &str, origin: &Origin, precompiled: Option<Compiled>, entry: &str) -> ResolvedStart { precompile::resolve_app_half(self, id, origin, precompiled, entry) }
    fn origin_scripts(&self, id: &str, origin: &Origin, folder: &str, entry: &str) -> Sources { precompile::origin_scripts(id, origin, folder, entry) }
    fn take_precompiled_for_start(&self, id: &str, origin: &Origin, precompiled: Option<Compiled>, folder: &str, entry: &str) -> ResolvedStart { precompile::take_for_start(self, id, origin, precompiled, folder, entry) }
    fn set_half_catalogs_and_intern_icons(&self, index: usize, catalogs: Catalogs, origin: &Origin) { let p = &self.plugins.list[index]; *p.half.catalogs.borrow_mut() = catalogs; sources::intern_origin_icons(&p.manifest.id, origin); }
    fn app_half_compiled_for(&self, id: &str, origin: &Origin) -> Option<Compiled> { app_half::compiled_for(id, origin) }
    fn app_half_upgrade_compiled(&self, id: &str, origin: &Origin, compiled: &Compiled) -> bool { app_half::upgrade_compiled(id, origin, compiled) }
    fn ensure_app_half(&self, r: AppHalfEnsure<'_>) { app_half::ensure(self, r.tier, r.manifest, r.catalogs, r.origin, r.sources, r.compiled, r.options, r.provenance, r.server); }
    fn spawn_plugin_script(&self, index: usize, id: &str, sources: Sources, compiled: Option<Compiled>) -> SpawnedScript {
        let options = vm::options(self.plugins.list[index].half.clone());
        let script = cx::enter(self, || match compiled { Some(c) => Script::with_compiled(id, sources, c, options), None => Script::with_options(id, sources, options) });
        if let Some(w) = self.plugins.waker.clone() { script.set_waker(w); }
        let half = self.plugins.list[index].half.clone();
        let (vm_id, err) = (script.vm_id(), script.error());
        let timed_out = err.as_ref().is_some_and(|e| e.kind == ErrorKind::Timeout);
        let adopted = half.adopt(vm_id);
        SpawnedScript { vm: vm_id, err_message: err.map(|e| e.message), timed_out, adopted, boxed: engine::box_script(script) }
    }
    #[cfg(not(target_arch = "wasm32"))] fn dispose_window_script(&self, index: usize, reason: DisposeReason) -> Option<u64> {
        let half = self.plugins.list[index].half.clone();
        let vm_id = self.plugins.list[index].script().and_then(LiveVm::vm_id).or_else(|| half.adopted_vm.get());
        if let Some(s) = self.plugins.list[index].script().and_then(engine::as_script) { fire_disposing_script(self, &half, s, reason); s.close_completions(); }
        vm_id
    }
    #[cfg(not(target_arch = "wasm32"))] fn request_package_reload(&mut self, id: &str, dir: Option<PathBuf>) { sidecar::request_package_reload(self, id, dir); }
    #[cfg(not(target_arch = "wasm32"))] fn take_watcher_events(&self) -> Vec<WatcherEvent> { self.plugins.watcher.as_ref().map(hot::Watcher::take).unwrap_or_default() }
    #[cfg(not(target_arch = "wasm32"))] fn step_hot(&mut self, index: usize, event: HotEvent) -> Vec<HotEffect> {
        let (hot, effects) = std::mem::replace(&mut self.plugins.list[index].hot, Hot::Idle).step(event);
        self.plugins.list[index].hot = hot; effects
    }
    #[cfg(not(target_arch = "wasm32"))] fn drain_procs(&self, index: usize, vm_id: u64, limit: Option<usize>) -> (Vec<(JsVal, Data)>, bool) { services::process::drain_bounded(&self.plugins.list[index].half, vm_id, limit) }
}
