//! Bounded folded prefixes and chunk-virtualized plain rendering for oversized user prompts.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune::{Color, El, GrowthSpec, TextHighlight, VirtualDocumentCopyRange, col};

use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::readable;

/// Maximum byte length inspected/rendered for folded user prompt prefixes.
pub(super) const FOLDED_PREFIX_BYTES: usize = 4096;
/// Expanded plain prompts above this size render through `virtual_rows_key_with` chunks.
pub(super) const LARGE_EXPANDED_PLAIN_BYTES: usize = 16 * 1024;
const FOLDED_PREFIX_LINES: usize = crate::fold::SHOW + 4;
const CHUNK_MAX_BYTES: usize = 1024;
const CHUNK_MAX_LINES: usize = 4;
const CACHE_CAP: usize = 2;
const CACHE_MAX_BYTES: usize = 8 << 20;

struct PromptChunks {
    hash: u64,
    text: Rc<str>,
    ends: Vec<usize>,
}

impl PromptChunks {
    fn retained_bytes(&self) -> usize {
        self.text
            .len()
            .saturating_add(self.ends.capacity().saturating_mul(std::mem::size_of::<usize>()))
    }

    fn shown_slice(&self, row: usize) -> Option<(usize, &str)> {
        let end = *self.ends.get(row)?;
        let start = if row == 0 { 0 } else { *self.ends.get(row - 1)? };
        let slice = self.text.get(start..end)?;
        let shown = slice.strip_suffix("\r\n").or_else(|| slice.strip_suffix('\n')).unwrap_or(slice);
        Some((start, shown))
    }

    fn copy_range(&self, range: &VirtualDocumentCopyRange) -> Option<String> {
        let last_row = self.ends.len().checked_sub(1)?;
        let (s, e) = (range.start(), range.end());
        let (s_row, s_off, e_row, e_off) =
            if (s.row_index(), s.byte_offset()) <= (e.row_index(), e.byte_offset()) {
                (s.row_index(), s.byte_offset(), e.row_index(), e.byte_offset())
            } else {
                (e.row_index(), e.byte_offset(), s.row_index(), s.byte_offset())
            };
        if s_row > last_row || e_row > last_row {
            return None;
        }
        let (s_base, s_shown) = self.shown_slice(s_row)?;
        let (e_base, e_shown) = self.shown_slice(e_row)?;
        let abs_start = s_base + s_shown.floor_char_boundary(s_off.min(s_shown.len()));
        let abs_end = e_base + e_shown.floor_char_boundary(e_off.min(e_shown.len()));
        let (lo, hi) = if abs_start <= abs_end { (abs_start, abs_end) } else { (abs_end, abs_start) };
        (lo < hi).then(|| self.text.get(lo..hi).map(str::to_owned)).flatten()
    }
}

thread_local! {
    static CHUNKS: RefCell<VecDeque<Rc<PromptChunks>>> = const { RefCell::new(VecDeque::new()) };
}

/// Returns a UTF-8-safe leading slice covering at most `SHOW + 4` lines and `4 KiB`, plus
/// whether non-whitespace-trimmed trailing text was omitted.
pub(super) fn folded_prefix(body: &str) -> (&str, bool) {
    let trimmed = body.trim_end();
    if trimmed.len() <= FOLDED_PREFIX_BYTES {
        return (body, false);
    }
    let cap = trimmed.floor_char_boundary(FOLDED_PREFIX_BYTES);
    let head = &trimmed[..cap];
    let end = memchr::memchr_iter(b'\n', head.as_bytes())
        .nth(FOLDED_PREFIX_LINES - 1)
        .unwrap_or(cap);
    let slice = &trimmed[..end];
    (slice.strip_suffix('\r').unwrap_or(slice), end < trimmed.len())
}

fn scan_chunk_ends(raw: &str) -> Vec<usize> {
    let bytes = raw.as_bytes();
    let mut ends = Vec::with_capacity(bytes.len() / 256 + 1);
    let mut start = 0;
    while start < bytes.len() {
        let mut cut = raw.floor_char_boundary((start + CHUNK_MAX_BYTES).min(bytes.len()));
        // Keep a trailing `\r\n` pair intact so `strip_suffix("\r\n")` drops it without turning
        // the next chunk into a leading blank line; the displayed slice stays `<= CHUNK_MAX_BYTES`.
        if cut < bytes.len() && cut > start && bytes[cut - 1] == b'\r' && bytes[cut] == b'\n' {
            cut += 1;
        }
        let part = &raw[start..cut];
        let n = memchr::memchr_iter(b'\n', part.as_bytes())
            .map(|i| i + 1)
            .nth(CHUNK_MAX_LINES - 1)
            .or_else(|| {
                (cut < bytes.len())
                    .then(|| memchr::memrchr(b'\n', part.as_bytes()).map(|i| i + 1))
                    .flatten()
            })
            .unwrap_or(part.len());
        start += n;
        ends.push(start);
    }
    ends
}

fn resolve_chunks(raw: &str) -> Rc<PromptChunks> {
    let hash = crate::user_markdown::content_hash(raw);
    let len = raw.len();
    let hit = CHUNKS.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else {
            return None;
        };
        let idx = cache
            .iter()
            .position(|entry| entry.hash == hash && entry.text.len() == len && &*entry.text == raw)?;
        let last = cache.len() - 1;
        if idx != last
            && let Some(entry) = cache.remove(idx)
        {
            cache.push_back(entry);
        }
        Some(Rc::clone(&cache[last]))
    });
    if let Some(hit) = hit {
        return hit;
    }
    let mut ends = scan_chunk_ends(raw);
    ends.shrink_to_fit();
    let chunks = Rc::new(PromptChunks { hash, text: Rc::from(raw), ends });
    let inserted = CHUNKS.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else {
            return false;
        };
        if chunks.retained_bytes() > CACHE_MAX_BYTES {
            return false;
        }
        cache.push_back(Rc::clone(&chunks));
        let mut total: usize = cache.iter().map(|entry| entry.retained_bytes()).sum();
        while cache.len() > CACHE_CAP || (total > CACHE_MAX_BYTES && cache.len() > 1) {
            let Some(evicted) = cache.pop_front() else {
                break;
            };
            total = total.saturating_sub(evicted.retained_bytes());
        }
        true
    });
    if inserted {
        crate::user_markdown::register_rest_hook();
    }
    chunks
}

struct ChunkHighlights {
    items: Rc<[TextHighlight]>,
    max_len: usize,
}

impl ChunkHighlights {
    fn from_vec(mut hits: Vec<TextHighlight>) -> Option<Self> {
        if hits.is_empty() {
            return None;
        }
        if !hits.windows(2).all(|w| (w[0].start, w[0].end) <= (w[1].start, w[1].end)) {
            hits.sort_unstable_by_key(|h| (h.start, h.end));
        }
        let max_len = hits.iter().map(|h| h.end.saturating_sub(h.start) as usize).max().unwrap_or(0);
        Some(Self { items: hits.into(), max_len })
    }

    fn slice_for_chunk(&self, abs_start: usize, slice: &str) -> Vec<TextHighlight> {
        let abs_end = abs_start.saturating_add(slice.len());
        let from = self.items.partition_point(|h| (h.start as usize) < abs_start.saturating_sub(self.max_len));
        let mut out = Vec::new();
        for h in &self.items[from..] {
            let hs = h.start as usize;
            if hs >= abs_end {
                break;
            }
            let he = h.end as usize;
            if he <= abs_start || hs >= he {
                continue;
            }
            let ls = slice.floor_char_boundary(hs.saturating_sub(abs_start).min(slice.len()));
            let le = slice.ceil_char_boundary(he.saturating_sub(abs_start).min(slice.len()));
            if ls >= le {
                continue;
            }
            let mut shifted = h.clone();
            let (ls_u32, le_u32) = (ls as u32, le as u32);
            shifted.start = ls_u32;
            shifted.end = le_u32;
            shifted.authored_start = ls_u32;
            shifted.authored_end = le_u32;
            if hs < abs_start {
                // Keep `ACTIVE_KEY` / hit key only on the match's leading chunk fragment.
                shifted.key = None;
            }
            out.push(shifted);
        }
        out
    }
}

fn chunk_version(
    hash: u64,
    len: usize,
    p: &Pal,
    pending: bool,
    find_ver: u64,
    highlights: Option<&ChunkHighlights>,
) -> u64 {
    let mut h = DefaultHasher::new();
    (
        hash,
        len,
        p.theme,
        p.generation,
        p.dark,
        p.forced,
        p.readable,
        opencode_ui::readability::stamp(),
        pending,
        find_ver,
    )
        .hash(&mut h);
    if let Some(hl) = highlights {
        hl.items.len().hash(&mut h);
        for item in &*hl.items {
            (item.start, item.end, item.fg.is_some()).hash(&mut h);
        }
    }
    h.finish()
}

pub(super) fn view<S: TimelineHost>(
    p: &Pal,
    id: &str,
    body: &str,
    pending: bool,
    ink: Color,
    (find_ver, hits): (u64, Vec<TextHighlight>),
) -> El {
    let raw = body.strip_suffix("\r\n").or_else(|| body.strip_suffix('\n')).unwrap_or(body);
    let chunks = resolve_chunks(raw);
    let highlights = ChunkHighlights::from_vec(hits);
    let font = crate::style::bubble_font(p.dark);
    let line_h = font.line_px().max(1.0);
    let pal = *p;
    let count = chunks.ends.len();
    let version = chunk_version(chunks.hash, raw.len(), p, pending, find_ver, highlights.as_ref());
    let copy_chunks = Rc::clone(&chunks);
    let copy_rev = chunks.hash ^ (raw.len() as u64).rotate_left(17);
    col()
        .key(format!("text-{id}"))
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            count,
            line_h * CHUNK_MAX_LINES as f32,
            |_: &S, i, emit| opencode_ui::virtual_key::emit_index_key("", i, emit),
            move |_: &S, i| {
                let (abs_start, slice) = chunks.shown_slice(i).unwrap_or((0, ""));
                let mut row_el = crate::tools::plain::linked::<S>(&pal, slice, font, ink);
                if let Some(hl) = &highlights
                    && !slice.is_empty()
                {
                    let local = hl.slice_for_chunk(abs_start, slice);
                    if !local.is_empty() {
                        row_el = row_el.text_highlights(local);
                    }
                }
                readable(&pal, row_el).dir_by_paragraph().w_full().min_h(line_h)
            },
        )
        .virtual_rows_version(version)
        .virtual_overscan(0.5, 0.25)
        .virtual_fill(rune::VirtualFill::Lazy)
        .virtual_selection_skip_eager(true)
        .virtual_document_copy(copy_rev, move |range| copy_chunks.copy_range(range))
}

pub(super) fn rest_trim() {
    CHUNKS.with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            cache.clear();
            cache.shrink_to_fit();
        }
    });
}

pub(super) fn cache_bytes() -> usize {
    CHUNKS.with(|cell| {
        cell.try_borrow()
            .map_or(0, |cache| cache.iter().map(|entry| entry.retained_bytes()).sum())
    })
}
