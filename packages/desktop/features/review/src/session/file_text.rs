//! Explicit per-session state for automatic full-file text fetching.

use super::SessionReview;

/// Explicit per-session failure and deferral state for automatic full-file text fetching.
///
/// Stored directly on [`SessionReview`] so it drops automatically when a session is removed or
/// evicted, stays untouched across idle rest unless the session's diff payloads or attached full
/// texts are evicted, and cannot represent both deferred work and [`Self::BudgetExhausted`].
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum FileTextFailure {
    /// No recorded failures and not queued behind another session's fetch.
    #[default]
    None,
    /// Queued to resume automatic fetching once another session's in-flight fetch drains.
    Deferred,
    /// Per-file failure bitset indexed by `FileDiff` position (uncapped for per-file isolation).
    Files(Vec<u64>),
    /// Per-file failure bitset while also queued behind another session's in-flight fetch.
    FilesDeferred(Vec<u64>),
    /// An attach evicted another file under the full-text budget; stop chaining until reset.
    BudgetExhausted,
}

impl FileTextFailure {
    /// Whether this session is queued to resume fetching once the active fetch slot drains.
    #[inline]
    pub(crate) const fn is_deferred(&self) -> bool {
        matches!(self, Self::Deferred | Self::FilesDeferred(_))
    }

    /// Whether chaining is halted due to full-text budget eviction.
    #[inline]
    pub(crate) const fn is_budget_exhausted(&self) -> bool {
        matches!(self, Self::BudgetExhausted)
    }

    /// Whether `FileDiff` index `i` is blocked from automatic fetching.
    #[inline]
    pub(crate) fn is_blocked(&self, i: usize) -> bool {
        match self {
            Self::None | Self::Deferred => false,
            Self::BudgetExhausted => true,
            Self::Files(b) | Self::FilesDeferred(b) => {
                b.get(i / 64).is_some_and(|w| (w & (1u64 << (i % 64))) != 0)
            }
        }
    }

    /// Resets both failure bits and any deferred-fetch marker.
    #[inline]
    pub(crate) fn clear(&mut self) {
        *self = Self::None;
    }

    /// Clears recorded failures while preserving whether the session is queued to drain.
    #[inline]
    pub(crate) fn clear_failures(&mut self) {
        *self = if self.is_deferred() { Self::Deferred } else { Self::None };
    }

    /// Clears the deferred marker while keeping any recorded per-file failures.
    pub(crate) fn clear_deferred(&mut self) {
        match self {
            Self::Deferred => *self = Self::None,
            Self::FilesDeferred(b) => *self = Self::Files(std::mem::take(b)),
            Self::None | Self::Files(_) | Self::BudgetExhausted => {}
        }
    }

    /// Halts automatic chaining for this diff view after an attach evicted another file.
    #[inline]
    pub(crate) fn mark_budget_exhausted(&mut self) {
        *self = Self::BudgetExhausted;
    }

    /// Removes `FileDiff` index `i` from the failure bitset (e.g. on an explicit fold retry).
    pub(crate) fn clear_file(&mut self, i: usize) {
        let (b, deferred) = match self {
            Self::Files(b) => (b, false),
            Self::FilesDeferred(b) => (b, true),
            Self::None | Self::Deferred | Self::BudgetExhausted => return,
        };
        if let Some(w) = b.get_mut(i / 64) {
            *w &= !(1u64 << (i % 64));
        }
        while b.last() == Some(&0) {
            b.pop();
        }
        if b.is_empty() {
            *self = if deferred { Self::Deferred } else { Self::None };
        }
    }

    /// Heap bytes retained by the per-file failure bitset.
    #[inline]
    pub(crate) fn estimated_bytes(&self) -> usize {
        match self {
            Self::Files(b) | Self::FilesDeferred(b) => {
                b.capacity().saturating_mul(std::mem::size_of::<u64>())
            }
            Self::None | Self::Deferred | Self::BudgetExhausted => 0,
        }
    }

    fn defer(&mut self) {
        match self {
            Self::None => *self = Self::Deferred,
            Self::Files(b) => *self = Self::FilesDeferred(std::mem::take(b)),
            Self::Deferred | Self::FilesDeferred(_) | Self::BudgetExhausted => {}
        }
    }

    fn record_file(&mut self, i: usize) {
        self.clear_deferred();
        if matches!(self, Self::BudgetExhausted) {
            return;
        }
        if matches!(self, Self::None) {
            *self = Self::Files(Vec::new());
        }
        if let Self::Files(b) = self {
            if b.len() <= i / 64 {
                b.resize(i / 64 + 1, 0);
            }
            b[i / 64] |= 1u64 << (i % 64);
        }
    }
}

impl SessionReview {
    /// Clears any single-file filter so every loaded diff renders together, resetting per-view
    /// file-text failure state.
    pub fn show_all(&mut self) {
        if self.diffs.only().is_some() {
            self.diffs.show_only(None);
            self.file_text_failures.clear();
        }
    }

    /// Records every `FileDiff` index matching `path` as failed and clears any deferred marker.
    pub(crate) fn record_failed_file_text(&mut self, path: &str) {
        self.file_text_failures.clear_deferred();
        let mut marked = false;
        for (i, fd) in self.diffs.files().iter().enumerate() {
            if fd.path() == path {
                self.file_text_failures.record_file(i);
                marked = true;
            }
        }
        if !marked && let Some(i) = self.diffs.file_index(path) {
            self.file_text_failures.record_file(i);
        }
    }

    /// Marks this session deferred when it has loaded diffs and is not budget-exhausted.
    pub(crate) fn defer_file_text(&mut self) {
        if !self.diffs.files().is_empty() {
            self.file_text_failures.defer();
        }
    }
}
