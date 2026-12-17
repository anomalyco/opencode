//! Page-fetch worker lanes: shares one process-wide elastic pool (`0..=2` `session-open-*`
//! foreground workers + `0..=1` `session-prefetch-*` background worker, retiring after 30 s idle
//! back to zero OS threads) across all connected servers, frees the raw JSON tree before decoding
//! scaled thumbnails, and collects the worker's mimalloc heap before parking.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

use opencode_kit::model::{Transcript, WireMessagePage};
use rune::Waker;
use rune::time::Instant;

use super::{DeliveredOutcome, DeliveredPage, ENTRIES, Fetch, FetchOpts, Job, Lane, LaneHealthEvent, MEMORY_BYTES, OwnedPage, Page, QueueEvent, QueueState, Shared, WorkerIo, bridge, now};

#[cfg(not(target_arch = "wasm32"))]
use super::SharedQueue;

/// Explicit scheduling state for a queued page-fetch job.
/// On native targets, transient foreground failures requeue with `Backoff` instead of sleeping on
/// a shared pool thread, so an unreachable remote server can never block healthy servers.
#[derive(Clone, Copy, Default)]
pub(super) enum RetryState {
    #[default]
    Ready,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Backoff { not_before: Instant, attempt: u8 },
}

impl RetryState {
    fn is_ready(self, at: Instant) -> bool {
        match self { Self::Ready => true, Self::Backoff { not_before, .. } => at >= not_before }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn next_delay(self, at: Instant) -> Option<Instant> {
        match self { Self::Backoff { not_before, .. } if not_before > at => Some(not_before), _ => None }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn attempts(self) -> u8 {
        match self { Self::Ready => 0, Self::Backoff { attempt, .. } => attempt }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn after_transient(self, at: Instant) -> Self {
        let attempt = self.attempts();
        Self::Backoff { not_before: at + backoff(u32::from(attempt)), attempt: attempt.saturating_add(1) }
    }
}

/// Maximum transient retry attempts for background `Lane::Resident` refreshes and reconnect bridges.
const MAX_BG_TRANSIENT_RETRIES: u8 = 3;

/// Selects the next ready job for `foreground`'s lane at priority `tier`:
/// - Foreground (`tier 0` -> `tier 1`): active routed session's newest page first (`P0`), then
///   most-recent explicit foreground open (`P1`).
/// - Background (`tier 0`..`tier 4`): active session's history/bridge reads first, then other
///   explicit history/bridge and resident refreshes (`P2`), then speculative prefetches (`P3`).
fn pick_job_tier(q: &super::Queue, foreground: bool, tier: u8, at: Instant) -> Option<usize> {
    let active = q.active_session.as_deref();
    let jobs = &q.jobs;
    if foreground {
        match tier {
            0 => jobs.iter().rposition(|j| j.retry.is_ready(at) && j.lane == Lane::Foreground && j.cursor.is_none() && active == Some(j.key.id.as_str())),
            1 => jobs.iter().rposition(|j| j.retry.is_ready(at) && j.lane == Lane::Foreground),
            _ => None,
        }
    } else {
        match tier {
            0 => jobs.iter().position(|j| j.retry.is_ready(at) && j.lane != Lane::Foreground && j.cursor.is_some() && j.one.is_none() && active == Some(j.key.id.as_str())),
            1 => jobs.iter().position(|j| j.retry.is_ready(at) && j.lane == Lane::Resident && j.cursor.is_some() && active == Some(j.key.id.as_str())),
            2 => jobs.iter().position(|j| j.retry.is_ready(at) && j.lane != Lane::Foreground && j.cursor.is_some() && j.one.is_none()),
            3 => jobs.iter().position(|j| j.retry.is_ready(at) && j.lane == Lane::Resident),
            4 => jobs.iter().rposition(|j| j.retry.is_ready(at) && j.lane != Lane::Foreground),
            _ => None,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod pool;

/// Per-`Pages` abort-tag scope identifier on `wasm32` (zero-sized no-op on native).
#[derive(Clone, Copy)]
pub(super) struct PoolId(#[cfg(target_arch = "wasm32")] pub(super) u64);

impl Default for PoolId {
    fn default() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
        }
        #[cfg(not(target_arch = "wasm32"))]
        { Self() }
    }
}

/// Aborts every in-flight `session-pages` HTTP fetch and wakes backoff pauses for `pool_id` on `wasm32`.
pub(super) fn abort_pool(pool_id: PoolId) {
    #[cfg(target_arch = "wasm32")]
    {
        ureq_web::abort_tag_prefix(&format!("session-pages:{}:", pool_id.0));
        wake_pauses(pool_id.0);
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = pool_id;
}

/// Aborts every in-flight `session-pages` HTTP fetch and wakes backoff pauses for `(pool_id, epoch)` on `wasm32`.
pub(super) fn abort_epoch(pool_id: PoolId, epoch: u64) {
    #[cfg(target_arch = "wasm32")]
    {
        ureq_web::abort_tag_prefix(&format!("session-pages:{}:{epoch}:", pool_id.0));
        wake_pauses(pool_id.0);
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = (pool_id, epoch);
}

#[cfg(target_arch = "wasm32")]
fn abort_inactive_fg(q: &super::Queue, active: Option<&str>) {
    for (epoch, key, cursor, explicit) in &q.active {
        if *epoch == q.epoch && cursor.is_none() && *explicit && active != Some(key.id.as_str()) {
            ureq_web::abort_tag(&format!("session-pages:{}:{}:fg:{}", q.pool_id.0, q.epoch, key.id));
        }
    }
}

/// Membership handle in the process-wide shared worker pool (no-op on `wasm32`).
pub(super) struct PoolHandle(#[cfg(not(target_arch = "wasm32"))] Option<u64>);

impl PoolHandle {
    #[cfg(any(all(not(target_arch = "wasm32"), feature = "stories"), feature = "frame-profile"))]
    pub(super) fn none() -> Self { Self(#[cfg(not(target_arch = "wasm32"))] None) }

    pub(super) fn register(shared: &Shared, io: &super::WorkerIo) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        { Self(Some(pool::register(Arc::downgrade(shared), io.clone()))) }
        #[cfg(target_arch = "wasm32")]
        { let _ = (shared, io); Self() }
    }

    pub(super) fn notify(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.0.is_some() { pool::notify(); }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PoolHandle {
    fn drop(&mut self) {
        if let Some(id) = self.0.take() { pool::unregister(id); }
    }
}

/// Spawns bounded `wasm32` page-fetch drains (`4` shared + `2` foreground-reserved = `6` max
/// concurrent per server) so speculative prefetches cannot starve foreground reads or spike memory.
#[cfg(target_arch = "wasm32")]
pub(super) fn pump_web(shared: &Shared, io: &WorkerIo) {
    use std::cell::RefCell;
    use rustc_hash::FxHashMap;

    const MAX_FG_RESERVED: usize = 2;
    const MAX_SHARED: usize = 4;

    thread_local! {
        static LIVE: RefCell<FxHashMap<u64, (usize, usize)>> = RefCell::new(FxHashMap::default());
    }

    struct DrainGuard { pool_id: u64, fg_only: bool }
    impl Drop for DrainGuard {
        fn drop(&mut self) {
            LIVE.with_borrow_mut(|map| {
                if let Some(counts) = map.get_mut(&self.pool_id) {
                    if self.fg_only { counts.0 = counts.0.saturating_sub(1); } else { counts.1 = counts.1.saturating_sub(1); }
                    if counts.0 == 0 && counts.1 == 0 { map.remove(&self.pool_id); }
                }
            });
        }
    }

    let (pool_id, mut pending_fg, mut pending_bg) = {
        let g = shared.lock();
        let QueueState::Running(inner) = &*g else { return };
        let (mut fg, mut bg) = (0usize, 0usize);
        for j in &inner.jobs {
            if j.lane == Lane::Foreground { fg += 1; } else { bg += 1; }
        }
        (inner.pool_id.0, fg, bg)
    };
    if pending_fg == 0 && pending_bg == 0 { return; }

    let (spawn_shared, spawn_fg) = LIVE.with_borrow_mut(|map| {
        let counts = map.entry(pool_id).or_insert((0, 0));
        let mut s = 0usize;
        while counts.1 < MAX_SHARED && (pending_fg + pending_bg) > 0 {
            counts.1 += 1;
            s += 1;
            if pending_fg > 0 { pending_fg -= 1; } else { pending_bg -= 1; }
        }
        let mut f = 0usize;
        while counts.0 < MAX_FG_RESERVED && pending_fg > 0 {
            counts.0 += 1;
            f += 1;
            pending_fg -= 1;
        }
        if counts.0 == 0 && counts.1 == 0 { map.remove(&pool_id); }
        (s, f)
    });

    for (count, fg_only) in [(spawn_shared, false), (spawn_fg, true)] {
        for _ in 0..count {
            let guard = DrainGuard { pool_id, fg_only };
            let shared = shared.clone();
            let io = io.clone();
            opencode_kit::async_task::spawn_async("session-pages", async move {
                let mut stopped = false;
                loop {
                    let next = take_now(&shared, true)
                        .map(|job| (true, job))
                        .or_else(|| (!guard.fg_only).then(|| take_now(&shared, false).map(|job| (false, job))).flatten());
                    let Some((foreground, job)) = next else { break };
                    if !read(&shared, &io.0, &io.1, &io.2, &io.3, foreground, job).await {
                        stopped = true;
                        break;
                    }
                }
                let recheck = guard.fg_only && !stopped;
                drop(guard);
                if recheck { pump_web(&shared, &io); }
            })
            .ok();
        }
    }
}

/// The next job for the lane, if one waits: the web's lanes take what's queued and stop.
#[cfg(target_arch = "wasm32")]
fn take_now(q: &Shared, foreground: bool) -> Option<Job> {
    let mut state = q.lock_mut();
    let QueueState::Running(inner) = &mut *state else { return None };
    let at = now();
    let tiers: u8 = if foreground { 2 } else { 5 };
    let i = (0..tiers).find_map(|tier| pick_job_tier(inner, foreground, tier, at))?;
    let job = inner.jobs.remove(i)?;
    inner.active.insert(job.active_key());
    Some(job)
}

fn stopped(q: &Shared) -> bool {
    let g = q.lock();
    matches!(&*g, QueueState::Stopped)
}

fn mark_answered(q: &Shared, epoch: u64) {
    let mut state = q.lock_mut();
    if matches!(&*state, QueueState::Running(inner) if inner.epoch == epoch) {
        state.step(QueueEvent::Health(LaneHealthEvent::Answered));
    }
}

/// Drops a trailing pagination cursor when a multi-message page returned fewer raw items than
/// requested (`raw_stubs_len < asked`), since the server already reached the start of the session.
pub(crate) fn effective_next_cursor(
    next_cursor: Option<String>,
    raw_stubs_len: usize,
    asked: usize,
    single_one: bool,
) -> Option<String> {
    if !single_one && asked > 0 && raw_stubs_len < asked {
        None
    } else {
        next_cursor
    }
}

/// Reads `job` from the server and hands each page to `out`; false when the pool stopped.
/// On native targets, a transient foreground failure requeues `job` with `RetryState::Backoff`
/// and returns immediately so shared pool threads never sleep during retries.
#[allow(clippy::too_many_arguments)]
pub(super) async fn read(q: &Shared, fetch: &Fetch, out: &Sender<DeliveredPage>, wake: &Waker, images: &rune::ImageCache, foreground: bool, mut job: Job) -> bool {
    if stopped(q) { return false; }
    let explicit_open = job.explicit_open();
    let publish = |job: &mut Job, wire: WireMessagePage, mut read: crate::telemetry::Read, asked: usize| {
        if stopped(q) { return; }
        let parsing = Instant::now();
        let cursor = effective_next_cursor(wire.next_cursor, wire.stubs.len(), asked, job.one.is_some());
        let stubs = if job.one.is_some() { Vec::new() } else { wire.stubs };
        let mut messages = wire.messages;
        // Shrink excess parser slack off the UI thread so initial adoption and merges never reallocate.
        messages.shrink_to_fit();
        let msg_count = messages.len();
        let preparing = Instant::now();
        // Decode thumbnails eagerly only while this foreground job is still the active routed
        // session, never for speculative prefetches (`WARM` / hover) or tabs already left behind.
        let still_active = foreground && job.cursor.is_none() && {
            let guard = q.lock();
            match &*guard {
                QueueState::Running(inner) => inner.active_session.as_deref() == Some(job.key.id.as_str()),
                QueueState::Stopped => return,
            }
        };
        let prepared_imgs = if still_active { crate::attachments::prepare_images(&messages, images) } else { vec![] };
        (read.inline_images, read.inline_image_bytes) = crate::attachments::inline_images(&messages);
        read.prepared = prepared_imgs.iter().map(|p| p.handle()).collect();
        read.thread = std::thread::current().name().unwrap_or("").to_owned();
        let wire_bytes = if read.bytes > 0 { read.bytes } else { read.inline_image_bytes + msg_count * 1024 };
        let img_weight: usize = prepared_imgs.iter().map(|p| p.weight()).sum();
        let history = job.cursor.is_some();
        // Pre-restamp and pre-build the `Send` `TranscriptIndex` off-UI for newest pages so
        // initial adoption moves `Vec<Message>` + `TranscriptIndex` into `App::transcripts` in O(1).
        let (messages, prepared_transcript) = if !history {
            match Transcript::prepare_page(job.key.id.clone(), messages) {
                Ok(t) => (Vec::new(), Some(t)),
                Err(m) => (m, None),
            }
        } else {
            (messages, None)
        };
        let done = Instant::now();
        (read.parse, read.images, read.messages) = (Some((parsing, preparing)), Some((preparing, done)), msg_count);
        let owned = Box::new(OwnedPage {
            page: Page {
                epoch: job.epoch,
                explicit_open,
                key: job.key.clone(), messages, stubs, asked,
                cursor, history, read_of: bridge::ReadOf::of(job.cursor.as_deref(), job.one.is_some()),
                bytes: wire_bytes + img_weight,
                images: prepared_imgs,
                read,
            },
            prepared: prepared_transcript,
        });
        let mut evicted = Vec::new();
        let outcome = {
            let mut state = q.lock_mut();
            let QueueState::Running(inner) = &mut *state else { return };
            // Clear active before waking the UI thread so an immediate re-enqueue cannot race.
            inner.active.remove(&job.active_key());
            if job.epoch == inner.epoch && !owned.page.history && super::ready::should_store(&inner.ready, &owned.page) {
                super::ready::insert_awaiting(
                    &mut inner.ready,
                    &inner.protected_tabs,
                    owned,
                    ENTRIES,
                    MEMORY_BYTES,
                    &mut evicted,
                )
            } else {
                DeliveredOutcome::Direct(owned)
            }
        };
        drop(evicted);
        let flight = job.flight.take();
        if out.send(((job.epoch, outcome), flight)).is_ok() { wake(); }
    };
    let mut effective_limit = job.limit.max(1);
    let first = foreground && job.cursor.is_none();
    if let Some((value, asked, ended)) = job.preloaded.take() {
        mark_answered(q, job.epoch);
        if first { rune::marks::mark("session.read.received"); }
        let read = crate::telemetry::Read { source: "server", fetch: Some((asked, ended)), ..Default::default() };
        publish(&mut job, value, read, effective_limit);
        return true;
    }
    let mut single_large = job.one.is_some();
    if first && matches!(job.retry, RetryState::Ready) { rune::marks::mark("session.read.sent"); }
    let mut start;
    #[cfg(target_arch = "wasm32")]
    let mut attempt = 0u32;
    #[cfg(target_arch = "wasm32")]
    let pool_id = match &*q.lock() {
        QueueState::Running(inner) => inner.pool_id.0,
        QueueState::Stopped => return false,
    };
    let answer = loop {
        if stopped(q) { return false; }
        let path = match &job.cursor {
            Some(message) if job.one.is_some() => format!("/api/session/{}/message/{message}", job.key.id),
            Some(cursor) => format!("/api/session/{}/message?limit={effective_limit}&cursor={}", job.key.id, crate::switcher::encode(cursor)),
            None => format!("/api/session/{}/message?limit={effective_limit}&order=desc", job.key.id),
        };
        start = Instant::now();
        crate::telemetry::take_read();
        #[cfg(target_arch = "wasm32")]
        let (fetched, tag_aborted) = {
            let lane_tag = if foreground && job.cursor.is_none() { "fg" } else { "bg" };
            let tag = format!("session-pages:{pool_id}:{}:{lane_tag}:{}", job.epoch, job.key.id);
            ureq_web::with_abort_tag_async(&tag, fetch(&path, FetchOpts { explicit_open, single_message: single_large })).await
        };
        #[cfg(not(target_arch = "wasm32"))]
        let fetched = fetch(&path, FetchOpts { explicit_open, single_message: single_large }).await;
        match fetched {
            Ok(value) => break Ok(value),
            Err(error) => {
                #[cfg(target_arch = "wasm32")]
                if tag_aborted {
                    // Superseded by tab switch or epoch bump: retry immediately if the reader
                    // switched back before this fiber resumed, demote a promoted `had_resident`
                    // refresh back to `Lane::Resident` (mirroring `cancel_inactive_fg`), drop an
                    // ordinary inactive foreground fetch silently (without poisoning `failed` or
                    // flashing an error toast), or fall through to `discard_obsolete_page` when
                    // the epoch advanced.
                    enum TagAbort { Retry(Job), Done, Obsolete(Job), Stopped }
                    let outcome = {
                        let mut state = q.lock_mut();
                        match &mut *state {
                            QueueState::Stopped => TagAbort::Stopped,
                            QueueState::Running(inner) if inner.epoch != job.epoch => TagAbort::Obsolete(job),
                            QueueState::Running(inner)
                                if job.cursor.is_none()
                                    && inner.active_session.as_deref() == Some(job.key.id.as_str()) =>
                            {
                                TagAbort::Retry(job)
                            }
                            QueueState::Running(inner) => {
                                finish_inactive_fg(inner, job, effective_limit);
                                TagAbort::Done
                            }
                        }
                    };
                    match outcome {
                        TagAbort::Retry(returned) => { job = returned; continue; }
                        TagAbort::Done => return true,
                        TagAbort::Obsolete(returned) => { job = returned; break Err(error); }
                        TagAbort::Stopped => return false,
                    }
                }
                match &error.kind {
                    opencode_kit::wire_error::WireKind::TooLarge { limit: cap, length } => {
                        if job.one.is_none() && effective_limit > 1 { effective_limit = shrink_limit(effective_limit, *cap, *length); continue; }
                        if explicit_open && !single_large { single_large = true; continue; }
                    }
                    opencode_kit::wire_error::WireKind::PartialOutput { .. } if job.one.is_none() && effective_limit > 1 => {
                        effective_limit = (effective_limit / 2).max(1);
                        continue;
                    }
                    _ => {}
                }
                #[cfg(not(target_arch = "wasm32"))]
                let bg_retry = !foreground && job.lane == Lane::Resident && job.retry.attempts() < MAX_BG_TRANSIENT_RETRIES;
                #[cfg(target_arch = "wasm32")]
                let bg_retry = !foreground && job.lane == Lane::Resident && attempt < u32::from(MAX_BG_TRANSIENT_RETRIES);
                // A single-message disclosure has its own inline retry action.
                if job.one == Some(super::Single::Detail) || (!foreground && !bg_retry) || !error.transient() || epoch_changed(q, job.epoch) { break Err(error); }
                eprintln!("opencode-rune: session read failed, retrying: {error}");
                #[cfg(not(target_arch = "wasm32"))]
                {
                    enum Requeue { Requeued, Dropped, Obsolete(Job), Stopped }
                    let requeued = {
                        let mut state = q.lock_mut();
                        let at = now();
                        match &mut *state {
                            QueueState::Running(inner) if inner.epoch == job.epoch => {
                                inner.active.remove(&job.active_key());
                                let inactive_newest = foreground
                                    && job.cursor.is_none()
                                    && inner.active_session.as_deref() != Some(job.key.id.as_str());
                                // Do not retry a transient failure for a non-resident tab the reader already left.
                                if inactive_newest && !job.had_resident {
                                    forgive_if_no_fg(inner);
                                    Requeue::Dropped
                                } else {
                                    if inactive_newest {
                                        job.lane = Lane::Resident;
                                        forgive_if_no_fg(inner);
                                    } else if foreground {
                                        inner.health.step(LaneHealthEvent::TransientFailure(at));
                                    }
                                    job.limit = effective_limit;
                                    job.retry = job.retry.after_transient(at);
                                    if !inner.jobs.iter().any(|j| j.key.id == job.key.id && j.cursor == job.cursor && j.one.is_some() == job.one.is_some()) {
                                        inner.jobs.push_back(job);
                                    }
                                    Requeue::Requeued
                                }
                            }
                            QueueState::Running(_) => Requeue::Obsolete(job),
                            QueueState::Stopped => Requeue::Stopped,
                        }
                    };
                    match requeued {
                        Requeue::Requeued => { wake(); pool::notify(); return true; }
                        Requeue::Dropped => return true,
                        Requeue::Obsolete(returned) => { wake(); job = returned; break Err(error); }
                        Requeue::Stopped => return false,
                    }
                }
                #[cfg(target_arch = "wasm32")]
                {
                    enum DropCheck { Dropped, Keep(Job) }
                    let drop_check = {
                        let mut state = q.lock_mut();
                        let inactive = matches!(
                            &*state,
                            QueueState::Running(inner)
                                if inner.epoch == job.epoch
                                    && foreground
                                    && job.cursor.is_none()
                                    && inner.active_session.as_deref() != Some(job.key.id.as_str())
                        );
                        if inactive {
                            if let QueueState::Running(inner) = &mut *state { finish_inactive_fg(inner, job, effective_limit); }
                            DropCheck::Dropped
                        } else {
                            if foreground { state.step(QueueEvent::Health(LaneHealthEvent::TransientFailure(now()))); }
                            DropCheck::Keep(job)
                        }
                    };
                    let DropCheck::Keep(returned) = drop_check else { return true };
                    job = returned;
                    wake();
                    let active_watch = (foreground && job.cursor.is_none()).then_some(job.key.id.as_str());
                    match pause(q, backoff(attempt), job.epoch, active_watch).await {
                        Pause::Waited => {}
                        Pause::Abandoned => {
                            let mut state = q.lock_mut();
                            if let QueueState::Running(inner) = &mut *state {
                                finish_inactive_fg(inner, job, effective_limit);
                            }
                            return true;
                        }
                        Pause::Obsolete => break Err(error),
                        Pause::Stopped => return false,
                    }
                    attempt = attempt.saturating_add(1);
                }
            }
        }
    };
    if answer.is_ok() { mark_answered(q, job.epoch); }
    match answer {
        Ok(value) => {
            if first { rune::marks::mark("session.read.received"); }
            let end = Instant::now();
            let mut read = crate::telemetry::Read { source: "server", fetch: Some((start, end)), ..Default::default() };
            if let Some((first_byte, bytes, parsing)) = crate::telemetry::take_read() {
                (read.first_byte, read.bytes, read.json) = (Some(first_byte), bytes, Some((parsing, end)));
                read.fetch = Some((start, parsing));
            }
            publish(&mut job, value, read, effective_limit);
        }
        Err(error) => {
            {
                let mut state = q.lock_mut();
                if let QueueState::Running(inner) = &mut *state {
                    if job.epoch == inner.epoch && job.cursor.is_none() && !explicit_open {
                        inner.failed.insert(job.key.clone(), Instant::now() + Duration::from_secs(30));
                    }
                    inner.active.remove(&job.active_key());
                }
            }
            let read_of = bridge::ReadOf::of(job.cursor.as_deref(), job.one.is_some());
            let flight = job.flight.take();
            if out.send(((job.epoch, DeliveredOutcome::Err((job.key.clone(), read_of, explicit_open, error))), flight)).is_ok() { wake(); }
        }
    }
    true
}

/// Shrinks a message page limit after `TooLarge` so screenshot-heavy pages split under the 32 MiB
/// inline budget instead of failing the session load.
fn shrink_limit(current: usize, cap: u64, length: Option<u64>) -> usize {
    let half = (current / 2).max(1);
    match length {
        Some(len) if len > cap && cap > 0 => (((u128::from(current as u64) * u128::from(cap)) / (u128::from(len) * 2)) as usize).clamp(1, half),
        _ => half,
    }
}

/// 250 ms, 500 ms, 1 s, 2 s, then 4 s between transient foreground read retries.
fn backoff(attempt: u32) -> Duration { Duration::from_millis(250u64 << attempt.min(4)) }

fn epoch_changed(q: &Shared, epoch: u64) -> bool {
    let g = q.lock();
    !matches!(&*g, QueueState::Running(inner) if inner.epoch == epoch)
}

/// Cancels unstarted foreground newest-page jobs for left tabs, keeping preloaded boot pages and
/// promoted resident refreshes as `Lane::Resident`, and clears stale stall health when idle.
pub(super) fn cancel_inactive_fg(q: &mut super::Queue, active: Option<&str>) {
    let mut dropped = false;
    q.jobs.retain_mut(|j| {
        if j.lane != Lane::Foreground || active == Some(j.key.id.as_str()) { return true; }
        if j.one.is_some() { j.lane = Lane::Resident; return true; }
        if j.cursor.is_some() { return true; }
        if j.preloaded.is_some() || j.had_resident { j.lane = Lane::Resident; return true; }
        dropped = true;
        false
    });
    if dropped { forgive_if_no_fg(q); }
}

/// Clears `LaneHealth::Stalled` once cancelling or dropping an abandoned foreground retry leaves
/// zero foreground jobs queued or in flight.
fn forgive_if_no_fg(q: &mut super::Queue) {
    let queued = q.jobs.iter().any(|j| j.lane == Lane::Foreground);
    let active = q.active.iter().any(|(_, _, cursor, explicit)| cursor.is_none() && *explicit);
    if !queued && !active { q.health.step(LaneHealthEvent::Forgiven); }
}

impl super::Pages {
    /// Updates the currently routed session (`P0`), cancels unstarted foreground jobs for tabs
    /// the reader left, and aborts superseded in-flight foreground fetches on `wasm32` so rapid
    /// tab switches never pile up abandoned downloads in the background.
    pub(crate) fn set_active(&self, id: Option<&str>) {
        {
            let mut last = self.last_active.borrow_mut();
            if last.as_deref() == id { return; }
            *last = id.map(Box::from);
        }
        let changed = self.with_queue_mut(None, |q| {
            if q.active_session.as_deref() == id { return None; }
            q.active_session = id.map(str::to_owned);
            cancel_inactive_fg(q, id);
            #[cfg(target_arch = "wasm32")]
            abort_inactive_fg(q, id);
            Some(q.pool_id)
        });
        if let Some(pool_id) = changed {
            #[cfg(target_arch = "wasm32")]
            wake_pauses(pool_id.0);
            #[cfg(not(target_arch = "wasm32"))]
            let _ = pool_id;
            self.pool.notify();
        }
    }

    /// Lock-free check whether any pre-connect early read, queued/running worker job, or
    /// channel-buffered page result is still awaiting UI-thread adoption or disposal.
    #[inline]
    pub(crate) fn has_in_flight_work(&self) -> bool {
        self.shared.has_in_flight_pages()
            || self.early.as_ref().is_some_and(super::Early::is_in_flight)
    }

    /// How long the open lane has gone without an answer from the server, if it has.
    pub(crate) fn stalled_for(&self) -> Option<Duration> {
        if !self.shared.is_stalled() { return None; }
        self.with_queue(None, |q| q.health.stalled_for(now()))
    }

    /// Starts the silence over, as when the event stream comes back.
    pub(crate) fn forgive(&self) {
        {
            let mut guard = self.shared.lock_mut();
            guard.step(QueueEvent::Health(LaneHealthEvent::Forgiven));
            if let QueueState::Running(q) = &mut *guard { q.bump_epoch(); }
        }
        self.pool.notify();
    }
}

impl super::State {
    /// Lock-free O(1) check whether this server's `Pages` pool has any in-flight or unmerged page work.
    #[inline]
    pub(crate) fn has_in_flight_work(&self) -> bool {
        self.pool.as_ref().is_some_and(super::Pages::has_in_flight_work)
    }
}

#[cfg(target_arch = "wasm32")]
fn finish_inactive_fg(inner: &mut super::Queue, mut job: Job, effective_limit: usize) {
    inner.active.remove(&job.active_key());
    if job.had_resident && inner.epoch == job.epoch {
        job.lane = Lane::Resident;
        job.limit = effective_limit;
        job.retry = RetryState::Ready;
        if !inner.jobs.iter().any(|j| j.key.id == job.key.id && j.cursor == job.cursor && j.one.is_some() == job.one.is_some()) {
            inner.jobs.push_back(job);
        }
    }
    forgive_if_no_fg(inner);
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static NEXT_PAUSE_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PAUSE_WAKERS: std::cell::RefCell<rustc_hash::FxHashMap<u64, Vec<(u64, std::task::Waker)>>> =
        std::cell::RefCell::new(rustc_hash::FxHashMap::default());
}

#[cfg(target_arch = "wasm32")]
struct PauseRegistration {
    pool_id: u64,
    id: u64,
    registered: bool,
}

#[cfg(target_arch = "wasm32")]
impl PauseRegistration {
    fn new(pool_id: u64) -> Self {
        let id = NEXT_PAUSE_ID.with(|next| {
            let id = next.get();
            next.set(id.wrapping_add(1));
            id
        });
        Self { pool_id, id, registered: false }
    }

    fn set(&mut self, waker: &std::task::Waker) {
        PAUSE_WAKERS.with_borrow_mut(|map| {
            let list = map.entry(self.pool_id).or_default();
            if let Some((_, existing)) = list.iter_mut().find(|(id, _)| *id == self.id) {
                existing.clone_from(waker);
            } else {
                list.push((self.id, waker.clone()));
            }
        });
        self.registered = true;
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for PauseRegistration {
    fn drop(&mut self) {
        if !self.registered { return; }
        PAUSE_WAKERS.with_borrow_mut(|map| {
            let Some(list) = map.get_mut(&self.pool_id) else { return };
            list.retain(|(id, _)| *id != self.id);
            if list.is_empty() { map.remove(&self.pool_id); }
        });
    }
}

#[cfg(target_arch = "wasm32")]
fn wake_pauses(pool_id: u64) {
    let wakers = PAUSE_WAKERS.with_borrow_mut(|map| map.remove(&pool_id));
    if let Some(wakers) = wakers {
        for (_, waker) in wakers { waker.wake(); }
    }
}

#[cfg(target_arch = "wasm32")]
enum Pause { Waited, Abandoned, Obsolete, Stopped }

/// Sleeps `total` via one cancellable timer, waking early when the pool stops, `epoch` is
/// superseded, or `active_id` ceases to be the active routed session.
#[cfg(target_arch = "wasm32")]
async fn pause(q: &Shared, total: Duration, epoch: u64, active_id: Option<&str>) -> Pause {
    use std::task::Poll;

    let check = || match &*q.lock() {
        QueueState::Stopped => (None, Pause::Stopped),
        QueueState::Running(inner) if inner.epoch != epoch => (None, Pause::Obsolete),
        QueueState::Running(inner) if active_id.is_some_and(|id| inner.active_session.as_deref() != Some(id)) => (None, Pause::Abandoned),
        QueueState::Running(inner) => (Some(inner.pool_id.0), Pause::Waited),
    };
    let pool_id = match check() {
        (Some(id), Pause::Waited) => id,
        (_, status) => return status,
    };
    if total.is_zero() { return Pause::Waited; }
    let mut reg = PauseRegistration::new(pool_id);
    let mut sleep = std::pin::pin!(opencode_kit::async_task::sleep_async(total));
    std::future::poll_fn(|cx| {
        let (_, status) = check();
        if !matches!(status, Pause::Waited) { return Poll::Ready(status); }
        match sleep.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(check().1),
            Poll::Pending => {
                reg.set(cx.waker());
                Poll::Pending
            }
        }
    })
    .await
}
