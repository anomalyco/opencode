use std::sync::{Arc, Weak};

use super::{Inbox, next_inbox_revision};

#[derive(Clone, Debug)]
pub(super) enum PendingRead {
    Window { owner: u64, since: u64 },
    Background { read: Weak<()>, since: u64 },
}

impl PendingRead {
    fn live(&self) -> bool {
        match self {
            Self::Window { .. } => true,
            Self::Background { read, .. } => read.strong_count() != 0,
        }
    }

    fn owned_by(&self, token: u64) -> bool {
        matches!(self, Self::Window { owner, .. } if *owner == token)
    }
}

/// Keeps the inbox and its removals live across a background job and its UI reply.
/// The inbox holds only a weak reference: cancelling either half releases the read.
pub struct InboxRead(Arc<()>);

impl InboxRead {
    /// Stamp each GET at dispatch, after any preceding writes or other receipt checks.
    pub fn stamp(&self) -> u64 { next_inbox_revision() }
}

impl Inbox {
    pub(super) fn min_pending_since(&self) -> Option<u64> {
        self.pending_reads.iter().filter(|r| r.live()).map(|r| match r {
            PendingRead::Window { since, .. } | PendingRead::Background { since, .. } => *since,
        }).min()
    }

    pub fn has_abandoned_reads(&self) -> bool {
        self.pending_reads.iter().any(|read| !read.live())
    }

    pub fn has_pending_list_read(&self) -> bool {
        self.pending_reads.iter().any(PendingRead::live)
    }

    pub fn has_pending_list_read_for(&self, owner: u64) -> bool {
        self.pending_reads.iter().any(|read| read.owned_by(owner))
    }

    /// Order overlapping reads even if no mutation separates their starts.
    pub fn list_since(&self) -> u64 { next_inbox_revision() }

    pub fn begin_list_read(&mut self, owner: u64) -> u64 {
        let since = self.list_since();
        self.pending_reads.push(PendingRead::Window { owner, since });
        since
    }

    pub fn accepts_list_read(&self, owner: u64, since: u64) -> bool {
        self.accepts_listing(since) && self.pending_reads.iter().any(|read| {
            matches!(read, PendingRead::Window { owner: o, since: s } if (*o, *s) == (owner, since))
        })
    }

    /// Release after applying the reply, so even the last reader sees every tombstone.
    pub fn end_list_read(&mut self, owner: u64, since: u64) {
        self.pending_reads.retain(|read| {
            !matches!(read, PendingRead::Window { owner: o, since: s } if (*o, *s) == (owner, since))
        });
        self.trim_reads();
    }

    pub fn begin_background_read(&mut self) -> InboxRead {
        self.trim_reads();
        let read = InboxRead(Arc::new(()));
        // Registration is a lower bound for every GET stamped by this job.
        self.pending_reads.push(PendingRead::Background {
            read: Arc::downgrade(&read.0),
            since: self.list_since(),
        });
        read
    }

    /// Reset or recreation invalidates even jobs that hadn't reached their GET yet.
    pub fn owns_background_read(&self, read: &InboxRead) -> bool {
        self.pending_reads.iter().any(|pending| {
            matches!(pending, PendingRead::Background { read: weak, .. } if weak.as_ptr() == Arc::as_ptr(&read.0))
        })
    }

    pub fn end_background_read(&mut self, read: InboxRead) {
        drop(read);
        self.trim_reads();
    }

    /// Reap abandoned jobs and release removals no live reader can still observe.
    pub fn trim_reads(&mut self) {
        self.pending_reads.retain(PendingRead::live);
        if self.pending_reads.is_empty() {
            self.pending_reads = Vec::new();
        }
        self.trim_tombstones();
    }

    /// Releases all in-flight list reads owned by a window leaving its server peer.
    pub fn release_list_reads(&mut self, owner: u64) -> bool {
        let owned = self.has_pending_list_read_for(owner);
        self.pending_reads.retain(|read| !read.owned_by(owner));
        self.trim_reads();
        owned
    }

    pub fn clear_list_reads(&mut self) -> bool {
        if self.pending_reads.is_empty() { return false; }
        self.pending_reads = Vec::new();
        self.reads_floor_rev = self.bump_revision();
        self.last_list_since = self.reads_floor_rev;
        self.trim_tombstones();
        true
    }

    pub fn absorb_pending_list_reads(&mut self, from: &Self) {
        self.pending_reads.extend(from.pending_reads.iter().filter(|r| r.live()).cloned());
    }
}
