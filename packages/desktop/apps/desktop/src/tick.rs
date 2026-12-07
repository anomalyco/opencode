//! Four-phase per-frame tick (`poll`), declared scheduler stages (`stage`), one-time window
//! `setup`, and `visibility` lifecycle hooks.
//!
//! Decoupled feature and subsystem polls run through `s.kernel.scheduler` in explicit phases
//! (`Ingest`, `Derive`, `React`, `Persist`), ordered by declared [`stage`] barriers and explicit
//! `after` edges independently of feature registration order.

use opencode_kernel::{Phase, Stage};
use opencode_kit::model::Delivery;
use rune::{Tx, Waker};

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

/// Per-frame tick handoff slot carrying the pre-stream `dock_face` snapshot from `tick.stream`
/// into Derive's `timeline.dock_morph`.
#[derive(Default)]
struct TickFrame {
    asked_dock_face: Option<String>,
}

static TICK_FRAME: opencode_kernel::Slot<TickFrame> = opencode_kernel::Slot::new();

impl App {
    pub(crate) fn take_asked_dock_face(&mut self) -> Option<String> {
        self.kernel.slots.get_or_default(&TICK_FRAME).asked_dock_face.take()
    }
}

/// Snapshots `dock_face`, drains live SSE/WS events and due fixture playback events, and runs
/// `stop::poll` at the exact mid-ingest boundary (`31a59a9:apps/desktop/src/main.rs`).
pub(crate) fn poll_stream(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let asked = s.dock_face();
    s.kernel.slots.get_or_default(&TICK_FRAME).asked_dock_face = asked;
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
    }
    let min = now_ms.div_euclid(60_000);
    if *s.kernel.slots.untracked(&NOW_MINUTE) != Some(min) {
        *s.kernel.slots.get_mut(&NOW_MINUTE) = Some(min);
    }
    demo::poll(s);
    // The morph loop is for watching: the composer it lands on doesn't take the keys.
    if s.fixture_run.stage.is_some_and(|st| st.watch()) {
        s.composer.focused = false;
    }
    let scheduler = s.kernel.scheduler.clone();
    let perf_spans = crate::shell::perf::active_span_handle(s);
    crate::panels::state::flight::begin_poll(s);
    let app_changed = if let Some(ref spans) = perf_spans {
        spans.note_poll_pass();
        scheduler.run_all_timed(s, now, tx, &mut |stage, name, s, now, tx, run| {
            crate::shell::perf::spans::run_scheduled(spans, stage, name, || run(s, now, tx))
        })
    } else {
        scheduler.run_all(s, now, tx)
    };
    let perf_changed = crate::shell::perf::spans::record_opt(
        perf_spans.as_ref(),
        crate::shell::perf::spans::POLL_PERSIST_TAIL,
        None,
        || {
            crate::shell::memory_reclaim::poll(s, tx, app_changed);
            let pc = crate::shell::perf::poll(s, app_changed, tx);
            s.finish_tail_change(tx);
            crate::panels::state::flight::end_poll(s, tx);
            pc
        },
    );
    app_changed || perf_changed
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

/// A window shown or hidden: hidden, what it changed lands at once, without waiting for it
/// (Desktop flushes its stores on `visibilitychange` to hidden, `renderer/platform/storage.ts`).
pub(crate) fn visibility(s: &mut App, shown: bool, tx: &mut Tx) {
    let scheduler = s.kernel.scheduler.clone();
    scheduler.run_visibility(s, shown, tx);
    if !shown && s.persists() {
        let _ = s.show_draft();
        let _ = s.hydrate_restore();
        s.poll_restore(true);
        s.poll_preview(true);
        launch::saved_list::save(s);
        launch::saved_catalog::save(s);
        launch::saved_gutters::save(s);
        storage::flush(opencode_storage::FlushReason::Hide, false);
    }
}
