//! Generation-tracked [`Parts`] collection on [`super::Assistant`] steps with lazy per-part
//! generation storage (`0 B` extra heap for unmutated, parsed, restamped, and single-part steps).

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Part, ToolStatus};

static NEXT_PART_GEN: AtomicU64 = AtomicU64::new(1);

fn next_part_gen() -> NonZeroU64 {
    loop {
        if let Some(nz) = NonZeroU64::new(NEXT_PART_GEN.fetch_add(1, Ordering::Relaxed)) {
            return nz;
        }
    }
}

fn next_part_gen_range(count: usize) -> Option<NonZeroU64> {
    if count == 0 {
        return None;
    }
    let n = u64::try_from(count).unwrap_or(1).max(1);
    loop {
        let base = NEXT_PART_GEN.fetch_add(n, Ordering::Relaxed);
        if let Some(nz) = NonZeroU64::new(base)
            && base.checked_add(n - 1).is_some()
        {
            return Some(nz);
        }
    }
}

/// Explicit generation storage state for [`Parts`] (`16 B` inline, `0 B` heap when unmutated).
#[derive(Clone, Debug, Default)]
enum PartGens {
    /// Empty part list (`0 B` heap).
    #[default]
    Empty,
    /// Contiguous monotonic block `[base, base + items.len())` allocated with one atomic add and
    /// zero heap allocation (covers all parsed, merged, restamped, and single-part steps).
    Uniform(NonZeroU64),
    // Boxed so `PartGens` stays 16 B inline and `Parts` stays 40 B (`Assistant <= 160 B`).
    #[allow(clippy::box_collection)]
    PerPart(Box<Vec<u64>>),
}

/// Generation-tracked sequence of [`Part`]s on an [`super::Assistant`] step (`40 B` on 64-bit targets).
///
/// Dereferences to `&[Part]` for zero-overhead slice reads while keeping `items` and `gens`
/// private so every mutation automatically bumps that slot's `NonZeroU64` generation.
#[derive(Clone, Debug, Default)]
pub struct Parts {
    items: Vec<Part>,
    gens: PartGens,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<PartGens>() == 16);
    assert!(size_of::<Parts>() == 40);
};

impl Parts {
    pub fn from_vec(mut items: Vec<Part>) -> Self {
        items.shrink_to_fit();
        let gens = match next_part_gen_range(items.len()) {
            Some(base) => PartGens::Uniform(base),
            None => PartGens::Empty,
        };
        Self { items, gens }
    }

    pub(super) fn gens_len(&self) -> usize {
        match &self.gens {
            PartGens::Empty => 0,
            PartGens::Uniform(_) => self.items.len(),
            PartGens::PerPart(gens) => gens.len(),
        }
    }

    #[inline]
    pub(super) fn write_gens(&self, mut f: impl FnMut(u64)) {
        self.write_gens_in(&mut f);
    }

    #[inline(never)]
    fn write_gens_in(&self, f: &mut dyn FnMut(u64)) {
        match &self.gens {
            PartGens::Empty => {}
            PartGens::Uniform(base) => {
                let start = base.get();
                for i in 0..self.items.len() {
                    f(start.wrapping_add(i as u64));
                }
            }
            PartGens::PerPart(gens) => {
                for &g in gens.iter() {
                    f(g);
                }
            }
        }
    }

    pub(super) fn from_raw(mut items: Vec<Part>, mut gens: Vec<u64>) -> Self {
        items.shrink_to_fit();
        let packed = Self::pack_gens(items.len(), &mut gens);
        Self {
            items,
            gens: packed,
        }
    }

    fn uniform_base(items_len: usize, gens: &[u64]) -> Option<NonZeroU64> {
        if items_len == 0 || gens.len() != items_len {
            return None;
        }
        let first = *gens.first()?;
        let base = NonZeroU64::new(first)?;
        gens.iter()
            .enumerate()
            .all(|(i, &g)| first.checked_add(i as u64) == Some(g))
            .then_some(base)
    }

    fn pack_gens(items_len: usize, gens: &mut Vec<u64>) -> PartGens {
        if items_len == 0 && gens.is_empty() {
            return PartGens::Empty;
        }
        if let Some(base) = Self::uniform_base(items_len, gens) {
            return PartGens::Uniform(base);
        }
        gens.shrink_to_fit();
        PartGens::PerPart(Box::new(std::mem::take(gens)))
    }

    fn ensure_per_part(items_len: usize, gens: &mut PartGens) -> &mut Vec<u64> {
        let spilled = match &*gens {
            PartGens::Empty => Some(PartGens::PerPart(Box::new(vec![0; items_len]))),
            PartGens::Uniform(base) => {
                let start = base.get();
                let mut v = Vec::with_capacity(items_len);
                for i in 0..items_len {
                    v.push(start.wrapping_add(i as u64));
                }
                Some(PartGens::PerPart(Box::new(v)))
            }
            PartGens::PerPart(_) => None,
        };
        if let Some(next) = spilled {
            *gens = next;
        }
        match gens {
            PartGens::PerPart(v) => v,
            PartGens::Empty | PartGens::Uniform(_) => unreachable!(),
        }
    }

    fn bump_slot_in(items_len: usize, gens: &mut PartGens, index: usize) {
        if items_len == 1 && index == 0 && !matches!(*gens, PartGens::PerPart(_)) {
            *gens = PartGens::Uniform(next_part_gen());
            return;
        }
        let table = Self::ensure_per_part(items_len, gens);
        if let Some(g) = table.get_mut(index) {
            *g = next_part_gen().get();
        }
    }

    fn bump_slot(&mut self, index: usize) {
        Self::bump_slot_in(self.items.len(), &mut self.gens, index);
    }

    fn try_collapse_gens(&mut self) {
        let items_len = self.items.len();
        let replacement = match &self.gens {
            PartGens::Empty => None,
            PartGens::Uniform(_) => (items_len == 0).then_some(PartGens::Empty),
            PartGens::PerPart(gens) => {
                if items_len == 0 && gens.is_empty() {
                    Some(PartGens::Empty)
                } else {
                    Self::uniform_base(items_len, gens).map(PartGens::Uniform)
                }
            }
        };
        if let Some(next) = replacement {
            self.gens = next;
        }
    }

    /// Owned heap bytes held by the `items` buffer and (when spilled) the `gens` table.
    pub fn heap_bytes(&self) -> usize {
        let items = self.items.capacity().saturating_mul(size_of::<Part>());
        let gens = match &self.gens {
            PartGens::Empty | PartGens::Uniform(_) => 0,
            PartGens::PerPart(v) => {
                size_of::<Vec<u64>>().saturating_add(v.capacity().saturating_mul(size_of::<u64>()))
            }
        };
        items.saturating_add(gens)
    }

    pub fn gen_of(&self, index: usize) -> Option<NonZeroU64> {
        if index >= self.items.len() {
            return None;
        }
        match &self.gens {
            PartGens::Empty => None,
            PartGens::Uniform(base) => base
                .get()
                .checked_add(index as u64)
                .and_then(NonZeroU64::new),
            PartGens::PerPart(gens) => {
                if gens.len() != self.items.len() {
                    return None;
                }
                NonZeroU64::new(*gens.get(index)?)
            }
        }
    }

    pub fn restamp(&mut self) {
        self.gens = match next_part_gen_range(self.items.len()) {
            Some(base) => PartGens::Uniform(base),
            None => PartGens::Empty,
        };
    }

    pub fn push(&mut self, part: Part) {
        let next = next_part_gen();
        let old_len = self.items.len();
        self.items.push(part);
        if let PartGens::PerPart(gens) = &mut self.gens {
            gens.push(next.get());
            return;
        }
        let next_gens = match &self.gens {
            PartGens::Empty if old_len == 0 => Some(PartGens::Uniform(next)),
            PartGens::Empty => {
                let mut v = Vec::with_capacity(old_len + 1);
                v.resize(old_len, 0);
                v.push(next.get());
                Some(PartGens::PerPart(Box::new(v)))
            }
            PartGens::Uniform(base) => {
                if base.get().checked_add(old_len as u64) != Some(next.get()) {
                    let start = base.get();
                    let mut v = Vec::with_capacity(old_len + 1);
                    for i in 0..old_len {
                        v.push(start.wrapping_add(i as u64));
                    }
                    v.push(next.get());
                    Some(PartGens::PerPart(Box::new(v)))
                } else {
                    None
                }
            }
            PartGens::PerPart(_) => unreachable!(),
        };
        if let Some(updated) = next_gens {
            self.gens = updated;
        }
    }

    pub fn set(&mut self, index: usize, part: Part) {
        self.items[index] = part;
        self.bump_slot(index);
    }

    /// A normal text.ended echoes the live bytes. Trimming capacity is not
    /// an edit: preserve the generation even if execution ends in this batch.
    pub(super) fn finish_text(&mut self, index: usize, full: Option<&str>) -> bool {
        let Part::Text { text } = &mut self.items[index] else { return false };
        if let Some(f) = full.filter(|f| text.with_str(|old| old != *f)) {
            text.replace_live(f.to_owned());
            self.bump_slot(index);
            return true;
        }
        text.shrink_live_slack();
        false
    }

    pub fn update<R>(&mut self, index: usize, f: impl FnOnce(&mut Part) -> R) -> Option<R> {
        let out = f(self.items.get_mut(index)?);
        self.bump_slot(index);
        Some(out)
    }

    pub fn update_first<R>(&mut self, f: impl FnOnce(&mut Part) -> R) -> Option<R> {
        self.update(0, f)
    }

    pub fn update_last<R>(&mut self, f: impl FnOnce(&mut Part) -> R) -> Option<R> {
        self.update(self.items.len().checked_sub(1)?, f)
    }

    /// Visits each part mutably; bumps `part_gen` for every slot where `f` returns `true`.
    #[inline]
    pub fn update_each(&mut self, mut f: impl FnMut(usize, &mut Part) -> bool) -> bool {
        self.update_each_in(&mut f)
    }

    #[inline(never)]
    fn update_each_in(&mut self, f: &mut dyn FnMut(usize, &mut Part) -> bool) -> bool {
        let mut any = false;
        let items_len = self.items.len();
        for (i, item) in self.items.iter_mut().enumerate() {
            if f(i, item) {
                Self::bump_slot_in(items_len, &mut self.gens, i);
                any = true;
            }
        }
        any
    }

    #[inline]
    pub fn retain(&mut self, mut f: impl FnMut(&Part) -> bool) {
        self.retain_in(&mut f);
    }

    #[inline(never)]
    fn retain_in(&mut self, f: &mut dyn FnMut(&Part) -> bool) {
        if self.items.is_empty() {
            self.gens = PartGens::Empty;
            return;
        }
        if let PartGens::Uniform(base) = &self.gens {
            let start = base.get();
            // Clear to `Empty` before running `f` so a panic mid-`retain` leaves `gen_of`
            // returning `None` rather than stale generations for shifted slots.
            self.gens = PartGens::Empty;
            let mut read = 0usize;
            // Track a contiguous kept range `[span_start, span_start + span_len)` with zero heap
            // allocation; spill into `spilled` only if a dropped item splits kept items.
            let mut span: Option<(usize, usize)> = None;
            let mut spilled: Option<Vec<u64>> = None;
            self.items.retain(|part| {
                let keep = f(part);
                if keep {
                    if let Some(v) = &mut spilled {
                        v.push(start.wrapping_add(read as u64));
                    } else if let Some((s, len)) = span {
                        if read == s + len {
                            span = Some((s, len + 1));
                        } else {
                            let mut v = Vec::with_capacity(len + 1);
                            for idx in s..s + len {
                                v.push(start.wrapping_add(idx as u64));
                            }
                            v.push(start.wrapping_add(read as u64));
                            spilled = Some(v);
                        }
                    } else {
                        span = Some((read, 1));
                    }
                }
                read += 1;
                keep
            });
            self.gens = if self.items.is_empty() {
                PartGens::Empty
            } else if let Some(mut v) = spilled {
                v.shrink_to_fit();
                PartGens::PerPart(Box::new(v))
            } else if let Some((s, _)) = span
                && let Some(new_base) = start.checked_add(s as u64).and_then(NonZeroU64::new)
            {
                PartGens::Uniform(new_base)
            } else {
                PartGens::Empty
            };
            return;
        }
        // Take ownership before running `f` so a panic mid-`retain` leaves `self.gens` empty.
        let mut taken = std::mem::take(&mut self.gens);
        let gens = Self::ensure_per_part(self.items.len(), &mut taken);
        let (mut read, mut write) = (0usize, 0usize);
        self.items.retain(|part| {
            let keep = f(part);
            if keep {
                if write != read && write < gens.len() && read < gens.len() {
                    gens[write] = gens[read];
                }
                write += 1;
            }
            read += 1;
            keep
        });
        gens.truncate(write);
        self.gens = taken;
        self.try_collapse_gens();
    }

    /// Trims excess doubling capacity on a settled step's part vectors, settles text and reasoning
    /// parts into precomputed/compressed `ColdStr` storage, and compresses settled
    /// `Completed | Error` tool payloads, without bumping `part_gen` (logical contents are
    /// unchanged).
    pub(super) fn shrink_settled(&mut self) {
        for part in &mut self.items {
            match part {
                Part::Text { text } => {
                    text.settle();
                }
                Part::Reasoning { text, .. } => {
                    text.settle();
                }
                Part::Tool(tool)
                    if matches!(tool.status, ToolStatus::Completed | ToolStatus::Error) =>
                {
                    tool.payload.compress_settled();
                }
                Part::Tool(_) => {}
            }
        }
        if self.items.capacity() > self.items.len() {
            self.items.shrink_to_fit();
        }
        self.try_collapse_gens();
        if let PartGens::PerPart(gens) = &mut self.gens
            && gens.capacity() > gens.len()
        {
            gens.shrink_to_fit();
        }
    }
}

impl std::ops::Deref for Parts {
    type Target = [Part];
    fn deref(&self) -> &[Part] {
        &self.items
    }
}

impl From<Vec<Part>> for Parts {
    fn from(items: Vec<Part>) -> Self {
        Self::from_vec(items)
    }
}

impl<const N: usize> From<[Part; N]> for Parts {
    fn from(items: [Part; N]) -> Self {
        Self::from_vec(Vec::from(items))
    }
}

impl FromIterator<Part> for Parts {
    fn from_iter<I: IntoIterator<Item = Part>>(iter: I) -> Self {
        Self::from_vec(iter.into_iter().collect())
    }
}

impl<'a> IntoIterator for &'a Parts {
    type Item = &'a Part;
    type IntoIter = std::slice::Iter<'a, Part>;
    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

impl IntoIterator for Parts {
    type Item = Part;
    type IntoIter = std::vec::IntoIter<Part>;
    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}
