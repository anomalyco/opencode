//! Hex's capture API: Hex records the microphone the user chose in Hex, the app keeps the
//! capture alive until the stop or the cancel, then waits for the whole transcript. Asked for,
//! Hex also sends the words so far while its model streams. A pause never ends it, and Hex
//! pastes nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

// The page's clock in a browser, where std's panics; std's own natively.
use web_time::Instant;

use super::{Cmd, Heard, Problem, TAIL};
use crate::{Capture, Hex, LevelSlot, NO_ENGINE};

/// How long a Hex that's just started has to load its model before its listener records.
const WARM_UP: Duration = Duration::from_secs(30);
/// Keep-alive cadence; Hex drops a capture that misses 10 s of heartbeats.
const HEARTBEAT: Duration = Duration::from_secs(3);
/// Poll cap while an optional partials stream is open (`dictate` borrows `&Receiver<Cmd>`, which
/// is `!Sync` and cannot be forwarded onto a multiplexed channel without changing the public
/// signature). Without an open partials stream, `run` sleeps directly until `HEARTBEAT`.
const PARTIAL_POLL: Duration = Duration::from_millis(250);

/// `records`: this Hex said it records captures (`Hex::start`). `warming`: this dictation
/// started that Hex, whose listener records only once its model has loaded, so the start is
/// asked again until then.
pub(super) fn run(
    hex: &Hex,
    cmds: &Receiver<Cmd>,
    warming: bool,
    records: bool,
    levels: Option<&Arc<LevelSlot>>,
    heard: &mut dyn FnMut(Heard),
) {
    let cap = match start(hex, cmds, warming, records) {
        Some(Ok(c)) => c,
        Some(Err(why)) => return heard(Heard::Failed(Problem::of(why))),
        None => return,
    };
    let mut words = follow(hex, &cap);
    let _levels_guard = levels.and_then(|slot| follow_levels(hex, &cap, Arc::clone(slot)));
    heard(Heard::Ready);
    let mut beat = Instant::now();
    let mut missed = 0;
    let mut shown = (String::new(), String::new());
    loop {
        let heartbeat_rem = HEARTBEAT.saturating_sub(beat.elapsed());
        let wait = if words.is_some() { PARTIAL_POLL.min(heartbeat_rem) } else { heartbeat_rem };
        match cmds.recv_timeout(wait) {
            Ok(Cmd::Stop) => break,
            Ok(Cmd::Cancel) | Err(RecvTimeoutError::Disconnected) => return hex.cancel(&cap),
            Err(RecvTimeoutError::Timeout) => {}
        }
        // Only the newest words matter; each carries the whole text so far.
        let (latest, closed) = words.as_ref().map_or((None, false), drain_latest_partial);
        if closed {
            words = None;
        }
        if let Some(latest) = latest
            && latest != shown
        {
            // Reuse `shown`'s buffers: each partial carries the whole text so far.
            shown.0.clone_from(&latest.0);
            shown.1.clone_from(&latest.1);
            heard(Heard::Partial { stable: latest.0, tentative: latest.1 });
        }
        if beat.elapsed() >= HEARTBEAT {
            beat = Instant::now();
            match hex.heartbeat(&cap) {
                Ok(()) => missed = 0,
                // Hex ended it (Escape in Hex, or it restarted): there's nothing to finish.
                Err(code) if code.starts_with("dictation-") => return heard(Heard::Failed(Problem::of("Hex stopped listening"))),
                Err(_) => {
                    missed += 1;
                    if missed >= 3 {
                        return heard(Heard::Failed(Problem::of("Lost Hex while listening")));
                    }
                }
            }
        }
    }
    std::thread::sleep(TAIL);
    heard(match hex.finish(&cap) {
        Ok(words) if words.trim().is_empty() => Heard::Failed(Problem::of("Hex heard nothing")),
        Ok(words) => Heard::Words(words),
        Err(why) => Heard::Failed(Problem::of(why)),
    });
}

/// Starts the capture, asking again while a Hex this dictation started loads its model. None
/// when the app cancelled meanwhile.
fn start(hex: &Hex, cmds: &Receiver<Cmd>, warming: bool, records: bool) -> Option<Result<Capture, String>> {
    let since = Instant::now();
    loop {
        match hex.start(records) {
            Err(why) if warming && why == NO_ENGINE && since.elapsed() < WARM_UP => {}
            other => return Some(other),
        }
        match cmds.recv_timeout(Duration::from_millis(500)) {
            Ok(Cmd::Cancel) | Err(RecvTimeoutError::Disconnected) => return None,
            Ok(Cmd::Stop) => return Some(Err("Hex is still starting".into())),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Drains queued partials, keeping only the newest, and reports whether the sender closed.
fn drain_latest_partial(rx: &Receiver<(String, String)>) -> (Option<(String, String)>, bool) {
    let mut latest = None;
    loop {
        match rx.try_recv() {
            Ok(w) => latest = Some(w),
            Err(TryRecvError::Empty) => return (latest, false),
            Err(TryRecvError::Disconnected) => return (latest, true),
        }
    }
}

/// The capture's words so far on their own thread, as they come.
fn follow(hex: &Hex, cap: &Capture) -> Option<Receiver<(String, String)>> {
    // A Hex without them (macOS, or older) sends none, and the words come from the finish.
    let words = hex.partials(cap).ok()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for w in words {
            if tx.send(w).is_err() {
                break;
            }
        }
    });
    Some(rx)
}

struct StopGuard(Arc<AtomicBool>);

impl Drop for StopGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Streams microphone levels into `slot` on a dedicated thread, ignoring older Hex builds that
/// refuse `/levels`. Dropping the returned guard stops storing samples once the capture ends.
fn follow_levels(hex: &Hex, cap: &Capture, slot: Arc<LevelSlot>) -> Option<StopGuard> {
    let hex = hex.clone();
    let cap = cap.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&stop);
    // Open the SSE socket on the reader thread so a delayed header flush never stalls `Heard::Ready`.
    std::thread::Builder::new()
        .name("hex-levels".to_owned())
        .spawn(move || {
            let Ok(stream) = hex.levels(&cap) else { return };
            for level in stream {
                if done.load(Ordering::Acquire) {
                    break;
                }
                slot.store(level);
            }
        })
        .ok()?;
    Some(StopGuard(stop))
}
