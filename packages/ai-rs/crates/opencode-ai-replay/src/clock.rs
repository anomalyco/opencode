//! Deterministic test clocks (`InstantClock`, `ManualClock`) implementing `opencode_ai::media::job::Clock`.
//!
//! Enables zero-real-time cassette replay and exact fake-clock assertions for polling,
//! poll deadlines, and `retry-after` backoff.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use opencode_ai::media::job::Clock;
use opencode_ai::transport::BoxFuture;
use tokio::sync::{Notify, oneshot};

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Zero-delay clock that advances its logical time immediately on every `sleep` and skips
/// deadline timers so multi-poll cassettes replay instantaneously without recording bogus sleeps.
#[derive(Debug, Default)]
pub struct InstantClock {
    now_ms: AtomicU64,
    sleeps: Mutex<Vec<Duration>>,
}

impl InstantClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn starting_at(now_ms: u64) -> Self {
        Self {
            now_ms: AtomicU64::new(now_ms),
            sleeps: Mutex::new(Vec::new()),
        }
    }

    pub fn recorded_sleeps(&self) -> Vec<Duration> {
        lock_unpoisoned(&self.sleeps).clone()
    }
}

impl Clock for InstantClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let delta_ms = duration.as_millis().min(u64::MAX as u128) as u64;
        self.now_ms.fetch_add(delta_ms, Ordering::SeqCst);
        lock_unpoisoned(&self.sleeps).push(duration);
        Box::pin(async {})
    }

    fn deadline_sleep(&self, _duration: Duration) -> Option<BoxFuture<'static, ()>> {
        None
    }
}

struct PendingSleep {
    wake_at_ns: u128,
    tx: oneshot::Sender<()>,
}

struct ManualClockState {
    now_ns: u128,
    sleeps: Vec<Duration>,
    waiters: Vec<PendingSleep>,
}

/// Deterministic manual clock modeled after Effect's `TestClock`.
///
/// Time only moves when [`ManualClock::advance`] is called; every `sleep` and `deadline_sleep`
/// parks until logical time reaches its target wake timestamp. Uses a [`Notify`] so callers
/// wait deterministically for sleepers to park without fixed `yield_now` retry counts.
#[derive(Clone)]
pub struct ManualClock {
    state: Arc<Mutex<ManualClockState>>,
    sleeper_added: Arc<Notify>,
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ManualClock {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ManualClockState {
                now_ns: 0,
                sleeps: Vec::new(),
                waiters: Vec::new(),
            })),
            sleeper_added: Arc::new(Notify::new()),
        }
    }

    fn has_waiters(&self) -> bool {
        lock_unpoisoned(&self.state)
            .waiters
            .iter()
            .any(|w| !w.tx.is_closed())
    }

    /// Wait until at least one active sleeper is parked on this clock, panicking after a bounded
    /// safety timeout instead of hanging or silently continuing.
    pub async fn wait_until_sleeping(&self) {
        let wait = async {
            loop {
                let notified = self.sleeper_added.notified();
                if self.has_waiters() {
                    return;
                }
                notified.await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(2), wait)
            .await
            .is_err()
        {
            panic!("ManualClock::wait_until_sleeping timed out waiting for a sleeper to park");
        }
    }

    /// Wait until at least `count` sleeps have been registered on this clock, panicking after a
    /// bounded safety timeout instead of hanging or continuing early.
    pub async fn wait_for_sleep_count(&self, count: usize) {
        let wait = async {
            loop {
                let notified = self.sleeper_added.notified();
                if lock_unpoisoned(&self.state).sleeps.len() >= count {
                    return;
                }
                notified.await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(2), wait)
            .await
            .is_err()
        {
            panic!("ManualClock::wait_for_sleep_count({count}) timed out");
        }
    }

    /// Drive `fut` to completion by advancing logical time by `step` whenever `fut` parks on a
    /// clock sleep. Fails loudly if `fut` stalls without registering a sleeper or exceeds
    /// `max_steps` advances.
    pub async fn drive<F: std::future::Future>(
        &self,
        fut: F,
        step: Duration,
        max_steps: usize,
    ) -> F::Output {
        tokio::pin!(fut);
        let mut steps = 0usize;
        loop {
            tokio::select! {
                biased;
                output = &mut fut => return output,
                () = self.wait_until_sleeping() => {
                    assert!(
                        steps < max_steps,
                        "ManualClock::drive exceeded {max_steps} steps of {step:?} without completing"
                    );
                    self.advance(step).await;
                    steps += 1;
                }
            }
        }
    }

    /// Advance logical time by `delta` and wake every sleeper whose wake time is `<= now`.
    pub async fn advance(&self, delta: Duration) {
        let ready = {
            let mut st = lock_unpoisoned(&self.state);
            st.now_ns = st.now_ns.saturating_add(delta.as_nanos());
            let now = st.now_ns;
            let mut ready = Vec::new();
            let mut remaining = Vec::new();
            for waiter in st.waiters.drain(..) {
                if waiter.tx.is_closed() {
                    continue;
                }
                if waiter.wake_at_ns <= now {
                    ready.push(waiter.tx);
                } else {
                    remaining.push(waiter);
                }
            }
            st.waiters = remaining;
            ready
        };
        for tx in ready {
            let _ = tx.send(());
        }
        tokio::task::yield_now().await;
    }

    /// All sleep durations requested on this clock so far.
    pub fn recorded_sleeps(&self) -> Vec<Duration> {
        lock_unpoisoned(&self.state).sleeps.clone()
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        let ns = lock_unpoisoned(&self.state).now_ns;
        (ns / 1_000_000).min(u64::MAX as u128) as u64
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let rx = {
            let mut st = lock_unpoisoned(&self.state);
            st.sleeps.push(duration);
            if duration.is_zero() {
                return Box::pin(async {});
            }
            let (tx, rx) = oneshot::channel();
            let wake_at_ns = st.now_ns.saturating_add(duration.as_nanos());
            st.waiters.push(PendingSleep { wake_at_ns, tx });
            rx
        };
        self.sleeper_added.notify_waiters();
        Box::pin(async move {
            let _ = rx.await;
        })
    }
}
