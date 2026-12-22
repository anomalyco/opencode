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
//! - Encoding and compression run off the UI thread on native via [`PackJobState`]:
//!   `stage_pack_prefix` plans and clones one complete-turn prefix (zero decompression on the UI
//!   thread), a `rune::task::spawn_background` worker encodes and compresses it (falling back to
//!   `prepare_pack_prefix` on `wasm32` or inline), and `finish_cold_pack_job` re-checks full
//!   `ColdPackInspector` eligibility plus zero-decompression storage-hash verification before
//!   draining `..count` and offloading the drained messages via `ColdPackHost::drop_messages_off_ui`.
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

use std::time::Duration;

use opencode_kit::model::{ColdChunk, Transcript};
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rune::{Tx, WakeKey, Waker};

use super::driver::{
    CompletedPackJob, DriverEffect, DriverEvent, PackJobEffect, PackJobEvent, PackJobStart,
    step_driver,
};
#[cfg(target_arch = "wasm32")]
use super::driver::{WasmPackGateEffect, WasmPackGateEvent, step_wasm_pack_gate};
#[cfg(not(target_arch = "wasm32"))]
use super::host::NativePackGate;
use super::host::{ColdPackHost, Fingerprint, PackGuard, PageAction, SessionGuard, UnpackSync};
#[cfg(target_arch = "wasm32")]
use super::inspect::has_running_descendant;
use super::inspect::{ColdPackInspector, TranscriptPackClass, is_line_draining};
use super::near_top::due_row_cold_chunk;

/// Hot message window kept uncompressed on idle background tabs (`0.00 ms` instant tab switch).
#[cfg(not(target_arch = "wasm32"))]
pub const BG_KEEP_TAIL: usize = 24;
#[cfg(target_arch = "wasm32")]
pub const BG_KEEP_TAIL: usize = 12;
/// Tighter hot tail allowed on idle background tabs when the packable prefix retains `>= 64 KiB`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const BG_HEAVY_KEEP_TAIL: usize = 16;
#[cfg(target_arch = "wasm32")]
pub(super) const BG_HEAVY_KEEP_TAIL: usize = 8;
/// Packable older-turn retained-byte threshold enabling [`BG_HEAVY_KEEP_TAIL`] on background tabs.
pub(super) const BG_HEAVY_MIN_BYTES: usize = 64 * 1024;
/// Hysteresis above `BG_KEEP_TAIL` so we do not pack tiny 1–8 message prefixes on short tabs.
pub(super) const BG_MIN_PACK_EXTRA: usize = 8;
/// Minimum inactive duration before a background tab's older complete turns begin packing.
pub(super) const BG_IDLE: Duration = Duration::from_secs(15);
/// Extra messages kept hot above a scrolled-up background tab's saved scroll-anchor turn.
pub(super) const ANCHOR_MARGIN: usize = 12;

/// Generous hot tail kept uncompressed on an idle bottom-pinned active tab.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const ACTIVE_KEEP_TAIL: usize = 48;
#[cfg(target_arch = "wasm32")]
pub(super) const ACTIVE_KEEP_TAIL: usize = 24;
/// Hysteresis above `ACTIVE_KEEP_TAIL` before count-based active packing begins.
pub(super) const ACTIVE_MIN_PACK_EXTRA: usize = 8;
/// Tighter active hot tail when complete turns above it retain at least [`ACTIVE_HEAVY_MIN_BYTES`].
#[cfg(not(target_arch = "wasm32"))]
pub(super) const ACTIVE_HEAVY_KEEP_TAIL: usize = 24;
#[cfg(target_arch = "wasm32")]
pub(super) const ACTIVE_HEAVY_KEEP_TAIL: usize = 12;
/// Packable older-turn retained-byte threshold enabling [`ACTIVE_HEAVY_KEEP_TAIL`] on active tabs.
pub(super) const ACTIVE_HEAVY_MIN_BYTES: usize = 256 * 1024;
/// Minimum messages kept hot strictly above the active tab's first visible turn row.
pub(super) const ACTIVE_VIEWPORT_MARGIN: usize = 12;
/// Minimum idle duration on the active tab before far-above off-viewport turns begin packing.
pub(super) const ACTIVE_IDLE: Duration = Duration::from_secs(15);
/// Spare `Vec<Message>` slots kept after packing on active or live-running background tabs to
/// avoid an immediate reallocation on the next append.
const ACTIVE_VEC_CUSHION: usize = 8;

/// Grace period after any unpack (scroll-up, Ctrl+F, Rewind, Fork, Jump, bridge, history page).
pub(super) const UNPACK_GRACE: Duration = Duration::from_secs(30);
/// Pacing between consecutive 1-chunk pack ticks when more chunks remain eligible.
pub(super) const CHUNK_PACE: Duration = Duration::from_millis(250);
/// Maximum uncompressed raw cold-chunk bytes unpacked in one `read_toward_place` tick
/// (always unpacking at least the newest chunk so oversized single turns still progress).
const COLD_UNPACK_RETURN_MAX_BYTES: usize = 512 * 1024;
/// Quiet input window after user scroll/click/key before native desktop scans 40 tabs for cold packing.
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_PACK_INPUT_IDLE: Duration = Duration::from_millis(750);
/// Hard cap on consecutive scroll/input deferrals on native desktop so cold packing never starves.
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_PACK_MAX_DEFER: Duration = Duration::from_secs(2);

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

/// Domain-separation salt mixed with `ServerKey` so active and parked servers keep independent
/// cold-pack wake timers (one server entering `Settled` / `Rest` never cancels another's cooldown).
const COLD_PACK_WAKE_SALT: u64 = 0x636f_6c64_7061_636b;

pub(super) fn cold_pack_wake_key(server: &ServerKey) -> WakeKey {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut h = DefaultHasher::new();
    COLD_PACK_WAKE_SALT.hash(&mut h);
    server.hash(&mut h);
    WakeKey::new(h.finish() | 1)
}

/// Returns `true` while the active session `aid` has live, pending, unsettled, or line-draining
/// work so `TabIdle::Active::idle_since` keeps resetting in both loaded and unloaded `wasm32`
/// paths instead of skipping the `ACTIVE_IDLE` cooldown once the chunk loads.
#[cfg(target_arch = "wasm32")]
pub(super) fn active_busy(host: &dyn ColdPackHost, aid: &str) -> bool {
    active_busy_with(host, aid, || {
        let refs = host.refs();
        has_running_descendant(refs.sessions, refs.running, aid)
    })
}

fn active_busy_with(host: &dyn ColdPackHost, aid: &str, has_descendant: impl FnOnce() -> bool) -> bool {
    let refs = host.refs();
    refs.running.contains(aid)
        || has_descendant()
        || host.session_guard(aid, SessionGuard::HasPendingStart)
        || refs.transcripts.get(aid).is_some_and(|t| {
            t.busy()
                || t.has_unsettled_work(0..t.messages.len())
                || is_line_draining(refs.line_hold, aid, &t.messages)
        })
}

struct Candidate {
    id: String,
    keep_tail: usize,
    excess: usize,
    is_active: bool,
    is_live: bool,
}

/// Unpacks the newest cold chunk for `id` (`< 0.5 ms`), adjusting scroll anchoring identically
/// to prepending an older HTTP history page (`VirtualList::anchor_delta`).
fn unpack_one_cold(host: &mut dyn ColdPackHost, id: &str, tx: &mut Tx) -> bool {
    if !host.refs().transcripts.get(id).is_some_and(Transcript::has_cold) {
        return false;
    }
    let mut added = 0;
    host.edit_transcript(id, &mut |t| {
        added = t.unpack_latest_cold();
        (added > 0).then_some(0)
    });
    if added == 0 {
        return false;
    }
    // Enter `Settling` just like `land_polled_page` on `page.history`: wait one frame for
    // anchoring to commit, then reconcile proximity from raw state and drawn rects.
    host.page_action(id, PageAction::LandOrProgress, tx);
    true
}

/// Unpacks every cold chunk for `id` (used for Ctrl+F, Jump to message, Fork, Rewind, nav).
pub fn unpack_all_cold(host: &mut dyn ColdPackHost, id: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))] { unpack_all_cold_impl(host, id) }
    #[cfg(target_arch = "wasm32")] { super::split::unpack_all_cold(host, id) }
}

pub(super) fn unpack_all_cold_impl(host: &mut dyn ColdPackHost, id: &str) -> bool {
    if !host.refs().transcripts.get(id).is_some_and(Transcript::has_cold) {
        return false;
    }
    let mut added = 0;
    host.edit_transcript(id, &mut |t| {
        added = t.unpack_all();
        (added > 0).then_some(0)
    });
    added > 0
}

/// Unpacks the cold suffix needed for a staged/committed revert `boundary` (down to the
/// chunk containing `boundary`, or one chunk earlier when `boundary` sits at that chunk's
/// start, or all cold chunks when `boundary` is absent from the cold directory so pre-revert
/// turns remain visible instead of leaving a blank timeline).
pub fn unpack_cold_for_revert(host: &mut dyn ColdPackHost, id: &str, boundary: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))] { unpack_cold_for_revert_impl(host, id, boundary) }
    #[cfg(target_arch = "wasm32")] { super::split::unpack_cold_for_revert(host, id, boundary) }
}

pub(super) fn unpack_cold_for_revert_impl(host: &mut dyn ColdPackHost, id: &str, boundary: &str) -> bool {
    let needs = host
        .refs()
        .transcripts
        .get(id)
        .is_some_and(|t| t.has_cold() && t.hot_index_of(boundary).is_none_or(|pos| pos == 0));
    if !needs {
        return false;
    }
    let mut added = 0;
    host.edit_transcript(id, &mut |t| {
        added = t.unpack_to_id_for_revert(boundary);
        (added > 0).then_some(0)
    });
    added > 0
}

fn return_unpack_start(chunks: &[ColdChunk], stop_idx: usize) -> Option<usize> {
    let mut from_idx = chunks.len().checked_sub(1)?;
    let stop_idx = stop_idx.min(from_idx);
    let mut raw_bytes = chunks[from_idx].raw_len();
    while from_idx > stop_idx {
        let next = from_idx - 1;
        let next_bytes = raw_bytes.saturating_add(chunks[next].raw_len());
        if next_bytes > COLD_UNPACK_RETURN_MAX_BYTES {
            break;
        }
        from_idx = next;
        raw_bytes = next_bytes;
    }
    Some(from_idx)
}

/// A place coming back whose row is older than what's loaded (`session_view::returning`)
/// unpacks one bounded suffix batch of local cold chunks per tick (up to
/// `COLD_UNPACK_RETURN_MAX_BYTES` raw or the indexed target chunk, whichever is smaller; always
/// at least one chunk), checking `land_place` once the target chunk is reached, then reads HTTP
/// history a page at a time — giving up immediately only when live history is explicitly
/// `Exhausted`.
pub fn read_toward_place(host: &mut dyn ColdPackHost, id: &str, tx: &mut Tx) -> bool {
    #[cfg(not(target_arch = "wasm32"))] { read_toward_place_impl(host, id, tx) }
    #[cfg(target_arch = "wasm32")] { super::split::read_toward_place(host, id, tx) }
}

pub(super) fn read_toward_place_impl(host: &mut dyn ColdPackHost, id: &str, tx: &mut Tx) -> bool {
    let (is_due, target_idx, has_cold) = {
        let refs = host.refs();
        let is_due = refs.ends.due(id);
        let transcript = refs.transcripts.get(id);
        let has_cold = transcript.is_some_and(Transcript::has_cold);
        let target_idx = (is_due && has_cold)
            .then(|| {
                refs.ends
                    .due_row(id)
                    .and_then(|row| transcript.and_then(|t| due_row_cold_chunk(t, row)))
            })
            .flatten();
        (is_due, target_idx, has_cold)
    };
    let mut unpacked_any = false;
    if has_cold {
        let mut added = 0;
        let mut left = 0;
        let stop_idx = target_idx.unwrap_or(if is_due { 0 } else { usize::MAX });
        host.edit_transcript(id, &mut |t| {
            let chunks = t.cold_chunks();
            let len = chunks.len();
            let from_idx = return_unpack_start(chunks, stop_idx)?;
            added = if from_idx + 1 == len {
                t.unpack_latest_cold()
            } else {
                t.unpack_from(from_idx)
            };
            left = t.cold_chunks().len();
            (added > 0).then_some(0)
        });
        if added > 0 {
            unpacked_any = true;
            let reached = target_idx.is_none_or(|idx| left <= idx);
            if reached && host.page_action(id, PageAction::LandOrProgress, tx) {
                return true;
            }
            if !host.refs().ends.due(id) {
                if !reached {
                    host.page_action(id, PageAction::NoteLanded, tx);
                }
                return true;
            }
            if !reached {
                host.page_action(id, PageAction::NoteLandedAndProgress, tx);
            }
            if left > 0 {
                tx.wake_after(Duration::ZERO);
                return true;
            }
        }
    }
    let has_cold = host.refs().transcripts.get(id).is_some_and(Transcript::has_cold);
    if is_due && !has_cold && host.session_guard(id, SessionGuard::ReturnHistoryExhausted) {
        host.page_action(id, PageAction::ForgetReturn, tx);
        tx.wake_after(Duration::ZERO);
        return true;
    }
    host.page_action(id, PageAction::RequestOlder, tx) || unpacked_any
}

/// Unpack one cold chunk first, then use the same older-page request for Find and scrolling.
pub fn read_older(host: &mut dyn ColdPackHost, id: &str, tx: &mut Tx) -> bool {
    #[cfg(not(target_arch = "wasm32"))] { read_older_impl(host, id, tx) }
    #[cfg(target_arch = "wasm32")] { super::split::read_older(host, id, tx) }
}

pub(super) fn read_older_impl(host: &mut dyn ColdPackHost, id: &str, tx: &mut Tx) -> bool {
    if unpack_one_cold(host, id, tx) {
        return true;
    }
    host.page_action(id, PageAction::RequestOlder, tx)
}

/// A pinned page with nowhere to scroll still needs history. Leave the spinner and
/// context-window reads tied to a real top scroll. The history machine owns retries.
pub fn needs_history_fill(host: &dyn ColdPackHost, id: &str, landed: bool) -> bool {
    let refs = host.refs();
    let ends = refs.ends;
    !ends.due(id)
        && ends.at_end(id)
        && (landed || ends.recall.fits_viewport(id))
        && (refs.transcripts.get(id).is_some_and(Transcript::has_cold)
            || host.session_guard(id, SessionGuard::CanFillHistory))
        && host.guard(PackGuard::SessionTimelineVisible)
}

/// Unpacks one local cold chunk FIRST before sending an older HTTP history request when the
/// open session's timeline nears the top (`NearTopState`).
pub fn load_older(host: &mut dyn ColdPackHost, tx: &mut Tx, landed_this_poll: bool) -> bool {
    let (id, fill) = {
        let host: &dyn ColdPackHost = host;
        let Some(routed) = host.routed_session() else { return false };
        let refs = host.refs();
        let ends = refs.ends;
        let at_end_or_due = ends.at_end(routed.id) || ends.due(routed.id);
        let rect_near = ends
            .recall
            .scroll_offset(routed.id)
            .map(|y| y < session_view::timeline::NEAR_TOP_PT);
        let is_near = host.reconcile_near_top(routed.id, at_end_or_due, landed_this_poll, rect_near);
        let revert_blank = routed.revert.is_some_and(|b| {
            refs.transcripts.get(routed.id).is_some_and(|t| t.visible_len(Some(b)) == 0)
        });
        let fill = !is_near && !revert_blank;
        if fill && !needs_history_fill(host, routed.id, landed_this_poll) {
            return false;
        }
        (routed.id.to_owned(), fill)
    };
    if !fill {
        return read_older(host, &id, tx);
    }
    // Multiple polls can run before a paint. Never use a pre-prepend height twice.
    let changed = !landed_this_poll && read_older(host, &id, tx);
    if landed_this_poll || changed {
        host.refs().ends.recall.clear_viewport(&id);
        tx.wake_after(Duration::ZERO);
    }
    changed
}

/// Calm-tick incremental driver: packs **at most ONE** `~64 KiB` chunk of complete turns from
/// a cooled background/parked session (or an idle bottom-pinned active session strictly above
/// its visible viewport) per poll when `!tx.input_waiting()`. Compression runs off the UI
/// thread via [`PackJobState`]; never touches the host's pages cell on no-op ticks and never
/// arms perpetual idle wakes.
pub fn poll_cold_pack(host: &mut dyn ColdPackHost, tx: &mut Tx) -> bool {
    #[cfg(not(target_arch = "wasm32"))] { poll_cold_pack_impl(host, tx) }
    #[cfg(target_arch = "wasm32")] { super::split::poll_cold_pack(host, tx) }
}

pub(super) fn poll_cold_pack_impl(host: &mut dyn ColdPackHost, tx: &mut Tx) -> bool {
    if host.guard(PackGuard::OpeningOrTraceHeld) {
        if host.refs().driver.borrow().needs_deferred_retry() {
            tx.wake_after_key(cold_pack_wake_key(host.active_server()), CHUNK_PACE);
        }
        return false;
    }
    let fp = host.fingerprint();
    // Read-only fast path: skip `borrow_mut()` and `Instant::now()` when `Settled` and
    // unchanged, or while an off-UI compression worker is still running.
    let Some(now) = host.refs().driver.borrow().poll_now(fp) else {
        return false;
    };
    let active_server = host.active_server().clone();
    let wake_key = cold_pack_wake_key(&active_server);
    // Always drain already-completed off-UI pack jobs first so continuous input never strands them.
    let completed_job = {
        let refs = host.refs();
        let mut driver = refs.driver.borrow_mut();
        if matches!(step_driver(&mut driver.state, DriverEvent::ClearCancel, now), DriverEffect::CancelWake) {
            tx.cancel_wake(wake_key);
        }
        match driver.job.step(PackJobEvent::TakeReady) {
            PackJobEffect::Completed(job) => Some(job),
            PackJobEffect::None => None,
        }
    };
    if let Some(job) = completed_job {
        return finish_cold_pack_job(host, job, &active_server, wake_key, now, tx);
    }
    #[cfg(target_arch = "wasm32")]
    if tx.input_waiting() {
        return finish_cold_pack_phase(host, wake_key, Some(now + CHUNK_PACE), fp, now, false, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let interactive = tx.input_waiting()
            || tx.pressing()
            || tx.is_app_dragging()
            || host.guard(PackGuard::ResizeOrScrollActive)
            || rune::last_input()
                .is_some_and(|at| now.saturating_duration_since(at) < NATIVE_PACK_INPUT_IDLE);
        let gate_cell = host.native_pack_gate();
        let mut gate = gate_cell.get();
        let effect = step_native_pack_gate(&mut gate, now, interactive);
        gate_cell.set(gate);
        if let NativePackGateEffect::Defer { until } = effect {
            return finish_cold_pack_phase(host, wake_key, Some(until), fp, now, false, tx);
        }
    }

    let pfp = fp.parked();
    if fp.transcripts_len == 0 {
        let effect = {
            let refs = host.refs();
            let mut driver = refs.driver.borrow_mut();
            driver.idle.clear();
            step_driver(&mut driver.state, DriverEvent::Completed { next_due: None, fp, parked_fp: pfp }, now)
        };
        apply_driver_effect(tx, wake_key, effect);
        host.sync_unpacked(now, UNPACK_GRACE, UnpackSync::Prune);
        return false;
    }

    let active_id: Option<String> = host.refs().active_session.map(str::to_owned);
    let unpacked = host.sync_unpacked(now, UNPACK_GRACE, UnpackSync::Collect);
    let (chosen, mut next_due) = {
        let host: &dyn ColdPackHost = host;
        let refs = host.refs();
        let active_ref = active_id.as_deref();
        let inspector = ColdPackInspector::capture_with_active(host, active_ref);
        let busy = active_ref.is_some_and(|aid| {
            active_busy_with(host, aid, || inspector.has_running_descendant(aid))
        });
        let mut driver = refs.driver.borrow_mut();
        for (id, at) in unpacked {
            let is_active = active_ref == Some(id.as_str());
            driver.note_unpacked(id, at, is_active);
        }
        driver.sync_idle(refs.transcripts, active_ref, busy, now);
        drop(driver);
        pick_cold_candidate(host, &inspector, active_ref, now)
    };
    let mut active_packed = false;
    #[cfg(target_arch = "wasm32")]
    let chosen = match chosen {
        Some(cand) => {
            let interactive = tx.pressing()
                || tx.is_app_dragging()
                || host.guard(PackGuard::ResizeOrScrollActive);
            let effect = {
                let refs = host.refs();
                let mut driver = refs.driver.borrow_mut();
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
            let refs = host.refs();
            let mut driver = refs.driver.borrow_mut();
            let _ = step_wasm_pack_gate(&mut driver.wasm_gate, WasmPackGateEvent::Reset);
            None
        }
    };
    if let Some(cand) = chosen {
        let cushion = if cand.is_active || cand.is_live { ACTIVE_VEC_CUSHION } else { 0 };
        if let Some(waker) = host.async_waker() {
            match spawn_pack_job(host, active_server, cand, cushion, waker) {
                SpawnPack::Started(start) => {
                    let effect = {
                        let refs = host.refs();
                        let mut driver = refs.driver.borrow_mut();
                        driver.job.step(PackJobEvent::Start(start));
                        step_driver(
                            &mut driver.state,
                            DriverEvent::Completed { next_due: None, fp, parked_fp: pfp },
                            now,
                        )
                    };
                    apply_driver_effect(tx, wake_key, effect);
                    return false;
                }
                SpawnPack::Rejected => {
                    next_due = min_instant(next_due, Some(now + CHUNK_PACE));
                }
                SpawnPack::Empty => {}
            }
        } else if let Some(prepared) = host
            .refs()
            .transcripts
            .get(&cand.id)
            .and_then(|t| t.prepare_pack_prefix(cand.keep_tail))
        {
            let count = prepared.count();
            let first_id = prepared.first_id().to_owned();
            let last_id = prepared.last_id().to_owned();
            let chunk = prepared.compress();
            if apply_chunk(host, &cand.id, chunk, &first_id, &last_id, count, cushion) {
                active_packed = cand.is_active;
                next_due = min_instant(next_due, Some(now + CHUNK_PACE));
            }
        }
    }
    let post_fp = host.fingerprint();
    finish_cold_pack_phase(host, wake_key, next_due, post_fp, now, active_packed, tx)
}

fn finish_cold_pack_job(
    host: &mut dyn ColdPackHost,
    job: CompletedPackJob,
    active_server: &ServerKey,
    wake_key: WakeKey,
    now: Instant,
    tx: &mut Tx,
) -> bool {
    let mut active_packed = false;
    if let Some(chunk) = job.chunk && job.server == *active_server {
        let prefix_untouched = host
            .transcript_changed_from(&job.session, job.own_ver)
            .is_none_or(|low| low >= job.count);
        let eligible = prefix_untouched && {
            let host: &dyn ColdPackHost = host;
            let refs = host.refs();
            let inspector = ColdPackInspector::capture_with_active(host, refs.active_session);
            refs.transcripts
                .get(&job.session)
                .is_some_and(|t| inspector.can_apply_job(&job.session, t, job.count, job.is_active, now))
        };
        if eligible
            && apply_chunk(host, &job.session, chunk, &job.first_id, &job.last_id, job.count, job.cushion)
        {
            active_packed = job.is_active;
        }
    }
    let fp = host.fingerprint();
    // Re-evaluate remaining eligible chunks calmly after `CHUNK_PACE` (or settle to `Settled`).
    finish_cold_pack_phase(host, wake_key, Some(now + CHUNK_PACE), fp, now, active_packed, tx)
}

pub(super) fn finish_cold_pack_phase(
    host: &dyn ColdPackHost,
    wake_key: WakeKey,
    next_due: Option<Instant>,
    fp: Fingerprint,
    now: Instant,
    active_packed: bool,
    tx: &mut Tx,
) -> bool {
    let effect = {
        let refs = host.refs();
        let mut driver = refs.driver.borrow_mut();
        step_driver(
            &mut driver.state,
            DriverEvent::Completed { next_due, fp, parked_fp: fp.parked() },
            now,
        )
    };
    apply_driver_effect(tx, wake_key, effect);
    if active_packed {
        host.touch_pages();
    }
    active_packed
}

enum SpawnPack {
    Empty,
    Rejected,
    Started(PackJobStart),
}

fn spawn_pack_job(
    host: &dyn ColdPackHost,
    server: ServerKey,
    cand: Candidate,
    cushion: usize,
    waker: Waker,
) -> SpawnPack {
    #[cfg(not(target_arch = "wasm32"))]
    let Some(item) =
        host.refs().transcripts.get(&cand.id).and_then(|t| t.stage_pack_prefix(cand.keep_tail))
    else {
        return SpawnPack::Empty;
    };
    #[cfg(target_arch = "wasm32")]
    let Some(item) =
        host.refs().transcripts.get(&cand.id).and_then(|t| t.prepare_pack_prefix(cand.keep_tail))
    else {
        return SpawnPack::Empty;
    };
    let count = item.count();
    let first_id = item.first_id().to_owned();
    let last_id = item.last_id().to_owned();
    let own_ver = host.transcript_own_version(&cand.id);
    let (out, rx) = std::sync::mpsc::channel();
    let spawned = rune::task::spawn_background("cold-pack", move || {
        #[cfg(not(target_arch = "wasm32"))]
        match item.encode_and_compress() {
            Some(chunk) => {
                if out.send(chunk).is_ok() {
                    waker();
                }
            }
            None => {
                drop(out);
                waker();
            }
        }
        #[cfg(target_arch = "wasm32")]
        if out.send(item.compress()).is_ok() {
            waker();
        }
    });
    if spawned.is_ok() {
        SpawnPack::Started(PackJobStart {
            server,
            session: cand.id,
            count,
            first_id,
            last_id,
            own_ver,
            cushion,
            is_active: cand.is_active,
            rx,
        })
    } else {
        SpawnPack::Rejected
    }
}

fn apply_chunk(
    host: &mut dyn ColdPackHost,
    id: &str,
    chunk: ColdChunk,
    first_id: &str,
    last_id: &str,
    count: usize,
    cushion: usize,
) -> bool {
    let mut slot = Some(chunk);
    let mut drained = None;
    host.edit_transcript(id, &mut |t| {
        drained = slot.take().and_then(|c| {
            t.apply_compressed_chunk_returning(c, first_id, last_id, count, cushion)
        });
        drained.is_some().then_some(0)
    });
    let Some(messages) = drained else { return false };
    if !messages.is_empty() {
        host.drop_messages_off_ui(messages);
    }
    true
}

fn pick_cold_candidate(
    host: &dyn ColdPackHost,
    inspector: &ColdPackInspector<'_>,
    active_id: Option<&str>,
    now: Instant,
) -> (Option<Candidate>, Option<Instant>) {
    let transcripts = host.refs().transcripts;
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

#[inline]
pub(super) fn apply_driver_effect(tx: &mut Tx, wake_key: WakeKey, effect: DriverEffect) {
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
