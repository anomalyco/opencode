//! Native single-flight coalescing for concurrent identical `GET` exchanges.
//!
//! Only currently executing requests stay in the map. Finished entries are removed before
//! waiting callers are woken (including on panic via `FlightGuard`), so errors are never
//! cached and only `2xx` responses are shared with followers.

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub(crate) struct TransportState;

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::collections::HashMap;
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
    use std::time::Duration;

    use rune_core::time::Instant;

    use super::super::http::{Answer, AnswerBody};

    const SHRINK_CAPACITY: usize = 64;

    /// Per-connection native transport state shared across [`super::super::Server`] clones
    /// (reset alongside `agent` when credentials change).
    #[derive(Default)]
    pub(crate) struct TransportState {
        pub(crate) flight: InFlight,
        pub(crate) etag: super::super::etag_cache::EtagCache,
    }

    /// Canonical request identity shared by `InFlight` and `EtagCache`.
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub(crate) struct RequestKey {
        url: String,
        headers: Vec<(String, String)>,
        auth_digest: Option<(u64, u64, usize)>,
    }

    impl RequestKey {
        /// Builds a canonical request key, returning `None` when the request carries a bypass
        /// header (`Range`, `If-None-Match`, `If-Modified-Since`, `Cache-Control`, `Pragma`,
        /// `Authorization`, `Cookie`) or any header outside the known response-varying set.
        pub(crate) fn build(
            url: &str,
            headers: &[(&str, &str)],
            auth: Option<&str>,
        ) -> Option<Self> {
            let mut canonical = Vec::new();
            for &(raw_name, raw_val) in headers {
                let name = raw_name.trim().to_ascii_lowercase();
                if matches!(
                    name.as_str(),
                    "x-opencode-directory"
                        | "x-opencode-capabilities"
                        | "accept"
                        | "accept-encoding"
                ) {
                    canonical.push((name, raw_val.trim().to_owned()));
                } else {
                    return None;
                }
            }
            canonical.sort();
            Some(Self {
                url: normalize_url(url),
                headers: canonical,
                auth_digest: auth.map(digest_auth),
            })
        }

        pub(crate) fn estimated_bytes(&self) -> usize {
            let mut total = self.url.capacity().saturating_add(
                self.headers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, String)>()),
            );
            for (k, v) in &self.headers {
                total = total
                    .saturating_add(k.capacity())
                    .saturating_add(v.capacity());
            }
            total
        }
    }

    /// Canonical key for coalescing identical concurrent `GET` requests (including body `limit`).
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub(crate) struct FlightKey {
        request: RequestKey,
        limit: u64,
    }

    impl FlightKey {
        pub(crate) fn from_request(request: RequestKey, limit: u64) -> Self {
            Self { request, limit }
        }

        fn estimated_bytes(&self) -> usize {
            self.request.estimated_bytes()
        }
    }

    fn digest_auth(auth: &str) -> (u64, u64, usize) {
        static SEEDS: OnceLock<(RandomState, RandomState)> = OnceLock::new();
        let (a, b) = SEEDS.get_or_init(|| (RandomState::new(), RandomState::new()));
        (
            a.hash_one(auth.as_bytes()),
            b.hash_one(auth.as_bytes()),
            auth.len(),
        )
    }

    fn strip_encoded_location_key(part: &str) -> Option<&str> {
        let b = part.as_bytes();
        if b.len() >= 24
            && &b[..8] == b"location"
            && b[8..11].eq_ignore_ascii_case(b"%5b")
            && &b[11..20] == b"directory"
            && b[20..24].eq_ignore_ascii_case(b"%5d=")
        {
            Some(&part[24..])
        } else {
            None
        }
    }

    fn normalize_url(url: &str) -> String {
        let no_frag = url.split('#').next().unwrap_or(url);
        let Some((path, query)) = no_frag.split_once('?') else {
            return no_frag.to_owned();
        };
        let mut out = String::with_capacity(no_frag.len());
        out.push_str(path);
        out.push('?');
        for (i, part) in query.split('&').enumerate() {
            if i > 0 {
                out.push('&');
            }
            if let Some(rest) = part
                .strip_prefix("location[directory]=")
                .or_else(|| strip_encoded_location_key(part))
            {
                out.push_str("location%5Bdirectory%5D=");
                out.push_str(rest);
            } else {
                out.push_str(part);
            }
        }
        out
    }

    #[derive(Default)]
    enum SlotState {
        #[default]
        Pending,
        /// `Answer::body` is always promoted to `AnswerBody::Shared` before publication.
        Ready(Answer),
        Retry,
    }

    #[derive(Default)]
    struct Slot {
        state: Mutex<SlotState>,
        ready: Condvar,
        /// Count of followers registered while holding `InFlight::entries` that have not yet left
        /// (decremented while holding `state` so `resolve` never clones after the last follower
        /// exits and never misses a follower registered before `remove_entry`).
        waiters: AtomicUsize,
    }

    pub(crate) enum WaitOutcome {
        Answer(Answer),
        TimedOut,
        Retry,
    }

    impl Slot {
        /// Must be called only after the slot is removed from `InFlight::entries` (with the map
        /// lock already dropped) so `waiters` is monotonically non-increasing and no two locks
        /// are ever held at once.
        fn resolve(&self, answer: Option<&mut Answer>) {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let has_waiters = self.waiters.load(Ordering::Acquire) > 0;
            *guard = match answer {
                Some(a) if has_waiters => {
                    let body = a.body.share();
                    SlotState::Ready(Answer {
                        status: a.status,
                        content_type: a.content_type.clone(),
                        location: a.location.clone(),
                        body: AnswerBody::Shared(body),
                        first_byte: a.first_byte,
                    })
                }
                _ => SlotState::Retry,
            };
            drop(guard);
            if has_waiters {
                self.ready.notify_all();
            }
        }
    }

    /// Waiter registration guard; decrements `Slot::waiters` under `Slot::state` on exit or drop.
    pub(crate) struct Waiter {
        slot: Arc<Slot>,
        active: bool,
    }

    impl Waiter {
        pub(crate) fn wait(mut self, timeout: Option<Duration>) -> WaitOutcome {
            let deadline = timeout.and_then(|t| Instant::now().checked_add(t));
            let mut guard = self
                .slot
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let outcome = loop {
                match &*guard {
                    SlotState::Pending => {}
                    SlotState::Ready(answer) => break WaitOutcome::Answer(answer.clone()),
                    SlotState::Retry => break WaitOutcome::Retry,
                }
                if let Some(dl) = deadline {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break WaitOutcome::TimedOut;
                    }
                    let (next, _) = self
                        .slot
                        .ready
                        .wait_timeout(guard, rem)
                        .unwrap_or_else(PoisonError::into_inner);
                    guard = next;
                } else {
                    guard = self
                        .slot
                        .ready
                        .wait(guard)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            self.slot.waiters.fetch_sub(1, Ordering::AcqRel);
            self.active = false;
            drop(guard);
            outcome
        }
    }

    impl Drop for Waiter {
        fn drop(&mut self) {
            if self.active {
                let _guard = self
                    .slot
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                self.slot.waiters.fetch_sub(1, Ordering::AcqRel);
                self.active = false;
            }
        }
    }

    pub(crate) enum Enter<'a> {
        Lead(FlightGuard<'a>),
        Wait(Waiter),
    }

    /// Removes the in-flight map entry and wakes waiting followers even on early return or panic.
    pub(crate) struct FlightGuard<'a> {
        flight: &'a InFlight,
        key: (u64, FlightKey),
        slot: Arc<Slot>,
        done: bool,
    }

    impl FlightGuard<'_> {
        pub(crate) fn finish(mut self, answer: Option<&mut Answer>) {
            self.done = true;
            self.remove_entry();
            self.slot.resolve(answer);
        }

        fn remove_entry(&self) {
            let mut entries = self
                .flight
                .entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if entries
                .get(&self.key)
                .is_some_and(|cur| Arc::ptr_eq(cur, &self.slot))
            {
                entries.remove(&self.key);
            }
            if entries.is_empty() && entries.capacity() > SHRINK_CAPACITY {
                entries.shrink_to(0);
            }
        }
    }

    impl Drop for FlightGuard<'_> {
        fn drop(&mut self) {
            if !self.done {
                self.remove_entry();
                self.slot.resolve(None);
            }
        }
    }

    #[derive(Default)]
    pub(crate) struct InFlight {
        generation: AtomicU64,
        entries: Mutex<HashMap<(u64, FlightKey), Arc<Slot>>>,
    }

    impl InFlight {
        pub(crate) fn bump_generation(&self) {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }

        pub(crate) fn enter(&self, key: FlightKey) -> Enter<'_> {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            let entry_key = (self.generation.load(Ordering::Acquire), key);
            if let Some(slot) = entries.get(&entry_key) {
                slot.waiters.fetch_add(1, Ordering::AcqRel);
                return Enter::Wait(Waiter {
                    slot: Arc::clone(slot),
                    active: true,
                });
            }
            let slot = Arc::new(Slot::default());
            entries.insert(entry_key.clone(), Arc::clone(&slot));
            Enter::Lead(FlightGuard {
                flight: self,
                key: entry_key,
                slot,
                done: false,
            })
        }

        pub(crate) fn estimated_bytes(&self) -> usize {
            let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            let mut total = std::mem::size_of::<TransportState>().saturating_add(
                entries
                    .capacity()
                    .saturating_mul(std::mem::size_of::<((u64, FlightKey), Arc<Slot>)>()),
            );
            for (_, key) in entries.keys() {
                total = total.saturating_add(key.estimated_bytes());
            }
            total
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use imp::{Enter, FlightKey, RequestKey, TransportState, WaitOutcome};
