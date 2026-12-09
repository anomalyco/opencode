//! Four-phase per-frame tick (`poll`), declared scheduler stages (`stage`), one-time window
//! `setup`, and `visibility` lifecycle hooks.
//!
//! Decoupled feature and subsystem polls run through `s.kernel.scheduler` in explicit phases
//! (`Ingest`, `Derive`, `React`, `Persist`), ordered by declared [`stage`] barriers and explicit
//! `after` edges independently of feature registration order.

use std::cell::Cell;
use std::time::Duration;

use opencode_kernel::{LifecycleScheduler, Phase, Stage};
use opencode_kit::model::Delivery;
use rune::time::Instant;
use rune::{Tx, Waker};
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
        INGEST_HYDRATE,
        INGEST_SERVERS,
        INGEST_LOCAL,
        INGEST_DISPATCH,
        INGEST_SESSION_PRE,
        INGEST_PAGES,
        INGEST_STREAM,
        DERIVE_TIMELINE,
        DERIVE_SEARCH,
        DERIVE_COMPOSER,
        REACT_PANELS,
        REACT_STATUS,
        REACT_SHELL,
        PERSIST_FLUSH,
    ];
}

/// Maximum interval (seconds) between full background system polls while a pane or sidebar
/// resize handle is actively dragged so long drags never starve deferred polls.
const DRAG_BG_INTERVAL_SECS: f64 = 0.10;
/// Trailing single-shot flush delay (seconds) armed only when a same-clock follow-up poll
/// (`now.to_bits() == prev.to_bits()`) defers background work, guaranteeing deferred systems run
/// promptly if the window goes idle after that frame without spinning at the same clock.
const SAME_FRAME_FLUSH_DELAY_SECS: f64 = 0.016;
/// Minimum interval (seconds) between launch first-screen snapshot writes (`saved_list`,
/// `saved_catalog`, `saved_gutters`) triggered by window hide / occlusion (`Cmd+Tab`).
/// `save_on_close` and `save_on_quit` always save unconditionally.
const HIDE_SNAPSHOT_COOLDOWN_SECS: f64 = 180.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PollMode {
    Full,
    Drag,
    SameFrame,
}

/// Precomputed per-system deferral bitmasks (`1 B` per system) keyed by resolved `schedule_id`.
struct SkipPlan {
    schedule_id: u64,
    flags: Box<[u8]>,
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

/// Per-frame tick handoff slot carrying the pre-stream `dock_face` snapshot from `tick.stream`
/// into Derive's `timeline.dock_morph` and untracked `Cell`s for drag / same-frame poll throttling.
///
/// Storing `asked_dock_face` in a `Cell` avoids two `Tracked<TickFrame>` version bumps per poll.
#[derive(Default)]
struct TickFrame {
    asked_dock_face: Cell<Option<String>>,
    last_bg_at: Cell<Option<f64>>,
    last_drag_bg_at: Cell<Option<f64>>,
    was_dragging: Cell<bool>,
    last_bg_srv_at: Cell<Option<f64>>,
    bg_srv_was_dragging: Cell<bool>,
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
            rune::Tracked::untracked(&s.gestures.sidebar_drag),
            crate::view::sidebar::Resize::Dragging(_)
        )
}

#[inline]
fn can_throttle(s: &App) -> bool {
    s.live() && !headless() && s.fixture_run.stage.is_none()
}

#[inline]
fn ensure_tick_frame(s: &mut App) -> &TickFrame {
    s.kernel.slots.get_or_default_untracked(&TICK_FRAME)
}

/// Decides whether parked background server halves (`poll.bg_servers`) should swap in and poll
/// on this tick. Throttles to `DRAG_BG_INTERVAL_SECS` during active resize drags and coalesces
/// back-to-back same-frame `pollCount: 2` re-polls, flushing immediately when a drag ends and
/// always arming `tx.wake_at` so no deferred server update is ever dropped.
pub(crate) fn should_poll_bg_servers(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let dragging = is_resize_dragging(s);
    if !can_throttle(s) {
        let tf = ensure_tick_frame(s);
        tf.last_bg_srv_at.set(Some(now));
        tf.bg_srv_was_dragging.set(dragging);
        return true;
    }
    let tf = ensure_tick_frame(s);
    let was_dragging = tf.bg_srv_was_dragging.replace(dragging);
    let last = tf.last_bg_srv_at.get();
    if was_dragging && !dragging {
        tf.last_bg_srv_at.set(Some(now));
        return true;
    }
    if dragging {
        if let Some(prev) = last && now >= prev && (now - prev) + 1e-4 < DRAG_BG_INTERVAL_SECS {
            tx.wake_at(prev + DRAG_BG_INTERVAL_SECS);
            return false;
        }
    } else if last.is_some_and(|prev| prev.to_bits() == now.to_bits()) {
        tx.wake_at(now + SAME_FRAME_FLUSH_DELAY_SECS);
        return false;
    }
    tf.last_bg_srv_at.set(Some(now));
    true
}

fn select_poll_mode(s: &mut App, now: f64, tx: &mut Tx) -> PollMode {
    let dragging = is_resize_dragging(s);
    if !can_throttle(s) {
        let tf = ensure_tick_frame(s);
        tf.last_bg_at.set(Some(now));
        tf.last_drag_bg_at.set(Some(now));
        tf.was_dragging.set(dragging);
        return PollMode::Full;
    }
    let tf = ensure_tick_frame(s);
    let was_dragging = tf.was_dragging.replace(dragging);
    if was_dragging && !dragging {
        tf.last_bg_at.set(Some(now));
        tf.last_drag_bg_at.set(Some(now));
        return PollMode::Full;
    }
    if dragging {
        if let Some(prev) = tf.last_drag_bg_at.get() && now >= prev && (now - prev) + 1e-4 < DRAG_BG_INTERVAL_SECS {
            tx.wake_at(prev + DRAG_BG_INTERVAL_SECS);
            return PollMode::Drag;
        }
        tf.last_bg_at.set(Some(now));
        tf.last_drag_bg_at.set(Some(now));
        return PollMode::Full;
    }
    if tf.last_bg_at.get().is_some_and(|prev| prev.to_bits() == now.to_bits()) {
        tx.wake_at(now + SAME_FRAME_FLUSH_DELAY_SECS);
        return PollMode::SameFrame;
    }
    tf.last_bg_at.set(Some(now));
    tf.last_drag_bg_at.set(Some(now));
    PollMode::Full
}

const SKIP_SAME_FRAME: u8 = 1 << 0;
const SKIP_SETTINGS_CLOSED: u8 = 1 << 1;
const SKIP_DRAG: u8 = 1 << 2;

#[inline]
const fn skip_mask_for(mode: PollMode, settings_open: bool) -> u8 {
    match mode {
        PollMode::Full => 0,
        PollMode::SameFrame => {
            if settings_open { SKIP_SAME_FRAME } else { SKIP_SAME_FRAME | SKIP_SETTINGS_CLOSED }
        }
        PollMode::Drag => {
            let base = SKIP_SAME_FRAME | SKIP_DRAG;
            if settings_open { base } else { base | SKIP_SETTINGS_CLOSED }
        }
    }
}

/// Purely periodic/background systems safe to skip on same-clock follow-up polls
/// (`PollMode::SameFrame`) and active resize drags (`PollMode::Drag`). Evaluated once per
/// resolved schedule to build the dense `SkipPlan` byte table.
/// `tab-groups.poll` stays always-live (O(1) via `AutoGroupStamp`) so input-to-commit tab
/// reconciliation/expansion never flickers; `restore.persist` stays live on `SameFrame` so
/// immediate composer draft journaling never lags a poll (deferred only in `Drag`).
fn system_skip_flags(name: &'static str) -> u8 {
    match name {
        "windows.persist" | "tab_hibernate.poll" | "annotations.poll_saved"
        | "updater.poll_owed" | "windows.peer.behind" | "reconnect.audit"
        | "free_limit.poll" | "servers.health" | "projects.home" | "project_switcher.poll"
        | "launch.trace" | "appearance.poll" | "text_rendering.poll" | "language.poll"
        | "export_logs.poll" | "updater.poll" | "egg.poll" | "office.poll" | "glitch.poll"
        | "open_in.poll" | "tips.poll" | "automations.poll" | "auto_tab_groups.poll"
        | "snooze-tabs.poll" | "workspace_tools.rune_mcp" => SKIP_SAME_FRAME,
        "settings.search" | "settings.servers_unavailable" | "settings.worktrees"
        | "settings.project" | "settings.about" | "settings.theme_picker"
        | "settings.projects" => SKIP_SETTINGS_CLOSED,
        "restore.persist" | "session_menu.unread" | "session_menu.preferences"
        | "restore.places" | "restore.undo" | "dictation.poll" | "appearance.icons"
        | "speech.poll" | "notifications.poll" | "deep_links.drain" | "flags.poll"
        | "quote.poll" | "line_comments.poll" | "history.message_nav" | "files.reply_links"
        | "turn_errors.poll" | "copied.poll" | "diagram.poll" | "model_picker.hover"
        | "background.poll" | "find.poll" | "workspace_tools.home_search" | "switcher.poll"
        | "location_missing.poll" | "mentions.poll" | "session_menu.poll_rename"
        | "session_menu.poll_delete" | "workspace_tools.branch_picker" | "browser_rpc.poll"
        | "turn_diffs.poll" | "review.poll" | "files.poll" | "plugin_host.inspector.poll"
        | "tab_hints.poll" | "tab_preview.poll" | "sidebar-sections.poll"
        | "new_navigation.poll" | "inbox_model.poll" | "session_status.poll" => SKIP_DRAG,
        _ => 0,
    }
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
    fn last_active(self) -> Instant {
        match self {
            Self::Fresh(at) | Self::Stale(at) => at,
        }
    }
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
    fn new(spans: &'a HostSpanHandle) -> Self {
        Self { spans, phase: SpanPhase::Unprobed, top: TopSystem::Empty }
    }

    /// Marks the open span cursor stale when a system is skipped (`SameFrame` / `Drag`) so the
    /// next runnable system samples a fresh `rune::time::now()` before executing.
    #[inline]
    fn note_skipped(&mut self) {
        if let SpanPhase::Open { cursor, .. } = &mut self.phase
            && let SpanCursor::Fresh(at) = *cursor
        {
            *cursor = SpanCursor::Stale(at);
        }
    }

    #[inline]
    fn flush_top(&mut self) {
        if let TopSystem::Pending { name, dur } = self.top {
            self.spans.record_system_sample(name, dur);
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
            return Some(match *cursor {
                SpanCursor::Fresh(at) => at,
                SpanCursor::Stale(_) => {
                    let fresh = rune::time::now();
                    *cursor = SpanCursor::Fresh(fresh);
                    fresh
                }
            });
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
                if was_unprobed {
                    self.spans.note_poll_pass();
                }
                self.phase = SpanPhase::Open { id: span_id, token, cursor: SpanCursor::Fresh(start) };
                Some(start)
            }
            SpanPhase::Open { token, cursor, .. } => {
                let exit_at = cursor.last_active();
                self.spans.exit_span_at(token, exit_at);
                let enter_at = match cursor {
                    SpanCursor::Fresh(at) => at,
                    SpanCursor::Stale(_) => rune::time::now(),
                };
                let next_token = self.spans.enter_span_at(span_id, enter_at)?;
                self.phase = SpanPhase::Open { id: span_id, token: next_token, cursor: SpanCursor::Fresh(enter_at) };
                Some(enter_at)
            }
        }
    }

    #[inline]
    fn run_regular<R>(&mut self, span_id: HostSpanId, name: &'static str, run: impl FnOnce() -> R) -> R {
        let Some(start) = self.ensure_open(span_id) else {
            return run();
        };
        let out = run();
        let end = rune::time::now();
        if let SpanPhase::Open { cursor, .. } = &mut self.phase {
            *cursor = SpanCursor::Fresh(end);
        }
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

    fn run_tail<R>(&mut self, tail_span: HostSpanId, run: impl FnOnce() -> R) -> R {
        let _ = self.ensure_open(tail_span);
        let out = run();
        self.finish();
        out
    }

    fn finish(&mut self) {
        if let SpanPhase::Open { token, .. } = std::mem::replace(&mut self.phase, SpanPhase::Inactive)
            && self.spans.is_enabled()
        {
            self.spans.exit_span_at(token, rune::time::now());
        }
        self.flush_top();
    }
}

impl Drop for SpanBatch<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

fn run_poll_tail(s: &mut App, tx: &mut Tx, app_changed: bool) -> bool {
    crate::shell::memory_reclaim::poll(s, tx, app_changed);
    let pc = crate::shell::perf::poll(s, app_changed, tx);
    s.finish_tail_change(tx);
    crate::panels::state::flight::end_poll(s, tx);
    pc
}

impl App {
    pub(crate) fn take_asked_dock_face(&mut self) -> Option<String> {
        ensure_tick_frame(self).asked_dock_face.take()
    }
}

/// Snapshots `dock_face`, drains live SSE/WS events and due fixture playback events, and runs
/// `stop::poll` at the exact mid-ingest boundary (`31a59a9:apps/desktop/src/main.rs`).
pub(crate) fn poll_stream(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let asked = s.dock_face();
    ensure_tick_frame(s).asked_dock_face.set(asked);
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
        s.live_event(ty, data, tx);
        changed = true;
    }
    // The next playback event is due by the clock: the window frames then too (not only when the
    // playback thread's wake arrives, which may be a frame later), as a timer asks.
    if let Some(&(at, _, _)) = s.fixture_run.playback.front() {
        tx.wake_at(at);
    }
    changed |= stop::poll(s, now, tx);
    changed
}

/// Arms queue/start timers and runs `submit::poll` right after rewind/fork/jump polls.
pub(crate) fn poll_submit(s: &mut App, tx: &mut Tx) -> bool {
    let changed = s.queue_timers(tx);
    s.start_timers(tx);
    changed | submit::poll(s, tx)
}

pub(crate) static NOW_MINUTE: opencode_kernel::Slot<Option<i64>> = opencode_kernel::Slot::new();
pub(crate) static NOW_SECOND: opencode_kernel::Slot<Option<i64>> = opencode_kernel::Slot::new();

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
    /// countdowns and elapsed labels. This read schedules no wakes.
    pub(crate) fn now_second_ms(&self) -> i64 {
        match *self.kernel.slots.get(&NOW_SECOND) {
            Some(sec) => sec * 1_000,
            None => self.now_ms.div_euclid(1_000) * 1_000,
        }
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
    // Only advance on a new wall second during an existing poll. Visible-run subscribers
    // own their 1 Hz wake; this clock never creates an idle timer.
    let sec = now_ms.div_euclid(1_000);
    if *s.kernel.slots.untracked(&NOW_SECOND) != Some(sec) {
        *s.kernel.slots.get_mut(&NOW_SECOND) = Some(sec);
        let min = sec.div_euclid(60);
        if *s.kernel.slots.untracked(&NOW_MINUTE) != Some(min) {
            *s.kernel.slots.get_mut(&NOW_MINUTE) = Some(min);
        }
    }
    demo::poll(s);
    // The morph loop is for watching: the composer it lands on doesn't take the keys.
    if s.fixture_run.stage.is_some_and(|st| st.watch()) {
        s.composer.focused = false;
    }
    let mode = select_poll_mode(s, now, tx);
    let skip_mask = if mode == PollMode::Full {
        0
    } else {
        skip_mask_for(mode, s.settings_open())
    };
    let scheduler = s.kernel.scheduler.clone();
    let perf_spans = crate::shell::perf::active_span_handle(s);
    crate::panels::state::flight::begin_poll(s);
    let (app_changed, perf_changed) = if let Some(ref spans) = perf_spans {
        let span_plan = take_span_plan(s, &scheduler);
        let skip_plan = (skip_mask != 0).then(|| take_skip_plan(s, &scheduler));
        let mut batch = SpanBatch::new(spans);
        let app_changed = scheduler.run_all_indexed(s, now, tx, &mut |idx, s, now, tx, run| {
            if let Some(ref sp) = skip_plan
                && sp.flags.get(idx).is_some_and(|&f| (f & skip_mask) != 0)
            {
                batch.note_skipped();
                return false;
            }
            match span_plan.entries.get(idx).copied() {
                Some(entry) => batch.run_system(entry, || run(s, now, tx)),
                None => run(s, now, tx),
            }
        });
        if let Some(sp) = skip_plan {
            ensure_tick_frame(s).skip_plan.set(Some(sp));
        }
        let perf_changed = batch.run_tail(crate::shell::perf::spans::POLL_PERSIST_TAIL, || {
            run_poll_tail(s, tx, app_changed)
        });
        if spans.is_enabled() {
            ensure_tick_frame(s).span_plan.set(Some(span_plan));
        }
        (app_changed, perf_changed)
    } else {
        // Release cached span metadata immediately when no perf monitor is active.
        drop(ensure_tick_frame(s).span_plan.take());
        let app_changed = if skip_mask != 0 {
            let skip_plan = take_skip_plan(s, &scheduler);
            let changed = scheduler.run_all_indexed(s, now, tx, &mut |idx, s, now, tx, run| {
                skip_plan.flags.get(idx).is_none_or(|&f| (f & skip_mask) == 0) && run(s, now, tx)
            });
            ensure_tick_frame(s).skip_plan.set(Some(skip_plan));
            changed
        } else {
            scheduler.run_all(s, now, tx)
        };
        (app_changed, run_poll_tail(s, tx, app_changed))
    };
    if app_changed {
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
    if !s.fixture_run.playback.is_empty() {
        s.wake_at_playback();
    }
    launch::setup(s);
}

fn hide_snapshot_due(s: &mut App, now: f64) -> bool {
    let tf = ensure_tick_frame(s);
    if tf
        .last_hide_save_at
        .get()
        .is_some_and(|prev| now >= prev && now - prev < HIDE_SNAPSHOT_COOLDOWN_SECS)
    {
        return false;
    }
    tf.last_hide_save_at.set(Some(now));
    true
}

/// A window shown or hidden: hidden, dirty restore and draft state flushes asynchronously
/// without waiting for it, launch snapshots obey [`HIDE_SNAPSHOT_COOLDOWN_SECS`], and active
/// streams skip forced mid-turn preview rewrites (close and quit still save unconditionally).
pub(crate) fn visibility(s: &mut App, shown: bool, tx: &mut Tx) {
    let scheduler = s.kernel.scheduler.clone();
    scheduler.run_visibility(s, shown, tx);
    if !shown && s.persists() {
        s.flush_pending_placement(tx);
        let _ = s.show_draft();
        let _ = s.hydrate_restore();
        s.poll_restore(true);
        s.poll_preview(false);
        let now = *s.clock;
        if hide_snapshot_due(s, now) {
            launch::saved_list::save(s);
            launch::saved_catalog::save(s);
            launch::saved_gutters::save(s);
        }
        storage::flush(opencode_storage::FlushReason::Hide, false);
    }
}
