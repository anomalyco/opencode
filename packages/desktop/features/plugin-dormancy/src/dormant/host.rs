//! Object-safe host boundary and pure-data DTOs for plugin dormancy, periodic active-window
//! sleep sweeps, page-scoped Settings wakes, and quiescent poll gating.
//!
//! All dormancy policy, sweep guards, and quiescence state transitions operate on
//! `&dyn PluginDormancyHost` / `&mut dyn PluginDormancyHost` with zero dependency on the host
//! window struct, slot store, or desktop sibling modules outside this cluster.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use opencode_plugin_runtime::contribs::Contribs;
use opencode_plugin_runtime::dormant::{Asleep, Record, Records, Wait};
use opencode_plugin_runtime::machines::LifeEvent;
use opencode_plugin_runtime::sources::Tier;
use opencode_plugin_spec::ServerState;
use opencode_runtime::machines::plugin_warmth::{
    SweepEvent, SweepPhase, Warmth, WarmthEvent, step_sweep, step_warmth,
};
use rune::Tx;
use rune::time::Instant;
use serde_json::Value;

use super::super::poll_state::{DormantWake, PluginPollSlot};

/// Buffered server event tuple: `(server_id, event_type, payload)`.
pub type ServerEvent = (String, String, Arc<Value>);

/// Whether a read of plugin host state subscribes reactive tracking or bypasses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadMode {
    Tracked,
    Untracked,
}

/// Explicit per-window deferral state for queued `Wait::Next` dormant plugin wakes.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum NextDefer {
    #[default]
    Idle,
    Deferred { first_deferred: f64, wake_armed: f64 },
    PendingCancel,
}

/// Interior-mutable warmth and code-block scan cache handles stored inside the window's dormant
/// state (accessed untracked so periodic sweep probes never dirty reactive plugin cells).
#[derive(Clone, Copy)]
pub struct WarmthRefs<'a> {
    pub sweep: &'a Cell<SweepPhase>,
    pub warmth: &'a RefCell<BTreeMap<String, Warmth>>,
    pub code_block_cache: &'a RefCell<BTreeMap<String, (String, u64, bool)>>,
}

impl WarmthRefs<'_> {
    fn note_warmth(&self, id: &str, event: WarmthEvent) {
        let mut map = self.warmth.borrow_mut();
        if let Some(slot) = map.get_mut(id) {
            *slot = step_warmth(Some(*slot), event).0;
        } else {
            map.insert(id.to_owned(), step_warmth(None, event).0);
        }
    }

    pub(crate) fn note_started(&self, id: &str, now: f64) {
        self.note_warmth(id, WarmthEvent::Started(now));
    }

    pub(crate) fn note_in_use(&self, id: &str, now: f64) {
        self.note_warmth(id, WarmthEvent::InUse(now));
    }

    pub(crate) fn note_slept(&self, id: &str, now: f64) {
        self.note_warmth(id, WarmthEvent::Slept(now));
    }

    pub(crate) fn reset_sweep(&self) {
        let mut phase = self.sweep.get();
        step_sweep(&mut phase, SweepEvent::Reset);
        self.sweep.set(phase);
    }
}

/// Narrow lifecycle classification of a plugin slot for dormancy and sweep decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginLife {
    Dormant,
    Loading,
    Running,
    Reloading,
    ErroredWatchdog,
    Other,
}

/// Lightweight borrowed snapshot of one plugin slot in the window's plugin list.
#[derive(Clone, Copy, Debug)]
pub struct PluginSlot<'a> {
    pub id: &'a str,
    pub tier: Tier,
    pub life: PluginLife,
    pub has_app_half_manifest: bool,
    pub supports_dormancy: bool,
}

impl PluginSlot<'_> {
    #[inline]
    pub(crate) fn running(self) -> bool {
        matches!(self.life, PluginLife::Running | PluginLife::Reloading)
    }
}

/// Lightweight borrowed snapshot of one deferred plugin still queued for later boot.
#[derive(Clone, Copy, Debug)]
pub struct DeferredPlugin<'a> {
    pub id: &'a str,
    pub tier: Tier,
}

/// Target selector for inspecting a plugin's recorded or live [`Contribs`].
#[derive(Clone, Copy, Debug)]
pub enum ContribsTarget<'a> {
    ById(&'a str),
    At(usize),
}

/// Decoupled classification of the currently selected Settings page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPage<'a> {
    General,
    Extensions,
    Shortcuts,
    Servers,
    Plugin(&'a str),
    Other(&'a str),
}

impl<'a> SettingsPage<'a> {
    pub(crate) fn id(self) -> &'a str {
        match self {
            Self::General => "general",
            Self::Extensions => "extensions",
            Self::Shortcuts => "shortcuts",
            Self::Servers => "servers",
            Self::Plugin(id) | Self::Other(id) => id,
        }
    }

    pub(crate) fn into_owned(self) -> OwnedSettingsPage {
        match self {
            Self::General => OwnedSettingsPage::General,
            Self::Extensions => OwnedSettingsPage::Extensions,
            Self::Shortcuts => OwnedSettingsPage::Shortcuts,
            Self::Servers => OwnedSettingsPage::Servers,
            Self::Plugin(id) => OwnedSettingsPage::Plugin(id.to_owned()),
            Self::Other(id) => OwnedSettingsPage::Other(id.to_owned()),
        }
    }
}

/// Owned counterpart of [`SettingsPage`] retained across mutable Settings wake calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OwnedSettingsPage {
    General,
    Extensions,
    Shortcuts,
    Servers,
    Plugin(String),
    Other(String),
}

impl OwnedSettingsPage {
    pub(crate) fn as_ref(&self) -> SettingsPage<'_> {
        match self {
            Self::General => SettingsPage::General,
            Self::Extensions => SettingsPage::Extensions,
            Self::Shortcuts => SettingsPage::Shortcuts,
            Self::Servers => SettingsPage::Servers,
            Self::Plugin(id) => SettingsPage::Plugin(id),
            Self::Other(id) => SettingsPage::Other(id),
        }
    }
}

/// Decoupled untracked projection of the window's active route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveRoute<'a> {
    Home,
    Automations,
    Draft(&'a str),
    Session(&'a str),
}

/// Decoupled server-source entry projection for cover and activity checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerSourceEntry {
    pub plugin: String,
    pub id: String,
    pub source: String,
    pub state: ServerState,
}

/// Busy indicators collected for one running process-wide `AppHalf` matching a plugin id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppHalfFlags {
    pub mcp_busy: bool,
    pub has_menubar: bool,
    pub has_source: bool,
}

/// Loaded-state projection of a session's transcript for code-block scan gating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptProbe {
    Loaded { version: u64 },
    ColdPreview,
    Missing,
}

/// O(1) quiescence stamp for windows with zero running window VMs and zero running app halves,
/// stored inside `PluginPollState::ZeroVmQuiescent` and shared by both poll and cadence gates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZeroVmStamp {
    pub plugins: (u64, u64),
    pub route: (u64, u64),
    pub tabs: (u64, u64),
    pub settings: (u64, u64),
    pub sessions: (u64, u64),
    pub default_dir: (u64, u64),
    pub source: (u64, u64),
    pub checkout: (u64, u64),
    pub side: (u64, u64),
    pub settings_screen: (u64, u64),
    pub settings_pages: (u64, u64),
    pub tooltip: (u64, u64),
    pub composer_ghost: (u64, u64),
    pub embeds: (u64, u64),
    pub timeline_nav: (u64, u64),
    pub epoch: u64,
    pub contrib_epoch: u64,
    pub store_gen: u64,
    pub wake_seq: u64,
    pub media_wake_seq: u64,
    pub goal_epoch: u64,
    pub server_sources_ver: u64,
    pub servers_ver: u64,
    pub servers_health_ver: u64,
    pub flags: u8,
}

/// Window-wide version key guarding cached quiescent clean certificates.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct QuiescentCleanKey {
    pub wake_seq: u64,
    pub media_wake_seq: u64,
    pub servers: (u64, u64, u64, u64, u64),
    pub epochs: [u64; 10],
    pub theme_active: usize,
    pub locale: usize,
    pub flags: u16,
}

/// Single-pass summary of all window-half VMs in the host's plugin list.
#[derive(Clone, Copy, Debug)]
pub struct VmScan {
    pub has_running_vm: bool,
    pub any_watches_raw_transcript: bool,
    pub any_watches_session_transcript: bool,
    pub queues_clean: bool,
    pub earliest_deadline: Option<f64>,
    pub fingerprint: u64,
}

/// Lazy boolean predicates evaluated on the host without eager reads or side effects.
#[derive(Clone, Copy)]
pub enum HostQuery<'a> {
    EngineFailed,
    DebugBarShown,
    MemoryLogActive,
    Headless,
    CanThrottle,
    FrameBusy,
    FlagPluginsEager,
    StorageReady,
    SettingsOpen,
    Narrow,
    MoreDrawerOpen,
    AnyOtherLiveWindow,
    HasReadyAsked,
    HasShownDormantPane,
    GoalNeedsWake(&'a str),
    ComposerPillNeedsWake { id: &'a str, session: &'a str, include_goal: bool },
    HasVisibleComposerPill { index: usize, id: &'a str, session: &'a str, record: &'a Record },
    IsDeferred(&'a str),
    IsDisabled(&'a str),
    IsBackground(&'a str),
    EventsPendingUntracked,
    SwitcherOpen,
    SuggestOpen,
    AnyPickerOpen,
    ModelPickerOpen,
    ShowsLaunchers(&'a str),
    LauncherNeeds {
        id: &'a str,
        bundled: bool,
        record: &'a Record,
    },
    RecordNeedsWake {
        id: &'a str,
        bundled: bool,
        kind: &'a str,
        record: &'a Record,
        fns: &'a [&'a str],
    },
    RecordSlotShown { id: &'a str, record: &'a Record },
    RecordSlotShownForSession { id: &'a str, session: &'a str, record: &'a Record },
    NeedsFileViewer { record: &'a Record, file_instances: &'a [&'a str] },
    PrecompileNeeds(&'a str),
    PrecompileInFlight(&'a str),
    HasVisibleTitlebarItem { index: usize, id: &'a str },
    TranscriptHasCodeBlock { session: &'a str, langs: &'a [&'a str] },
    SourceRemembers(&'a str),
    SourceHasPending(&'a str),
    SourceAuthenticating(&'a str),
    SourceHasLiveCover { id: &'a str, source: &'a str },
    WindowHalfIoBusy(usize),
    AudioBusy(&'a str),
    HasNativeBrowserTabs(&'a str),
    DialogOwnedBy(&'a str),
    OverlayOwnedBy(&'a str),
    AuxWindowOpenFor(&'a str),
    InspectorOpenFor(&'a str),
    McpToolsBusy(usize),
    WindowContractBusy { index: usize, id: &'a str },
    HasEmbeds(&'a str),
    PromptDialogOpen,
    HasPendingRequest(&'a str),
    HasUsageBadge(&'a str),
    ThemeOwnedBy(&'a str),
    AppHalfHasRunning,
    AppHalfInFlightAsync(&'a str),
    AppHalfIoBusy(&'a str),
    AllowQuiesce,
    MetricsFlagEnabled,
    SidecarHasPendingWork,
    CertQueuesClean { focused_pill: Option<&'a str> },
    WatchedStampMatches(u64),
    TitlebarFocusMatches(Option<&'a str>),
    HostAskedUntracked,
    HostQueuesClean {
        entry_epoch: u64,
        entry_store_gen: u64,
        dormant_ready: bool,
        timeline_anchor_synced: bool,
    },
}

/// Borrowed string lookups evaluated on the host.
#[derive(Clone, Copy)]
pub enum HostText {
    ActiveSessionId,
    NarrowView,
    MoreDrawnView,
    ActiveRouteServerKey,
}

/// Scalar `u64` probes evaluated on the host.
#[derive(Clone, Copy)]
pub enum HostU64<'a> {
    Epoch,
    StoreGen,
    GoalEpoch,
    WakeSeq,
    MediaWakeSeq,
    RunningVmCount,
    PrecompileAvailableSlots,
    PluginCount(ReadMode),
    DeferredLen(ReadMode),
    WatchdogRetries(&'a str),
}

/// Monotonic clock queries in seconds.
#[derive(Clone, Copy)]
pub enum HostClock {
    Window,
    AppHalfNow(f64),
}

/// Duration queries for launch-trace holds, idle thresholds, and precompile waits.
#[derive(Clone, Copy)]
pub enum TimingQuery<'a> {
    LaunchTraceHeld,
    IdleAfter,
    IdleQuietFor,
    PrecompilePoolWait(Instant),
    PrecompileRemainingWait(&'a str, Instant),
}

/// Pairwise `(u64, u64)` version lookups for transcript quiescence.
#[derive(Clone, Copy)]
pub enum PairQuery {
    TranscriptCellTv,
    SessionSignalVersion(u64, u64),
}

/// Deadline queries for armed plugin timers.
#[derive(Clone, Copy)]
pub enum TimerQuery {
    EarliestWindow,
    AppHalfNext,
}

/// Read-side host side effects invoked through `&dyn PluginDormancyHost`.
pub enum ReadSideEffect {
    DropEventValue(Arc<Value>),
    WakeWindow,
    PrecompileStart { id: String, now: Instant },
}

/// Void host mutations invoked through `&mut dyn PluginDormancyHost`.
pub enum DormancyAction<'a> {
    WriteRecords { json: String, forget_old_file: bool },
    #[cfg(target_arch = "wasm32")]
    MergeFreshRecords,
    Drive { index: usize, event: LifeEvent },
    MarkEngineExplicit,
    ClearPluginContribs(usize),
    ClearPluginContribsById(&'a str),
    BumpEpoch,
    BumpContribEpoch,
    ForgetDesktopState(&'a str),
    ForgetActiveOnly(&'a str),
    DozeOwed,
    AdoptLaterForSession(&'a str),
    PruneMismatchedBadges,
    NoteGoalSlept,
    PrecompileEvictLoaded,
    StopAppHalf(&'a str),
    #[cfg(not(target_arch = "wasm32"))]
    PurgeFreePagesSoft,
}

/// Boolean-returning host mutations invoked through `&mut dyn PluginDormancyHost`.
pub enum BoolAction<'a> {
    AdoptLaterKinds(&'a [&'a str]),
    WakeShownPanePlugins,
    StartAppHalf(&'a str),
}

/// Non-generic, object-safe per-window host boundary for plugin dormancy, sweep, and quiescence.
pub trait PluginDormancyHost {
    fn asleep(&self, mode: ReadMode) -> &BTreeMap<String, Asleep>;
    fn asleep_mut(&mut self) -> &mut BTreeMap<String, Asleep>;
    fn asked(&self, mode: ReadMode) -> &RefCell<Vec<(String, Wait)>>;
    fn records(&self, mode: ReadMode) -> &Records;
    fn records_mut(&mut self) -> &mut Records;
    fn ensure_records_mut(&mut self) -> &mut Records;
    fn catch_up_mut(&mut self) -> &mut BTreeMap<String, Vec<ServerEvent>>;
    fn watchdog_retries_mut(&mut self) -> &mut BTreeMap<String, u8>;
    fn warmth_untracked(&self) -> WarmthRefs<'_>;
    fn idle_wake_untracked(&self) -> &DormantWake;
    fn next_defer_cell(&self) -> Option<&Cell<NextDefer>>;
    fn next_defer_cell_or_init(&mut self) -> &Cell<NextDefer>;
    fn poll_slot_untracked(&self) -> Option<&PluginPollSlot>;

    fn query(&self, query: HostQuery<'_>) -> bool;
    fn text(&self, query: HostText) -> Option<&str>;
    fn scalar(&self, query: HostU64<'_>) -> u64;
    fn clock_secs(&self, query: HostClock) -> f64;
    fn timing(&self, query: TimingQuery<'_>) -> Option<Duration>;
    fn pair(&self, query: PairQuery) -> (u64, u64);

    fn plugin_slot(&self, index: usize, mode: ReadMode) -> PluginSlot<'_>;
    fn find_plugin(&self, id: &str, mode: ReadMode) -> Option<usize>;
    fn plugin_record_hash(&self, index: usize, mode: ReadMode) -> Option<String>;
    fn any_deferred(&self, mode: ReadMode, pred: &mut dyn FnMut(DeferredPlugin<'_>) -> bool) -> bool;
    fn with_contribs(
        &self,
        target: ContribsTarget<'_>,
        mode: ReadMode,
        f: &mut dyn FnMut(&Contribs) -> bool,
    ) -> bool;
    fn source_contributions(&self, id: &str) -> &'static [&'static str];
    fn server_sources_all(&self) -> Vec<ServerSourceEntry>;

    fn running_app_half_ids(&self) -> Vec<String>;
    fn bundled_app_half_ids(&self) -> Vec<Rc<str>>;
    fn app_half_entries(&self, id: &str) -> Vec<AppHalfFlags>;
    fn evict_app_half_compiled(&self, keep: &dyn Fn(&str) -> bool) -> usize;

    fn active_settings_page(&self) -> Option<SettingsPage<'_>>;
    fn active_route_untracked(&self) -> ActiveRoute<'_>;
    fn shown_panel_tabs(&self, session: &str) -> Vec<(&str, &str)>;
    fn transcript_probe(&self, session: &str) -> TranscriptProbe;

    fn capture_zero_vm_stamp(&self, tx: &Tx, has_dormant_due: bool) -> ZeroVmStamp;
    fn capture_running_vm_cells(&self) -> [(u64, u64); 10];
    fn capture_quiescent_clean_key(&self, tx: &Tx, has_dormant_due: bool) -> QuiescentCleanKey;
    fn scan_running_vms(&self) -> VmScan;
    fn render_anchor_state(&self) -> (u64, bool);
    fn timer_deadline(&self, query: TimerQuery) -> Option<f64>;
    fn app_half_probe_idle(
        &self,
        app_now: f64,
        entry_epoch: u64,
        entry_store_gen: u64,
    ) -> (bool, Option<f64>);

    fn build_started_record(&self, index: usize) -> Option<(String, Record)>;
    fn install_dormant_contribs(&self, index: usize, contribs: Contribs) -> String;
    fn filter_pending_events(&self, events: VecDeque<ServerEvent>) -> Vec<ServerEvent>;
    fn note_event(&self, event: ReadSideEffect);

    fn adopt_asked_later(&mut self, asked: Vec<(String, Wait)>, tx: &mut Tx) -> bool;
    fn run(&mut self, action: DormancyAction<'_>);
    fn run_bool(&mut self, action: BoolAction<'_>) -> bool;
}

const _: Option<&dyn PluginDormancyHost> = None;
