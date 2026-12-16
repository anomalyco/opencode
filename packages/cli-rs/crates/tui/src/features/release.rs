//! Gives the system back the memory the client freed (`opencode_util::memory::release`).
//!
//! What frees a lot reports it here: rows leaving the transcript, a session's messages evicted from the store, the
//! media viewer closing, a script plugin build. A release then runs once the client is quiet, [`QUIET`] after the
//! last report and the last key, at most once per [`EVERY`], and only when the allocator holds at least [`FREE`]
//! free. One takes up to 20 ms, so it runs on a blocking worker, one at a time. It still waits for keys to stop: it
//! holds each arena's lock while it walks it.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use opentui::App;

/// Free memory below which a release is not worth its walk of the allocator.
const FREE: usize = 16 << 20;
/// How long reports and keys must stop before a release runs, so that it never lands in a scroll or in typing.
const QUIET: Duration = Duration::from_secs(2);
/// The least time between two releases.
const EVERY: Duration = Duration::from_secs(30);

/// Whether a release runs on its worker, which a release due meanwhile skips.
static RELEASING: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The UI thread's releases: whether one is waiting, the last report or key, the last release, and a count.
    static STATE: Cell<State> = const { Cell::new(State { pending: false, busy: None, last: None, runs: 0 }) };
}

#[derive(Clone, Copy)]
struct State {
    pending: bool,
    busy: Option<Instant>,
    last: Option<Instant>,
    runs: u64,
}

/// Keys push a waiting release back.
pub fn install(app: &App) {
    app.on_key_capture(|cx, _| {
        let now = cx.app().now();
        STATE.with(|state| state.set(State { busy: Some(now), ..state.get() }));
    });
}

/// Reports `rows` the transcript dropped.
pub fn dropped(app: &App, rows: usize) {
    if rows > 0 {
        freed(app);
    }
}

/// Reports that a lot of memory was freed, and schedules a release for when the client is quiet.
pub fn freed(app: &App) {
    let state = STATE.get();
    STATE.set(State { pending: true, busy: Some(app.now()), ..state });
    if !state.pending {
        wait(app, QUIET);
    }
}

/// Runs the waiting release after `delay`, or waits again if a report or key came since, or the last release is too
/// recent.
fn wait(app: &App, delay: Duration) {
    app.set_timeout(delay, |cx| {
        let now = cx.app().now();
        let mut state = STATE.get();
        let due =
            [state.busy.map(|busy| busy + QUIET), state.last.map(|last| last + EVERY)].into_iter().flatten().max();
        if let Some(due) = due.filter(|due| now < *due) {
            return wait(cx.app(), due - now);
        }
        (state.pending, state.last, state.runs) = (false, Some(now), state.runs + 1);
        STATE.set(state);
        if RELEASING.swap(true, Ordering::AcqRel) {
            return;
        }
        // The worker owns the flag: a runtime that shuts down drops the task unrun, and that frees it too.
        let releasing = Releasing;
        cx.app().runtime().spawn_blocking(move || {
            let _releasing = releasing;
            if opencode_util::memory::free().is_none_or(|free| free >= FREE) {
                opencode_util::memory::release();
            }
        });
    });
}

/// Clears [`RELEASING`] as it drops.
struct Releasing;

impl Drop for Releasing {
    fn drop(&mut self) {
        RELEASING.store(false, Ordering::Release);
    }
}

/// How many times a release was due on this thread, whether or not enough was free to run it.
pub fn runs() -> u64 {
    STATE.get().runs
}
