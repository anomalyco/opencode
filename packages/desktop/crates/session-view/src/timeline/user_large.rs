//! Bounded folded prefixes and chunk-virtualized plain rendering for oversized user prompts.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune::{Color, El, GrowthSpec, col};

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
    let mut ends = Vec::with_capacity(raw.len() / 256 + 1);
    let mut start = 0;
    while start < raw.len() {
        let cut = raw.floor_char_boundary((start + CHUNK_MAX_BYTES).min(raw.len()));
        let part = &raw[start..cut];
        let mut lf = memchr::memchr_iter(b'\n', part.as_bytes()).map(|i| i + 1);
        let n = lf
            .nth(CHUNK_MAX_LINES - 1)
            .or_else(|| {
                (cut < raw.len())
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

fn chunk_version(hash: u64, len: usize, p: &Pal, pending: bool) -> u64 {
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
    )
        .hash(&mut h);
    h.finish()
}

pub(super) fn view<S: TimelineHost>(p: &Pal, id: &str, body: &str, pending: bool, ink: Color) -> El {
    let raw = body.strip_suffix("\r\n").or_else(|| body.strip_suffix('\n')).unwrap_or(body);
    let chunks = resolve_chunks(raw);
    let font = crate::style::bubble_font(p.dark);
    let line_h = font.line_px().max(1.0);
    let pal = *p;
    let count = chunks.ends.len();
    let version = chunk_version(chunks.hash, raw.len(), p, pending);
    col()
        .key(format!("text-{id}"))
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            count,
            line_h * CHUNK_MAX_LINES as f32,
            |_: &S, i, emit| opencode_ui::virtual_key::emit_index_key("", i, emit),
            move |_: &S, i| {
                let begin = if i == 0 { 0 } else { chunks.ends[i - 1] };
                let slice = &chunks.text[begin..chunks.ends[i]];
                let slice = slice.strip_suffix("\r\n").or_else(|| slice.strip_suffix('\n')).unwrap_or(slice);
                let row_el = crate::tools::plain::linked::<S>(&pal, slice, font, ink);
                readable(&pal, row_el).dir_by_paragraph().w_full().min_h(line_h)
            },
        )
        .virtual_rows_version(version)
        .virtual_overscan(0.5, 0.25)
        .virtual_fill(rune::VirtualFill::Lazy)
        .virtual_selection_skip_eager(true)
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
