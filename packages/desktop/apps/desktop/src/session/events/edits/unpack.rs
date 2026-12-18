//! Cold-chunk unpack bookkeeping and the ledger's heap estimate for `TranscriptEdits`.

use std::collections::HashMap;

use opencode_kit::model::Transcript;
use rune::time::Instant;

#[cfg(feature = "perf-monitor")]
use super::MapEditSpan;
use super::TranscriptEdits;
#[cfg(feature = "perf-monitor")]
use super::ring::SessionEditLog;

impl TranscriptEdits {
    /// Approximate heap bytes owned by the edit ledger and incremental child-summary cache.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let sessions_bytes = self.sessions.capacity()
            .saturating_mul(size_of::<String>() + size_of::<SessionEditLog>() + 1)
            .saturating_add(self.sessions.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())));
        let ring_bytes = self.map_ring.capacity()
            .saturating_mul(size_of::<MapEditSpan>())
            .saturating_add(self.map_ring.iter().fold(0usize, |a, s| a.saturating_add(s.session.capacity())));
        let cache_bytes = self.stamp_cache.try_borrow().map_or(0, |c| c.estimated_bytes());
        let unpack_bytes = self
            .unpacked_at
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<Instant>() + 1)
            .saturating_add(
                self.unpacked_at.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())),
            );
        sessions_bytes
            .saturating_add(ring_bytes)
            .saturating_add(cache_bytes)
            .saturating_add(unpack_bytes)
    }

    pub(super) fn note_unpacked(&mut self, id: &str) {
        self.unpack_seq = self.unpack_seq.wrapping_add(1);
        self.unpacked_at.insert(id.to_owned(), Instant::now());
    }

    /// Monotonic counter advanced whenever any accounted write unpacks cold transcript chunks.
    pub(crate) fn unpack_seq(&self) -> u64 {
        self.unpack_seq
    }


    /// Recent unpack timestamp for `id` while still within `UNPACK_GRACE`.
    pub(crate) fn unpacked_at(&self, id: &str) -> Option<Instant> {
        self.unpacked_at.get(id).copied()
    }

    /// Prunes unpack timestamps that are older than `max_age` or absent from `transcripts`,
    /// returning the remaining active `(session_id, unpacked_at)` entries without removing them so
    /// sibling windows sharing `ServerData` all observe the full post-unpack grace window.
    pub(crate) fn sync_unpacked(
        &mut self,
        transcripts: &HashMap<String, Transcript>,
        now: Instant,
        max_age: std::time::Duration,
    ) -> Vec<(String, Instant)> {
        if self.unpacked_at.is_empty() {
            return Vec::new();
        }
        let mut active = Vec::new();
        self.unpacked_at.retain(|id, &mut at| {
            let keep = transcripts.contains_key(id) && now.saturating_duration_since(at) < max_age;
            if keep {
                active.push((id.clone(), at));
            }
            keep
        });
        if self.unpacked_at.capacity() > self.unpacked_at.len().saturating_mul(4).saturating_add(16) {
            self.unpacked_at.shrink_to(self.unpacked_at.len().saturating_add(4));
        }
        active
    }

    /// Drops expired or absent unpack timestamps when a server has zero resident transcripts.
    pub(crate) fn prune_unpacked(
        &mut self,
        transcripts: &HashMap<String, Transcript>,
        now: Instant,
        max_age: std::time::Duration,
    ) {
        if self.unpacked_at.is_empty() {
            return;
        }
        self.unpacked_at.retain(|id, &mut at| {
            transcripts.contains_key(id) && now.saturating_duration_since(at) < max_age
        });
        if self.unpacked_at.is_empty() && self.unpacked_at.capacity() > 16 {
            self.unpacked_at.shrink_to_fit();
        }
    }
}
