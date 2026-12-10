use std::sync::{Arc, Mutex, PoisonError, Weak};

struct WeakSlot<T> {
    hash: u64,
    weak: Weak<T>,
}

struct InternTable<T> {
    slots: Vec<WeakSlot<T>>,
    next_evict: usize,
}

impl<T> InternTable<T> {
    const fn new() -> Self {
        Self { slots: Vec::new(), next_evict: 0 }
    }
}

pub(super) struct WeakInterner<T, const CAP: usize> {
    table: Mutex<InternTable<T>>,
}

impl<T, const CAP: usize> WeakInterner<T, CAP> {
    pub(super) const fn new() -> Self {
        Self { table: Mutex::new(InternTable::new()) }
    }

    pub(super) fn get_or_insert<V>(
        &self,
        hash: u64,
        value: V,
        matches: impl Fn(&T, &V) -> bool,
        make: impl FnOnce(V) -> T,
    ) -> Arc<T> {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let mut first_dead: Option<usize> = None;
        for (i, slot) in table.slots.iter().enumerate() {
            if slot.hash == hash {
                if let Some(arc) = slot.weak.upgrade() {
                    if matches(&arc, &value) {
                        return arc;
                    }
                } else if first_dead.is_none() {
                    first_dead = Some(i);
                }
            } else if first_dead.is_none() && slot.weak.strong_count() == 0 {
                first_dead = Some(i);
            }
        }
        let arc = Arc::new(make(value));
        Self::store_slot(&mut table, first_dead, WeakSlot { hash, weak: Arc::downgrade(&arc) });
        arc
    }

    fn store_slot(table: &mut InternTable<T>, first_dead: Option<usize>, entry: WeakSlot<T>) {
        if let Some(i) = first_dead {
            table.slots[i] = entry;
        } else if table.slots.len() < CAP {
            table.slots.push(entry);
        } else {
            table.slots.retain(|s| s.weak.strong_count() > 0);
            if table.slots.len() < CAP {
                table.slots.push(entry);
            } else if CAP > 0 {
                let idx = table.next_evict % CAP;
                table.slots[idx] = entry;
                table.next_evict = (idx + 1) % CAP;
            }
        }
    }

    /// Collects live candidates sharing `hash` under the lock without running comparisons
    /// (zero heap allocation on the common 0- or 1-candidate case).
    pub(super) fn candidates(&self, hash: u64) -> (Option<Arc<T>>, Vec<Arc<T>>) {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let mut first: Option<Arc<T>> = None;
        let mut extra: Vec<Arc<T>> = Vec::new();
        for slot in &table.slots {
            if slot.hash == hash
                && let Some(arc) = slot.weak.upgrade()
            {
                if first.is_none() {
                    first = Some(arc);
                } else {
                    extra.push(arc);
                }
            }
        }
        (first, extra)
    }

    /// Inserts a pre-built `Arc<T>`, returning an already-interned match when `matches` succeeds
    /// under the lock (caller guarantees `matches` never compresses or decompresses).
    pub(super) fn insert_premade(
        &self,
        hash: u64,
        arc: Arc<T>,
        matches: impl Fn(&T, &T) -> bool,
    ) -> Arc<T> {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let mut first_dead: Option<usize> = None;
        for (i, slot) in table.slots.iter().enumerate() {
            if slot.hash == hash {
                if let Some(existing) = slot.weak.upgrade() {
                    if matches(&existing, &arc) {
                        return existing;
                    }
                } else if first_dead.is_none() {
                    first_dead = Some(i);
                }
            } else if first_dead.is_none() && slot.weak.strong_count() == 0 {
                first_dead = Some(i);
            }
        }
        Self::store_slot(&mut table, first_dead, WeakSlot { hash, weak: Arc::downgrade(&arc) });
        arc
    }

    pub(super) fn prune(&self) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        table.slots.retain(|s| s.weak.strong_count() > 0);
        if table.slots.capacity() > table.slots.len().saturating_mul(2).saturating_add(16) {
            table.slots.shrink_to_fit();
        }
        table.next_evict = if table.slots.is_empty() { 0 } else { table.next_evict % table.slots.len() };
    }

    pub(super) fn table_bytes(&self) -> usize {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        table.slots.capacity().saturating_mul(size_of::<WeakSlot<T>>())
    }
}
