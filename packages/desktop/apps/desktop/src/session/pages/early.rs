//! A page asked for before its reader existed: the launch asks for the restored session's newest
//! page beside its first reads (`launch::boot`), a round trip before the window connects and its
//! reader can ask.
//!
//! Never parks a `session-open` worker thread: if the early read already finished, its value is
//! handed directly to the foreground job; if it is still in flight, `"opencode-first-page"`
//! completes and publishes (or retries on failure) on its own thread while the foreground lanes
//! stay free to serve active tab switches immediately.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use opencode_kit::{client::Server, model::WireMessagePage};
use rune::time::Instant;

use super::{Fetch, FetchOpts};

type OnDone = Box<dyn FnOnce(Option<WireMessagePage>, Instant) + Send>;

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum State {
    InFlight { asked: Instant, on_done: Option<OnDone> },
    Ready { asked: Instant, answer: Option<WireMessagePage>, ended: Instant },
    Consumed,
}

pub(super) enum Claim {
    Ready { value: WireMessagePage, asked: Instant, ended: Instant },
    Attached,
    Miss,
}

#[cfg(not(target_arch = "wasm32"))]
struct EarlyWorkerGuard(Arc<AtomicBool>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for EarlyWorkerGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Pre-connect head-start page read for the restored session.
pub struct Early {
    path: String,
    asked: Instant,
    state: Arc<Mutex<State>>,
    worker_running: Arc<AtomicBool>,
    ready_unclaimed: Arc<AtomicBool>,
}

/// How long an early page stands in for a read: the launch's own connect comes milliseconds
/// after it; a session opened later than this reads its page anew.
const FRESH: Duration = Duration::from_secs(10);

impl Early {
    /// Asks `server` for `path` on a thread of its own.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn ask(server: &Server, path: String) -> Option<Early> {
        let asked = Instant::now();
        let state = Arc::new(Mutex::new(State::InFlight { asked, on_done: None }));
        let worker_running = Arc::new(AtomicBool::new(true));
        let ready_unclaimed = Arc::new(AtomicBool::new(false));
        let (server, asked_path, shared) = (server.clone(), path.clone(), state.clone());
        let (worker_ref, ready_ref) = (Arc::clone(&worker_running), Arc::clone(&ready_unclaimed));
        std::thread::Builder::new()
            .name("opencode-first-page".into())
            .spawn(move || {
                procwatch::alloc::tag_thread("desktop.pages");
                let _worker_guard = EarlyWorkerGuard(worker_ref);
                let answer = opencode_kit::async_task::block_on_fast(server.read_early_message_page(&asked_path)).ok();
                let ended = Instant::now();
                let deliver = {
                    let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    match std::mem::replace(&mut *guard, State::Consumed) {
                        State::InFlight { on_done: Some(done), .. } => Some((done, answer)),
                        State::InFlight { asked, on_done: None } => {
                            if answer.is_some() {
                                ready_ref.store(true, Ordering::Release);
                            }
                            *guard = State::Ready { asked, answer, ended };
                            None
                        }
                        other => {
                            *guard = other;
                            None
                        }
                    }
                };
                if let Some((done, answer)) = deliver {
                    done(answer, ended);
                }
            })
            .ok()?;
        Some(Early { path, asked, state, worker_running, ready_unclaimed })
    }

    /// Lock-free UI-thread check whether `"opencode-first-page"` is still executing (including any
    /// attached completion callback) or holds an unconsumed fresh `WireMessagePage`.
    #[inline]
    pub(crate) fn is_in_flight(&self) -> bool {
        self.worker_running.load(Ordering::Acquire)
            || (self.ready_unclaimed.load(Ordering::Acquire) && self.asked.elapsed() < FRESH)
    }

    /// Claims the early read for `path` without blocking. If still in flight, `make_on_done`
    /// registers the completion callback executed on `"opencode-first-page"` when it finishes.
    pub(super) fn claim(&self, path: &str, make_on_done: impl FnOnce(Instant) -> OnDone) -> Claim {
        if self.path != path {
            return Claim::Miss;
        }
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let prev = std::mem::replace(&mut *guard, State::Consumed);
        self.ready_unclaimed.store(false, Ordering::Release);
        match prev {
            State::InFlight { asked, on_done: None } if asked.elapsed() < FRESH => {
                let done = make_on_done(asked);
                *guard = State::InFlight { asked, on_done: Some(done) };
                Claim::Attached
            }
            State::Ready { asked, answer: Some(value), ended } if asked.elapsed() < FRESH => {
                Claim::Ready { value, asked, ended }
            }
            _ => Claim::Miss,
        }
    }
}

impl super::Pages {
    pub(crate) fn live(server: Server, wake: rune::Waker, early: Option<Early>, images: Arc<rune::ImageCache>) -> Self {
        let base = server.base.clone();
        let lazy = Arc::default();
        let mut pages = Self::new(fetch(server, Arc::clone(&lazy)), wake, images);
        pages.lazy = lazy;
        pages.server = base;
        pages.early = early;
        pages
    }
}

/// The live reader's direct HTTP reads of `server`.
fn fetch(server: Server, lazy: Arc<AtomicBool>) -> Fetch {
    Arc::new(move |path, opts: FetchOpts| {
        let lazy = lazy.load(Ordering::Relaxed);
        let (server, path) = (server.clone(), path.to_owned());
        Box::pin(async move {
            server.read_history_page(&path, opts.explicit_open, opts.single_message, lazy).await.map(|(page, t)| {
                crate::telemetry::note_read(t.first_byte, t.bytes, t.parsing);
                page
            })
        })
    })
}

impl crate::App {
    pub(super) fn lazy_history_enabled(&self) -> bool {
        use session_view::detail::Category;
        let detail = self.settings.timeline_detail;
        self.settings.lazy_history() && !detail.expanded(Category::Shell) && !detail.expanded(Category::Thinking)
    }

    pub(crate) fn sync_lazy_history(&self) {
        let lazy = self.lazy_history_enabled();
        self.checkout.for_each_parked(|_, pages, _, _| {
            if let Some(pool) = &pages.pool { pool.lazy.store(lazy, Ordering::Relaxed); }
        });
        let Some(pool) = &self.pages.pool else { return };
        pool.lazy.store(lazy, Ordering::Relaxed);
        if let crate::Route::Session { id, .. } = &*self.route {
            self.hydrate_loaded(id);
        }
    }
}
