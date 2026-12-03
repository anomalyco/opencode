//! Background work off the UI thread and the [`Completer`] handle that resolves a JS Promise on the next poll.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune::Waker;

use crate::Data;

/// Outcome queued from any thread for a pending host async Promise.
pub(crate) type Completion = (u64, Result<Data, String>);

/// State shared between a script on the UI thread and background worker threads.
#[derive(Default)]
pub(crate) struct Shared {
    dirty: AtomicBool,
    completions: Mutex<Vec<Completion>>,
    waker: Mutex<Option<Waker>>,
    next_job: AtomicU64,
}

impl Shared {
    pub(crate) fn set_waker(&self, waker: Waker) {
        if let Ok(mut w) = self.waker.lock() {
            *w = Some(waker);
        }
    }

    /// Requests a frame so the next [`Script::poll`](crate::Script::poll) runs.
    pub(crate) fn wake(&self) {
        let waker = self.waker.lock().ok().and_then(|w| w.clone());
        if let Some(waker) = waker {
            waker();
        }
    }

    pub(crate) fn mark(&self) {
        self.dirty.store(true, Ordering::Release);
    }

    /// Whether anything arrived since the last check.
    pub(crate) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn take_completions(&self) -> Vec<Completion> {
        self.completions
            .lock()
            .map(|mut c| std::mem::take(&mut *c))
            .unwrap_or_default()
    }

    pub(crate) fn job(self: &Arc<Self>) -> Completer {
        Completer {
            id: self.next_job.fetch_add(1, Ordering::Relaxed) + 1,
            shared: self.clone(),
            done: false,
        }
    }
}

/// Settles one call of a host async function: the JS `Promise` resolves (or rejects) on the next
/// [`Script::poll`](crate::Script::poll). `Send`, so any thread can settle it.
/// Dropping it unfinished resolves the Promise with `null`.
pub struct Completer {
    pub(crate) id: u64,
    shared: Arc<Shared>,
    done: bool,
}

impl Completer {
    /// Resolves the JS Promise with `value`.
    pub fn complete(mut self, value: impl Into<Data>) {
        self.finish(Ok(value.into()));
    }

    /// Rejects the JS Promise with an `Error(message)`.
    pub fn reject(mut self, message: impl Into<String>) {
        self.finish(Err(message.into()));
    }

    fn finish(&mut self, outcome: Result<Data, String>) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        if let Ok(mut c) = self.shared.completions.lock() {
            c.push((self.id, outcome));
        }
        self.shared.mark();
        self.shared.wake();
    }
}

impl Drop for Completer {
    fn drop(&mut self) {
        self.finish(Ok(Data::Nil));
    }
}

/// Runs `job` off the UI thread (natively) or via `rune::task::spawn` (on wasm32).
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_blocking(job: impl FnOnce() + Send + 'static) {
    use std::sync::OnceLock;
    use std::sync::mpsc::{Sender, channel};

    type Job = Box<dyn FnOnce() + Send>;
    static POOL: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..4 {
            let rx = rx.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("rune-js-worker-{i}"))
                .spawn(move || {
                    loop {
                        let job = rx.lock().ok().and_then(|r| r.recv().ok());
                        match job {
                            Some(job) => job(),
                            None => break,
                        }
                    }
                });
            if spawned.is_err() {
                break;
            }
        }
        Mutex::new(tx)
    });
    let sent = pool.lock().map(|tx| tx.send(Box::new(job)));
    if let Ok(Err(failed)) = sent {
        (failed.0)();
    }
}

/// Runs `job` on wasm32 via `rune::task::spawn`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_blocking(job: impl FnOnce() + Send + 'static) {
    let _ = rune::task::spawn("rune-js-worker", job);
}
