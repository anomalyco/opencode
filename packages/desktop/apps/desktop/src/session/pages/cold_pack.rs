//! Incremental cooldown packing driver and transparent near-top unpack hooks for tiered cold
//! transcript chunks (`opencode_kit::model::cold_chunks`).
//!
//! **Instant tab switching invariant:** Every open tab keeps its hot window (`Transcript::messages`,
//! default `BG_KEEP_TAIL = 24` messages, tightening to `BG_HEAVY_KEEP_TAIL = 16` when the packable
//! complete-turn prefix retains `>= 64 KiB`, always snapped to a `Message::User` turn boundary plus
//! the full newest turn, any latest unfinished `todowrite` plan, and any saved scroll-anchor turn)
//! **uncompressed in RAM**, so switching between open tabs is `0.00 ms` with zero decompression
//! and zero HTTP requests.
//!
//! **Background and idle active-tab packing:**
//! - **Inactive background tabs** pack after cooling `>= 15 s` (`BG_IDLE`) AND clearing any `30 s`
//!   post-unpack grace (`UNPACK_GRACE`), when not shown in another window. Busy background sessions
//!   pack only older settled turns strictly before `last_user_turn_start` (never touching the live
//!   final turn or busy child subagents in the active session's family tree) when `!near_top` and
//!   free of revert/bridge/history-load/modal/shell/job guards.
//! - **The active tab** packs **only when completely idle** (`!tx.input_waiting()`, `!running`, no
//!   running descendant, `!starts`, `!t.busy()`, `!has_unsettled_work`, `!line_reveal` draining,
//!   cooled `>= 15 s` and past `UNPACK_GRACE`), bottom-pinned (`ends.at_end && !ends.due`),
//!   `!near_top`, single window (`!any_other_live_window`), with no open Find/Fork/Jump/Rewind modal
//!   or menu, no staged revert/bridge/in-flight history read/echo/running shell/job, and **strictly
//!   above the visible viewport** (`ACTIVE_VIEWPORT_MARGIN = 12` messages above the first visible
//!   turn row, keeping `>= 48` hot messages or `>= 24` when the packable prefix retains `>= 256 KiB`).
//!
//! Disjoint from `shell/tab_hibernate.rs` (which evicts entire untouched background tabs outside
//! the 2-tab MRU buffer after 90 s). Here we shrink cooling tabs into `~64 KiB` `zstd -1` (native)
//! / `flate2` (wasm32) chunks, **at most one chunk per calm poll** (`~200 µs`), using a single
//! per-server keyed wake (`cold_pack_wake_key`) with zero perpetual idle polling.

#![forbid(unsafe_code)]

mod inspect;

pub(crate) use self::inspect::{
    ColdPackInspector, ColdPackTiming, IneligibleReason, TranscriptPackClass,
};

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::time::Duration;

use opencode_kit::model::Transcript;
use rustc_hash::FxHashMap;
use rune::time::Instant;
use rune::{Tracked, WakeKey};

use self::inspect::{has_running_descendant, is_line_draining};
use super::machines::HistoryEvent;
use crate::{App, Route};

/// Hot message window kept uncompressed on idle background tabs (`0.00 ms` instant tab switch).
pub(crate) const BG_KEEP_TAIL: usize = 24;
/// Tighter hot tail allowed on idle background tabs when the packable prefix retains `>= 64 KiB`.
const BG_HEAVY_KEEP_TAIL: usize = 16;
/// Packable older-turn retained-byte threshold enabling [`BG_HEAVY_KEEP_TAIL`] on background tabs.
const BG_HEAVY_MIN_BYTES: usize = 64 * 1024;
/// Hysteresis above `BG_KEEP_TAIL` so we do not pack tiny 1–8 message prefixes on short tabs.
const BG_MIN_PACK_EXTRA: usize = 8;
/// Minimum inactive duration before a background tab's older complete turns begin packing.
const BG_IDLE: Duration = Duration::from_secs(15);
/// Extra messages kept hot above a scrolled-up background tab's saved scroll-anchor turn.
const ANCHOR_MARGIN: usize = 12;

/// Generous hot tail kept uncompressed on an idle bottom-pinned active tab.
const ACTIVE_KEEP_TAIL: usize = 48;
/// Hysteresis above `ACTIVE_KEEP_TAIL` before count-based active packing begins.
const ACTIVE_MIN_PACK_EXTRA: usize = 8;
/// Tighter active hot tail when complete turns above it retain at least [`ACTIVE_HEAVY_MIN_BYTES`].
const ACTIVE_HEAVY_KEEP_TAIL: usize = 24;
/// Packable older-turn retained-byte threshold enabling [`ACTIVE_HEAVY_KEEP_TAIL`] on active tabs.
const ACTIVE_HEAVY_MIN_BYTES: usize = 256 * 1024;
/// Minimum messages kept hot strictly above the active tab's first visible turn row.
const ACTIVE_VIEWPORT_MARGIN: usize = 12;
/// Minimum idle duration on the active tab before far-above off-viewport turns begin packing.
const ACTIVE_IDLE: Duration = Duration::from_secs(15);
/// Spare `Vec<Message>` slots kept after packing on active or live-running background tabs to
/// avoid an immediate reallocation on the next append.
const ACTIVE_VEC_CUSHION: usize = 8;

/// Grace period after any unpack (scroll-up, Ctrl+F, Rewind, Fork, Jump, bridge, history page).
const UNPACK_GRACE: Duration = Duration::from_secs(30);
/// Pacing between consecutive 1-chunk pack ticks when more chunks remain eligible.
const CHUNK_PACE: Duration = Duration::from_millis(250);

/// Domain-separation salt mixed with `ServerKey` so active and parked servers keep independent
/// cold-pack wake timers (one server entering `Idle` / `Rest` never cancels another's cooldown).
const COLD_PACK_WAKE_SALT: u64 = 0x636f_6c64_7061_636b;

fn cold_pack_wake_key(server: &opencode_kit::servers::ServerKey) -> WakeKey {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut h = DefaultHasher::new();
    COLD_PACK_WAKE_SALT.hash(&mut h);
    server.hash(&mut h);
    WakeKey::new(h.finish() | 1)
}

/// Per-session idle and post-unpack grace state tracked by [`Driver`].
#[derive(Clone, Copy, Debug)]
enum TabIdle {
    Active { idle_since: Instant, grace_until: Option<Instant> },
    Cooling { since: Instant, grace_until: Option<Instant> },
}

impl TabIdle {
    fn grace_until(self) -> Option<Instant> {
        match self {
            Self::Active { grace_until, .. } | Self::Cooling { grace_until, .. } => grace_until,
        }
    }

    fn note_unpacked(prev: Option<Self>, at: Instant, is_active: bool) -> Self {
        let until = at + UNPACK_GRACE;
        let merged = prev.and_then(Self::grace_until).map_or(until, |g| g.max(until));
        match prev {
            Some(Self::Active { idle_since, .. }) if is_active => {
                Self::Active { idle_since: idle_since.max(at), grace_until: Some(merged) }
            }
            Some(Self::Cooling { since, .. }) if !is_active => {
                Self::Cooling { since, grace_until: Some(merged) }
            }
            _ if is_active => Self::Active { idle_since: at, grace_until: Some(merged) },
            _ => Self::Cooling { since: at, grace_until: Some(merged) },
        }
    }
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
/// frames. Re-evaluates automatically when route, scroll follow, running set, pending starts,
/// session metadata (e.g. `revert`), modal overlays, unpack sequence, or resident transcript count
/// changes — zero perpetual idle polling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Fingerprint {
    route_ver: u64,
    ends_ver: u64,
    running_ver: u64,
    starts_ver: u64,
    sessions_ver: (u64, u64),
    find_ver: u64,
    fork_ver: u64,
    jump_ver: u64,
    rewind_ver: u64,
    transcripts_len: usize,
    unpack_seq: u64,
    turn_or_tool_settled_seq: u64,
    active_server_ver: u64,
}

impl Fingerprint {
    fn capture(s: &App) -> Self {
        let slots = &s.kernel.slots;
        // Omit `transcripts` and `line_hold` versions so streaming deltas never trigger scans;
        // `turn_or_tool_settled_seq` advances only on turn appends and tool/step settlements.
        Self {
            route_ver: Tracked::version(&s.route),
            ends_ver: Tracked::version(&s.timeline_fx.ends),
            running_ver: Tracked::version(&s.running),
            starts_ver: Tracked::version(&s.queue.starts),
            sessions_ver: crate::session_cost::sessions_structural_version(s),
            find_ver: slots.try_tracked(&crate::find::FIND).map_or(0, Tracked::version),
            fork_ver: slots.try_tracked(&crate::fork::FORK).map_or(0, Tracked::version),
            jump_ver: slots.try_tracked(&crate::message_nav::JUMP).map_or(0, Tracked::version),
            rewind_ver: slots.try_tracked(&crate::rewind::REWIND).map_or(0, Tracked::version),
            transcripts_len: Tracked::untracked(&s.transcripts).len(),
            unpack_seq: s.transcript_edits.unpack_seq(),
            turn_or_tool_settled_seq: s.transcript_edits.turn_or_tool_settled_seq(),
            active_server_ver: s.checkout.version(),
        }
    }
}

/// State hosted inside `session::pages::State` driving incremental 1-chunk-per-poll packing.
#[derive(Default)]
pub(super) struct Driver {
    phase: DriverPhase,
    wake_slot: WakeSlot,
    idle: FxHashMap<String, TabIdle>,
    last_fp: Option<Fingerprint>,
}

impl Driver {
    /// Called from `pages::State::rest` (no `tx` available): prunes evicted sessions and defers
    /// cancelling this server's `cold_pack_wake_key` to the next poll if currently armed.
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

    fn note_unpacked(&mut self, id: String, at: Instant, is_active: bool) {
        match self.idle.entry(id) {
            Entry::Occupied(mut e) => {
                *e.get_mut() = TabIdle::note_unpacked(Some(*e.get()), at, is_active);
            }
            Entry::Vacant(v) => {
                v.insert(TabIdle::note_unpacked(None, at, is_active));
            }
        }
    }

    fn sync_idle(
        &mut self,
        transcripts: &HashMap<String, Transcript>,
        active: Option<&str>,
        active_busy: bool,
        now: Instant,
    ) {
        self.idle.retain(|id, _| transcripts.contains_key(id));
        for id in transcripts.keys() {
            let is_active = active == Some(id.as_str());
            if let Some(slot) = self.idle.get_mut(id) {
                let prev = *slot;
                let grace = prev.grace_until().filter(|&g| now < g);
                *slot = if is_active {
                    let idle_since = match prev {
                        TabIdle::Active { idle_since, .. } if !active_busy => idle_since,
                        _ => now,
                    };
                    TabIdle::Active { idle_since, grace_until: grace }
                } else {
                    let since = match prev {
                        TabIdle::Cooling { since, .. } => since,
                        _ => now,
                    };
                    TabIdle::Cooling { since, grace_until: grace }
                };
            } else {
                let next = if is_active {
                    TabIdle::Active { idle_since: now, grace_until: None }
                } else {
                    TabIdle::Cooling { since: now, grace_until: None }
                };
                self.idle.insert(id.clone(), next);
            }
        }
    }

    /// Read-only check returning `Some(now)` only when the driver needs to run, avoiding both
    /// `borrow_mut()` and `Instant::now()` on steady-state `Idle` frames.
    fn poll_now(&self, fp: Fingerprint) -> Option<Instant> {
        if self.wake_slot == WakeSlot::CancelPending {
            return Some(Instant::now());
        }
        if fp.transcripts_len == 0 {
            return (!self.idle.is_empty() || matches!(self.phase, DriverPhase::Armed { .. }))
                .then(Instant::now);
        }
        if self.last_fp != Some(fp) {
            return Some(Instant::now());
        }
        match self.phase {
            DriverPhase::Armed { due } => {
                let now = Instant::now();
                (now >= due).then_some(now)
            }
            DriverPhase::Idle => None,
        }
    }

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
        for &state in self.idle.values() {
            if let TabIdle::Cooling { since, grace_until } = state {
                cooling_tracked_count = cooling_tracked_count.saturating_add(1);
                let elapsed = now.saturating_duration_since(since);
                let ready_at = grace_until.map_or(since + BG_IDLE, |g| (since + BG_IDLE).max(g));
                if now >= ready_at {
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

struct Candidate {
    id: String,
    keep_tail: usize,
    excess: usize,
    is_active: bool,
    is_live: bool,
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
    /// a cooled background session (or an idle bottom-pinned active session strictly above its
    /// visible viewport) per poll when `!tx.input_waiting()`. Never touches `&mut self.pages` on
    /// no-op ticks and never arms perpetual idle wakes.
    pub(super) fn poll_cold_pack(&mut self, tx: &mut rune::Tx) -> bool {
        if tx.input_waiting()
            || Tracked::untracked(&self.opening).is_some()
            || crate::launch::trace::held().is_some()
        {
            return false;
        }
        let fp = Fingerprint::capture(self);
        // Read-only fast path: skip `borrow_mut()` and `Instant::now()` when `Idle` and unchanged.
        let Some(now) = Tracked::untracked(&self.pages).cold_pack.borrow().poll_now(fp) else {
            return false;
        };
        let wake_key = cold_pack_wake_key(crate::servers::runtime::active(self));
        {
            let mut driver = Tracked::untracked(&self.pages).cold_pack.borrow_mut();
            if driver.wake_slot == WakeSlot::CancelPending {
                driver.wake_slot = WakeSlot::Synced;
                tx.cancel_wake(wake_key);
            }
            if fp.transcripts_len == 0 {
                driver.idle.clear();
                driver.last_fp = Some(fp);
                if matches!(
                    step_phase(&mut driver.phase, PhaseEvent::Completed { next_due: None }, now),
                    PhaseEffect::CancelWake
                ) {
                    tx.cancel_wake(wake_key);
                }
                drop(driver);
                self.transcript_edits.prune_unpacked(
                    Tracked::untracked(&self.transcripts),
                    now,
                    UNPACK_GRACE,
                );
                return false;
            }
            let event = if driver.last_fp != Some(fp) {
                PhaseEvent::StateChanged
            } else {
                PhaseEvent::Tick
            };
            if !matches!(step_phase(&mut driver.phase, event, now), PhaseEffect::Run) {
                return false;
            }
            driver.last_fp = Some(fp);
        }

        let active_server = crate::servers::runtime::active(self);
        let active_id: Option<String> = match Tracked::untracked(&self.route) {
            Route::Session { server, id } if server == active_server => Some(id.clone()),
            _ => None,
        };
        let unpacked = self.transcript_edits.sync_unpacked(
            Tracked::untracked(&self.transcripts),
            now,
            UNPACK_GRACE,
        );
        let active_busy = active_id.as_deref().is_some_and(|aid| {
            let running = Tracked::untracked(&self.running);
            let sessions = Tracked::untracked(&self.sessions);
            let line_hold = Tracked::untracked(&self.timeline_fx.line_hold);
            running.contains(aid)
                || has_running_descendant(sessions, running, aid)
                || Tracked::untracked(&self.queue.starts).has(aid)
                || Tracked::untracked(&self.transcripts).get(aid).is_some_and(|t| {
                    t.busy()
                        || t.has_unsettled_work(0..t.messages.len())
                        || is_line_draining(line_hold, aid, &t.messages)
                })
        });
        {
            let mut driver = Tracked::untracked(&self.pages).cold_pack.borrow_mut();
            for (id, at) in unpacked {
                let is_active = active_id.as_deref() == Some(id.as_str());
                driver.note_unpacked(id, at, is_active);
            }
            driver.sync_idle(
                Tracked::untracked(&self.transcripts),
                active_id.as_deref(),
                active_busy,
                now,
            );
        }

        let (chosen, mut next_due) = self.pick_cold_candidate(active_id.as_deref(), now);
        let mut active_packed = false;
        if let Some(cand) = chosen {
            let cushion = if cand.is_active || cand.is_live { ACTIVE_VEC_CUSHION } else { 0 };
            let packed = self
                .transcript_edits
                .edit(&mut self.transcripts, &cand.id, |t| {
                    let ok = t.pack_older_one_chunk_with_cushion(cand.keep_tail, cushion);
                    (ok.then_some(0), ok)
                })
                .unwrap_or(false);
            if packed {
                active_packed = cand.is_active;
                // Drain remaining eligible turns calmly one chunk per `CHUNK_PACE`.
                next_due = min_instant(next_due, Some(now + CHUNK_PACE));
            }
        }
        let effect = {
            let mut driver = Tracked::untracked(&self.pages).cold_pack.borrow_mut();
            step_phase(&mut driver.phase, PhaseEvent::Completed { next_due }, now)
        };
        match effect {
            PhaseEffect::WakeAfter(wait) => tx.wake_after_key(wake_key, wait),
            PhaseEffect::CancelWake => tx.cancel_wake(wake_key),
            PhaseEffect::None | PhaseEffect::Run => {}
        }
        if active_packed {
            Tracked::touch(&self.pages);
        }
        active_packed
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
        let mut active_cand: Option<Candidate> = None;
        let mut next_due: Option<Instant> = None;

        for (sid, t) in transcripts {
            if active_id == Some(sid.as_str()) {
                if let Some((avail, keep_tail, due)) = inspector.evaluate_foreground(sid, t, now) {
                    if let Some(d) = due {
                        next_due = min_instant(next_due, Some(d));
                    } else if avail > 0 {
                        active_cand = Some(Candidate {
                            id: sid.clone(),
                            keep_tail,
                            excess: avail,
                            is_active: true,
                            is_live: false,
                        });
                    }
                }
                continue;
            }
            let (class, keep_tail, due) = inspector.evaluate(sid, t, now);
            match class {
                TranscriptPackClass::BgEligibleReady { avail } => {
                    let excess = avail;
                    let take = match &best_bg {
                        None => true,
                        Some(prev) => excess > prev.excess || (excess == prev.excess && sid < &prev.id),
                    };
                    if take {
                        best_bg = Some(Candidate {
                            id: sid.clone(),
                            keep_tail,
                            excess,
                            is_active: false,
                            is_live: inspector.is_live_running(sid, t),
                        });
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
        (best_bg.or(active_cand), next_due)
    }
}

fn min_instant(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x <= y { x } else { y }),
        (x, None) => x,
        (None, y) => y,
    }
}
