//! Page-fetch worker lanes: pulls newest/history jobs from the shared queue, frees the raw JSON
//! tree before decoding scaled thumbnails, and collects the worker's mimalloc heap before parking.

use std::sync::{Arc, PoisonError, mpsc::Sender};
use std::time::Duration;

use opencode_kit::model::WireMessagePage;
use rune::Waker;
use rune::time::Instant;

use super::{ENTRIES, Fetch, FetchOpts, Job, Lane, LaneHealthEvent, MEMORY_BYTES, Page, PageResult, QueueEvent, QueueState, Shared, bridge, now};

/// Selects the next job for `foreground`'s lane:
/// - Foreground (`P0` -> `P1`): active routed session's newest page first (`P0`), then most-recent
///   explicit foreground open (`P1`).
/// - Background (`P0` -> `P2` -> `P3`): active session's history/bridge reads first, then other
///   explicit history/bridge and resident refreshes (`P2`), then speculative prefetches (`P3`).
fn pick_job(q: &super::Queue, foreground: bool) -> Option<usize> {
    let active = q.active_session.as_deref();
    let jobs = &q.jobs;
    if foreground {
        jobs.iter()
            .rposition(|j| j.lane == Lane::Foreground && j.cursor.is_none() && active == Some(j.key.id.as_str()))
            .or_else(|| jobs.iter().rposition(|j| j.lane == Lane::Foreground))
    } else {
        jobs.iter()
            .position(|j| j.lane != Lane::Foreground && j.cursor.is_some() && !j.one && active == Some(j.key.id.as_str()))
            .or_else(|| jobs.iter().position(|j| j.lane != Lane::Foreground && j.cursor.is_some() && active == Some(j.key.id.as_str())))
            .or_else(|| jobs.iter().position(|j| j.lane != Lane::Foreground && j.cursor.is_some() && !j.one))
            .or_else(|| jobs.iter().position(|j| j.lane != Lane::Foreground && (j.cursor.is_some() || j.lane == Lane::Resident)))
            .or_else(|| jobs.iter().rposition(|j| j.lane != Lane::Foreground))
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn worker(q: Shared, fetch: Fetch, out: Sender<PageResult>, wake: Waker, images: Arc<rune::ImageCache>, foreground: bool) {
    let mut worked = false;
    loop {
        let job = {
            let mut state = q.0.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                let QueueState::Running(inner) = &mut *state else { return };
                if let Some(i) = pick_job(inner, foreground)
                    && let Some(job) = inner.jobs.remove(i)
                {
                    inner.active.insert((job.epoch, job.key.clone(), job.cursor.clone(), job.explicit_open()));
                    break job;
                }
                if worked {
                    // Return cross-thread freed blocks & retired pages before parking idle.
                    drop(state);
                    crate::collect_thread_heap();
                    worked = false;
                    state = q.0.lock().unwrap_or_else(PoisonError::into_inner);
                    continue;
                }
                state = q.1.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };
        if !read(&q, &fetch, &out, &wake, &images, foreground, job) { return; }
        worked = true;
    }
}

/// The next job for the lane, if one waits: the web's lanes take what's queued and stop.
#[cfg(target_arch = "wasm32")]
pub(super) fn take_now(q: &Shared, foreground: bool) -> Option<Job> {
    let mut state = q.0.lock().unwrap_or_else(PoisonError::into_inner);
    let QueueState::Running(inner) = &mut *state else { return None };
    let i = pick_job(inner, foreground)?;
    let job = inner.jobs.remove(i)?;
    inner.active.insert((job.epoch, job.key.clone(), job.cursor.clone(), job.explicit_open()));
    Some(job)
}

/// Reads `job` from the server and hands each page to `out`; false when the pool stopped.
#[allow(clippy::too_many_arguments)]
pub(super) fn read(q: &Shared, fetch: &Fetch, out: &Sender<PageResult>, wake: &Waker, images: &rune::ImageCache, foreground: bool, mut job: Job) -> bool {
    {
        let explicit_open = job.explicit_open();
        let publish = |wire: WireMessagePage, mut read: crate::telemetry::Read, asked: usize| {
            let parsing = Instant::now();
            let stubs = if job.one { Vec::new() } else { wire.stubs };
            let cursor = wire.next_cursor;
            let messages = wire.messages;
            let preparing = Instant::now();
            // Decode thumbnails eagerly only on explicit foreground opens, never on speculative
            // prefetches (`WARM` / hover) whose sessions may never be mounted.
            let prepared = if foreground && job.cursor.is_none() { crate::attachments::prepare_images(&messages, images) } else { vec![] };
            let done = Instant::now();
            (read.parse, read.images, read.messages) = (Some((parsing, preparing)), Some((preparing, done)), messages.len());
            (read.inline_images, read.inline_image_bytes) = crate::attachments::inline_images(&messages);
            read.prepared = prepared.iter().map(|p| p.handle()).collect();
            read.thread = std::thread::current().name().unwrap_or("").to_owned();
            let wire = if read.bytes > 0 { read.bytes } else { read.inline_image_bytes + messages.len() * 1024 };
            let page = Arc::new(Page {
                epoch: job.epoch,
                explicit_open,
                key: job.key.clone(), messages, stubs, asked,
                cursor, history: job.cursor.is_some(), read_of: bridge::ReadOf::of(job.cursor.as_deref(), job.one),
                bytes: wire + prepared.iter().map(|p| p.weight()).sum::<usize>(),
                images: prepared,
                read,
            });
            {
                let mut state = q.0.lock().unwrap_or_else(PoisonError::into_inner);
                if let QueueState::Running(inner) = &mut *state {
                    if job.epoch == inner.epoch
                        && !page.history
                        && super::ready::should_store(&inner.ready, &page)
                    {
                        super::ready::insert_loaded(&mut inner.ready, page.clone(), ENTRIES, MEMORY_BYTES);
                    }
                    // Clear active before waking the UI thread so an immediate re-enqueue cannot race.
                    inner.active.remove(&(job.epoch, job.key.clone(), job.cursor.clone(), explicit_open));
                }
            }
            if out.send((job.epoch, Ok(page))).is_ok() { wake(); }
        };
        let mut effective_limit = job.limit.max(1);
        let first = foreground && job.cursor.is_none();
        if let Some((value, asked, ended)) = job.preloaded.take() {
            let mut state = q.0.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(&*state, QueueState::Running(inner) if inner.epoch == job.epoch) {
                state.step(QueueEvent::Health(LaneHealthEvent::Answered));
            }
            drop(state);
            if first {
                rune::marks::mark("session.read.received");
            }
            let read = crate::telemetry::Read { source: "server", fetch: Some((asked, ended)), ..Default::default() };
            publish(value, read, effective_limit);
            return true;
        }
        let mut single_large = false;
        if first { rune::marks::mark("session.read.sent"); }
        let mut start;
        let mut attempt = 0u32;
        let answer = loop {
            let path = match &job.cursor {
                Some(message) if job.one => format!("/api/session/{}/message/{message}", job.key.id),
                Some(cursor) => format!("/api/session/{}/message?limit={effective_limit}&cursor={}", job.key.id, crate::switcher::encode(cursor)),
                None => format!("/api/session/{}/message?limit={effective_limit}&order=desc", job.key.id),
            };
            start = Instant::now();
            crate::telemetry::take_read();
            match fetch(&path, FetchOpts { explicit_open, single_message: single_large }) {
                Ok(value) => break Ok(value),
                Err(error) => {
                    if let opencode_kit::wire_error::WireKind::TooLarge { limit: cap, length } = error.kind {
                        if !job.one && effective_limit > 1 {
                            effective_limit = shrink_limit(effective_limit, cap, length);
                            continue;
                        }
                        if explicit_open && !single_large {
                            single_large = true;
                            continue;
                        }
                    }
                    if !foreground || !error.transient() || epoch_changed(q, job.epoch) {
                        break Err(error);
                    }
                    eprintln!("opencode-rune: session read failed, retrying: {error}");
                    q.0.lock().unwrap_or_else(PoisonError::into_inner).step(QueueEvent::Health(LaneHealthEvent::TransientFailure(now())));
                    wake();
                    match pause(q, backoff(attempt), job.epoch) {
                        Pause::Waited => {}
                        Pause::Obsolete => break Err(error),
                        Pause::Stopped => return false,
                    }
                    attempt = attempt.saturating_add(1);
                }
            }
        };
        if answer.is_ok() {
            let mut state = q.0.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(&*state, QueueState::Running(inner) if inner.epoch == job.epoch) {
                state.step(QueueEvent::Health(LaneHealthEvent::Answered));
            }
        }
        match answer {
            Ok(value) => {
                if first { rune::marks::mark("session.read.received"); }
                let end = Instant::now();
                let mut read = crate::telemetry::Read { source: "server", fetch: Some((start, end)), ..Default::default() };
                if let Some((first_byte, bytes, parsing)) = crate::telemetry::take_read() {
                    (read.first_byte, read.bytes, read.json) = (Some(first_byte), bytes, Some((parsing, end)));
                    read.fetch = Some((start, parsing));
                }
                publish(value, read, effective_limit);
            }
            Err(error) => {
                {
                    let mut state = q.0.lock().unwrap_or_else(PoisonError::into_inner);
                    if let QueueState::Running(inner) = &mut *state {
                        if job.epoch == inner.epoch && job.cursor.is_none() {
                            inner.failed.insert(job.key.clone(), Instant::now() + Duration::from_secs(30));
                        }
                        inner.active.remove(&(job.epoch, job.key.clone(), job.cursor.clone(), explicit_open));
                    }
                }
                let read_of = bridge::ReadOf::of(job.cursor.as_deref(), job.one);
                if out.send((job.epoch, Err((job.key.clone(), read_of, explicit_open, error)))).is_ok() { wake(); }
            }
        }
    }
    true
}

/// Shrinks a message page limit after `TooLarge` so screenshot-heavy pages split under the 32 MiB
/// inline budget instead of failing the session load.
fn shrink_limit(current: usize, cap: u64, length: Option<u64>) -> usize {
    let half = (current / 2).max(1);
    match length {
        Some(len) if len > cap && cap > 0 => {
            let scaled = (u128::from(current as u64) * u128::from(cap)) / (u128::from(len) * 2);
            (scaled as usize).clamp(1, half)
        }
        _ => half,
    }
}

/// 250 ms, 500 ms, 1 s, 2 s, then 4 s between transient foreground read retries.
fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(250u64 << attempt.min(4))
}

enum Pause { Waited, Obsolete, Stopped }

fn epoch_changed(q: &Shared, epoch: u64) -> bool {
    !matches!(&*q.0.lock().unwrap_or_else(PoisonError::into_inner), QueueState::Running(inner) if inner.epoch == epoch)
}

/// Sleeps `total`, returning early if the pool stopped or `epoch` was superseded.
fn pause(q: &Shared, total: Duration, epoch: u64) -> Pause {
    let until = Instant::now() + total;
    while Instant::now() < until {
        match &*q.0.lock().unwrap_or_else(PoisonError::into_inner) {
            QueueState::Stopped => return Pause::Stopped,
            QueueState::Running(inner) if inner.epoch != epoch => return Pause::Obsolete,
            QueueState::Running(_) => {}
        }
        rune::task::sleep(Duration::from_millis(10).min(until - Instant::now()));
    }
    match &*q.0.lock().unwrap_or_else(PoisonError::into_inner) {
        QueueState::Stopped => Pause::Stopped,
        QueueState::Running(inner) if inner.epoch != epoch => Pause::Obsolete,
        QueueState::Running(_) => Pause::Waited,
    }
}
