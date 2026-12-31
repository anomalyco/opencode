//! Four-phase per-frame tick (`poll`), declared scheduler stages (`stage`), one-time window
//! `setup`, and `visibility` lifecycle hooks.
//!
//! Decoupled feature and subsystem polls run through `s.kernel.scheduler` in explicit phases
//! (`Ingest`, `Derive`, `React`, `Persist`), ordered by declared [`stage`] barriers and explicit
//! `after` edges independently of feature registration order.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use opencode_kernel::{LifecycleScheduler, Phase, Stage};
use opencode_kit::model::Delivery;
use rune::time::Instant;
use rune::{Tracked, Tx, Waker};
use crate::shell::perf::spans::{HostSpanHandle, HostSpanId, HostSpanToken};

use crate::{
    App, Route, demo, headless, incoming, launch, plugin_host, stop, storage, submit, telemetry,
    windows,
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

pub(crate) use crate::shell::tick_cadence::{NOW_MINUTE, NOW_SECOND, ParkedReadiness};
use crate::shell::tick_cadence::{
    BG_SRV_WAKE_KEY, BgServerCadence, BgServerEvent, CadenceCells, CadencePreSnap, CadenceWake,
    DockFaceSnap, FastExitState, PollCadenceDecision, PollMode, PreambleCache,
    QUIET_DYNAMIC_CLEAR_MASK, WakeEffect, apply_wake, capture_bg_ui_stamp,
    ensure_wrapped_inbox_wake as wrap_inbox_wake, run_preamble, step_bg_server_cadence,
    sync_preamble, system_skip_flags, try_certify_fast_exit, try_fast_exit, wakers_current,
    want_wake,
};

thread_local! {
    static CURRENT_POLL_MODE: Cell<PollMode> = const { Cell::new(PollMode::Full) };
    static CURRENT_INTERACTIVE_FRAME: Cell<bool> = const { Cell::new(false) };
    static CURRENT_SCROLL_OR_DRAG: Cell<bool> = const { Cell::new(false) };
    static CURRENT_FRAME_CHANGED: Cell<bool> = const { Cell::new(false) };
}

/// True during a `PollMode::Full` tick or outside `tick::poll`.
#[inline]
pub(crate) fn is_full_poll_mode() -> bool {
    CURRENT_POLL_MODE.get() == PollMode::Full
}

/// True during `PollMode::{Quiet, Drag, SameFrame}`, scroll-inertia runs crossing an `80 ms`
/// `Full` flush, or active timeline animations (streaming, drip, folds, splash, climbing, media).
#[inline]
pub(crate) fn is_scroll_or_anim_active() -> bool {
    CURRENT_INTERACTIVE_FRAME.get()
}

/// True when the current tick is actively scrolling/animating or an earlier scheduler stage
/// already mutated UI state on this frame (`restore.persist` defers its flush off active frames).
#[inline]
pub(crate) fn is_persist_frame_busy() -> bool {
    CURRENT_INTERACTIVE_FRAME.get() || CURRENT_FRAME_CHANGED.get()
}

/// True during `PollMode::{Quiet, Drag, SameFrame}` or scroll-inertia runs crossing an `80 ms`
/// `Full` flush (excludes `TimelineQuiet`'s unbounded running/pending/request/lightbox flags).
#[inline]
pub(crate) fn is_scroll_or_drag_active() -> bool {
    CURRENT_SCROLL_OR_DRAG.get()
}

/// True when an earlier scheduler stage already mutated UI state on the current frame or the
/// tick is `PollMode::{Drag, SameFrame}` (excludes pure `PollMode::Quiet` timer wakes with zero
/// state changes so short-horizon deferrals flush on their first due wake).
#[inline]
pub(crate) fn is_current_frame_actively_busy() -> bool {
    CURRENT_FRAME_CHANGED.get()
        || matches!(
            CURRENT_POLL_MODE.get(),
            PollMode::Drag | PollMode::SameFrame
        )
}

struct PollModeGuard(PollMode, bool, bool, bool);

impl PollModeGuard {
    #[inline]
    fn enter(mode: PollMode, interactive: bool, scroll_or_drag: bool) -> Self {
        Self(
            CURRENT_POLL_MODE.replace(mode),
            CURRENT_INTERACTIVE_FRAME.replace(interactive),
            CURRENT_SCROLL_OR_DRAG.replace(scroll_or_drag),
            CURRENT_FRAME_CHANGED.replace(false),
        )
    }
}

impl Drop for PollModeGuard {
    fn drop(&mut self) {
        CURRENT_POLL_MODE.set(self.0);
        CURRENT_INTERACTIVE_FRAME.set(self.1);
        CURRENT_SCROLL_OR_DRAG.set(self.2);
        CURRENT_FRAME_CHANGED.set(self.3);
    }
}

/// Precomputed per-system deferral bitmasks (`4 B` per system) keyed by resolved `schedule_id`.
struct SkipPlan { schedule_id: u64, flags: Box<[u64]>, fast_exit_ok: bool }

/// Precomputed per-system host-span classification, allocated only while the perf monitor is open
/// and dropped as soon as `active_span_handle` returns `None`.
#[derive(Clone, Copy)]
enum SystemSpanPlan {
    Regular { span_id: HostSpanId, name: &'static str },
    Umbrella { span_id: HostSpanId, stage: &'static str, name: &'static str },
}

struct SpanPlan {
    schedule_id: u64,
    entries: Box<[SystemSpanPlan]>,
}

/// Per-frame tick handoff slot carrying `asked_dock_face`, explicit cadence state machines, and
/// cached scheduler plans in untracked cells (zero `Tracked` bumps per poll).
#[derive(Default)]
struct TickFrame {
    asked_dock_face: RefCell<DockFaceSnap>,
    preamble: Cell<PreambleCache>,
    cadence: CadenceCells,
    fast_exit: Cell<FastExitState>,
    bg_srv_cadence: Cell<BgServerCadence>,
    stop_wake: Cell<CadenceWake>,
    parked_wake_seq: Arc<AtomicU64>,
    host_inbox_mail_seq: Arc<AtomicU64>,
    last_hide_save_at: Cell<Option<f64>>,
    skip_plan: Cell<Option<SkipPlan>>,
    span_plan: Cell<Option<SpanPlan>>,
}

static TICK_FRAME: opencode_kernel::Slot<TickFrame> = opencode_kernel::Slot::new();

#[inline]
pub(crate) fn is_resize_dragging(s: &App) -> bool {
    s.kernel.slots.untracked(&crate::panels::SIDE).is_resizing()
        || matches!(Tracked::untracked(&s.gestures.sidebar_drag), crate::view::sidebar::Resize::Dragging(_))
}

#[inline]
pub(crate) fn can_throttle(s: &App) -> bool { s.live() && !headless() && s.fixture_run.stage.is_none() }
#[inline]
fn ensure_tick_frame(s: &mut App) -> &TickFrame { s.kernel.slots.get_or_default_untracked(&TICK_FRAME) }

#[inline]
pub(crate) fn parked_wake_seq(s: &App) -> u64 {
    s.kernel.slots.try_untracked(&TICK_FRAME).map_or(0, |tf| tf.parked_wake_seq.load(Ordering::Acquire))
}

pub(crate) fn ensure_wrapped_inbox_wake(s: &mut App) {
    let tf = ensure_tick_frame(s);
    let mut pre = tf.preamble.get();
    let seq = Arc::clone(&tf.parked_wake_seq);
    wrap_inbox_wake(&mut pre, s, &seq);
    s.kernel.slots.untracked(&TICK_FRAME).preamble.set(pre);
}

fn step_bg_cadence(tf: &TickFrame, event: BgServerEvent, tx: &mut Tx) -> bool {
    let mut state = tf.bg_srv_cadence.get();
    let (should_poll, wake) = step_bg_server_cadence(&mut state, event);
    tf.bg_srv_cadence.set(state);
    apply_wake(tx, BG_SRV_WAKE_KEY, wake);
    should_poll
}

/// Cadence-first precheck: skips O(n) parked probes inside `Throttled`, `Dragging`, or clean `Quiescent`.
pub(crate) fn bg_servers_in_throttle_window(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let (throttle, dragging, ui_stamp) = (can_throttle(s), is_resize_dragging(s), capture_bg_ui_stamp(s));
    let tf = ensure_tick_frame(s);
    let event = BgServerEvent::Precheck {
        now, throttle, dragging, wake_seq: tf.parked_wake_seq.load(Ordering::Acquire), ui_stamp,
    };
    step_bg_cadence(tf, event, tx)
}

pub(crate) fn should_poll_bg_servers(
    s: &mut App, now: f64, now_inst: Instant, readiness: ParkedReadiness, wake_seq: u64, tx: &mut Tx,
) -> bool {
    let (throttle, dragging, ui_stamp) = (can_throttle(s), is_resize_dragging(s), capture_bg_ui_stamp(s));
    let event = BgServerEvent::Poll { now, now_inst, throttle, dragging, readiness, wake_seq, ui_stamp };
    step_bg_cadence(ensure_tick_frame(s), event, tx)
}

/// ReadyNow masked future deadlines even on halves that didn't drain.
/// Read all parked stops after restoring the active server: a successful
/// interrupt reply can leave us waiting for an execution end that never comes.
pub(crate) fn rearm_parked_stops(s: &App, tx: &mut Tx) {
    if let Some(wait) = s.checkout.parked_stop_timeout(*s.now_ms) {
        let event = BgServerEvent::AfterDrain { due: tx.clock() + wait };
        step_bg_cadence(s.kernel.slots.untracked(&TICK_FRAME), event, tx);
    }
}

pub(crate) fn cancel_bg_servers_wake(s: &mut App, tx: &mut Tx) {
    if let Some(tf) = s.kernel.slots.try_untracked(&TICK_FRAME) {
        step_bg_cadence(tf, BgServerEvent::Empty, tx);
    }
}

pub(crate) fn note_bg_server_stream_backlog(s: &mut App, tx: &mut Tx) {
    if !can_throttle(s) { tx.wake_after(Duration::ZERO); return; }
    let event = BgServerEvent::Deferred { now: *s.clock, throttle: true, dragging: is_resize_dragging(s) };
    step_bg_cadence(ensure_tick_frame(s), event, tx);
}

fn select_poll_cadence(s: &App, tf: &TickFrame, now: f64, tx: &mut Tx) -> (PollCadenceDecision, CadencePreSnap) {
    let (throttle, dragging) = (can_throttle(s), is_resize_dragging(s));
    let bg = tf.bg_srv_cadence.get();
    let bseq = tf.host_inbox_mail_seq.load(Ordering::Acquire);
    let pseq = tf.parked_wake_seq.load(Ordering::Acquire);
    tf.cadence.begin(s, now, throttle, dragging, bg, bseq, pseq, tx)
}

pub(crate) fn record_slash_poll_stamp(s: &mut App) {
    ensure_tick_frame(s);
    s.kernel.slots.untracked(&TICK_FRAME).cadence.record_slash(s);
}

pub(crate) fn record_line_reveal_poll_stamp(s: &mut App, tx: &Tx) {
    ensure_tick_frame(s);
    s.kernel.slots.untracked(&TICK_FRAME).cadence.record_line_reveal(s, tx);
}

fn finish_poll_cadence(
    s: &App, tf: &TickFrame, now: f64, decision: PollCadenceDecision, pre: CadencePreSnap, app_changed: bool, tx: &mut Tx,
) {
    let throttle = can_throttle(s);
    let bg = tf.bg_srv_cadence.get();
    let bseq = tf.host_inbox_mail_seq.load(Ordering::Acquire);
    let pseq = tf.parked_wake_seq.load(Ordering::Acquire);
    tf.cadence.finish(s, now, throttle, decision, pre, app_changed, bg, bseq, pseq, tx);
    if crate::notifications::has_ready_wait(s) { tf.cadence.request_full_recheck(now, tx); }
}

fn take_skip_plan(tf: &TickFrame, scheduler: &LifecycleScheduler<App>) -> SkipPlan {
    let schedule_id = scheduler.schedule_id();
    let count = scheduler.system_count();
    if let Some(plan) = tf.skip_plan.take()
        && plan.schedule_id == schedule_id
        && plan.flags.len() == count
    {
        return plan;
    }
    let (mut flags, mut fast_exit_ok) = (Vec::with_capacity(count), true);
    for phase in Phase::ALL {
        for name in scheduler.system_names(phase) {
            let f = system_skip_flags(name);
            fast_exit_ok &= crate::shell::tick_cadence::is_fast_exit_covered_system(name, f);
            flags.push(f);
        }
    }
    SkipPlan { schedule_id, flags: flags.into_boxed_slice(), fast_exit_ok }
}

fn take_span_plan(tf: &TickFrame, scheduler: &LifecycleScheduler<App>) -> SpanPlan {
    let schedule_id = scheduler.schedule_id();
    let count = scheduler.system_count();
    if let Some(plan) = tf.span_plan.take()
        && plan.schedule_id == schedule_id
        && plan.entries.len() == count
    {
        return plan;
    }
    let mut entries = Vec::with_capacity(count);
    for phase in Phase::ALL {
        for (stage, name) in scheduler.resolved_systems(phase) {
            let span_id = crate::shell::perf::spans::span_for_system(stage, name);
            let entry = if matches!(name, "plugin_host.poll" | "servers.background") {
                SystemSpanPlan::Umbrella { span_id, stage, name }
            } else {
                SystemSpanPlan::Regular { span_id, name }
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
    /// No span entered yet in this poll pass; probed on `begin_poll`.
    Unprobed,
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

    /// Opens the initial poll host span (`POLL_INGEST_OTHER`) before clocks and cadence selection
    /// so pre-scheduler overhead is covered continuously without leaving an unattributed gap.
    #[inline]
    fn begin_poll(&mut self, span_id: HostSpanId) { let _ = self.ensure_open(span_id); }

    /// Attributes the completed preamble section as a `topSystem` candidate while keeping the
    /// active span open and advancing the chained cursor for the first scheduled system.
    #[inline]
    fn finish_section(&mut self, name: &'static str) {
        if let SpanPhase::Open { cursor, .. } = &mut self.phase {
            let start = cursor.last_active();
            let end = rune::time::now();
            *cursor = SpanCursor::Fresh(end);
            self.top.record(name, end.saturating_duration_since(start));
        }
    }

    /// Marks the open span cursor stale when a system is skipped (`SameFrame` / `Drag`) or enters
    /// nested spans so the next transition or runnable system refreshes via `rune::time::now()`.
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
            SystemSpanPlan::Umbrella { span_id, stage, name } => self.run_umbrella(span_id, stage, name, run),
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
            SpanPhase::Unprobed => {
                let start = rune::time::now();
                let token = self.spans.enter_span_at(span_id, start)?;
                self.spans.note_poll_pass();
                self.phase = SpanPhase::Open { id: span_id, token, cursor: SpanCursor::Fresh(start) };
                Some(start)
            }
            SpanPhase::Open { token, cursor, .. } => {
                let transition_at = cursor.refresh();
                self.spans.exit_span_at(token, transition_at);
                let next_token = self.spans.enter_span_at(span_id, transition_at)?;
                self.phase = SpanPhase::Open { id: span_id, token: next_token, cursor: SpanCursor::Fresh(transition_at) };
                Some(transition_at)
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
    fn run_umbrella<R>(&mut self, span_id: HostSpanId, stage: &'static str, name: &'static str, run: impl FnOnce() -> R) -> R {
        self.flush_top();
        if self.ensure_open(span_id).is_none() {
            return run();
        }
        // Mark cursor stale before inner spans run so follow-up transitions and unwind drops
        // refresh via `rune::time::now()` (>= any inner span exit timestamp).
        self.note_skipped();
        crate::shell::perf::spans::run_scheduled(self.spans, stage, name, run)
    }

    fn finish(&mut self) {
        if let SpanPhase::Open { token, cursor, .. } = std::mem::replace(&mut self.phase, SpanPhase::Inactive)
            && self.spans.is_enabled()
        {
            self.spans.exit_span_at(token, cursor.refresh());
        }
        self.flush_top();
    }
}

impl Drop for SpanBatch<'_> { fn drop(&mut self) { self.finish(); } }

fn end_poll(s: &mut App, tx: &mut Tx) {
    incoming::flush_resync_sound(s);
    s.finish_tail_change(tx);
    crate::panels::state::flight::end_poll(s, tx);
    crate::view::sidebar::end_poll(s, tx);
}

fn run_poll_tail(s: &mut App, tx: &mut Tx, app_changed: bool) -> bool {
    crate::shell::memory_reclaim::poll(s, tx, app_changed);
    let pc = crate::shell::perf::poll(s, app_changed, tx);
    end_poll(s, tx);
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
    batch.run_regular(tail_span, "poll.tail", || end_poll(s, tx));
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
    changed |= stop::poll(s);
    // Parked servers use parked_readiness and rearm_parked_stops after a drain.
    // Only the active server owns this key. Release it on confirmation,
    // failure or resume instead of waking once more five seconds after Esc.
    const STOP_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x5354_4f50_504f_4c4c);
    let next = Tracked::untracked(&s.stops).next_timeout(*s.now_ms);
    let want = next.map_or(WakeEffect::Cancel, |wait| WakeEffect::At(tx.clock() + wait));
    let wake = &s.kernel.slots.untracked(&TICK_FRAME).stop_wake;
    let mut armed = wake.get();
    apply_wake(tx, STOP_WAKE_KEY, want_wake(&mut armed, want));
    wake.set(armed);
    changed
}

/// Arms queue/start timers and runs `submit::poll` right after rewind/fork/jump polls.
pub(crate) fn poll_submit(s: &mut App, tx: &mut Tx) -> bool {
    let changed = s.queue_timers(tx);
    s.start_timers(tx);
    changed | submit::poll(s, tx)
}

pub(crate) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(feature = "frame-profile")]
    let _profile = crate::tab_profile::scope("poll");
    let pre_init = if let Some(tf) = s.kernel.slots.try_untracked(&TICK_FRAME) {
        if let Some(hit) = try_fast_exit(s, now, tx, &tf.fast_exit, &tf.parked_wake_seq, &tf.host_inbox_mail_seq, &tf.cadence) {
            *s.clock = now; *s.now_ms = hit.now_ms; session_view::scroller::set_device_scale(hit.device_scale);
            return hit.redraw;
        }
        Some(tf.preamble.get())
    } else {
        None
    };
    let spans = crate::shell::perf::active_span_handle(s);
    let mut batch = spans.as_ref().map(SpanBatch::new);
    if let Some(b) = batch.as_mut() { b.begin_poll(crate::shell::perf::spans::POLL_INGEST_OTHER); }
    let (pre_cache, second_ticked) = {
        let mut pre = pre_init.unwrap_or_else(|| ensure_tick_frame(s).preamble.get());
        let ticked = if wakers_current(pre, s) { sync_preamble(&mut pre, s, now, tx) }
        else { let tf = s.kernel.slots.untracked(&TICK_FRAME); let (p, b) = (Arc::clone(&tf.parked_wake_seq), Arc::clone(&tf.host_inbox_mail_seq)); run_preamble(&mut pre, s, now, tx, &p, &b) };
        (pre, ticked)
    };
    let scheduler = s.kernel.scheduler.clone();
    let (decision, pre, skip_plan, span_plan) = {
        let tf = s.kernel.slots.untracked(&TICK_FRAME);
        tf.preamble.set(pre_cache);
        let (decision, pre) = select_poll_cadence(s, tf, now, tx);
        let skip_plan = (decision.skip_mask != 0).then(|| take_skip_plan(tf, &scheduler));
        let span_plan = if batch.is_some() { Some(take_span_plan(tf, &scheduler)) } else { drop(tf.span_plan.take()); None };
        (decision, pre, skip_plan, span_plan)
    };
    let poll_mode_guard = PollModeGuard::enter(decision.mode, decision.interactive_frame, decision.scroll_or_drag);
    let mut active_skip_mask = decision.skip_mask;
    #[inline]
    fn is_skipped(s: &App, plan: Option<&SkipPlan>, idx: usize, mask: u64) -> bool {
        plan.and_then(|sp| sp.flags.get(idx))
            .is_some_and(|&f| crate::shell::tick_cadence::should_skip_system(s, f, mask))
    }
    incoming::begin_frame_slice(s, now);
    let (mut app_changed, perf_changed, restore_span) = if let (Some(b), Some(span_plan)) = (batch.as_mut(), span_plan) {
        b.finish_section("poll.cadence");
        let app_changed = scheduler.run_all_indexed(s, now, tx, &mut |idx, s, now, tx, run| {
            if crate::updater::handoff_quit() || is_skipped(s, skip_plan.as_ref(), idx, active_skip_mask) {
                b.note_skipped();
                return false;
            }
            let changed = match span_plan.entries.get(idx).copied() {
                Some(entry) => b.run_system(entry, || run(s, now, tx)),
                None => run(s, now, tx),
            };
            if changed { active_skip_mask &= !QUIET_DYNAMIC_CLEAR_MASK; CURRENT_FRAME_CHANGED.set(true); }
            changed
        });
        let perf_changed = !crate::updater::handoff_quit() && run_poll_tail_profiled(b, s, tx, app_changed);
        let restore = spans.as_ref().is_some_and(HostSpanHandle::is_enabled).then_some(span_plan);
        (app_changed, perf_changed, restore)
    } else {
        let app_changed = if skip_plan.is_some() {
            scheduler.run_all_indexed(s, now, tx, &mut |idx, s, now, tx, run| {
                if crate::updater::handoff_quit() || is_skipped(s, skip_plan.as_ref(), idx, active_skip_mask) { return false; }
                let changed = run(s, now, tx);
                if changed { active_skip_mask &= !QUIET_DYNAMIC_CLEAR_MASK; CURRENT_FRAME_CHANGED.set(true); }
                changed
            })
        } else {
            scheduler.run_all_indexed(s, now, tx, &mut |_, s, now, tx, run| {
                if crate::updater::handoff_quit() { return false; }
                let changed = run(s, now, tx);
                if changed { CURRENT_FRAME_CHANGED.set(true); }
                changed
            })
        };
        (app_changed, !crate::updater::handoff_quit() && run_poll_tail(s, tx, app_changed), None)
    };
    let quitting = crate::updater::handoff_quit();
    // Run outside quiet-scroll `skip_mask` (O(1) when `mounted == 0`) without short-circuiting
    // so sticky-fade crossings never wait on `SKIP_TIMELINE_QUIET` (80 ms) or get skipped when
    // another system already set `app_changed = true`.
    if !quitting { app_changed |= crate::view::pose::poll_timeline(s, now, tx); }
    let fast_exit_ok = skip_plan.as_ref().is_some_and(|sp| sp.fast_exit_ok);
    let tf = s.kernel.slots.untracked(&TICK_FRAME);
    if let Some(sp) = skip_plan { tf.skip_plan.set(Some(sp)); }
    if let Some(sp) = restore_span { tf.span_plan.set(Some(sp)); }
    drop(poll_mode_guard);
    if quitting { if let Some(b) = batch.as_mut() { b.finish(); } return app_changed; }
    let tail_span = crate::shell::perf::spans::POLL_PERSIST_TAIL;
    if let Some(b) = batch.as_mut() {
        b.run_regular(tail_span, "poll.cadence_finish", || finish_poll_cadence(s, tf, now, decision, pre, app_changed, tx));
    } else {
        finish_poll_cadence(s, tf, now, decision, pre, app_changed, tx);
    }
    if app_changed || second_ticked {
        if let Some(b) = batch.as_mut() { b.finish(); }
        return true;
    }
    if !perf_changed {
        if fast_exit_ok {
            let (pseq, bseq) = (tf.parked_wake_seq.load(Ordering::Acquire), tf.host_inbox_mail_seq.load(Ordering::Acquire));
            tf.fast_exit.set(try_certify_fast_exit(s, now, tx, tf.preamble.get(), &tf.cadence, pseq, bseq));
        }
        if let Some(b) = batch.as_mut() { b.finish(); }
        return false;
    }
    if let Some(b) = batch.as_mut() {
        let redraw = b.run_regular(tail_span, "perf.invalidate", || !crate::plugin_host::invalidate_perf_window_slots(s, tx));
        b.finish();
        return redraw;
    }
    !crate::plugin_host::invalidate_perf_window_slots(s, tx)
}

pub(crate) fn setup(s: &mut App, waker: Waker) {
    let tf = ensure_tick_frame(s);
    let (pseq, bseq) = (Arc::clone(&tf.parked_wake_seq), Arc::clone(&tf.host_inbox_mail_seq));
    let waker: Waker = Arc::new(move || {
        pseq.fetch_add(1, Ordering::Release);
        bseq.fetch_add(1, Ordering::Release);
        waker();
    });
    *s.waker = Some(waker.clone());
    storage::on_ready(waker.clone());
    s.listen_outbox();
    windows::peer::set_waker(s, waker.clone());
    s.appearance_state.icons.set_waker(waker.clone());
    s.turn_diffs.set_waker(waker.clone());
    s.kernel.slots.get(&crate::app::MATH).set_waker(waker.clone());
    s.appearance_state.icons.set_sync(headless());
    s.setup_browser(waker.clone());
    rune::marks::mark("browser.setup");
    launch::setup(s);
    telemetry::startup("launch.plugins", || plugin_host::setup(s, waker.clone()));
    rune::marks::mark("plugins.started");
    let scheduler = s.kernel.scheduler.clone();
    scheduler.run_setup(s, waker);
    if !s.fixture_run.playback.is_empty() { s.wake_at_playback(); }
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
    if let Some(tf) = s.kernel.slots.try_untracked(&TICK_FRAME) { tf.fast_exit.set(FastExitState::Uncertified); }
    incoming::on_visibility(s, shown, tx);
    crate::servers::health::on_visibility(s, shown, tx);
    let scheduler = s.kernel.scheduler.clone();
    scheduler.run_visibility(s, shown, tx);
    if shown {
        crate::rune_mcp::on_active(s);
    } else if s.persists() {
        s.flush_pending_placement(tx);
        let _ = s.show_draft();
        let _ = s.hydrate_restore();
        s.poll_restore(true);
        s.poll_preview(false);
        if hide_snapshot_due(s, *s.clock) {
            launch::saved::save(s);
        }
        storage::flush(opencode_storage::FlushReason::Hide, false);
    }
    #[cfg(target_arch = "wasm32")]
    if shown {
        crate::shell::memory_reclaim::resume_visible(s, tx);
    } else {
        crate::shell::memory_reclaim::rest_all(s, tx);
    }
}
