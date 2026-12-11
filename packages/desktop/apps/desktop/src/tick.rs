//! Four-phase per-frame tick (`poll`), declared scheduler stages (`stage`), one-time window
//! `setup`, and `visibility` lifecycle hooks.
//!
//! Decoupled feature and subsystem polls run through `s.kernel.scheduler` in explicit phases
//! (`Ingest`, `Derive`, `React`, `Persist`), ordered by declared [`stage`] barriers and explicit
//! `after` edges independently of feature registration order.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use opencode_kernel::{LifecycleScheduler, Phase, Stage};
use opencode_kit::model::Delivery;
use rune::time::Instant;
use rune::{Tracked, Tx, Waker};
use rune_perf_monitor::{HostSpanHandle, HostSpanId, HostSpanToken};

use crate::{
    App, Route, demo, headless, incoming, launch, plugin_host, stop, storage, submit, telemetry,
    wall_ms, windows,
};

/// Declared execution stages within each scheduler phase, in execution order.
pub(crate) mod stage {
    use super::{Phase, Stage};

    // ── Phase 1: Ingest ──────────────────────────────────────────────────────────────────────────
    /// Pre-server storage hydration, peer-dirty check, pre-stream restore/audit, popup settle.
    pub const INGEST_HYDRATE: Stage = Stage::new(Phase::Ingest, "ingest.hydrate");
    /// Server checkout/background, health probes, Home/project-switcher sync, dictation, launch.
    pub const INGEST_SERVERS: Stage = Stage::new(Phase::Ingest, "ingest.servers");
    /// Local OS/appearance/language/surface workers and settings timers.
    pub const INGEST_LOCAL: Stage = Stage::new(Phase::Ingest, "ingest.local");
    /// Notification clicks, screen-reader speech, composer-focus sync, deep-link drain.
    pub const INGEST_DISPATCH: Stage = Stage::new(Phase::Ingest, "ingest.dispatch");
    /// Pre-page/pre-stream session input and indicator polls.
    pub const INGEST_SESSION_PRE: Stage = Stage::new(Phase::Ingest, "ingest.session_pre");
    /// Page loads, context window, inbox send receipts/outbox, output errors, open-in, jobs.
    pub const INGEST_PAGES: Stage = Stage::new(Phase::Ingest, "ingest.pages");
    /// Live SSE/WS & fixture playback stream drain, post-stream history timers, held submits.
    pub const INGEST_STREAM: Stage = Stage::new(Phase::Ingest, "ingest.stream");

    // ── Phase 2: Derive ──────────────────────────────────────────────────────────────────────────
    /// Timeline disclosures, projections, animations, find, pickers, worktrees.
    pub const DERIVE_TIMELINE: Stage = Stage::new(Phase::Derive, "derive.timeline");
    /// Home session search and command/session switcher.
    pub const DERIVE_SEARCH: Stage = Stage::new(Phase::Derive, "derive.search");
    /// Composer completions/suggestions, session menu rename/delete, branch picker, uploads.
    pub const DERIVE_COMPOSER: Stage = Stage::new(Phase::Derive, "derive.composer");

    // ── Phase 3: React ───────────────────────────────────────────────────────────────────────────
    /// Attachment polling, side/bottom panels & plugins, MCP tool sync, turn diffs.
    pub const REACT_PANELS: Stage = Stage::new(Phase::React, "react.panels");
    /// Settings page reactions, server reconnect/session resolution, tips, status toasts.
    pub const REACT_STATUS: Stage = Stage::new(Phase::React, "react.status");
    /// Layout/narrow transitions, sidebar inbox, tab preview, pending-request reads, draft swap.
    pub const REACT_SHELL: Stage = Stage::new(Phase::React, "react.shell");

    // ── Phase 4: Persist ─────────────────────────────────────────────────────────────────────────
    /// Startup profile lock, restore hydration/persistence, saved comments, window/OS persistence.
    pub const PERSIST_FLUSH: Stage = Stage::new(Phase::Persist, "persist.flush");

    /// All desktop scheduler stages in execution order.
    pub const ALL: &[Stage] = &[
        INGEST_HYDRATE, INGEST_SERVERS, INGEST_LOCAL, INGEST_DISPATCH,
        INGEST_SESSION_PRE, INGEST_PAGES, INGEST_STREAM,
        DERIVE_TIMELINE, DERIVE_SEARCH, DERIVE_COMPOSER,
        REACT_PANELS, REACT_STATUS, REACT_SHELL, PERSIST_FLUSH,
    ];
}

/// Minimum interval (seconds) between launch first-screen snapshot writes (`saved_list`,
/// `saved_catalog`, `saved_gutters`) triggered by window hide / occlusion (`Cmd+Tab`).
/// `save_on_close` and `save_on_quit` always save unconditionally.
const HIDE_SNAPSHOT_COOLDOWN_SECS: f64 = 180.0;

pub(crate) use crate::shell::tick_cadence::ParkedReadiness;
use crate::shell::tick_cadence::{
    BG_SRV_WAKE_KEY, BgServerCadence, BgServerEvent, CADENCE_WAKE_KEY, PollCadence,
    PollCadenceDecision, PollCadenceEvent, PollCadenceInput, PollMode, QuietStamp,
    SKIP_FILES_QUIET, SKIP_SLASH_IDLE, SlashPollStamp, apply_wake, capture_idle_activity,
    capture_quiet_stamp, capture_slash_stamp, files_has_pending_work, step_bg_server_cadence,
    step_poll_cadence, system_skip_flags,
};

thread_local! {
    static CURRENT_POLL_MODE: Cell<PollMode> = const { Cell::new(PollMode::Full) };
}

/// True during a `PollMode::Full` tick or outside `tick::poll`.
#[inline]
pub(crate) fn is_full_poll_mode() -> bool {
    CURRENT_POLL_MODE.get() == PollMode::Full
}

struct PollModeGuard(PollMode);

impl PollModeGuard {
    #[inline]
    fn enter(mode: PollMode) -> Self {
        Self(CURRENT_POLL_MODE.replace(mode))
    }
}

impl Drop for PollModeGuard {
    fn drop(&mut self) {
        CURRENT_POLL_MODE.set(self.0);
    }
}

/// Precomputed per-system deferral bitmasks (`2 B` per system) keyed by resolved `schedule_id`.
struct SkipPlan {
    schedule_id: u64,
    flags: Box<[u16]>,
}

/// Precomputed per-system host-span classification, allocated only while the perf monitor is open
/// and dropped as soon as `active_span_handle` returns `None`.
#[derive(Clone, Copy)]
enum SystemSpanPlan {
    Regular { span_id: HostSpanId, name: &'static str },
    Umbrella { stage: &'static str, name: &'static str },
}

struct SpanPlan {
    schedule_id: u64,
    entries: Box<[SystemSpanPlan]>,
}

/// Explicit pre-stream dock face state paired with a reusable buffer so active docks avoid
/// allocating `Option<String>` twice per streaming frame.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum DockFacePresence {
    #[default]
    Empty,
    Shown,
}

#[derive(Default)]
struct DockFaceSnap {
    state: DockFacePresence,
    buf: String,
}

impl DockFaceSnap {
    fn capture(&mut self, current: Option<&str>) {
        match current {
            Some(id) => {
                self.state = DockFacePresence::Shown;
                if self.buf != id { self.buf.clear(); self.buf.push_str(id); }
            }
            None => {
                self.state = DockFacePresence::Empty;
                if self.buf.capacity() > 0 { self.buf = String::new(); }
            }
        }
    }

    fn take_changed(&mut self, current: Option<&str>) -> bool {
        let asked = (self.state == DockFacePresence::Shown).then_some(self.buf.as_str());
        self.state = DockFacePresence::Empty;
        current != asked
    }
}

/// Per-frame tick handoff slot carrying `asked_dock_face`, explicit cadence state machines, and
/// cached scheduler plans in untracked cells (zero `Tracked` bumps per poll).
#[derive(Default)]
struct TickFrame {
    asked_dock_face: RefCell<DockFaceSnap>,
    cadence: Cell<PollCadence>,
    bg_srv_cadence: Cell<BgServerCadence>,
    slash_stamp: Cell<Option<SlashPollStamp>>,
    last_hide_save_at: Cell<Option<f64>>,
    skip_plan: Cell<Option<SkipPlan>>,
    span_plan: Cell<Option<SpanPlan>>,
}

static TICK_FRAME: opencode_kernel::Slot<TickFrame> = opencode_kernel::Slot::new();

/// True while any side/split/bottom pane divider or the left sidebar resize handle is actively dragging.
#[inline]
pub(crate) fn is_resize_dragging(s: &App) -> bool {
    s.kernel.slots.untracked(&crate::panels::SIDE).is_resizing()
        || matches!(
            Tracked::untracked(&s.gestures.sidebar_drag),
            crate::view::sidebar::Resize::Dragging(_)
        )
}

#[inline]
pub(crate) fn can_throttle(s: &App) -> bool { s.live() && !headless() && s.fixture_run.stage.is_none() }
#[inline]
fn ensure_tick_frame(s: &mut App) -> &TickFrame { s.kernel.slots.get_or_default_untracked(&TICK_FRAME) }

fn step_bg_cadence(tf: &TickFrame, event: BgServerEvent, tx: &mut Tx) -> bool {
    let mut state = tf.bg_srv_cadence.get();
    let (should_poll, wake) = step_bg_server_cadence(&mut state, event);
    tf.bg_srv_cadence.set(state);
    apply_wake(tx, BG_SRV_WAKE_KEY, wake);
    should_poll
}

/// Cadence-first precheck: returns `true` when [`BgServerCadence`] is already inside an active
/// `Throttled` (100 ms) or `Dragging` window so `servers::runtime::poll` skips O(n) parked probes.
pub(crate) fn bg_servers_in_throttle_window(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let event = BgServerEvent::Precheck {
        now,
        throttle: can_throttle(s),
        dragging: is_resize_dragging(s),
    };
    step_bg_cadence(ensure_tick_frame(s), event, tx)
}

/// Event-driven cadence for parked background server halves (`poll.bg_servers`) via
/// [`BgServerCadence`]: enters `Quiescent` and cancels `BG_SRV_WAKE_KEY` on `Idle`, arms once at
/// the earliest `DueAt`, enforces `100 ms` (10 Hz) during active stream bursts, and flushes
/// immediately on drag release or after an idle gap.
pub(crate) fn should_poll_bg_servers(
    s: &mut App,
    now: f64,
    now_inst: Instant,
    readiness: ParkedReadiness,
    tx: &mut Tx,
) -> bool {
    let event = BgServerEvent::Poll {
        now,
        now_inst,
        throttle: can_throttle(s),
        dragging: is_resize_dragging(s),
        readiness,
    };
    step_bg_cadence(ensure_tick_frame(s), event, tx)
}

/// Resets [`BgServerCadence`] and cancels any pending `BG_SRV_WAKE_KEY` when zero parked servers remain.
pub(crate) fn cancel_bg_servers_wake(s: &mut App, tx: &mut Tx) {
    if let Some(tf) = s.kernel.slots.try_untracked(&TICK_FRAME) {
        step_bg_cadence(tf, BgServerEvent::Empty, tx);
    }
}

fn step_cadence(s: &mut App, event: PollCadenceEvent, tx: &mut Tx) -> PollCadenceDecision {
    let tf = ensure_tick_frame(s);
    let mut state = tf.cadence.get();
    let decision = step_poll_cadence(&mut state, event);
    tf.cadence.set(state);
    apply_wake(tx, CADENCE_WAKE_KEY, decision.wake);
    decision
}

fn select_poll_cadence(s: &mut App, now: f64, tx: &mut Tx) -> (PollCadenceDecision, QuietStamp, SlashPollStamp) {
    let (slash_stamp, slash_pending) = capture_slash_stamp(s);
    let throttle = can_throttle(s);
    let dragging = is_resize_dragging(s);
    let input_active = tx.input_waiting() || tx.is_app_dragging();
    // `step_poll_begin` reads `stamp` only in its quiet `Active` arm; every `Full` overwrites it with `post_stamp`.
    let stamp = if throttle && !dragging && !input_active { capture_quiet_stamp(s, tx) } else { QuietStamp::default() };
    let input = PollCadenceInput {
        now, throttle, dragging, input_active, activity: capture_idle_activity(s), stamp,
    };
    let mut decision = step_cadence(s, PollCadenceEvent::Begin(input), tx);
    let skip_slash = throttle && !slash_pending && ensure_tick_frame(s).slash_stamp.get() == Some(slash_stamp);
    if decision.mode == PollMode::Quiet && !files_has_pending_work(s) {
        decision.skip_mask |= SKIP_FILES_QUIET;
    }
    if skip_slash { decision.skip_mask |= SKIP_SLASH_IDLE; }
    (decision, stamp, slash_stamp)
}

/// Records the untracked slash-command input stamp immediately after `composer_input.commands`
/// executes so later systems in the same tick (e.g. `plugin_host.poll` opening a draft) cannot
/// falsely stamp their mutated directory as already processed.
pub(crate) fn record_slash_poll_stamp(s: &mut App) {
    let (stamp, pending) = capture_slash_stamp(s);
    ensure_tick_frame(s).slash_stamp.set((!pending).then_some(stamp));
}

fn finish_poll_cadence(
    s: &mut App, now: f64, mode: PollMode, skipped_mask: u16,
    pre_stamp: QuietStamp, pre_slash: SlashPollStamp, tx: &mut Tx,
) {
    // `Drag`'s `Finished` arm ignores `post_stamp`, and `post_active_mask` only matters when `skipped_mask` is set.
    let post_stamp = if mode == PollMode::Drag { pre_stamp } else { capture_quiet_stamp(s, tx) };
    let mut post_active_mask = if skipped_mask != 0 { capture_idle_activity(s).active_gate_mask() } else { 0 };
    let (post_slash, post_slash_pending) = capture_slash_stamp(s);
    let mut recheck_now = false;
    if (skipped_mask & SKIP_SLASH_IDLE) != 0 {
        if post_slash_pending || post_slash != pre_slash {
            post_active_mask |= SKIP_SLASH_IDLE;
        }
    } else if !post_slash_pending && ensure_tick_frame(s).slash_stamp.get() != Some(post_slash) {
        // A later system mutated slash inputs after `composer_input.commands` ran: invalidate the
        // cached stamp and wake once so the next tick runs on the updated workspace/popover state.
        ensure_tick_frame(s).slash_stamp.set(None);
        recheck_now = can_throttle(s);
    }
    step_cadence(
        s,
        PollCadenceEvent::Finished { now, mode, skipped_mask, pre_stamp, post_stamp, post_active_mask, recheck_now },
        tx,
    );
}

fn take_skip_plan(s: &mut App, scheduler: &LifecycleScheduler<App>) -> SkipPlan {
    let schedule_id = scheduler.schedule_id();
    let count = scheduler.system_count();
    if let Some(plan) = ensure_tick_frame(s).skip_plan.take()
        && plan.schedule_id == schedule_id
        && plan.flags.len() == count
    {
        return plan;
    }
    let mut flags = Vec::with_capacity(count);
    for phase in Phase::ALL {
        for name in scheduler.system_names(phase) {
            flags.push(system_skip_flags(name));
        }
    }
    SkipPlan { schedule_id, flags: flags.into_boxed_slice() }
}

fn take_span_plan(s: &mut App, scheduler: &LifecycleScheduler<App>) -> SpanPlan {
    let schedule_id = scheduler.schedule_id();
    let count = scheduler.system_count();
    if let Some(plan) = ensure_tick_frame(s).span_plan.take()
        && plan.schedule_id == schedule_id
        && plan.entries.len() == count
    {
        return plan;
    }
    let mut entries = Vec::with_capacity(count);
    for phase in Phase::ALL {
        for (stage, name) in scheduler.resolved_systems(phase) {
            let entry = if matches!(name, "plugin_host.poll" | "servers.runtime") {
                SystemSpanPlan::Umbrella { stage, name }
            } else {
                SystemSpanPlan::Regular {
                    span_id: crate::shell::perf::spans::span_for_system(stage, name),
                    name,
                }
            };
            entries.push(entry);
        }
    }
    SpanPlan { schedule_id, entries: entries.into_boxed_slice() }
}

/// Freshness of the open host span's chained timestamp cursor.
#[derive(Clone, Copy)]
enum SpanCursor {
    /// Recorded immediately after the preceding runnable system or span open.
    Fresh(Instant),
    /// One or more deferred systems were skipped since the inner instant; refresh via
    /// `rune::time::now()` before starting the next runnable system so skip preemption is not
    /// billed to `topSystem`.
    Stale(Instant),
}

impl SpanCursor {
    #[inline]
    fn last_active(self) -> Instant { match self { Self::Fresh(at) | Self::Stale(at) => at } }
    #[inline]
    fn refresh(self) -> Instant { match self { Self::Fresh(at) => at, Self::Stale(_) => rune::time::now() } }
}

/// Explicit per-poll state machine for coalescing consecutive same-bucket host sub-spans.
enum SpanPhase {
    /// No span entered yet in this poll pass; probed lazily on the first runnable system.
    Unprobed,
    /// Actively collecting, between an umbrella system and the next regular span bucket.
    BetweenSpans,
    /// One host sub-span bucket currently open across consecutive systems sharing `id`.
    Open { id: HostSpanId, token: HostSpanToken, cursor: SpanCursor },
    /// Probe saw `enter_span_at == None` (outside a redraw attempt, detached, or gate disabled).
    Inactive,
}

/// Explicit per-poll stack accumulator for `topSystem` (strict-`>` first-wins), matching
/// `rune_perf_monitor`'s scratch reducer while flushing only before umbrella systems and at poll end.
#[derive(Clone, Copy)]
enum TopSystem {
    Empty,
    Pending { name: &'static str, dur: Duration },
    Flushed { dur: Duration },
}

impl TopSystem {
    #[inline]
    fn record(&mut self, name: &'static str, dur: Duration) {
        if name.is_empty() || dur.is_zero() {
            return;
        }
        let beats = match *self {
            Self::Empty => true,
            Self::Pending { dur: best, .. } | Self::Flushed { dur: best } => dur > best,
        };
        if beats {
            *self = Self::Pending { name, dur };
        }
    }
}

/// RAII host-span batcher for one `tick::poll` pass. Keeps one `HostSpanToken` open across
/// contiguous systems sharing a `HostSpanId`, chains monotonic timestamps (`1` clock read per
/// regular system instead of `2`), batches `topSystem` samples on the stack, and exits cleanly
/// on unwind.
struct SpanBatch<'a> {
    spans: &'a HostSpanHandle,
    phase: SpanPhase,
    top: TopSystem,
}

impl<'a> SpanBatch<'a> {
    #[inline]
    fn new(spans: &'a HostSpanHandle) -> Self { Self { spans, phase: SpanPhase::Unprobed, top: TopSystem::Empty } }

    /// Marks the open span cursor stale when a system is skipped (`SameFrame` / `Drag`) so the
    /// next runnable system samples a fresh `rune::time::now()` before executing.
    #[inline]
    fn note_skipped(&mut self) {
        if let SpanPhase::Open { cursor, .. } = &mut self.phase && let SpanCursor::Fresh(at) = *cursor {
            *cursor = SpanCursor::Stale(at);
        }
    }

    #[inline]
    fn flush_top(&mut self) {
        if let TopSystem::Pending { name, dur } = self.top {
            if self.spans.is_enabled() {
                self.spans.record_system_sample(name, dur);
            }
            self.top = TopSystem::Flushed { dur };
        }
    }

    #[inline]
    fn run_system<R>(&mut self, entry: SystemSpanPlan, run: impl FnOnce() -> R) -> R {
        match entry {
            SystemSpanPlan::Regular { span_id, name } => self.run_regular(span_id, name, run),
            SystemSpanPlan::Umbrella { stage, name } => self.run_umbrella(stage, name, run),
        }
    }

    /// Ensures `span_id` is the open span bucket and returns its starting monotonic cursor, or
    /// `None` if the monitor is inactive / not collecting (entering `SpanPhase::Inactive`).
    #[inline]
    fn ensure_open(&mut self, span_id: HostSpanId) -> Option<Instant> {
        if let SpanPhase::Open { id, cursor, .. } = &mut self.phase
            && *id == span_id
        {
            let at = cursor.refresh();
            *cursor = SpanCursor::Fresh(at);
            return Some(at);
        }
        match std::mem::replace(&mut self.phase, SpanPhase::Inactive) {
            SpanPhase::Inactive => None,
            prev @ (SpanPhase::Unprobed | SpanPhase::BetweenSpans) => {
                let was_unprobed = matches!(prev, SpanPhase::Unprobed);
                if !was_unprobed && !self.spans.is_enabled() {
                    return None;
                }
                let start = rune::time::now();
                let token = self.spans.enter_span_at(span_id, start)?;
                if was_unprobed { self.spans.note_poll_pass(); }
                self.phase = SpanPhase::Open { id: span_id, token, cursor: SpanCursor::Fresh(start) };
                Some(start)
            }
            SpanPhase::Open { token, cursor, .. } => {
                self.spans.exit_span_at(token, cursor.last_active());
                let enter_at = cursor.refresh();
                let next_token = self.spans.enter_span_at(span_id, enter_at)?;
                self.phase = SpanPhase::Open { id: span_id, token: next_token, cursor: SpanCursor::Fresh(enter_at) };
                Some(enter_at)
            }
        }
    }

    #[inline]
    fn run_regular<R>(&mut self, span_id: HostSpanId, name: &'static str, run: impl FnOnce() -> R) -> R {
        let Some(start) = self.ensure_open(span_id) else { return run() };
        let out = run();
        let end = rune::time::now();
        if let SpanPhase::Open { cursor, .. } = &mut self.phase { *cursor = SpanCursor::Fresh(end); }
        self.top.record(name, end.saturating_duration_since(start));
        out
    }

    #[inline]
    fn run_umbrella<R>(&mut self, stage: &'static str, name: &'static str, run: impl FnOnce() -> R) -> R {
        match std::mem::replace(&mut self.phase, SpanPhase::Inactive) {
            SpanPhase::Inactive => return run(),
            SpanPhase::Unprobed => self.spans.note_poll_pass(),
            SpanPhase::BetweenSpans => self.flush_top(),
            SpanPhase::Open { token, cursor, .. } => {
                self.spans.exit_span_at(token, cursor.last_active());
                self.flush_top();
            }
        }
        self.phase = SpanPhase::BetweenSpans;
        crate::shell::perf::spans::run_scheduled(self.spans, stage, name, run)
    }

    fn finish(&mut self) {
        if let SpanPhase::Open { token, cursor, .. } = std::mem::replace(&mut self.phase, SpanPhase::Inactive)
            && self.spans.is_enabled()
        {
            self.spans.exit_span_at(token, cursor.last_active());
        }
        self.flush_top();
    }
}

impl Drop for SpanBatch<'_> { fn drop(&mut self) { self.finish(); } }

fn run_poll_tail(s: &mut App, tx: &mut Tx, app_changed: bool) -> bool {
    crate::shell::memory_reclaim::poll(s, tx, app_changed);
    let pc = crate::shell::perf::poll(s, app_changed, tx);
    s.finish_tail_change(tx);
    crate::panels::state::flight::end_poll(s, tx);
    pc
}

fn run_poll_tail_profiled(batch: &mut SpanBatch<'_>, s: &mut App, tx: &mut Tx, app_changed: bool) -> bool {
    let tail_span = crate::shell::perf::spans::POLL_PERSIST_TAIL;
    batch.run_regular(tail_span, "memory_reclaim.poll", || {
        crate::shell::memory_reclaim::poll(s, tx, app_changed);
    });
    let pc = batch.run_regular(tail_span, "perf.poll", || {
        crate::shell::perf::poll(s, app_changed, tx)
    });
    batch.run_regular(tail_span, "poll.tail", || {
        s.finish_tail_change(tx);
        crate::panels::state::flight::end_poll(s, tx);
    });
    batch.finish();
    pc
}

impl App {
    /// Compares the current dock face against the pre-stream snapshot without allocating.
    pub(crate) fn dock_face_changed_since_stream(&self) -> bool {
        let current = self.dock_face_str();
        match self.kernel.slots.try_untracked(&TICK_FRAME) {
            Some(tf) => tf.asked_dock_face.borrow_mut().take_changed(current),
            None => current.is_some(),
        }
    }
}

/// Snapshots `dock_face`, drains live SSE/WS events and due fixture playback events, and runs
/// `stop::poll` at the exact mid-ingest boundary (`31a59a9:apps/desktop/src/main.rs`).
pub(crate) fn poll_stream(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    {
        ensure_tick_frame(s);
        let current = s.dock_face_str();
        if let Some(tf) = s.kernel.slots.try_untracked(&TICK_FRAME) {
            tf.asked_dock_face.borrow_mut().capture(current);
        }
    }
    let mut changed = incoming::poll(s, tx);
    while s.fixture_run.playback.front().is_some_and(|e| e.0 <= now + 1e-9) {
        let Some((at, ty, mut data)) = s.fixture_run.playback.pop_front() else { break };
        if ty.starts_with("session.execution.") || ty == "session.archived" {
            data["eventCreated"] = (*s.fixture_run.base_ms + (at * 1000.0) as i64).into();
        }
        // A scripted delivery names the oldest prompt of its kind, which has no id until sent.
        if let Some(kind) = Delivery::parse(&data["next"])
            && let Some(item) = s
                .inboxes
                .get(data["sessionID"].as_str().unwrap_or(""))
                .and_then(|i| i.items.iter().find(|i| i.delivery == kind))
        {
            data["inboxID"] = item.id.clone().into();
        }
        if ty.starts_with("demo.") {
            demo::apply(s, &ty, &data, tx);
            changed = true;
            continue;
        }
        if ty == "fixture.page" {
            s.show_fixture_page(data["sessionID"].as_str().unwrap_or(""), tx);
            changed = true;
            continue;
        }
        if let Some(sid) = data["sessionID"]
            .as_str()
            .filter(|sid| ty == "session.step.started" && s.route == Route::here(sid.to_string()))
        {
            s.refresh_fixture_page(sid);
        }
        changed |= s.live_event(ty, data, tx);
    }
    // The next playback event is due by the clock: the window frames then too (not only when the
    // playback thread's wake arrives, which may be a frame later), as a timer asks.
    if let Some(&(at, _, _)) = s.fixture_run.playback.front() { tx.wake_at(at); }
    changed | stop::poll(s, now, tx)
}

/// Arms queue/start timers and runs `submit::poll` right after rewind/fork/jump polls.
pub(crate) fn poll_submit(s: &mut App, tx: &mut Tx) -> bool {
    let changed = s.queue_timers(tx);
    s.start_timers(tx);
    changed | submit::poll(s, tx)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SecondClockState {
    /// No visible 1 Hz reader; `tick::poll` skips `NOW_SECOND` writes so idle frames and scroll
    /// ticks never bump `Tracked` or `global_epoch` once per second.
    #[default]
    Idle,
    /// Actively publishing whole seconds for visible 1 Hz readers.
    Active { sec: i64 },
}

enum SecondClockTransition {
    Noop,
    Publish { sec: i64 },
    SettleIdle,
}

#[inline]
const fn step_second_clock(state: SecondClockState, observed_sec: Option<i64>, sec: i64) -> SecondClockTransition {
    match (state, observed_sec) {
        (SecondClockState::Idle, None) => SecondClockTransition::Noop,
        (SecondClockState::Idle, Some(read_sec)) if read_sec == sec => SecondClockTransition::Noop,
        (SecondClockState::Idle, Some(_)) => SecondClockTransition::Publish { sec },
        (SecondClockState::Active { sec: prev }, _) if prev == sec => SecondClockTransition::Noop,
        (SecondClockState::Active { .. }, Some(_)) => SecondClockTransition::Publish { sec },
        (SecondClockState::Active { .. }, None) => SecondClockTransition::SettleIdle,
    }
}

#[derive(Default)]
pub(crate) struct SecondClock {
    state: SecondClockState,
    observed_sec: std::cell::Cell<Option<i64>>,
}

pub(crate) static NOW_MINUTE: opencode_kernel::Slot<Option<i64>> = opencode_kernel::Slot::new();
pub(crate) static NOW_SECOND: opencode_kernel::Slot<SecondClock> = opencode_kernel::Slot::new();

impl App {
    /// Wall clock floored to the current minute (epoch ms), tracked on `NOW_MINUTE` so relative-age
    /// labels in `"sidebar-contents"` and `"timeline-fade"` rebuild once a minute instead of 60 Hz.
    pub(crate) fn now_minute_ms(&self) -> i64 {
        match *self.kernel.slots.get(&NOW_MINUTE) {
            Some(min) => min * 60_000,
            None => self.now_ms.div_euclid(60_000) * 60_000,
        }
    }

    /// Wall clock floored to the current second (epoch ms), tracked on `NOW_SECOND` for 1 Hz
    /// countdowns and elapsed labels. Reading arms 1 Hz updates until no rendered region reads it;
    /// this read schedules no wakes.
    pub(crate) fn now_second_ms(&self) -> i64 {
        let clock = self.kernel.slots.get(&NOW_SECOND);
        let sec = match clock.state {
            SecondClockState::Active { sec } => sec,
            SecondClockState::Idle => self.now_ms.div_euclid(1_000),
        };
        clock.observed_sec.set(Some(sec));
        sec * 1_000
    }
}

pub(crate) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(feature = "frame-profile")]
    let _profile = crate::tab_profile::scope("poll");
    session_view::scroller::set_device_scale(windows::view_scale(s));
    // Raw snapshots: a timer/worker wake alone must not invalidate every clock reader.
    *s.clock = now;
    s.sync_history();
    let now_ms = if s.live() { wall_ms() } else { *s.fixture_run.base_ms + (now * 1000.0) as i64 };
    *s.now_ms = now_ms;
    // Advance minute clock independently; only bump `NOW_SECOND` when a visible region has
    // subscribed to 1 Hz updates. Visible-run subscribers own their 1 Hz wake.
    let sec = now_ms.div_euclid(1_000);
    let min = sec.div_euclid(60);
    if *s.kernel.slots.untracked(&NOW_MINUTE) != Some(min) {
        *s.kernel.slots.get_mut(&NOW_MINUTE) = Some(min);
    }
    let next_sec = match {
        let clock = s.kernel.slots.untracked(&NOW_SECOND);
        step_second_clock(clock.state, clock.observed_sec.get(), sec)
    } {
        SecondClockTransition::Noop => None,
        SecondClockTransition::Publish { sec } => Some((SecondClockState::Active { sec }, true)),
        SecondClockTransition::SettleIdle => Some((SecondClockState::Idle, false)),
    };
    let second_ticked = if let Some((state, published)) = next_sec {
        let slot = s.kernel.slots.get_mut(&NOW_SECOND);
        slot.state = state;
        slot.observed_sec.set(None);
        published
    } else {
        false
    };
    demo::poll(s);
    // The morph loop is for watching: the composer it lands on doesn't take the keys.
    if s.fixture_run.stage.is_some_and(|st| st.watch()) { s.composer.focused = false; }
    let (decision, pre_stamp, pre_slash) = select_poll_cadence(s, now, tx);
    let poll_mode_guard = PollModeGuard::enter(decision.mode);
    let skip_mask = decision.skip_mask;
    let scheduler = s.kernel.scheduler.clone();
    fn is_skipped(plan: Option<&SkipPlan>, idx: usize, mask: u16) -> bool {
        plan.and_then(|sp| sp.flags.get(idx)).is_some_and(|&f| (f & mask) != 0)
    }
    let skip_plan = (skip_mask != 0).then(|| take_skip_plan(s, &scheduler));
    let (app_changed, perf_changed) = if let Some(ref spans) = crate::shell::perf::active_span_handle(s) {
        let span_plan = take_span_plan(s, &scheduler);
        let mut batch = SpanBatch::new(spans);
        let app_changed = scheduler.run_all_indexed(s, now, tx, &mut |idx, s, now, tx, run| {
            if is_skipped(skip_plan.as_ref(), idx, skip_mask) {
                batch.note_skipped();
                return false;
            }
            match span_plan.entries.get(idx).copied() {
                Some(entry) => batch.run_system(entry, || run(s, now, tx)),
                None => run(s, now, tx),
            }
        });
        let perf_changed = run_poll_tail_profiled(&mut batch, s, tx, app_changed);
        if spans.is_enabled() { ensure_tick_frame(s).span_plan.set(Some(span_plan)); }
        (app_changed, perf_changed)
    } else {
        // Release cached span metadata immediately when no perf monitor is active.
        drop(ensure_tick_frame(s).span_plan.take());
        let app_changed = if skip_plan.is_some() {
            scheduler.run_all_indexed(s, now, tx, &mut |idx, s, now, tx, run| {
                !is_skipped(skip_plan.as_ref(), idx, skip_mask) && run(s, now, tx)
            })
        } else {
            scheduler.run_all(s, now, tx)
        };
        (app_changed, run_poll_tail(s, tx, app_changed))
    };
    if let Some(sp) = skip_plan { ensure_tick_frame(s).skip_plan.set(Some(sp)); }
    drop(poll_mode_guard);
    finish_poll_cadence(s, now, decision.mode, skip_mask, pre_stamp, pre_slash, tx);
    if app_changed || second_ticked {
        return true;
    }
    perf_changed && !crate::plugin_host::invalidate_perf_window_slots(s, tx)
}

pub(crate) fn setup(s: &mut App, waker: Waker) {
    *s.waker = Some(waker.clone());
    storage::on_ready(waker.clone());
    // The outbox was opened before the window had a waker: its stored prompts wake it when they're in.
    s.listen_outbox();
    windows::peer::set_waker(s, waker.clone());
    s.appearance_state.icons.set_waker(waker.clone());
    s.turn_diffs.set_waker(waker.clone());
    s.kernel.slots.get(&crate::app::MATH).set_waker(waker.clone());
    s.appearance_state.icons.set_sync(headless());
    s.setup_browser(waker.clone());
    rune::marks::mark("browser.setup");
    // Only the plugins this launch's first screen shows start before its first frame (`first_screen`).
    telemetry::startup("launch.plugins", || plugin_host::setup(s, waker.clone()));
    rune::marks::mark("plugins.started");
    let scheduler = s.kernel.scheduler.clone();
    scheduler.run_setup(s, waker);
    if !s.fixture_run.playback.is_empty() { s.wake_at_playback(); }
    launch::setup(s);
}

fn hide_snapshot_due(s: &mut App, now: f64) -> bool {
    let tf = ensure_tick_frame(s);
    if tf.last_hide_save_at.get().is_some_and(|prev| now >= prev && now - prev < HIDE_SNAPSHOT_COOLDOWN_SECS) {
        return false;
    }
    tf.last_hide_save_at.set(Some(now));
    true
}

/// A window shown or hidden: hidden flushes restore/draft state asynchronously (obeying
/// [`HIDE_SNAPSHOT_COOLDOWN_SECS`] and skipping forced mid-turn preview rewrites); `wasm32` also runs full rest.
pub(crate) fn visibility(s: &mut App, shown: bool, tx: &mut Tx) {
    let scheduler = s.kernel.scheduler.clone();
    scheduler.run_visibility(s, shown, tx);
    if !shown && s.persists() {
        s.flush_pending_placement(tx);
        let _ = s.show_draft();
        let _ = s.hydrate_restore();
        s.poll_restore(true);
        s.poll_preview(false);
        if hide_snapshot_due(s, *s.clock) {
            launch::saved_list::save(s);
            launch::saved_catalog::save(s);
            launch::saved_gutters::save(s);
        }
        storage::flush(opencode_storage::FlushReason::Hide, false);
    }
    #[cfg(target_arch = "wasm32")]
    if !shown {
        crate::shell::memory_reclaim::rest_all(s, tx);
    }
}
