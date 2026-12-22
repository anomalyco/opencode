//! A console only shapes the text its reader can see. A short block of adjacent lines is one
//! virtual row so even a log made entirely of newlines doesn't need a key per byte. Split a
//! long physical line too: a minified result with no newlines must never reach a single shaper.

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) mod split_bridge;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rune::{Color, El, GrowthSpec, TextStyle, col, text};

use crate::{TimelineHost, palette::Pal, style::readable};

const LOG_CACHE_CAP: usize = 4;
const LOG_CACHE_MAX_BYTES: usize = 4 << 20;
const LOG_CACHE_MAINT_CAP: usize = 2;
const LOG_CACHE_MAINT_BYTES: usize = 1 << 20;

/// Maximum extra leading/trailing slack tolerated when reusing a caller's backing `Arc<str>`
/// so trimming whitespace around a tiny snippet never pins a multi-MB allocation.
const SHARED_ARC_MAX_SLACK: usize = 4096;

#[inline]
fn lock_buf(buf: &Mutex<String>) -> MutexGuard<'_, String> {
    buf.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Geometrically grows `buf` up to `cap` before appending `s` so monotonic streaming appends stay
/// amortized `O(delta)` without overshooting the cache budget.
fn push_str_capped(buf: &mut String, s: &str, cap: usize) {
    let needed = buf.len().saturating_add(s.len());
    if needed > buf.capacity() && needed <= cap {
        let target = buf.capacity().max(4096).saturating_mul(2).max(needed).min(cap);
        buf.reserve_exact(target - buf.len());
    }
    buf.push_str(s);
}

enum LogBacking {
    /// Caller-owned or standalone immutable backing slice (`text[start..start + len]`).
    Shared { text: Arc<str>, start: usize },
    /// Strictly append-only backing buffer shared across frames of a growing log stream so
    /// mounted virtual-row closures keep reading `0..prev_len` safely while new bytes append in
    /// place without copying the full prefix.
    Append(Arc<Mutex<String>>),
}

struct LogChunks {
    backing: LogBacking,
    ends: Vec<u32>,
}

impl LogChunks {
    #[inline]
    fn with_slice<R>(&self, start: usize, end: usize, f: impl FnOnce(&str) -> R) -> R {
        match &self.backing {
            LogBacking::Shared { text, start: base } => f(&text[base + start..base + end]),
            LogBacking::Append(buf) => {
                // `scan_chunks_from` bounds every row slice to `<= 1024` bytes; copy only that
                // single virtualized chunk and drop the lock before running `f`.
                let slice = {
                    let guard = lock_buf(buf);
                    guard[start..end].to_owned()
                };
                f(&slice)
            }
        }
    }
}

struct LogCacheEntry {
    len: usize,
    head: [u8; 32],
    mid: [u8; 16],
    tail: [u8; 32],
    chunks: Arc<LogChunks>,
}

impl LogCacheEntry {
    #[inline]
    fn matches_shared(&self, arc: &Arc<str>, start: usize) -> bool {
        matches!(&self.chunks.backing, LogBacking::Shared { text, start: s } if Arc::ptr_eq(text, arc) && *s == start)
    }

    #[inline]
    fn bytes_eq(&self, prefix: &[u8]) -> bool {
        match &self.chunks.backing {
            LogBacking::Shared { text, start } => text.as_bytes().get(*start..*start + self.len) == Some(prefix),
            LogBacking::Append(buf) => lock_buf(buf).as_bytes().get(..self.len) == Some(prefix),
        }
    }

    fn retained_bytes(&self) -> usize {
        let text_bytes = match &self.chunks.backing {
            LogBacking::Shared { text, .. } => text.len(),
            LogBacking::Append(buf) => lock_buf(buf).capacity(),
        };
        text_bytes.saturating_add(self.chunks.ends.capacity().saturating_mul(std::mem::size_of::<u32>()))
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
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { cache_bytes_impl() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::cache_bytes() }
}

fn cache_bytes_impl() -> usize {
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
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { rest_trim_impl(full_rest) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::rest_trim(full_rest) }
}

fn rest_trim_impl(full_rest: bool) {
    LOG_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        if full_rest {
            cache.clear();
        } else {
            for entry in cache.iter_mut() {
                if let Some(chunks) = Arc::get_mut(&mut entry.chunks) {
                    chunks.ends.shrink_to_fit();
                }
                if let LogBacking::Append(buf) = &entry.chunks.backing {
                    lock_buf(buf).shrink_to_fit();
                }
            }
            let mut total: usize = cache.iter().map(LogCacheEntry::retained_bytes).sum();
            let mut drop_n = 0;
            while drop_n < cache.len()
                && (cache.len() - drop_n > LOG_CACHE_MAINT_CAP || total > LOG_CACHE_MAINT_BYTES)
            {
                total = total.saturating_sub(cache[drop_n].retained_bytes());
                drop_n += 1;
            }
            if drop_n > 0 {
                cache.drain(..drop_n);
            }
        }
        cache.shrink_to_fit();
    });
}

fn ensure_log_rest_hook() {
    LOG_REST_HOOK.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(|| rest_trim_impl(true));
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
    let mut drop_n = 0;
    while drop_n < cache.len()
        && (cache.len() - drop_n > LOG_CACHE_CAP
            || (total > LOG_CACHE_MAX_BYTES && cache.len() - drop_n > 1))
    {
        total = total.saturating_sub(cache[drop_n].retained_bytes());
        drop_n += 1;
    }
    if drop_n > 0 {
        cache.drain(..drop_n);
    }
}

/// Returns the byte offset of non-empty borrowed subslice `sub` inside `base` without `unsafe`,
/// provided `base` adds at most [`SHARED_ARC_MAX_SLACK`] bytes of trimmed prefix/suffix slack.
fn subslice_start(base: &str, sub: &str) -> Option<usize> {
    if sub.is_empty() {
        return None;
    }
    let start = sub.as_ptr().addr().checked_sub(base.as_ptr().addr())?;
    let end = start.checked_add(sub.len())?;
    let slice = base.get(start..end)?;
    (std::ptr::eq(slice.as_ptr(), sub.as_ptr()) && base.len() - sub.len() <= SHARED_ARC_MAX_SLACK)
        .then_some(start)
}

fn resolve_chunks(raw: &str, shared: Option<Arc<str>>) -> Arc<LogChunks> {
    ensure_log_rest_hook();
    let shared_slice = shared.and_then(|arc| subslice_start(&arc, raw).map(|start| (arc, start)));
    let (len, head, mid, tail) = fingerprint(raw);
    let bytes = raw.as_bytes();
    LOG_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else {
            let mut ends = Vec::new();
            scan_chunks_from(raw, 0, &mut ends);
            let (text, start) = shared_slice.unwrap_or_else(|| (Arc::from(raw), 0));
            return Arc::new(LogChunks { backing: LogBacking::Shared { text, start }, ends });
        };
        // Exact hit: O(1) live-Arc identity match, or O(1) sample filter followed by full byte
        // equality (immune to address reuse).
        if let Some(idx) = cache.iter().position(|e| {
            e.len == len
                && (shared_slice.as_ref().is_some_and(|(arc, start)| e.matches_shared(arc, *start))
                    || (e.head == head && e.mid == mid && e.tail == tail && e.bytes_eq(bytes)))
        }) {
            let last = cache.len() - 1;
            if idx < last {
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
            .filter(|(_, e)| len > e.len && e.matches_prefix(bytes) && e.bytes_eq(&bytes[..e.len]))
            .max_by_key(|(_, e)| e.len)
            .map(|(i, _)| i);
        let can_append = shared_slice.is_none() && len <= LOG_CACHE_MAX_BYTES;
        let (mut ends, prev_buf, extended) = if let Some(idx) = best_prefix
            && idx < cache.len()
        {
            let prev = cache.remove(idx);
            let prev_len = prev.len;
            let prev_buf = match &prev.chunks.backing {
                LogBacking::Append(buf) if can_append => Some((Arc::clone(buf), prev_len)),
                _ => None,
            };
            let mut prev_ends = match Arc::try_unwrap(prev.chunks) {
                Ok(chunks) => chunks.ends,
                Err(chunks) => chunks.ends.clone(),
            };
            // Pop any trailing chunk whose `start + 1024 >= prev_len` (so `cut < raw.len()`
            // parity stays bit-for-bit identical to a full scan from byte 0).
            while let Some(&last_end) = prev_ends.last() {
                let prev_start = if prev_ends.len() >= 2 { prev_ends[prev_ends.len() - 2] as usize } else { 0 };
                if prev_start + 1024 >= prev_len || last_end as usize >= prev_len {
                    prev_ends.pop();
                } else {
                    break;
                }
            }
            let resume = prev_ends.last().map_or(0, |&e| e as usize);
            scan_chunks_from(raw, resume, &mut prev_ends);
            (prev_ends, prev_buf, true)
        } else {
            let mut fresh = Vec::new();
            scan_chunks_from(raw, 0, &mut fresh);
            (fresh, None, false)
        };
        if !extended {
            ends.shrink_to_fit();
        }
        let backing = if let Some((text, start)) = shared_slice {
            LogBacking::Shared { text, start }
        } else if let Some((buf, prev_len)) = prev_buf {
            let cap = if len <= INLINE { INLINE } else { LOG_CACHE_MAX_BYTES };
            let reused = {
                let mut guard = lock_buf(&buf);
                if guard.len() == prev_len && raw.is_char_boundary(prev_len) {
                    push_str_capped(&mut guard, &raw[prev_len..], cap);
                    true
                } else {
                    false
                }
            };
            if reused {
                LogBacking::Append(buf)
            } else {
                LogBacking::Append(Arc::new(Mutex::new(String::from(raw))))
            }
        } else if len <= LOG_CACHE_MAX_BYTES {
            LogBacking::Append(Arc::new(Mutex::new(String::from(raw))))
        } else {
            LogBacking::Shared { text: Arc::from(raw), start: 0 }
        };
        let chunks = Arc::new(LogChunks { backing, ends });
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
    visible_shared::<S>(p, raw, None, font, ink, linked, height)
}

/// Like [`visible`], reusing `shared` when it already backs `raw` to avoid copying large outputs.
pub(super) fn visible_shared<S: TimelineHost>(
    p: &Pal,
    raw: &str,
    shared: Option<Arc<str>>,
    font: TextStyle,
    ink: Color,
    linked: bool,
    height: f32,
) -> El {
    rows_shared::<S>(p, raw, shared, font, ink, linked, height).w_full()
}

/// Let a folding command stretch its virtual list past the clip's trailing
/// margin until the open section's width is available.
pub(super) fn rows<S: TimelineHost>(p: &Pal, raw: &str, font: TextStyle, ink: Color, linked: bool, height: f32) -> El {
    rows_shared::<S>(p, raw, None, font, ink, linked, height)
}

fn rows_shared<S: TimelineHost>(
    p: &Pal,
    raw: &str,
    shared: Option<Arc<str>>,
    font: TextStyle,
    ink: Color,
    linked: bool,
    height: f32,
) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { rows_shared_impl::<S>(p, raw, shared, font, ink, linked, height) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::rows_shared::<S>(p, raw, shared, font, ink, linked, height) }
}

fn rows_shared_impl<S: TimelineHost>(
    p: &Pal,
    raw: &str,
    shared: Option<Arc<str>>,
    font: TextStyle,
    ink: Color,
    linked: bool,
    height: f32,
) -> El {
    render::<S>(p, raw, shared, height, move |p, line| {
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
    })
}

pub(super) fn error<S: TimelineHost>(p: &Pal, raw: &str) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { error_impl::<S>(p, raw) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::error::<S>(p, raw) }
}

fn error_impl<S: TimelineHost>(p: &Pal, raw: &str) -> El {
    let picked = rune::SelectionStyle::new(p.danger_bg).ink(p.text).inactive(p.danger_bg, Some(p.text));
    render::<S>(p, raw, None, 20.0, move |p, line| {
        let words = super::plain::linked::<S>(p, &super::plain::clean(line), crate::style::TOOL_CODE, p.danger);
        readable(p, words).selection_style(picked).w_full().min_h(20.0)
    }).w_full()
}

#[inline(never)]
fn resolve_virtual_chunks(raw: &str, shared: Option<Arc<str>>) -> Option<Arc<LogChunks>> {
    if raw.len() < 2048 && raw.bytes().filter(|&b| b == b'\n').take(16).count() < 16 {
        return None;
    }
    Some(resolve_chunks(raw, shared))
}

#[inline(never)]
fn render_chunk_row(chunks: &LogChunks, p: &Pal, i: usize, show: &dyn Fn(&Pal, &str) -> El) -> El {
    let start = if i == 0 { 0 } else { chunks.ends[i - 1] as usize };
    let end = chunks.ends[i] as usize;
    chunks.with_slice(start, end, |slice| show(p, slice.strip_suffix('\n').unwrap_or(slice)))
}

#[inline(never)]
fn begin_virtual_log() -> El {
    col().key("log-rows").growth(GrowthSpec::default())
}

#[inline(never)]
fn finish_virtual_log(list: El) -> El {
    list.virtual_rows_version(0)
        .virtual_rows_append_only()
        .virtual_overscan(0.5, 0.25)
}

#[inline]
fn render<S: TimelineHost>(
    p: &Pal,
    raw: &str,
    shared: Option<Arc<str>>,
    height: f32,
    show: impl Fn(&Pal, &str) -> El + 'static,
) -> El {
    let raw = raw.strip_suffix('\n').unwrap_or(raw);
    let Some(chunks) = resolve_virtual_chunks(raw, shared) else {
        return show(p, raw);
    };
    let p = *p;
    let row_count = chunks.ends.len();
    let list = begin_virtual_log().virtual_rows_key_with(
        row_count,
        height * 4.0,
        |_: &S, i, emit| opencode_ui::virtual_key::emit_index_key("", i, emit),
        move |_: &S, i| render_chunk_row(&chunks, &p, i, &show),
    );
    finish_virtual_log(list)
}
