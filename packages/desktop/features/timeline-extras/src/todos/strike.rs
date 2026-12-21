//! Per-line strike span computation (`O(L log W)` binary search over word boundaries) and a tiny
//! bounded UI-thread cache shared across active todo completion animations.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};

use super::ROW;

const CACHE_CAP: usize = 8;
const CACHE_MAX_BYTES: usize = 4096;

struct Entry {
    host_addr: usize,
    content_hash: u64,
    wrap_bits: u32,
    stamp: (u64, u64),
    ranges: Box<[(usize, usize)]>,
}

thread_local! {
    static STRIKES: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    static HAS_ENTRIES: Cell<bool> = const { Cell::new(false) };
    static REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn entry_payload_bytes(ranges: &[(usize, usize)]) -> usize {
    ranges.len().saturating_mul(std::mem::size_of::<(usize, usize)>())
}

fn set_has_entries(has: bool) {
    HAS_ENTRIES.try_with(|flag| flag.set(has)).ok();
}

fn shrink_if_empty(entries: &mut Vec<Entry>) {
    if entries.is_empty() && entries.capacity() > 0 {
        entries.shrink_to_fit();
    }
}

fn ensure_rest_hook() {
    REST_REGISTERED
        .try_with(|done| {
            if !done.replace(true) {
                rune::register_thread_rest_hook(clear_all);
            }
        })
        .ok();
}

/// Drops all cached strike ranges and releases backing `Vec` capacity (thread rest hook).
fn clear_all() {
    if !HAS_ENTRIES.try_with(Cell::get).unwrap_or(false) {
        return;
    }
    STRIKES
        .try_with(|cell| {
            if let Ok(mut entries) = cell.try_borrow_mut() {
                entries.clear();
                shrink_if_empty(&mut entries);
                set_has_entries(!entries.is_empty() || entries.capacity() > 0);
            }
        })
        .ok();
}

/// Drops cached strike ranges owned by `host_addr` and releases backing `Vec` capacity once empty.
pub(super) fn clear_host(host_addr: usize) {
    if !HAS_ENTRIES.try_with(Cell::get).unwrap_or(false) {
        return;
    }
    STRIKES
        .try_with(|cell| {
            if let Ok(mut entries) = cell.try_borrow_mut() {
                entries.retain(|e| e.host_addr != host_addr);
                shrink_if_empty(&mut entries);
                set_has_entries(!entries.is_empty() || entries.capacity() > 0);
            }
        })
        .ok();
}

/// Estimated owned heap bytes retained by the UI-thread strike-range cache (including `Vec`
/// backing capacity), accounted under `todos::plan_cache_bytes()`.
pub(super) fn cache_bytes() -> usize {
    if !HAS_ENTRIES.try_with(Cell::get).unwrap_or(false) {
        return 0;
    }
    STRIKES
        .try_with(|cell| {
            cell.try_borrow().map_or(0, |entries| {
                let base = entries.capacity().saturating_mul(std::mem::size_of::<Entry>());
                entries.iter().fold(base, |a, e| a.saturating_add(entry_payload_bytes(&e.ranges)))
            })
        })
        .unwrap_or(0)
}

/// Returns colored strike ranges while a completion fill is actively animating, caching spans under
/// `(host_addr, content_hash, wrap_bits, metrics_stamp)`. Bypasses caching when
/// `rune::text::metrics_stamp()` is `None`, shifts mid-call, or the entry exceeds `CACHE_MAX_BYTES`.
pub(super) fn cached(
    host_addr: usize,
    words: &str,
    wrap: f32,
    color: rune::Color,
) -> Vec<(usize, usize, Option<rune::Color>)> {
    let colored = |rs: &[(usize, usize)]| rs.iter().map(|&(s, e)| (s, e, Some(color))).collect::<Vec<_>>();
    let Some(stamp) = rune::text::metrics_stamp() else {
        return colored(&spans(words, wrap));
    };
    let (mut h, wrap_bits) = (DefaultHasher::new(), wrap.to_bits());
    words.hash(&mut h);
    let content_hash = h.finish();
    let matches = |e: &Entry| {
        e.host_addr == host_addr && e.content_hash == content_hash && e.wrap_bits == wrap_bits && e.stamp == stamp
    };
    if let Some(hit) = STRIKES
        .try_with(|cell| {
            let mut entries = cell.try_borrow_mut().ok()?;
            let idx = entries.iter().position(matches)?;
            if idx > 0 {
                entries[..=idx].rotate_right(1);
            }
            Some(colored(&entries[0].ranges))
        })
        .ok()
        .flatten()
    {
        return hit;
    }
    let ranges = spans(words, wrap);
    let out = colored(&ranges);
    let slot_bytes = std::mem::size_of::<Entry>();
    let payload = entry_payload_bytes(&ranges);
    if payload > CACHE_MAX_BYTES.saturating_sub(CACHE_CAP.saturating_mul(slot_bytes))
        || rune::text::metrics_stamp() != Some(stamp)
    {
        return out;
    }
    ensure_rest_hook();
    STRIKES
        .try_with(|cell| {
            let Ok(mut entries) = cell.try_borrow_mut() else { return };
            entries.retain(|e| !matches(e));
            while entries.len() >= CACHE_CAP {
                entries.pop();
            }
            let reserve = entries.capacity().max(CACHE_CAP).saturating_mul(slot_bytes);
            let mut used = entries.iter().fold(reserve, |a, e| a.saturating_add(entry_payload_bytes(&e.ranges)));
            while !entries.is_empty() && used.saturating_add(payload) > CACHE_MAX_BYTES {
                if let Some(evicted) = entries.pop() {
                    used = used.saturating_sub(entry_payload_bytes(&evicted.ranges));
                }
            }
            if used.saturating_add(payload) > CACHE_MAX_BYTES {
                shrink_if_empty(&mut entries);
                set_has_entries(!entries.is_empty() || entries.capacity() > 0);
                return;
            }
            if entries.len() == entries.capacity() {
                entries.reserve_exact(1);
            }
            entries.insert(0, Entry { host_addr, content_hash, wrap_bits, stamp, ranges: ranges.into_boxed_slice() });
            set_has_entries(true);
        })
        .ok();
    out
}

/// One strike range per line `words` wraps to at `wrap`, from each line's first word to its last.
pub(super) fn spans(words: &str, wrap: f32) -> Vec<(usize, usize)> {
    if rune::text::measure(words, &[], ROW, None).0 <= wrap {
        return vec![(0, words.len())];
    }
    let (mut words_spans, mut at) = (Vec::new(), 0);
    for chunk in words.split_inclusive(char::is_whitespace) {
        let word = chunk.trim_end();
        if !word.is_empty() {
            words_spans.push((at, at + word.len()));
        }
        at += chunk.len();
    }
    let Some(&first) = words_spans.first() else { return Vec::new() };
    let last = words_spans.len() - 1;
    if last == 0 {
        return vec![first];
    }
    let lines = |end: usize| (rune::text::measure(&words[..end], &[], ROW, Some(wrap)).1 / ROW.line_height).round();
    let total = lines(words_spans[last].1);
    if total.is_nan() || total <= 1.0 {
        return vec![(first.0, words_spans[last].1)];
    }
    let (mut out, mut i, mut cur) = (Vec::new(), 0, 1.0_f32);
    loop {
        if i >= last || cur >= total {
            out.push((words_spans[i].0, words_spans[last].1));
            return out;
        }
        let (mut lo, mut hi, mut next_line) = (i + usize::from(i > 0 || cur > 1.0), last, total);
        while lo < hi {
            let mid = lo.midpoint(hi);
            let n = lines(words_spans[mid].1);
            if n > cur {
                (hi, next_line) = (mid, n);
            } else {
                lo = mid + 1;
            }
        }
        if lo > i {
            out.push((words_spans[i].0, words_spans[lo - 1].1));
        }
        (i, cur) = (lo, next_line);
    }
}
