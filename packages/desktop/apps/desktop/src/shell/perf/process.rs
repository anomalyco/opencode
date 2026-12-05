//! Shared process-wide memory sampler and history built directly on `rune_perf_monitor`.
//!
//! One [`ProcessSampler`] + [`ProcessHistory`] serves every window in the process:
//! - Staggered windows share a single 1 Hz request cadence (no double OS polling).
//! - Each completed [`MemorySample`] acquisition timestamp is ingested exactly once.
//! - Rest reclaim is bracketed asynchronously through an explicit [`RestReclaimState`] machine;
//!   `procwatch::usage()` is never called synchronously on the UI thread inside `rest_all`.
//! - Dropping the last active [`ProcessLease`] resets [`ProcessHistory`] so reopening the monitor
//!   hours later never fits an OLS slope across an idle gap.
//! - On `wasm32`, no OS worker is started and snapshots report `status = "unsupported"`.

use std::sync::OnceLock;

use rune::time::Instant;
use rune_perf_monitor::ProcessHistory;

use super::snapshot::{PerfMemoryPoint, PerfProcess, ProcessStatus};

/// Common monotonic launch origin shared across frame `atMs` and memory `atMs`.
pub fn launch_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(rune::time::now)
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use rune::time::Instant;
    use rune_perf_monitor::{MemorySample, ProcessHistory, ProcessSampler, SamplingLease};

    use super::launch_origin;
    use crate::shell::perf::snapshot::{PerfMemoryPoint, PerfProcess, ProcessStatus};

    /// Minimum interval between process-wide OS memory read requests across all open windows.
    const REQUEST_CADENCE: Duration = Duration::from_secs(1);

    /// Maximum age of a pre-rest sample still eligible to pair with a post-rest reading.
    /// Generous `30 s` window avoids racing Rune's `REST_AFTER = 10 s` threshold.
    const MAX_REST_BEFORE_AGE: Duration = Duration::from_secs(30);

    /// Explicit state machine for pairing a pre-rest resident reading with an asynchronous
    /// post-rest reading from the `rune-perf-memory` worker thread.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum RestReclaimState {
        #[default]
        Idle,
        AwaitingAfter {
            before_rss: u64,
            rest_at: Instant,
        },
    }

    #[derive(Default)]
    struct SharedInner {
        history: ProcessHistory,
        revision: u64,
        active_leases: usize,
        last_requested_at: Option<Instant>,
        last_ingested_at: Option<Instant>,
        rest_reclaim: RestReclaimState,
    }

    struct SharedProcess {
        sampler: ProcessSampler,
        inner: Mutex<SharedInner>,
    }

    fn shared() -> &'static SharedProcess {
        static INSTANCE: OnceLock<SharedProcess> = OnceLock::new();
        INSTANCE.get_or_init(|| SharedProcess {
            sampler: ProcessSampler::default(),
            inner: Mutex::new(SharedInner::default()),
        })
    }

    /// Reference-counted sampling lease that resets `ProcessHistory` when the last visible,
    /// live monitor drops it.
    pub struct ProcessLease {
        inner: SamplingLease,
    }

    impl Drop for ProcessLease {
        fn drop(&mut self) {
            let mut st = shared().inner.lock().unwrap_or_else(|e| e.into_inner());
            st.active_leases = st.active_leases.saturating_sub(1);
            if st.active_leases == 0 {
                st.history.clear();
                st.history.release_export_history();
                st.rest_reclaim = RestReclaimState::Idle;
                st.last_requested_at = None;
                st.last_ingested_at = None;
                st.revision = st.revision.wrapping_add(1);
            }
        }
    }

    fn at_ms(at: Instant) -> f64 {
        at.saturating_duration_since(launch_origin()).as_secs_f64() * 1000.0
    }

    pub fn subscribe() -> ProcessLease {
        let sp = shared();
        let inner = sp.sampler.subscribe();
        let mut st = sp.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.active_leases = st.active_leases.saturating_add(1);
        st.history.set_export_recording(true);
        ProcessLease { inner }
    }

    pub fn poll_sample(lease: &ProcessLease, now: Instant) -> u64 {
        let sp = shared();
        let latest = sp.sampler.latest();
        let (should_request, rev) = {
            let mut st = sp.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sample) = latest {
                ingest_locked(&mut st, sample);
            }
            let due = st
                .last_requested_at
                .is_none_or(|prev| now.saturating_duration_since(prev) >= REQUEST_CADENCE);
            if due {
                st.last_requested_at = Some(now);
            }
            (due, st.revision)
        };
        if should_request {
            lease.inner.request();
        }
        rev
    }

    pub fn note_rest(lease: Option<&ProcessLease>, now: Instant) {
        let Some(lease) = lease else { return };
        let sp = shared();
        let latest = sp.sampler.latest();
        let armed = {
            let mut st = sp.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sample) = latest {
                ingest_locked(&mut st, sample);
            }
            let before = st.history.samples().last().copied().and_then(|s| {
                let fresh = now.saturating_duration_since(s.at) <= MAX_REST_BEFORE_AGE;
                fresh.then_some(s.usage.resident).flatten()
            });
            if let Some(before_rss) = before {
                st.rest_reclaim = RestReclaimState::AwaitingAfter { before_rss, rest_at: now };
                st.last_requested_at = Some(now);
                true
            } else {
                false
            }
        };
        if armed {
            lease.inner.request();
        }
    }

    fn ingest_locked(st: &mut SharedInner, sample: MemorySample) {
        if st.last_ingested_at.is_some_and(|prev| sample.at <= prev) {
            return;
        }
        st.last_ingested_at = Some(sample.at);
        st.history.push(sample);
        if let RestReclaimState::AwaitingAfter { before_rss, rest_at } = st.rest_reclaim
            && sample.at > rest_at
        {
            if let Some(after_rss) = sample.usage.resident {
                st.history.record_rest_reclaim(rest_at, before_rss, after_rss);
            }
            st.rest_reclaim = RestReclaimState::Idle;
        }
        st.revision = st.revision.wrapping_add(1);
    }

    pub fn snapshot() -> PerfProcess {
        let sp = shared();
        let latest = sp.sampler.latest();
        let mut st = sp.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sample) = latest {
            ingest_locked(&mut st, sample);
        }
        let samples: Vec<PerfMemoryPoint> = st.history.samples().map(project_sample).collect();
        let status = if samples.is_empty() { ProcessStatus::Waiting } else { ProcessStatus::Available };
        let last_rest = st.history.last_rest_reclaim();
        PerfProcess {
            revision: st.revision,
            status,
            samples,
            rss_bytes_per_second: st.history.rss_bytes_per_second(),
            last_rest_rss_drop_bytes: last_rest.and_then(|r| i64::try_from(r.delta_bytes).ok()),
            last_rest_reclaim_at_ms: last_rest.map(|r| at_ms(r.at)),
        }
    }

    pub fn clone_history() -> Option<ProcessHistory> {
        let sp = shared();
        let latest = sp.sampler.latest();
        let mut st = sp.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sample) = latest {
            ingest_locked(&mut st, sample);
        }
        Some(st.history.clone())
    }

    pub fn with_history<R>(f: impl FnOnce(Option<&ProcessHistory>, &'static str) -> R) -> R {
        let sp = shared();
        let latest = sp.sampler.latest();
        let mut st = sp.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sample) = latest {
            ingest_locked(&mut st, sample);
        }
        let status = if st.history.export_sample_count() == 0
            && st.history.samples().next().is_none()
        {
            ProcessStatus::Waiting.as_str()
        } else {
            ProcessStatus::Available.as_str()
        };
        f(Some(&st.history), status)
    }

    fn project_sample(s: &MemorySample) -> PerfMemoryPoint {
        PerfMemoryPoint {
            at_ms: at_ms(s.at),
            resident_bytes: s.usage.resident,
            resident_peak_bytes: s.usage.resident_peak,
            private_commit_bytes: s.usage.private_commit,
            anonymous_resident_bytes: s.usage.anonymous_resident,
            footprint_bytes: s.usage.footprint,
            footprint_peak_bytes: s.usage.footprint_peak,
            heap_live_bytes: s.heap_live_bytes,
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use rune::time::Instant;

    use crate::shell::perf::snapshot::PerfProcess;

    /// Zero-sized lease placeholder on `wasm32` (no OS memory sampler worker).
    pub struct ProcessLease;

    pub fn subscribe() -> ProcessLease {
        ProcessLease
    }

    pub fn poll_sample(_lease: &ProcessLease, _now: Instant) -> u64 {
        0
    }

    pub fn note_rest(_lease: Option<&ProcessLease>, _now: Instant) {}

    pub fn snapshot() -> PerfProcess {
        PerfProcess::unsupported()
    }

    pub fn clone_history() -> Option<rune_perf_monitor::ProcessHistory> {
        None
    }

    pub fn with_history<R>(
        f: impl FnOnce(Option<&rune_perf_monitor::ProcessHistory>, &'static str) -> R,
    ) -> R {
        f(None, crate::shell::perf::snapshot::ProcessStatus::Unsupported.as_str())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{ProcessLease, clone_history, note_rest, poll_sample, snapshot, subscribe, with_history};
#[cfg(target_arch = "wasm32")]
pub use web::{ProcessLease, clone_history, note_rest, poll_sample, snapshot, subscribe, with_history};

/// Projects an arbitrary `ProcessHistory` with an explicit origin (used by headless scenes).
pub fn project_history(history: &ProcessHistory, origin: Instant, revision: u64) -> PerfProcess {
    let samples: Vec<PerfMemoryPoint> = history
        .samples()
        .map(|s| PerfMemoryPoint {
            at_ms: s.at.saturating_duration_since(origin).as_secs_f64() * 1000.0,
            resident_bytes: s.usage.resident,
            resident_peak_bytes: s.usage.resident_peak,
            private_commit_bytes: s.usage.private_commit,
            anonymous_resident_bytes: s.usage.anonymous_resident,
            footprint_bytes: s.usage.footprint,
            footprint_peak_bytes: s.usage.footprint_peak,
            heap_live_bytes: s.heap_live_bytes,
        })
        .collect();
    let status = if samples.is_empty() { ProcessStatus::Waiting } else { ProcessStatus::Available };
    let last_rest = history.last_rest_reclaim();
    PerfProcess {
        revision,
        status,
        samples,
        rss_bytes_per_second: history.rss_bytes_per_second(),
        last_rest_rss_drop_bytes: last_rest.and_then(|r| i64::try_from(r.delta_bytes).ok()),
        last_rest_reclaim_at_ms: last_rest
            .map(|r| r.at.saturating_duration_since(origin).as_secs_f64() * 1000.0),
    }
}
