//! Weak read-only handle to a window's `Pages` prefetch cache so another window's `App::rest`
//! preserves process-global user-message metadata for pages prefetched in this window.

use std::sync::{Arc, Weak};

use super::{QueueState, SharedQueue, State, ready};

pub(crate) struct CacheRef(Weak<SharedQueue>);

impl CacheRef {
    pub(crate) fn visit_user_message_ids(&self, visit: &mut impl FnMut(&str)) {
        let Some(shared) = self.0.upgrade() else { return };
        let guard = shared.lock();
        let QueueState::Running(q) = &*guard else { return };
        ready::visit_user_message_ids(&q.ready, visit);
        for ids in q.bridge_users.values() {
            for id in ids {
                visit(id);
            }
        }
    }

    pub(crate) fn has_in_flight_work(&self) -> bool {
        self.0.upgrade().is_some_and(|shared| shared.has_in_flight_pages())
    }
}

impl State {
    pub(crate) fn cache_ref(&self) -> Option<CacheRef> {
        self.pool.as_ref().map(|p| CacheRef(Arc::downgrade(&p.shared)))
    }

    pub(crate) fn same_pool(&self, r: &CacheRef) -> bool {
        self.pool.as_ref().is_some_and(|p| r.0.as_ptr() == Arc::as_ptr(&p.shared))
    }
}
