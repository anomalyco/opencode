//! Prompt-history byte budgets: per-entry capping, pill accounting, and dedup digests.

use std::num::NonZeroU64;
use std::ops::Range;

use super::Entry;

/// `MAX_HISTORY` (`packages/app/src/composer/history/entry.ts:12`). Official caps only by count
/// (`MAX_RECENT_HISTORY = 100` for attachment entries only), with no byte budget.
pub(super) const MAX: usize = 200;

/// In-memory byte budget for normal composer prompt history (`2 MiB`, raw UTF-8 + pill overhead).
/// Combined with [`MAX_SHELL_BYTES`] (`3 MiB` raw total), typical serialized JSON stays comfortably
/// below `opencode-storage`'s `4 MiB` `MAX_SEED_DOC_BYTES` (note heavy JSON escaping of quotes,
/// backslashes, or control characters can expand serialized output slightly beyond raw byte totals)
/// while keeping 200 normal prompts (~100 KB total) completely untouched.
pub const MAX_NORMAL_BYTES: usize = 2 * 1024 * 1024;

/// In-memory byte budget for shell composer prompt history (`1 MiB`, raw UTF-8 + pill overhead).
pub const MAX_SHELL_BYTES: usize = 1024 * 1024;

/// Maximum byte size retained for any single history entry (`1 MiB`), so the newest prompt is
/// always preserved within both normal and shell list budgets.
pub const MAX_ENTRY_BYTES: usize = 1024 * 1024;

/// Fixed per-pill overhead counted in [`super::Entry::byte_len`] (covers `Range<usize>` / JSON tuple).
const PILL_OVERHEAD_BYTES: usize = 16;

pub(super) fn max_bytes_for(shell: bool) -> usize {
    if shell { MAX_SHELL_BYTES } else { MAX_NORMAL_BYTES }
}

pub(super) fn pill_bytes(id: &str) -> usize {
    id.len().saturating_add(PILL_OVERHEAD_BYTES)
}

fn floor_char_boundary(s: &str, max: usize) -> usize {
    if max >= s.len() {
        return s.len();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// Deterministic non-zero 64-bit FNV-1a digest of a raw (pre-truncation) [`Entry`](super::Entry). Used only in
/// memory to distinguish oversized entries sharing an identical 1 MiB prefix during dedup and
/// failed-send [`super::PromptHistory::remove`] (never serialized).
pub(super) fn hash_entry(entry: &Entry) -> NonZeroU64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut h = OFFSET;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(PRIME);
        }
    };
    feed(&(entry.text.len() as u64).to_le_bytes());
    feed(entry.text.as_bytes());
    feed(&(entry.pills.len() as u64).to_le_bytes());
    for (range, id) in &entry.pills {
        feed(&(range.start as u64).to_le_bytes());
        feed(&(range.end as u64).to_le_bytes());
        feed(&(id.len() as u64).to_le_bytes());
        feed(id.as_bytes());
    }
    NonZeroU64::new(h).unwrap_or(NonZeroU64::MIN)
}

/// Tracks pill byte budget while capping an oversized entry on a UTF-8 char boundary.
#[derive(Default)]
struct PillBudget {
    used: usize,
    max_end: usize,
}

impl PillBudget {
    fn take(&mut self, text: &str, r: &Range<usize>, id: &str) -> bool {
        let next_pill = self.used.saturating_add(pill_bytes(id));
        let next_end = self.max_end.max(r.end);
        let fits = next_pill <= MAX_ENTRY_BYTES
            && r.end <= text.len()
            && next_end <= floor_char_boundary(text, MAX_ENTRY_BYTES - next_pill);
        if fits {
            self.used = next_pill;
            self.max_end = next_end;
        }
        fits
    }

    fn cut(&self, text: &str) -> usize {
        floor_char_boundary(text, MAX_ENTRY_BYTES - self.used)
    }
}

pub(super) fn cap_entry_tracked(mut entry: Entry) -> (Entry, bool) {
    if entry.byte_len() <= MAX_ENTRY_BYTES {
        return (entry, false);
    }
    let before_pills = entry.pills.len();
    let mut budget = PillBudget::default();
    let text_ref = &entry.text;
    entry.pills.retain(|(r, id)| budget.take(text_ref, r, id));
    let mut trimmed = entry.pills.len() != before_pills;
    if trimmed {
        entry.pills.shrink_to_fit();
    }
    let cut = budget.cut(&entry.text);
    if cut < entry.text.len() {
        entry.text.truncate(cut);
        entry.text.shrink_to_fit();
        trimmed = true;
    }
    (entry, trimmed)
}

/// Compares a stored (already capped) history entry + optional full pre-truncation hash against a
/// raw composer entry without cloning oversized text during failed-send [`super::PromptHistory::remove`].
pub(super) fn entry_matches(stored: &Entry, stored_hash: Option<NonZeroU64>, raw: &Entry, raw_hash: Option<NonZeroU64>) -> bool {
    let Some(rh) = raw_hash else {
        return stored_hash.is_none() && stored == raw;
    };
    if stored_hash != Some(rh) {
        return false;
    }
    let mut stored_iter = stored.pills.iter();
    let mut budget = PillBudget::default();
    for pill @ (r, id) in &raw.pills {
        if budget.take(&raw.text, r, id) && stored_iter.next() != Some(pill) {
            return false;
        }
    }
    let cut = budget.cut(&raw.text);
    stored_iter.next().is_none() && stored.text == raw.text[..cut]
}

pub(super) fn try_push_capped(list: &mut Vec<Entry>, used: &mut usize, raw: Entry, max_bytes: usize, trimmed: &mut bool) -> bool {
    let (entry, entry_trimmed) = cap_entry_tracked(raw);
    *trimmed |= entry_trimmed;
    let size = entry.byte_len();
    if !list.is_empty() && used.saturating_add(size) > max_bytes {
        *trimmed = true;
        return false;
    }
    *used = used.saturating_add(size);
    list.push(entry);
    true
}
