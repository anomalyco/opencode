//! Incremental cooldown packing driver and transparent near-top unpack hooks for tiered cold
//! transcript chunks (`opencode_kit::model::cold_chunks`).
//!
//! **Instant tab switching invariant:** Every open tab keeps its hot window (`Transcript::messages`,
//! default `BG_KEEP_TAIL = 24` messages snapped to a `Message::User` turn boundary, plus the full
//! newest turn, any latest unfinished `todowrite` plan, and any saved scroll-anchor turn)
//! **uncompressed in RAM**, so switching between open tabs is `0.00 ms` with zero decompression
//! and zero HTTP requests.
//!
//! **Background-only packing:** Only **inactive background sessions** (idle `>= 30 s`, settled,
//! no running step/tool/compaction/shell/background job, no staged revert, not shown in another
//! window) are packed. The currently visible active session is never drained while viewed,
//! preventing scrollbar thumb drift, mid-turn re-projection stutter, and near-top pack/unpack
//! ping-pong. Once a user switches to a packed tab and scrolls up to unpack chunks, it stays hot
//! until they switch away and it cools for `>= 30 s`.
//!
//! Disjoint from `shell/tab_hibernate.rs` (which evicts entire untouched background tabs outside
//! the 2-tab MRU buffer after 90 s). Here we shrink warm/cooling background tabs at 30 s into
//! `~64 KiB` `zstd -1` (native) / `flate2` (wasm32) chunks, **at most one chunk per calm poll**
//! (`~200 µs`), using a single keyed wake (`COLD_PACK_WAKE_KEY`) with zero perpetual idle polling.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::time::Duration;

use opencode_kit::model::{CompactionStatus, Message, Part, ToolStatus, Transcript};
use rune::time::Instant;
use rune::{Tracked, WakeKey};

use super::machines::{History, HistoryEvent};
use crate::{App, Route};

/// Hot message window kept uncompressed on idle background tabs (`0.00 ms` instant tab switch).
pub(crate) const BG_KEEP_TAIL: usize = 24;
/// Hysteresis above `BG_KEEP_TAIL` so we do not pack tiny 1–8 message prefixes on short tabs.
const BG_MIN_PACK_EXTRA: usize = 8;
/// Minimum inactive duration before a background tab's older complete turns begin packing.
const BG_IDLE: Duration = Duration::from_secs(30);
/// Extra messages kept hot above a scrolled-up background tab's saved scroll-anchor turn.
const ANCHOR_MARGIN: usize = 12;
/// Pacing between consecutive 1-chunk pack ticks when more chunks remain eligible.
const CHUNK_PACE: Duration = Duration::from_millis(250);

/// Keyed wake identifier (`"coldpack"`) so arms deduplicate and `Idle` / `Rest` cancels cleanly.
const COLD_PACK_WAKE_KEY: WakeKey = WakeKey::new(0x636f_6c64_7061_636b);

/// Per-session idle state tracked by [`Driver`].
#[derive(Clone, Copy, Debug)]
enum TabIdle {
    Active,
    Cooling { since: Instant },
}

/// Explicit timer state machine for the cold-chunk packing driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DriverPhase {
    #[default]
    Idle,
    Armed { due: Instant },
}

/// Deferred wake-cancel state for transitions outside `poll` (e.g. `pages::State::rest`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WakeSlot {
    #[default]
    Synced,
    CancelPending,
}

enum PhaseEvent {
    StateChanged,
    Tick,
    Completed { next_due: Option<Instant> },
}

enum PhaseEffect {
    None,
    Run,
    WakeAfter(Duration),
    CancelWake,
}

/// Pure transition: never reads a clock internally (`now` is supplied by the caller).
fn step_phase(phase: &mut DriverPhase, event: PhaseEvent, now: Instant) -> PhaseEffect {
    match (*phase, event) {
        (DriverPhase::Idle, PhaseEvent::Completed { next_due: None }) => PhaseEffect::None,
        (DriverPhase::Armed { .. }, PhaseEvent::Completed { next_due: None }) => {
            *phase = DriverPhase::Idle;
            PhaseEffect::CancelWake
        }
        (_, PhaseEvent::Completed { next_due: Some(due) }) => {
            *phase = DriverPhase::Armed { due };
            PhaseEffect::WakeAfter(due.saturating_duration_since(now))
        }
        (_, PhaseEvent::StateChanged) => PhaseEffect::Run,
        (DriverPhase::Armed { due }, PhaseEvent::Tick) if now >= due => PhaseEffect::Run,
        _ => PhaseEffect::None,
    }
}

/// Untracked snapshot avoiding both allocations and `Tracked<pages>` mutations on steady-state
/// frames. Re-evaluates automatically when route, running set, pending starts, session metadata
/// (e.g. `revert`), or resident transcript count changes — zero perpetual idle polling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Fingerprint {
    route_ver: u64,
    running_ver: u64,
    starts_ver: u64,
    sessions_ver: u64,
    transcripts_len: usize,
    active_server_ver: u64,
}

impl Fingerprint {
    fn capture(s: &App) -> Self {
        // Omit `transcripts` version so streaming token deltas never trigger scans or touch `pages`.
        Self {
            route_ver: Tracked::version(&s.route),
            running_ver: Tracked::version(&s.running),
            starts_ver: Tracked::version(&s.queue.starts),
            sessions_ver: Tracked::version(&s.sessions),
            transcripts_len: Tracked::untracked(&s.transcripts).len(),
            active_server_ver: s.checkout.version(),
        }
    }
}

/// State hosted inside `session::pages::State` driving incremental 1-chunk-per-poll packing.
#[derive(Default)]
pub(super) struct Driver {
    phase: DriverPhase,
    wake_slot: WakeSlot,
    idle: HashMap<String, TabIdle>,
    last_fp: Option<Fingerprint>,
}

impl Driver {
    /// Called from `pages::State::rest` (no `tx` available): prunes evicted sessions and defers
    /// cancelling `COLD_PACK_WAKE_KEY` to the next poll if currently armed.
    pub(super) fn retain(&mut self, keep: &dyn Fn(&str) -> bool) {
        self.idle.retain(|id, _| keep(id));
        if matches!(self.phase, DriverPhase::Armed { .. }) {
            self.phase = DriverPhase::Idle;
            self.wake_slot = WakeSlot::CancelPending;
        }
        self.last_fp = None;
    }

    pub(super) fn forget(&mut self, id: &str) {
        self.idle.remove(id);
    }

    fn sync_idle(&mut self, transcripts: &HashMap<String, Transcript>, active: Option<&str>, now: Instant) {
        self.idle.retain(|id, _| transcripts.contains_key(id));
        for id in transcripts.keys() {
            if active == Some(id.as_str()) {
                self.idle.insert(id.clone(), TabIdle::Active);
            } else if !matches!(self.idle.get(id), Some(TabIdle::Cooling { .. })) {
                self.idle.insert(id.clone(), TabIdle::Cooling { since: now });
            }
        }
    }

    /// Read-only check so steady-state polls return without mutating `Tracked<pages>`.
    fn needs_poll(&self, fp: Fingerprint, now: Instant) -> bool {
        if self.wake_slot == WakeSlot::CancelPending {
            return true;
        }
        if fp.transcripts_len == 0 {
            return !self.idle.is_empty() || matches!(self.phase, DriverPhase::Armed { .. });
        }
        if self.last_fp != Some(fp) {
            return true;
        }
        matches!(self.phase, DriverPhase::Armed { due } if now >= due)
    }
}

/// Non-identifying reason why a background transcript is not currently eligible for cold packing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IneligibleReason {
    ParkedServer,
    BelowMinMessages,
    OtherWindow,
    BlockedLive,
    NoAnchor,
    ProtectedTail,
    SingleTurn,
    UnsettledWork,
}

/// Read-only cold-pack classification for one resident transcript during export attribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TranscriptPackClass {
    /// Currently visible active session in this window (excluded from cold packing).
    Foreground,
    /// Background transcript with a complete-turn prefix `0..avail` ready to pack (`cooled >= BG_IDLE`).
    BgEligibleReady { avail: usize },
    /// Background transcript with a complete-turn prefix `0..avail` structurally eligible, waiting
    /// on cooldown (`remaining_ms: Some(ms)` while actively cooling, `None` if not yet in `idle`).
    BgEligibleCooling { avail: usize, remaining_ms: Option<u64> },
    /// Background transcript not currently eligible for cold packing.
    BgIneligible(IneligibleReason),
}

/// Read-only snapshot of `cold_pack::Driver` policy constants and live cooldown timing for export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColdPackTiming {
    pub(crate) cooldown_ms: u64,
    pub(crate) chunk_pace_ms: u64,
    pub(crate) keep_tail_messages: u64,
    pub(crate) min_pack_extra_messages: u64,
    pub(crate) driver_phase: &'static str,
    pub(crate) wake_slot: &'static str,
    pub(crate) next_due_in_ms: Option<u64>,
    pub(crate) cooling_tracked_count: u64,
    pub(crate) cooling_cooled_count: u64,
    pub(crate) max_cooldown_elapsed_ms: Option<u64>,
}

impl Driver {
    fn timing(&self, now: Instant) -> ColdPackTiming {
        let (driver_phase, next_due_in_ms) = match self.phase {
            DriverPhase::Idle => ("idle", None),
            DriverPhase::Armed { due } => {
                let rem = u64::try_from(due.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
                ("armed", Some(rem))
            }
        };
        let wake_slot = match self.wake_slot {
            WakeSlot::Synced => "synced",
            WakeSlot::CancelPending => "cancelPending",
        };
        let mut cooling_tracked_count = 0u64;
        let mut cooling_cooled_count = 0u64;
        let mut max_cooldown_elapsed_ms: Option<u64> = None;
        for state in self.idle.values() {
            if let TabIdle::Cooling { since } = state {
                cooling_tracked_count = cooling_tracked_count.saturating_add(1);
                let elapsed = now.saturating_duration_since(*since);
                if elapsed >= BG_IDLE {
                    cooling_cooled_count = cooling_cooled_count.saturating_add(1);
                }
                let ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                max_cooldown_elapsed_ms = Some(max_cooldown_elapsed_ms.map_or(ms, |prev| prev.max(ms)));
            }
        }
        ColdPackTiming {
            cooldown_ms: BG_IDLE.as_millis() as u64,
            chunk_pace_ms: CHUNK_PACE.as_millis() as u64,
            keep_tail_messages: BG_KEEP_TAIL as u64,
            min_pack_extra_messages: BG_MIN_PACK_EXTRA as u64,
            driver_phase,
            wake_slot,
            next_due_in_ms,
            cooling_tracked_count,
            cooling_cooled_count,
            max_cooldown_elapsed_ms,
        }
    }
}

/// Read-only evaluator sharing the exact cold-pack guard rules between `pick_cold_candidate`
/// and export-time transcript attribution (zero mutation, zero `Tracked` bumps, zero decode).
pub(crate) struct ColdPackInspector<'a> {
    app: &'a App,
    active_id: Option<&'a str>,
    other_shown: Vec<String>,
    near_top: Option<std::cell::Ref<'a, String>>,
}

impl<'a> ColdPackInspector<'a> {
    fn capture_with_active(app: &'a App, active_id: Option<&'a str>) -> Self {
        let active_server = app.checkout.active_untracked();
        let other_shown = crate::windows::other_windows_shown(
            &Tracked::untracked(&app.window).id,
            active_server,
        );
        let near_top = Tracked::untracked(&app.pages).near_top.try_borrow().ok();
        Self { app, active_id, other_shown, near_top }
    }

    pub(crate) fn capture(app: &'a App) -> Self {
        let active_server = app.checkout.active_untracked();
        let active_id = match Tracked::untracked(&app.route) {
            Route::Session { server, id } if server == active_server => Some(id.as_str()),
            _ => None,
        };
        Self::capture_with_active(app, active_id)
    }

    pub(crate) fn timing(&self, now: Instant) -> ColdPackTiming {
        Tracked::untracked(&self.app.pages).cold_pack.timing(now)
    }

    pub(crate) fn classify_active(&self, sid: &str, t: &Transcript, now: Instant) -> TranscriptPackClass {
        self.evaluate(sid, t, now).0
    }

    fn evaluate(&self, sid: &str, t: &Transcript, now: Instant) -> (TranscriptPackClass, usize, Option<Instant>) {
        // Never drain the currently visible active session while the user is viewing it.
        if self.active_id == Some(sid) {
            return (TranscriptPackClass::Foreground, 0, None);
        }
        if t.messages.len() <= BG_KEEP_TAIL + BG_MIN_PACK_EXTRA {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::BelowMinMessages), 0, None);
        }
        // Never pack a transcript displayed in another window (it may be scrolled up there).
        if self.other_shown.iter().any(|o| o.as_str() == sid) {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::OtherWindow), 0, None);
        }
        let app = self.app;
        let pages = Tracked::untracked(&app.pages);
        let ends = Tracked::untracked(&app.timeline_fx.ends);
        let running = Tracked::untracked(&app.running);
        let starts = Tracked::untracked(&app.queue.starts);
        let sessions = Tracked::untracked(&app.sessions);
        let active_server = app.checkout.active_untracked();
        let server = pages.server();
        let rewind = app.kernel.slots.try_untracked(&crate::rewind::REWIND);
        let forking = app
            .kernel
            .slots
            .try_untracked(&crate::fork::FORK)
            .and_then(|f| f.forking_session());
        let shells = app.kernel.slots.try_untracked(&crate::subagents::SHELLS);
        let job_tracker = shells.and_then(|sh| sh.jobs.get(active_server.as_str()));

        let blocked = self.near_top.as_ref().is_some_and(|n| n.as_str() == sid)
            || running.contains(sid)
            || starts.has(sid)
            || t.busy()
            || pages.gap(sid)
            || pages.bridges.contains_key(sid)
            || matches!(
                pages.histories.get(server, sid),
                Some(History::Expanding { .. } | History::Filling { .. } | History::Loading { .. })
            )
            || sessions.iter().any(|s| s.id == sid && s.has_revert())
            || app.composer_ext.attach.echoes.iter().any(|(s, _, _)| s.as_str() == sid)
            || rewind.is_some_and(|r| r.busy(sid) || r.taking_back(sid))
            || forking == Some(sid)
            || shells.is_some_and(|sh| sh.running().iter().any(|r| r.session.as_str() == sid))
            || job_tracker.is_some_and(|tr| tr.running().into_iter().any(|j| j.owner() == sid));
        if blocked {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::BlockedLive), 0, None);
        }
        let Some(mut keep_tail) = background_keep_tail(ends, sid, &t.messages) else {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::NoAnchor), 0, None);
        };
        // Keep the latest unfinished `todowrite` plan's turn hot so `session_todos` sees it.
        if let Some(todo_keep) = unfinished_todo_keep_tail(&t.messages, keep_tail) {
            keep_tail = keep_tail.max(todo_keep);
        }
        if t.messages.len() <= keep_tail.saturating_add(BG_MIN_PACK_EXTRA) {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::ProtectedTail), keep_tail, None);
        }
        // Ensure at least one complete turn boundary (`Message::User`) exists before the hot tail.
        let raw_avail = t.messages.len().saturating_sub(keep_tail.max(1)).min(usize::from(u16::MAX));
        let Some(avail) = (1..=raw_avail).rev().find(|&i| matches!(t.messages[i], Message::User { .. })) else {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::SingleTurn), keep_tail, None);
        };
        // Scan the FULL candidate prefix (never just the tail) for any unsettled message/compaction.
        if has_unsettled_work(&t.messages[..avail]) || has_unsettled_work(&t.messages[avail..]) {
            return (TranscriptPackClass::BgIneligible(IneligibleReason::UnsettledWork), keep_tail, None);
        }
        match pages.cold_pack.idle.get(sid) {
            Some(TabIdle::Cooling { since }) => {
                let due = *since + BG_IDLE;
                if now < due {
                    let rem = u64::try_from(due.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
                    (TranscriptPackClass::BgEligibleCooling { avail, remaining_ms: Some(rem) }, keep_tail, Some(due))
                } else {
                    (TranscriptPackClass::BgEligibleReady { avail }, keep_tail, None)
                }
            }
            _ => (TranscriptPackClass::BgEligibleCooling { avail, remaining_ms: None }, keep_tail, None),
        }
    }
}

struct Candidate {
    id: String,
    keep_tail: usize,
    excess: usize,
}

impl App {
    /// Unpacks the newest cold chunk for `id` (`< 0.5 ms`), adjusting scroll anchoring identically
    /// to prepending an older HTTP history page (`VirtualList::anchor_delta`).
    pub(crate) fn unpack_one_cold(&mut self, id: &str, tx: &mut rune::Tx) -> bool {
        if !Tracked::untracked(&self.transcripts).get(id).is_some_and(Transcript::has_cold) {
            return false;
        }
        let added = self
            .transcript_edits
            .edit(&mut self.transcripts, id, |t| {
                let n = t.unpack_latest_cold();
                ((n > 0).then_some(0), n)
            })
            .unwrap_or(0);
        if added == 0 {
            return false;
        }
        // Clear `near_top` just like `merge_joined` on `page.history`: the virtual list reports
        // where anchoring left the reader on the next frame; only unpack further if still near top.
        let mut near = self.pages.near_top.borrow_mut();
        if *near == *id {
            near.clear();
        }
        drop(near);
        if !self.land_place(id, tx) {
            self.timeline_fx.ends.progress(id);
        }
        true
    }

    /// Unpacks every cold chunk for `id` (used for Ctrl+F, Jump to message, Fork, Rewind, nav).
    pub(crate) fn unpack_all_cold(&mut self, id: &str) -> bool {
        if !Tracked::untracked(&self.transcripts).get(id).is_some_and(Transcript::has_cold) {
            return false;
        }
        self.transcript_edits
            .edit(&mut self.transcripts, id, |t| {
                let n = t.unpack_all();
                ((n > 0).then_some(0), n)
            })
            .unwrap_or(0)
            > 0
    }

    /// Unpacks cold chunks for `id` if a staged/committed revert `boundary` is not in the hot
    /// tail of `Transcript::messages` (IDs do not sort in transcript order, `opencode#68219`).
    pub(crate) fn unpack_cold_for_revert(&mut self, id: &str, boundary: &str) -> bool {
        let needs = Tracked::untracked(&self.transcripts).get(id).is_some_and(|t| {
            t.has_cold() && !t.messages.iter().any(|m| m.id() == boundary)
        });
        needs && self.unpack_all_cold(id)
    }

    /// A place coming back whose row is older than what's loaded (`session_view::returning`)
    /// unpacks local cold chunks first, then reads HTTP history a page at a time.
    pub(crate) fn read_toward_place(&mut self, id: &str, tx: &mut rune::Tx) {
        if self.unpack_one_cold(id, tx) {
            return;
        }
        if self.pages.pool.is_some() {
            self.step_history(id, HistoryEvent::NearTop { now: Instant::now() }, tx);
        }
    }

    /// Unpacks one local cold chunk or reads the page before `id`'s oldest loaded message (Find
    /// opened on a message not loaded yet).
    pub(crate) fn read_older(&mut self, id: &str, tx: &mut rune::Tx) -> bool {
        if self.unpack_one_cold(id, tx) {
            return true;
        }
        if self.pages.pool.is_none() {
            return false;
        }
        self.step_history(id, HistoryEvent::NearTop { now: Instant::now() }, tx)
    }

    /// Unpacks one local cold chunk FIRST before sending an older HTTP history request when the
    /// open session's timeline nears the top (`watch_top`).
    pub(super) fn load_older(&mut self, tx: &mut rune::Tx) -> bool {
        let Route::Session { id, .. } = &*self.route else { return false };
        if *self.pages.near_top.borrow() != *id {
            return false;
        }
        let id = id.clone();
        if self.unpack_one_cold(&id, tx) {
            return true;
        }
        if self.pages.pool.is_none() {
            return false;
        }
        self.step_history(&id, HistoryEvent::NearTop { now: Instant::now() }, tx)
    }

    /// Calm-tick incremental driver: packs **at most ONE** `~64 KiB` chunk of complete turns from
    /// an idle background session per poll when `!tx.input_waiting()`. Never touches `&mut self.pages`
    /// on no-op ticks, never drains the currently visible active session, and never arms perpetual
    /// idle wakes.
    pub(super) fn poll_cold_pack(&mut self, tx: &mut rune::Tx) -> bool {
        if tx.input_waiting()
            || Tracked::untracked(&self.opening).is_some()
            || crate::launch::trace::held().is_some()
        {
            return false;
        }
        let fp = Fingerprint::capture(self);
        let now = Instant::now();
        // Read-only fast path: skip taking `&mut self.pages` when nothing changed and no timer fired.
        if !Tracked::untracked(&self.pages).cold_pack.needs_poll(fp, now) {
            return false;
        }
        if self.pages.cold_pack.wake_slot == WakeSlot::CancelPending {
            self.pages.cold_pack.wake_slot = WakeSlot::Synced;
            tx.cancel_wake(COLD_PACK_WAKE_KEY);
        }
        if fp.transcripts_len == 0 {
            self.pages.cold_pack.idle.clear();
            self.pages.cold_pack.last_fp = Some(fp);
            if matches!(
                step_phase(&mut self.pages.cold_pack.phase, PhaseEvent::Completed { next_due: None }, now),
                PhaseEffect::CancelWake
            ) {
                tx.cancel_wake(COLD_PACK_WAKE_KEY);
            }
            return false;
        }
        let event = if self.pages.cold_pack.last_fp != Some(fp) {
            PhaseEvent::StateChanged
        } else {
            PhaseEvent::Tick
        };
        if !matches!(step_phase(&mut self.pages.cold_pack.phase, event, now), PhaseEffect::Run) {
            return false;
        }
        self.pages.cold_pack.last_fp = Some(fp);

        let active_server = crate::servers::runtime::active(self);
        let active_id: Option<String> = match Tracked::untracked(&self.route) {
            Route::Session { server, id } if server == active_server => Some(id.clone()),
            _ => None,
        };
        self.pages.cold_pack.sync_idle(
            Tracked::untracked(&self.transcripts),
            active_id.as_deref(),
            now,
        );

        let (chosen, mut next_due) = self.pick_cold_candidate(active_id.as_deref(), now);
        if let Some(cand) = chosen {
            let packed = self
                .transcript_edits
                .edit(&mut self.transcripts, &cand.id, |t| {
                    let ok = t.pack_older_one_chunk(cand.keep_tail);
                    (ok.then_some(0), ok)
                })
                .unwrap_or(false);
            if packed {
                // Drain remaining eligible turns calmly one chunk per `CHUNK_PACE`.
                next_due = min_instant(next_due, Some(now + CHUNK_PACE));
            }
        }
        match step_phase(&mut self.pages.cold_pack.phase, PhaseEvent::Completed { next_due }, now) {
            PhaseEffect::WakeAfter(wait) => tx.wake_after_key(COLD_PACK_WAKE_KEY, wait),
            PhaseEffect::CancelWake => tx.cancel_wake(COLD_PACK_WAKE_KEY),
            PhaseEffect::None | PhaseEffect::Run => {}
        }
        // Only inactive background sessions are packed, so never force an active-tab repaint.
        false
    }

    /// Read-only cold-pack classification context for export-time transcript attribution.
    pub(crate) fn cold_pack_inspector(&self) -> ColdPackInspector<'_> {
        ColdPackInspector::capture(self)
    }

    fn pick_cold_candidate(
        &self,
        active_id: Option<&str>,
        now: Instant,
    ) -> (Option<Candidate>, Option<Instant>) {
        let transcripts = Tracked::untracked(&self.transcripts);
        let inspector = ColdPackInspector::capture_with_active(self, active_id);
        let mut best_bg: Option<Candidate> = None;
        let mut next_due: Option<Instant> = None;

        for (sid, t) in transcripts {
            let (class, keep_tail, due) = inspector.evaluate(sid, t, now);
            match class {
                TranscriptPackClass::BgEligibleReady { avail } => {
                    let excess = avail;
                    let take = match &best_bg {
                        None => true,
                        Some(prev) => excess > prev.excess || (excess == prev.excess && sid < &prev.id),
                    };
                    if take {
                        best_bg = Some(Candidate { id: sid.clone(), keep_tail, excess });
                    }
                }
                TranscriptPackClass::BgEligibleCooling { .. } => {
                    if let Some(d) = due {
                        next_due = min_instant(next_due, Some(d));
                    }
                }
                TranscriptPackClass::Foreground | TranscriptPackClass::BgIneligible(_) => {}
            }
        }
        (best_bg, next_due)
    }
}

fn background_keep_tail(
    ends: &session_view::jump::Ends,
    sid: &str,
    messages: &[Message],
) -> Option<usize> {
    if ends.at_end(sid) {
        return Some(BG_KEEP_TAIL);
    }
    let (row_key, _) = ends.place(sid)?;
    let anchor = messages.iter().position(|m| {
        let id = m.id();
        !id.is_empty() && row_key_has_id(&row_key, id)
    })?;
    let turn_start = turn_start_of(messages, anchor);
    let hot_from = turn_start.saturating_sub(ANCHOR_MARGIN);
    Some(messages.len().saturating_sub(hot_from).max(BG_KEEP_TAIL))
}

/// Exact token-boundary match for message `id` inside a timeline `row_key` (e.g. `u-msg_1` matches
/// `msg_1` while `u-msg_10` and `u-xmsg_1` do not).
fn row_key_has_id(row_key: &str, id: &str) -> bool {
    let is_id_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = row_key.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = row_key[start..].find(id) {
        let pos = start + rel;
        let end = pos + id.len();
        let left_ok = pos == 0 || !is_id_byte(bytes[pos - 1]);
        let right_ok = end == bytes.len() || !is_id_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

fn turn_start_of(messages: &[Message], idx: usize) -> usize {
    messages[..=idx]
        .iter()
        .rposition(|m| matches!(m, Message::User { .. }))
        .unwrap_or(idx)
}

/// If the transcript's latest completed `todowrite` call sits earlier than `base_keep_tail` AND
/// still has at least one pending/in-progress item, returns the `keep_tail` required to keep its
/// turn hot (parsing JSON at most once, only when the call is outside the hot tail).
fn unfinished_todo_keep_tail(messages: &[Message], base_keep_tail: usize) -> Option<usize> {
    let hot_start = messages.len().saturating_sub(base_keep_tail);
    let (idx, payload) = messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, m)| match m {
            Message::Assistant(a) => a.parts.iter().rev().find_map(|p| match p {
                Part::Tool(t)
                    if t.status == ToolStatus::Completed && t.name == "todowrite" =>
                {
                    Some((i, &t.payload))
                }
                _ => None,
            }),
            _ => None,
        })?;
    if idx >= hot_start {
        return None;
    }
    let input = payload.input();
    let has_open = input["todos"].as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item["content"].as_str().is_some_and(|c| !c.is_empty())
                && !matches!(item["status"].as_str(), Some("completed" | "cancelled"))
        })
    });
    has_open.then(|| messages.len().saturating_sub(turn_start_of(messages, idx)))
}

fn has_unsettled_work(messages: &[Message]) -> bool {
    messages.iter().any(|m| match m {
        Message::Compaction(c) => c.status == CompactionStatus::Running,
        Message::Note { step, .. } => step
            .parts
            .iter()
            .any(|p| matches!(p, Part::Tool(t) if matches!(t.status, ToolStatus::Pending | ToolStatus::Running))),
        Message::Assistant(a) => {
            (a.completed.is_none() && !a.has_error())
                || a.parts.iter().any(|p| {
                    matches!(p, Part::Tool(t) if matches!(t.status, ToolStatus::Pending | ToolStatus::Running))
                })
        }
        Message::User { .. } | Message::Notice(_) => false,
    })
}

fn min_instant(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x <= y { x } else { y }),
        (x, None) => x,
        (None, y) => y,
    }
}
