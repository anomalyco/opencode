//! Bounded per-viewport `onScroll` deduplication/coalescing and `virtualList` `scrollToIndex` tracking.

use std::rc::Rc;

use rune::ScrollPos;
use rustc_hash::FxHashMap;

use crate::ui::Callback;

pub(crate) const TRACK_CAP: usize = 1024;
const SCROLL_TO_CAP: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollSnapshot {
    pub(crate) offset: [f32; 2],
    pub(crate) max: [f32; 2],
}

impl From<ScrollPos> for ScrollSnapshot {
    fn from(pos: ScrollPos) -> Self {
        ScrollSnapshot { offset: pos.offset, max: pos.max }
    }
}

pub(crate) struct PendingScroll {
    pub(crate) cb: Rc<Callback>,
    pub(crate) key: Option<Rc<str>>,
    pub(crate) pos: ScrollPos,
    pub(crate) snap: ScrollSnapshot,
}

/// A pending `virtualList` `scrollToIndex` instruction applied on the next `Script::poll`.
pub(crate) struct PendingScrollTo {
    pub(crate) list_key: String,
    pub(crate) row_key: String,
    pub(crate) inline: bool,
}

#[derive(Default)]
pub(crate) struct ScrollState {
    last: FxHashMap<Box<str>, (ScrollSnapshot, u64)>,
    pending: FxHashMap<Box<str>, PendingScroll>,
    order: Vec<Box<str>>,
    seq: u64,
    last_scroll_to: FxHashMap<String, usize>,
    pending_scroll_to: Vec<PendingScrollTo>,
}

impl ScrollState {
    pub(crate) fn clear(&mut self) {
        self.last.clear();
        self.pending.clear();
        self.order.clear();
        self.seq = 0;
        self.last_scroll_to.clear();
        self.pending_scroll_to.clear();
    }

    pub(crate) fn queue(
        &mut self,
        path: &str,
        cb: &Rc<Callback>,
        key: Option<&Rc<str>>,
        pos: ScrollPos,
    ) -> bool {
        let snap = ScrollSnapshot::from(pos);
        if let Some((last_snap, seq)) = self.last.get_mut(path)
            && *last_snap == snap
        {
            self.seq = self.seq.wrapping_add(1);
            *seq = self.seq;
            if self.pending.remove(path).is_some() {
                self.order.retain(|p| p.as_ref() != path);
            }
            return false;
        }
        if let Some(entry) = self.pending.get_mut(path) {
            let unchanged = entry.snap == snap;
            entry.cb = cb.clone();
            entry.key = key.cloned();
            entry.pos = pos;
            entry.snap = snap;
            return !unchanged;
        }
        if self.pending.len() >= TRACK_CAP
            && let Some(oldest) = self.order.first().cloned()
        {
            self.order.remove(0);
            self.pending.remove(&oldest);
        }
        let owned: Box<str> = path.into();
        self.order.push(owned.clone());
        self.pending.insert(
            owned,
            PendingScroll { cb: cb.clone(), key: key.cloned(), pos, snap },
        );
        true
    }

    pub(crate) fn take_pending(&mut self) -> Vec<(Box<str>, PendingScroll)> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let order = std::mem::take(&mut self.order);
        let mut pending = std::mem::take(&mut self.pending);
        order
            .into_iter()
            .filter_map(|path| pending.remove(&path).map(|item| (path, item)))
            .collect()
    }

    pub(crate) fn record_last(&mut self, path: Box<str>, snap: ScrollSnapshot) {
        self.seq = self.seq.wrapping_add(1);
        if let Some(entry) = self.last.get_mut(&path) {
            *entry = (snap, self.seq);
            return;
        }
        if self.last.len() >= TRACK_CAP
            && let Some(oldest) = self
                .last
                .iter()
                .min_by_key(|(_, (_, s))| *s)
                .map(|(k, _)| k.clone())
        {
            self.last.remove(&oldest);
        }
        self.last.insert(path, (snap, self.seq));
    }

    pub(crate) fn should_scroll_to(&self, list_key: &str, idx: usize) -> bool {
        self.last_scroll_to.get(list_key).copied() != Some(idx)
    }

    pub(crate) fn queue_scroll_to(
        &mut self,
        list_key: String,
        row_key: String,
        idx: usize,
        inline: bool,
    ) {
        if self.last_scroll_to.len() >= SCROLL_TO_CAP
            && !self.last_scroll_to.contains_key(&list_key)
            && let Some(first) = self.last_scroll_to.keys().next().cloned()
        {
            self.last_scroll_to.remove(&first);
        }
        self.last_scroll_to.insert(list_key.clone(), idx);
        self.pending_scroll_to.retain(|p| p.list_key != list_key);
        self.pending_scroll_to
            .push(PendingScrollTo { list_key, row_key, inline });
    }

    pub(crate) fn clear_scroll_to(&mut self, list_key: &str) {
        self.last_scroll_to.remove(list_key);
    }

    pub(crate) fn take_scroll_to(&mut self) -> Vec<PendingScrollTo> {
        std::mem::take(&mut self.pending_scroll_to)
    }
}
