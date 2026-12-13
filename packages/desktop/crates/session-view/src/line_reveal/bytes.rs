//! Approximate heap byte accounting for [`Hold`] (`"app.timeline.fx"`).

use rustc_hash::{FxHashMap, FxHashSet};

use super::drip::Drip;
use super::{Hold, PartKey, Poll};

impl Hold {
    /// Approximate heap bytes owned by Adaptive Drip (`drip`, `seen`, `seen_order`, `pending`,
    /// `live_keys_scratch`, and `poll`).
    pub fn estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        if let Ok(drip) = self.drip.try_borrow() {
            total = total.saturating_add(
                drip.capacity().saturating_mul(
                    size_of::<String>() + size_of::<FxHashMap<String, FxHashMap<usize, Drip>>>() + 1,
                ),
            );
            for (sid, msgs) in drip.iter() {
                total = total.saturating_add(sid.capacity()).saturating_add(
                    msgs.capacity()
                        .saturating_mul(size_of::<String>() + size_of::<FxHashMap<usize, Drip>>() + 1),
                );
                for (mid, parts) in msgs {
                    total = total.saturating_add(mid.capacity()).saturating_add(
                        parts
                            .capacity()
                            .saturating_mul(size_of::<usize>() + size_of::<Drip>() + 1),
                    );
                }
            }
        }
        if let Ok(seen) = self.seen.try_borrow() {
            total = total.saturating_add(
                seen.capacity().saturating_mul(
                    size_of::<String>() + size_of::<FxHashMap<String, FxHashSet<usize>>>() + 1,
                ),
            );
            for (sid, msgs) in seen.iter() {
                total = total.saturating_add(sid.capacity()).saturating_add(
                    msgs.capacity()
                        .saturating_mul(size_of::<String>() + size_of::<FxHashSet<usize>>() + 1),
                );
                for (mid, parts) in msgs {
                    total = total
                        .saturating_add(mid.capacity())
                        .saturating_add(parts.capacity().saturating_mul(size_of::<usize>() + 1));
                }
            }
        }
        if let Ok(order) = self.seen_order.try_borrow() {
            total = total.saturating_add(order.capacity().saturating_mul(size_of::<PartKey>()));
            for key in order.iter() {
                total = total
                    .saturating_add(key.session.capacity())
                    .saturating_add(key.message.capacity());
            }
        }
        if let Ok(pending) = self.pending.try_borrow() {
            total = total.saturating_add(pending.capacity().saturating_mul(size_of::<(usize, usize)>()));
        }
        if let Ok(scratch) = self.live_keys_scratch.try_borrow() {
            total = total.saturating_add(scratch.capacity().saturating_mul(size_of::<(usize, usize)>()));
        }
        if let Ok(poll) = self.poll.try_borrow()
            && let Poll::Watching { session, .. } = &*poll
        {
            total = total.saturating_add(session.capacity());
        }
        total
    }
}