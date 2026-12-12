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
//! **Off-UI compression & parked-server cooling:**
//! - Both active-server background tabs and **parked-server** transcripts follow the same
//!   background policy (`BG_KEEP_TAIL = 24`, tightening to `BG_HEAVY_KEEP_TAIL = 16` when the
//!   packable complete-turn prefix retains `>= 64 KiB`, always preserving the full newest turn,
//!   unfinished todos, and saved scroll anchors) so switching back to a parked server remains
//!   `0.00 ms`.
//! - Compression runs off the UI thread via [`PackJobState`]: `prepare_pack_prefix` snapshots one
//!   complete-turn prefix on the UI thread (`< 25 µs`), a `rune::task::spawn` worker compresses it
//!   and wakes the window, and `finish_cold_pack_job` re-checks full `ColdPackInspector`
//!   eligibility plus exact encoded-byte hash verification inside `apply_compressed_chunk` before
//!   draining `..count` (discarding stale chunks harmlessly if anything mutated in flight).
//! - **The active tab** packs **only when completely idle** (`!tx.input_waiting()`, `!running`, no
//!   running descendant, `!starts`, `!t.busy()`, `!has_unsettled_work`, `!line_reveal` draining,
//!   cooled `>= 15 s` and past `UNPACK_GRACE`), bottom-pinned (`ends.at_end && !ends.due`),
//!   `!near_top`, single window (`!any_other_live_window`), with no open Find/Fork/Jump/Rewind modal
//!   or menu, no staged revert/bridge/in-flight history read/echo/running shell/job, and **strictly
//!   above the visible viewport** (`ACTIVE_VIEWPORT_MARGIN = 12` messages above the first visible
//!   turn row, keeping `>= 48` hot messages or `>= 24` when the packable prefix retains `>= 256 KiB`).
//!
//! **INVARIANT (Desktop open-tab residency):** On native desktop, `shell/tab_hibernate.rs` NEVER
//! evicts open session tabs (it evicts only completed, non-routed, non-open-tab child subagents
//! after 30 s; only `wasm32` hibernates background tabs for grow-only linear memory and mobile
//! Safari Jetsam safety). `cold_pack` is the primary memory reducer for all open tabs across
//! active and parked servers, compressing completed off-screen turns off-UI into zstd cold chunks
//! while retaining the hot tail (`BG_KEEP_TAIL = 24`), saved scroll anchors, and unfinished work.
//! Uses a single per-server keyed wake (`cold_pack_wake_key`) with zero perpetual idle polling.

#![forbid(unsafe_code)]

mod driver;
mod inspect;

pub(crate) use self::driver::ParkedFingerprint;
pub(super) use self::driver::Driver;
#[cfg(target_arch = "wasm32")]
use self::driver::{WasmPackGateEffect, WasmPackGateEvent, step_wasm_pack_gate};
use self::driver::{
    CompletedPackJob, DriverEffect, DriverEvent, Fingerprint, PackJobEffect, PackJobEvent,
    PackJobStart, TabIdle, step_driver,
};
pub(crate) use self::inspect::{
    ColdPackInspector, ColdPackTiming, IneligibleReason, TranscriptPackClass,
};

use std::time::Duration;

use opencode_kit::model::Transcript;
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rune::{Tracked, WakeKey};

use self::inspect::{has_running_descendant, is_line_draining};
use super::machines::HistoryEvent;
use crate::{App, Route};

/// Hot message window kept uncompressed on idle background tabs (`0.00 ms` instant tab switch).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const BG_KEEP_TAIL: usize = 24;
#[cfg(target_arch = "wasm32")]
pub(crate) const BG_KEEP_TAIL: usize = 12;
/// Tighter hot tail allowed on idle background tabs when the packable prefix retains `>= 64 KiB`.
#[cfg(not(target_arch = "wasm32"))]
const BG_HEAVY_KEEP_TAIL: usize = 16;
#[cfg(target_arch = "wasm32")]
const BG_HEAVY_KEEP_TAIL: usize = 8;
/// Packable older-turn retained-byte threshold enabling [`BG_HEAVY_KEEP_TAIL`] on background tabs.
const BG_HEAVY_MIN_BYTES: usize = 64 * 1024;
/// Hysteresis above `BG_KEEP_TAIL` so we do not pack tiny 1–8 message prefixes on short tabs.
const BG_MIN_PACK_EXTRA: usize = 8;
/// Minimum inactive duration before a background tab's older complete turns begin packing.
const BG_IDLE: Duration = Duration::from_secs(15);
/// Extra messages kept hot above a scrolled-up background tab's saved scroll-anchor turn.
const ANCHOR_MARGIN: usize = 12;

/// Generous hot tail kept uncompressed on an idle bottom-pinned active tab.
#[cfg(not(target_arch = "wasm32"))]
const ACTIVE_KEEP_TAIL: usize = 48;
#[cfg(target_arch = "wasm32")]
const ACTIVE_KEEP_TAIL: usize = 24;
/// Hysteresis above `ACTIVE_KEEP_TAIL` before count-based active packing begins.
const ACTIVE_MIN_PACK_EXTRA: usize = 8;
/// Tighter active hot tail when complete turns above it retain at least [`ACTIVE_HEAVY_MIN_BYTES`].
#[cfg(not(target_arch = "wasm32"))]
const ACTIVE_HEAVY_KEEP_TAIL: usize = 24;
#[cfg(target_arch = "wasm32")]
const ACTIVE_HEAVY_KEEP_TAIL: usize = 12;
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
/// Quiet input window after user scroll/click/key before native desktop scans 40 tabs for cold packing.
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_PACK_INPUT_IDLE: Duration = Duration::from_millis(750);
/// Hard cap on consecutive scroll/input deferrals on native desktop so cold packing never starves.
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_PACK_MAX_DEFER: Duration = Duration::from_secs(2);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum NativePackGate { #[default] Ready, Deferred { since: Instant } }

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum NativePackGateEffect { Allow, Defer { until: Instant } }

#[cfg(not(target_arch = "wasm32"))]
fn step_native_pack_gate(state: &mut NativePackGate, now: Instant, interactive: bool) -> NativePackGateEffect {
    if !interactive { *state = NativePackGate::Ready; return NativePackGateEffect::Allow; }
    let since = match *state { NativePackGate::Ready => now, NativePackGate::Deferred { since } => since };
    let hard_cap = since + NATIVE_PACK_MAX_DEFER;
    if now >= hard_cap { *state = NativePackGate::Ready; return NativePackGateEffect::Allow; }
    *state = NativePackGate::Deferred { since };
    NativePackGateEffect::Defer { until: (now + CHUNK_PACE).min(hard_cap) }
}

/// Per-window untracked bounded deferral gate for native desktop cold-pack candidate scans.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct NativePackGateSlot(std::cell::Cell<NativePackGate>);

#[cfg(not(target_arch = "wasm32"))]
pub(crate) static NATIVE_PACK_GATE: opencode_kernel::Slot<NativePackGateSlot> = opencode_kernel::Slot::new();

/// Domain-separation salt mixed with `ServerKey` so active and parked servers keep independent
/// cold-pack wake timers (one server entering `Settled` / `Rest` never cancels another's cooldown).
const COLD_PACK_WAKE_SALT: u64 = 0x636f_6c64_7061_636b;

fn cold_pack_wake_key(server: &ServerKey) -> WakeKey {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut h = DefaultHasher::new();
    COLD_PACK_WAKE_SALT.hash(&mut h);
    server.hash(&mut h);
    WakeKey::new(h.finish() | 1)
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
        // Enter `Settling` just like `land_polled_page` on `page.history`: wait one frame for
        // anchoring to commit, then reconcile proximity from raw state and drawn rects.
        self.pages.note_page_landed(id, tx);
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

    /// Unpacks only the cold suffix down to the chunk containing a staged/committed revert
    /// `boundary` (or one chunk earlier when `boundary` sits at that chunk's start) using
    /// `ColdChunks`'s `O(1)` directory, instead of unpacking every cold chunk back to turn 0
    /// (IDs do not sort in transcript order, `opencode#68219`).
    pub(crate) fn unpack_cold_for_revert(&mut self, id: &str, boundary: &str) -> bool {
        let needs = Tracked::untracked(&self.transcripts).get(id).is_some_and(|t| {
            t.has_cold() && !t.contains_hot_id(boundary) && t.cold.contains_id(boundary)
        });
        if !needs {
            return false;
        }
        self.transcript_edits
            .edit(&mut self.transcripts, id, |t| {
                let n = t.unpack_to_id_for_revert(boundary);
                ((n > 0).then_some(0), n)
            })
            .unwrap_or(0)
            > 0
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
    /// open session's timeline nears the top (`NearTopState`).
    pub(super) fn load_older(&mut self, tx: &mut rune::Tx, landed_this_poll: bool) -> bool {
        let Route::Session { id, .. } = &*self.route else { return false };
        let ends = Tracked::untracked(&self.timeline_fx.ends);
        let at_end_or_due = ends.at_end(id) || ends.due(id);
        let rect_near = ends
            .recall
            .scroll_offset(id)
            .map(|y| y < session_view::timeline::NEAR_TOP_PT);
        let (is_near, touched) = self.pages.near_top.borrow_mut().reconcile_poll(
            id,
            at_end_or_due,
            landed_this_poll,
            rect_near,
        );
        if touched {
            rune::Tracked::touch(self.pages.near_top_track.as_ref());
        }
        if !is_near {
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
    /// a cooled background/parked session (or an idle bottom-pinned active session strictly above
    /// its visible viewport) per poll when `!tx.input_waiting()`. Compression runs off the UI
    /// thread via [`PackJobState`]; never touches `&mut self.pages` on no-op ticks and never arms
    /// perpetual idle wakes.
    pub(super) fn poll_cold_pack(&mut self, tx: &mut rune::Tx) -> bool {
        if Tracked::untracked(&self.opening).is_some() || crate::launch::trace::held().is_some() {
            if Tracked::untracked(&self.pages).cold_pack.borrow().needs_deferred_retry() {
                tx.wake_after_key(cold_pack_wake_key(crate::servers::runtime::active(self)), CHUNK_PACE);
            }
            return false;
        }
        let fp = Fingerprint::capture(self);
        // Read-only fast path: skip `borrow_mut()` and `Instant::now()` when `Settled` and
        // unchanged, or while an off-UI compression worker is still running.
        let Some(now) = Tracked::untracked(&self.pages).cold_pack.borrow().poll_now(fp) else {
            return false;
        };
        let active_server = crate::servers::runtime::active(self).clone();
        let wake_key = cold_pack_wake_key(&active_server);
        // Always drain already-completed off-UI pack jobs first so continuous input never strands them.
        let completed_job = {
            let mut driver = Tracked::untracked(&self.pages).cold_pack.borrow_mut();
            if matches!(step_driver(&mut driver.state, DriverEvent::ClearCancel, now), DriverEffect::CancelWake) {
                tx.cancel_wake(wake_key);
            }
            match driver.job.step(PackJobEvent::TakeReady) {
                PackJobEffect::Completed(job) => Some(job),
                PackJobEffect::None => None,
            }
        };
        if let Some(job) = completed_job {
            return self.finish_cold_pack_job(job, &active_server, wake_key, now, tx);
        }
        #[cfg(target_arch = "wasm32")]
        if tx.input_waiting() {
            return self.finish_cold_pack_phase(wake_key, Some(now + CHUNK_PACE), fp, now, false, tx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let interactive = tx.input_waiting()
                || tx.pressing()
                || tx.is_app_dragging()
                || crate::tick::is_resize_dragging(self)
                || crate::tick::is_scroll_or_drag_active()
                || rune::last_input()
                    .is_some_and(|at| now.saturating_duration_since(at) < NATIVE_PACK_INPUT_IDLE);
            let slot = self.kernel.slots.untracked(&NATIVE_PACK_GATE);
            let mut gate = slot.0.get();
            let effect = step_native_pack_gate(&mut gate, now, interactive);
            slot.0.set(gate);
            if let NativePackGateEffect::Defer { until } = effect {
                return self.finish_cold_pack_phase(wake_key, Some(until), fp, now, false, tx);
            }
        }

        let pfp = fp.parked();
        if fp.transcripts_len == 0 {
            let effect = {
                let mut driver = Tracked::untracked(&self.pages).cold_pack.borrow_mut();
                driver.idle.clear();
                step_driver(&mut driver.state, DriverEvent::Completed { next_due: None, fp, parked_fp: pfp }, now)
            };
            apply_driver_effect(tx, wake_key, effect);
            self.transcript_edits.prune_unpacked(
                Tracked::untracked(&self.transcripts),
                now,
                UNPACK_GRACE,
            );
            return false;
        }

        let active_id: Option<String> = match Tracked::untracked(&self.route) {
            Route::Session { server, id } if *server == active_server => Some(id.clone()),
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
        #[cfg(target_arch = "wasm32")]
        let chosen = match chosen {
            Some(cand) => {
                let interactive = tx.pressing()
                    || tx.is_app_dragging()
                    || crate::tick::is_resize_dragging(self)
                    || crate::tick::is_scroll_or_drag_active();
                let effect = {
                    let mut driver = Tracked::untracked(&self.pages).cold_pack.borrow_mut();
                    step_wasm_pack_gate(
                        &mut driver.wasm_gate,
                        WasmPackGateEvent::CandidateReady {
                            now,
                            last_input: rune::last_input(),
                            interactive,
                        },
                    )
                };
                match effect {
                    WasmPackGateEffect::Defer { until } => {
                        next_due = min_instant(next_due, Some(until));
                        None
                    }
                    WasmPackGateEffect::Allow => Some(cand),
                }
            }
            None => {
                let mut driver = Tracked::untracked(&self.pages).cold_pack.borrow_mut();
                let _ = step_wasm_pack_gate(&mut driver.wasm_gate, WasmPackGateEvent::Reset);
                None
            }
        };
        if let Some(cand) = chosen {
            let cushion = if cand.is_active || cand.is_live { ACTIVE_VEC_CUSHION } else { 0 };
            let prepared = Tracked::untracked(&self.transcripts)
                .get(&cand.id)
                .and_then(|t| t.prepare_pack_prefix(cand.keep_tail));
            if let Some(prepared) = prepared {
                let async_waker = (!crate::headless() || crate::harness_writes())
                    .then(|| {
                        Tracked::untracked(&self.waker)
                            .clone()
                            .or_else(|| Tracked::untracked(&self.pages).wake.borrow().clone())
                    })
                    .flatten();
                if let Some(waker) = async_waker {
                    let count = prepared.count();
                    let first_id = prepared.first_id().to_owned();
                    let last_id = prepared.last_id().to_owned();
                    let own_ver = self.transcript_edits.own_version(
                        Tracked::id(&self.transcripts),
                        Tracked::version(&self.transcripts),
                        &cand.id,
                        true,
                    );
                    let (out, rx) = std::sync::mpsc::channel();
                    let spawned = rune::task::spawn_background("cold-pack", move || {
                        let chunk = prepared.compress();
                        if out.send(chunk).is_ok() {
                            waker();
                        }
                    });
                    if spawned.is_ok() {
                        let effect = {
                            let mut driver = Tracked::untracked(&self.pages).cold_pack.borrow_mut();
                            driver.job.step(PackJobEvent::Start(PackJobStart {
                                server: active_server,
                                session: cand.id,
                                count,
                                first_id,
                                last_id,
                                own_ver,
                                cushion,
                                is_active: cand.is_active,
                                rx,
                            }));
                            step_driver(
                                &mut driver.state,
                                DriverEvent::Completed { next_due: None, fp, parked_fp: pfp },
                                now,
                            )
                        };
                        apply_driver_effect(tx, wake_key, effect);
                        return false;
                    }
                    next_due = min_instant(next_due, Some(now + CHUNK_PACE));
                } else {
                    let count = prepared.count();
                    let first_id = prepared.first_id().to_owned();
                    let last_id = prepared.last_id().to_owned();
                    let chunk = prepared.compress();
                    let packed = self
                        .transcript_edits
                        .edit(&mut self.transcripts, &cand.id, |t| {
                            let ok = t.apply_compressed_chunk(chunk, &first_id, &last_id, count, cushion);
                            (ok.then_some(0), ok)
                        })
                        .unwrap_or(false);
                    if packed {
                        active_packed = cand.is_active;
                        next_due = min_instant(next_due, Some(now + CHUNK_PACE));
                    }
                }
            }
        }
        let post_fp = Fingerprint::capture(self);
        self.finish_cold_pack_phase(wake_key, next_due, post_fp, now, active_packed, tx)
    }

    fn finish_cold_pack_job(
        &mut self,
        job: CompletedPackJob,
        active_server: &ServerKey,
        wake_key: WakeKey,
        now: Instant,
        tx: &mut rune::Tx,
    ) -> bool {
        let mut active_packed = false;
        if let Some(chunk) = job.chunk && job.server == *active_server {
            let active_id: Option<String> = match Tracked::untracked(&self.route) {
                Route::Session { server, id } if server == active_server => Some(id.clone()),
                _ => None,
            };
            let prefix_untouched = self
                .transcript_edits
                .changed_from(
                    Tracked::id(&self.transcripts),
                    Tracked::version(&self.transcripts),
                    &job.session,
                    Tracked::untracked(&self.transcripts).contains_key(&job.session),
                    job.own_ver,
                )
                .is_none_or(|low| low >= job.count);
            let eligible = prefix_untouched && {
                let inspector = ColdPackInspector::capture_with_active(self, active_id.as_deref());
                Tracked::untracked(&self.transcripts)
                    .get(&job.session)
                    .is_some_and(|t| inspector.can_apply_job(&job.session, t, job.count, job.is_active, now))
            };
            if eligible {
                let packed = self
                    .transcript_edits
                    .edit(&mut self.transcripts, &job.session, |t| {
                        let ok = t.apply_compressed_chunk(chunk, &job.first_id, &job.last_id, job.count, job.cushion);
                        (ok.then_some(0), ok)
                    })
                    .unwrap_or(false);
                if packed {
                    active_packed = job.is_active;
                }
            }
        }
        let fp = Fingerprint::capture(self);
        // Re-evaluate remaining eligible chunks calmly after `CHUNK_PACE` (or settle to `Settled`).
        self.finish_cold_pack_phase(wake_key, Some(now + CHUNK_PACE), fp, now, active_packed, tx)
    }

    fn finish_cold_pack_phase(
        &mut self,
        wake_key: WakeKey,
        next_due: Option<Instant>,
        fp: Fingerprint,
        now: Instant,
        active_packed: bool,
        tx: &mut rune::Tx,
    ) -> bool {
        let effect = {
            let mut driver = Tracked::untracked(&self.pages).cold_pack.borrow_mut();
            step_driver(
                &mut driver.state,
                DriverEvent::Completed { next_due, fp, parked_fp: fp.parked() },
                now,
            )
        };
        apply_driver_effect(tx, wake_key, effect);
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

#[inline]
fn apply_driver_effect(tx: &mut rune::Tx, wake_key: WakeKey, effect: DriverEffect) {
    match effect {
        DriverEffect::WakeAfter(wait) => tx.wake_after_key(wake_key, wait),
        DriverEffect::CancelWake => tx.cancel_wake(wake_key),
        DriverEffect::None => {}
    }
}

fn min_instant(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x <= y { x } else { y }),
        (x, None) => x,
        (None, y) => y,
    }
}

/// Explicit state machine tracking timeline top proximity across `El::on_near_top_if`,
/// bottom-pinned short-overflow sessions (`max < 200 pt`), and post-page-load anchoring frames.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum NearTopState {
    #[default]
    Far,
    /// Scrollport reported `offset < NEAR_TOP_PT` while pinned at the bottom (`at_end || due`).
    AtBottomNear(String),
    /// Actively near top and off bottom (`!at_end && !due`).
    Near(String),
    /// A history page / cold unpack just landed; wait one post-layout frame before reconciling.
    Settling { session: String, raw_still_near: bool },
}

impl NearTopState {
    #[inline]
    pub(super) fn active_str(&self) -> &str {
        match self {
            Self::Near(s) => s.as_str(),
            Self::Far | Self::AtBottomNear(_) | Self::Settling { .. } => "",
        }
    }

    #[inline]
    pub(super) fn is_active_for(&self, id: &str) -> bool {
        matches!(self, Self::Near(s) if s == id)
    }

    #[inline]
    pub(super) fn wants_poll(&self, id: &str) -> bool {
        matches!(self, Self::Near(s) | Self::Settling { session: s, .. } if s == id)
    }

    /// Updates from an `El::on_near_top_if` crossing; returns whether `active_str()` changed.
    pub(super) fn on_raw(&mut self, id: &str, raw_near: bool, at_end_or_due: bool) -> bool {
        let was_active_for_id = self.is_active_for(id);
        let was_active_any = matches!(self, Self::Near(_));
        if raw_near {
            *self = if at_end_or_due { Self::AtBottomNear(id.to_owned()) } else { Self::Near(id.to_owned()) };
            (was_active_any && !was_active_for_id) || self.is_active_for(id) != was_active_for_id
        } else {
            if self.matches_session(id) { *self = Self::Far; }
            was_active_for_id
        }
    }

    /// Enters `Settling` after a history page or cold chunk lands; returns whether active changed.
    pub(super) fn on_page_landed(&mut self, id: &str) -> bool {
        let was_active = self.is_active_for(id);
        let raw_still_near = matches!(
            self,
            Self::Near(s) | Self::AtBottomNear(s) if s == id
        ) || matches!(self, Self::Settling { session: s, raw_still_near: true } if s == id);
        if raw_still_near || was_active {
            *self = Self::Settling { session: id.to_owned(), raw_still_near };
        }
        was_active
    }

    /// Clears state for `id` (or all sessions when `None`); returns whether active changed.
    pub(super) fn clear(&mut self, id: Option<&str>) -> bool {
        let was_active = match id {
            Some(id) => self.is_active_for(id),
            None => matches!(self, Self::Near(_)),
        };
        let hit = match id {
            Some(id) => self.matches_session(id),
            None => !matches!(self, Self::Far),
        };
        if hit {
            *self = Self::Far;
        }
        was_active
    }

    /// Reconciles effective near-top state during `load_older`, returning `(is_near, active_changed)`.
    pub(super) fn reconcile_poll(
        &mut self,
        id: &str,
        at_end_or_due: bool,
        landed_this_poll: bool,
        rect_near: Option<bool>,
    ) -> (bool, bool) {
        let was_active = self.is_active_for(id);
        if at_end_or_due {
            if matches!(self, Self::Near(s) if s == id) {
                *self = Self::AtBottomNear(id.to_owned());
            }
            return (false, self.is_active_for(id) != was_active);
        }
        match self {
            Self::Near(s) if s == id => (true, false),
            Self::AtBottomNear(s) if s == id => {
                if rect_near != Some(false) {
                    *self = Self::Near(id.to_owned());
                    (true, true)
                } else {
                    *self = Self::Far;
                    (false, false)
                }
            }
            Self::Settling { session, raw_still_near } if session == id => {
                if landed_this_poll {
                    return (false, false);
                }
                if rect_near.unwrap_or(*raw_still_near) {
                    *self = Self::Near(id.to_owned());
                    (true, true)
                } else {
                    *self = Self::Far;
                    (false, false)
                }
            }
            _ => {
                if !landed_this_poll && rect_near == Some(true) {
                    *self = Self::Near(id.to_owned());
                    (true, true)
                } else {
                    (false, false)
                }
            }
        }
    }

    #[inline]
    fn matches_session(&self, id: &str) -> bool {
        matches!(
            self,
            Self::Near(s) | Self::AtBottomNear(s) | Self::Settling { session: s, .. } if s == id
        )
    }
}
