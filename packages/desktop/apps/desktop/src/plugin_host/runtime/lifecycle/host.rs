//! Object-safe host boundaries and pure-data DTOs for plugin runtime lifecycle, hot reload,
//! signal/event dispatch, surface reaping, cross-window sync, and frame-0 first-screen planning.
//!
//! All policy and state transitions operate through [`PluginLifecycleHost`] (main-chunk / frame-0
//! safe, keeping `rune_psychoscript::Script`, `Compiled`, `hot::prepare`, and VM-only helpers out
//! of `main.wasm`'s vtable under `rune_wasm_split`) and its `psychoscript` split-chunk extension
//! [`PluginLifecycleVmHost`], with zero dependency on the host window struct or slot store.

#![forbid(unsafe_code)]

use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use opencode_kit::model::Message;
use opencode_plugin_runtime::audio::CaptureLevel;
use opencode_plugin_runtime::catalogs::Catalogs;
use opencode_plugin_runtime::dormant::Record;
use opencode_plugin_runtime::hot::Prepared;
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::machines::{HotEffect, HotEvent};
use opencode_plugin_runtime::machines::{LifeEffect, LifeEvent, LiveVm, TrustEvent};
use opencode_plugin_runtime::sources::{Found, Origin, Tier};
use opencode_plugin_runtime::websocket::WsPayload;
use opencode_plugin_spec::{DisposeReason, Manifest};
use rune::Tx;
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Compiled, Data, JsVal, Reload, Sources};
use serde_json::Value;

use super::Restarts;
#[cfg(not(target_arch = "wasm32"))]
use super::sync::PluginAuth;

/// Buffered or queued server event tuple: `(server_id, event_type, payload)`.
pub(in crate::plugin_host::runtime) type ServerEvent = (String, String, Arc<Value>);
/// Queued embedded-surface message: `(plugin_id, target_vm, embed_id, payload)`.
pub(in crate::plugin_host::runtime) type EmbedMessage = (Rc<str>, Option<u64>, String, Data);
/// Immutable snapshot of a folder plugin's relative-path source files.
pub(in crate::plugin_host::runtime) type DirFiles = Arc<[(String, String)]>;
/// Function pointer invoked inside a sibling window's event-loop transaction during sync.
#[cfg(not(target_arch = "wasm32"))]
pub(super) type ReconcileFn = fn(&mut dyn PluginLifecycleHost, &mut Tx) -> bool;
/// Native hot-reload watcher batch item: `(plugin_id, watched_dir, event)`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) type WatcherEvent = (String, PathBuf, HotEvent);
/// Type-erased profiling callback backing [`SpanRecorder`] when `perf-monitor` is active.
#[cfg(feature = "perf-monitor")]
pub(super) type SpanRunner = Rc<dyn Fn(PerfSpan, Option<&'static str>, &mut dyn FnMut())>;
/// Resolved `(catalogs, sources, compiled)` tuple returned when preparing a half to start.
pub(super) type ResolvedStart = (Catalogs, Sources, Option<Compiled>);

/// Opaque cross-window handle used by `sync` to reconcile sibling windows without naming `App`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(in crate::plugin_host::runtime) struct WindowPeer(Rc<dyn Fn(ReconcileFn)>);

#[cfg(not(target_arch = "wasm32"))]
impl WindowPeer {
    pub(super) fn new(f: impl Fn(ReconcileFn) + 'static) -> Self { Self(Rc::new(f)) }
    pub(super) fn update_if(&self, f: ReconcileFn) { (self.0)(f); }
}

/// Whether a host state read subscribes reactive tracking or bypasses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::plugin_host::runtime) enum ReadMode { Tracked, Untracked }

/// Host sub-span bucket recorded while polling plugins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::plugin_host::runtime) enum PerfSpan { Events, Vm, MediaReq }

/// Owned, zero-cost span recorder handle (`None` when profiling is inactive or disabled).
#[derive(Clone, Default)]
pub(in crate::plugin_host::runtime) struct SpanRecorder(
    #[cfg(feature = "perf-monitor")] Option<SpanRunner>,
);

impl SpanRecorder {
    #[cfg(feature = "perf-monitor")]
    pub(super) fn new(runner: Option<SpanRunner>) -> Self { Self(runner) }

    #[inline]
    pub(super) fn is_active(&self) -> bool {
        #[cfg(feature = "perf-monitor")]
        { self.0.is_some() }
        #[cfg(not(feature = "perf-monitor"))]
        { false }
    }

    #[inline]
    pub(super) fn record<R>(&self, span: PerfSpan, label: Option<&'static str>, f: impl FnOnce() -> R) -> R {
        #[cfg(feature = "perf-monitor")]
        if let Some(run) = &self.0 {
            let mut f = Some(f);
            let mut out = None;
            run(span, label, &mut || { if let Some(f) = f.take() { out = Some(f()); } });
            return match out { Some(val) => val, None => unreachable!("span callback runs once") };
        }
        #[cfg(not(feature = "perf-monitor"))]
        let _ = (span, label);
        f()
    }
}

/// Narrow classification of the window's active route for first-screen slot planning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::plugin_host::runtime) enum ActiveRoute<'a> {
    Other,
    Draft,
    Session { server: &'a str, id: &'a str },
}

/// Session pane visibility snapshot captured during `first_screen::plan`.
#[derive(Clone, Copy)]
pub(in crate::plugin_host::runtime) struct FirstScreenPanes<'a> {
    pub(in crate::plugin_host::runtime) narrow: bool,
    pub(in crate::plugin_host::runtime) side_open: bool,
    pub(in crate::plugin_host::runtime) has_side_tab: bool,
    pub(in crate::plugin_host::runtime) narrow_tab: Option<(&'a str, &'a str)>,
}

/// Discriminant classification of a plugin's `Life` state without exposing `Box<dyn LiveVm>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::plugin_host::runtime) enum PluginLifeKind {
    Discovered, Refused, AwaitingTrust, Disabled, Dormant, Loading, Running, Reloading,
    Errored { has_script: bool },
}

impl PluginLifeKind {
    #[inline]
    pub(super) fn is_running(self) -> bool { matches!(self, Self::Running | Self::Reloading) }
}

/// Lightweight `Copy` snapshot of one plugin entry in the window's plugin list.
#[derive(Clone, Copy)]
pub(in crate::plugin_host::runtime) struct PluginSummary {
    pub(in crate::plugin_host::runtime) tier: Tier,
    pub(in crate::plugin_host::runtime) life: PluginLifeKind,
    pub(super) trust_allows: bool,
    pub(super) trust_granting: bool,
    pub(in crate::plugin_host::runtime) has_app_manifest: bool,
    pub(super) has_stores: bool,
    pub(super) has_origin_dir: bool,
}

/// Lookup predicate for [`PluginLifecycleHost::find_plugin_by`].
#[derive(Clone, Copy)]
pub(in crate::plugin_host::runtime) enum FindPlugin<'a> {
    Id(&'a str),
    #[cfg(not(target_arch = "wasm32"))]
    Package(&'a str),
    #[cfg(not(target_arch = "wasm32"))]
    Dir { id: &'a str, dir: &'a Path },
    Instance { id: &'a str, half_instance: u64, origin_dir: Option<&'a Path> },
    #[cfg(not(target_arch = "wasm32"))]
    PackageInstance { id: &'a str, half_instance: u64, origin_dir: Option<&'a Path> },
}

/// Result of stepping a plugin's `Life` machine once.
pub(in crate::plugin_host::runtime) struct StepLifeResult {
    pub(super) effects: Vec<LifeEffect>,
    #[cfg(target_arch = "wasm32")]
    pub(super) cancel_loading: bool,
}

/// Watermarks captured at the start of `poll` for quiescence checks and settling.
#[derive(Clone, Copy)]
pub(in crate::plugin_host::runtime) struct PollSnap {
    pub(super) now: f64,
    pub(super) watched_stamp: u64,
    pub(super) transcript_stamp: (u64, u64),
    pub(super) entry_epoch: u64,
    pub(super) entry_store_gen: u64,
    pub(super) entry_wake_seq: u64,
}

/// Outcome of polling the window's media stores (images, videos, audio).
pub(in crate::plugin_host::runtime) struct PollMediaBatch {
    pub(super) img_changed: bool,
    pub(super) media_changed: bool,
    pub(super) audio_levels: Vec<CaptureLevel>,
    pub(super) video_changes: Vec<(String, u32)>,
}

/// Per-frame snapshot passed across the `psychoscript` split boundary into `poll_window_vms`.
pub(in crate::plugin_host::runtime) struct PollVmsInput {
    pub(super) now: f64,
    pub(super) fresh: bool,
    pub(super) transcript_fresh: bool,
    pub(super) pre_loop_dirty: bool,
    pub(super) entry_wake_seq: u64,
    pub(super) entry_store_gen: u64,
    pub(super) loop_entry_epoch: u64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) proc_limit: Option<usize>,
    pub(super) events: Vec<ServerEvent>,
    pub(super) video_changes: Vec<(String, u32)>,
    pub(super) audio_levels: Vec<CaptureLevel>,
    pub(super) embed_messages: Vec<EmbedMessage>,
}

/// Lazy boolean predicates evaluated on [`PluginLifecycleHost::query`].
#[derive(Clone, Copy)]
pub(in crate::plugin_host::runtime) enum HostQuery<'a> {
    EngineReady, EngineStale, HasBadgeScopesUntracked, MetricsFlagEnabled, BootStarted,
    Headless, HarnessWrites, HasPendingRequests, WakerMissing, PluginHotFlag, PluginsEagerFlag,
    WindowIsSettings, SettingsOpen, KeepScreenActive, DebugBarShown,
    #[cfg(not(target_arch = "wasm32"))] BootLaterEmpty,
    #[cfg(not(target_arch = "wasm32"))] MenubarActive,
    #[cfg(not(target_arch = "wasm32"))] Realtime,
    #[cfg(not(target_arch = "wasm32"))] WatcherHasReady,
    #[cfg(not(target_arch = "wasm32"))] AuxWindowsOpen,
    #[cfg(target_os = "macos")] AnyOtherLiveWindow,
    IsDisabled(&'a str),
    StoreAnswersFor(&'a str),
    StoreAnswersForAt(usize),
    StoreHasKey { plugin: &'a str, ns: &'a str, key: &'a str },
    AppHalfRuns(&'a str),
    #[cfg(not(target_arch = "wasm32"))] AppHalfIsPackage(&'a str),
    #[cfg(not(target_arch = "wasm32"))] AppHalfExists(&'a str),
    #[cfg(not(target_arch = "wasm32"))] WindowAlive(&'a str),
    AnyPaneOpen(&'a str),
    ServerSourceRemembers(&'a str),
    HasColdTranscript(&'a str),
    IsActiveServer(&'a str),
    RecordMatchesActiveSettingsPage { id: &'a str, record: &'a Record },
    RouteOnNonReadyServerCover { id: &'a str, record: Option<&'a Record> },
    LauncherNeeds(&'a Record),
    #[cfg(target_arch = "wasm32")] HasPsbcPackAt(usize),
    #[cfg(target_arch = "wasm32")] NeedsPsbcPackAt(usize),
}

/// Borrowed string lookups evaluated on [`PluginLifecycleHost::text`].
#[derive(Clone, Copy)]
pub(in crate::plugin_host::runtime) enum HostText {
    OpenDialogPlugin,
    TitlebarFocus,
    #[cfg(not(target_arch = "wasm32"))] WindowId,
}

/// Scalar `u64` reads evaluated on [`PluginLifecycleHost::scalar`].
#[derive(Clone, Copy)]
pub(in crate::plugin_host::runtime) enum HostU64 {
    Epoch, StoreGeneration, WakeSeqUntracked, ContribEpoch, SyncedContribEpoch,
    HostWindowClosedSeq, WorkspaceRemovedSeq, PluginCount,
}

/// Mutable void host side effects dispatched by [`PluginLifecycleHost::run`].
pub(in crate::plugin_host::runtime) enum HostAction<'a> {
    ClearModelBadges { id: &'a str, keep_vm: Option<u64> },
    ClearModelBadgesAt(usize),
    #[cfg(target_arch = "wasm32")] CancelPsbcLoading { index: usize, start_failed: bool },
    MarkLifecycleDirty, RefreshComposerTextObservers, MarkEngineExplicit, PruneMismatchedBadges,
    DormantSave, SyncContrib,
    #[cfg(target_os = "macos")] EnsureMenubarHalves,
    #[cfg(not(target_arch = "wasm32"))] DisposeWindowVm { index: usize, reason: DisposeReason },
    ReloadPluginEngine(usize),
    PollServerActions(&'a mut Tx),
    SetTitlebarFocus(Option<&'a str>),
    PollProjectRequest(&'a mut Tx),
    StepFlyoutAimDue { attempt: u32, tx: &'a mut Tx },
    CarryOutRequests { tx: &'a mut Tx, limit: Option<usize> },
    DormantForget(&'a str),
    DormantNoteStarted(usize),
    WakeDormantUse(&'a str),
    InsertDisabled(&'a str),
    RemoveDisabled(&'a str),
    StepTrust { index: usize, event: TrustEvent },
    StepTrustLocal { index: usize, event: TrustEvent },
    SetLifeDisabled(usize),
    SetLifeAwaitingTrust(usize),
    CancelRestart(&'a str),
    #[cfg(not(target_arch = "wasm32"))] RemovePlugin(usize),
    #[cfg(not(target_arch = "wasm32"))] NotifyBrowserPluginChanged(&'a str),
    ClearPrecompiledAt(usize),
    RequestPackageReloadAt(usize),
    #[cfg(target_arch = "wasm32")] RequestEngineLoad,
    #[cfg(target_arch = "wasm32")] StartLoadedIfReady(usize),
    #[cfg(not(target_arch = "wasm32"))] EnsureEngineAndStartLoaded { index: usize, tx: Option<&'a mut Tx> },
}

/// Mutable boolean-returning host side effects dispatched by [`PluginLifecycleHost::run_bool`].
pub(in crate::plugin_host::runtime) enum HostBoolAction<'a> {
    #[cfg(not(target_arch = "wasm32"))] MarkWindowDisposed,
    PollSidecar(&'a mut Tx),
    PollTooltip(&'a mut Tx),
    PollComposerRoute,
    ReconcilePillMenu(&'a mut Tx),
    PollDormant(&'a mut Tx),
    #[cfg(not(target_arch = "wasm32"))] EnsureEngineReadyTx(&'a mut Tx),
    #[cfg(target_arch = "wasm32")] EnsureEngineReady,
    PollEmbeds(&'a mut Tx),
    PollTimeline(&'a mut Tx),
    #[cfg(not(target_arch = "wasm32"))] PollWatcherEngine,
    #[cfg(not(target_arch = "wasm32"))] PollRootWatcher,
    #[cfg(not(target_arch = "wasm32"))] AuxSyncRenders(&'a mut Tx),
    PollActiveSleep(&'a mut Tx),
    StartAppHalfEngine(&'a str),
}

/// Shared-borrow (`&self`) host side effects dispatched by [`PluginLifecycleHost::run_ro`].
pub(in crate::plugin_host::runtime) enum RoAction<'a> {
    SetPluginsClock(f64), SetSyncedContribEpoch(u64), SetLastPolledWakeSeqUntracked(u64),
    ClearBadgeScopeStamp, MarkMetrics(f64), MarkPollDirty, TouchPlugins, BumpEpoch,
    BumpContribEpoch, WakePlugin, InvalidateLocalOptions,
    DropEventValue(Arc<Value>),
    StopAppHalf(&'a str),
    ForgetServerSources(&'a str),
    #[cfg(not(target_arch = "wasm32"))] OnPackageTeardownCompleted,
    #[cfg(not(target_arch = "wasm32"))] BumpAndWakeAllWindows,
    #[cfg(not(target_arch = "wasm32"))] ClearPrecompile(&'a str),
    #[cfg(not(target_arch = "wasm32"))] CommitAppliedPackageVersion { id: &'a str, target_ver: u64 },
    #[cfg(not(target_arch = "wasm32"))] SettlePendingImageDecodes,
    #[cfg(feature = "alloc-sites")] PublishMemoryVms,
    SaveRecord(&'a str),
    SetStore { ns: &'a str, key: &'a str, json: &'a str },
}

/// Shared-borrow (`&self`) boolean operations dispatched by [`PluginLifecycleHost::run_bool_ro`].
pub(in crate::plugin_host::runtime) enum RoBoolAction<'a> {
    ReloadBrowserPage, BadgeScopeChanged, TakeAsked,
    DormantReadyOrSyncIdle(&'a mut Tx),
    PollAppHalf { now: f64, tx: &'a mut Tx },
}

/// Target identity carried across an async same-digest `Tier::Package` in-place reload.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct PackageReloadTarget {
    pub(super) id: String,
    pub(super) half_instance: u64,
    pub(super) origin_dir: Option<PathBuf>,
    pub(super) expected_hash: String,
    pub(super) target_ver: u64,
}

/// Outcome of calling `Script::reload_compiled` on a running window-half VM.
pub(super) struct ScriptReloadOutcome {
    pub(super) prev_vm: Option<u64>,
    pub(super) vm: Option<u64>,
    pub(super) result: Result<Reload, String>,
}

/// Owned inputs cloned (and optionally `precompiled`-taken) when starting an app or window half.
pub(super) struct StartInputs {
    pub(super) manifest: Manifest,
    pub(super) origin: Origin,
    pub(super) tier: Tier,
    pub(super) precompiled: Option<Compiled>,
    pub(super) options: Arc<Value>,
    pub(super) provenance: Option<String>,
}

/// Parameters forwarded to `app_half::ensure` inside the `psychoscript` split chunk.
pub(super) struct AppHalfEnsure<'a> {
    pub(super) tier: Tier,
    pub(super) manifest: &'a Manifest,
    pub(super) catalogs: Catalogs,
    pub(super) origin: &'a Origin,
    pub(super) sources: Sources,
    pub(super) compiled: Option<Compiled>,
    pub(super) options: Arc<Value>,
    pub(super) provenance: Option<String>,
}

/// Newly constructed and adopted window-half VM returned by [`PluginLifecycleVmHost::spawn_plugin_script`].
pub(super) struct SpawnedScript {
    pub(super) vm: Option<u64>,
    pub(super) err_message: Option<String>,
    pub(super) timed_out: bool,
    pub(super) adopted: bool,
    pub(super) boxed: Box<dyn LiveVm>,
}

/// Optional `u64` reads evaluated on [`PluginLifecycleVmHost::vm_opt_u64`].
#[derive(Clone, Copy)]
pub(super) enum VmOptU64 { ScriptVmId(usize), PeekMadeVm(usize), TakeMadeVm(usize), LastVmVersion(u64) }

/// Lazy boolean predicates evaluated on [`PluginLifecycleVmHost::vm_query`].
#[derive(Clone, Copy)]
pub(super) enum VmQuery<'a> {
    HasAnyCatchUp, HasCatchUp(usize), HasSignals(usize), HasSignalForVm(usize, u64),
    WatchesTranscript(usize), HasPendingIo(usize), HasEventListeners(usize), WakeBumped(u64),
    HalfHasDialog(usize, &'a str), HalfHasComposerPill(usize, &'a str), CanStartAppHalf(usize),
}

/// Mutable void actions dispatched on [`PluginLifecycleVmHost::vm_run`].
pub(super) enum VmAction<'a> {
    ReapPluginSurfaces { index: usize, id: &'a str, keep_vm: Option<u64> },
    ClearTransientUi { index: usize, only_prompts: bool, tx: Option<&'a mut Tx> },
    ClosePluginDialog, CloseOverlay,
    CloseOverlayFor(&'a str), ClearTitlebarPill(&'a str), ClearPluginScroll(&'a str),
    ReapShaders { id: &'a str, keep_vm: Option<u64> },
    ReapShadersAndSessionOwners { id: &'a str, keep_vm: Option<u64> },
}

/// Shared-borrow (`&self`) actions dispatched on [`PluginLifecycleVmHost::vm_run_ro`].
pub(super) enum VmRoAction<'a> {
    ReapMediaVm { id: &'a str, keep_vm: Option<u64> },
    ForgetMedia(&'a str),
    WithdrawWindowStoreOwner { id: &'a str, keep_vm: Option<u64> },
    WithdrawWindowStoreVm { id: &'a str, vm: u64 },
    UnregisterPluginTheme(&'a str),
    #[cfg(not(target_arch = "wasm32"))] ReapServices(usize),
    #[cfg(not(target_arch = "wasm32"))] RevokeBrowserContract(usize),
    #[cfg(not(target_arch = "wasm32"))] ClearStoppedVm(usize),
    #[cfg(all(feature = "office", not(target_arch = "wasm32")))] ReapOffice { index: usize, keep_vm: Option<u64> },
    #[cfg(not(target_arch = "wasm32"))] PrewarmScript(usize),
    SetBroadcastWatermarks { index: usize, closed_seq: u64, removed_seq: u64 },
    SetVmVersionUntracked { vm: u64, version: u64 },
    FinishPollVmsSlot { entry_wake_seq: u64 },
}

/// Non-generic, object-safe per-window host boundary for frame-0 / `main.wasm` plugin lifecycle,
/// cross-window sync, and first-screen boot planning.
pub(in crate::plugin_host::runtime) trait PluginLifecycleHost {
    fn clock(&self) -> f64;
    fn restarts(&self) -> &Restarts;
    fn restarts_mut(&mut self) -> &mut Restarts;
    fn query(&self, query: HostQuery<'_>) -> bool;
    fn text(&self, query: HostText) -> Option<&str>;
    fn scalar(&self, query: HostU64) -> u64;
    fn run(&mut self, action: HostAction<'_>);
    fn run_bool(&mut self, action: HostBoolAction<'_>) -> bool;
    fn run_ro(&self, action: RoAction<'_>);
    fn run_bool_ro(&self, action: RoBoolAction<'_>) -> bool;
    fn find_plugin_by(&self, query: FindPlugin<'_>) -> Option<usize>;
    fn plugin_id(&self, index: usize) -> &str;
    fn plugin_summary(&self, index: usize) -> Option<PluginSummary>;
    fn step_life(&mut self, index: usize, event: LifeEvent) -> StepLifeResult;
    fn stop_vm_engine(&mut self, index: usize, script: Box<dyn LiveVm>, sleeping: bool);
    fn fire_named_engine(&self, index: usize, name: &str, payload: Data) -> bool;
    fn active_span_recorder(&self) -> SpanRecorder;
    fn check_zero_vm_quiescent(&self, now: f64, tx: &Tx) -> bool;
    fn check_quiescent(&self, snap: PollSnap, tx: &mut Tx) -> bool;
    fn settle_poll(&self, snap: PollSnap, changed: bool, asked: bool, dormant_serviced: bool, tx: &mut Tx);
    fn poll_media_untracked(&self) -> PollMediaBatch;
    fn take_embed_messages(&mut self) -> Vec<EmbedMessage>;
    fn flyout_due(&self) -> Option<(u32, f64)>;
    fn drain_events(&self, limit: Option<usize>) -> (Vec<ServerEvent>, bool);
    fn poll_window_vms_engine(&mut self, input: PollVmsInput, tx: &mut Tx) -> bool;
    fn replace_last_store_gen(&self, gen_id: u64) -> u64;
    fn route(&self, mode: ReadMode) -> ActiveRoute<'_>;
    fn visit_asleep_untracked(&self, f: &mut dyn FnMut(&str, &Record));
    fn visit_plugins(&self, f: &mut dyn FnMut(&str, PluginSummary));
    fn shown_panel_tabs(&self, session: &str) -> Vec<(&str, &str)>;
    fn session_pane_state(&self, session: &str) -> FirstScreenPanes<'_>;
    fn store_text(&self, plugin: &str, ns: &str, key: &str) -> Option<Arc<str>>;
    fn builtin_ids(&self) -> Vec<&'static str>;
    fn source_contributions(&self, id: &str) -> &'static [&'static str];
    fn source_code_languages(&self, id: &str) -> Option<&'static [&'static str]>;
    fn kept_dormant_record(&self, id: &str, origin: &Origin, tier: Tier) -> Option<&Record>;
    fn record_code_block_languages<'a>(&self, record: &'a Record) -> Option<Vec<&'a str>>;
    fn transcript_messages_untracked(&self, session: &str) -> Option<&[Message]>;
    fn boot_preview_bytes(&self, server: &str, session: &str) -> Option<Vec<u8>>;
    fn take_boot_later(&mut self) -> Vec<Found>;
    fn push_boot_later(&mut self, found: Found);
    fn adopt_one_dormant(&mut self, found: Found, record: Record);
    #[cfg(not(target_arch = "wasm32"))] fn window_peer(&self) -> Option<WindowPeer>;
    #[cfg(not(target_arch = "wasm32"))] fn stop_plugin_sync(&mut self, id: &str, auth: &PluginAuth) -> bool;
    #[cfg(not(target_arch = "wasm32"))] fn apply_settled_sync(&mut self, id: &str, auth: &PluginAuth) -> bool;
    #[cfg(not(target_arch = "wasm32"))] fn load_store_native_async(&self, id: String);
    #[cfg(not(target_arch = "wasm32"))] fn spawn_package_same_digest_reload(&self, index: usize, expected_hash: String, target_ver: u64);
    #[cfg(target_arch = "wasm32")] fn begin_psbc_load(&mut self, id: &str) -> u64;
    #[cfg(target_arch = "wasm32")] fn load_store_wasm_async(&self, id: String, activation_gen: u64);
    #[cfg(target_arch = "wasm32")] fn ensure_psbc_loaded_async(&self, id: String, activation_gen: u64);
}

/// Non-generic, object-safe `psychoscript` split-chunk extension of [`PluginLifecycleHost`].
///
/// Coerced from `App` only inside `engine::PsychoscriptEngine` vtable entrypoints and `vm.rs`
/// reload adoption so live `Script` symbols stay out of `main.wasm` under `rune_wasm_split`.
pub(super) trait PluginLifecycleVmHost: PluginLifecycleHost {
    fn as_lifecycle(&self) -> &dyn PluginLifecycleHost;
    fn as_lifecycle_mut(&mut self) -> &mut dyn PluginLifecycleHost;
    fn vm_query(&self, query: VmQuery<'_>) -> bool;
    fn vm_opt_u64(&self, query: VmOptU64) -> Option<u64>;
    fn vm_run(&mut self, action: VmAction<'_>);
    fn vm_run_ro(&self, action: VmRoAction<'_>);
    fn half_id(&self, index: usize) -> &str;
    fn plugin_id_and_dir_files(&self, index: usize) -> (String, Option<DirFiles>);
    fn adopt_dir_snapshot(&mut self, index: usize, files: DirFiles, manifest: Option<Manifest>) -> Result<(), String>;
    fn prepare_reload_sync(&self, index: usize) -> Result<Prepared, String>;
    fn spawn_dir_reload(&self, index: usize);
    fn install_reload_assets(&self, index: usize, catalogs: Catalogs, files: &[(String, String)]);
    fn reload_plugin_script(&self, index: usize, sources: Sources, compiled: Compiled, compile: Duration) -> Option<ScriptReloadOutcome>;
    fn adopt_half(&self, index: usize, vm: Option<u64>) -> bool;
    fn dispose_script(&self, index: usize, script: &dyn LiveVm, reason: DisposeReason) -> Option<u64>;
    fn open_dialog_key(&self) -> Option<(&str, &str)>;
    fn open_pill_menu_key_untracked(&self) -> Option<(&str, &str)>;
    fn half_signal(&self, index: usize, vm: u64, name: &str) -> Option<JsVal>;
    fn spawn_plugin_signal(&self, index: usize, signal: JsVal, push: &mut dyn FnMut(&mut HostCtx<'_>, &mut Vec<Val>)) -> bool;
    fn visit_half_event_listeners(&self, index: usize, f: &mut dyn FnMut(u64, &str, Option<&str>, &JsVal) -> bool) -> bool;
    fn drain_watchers(&self, index: usize, vm: u64) -> (Vec<(JsVal, Data)>, bool);
    fn drain_websockets(&self, index: usize, vm: u64) -> (Vec<(JsVal, WsPayload)>, bool);
    fn take_catch_up(&mut self, id: &str) -> Vec<ServerEvent>;
    fn fire_watched(&self, index: usize, vm: u64) -> bool;
    fn active_server_id(&self) -> String;
    fn plugin_span_label(&self, index: usize) -> &'static str;
    fn half_poll_watermarks(&self, index: usize) -> (u64, u64, u64);
    fn plugin_script_poll_meta(&self, index: usize) -> Option<(u64, Option<f64>)>;
    fn poll_plugin_script(&self, index: usize, now: f64, tx: &mut Tx) -> (bool, u64);
    fn half_post_poll(&self, index: usize) -> (u64, bool);
    fn plugin_app_entry(&self, index: usize) -> Option<String>;
    fn clone_start_inputs(&mut self, index: usize, take_precompiled: bool) -> StartInputs;
    fn resolve_app_half(&self, id: &str, origin: &Origin, precompiled: Option<Compiled>, entry: &str) -> ResolvedStart;
    fn origin_scripts(&self, id: &str, origin: &Origin, folder: &str, entry: &str) -> Sources;
    fn take_precompiled_for_start(&self, id: &str, origin: &Origin, precompiled: Option<Compiled>, folder: &str, entry: &str) -> ResolvedStart;
    fn set_half_catalogs_and_intern_icons(&self, index: usize, catalogs: Catalogs, origin: &Origin);
    fn app_half_compiled_for(&self, id: &str, origin: &Origin) -> Option<Compiled>;
    fn app_half_upgrade_compiled(&self, id: &str, origin: &Origin, compiled: &Compiled) -> bool;
    fn ensure_app_half(&self, req: AppHalfEnsure<'_>);
    fn spawn_plugin_script(&self, index: usize, id: &str, sources: Sources, compiled: Option<Compiled>) -> SpawnedScript;
    #[cfg(not(target_arch = "wasm32"))] fn dispose_window_script(&self, index: usize, reason: DisposeReason) -> Option<u64>;
    #[cfg(not(target_arch = "wasm32"))] fn request_package_reload(&mut self, id: &str, dir: Option<PathBuf>);
    #[cfg(not(target_arch = "wasm32"))] fn take_watcher_events(&self) -> Vec<WatcherEvent>;
    #[cfg(not(target_arch = "wasm32"))] fn step_hot(&mut self, index: usize, event: HotEvent) -> Vec<HotEffect>;
    #[cfg(not(target_arch = "wasm32"))] fn drain_procs(&self, index: usize, vm: u64, limit: Option<usize>) -> (Vec<(JsVal, Data)>, bool);
}

const _: Option<&dyn PluginLifecycleHost> = None;
const _: Option<&dyn PluginLifecycleVmHost> = None;
