//! Toast-scoped undo offer queue paired with the session archive trail ([`Trail`]).
//!
//! One machine for every window's offers: an offer lives exactly as long as its toast (`8 s`,
//! held while the pointer is on it). Non-deferred actions run immediately and Undo runs their
//! inverse; deferred actions (such as server-side deletes that cannot be undone) wait until their
//! toast closes, is replaced in place, or the app quits.

use super::archive_trail::Trail;

/// How long an offer's toast shows.
pub const SECS: f64 = 8.0;

/// Offers in flight at most; older ones' toasts are gone by then anyway.
const MAX: usize = 8;

/// Classifies whether an undo payload is committed only when its toast closes or is replaced.
pub trait Deferrable {
    /// Done only when its toast goes, not when it's offered.
    fn deferred(&self) -> bool;
}

/// One offer: `what` goes back if toast `toast`'s Undo is pressed.
#[derive(Clone, Debug)]
pub struct Offer<T> {
    pub toast: u64,
    pub what: T,
}

/// Pending toast undo offers and the archive ⌘Z / ⇧⌘Z trail.
pub struct Undos<T> {
    offers: Vec<Offer<T>>,
    /// The archives ⌘Z and ⇧⌘Z walk through.
    pub trail: Trail,
}

impl<T> Default for Undos<T> {
    fn default() -> Self {
        Self { offers: Vec::new(), trail: Trail::default() }
    }
}

/// Who made an archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// A person (or the app for them): it starts a new line, so ⇧⌘Z has nothing to redo.
    Person,
    /// ⇧⌘Z, archiving an undone batch again: what's left to redo stays.
    Redo,
}

pub enum Event<T> {
    /// `what` was done and toast `toast` offers it back.
    Offered { toast: u64, what: T },
    /// The toast went (its time ran out, it was dismissed or replaced): what was done stays done.
    ToastClosed(u64),
    /// Its Undo was pressed.
    UndoPressed(u64),
}

pub enum Effect<T> {
    /// Put `what` back.
    Run(T),
    /// Do `what` now: its toast went, was replaced in place, or the app quits while it was waiting.
    Commit(T),
}

impl<T> Undos<T> {
    pub fn step(&mut self, event: Event<T>) -> Option<Effect<T>>
    where
        T: Deferrable,
    {
        match event {
            Event::Offered { toast, what } => {
                // `status_toast::show` updates a matching toast in place without closing it,
                // reusing its id. Replacing a pending deferred offer (e.g. consecutive session
                // deletes) must commit the previous one rather than dropping it while its
                // sessions remain hidden.
                let at = self.offers.iter().position(|o| o.toast == toast);
                let replaced = at.map(|i| self.offers.remove(i).what).filter(Deferrable::deferred);
                self.offers.push(Offer { toast, what });
                // Kept by count only while nothing waits on them: a deferred one goes when its toast does.
                let over = self.offers.len().saturating_sub(MAX);
                let mut dropped = 0;
                self.offers.retain(|o| {
                    let drop = dropped < over && !o.what.deferred();
                    dropped += usize::from(drop);
                    !drop
                });
                replaced.map(Effect::Commit)
            }
            Event::ToastClosed(toast) => {
                let at = self.offers.iter().position(|o| o.toast == toast)?;
                let offer = self.offers.remove(at);
                offer.what.deferred().then_some(Effect::Commit(offer.what))
            }
            Event::UndoPressed(toast) => {
                let at = self.offers.iter().position(|o| o.toast == toast)?;
                Some(Effect::Run(self.offers.remove(at).what))
            }
        }
    }

    /// Whether toast `toast` offers something back.
    pub fn offers(&self, toast: u64) -> bool {
        self.offers.iter().any(|o| o.toast == toast)
    }

    /// The newest archive batch's toast id when its undo offer is still open.
    pub fn open_archive_toast(&self) -> Option<u64> {
        self.trail.newest().map(|(t, _)| t).filter(|t| self.offers(*t))
    }

    /// Iterates pending offers from oldest to newest.
    pub fn iter(&self) -> std::slice::Iter<'_, Offer<T>> {
        self.offers.iter()
    }

    /// Returns true if any pending offer payload matches `predicate`.
    pub fn any_offer(&self, mut predicate: impl FnMut(&T) -> bool) -> bool {
        self.offers.iter().any(|offer| predicate(&offer.what))
    }

    /// Drops pending offers matching `drop_when` and returns their toast ids in order.
    pub fn prune_offers(&mut self, mut drop_when: impl FnMut(&T) -> bool) -> Vec<u64> {
        let mut dismissed = Vec::new();
        self.offers.retain(|offer| {
            if drop_when(&offer.what) {
                dismissed.push(offer.toast);
                false
            } else {
                true
            }
        });
        dismissed
    }

    /// Mutates each pending offer in place, dropping those where `keep` returns `false`, and
    /// returns the dropped offers' toast ids in order.
    pub fn retain_offers_mut(&mut self, mut keep: impl FnMut(&mut T) -> bool) -> Vec<u64> {
        let mut dismissed = Vec::new();
        self.offers.retain_mut(|offer| {
            if keep(&mut offer.what) {
                true
            } else {
                dismissed.push(offer.toast);
                false
            }
        });
        dismissed
    }

    /// Toast ids of all pending deferred offers, oldest first.
    pub fn deferred_toasts(&self) -> Vec<u64>
    where
        T: Deferrable,
    {
        self.offers.iter().filter(|o| o.what.deferred()).map(|o| o.toast).collect()
    }
}
