//! A console only shapes the text its reader can see. A short block of adjacent lines is one
//! virtual row so even a log made entirely of newlines doesn't need a key per byte. Split a
//! long physical line too: a minified result with no newlines must never reach a single shaper.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::sync::Arc;

use rune::{Color, El, GrowthSpec, TextStyle, col, text};

use crate::{TimelineHost, palette::Pal, style::readable};

const ROW_KEY_COUNT: usize = 2048;
/// Concatenated decimal digits for `"0"`..`"2047"` (10×1 + 90×2 + 900×3 + 1048×4 = 7082 B).
const ROW_KEY_BUF_LEN: usize = 10 + 90 * 2 + 900 * 3 + (ROW_KEY_COUNT - 1000) * 4;

const fn build_row_key_table() -> ([u8; ROW_KEY_BUF_LEN], [(u16, u8); ROW_KEY_COUNT]) {
    let mut bytes = [0u8; ROW_KEY_BUF_LEN];
    let mut ranges = [(0u16, 0u8); ROW_KEY_COUNT];
    let mut pos = 0usize;
    let mut i = 0usize;
    while i < ROW_KEY_COUNT {
        let start = pos;
        if i >= 1000 {
            bytes[pos] = b'0' + (i / 1000) as u8;
            pos += 1;
        }
        if i >= 100 {
            bytes[pos] = b'0' + ((i / 100) % 10) as u8;
            pos += 1;
        }
        if i >= 10 {
            bytes[pos] = b'0' + ((i / 10) % 10) as u8;
            pos += 1;
        }
        bytes[pos] = b'0' + (i % 10) as u8;
        pos += 1;
        ranges[i] = (start as u16, (pos - start) as u8);
        i += 1;
    }
    (bytes, ranges)
}

static ROW_KEY_RANGES: [(u16, u8); ROW_KEY_COUNT] = build_row_key_table().1;
static ROW_KEY_STR: &str = {
    const BYTES: [u8; ROW_KEY_BUF_LEN] = build_row_key_table().0;
    match std::str::from_utf8(&BYTES) {
        Ok(s) => s,
        Err(_) => panic!("ASCII row keys"),
    }
};

#[inline]
fn row_key(i: usize) -> Cow<'static, str> {
    if let Some(&(off, len)) = ROW_KEY_RANGES.get(i) {
        let off = off as usize;
        Cow::Borrowed(&ROW_KEY_STR[off..off + len as usize])
    } else {
        Cow::Owned(i.to_string())
    }
}

const LOG_CACHE_CAP: usize = 4;
const LOG_CACHE_MAX_BYTES: usize = 4 << 20;
const LOG_CACHE_MAINT_CAP: usize = 2;
const LOG_CACHE_MAINT_BYTES: usize = 1 << 20;

struct LogChunks {
    text: Arc<str>,
    ends: Vec<u32>,
}

struct LogCacheEntry {
    len: usize,
    head: [u8; 32],
    mid: [u8; 16],
    tail: [u8; 32],
    chunks: Arc<LogChunks>,
}

impl LogCacheEntry {
    fn retained_bytes(&self) -> usize {
        self.chunks
            .text
            .len()
            .saturating_add(self.chunks.ends.capacity().saturating_mul(std::mem::size_of::<u32>()))
    }

    fn matches_prefix(&self, bytes: &[u8]) -> bool {
        if bytes.len() < self.len || self.len == 0 {
            return false;
        }
        let head_n = self.len.min(32);
        if bytes[..head_n] != self.head[..head_n] {
            return false;
        }
        let mid_off = self.len / 2;
        let mid_n = (self.len - mid_off).min(16);
        if bytes[mid_off..mid_off + mid_n] != self.mid[..mid_n] {
            return false;
        }
        let tail_off = self.len.saturating_sub(32);
        let tail_n = self.len - tail_off;
        bytes[tail_off..self.len] == self.tail[..tail_n]
    }
}

thread_local! {
    static LOG_CACHE: RefCell<Vec<LogCacheEntry>> = const { RefCell::new(Vec::new()) };
    static LOG_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn cache_bytes() -> usize {
    LOG_CACHE.with(|cell| {
        cell.try_borrow()
            .map(|c| {
                c.capacity()
                    .saturating_mul(std::mem::size_of::<LogCacheEntry>())
                    .saturating_add(c.iter().map(LogCacheEntry::retained_bytes).sum::<usize>())
            })
            .unwrap_or(0)
    })
}

pub(super) fn rest_trim(full_rest: bool) {
    LOG_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        if full_rest {
            cache.clear();
        } else {
            let mut total: usize = cache.iter().map(LogCacheEntry::retained_bytes).sum();
            while cache.len() > LOG_CACHE_MAINT_CAP || total > LOG_CACHE_MAINT_BYTES {
                let evicted = cache.remove(0);
                total = total.saturating_sub(evicted.retained_bytes());
            }
        }
        cache.shrink_to_fit();
    });
}

fn ensure_log_rest_hook() {
    LOG_REST_HOOK.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(|| rest_trim(true));
        }
    });
}

fn sample_bytes<const N: usize>(slice: &[u8]) -> [u8; N] {
    let mut out = [0u8; N];
    let n = slice.len().min(N);
    out[..n].copy_from_slice(&slice[..n]);
    out
}

fn fingerprint(raw: &str) -> (usize, [u8; 32], [u8; 16], [u8; 32]) {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let head = sample_bytes::<32>(bytes);
    let mid = sample_bytes::<16>(&bytes[len / 2..]);
    let tail = sample_bytes::<32>(&bytes[len.saturating_sub(32)..]);
    (len, head, mid, tail)
}

fn scan_chunks_from(raw: &str, mut start: usize, ends: &mut Vec<u32>) {
    while start < raw.len() {
        let cut = raw.floor_char_boundary((start + 1024).min(raw.len()));
        let part = &raw[start..cut];
        // Keep logical lines together unless one line alone exceeds the shaping budget.
        let mut lf = part.match_indices('\n').take(4).map(|(i, _)| i + 1);
        let n = lf
            .by_ref()
            .nth(3)
            .or_else(|| {
                (cut < raw.len())
                    .then(|| part.rfind('\n').map(|i| i + 1))
                    .flatten()
            })
            .unwrap_or(part.len());
        start += n;
        ends.push(start as u32);
    }
}

fn push_log_entry(cache: &mut Vec<LogCacheEntry>, entry: LogCacheEntry) {
    if entry.retained_bytes() > LOG_CACHE_MAX_BYTES {
        return;
    }
    cache.push(entry);
    let mut total: usize = cache.iter().map(LogCacheEntry::retained_bytes).sum();
    while cache.len() > LOG_CACHE_CAP || (total > LOG_CACHE_MAX_BYTES && cache.len() > 1) {
        let evicted = cache.remove(0);
        total = total.saturating_sub(evicted.retained_bytes());
    }
}

fn resolve_chunks(raw: &str) -> Arc<LogChunks> {
    ensure_log_rest_hook();
    let (len, head, mid, tail) = fingerprint(raw);
    let bytes = raw.as_bytes();
    LOG_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else {
            let mut ends = Vec::new();
            scan_chunks_from(raw, 0, &mut ends);
            return Arc::new(LogChunks { text: Arc::from(raw), ends });
        };
        // Exact hit: O(1) sample filter followed by full byte equality (immune to address reuse).
        if let Some(idx) = cache.iter().position(|e| {
            e.len == len
                && e.head == head
                && e.mid == mid
                && e.tail == tail
                && &*e.chunks.text == raw
        }) {
            let last = cache.len() - 1;
            if idx != last {
                let entry = cache.remove(idx);
                cache.push(entry);
            }
            return Arc::clone(&cache[last].chunks);
        }
        // Monotonic streaming append: O(1) prefix filter + full prefix byte equality so reused
        // heap addresses can never produce false matches or mid-codepoint resume offsets.
        let best_prefix = cache
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                len > e.len
                    && e.matches_prefix(bytes)
                    && e.chunks.text.as_bytes() == &bytes[..e.len]
            })
            .max_by_key(|(_, e)| e.len)
            .map(|(i, _)| i);
        let mut ends = if let Some(idx) = best_prefix {
            let prev = cache.remove(idx);
            let mut prev_ends = prev.chunks.ends.clone();
            // Pop any trailing chunk whose `start + 1024 >= prev.len` (so `cut < raw.len()`
            // parity stays bit-for-bit identical to a full scan from byte 0).
            while let Some(&last_end) = prev_ends.last() {
                let prev_start = if prev_ends.len() >= 2 { prev_ends[prev_ends.len() - 2] as usize } else { 0 };
                if prev_start + 1024 >= prev.len || last_end as usize >= prev.len {
                    prev_ends.pop();
                } else {
                    break;
                }
            }
            let resume = prev_ends.last().map_or(0, |&e| e as usize);
            scan_chunks_from(raw, resume, &mut prev_ends);
            prev_ends
        } else {
            let mut fresh = Vec::new();
            scan_chunks_from(raw, 0, &mut fresh);
            fresh
        };
        ends.shrink_to_fit();
        let chunks = Arc::new(LogChunks { text: Arc::from(raw), ends });
        push_log_entry(
            &mut cache,
            LogCacheEntry { len, head, mid, tail, chunks: Arc::clone(&chunks) },
        );
        chunks
    })
}

pub const INLINE: usize = 2 << 20;
// An oversized result is a preview card, not a second scroller. One real line from each
// end fits beside the explanation and action; even a single minified line stays bounded.
const EDGE: usize = 256;

pub enum Excerpt<'a> {
    Whole(&'a str),
    Ends {
        first: &'a str,
        last: &'a str,
        bytes: usize,
    },
}

impl<'a> Excerpt<'a> {
    pub fn new(raw: &'a str) -> Self {
        if raw.len() <= INLINE {
            return Self::Whole(raw);
        }
        let head = &raw[..raw.floor_char_boundary(EDGE)];
        let tail = &raw[raw.ceil_char_boundary(raw.len() - EDGE)..];
        let first = head.split_once('\n').map_or(head, |(line, _)| line);
        let tail = tail.strip_suffix('\n').unwrap_or(tail);
        let last = tail.rsplit_once('\n').map_or(tail, |(_, line)| line);
        Self::Ends {
            first,
            last,
            bytes: raw.len(),
        }
    }
}

/// `visible` belongs under a scroll viewport. Text, links, wrapping and selection use the
/// existing short-output renderer. Only a user scroll changes which chunks are materialised.
pub fn visible<S: TimelineHost>(
    p: &Pal,
    raw: &str,
    font: TextStyle,
    ink: Color,
    linked: bool,
    height: f32,
) -> El {
    rows::<S>(p, raw, font, ink, linked, height).w_full()
}

/// Let a folding command stretch its virtual list past the clip's trailing
/// margin until the open section's width is available.
pub(super) fn rows<S: TimelineHost>(p: &Pal, raw: &str, font: TextStyle, ink: Color, linked: bool, height: f32) -> El {
    let show = move |p: &Pal, line: &str| {
        let line = if linked {
            super::plain::clean(line)
        } else {
            Cow::Borrowed(line)
        };
        let el = if linked {
            super::plain::linked::<S>(p, &line, font, ink)
        } else {
            text(line.into_owned())
                .font(font)
                .color(ink)
                .wrap_anywhere()
        };
        readable(p, el).w_full().min_h(height)
    };
    let raw = raw.strip_suffix('\n').unwrap_or(raw);
    if raw.len() < 2048 && raw.bytes().filter(|&b| b == b'\n').take(16).count() < 16 {
        return show(p, raw);
    }
    let chunks = resolve_chunks(raw);
    let p = *p;
    let row_count = chunks.ends.len();
    col()
        .key("log-rows")
        .growth(GrowthSpec::default())
        .virtual_rows(
            row_count,
            height * 4.0,
            |_: &S, i| row_key(i),
            move |_: &S, i| {
                let begin = if i == 0 { 0 } else { chunks.ends[i - 1] as usize };
                let slice = &chunks.text[begin..chunks.ends[i] as usize];
                show(&p, slice.strip_suffix('\n').unwrap_or(slice))
            },
        )
        .virtual_rows_version(0)
        .virtual_overscan(0.5, 0.25)
}
