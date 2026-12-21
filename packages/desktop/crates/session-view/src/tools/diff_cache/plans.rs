//! Per-entry virtualized band plan and interned `gap_prefix` LRU caches for `tools::diff_cache`.

use std::collections::VecDeque;
use std::rc::Rc;

use super::super::diff::DiffEntry;
use super::{CachedWeights, DIFF_PREP_MAX_BYTES, PlanKey, PlanWeights};

/// Per-entry caps for cached virtualized band plans and interned `gap_prefix` strings so sibling
/// cards or split panes sharing a `PreparedDiff` stay hot without unbounded growth.
const DIFF_PLAN_CAP: usize = 2;
const DIFF_GAP_PREFIX_CAP: usize = 4;

struct CachedPlan {
    key: PlanKey,
    weights: CachedWeights,
    expanded: Box<[usize]>,
    entries: Rc<[DiffEntry]>,
}

impl CachedPlan {
    fn heap_bytes(&self) -> usize {
        let (ent, exp) = (self.entries.len(), self.expanded.len());
        ent.saturating_mul(std::mem::size_of::<DiffEntry>())
            .saturating_add(exp.saturating_mul(std::mem::size_of::<usize>()))
            .saturating_add(self.weights.heap_bytes())
    }
}

#[derive(Default)]
pub(super) struct CachedPlans {
    entries: VecDeque<CachedPlan>,
    gap_prefixes: VecDeque<Rc<str>>,
}

#[inline]
fn promote_mru<T>(items: &mut VecDeque<T>, pos: usize) {
    let len = items.len();
    if pos + 1 < len
        && let Some(item) = items.remove(pos)
    {
        items.push_back(item);
    }
}

impl CachedPlans {
    pub(super) fn retained_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
            .saturating_add(
                self.entries
                    .capacity()
                    .saturating_mul(std::mem::size_of::<CachedPlan>()),
            )
            .saturating_add(
                self.gap_prefixes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Rc<str>>()),
            );
        for plan in &self.entries {
            total = total.saturating_add(plan.heap_bytes());
        }
        for prefix in &self.gap_prefixes {
            total = total.saturating_add(prefix.len());
        }
        total
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.gap_prefixes.is_empty()
    }

    pub(super) fn lookup(
        &mut self,
        key: &PlanKey,
        weights: PlanWeights<'_>,
        open_count: usize,
        is_open: &dyn Fn(usize) -> bool,
        gap_prefix: &str,
    ) -> (Option<Rc<[DiffEntry]>>, Option<Rc<str>>) {
        let entries = self
            .entries
            .iter()
            .rposition(|p| {
                p.key == *key
                    && p.expanded.len() == open_count
                    && p.weights.matches(weights)
                    && p.expanded.iter().all(|&gi| is_open(gi))
            })
            .and_then(|pos| {
                promote_mru(&mut self.entries, pos);
                self.entries.back().map(|p| Rc::clone(&p.entries))
            });
        let prefix = self
            .gap_prefixes
            .iter()
            .rposition(|p| p.as_ref() == gap_prefix)
            .and_then(|pos| {
                promote_mru(&mut self.gap_prefixes, pos);
                self.gap_prefixes.back().map(Rc::clone)
            });
        (entries, prefix)
    }

    pub(super) fn store_prefix(&mut self, prefix: Rc<str>, base: usize) {
        if let Some(pos) = self
            .gap_prefixes
            .iter()
            .rposition(|p| p.as_ref() == prefix.as_ref())
        {
            promote_mru(&mut self.gap_prefixes, pos);
        } else if base
            .saturating_add(self.retained_bytes())
            .saturating_add(prefix.len())
            <= DIFF_PREP_MAX_BYTES
        {
            while self.gap_prefixes.len() >= DIFF_GAP_PREFIX_CAP {
                self.gap_prefixes.pop_front();
            }
            if self.gap_prefixes.len() == self.gap_prefixes.capacity() {
                self.gap_prefixes.reserve_exact(1);
            }
            self.gap_prefixes.push_back(prefix);
            if base.saturating_add(self.retained_bytes()) > DIFF_PREP_MAX_BYTES {
                self.gap_prefixes.pop_back();
                if self.gap_prefixes.is_empty() {
                    self.gap_prefixes.shrink_to_fit();
                }
            }
        }
    }

    pub(super) fn store_plan(
        &mut self,
        key: PlanKey,
        weights: PlanWeights<'_>,
        expanded: Box<[usize]>,
        entries: Rc<[DiffEntry]>,
        base: usize,
    ) {
        let plan_bytes = entries
            .len()
            .saturating_mul(std::mem::size_of::<DiffEntry>())
            .saturating_add(expanded.len().saturating_mul(std::mem::size_of::<usize>()))
            .saturating_add(weights.heap_bytes());
        let entries_heap = self
            .entries
            .iter()
            .fold(0usize, |acc, p| acc.saturating_add(p.heap_bytes()));
        let fits_alone = base
            .saturating_add(self.retained_bytes().saturating_sub(entries_heap))
            .saturating_add(plan_bytes)
            <= DIFF_PREP_MAX_BYTES;
        if fits_alone {
            self.entries
                .retain(|p| p.key != key || p.expanded != expanded || !p.weights.matches(weights));
            while self.entries.len() >= DIFF_PLAN_CAP
                || (!self.entries.is_empty()
                    && base
                        .saturating_add(self.retained_bytes())
                        .saturating_add(plan_bytes)
                        > DIFF_PREP_MAX_BYTES)
            {
                self.entries.pop_front();
            }
            if self.entries.len() == self.entries.capacity() {
                self.entries.reserve_exact(1);
            }
            self.entries.push_back(CachedPlan {
                key,
                weights: CachedWeights::from_borrowed(weights),
                expanded,
                entries,
            });
            if base.saturating_add(self.retained_bytes()) > DIFF_PREP_MAX_BYTES {
                self.entries.pop_back();
                if self.entries.is_empty() {
                    self.entries.shrink_to_fit();
                }
            }
        }
    }
}
