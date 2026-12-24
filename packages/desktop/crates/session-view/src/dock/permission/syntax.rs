//! Bounded syntax highlighting for shell commands and expanded automation scripts inside
//! [`super`]. Mirrors `tools/console/open_card.rs`'s `HIGHLIGHT_CACHE` using
//! `rune_kit::syntax::Highlighter::builtin()` and `tools::syntax_theme(p)`.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune::{Color, ColorSpan, Direction, El, Span, TextStyle, text};

use crate::palette::Pal;

const MAX_SYNTAX_BYTES: usize = 64 * 1024;
const HIGHLIGHT_CACHE_CAP: usize = 16;
const HIGHLIGHT_CACHE_MAX_BYTES: usize = 256 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
struct HighlightKey {
    lang: &'static str,
    len: usize,
    hash_fx: u64,
    hash_sip: u64,
    theme_key: u64,
}

#[derive(Clone)]
enum CachedSpans {
    Color(Rc<[ColorSpan]>),
    Full(Rc<[Span]>),
}

struct HighlightEntry {
    key: HighlightKey,
    spans: CachedSpans,
}

impl HighlightEntry {
    fn retained_bytes(&self) -> usize {
        match &self.spans {
            CachedSpans::Color(spans) => spans.len().saturating_mul(std::mem::size_of::<ColorSpan>()),
            CachedSpans::Full(spans) => spans.len().saturating_mul(std::mem::size_of::<Span>()),
        }
    }
}

thread_local! {
    static HIGHLIGHT_CACHE: RefCell<Vec<HighlightEntry>> = const { RefCell::new(Vec::new()) };
    static HIGHLIGHT_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn clear_on_rest() {
    HIGHLIGHT_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.clear();
                cache.shrink_to_fit();
            }
        })
        .ok();
}

fn ensure_rest_hook() {
    HIGHLIGHT_REST_HOOK.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(clear_on_rest);
        }
    });
}

#[inline]
fn hash_color(c: Color, h: &mut impl Hasher) {
    c.r.to_bits().hash(h);
    c.g.to_bits().hash(h);
    c.b.to_bits().hash(h);
    c.a.to_bits().hash(h);
}

fn syntax_theme_key(p: &Pal) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    (p.dark, p.theme, p.generation, p.readable, p.forced, rune::theme::blends_srgb()).hash(&mut h);
    let s = &p.syntax;
    for c in [
        s.comment, s.string, s.keyword, s.primitive, s.property, s.ty, s.constant,
        s.punctuation, s.variable, s.parameter, s.info, s.operator, s.regexp,
        p.diff_add, p.diff_del, p.text, p.muted,
    ] {
        hash_color(c, &mut h);
    }
    h.finish()
}

fn cached_spans(p: &Pal, code: &str, lang: &'static str) -> CachedSpans {
    ensure_rest_hook();
    let key = HighlightKey {
        lang,
        len: code.len(),
        hash_fx: {
            let mut h = rustc_hash::FxHasher::default();
            code.hash(&mut h);
            h.finish()
        },
        hash_sip: {
            let mut h = DefaultHasher::new();
            code.hash(&mut h);
            h.finish()
        },
        theme_key: syntax_theme_key(p),
    };
    let hit = HIGHLIGHT_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return None };
        let idx = cache.iter().position(|e| e.key == key)?;
        let last = cache.len() - 1;
        if idx != last {
            let entry = cache.remove(idx);
            cache.push(entry);
        }
        Some(cache[last].spans.clone())
    });
    if let Some(spans) = hit {
        return spans;
    }
    let theme = crate::tools::syntax_theme(p);
    let hl = rune_kit::syntax::Highlighter::builtin().highlight(Some(lang), code);
    let spans = match theme.color_spans_shared(&hl, 0) {
        Some(color) => CachedSpans::Color(color),
        None => CachedSpans::Full(Rc::from(theme.spans(&hl, 0))),
    };
    let entry = HighlightEntry { key, spans: spans.clone() };
    if entry.retained_bytes() <= HIGHLIGHT_CACHE_MAX_BYTES {
        HIGHLIGHT_CACHE.with(|cell| {
            let Ok(mut cache) = cell.try_borrow_mut() else { return };
            if let Some(idx) = cache.iter().position(|e| e.key == key) {
                cache.remove(idx);
            }
            cache.push(entry);
            let mut total: usize = cache.iter().map(HighlightEntry::retained_bytes).sum();
            while cache.len() > HIGHLIGHT_CACHE_CAP || (total > HIGHLIGHT_CACHE_MAX_BYTES && cache.len() > 1) {
                let evicted = cache.remove(0);
                total = total.saturating_sub(evicted.retained_bytes());
            }
        });
    }
    spans
}

pub(super) fn code_text(p: &Pal, key: String, code: &str, lang: &'static str, style: TextStyle) -> El {
    let trimmed = code.strip_suffix('\n').unwrap_or(code);
    let base = text(trimmed.to_owned()).key(key).font(style).color(p.text).dir(Direction::Ltr).wrap_anywhere();
    if trimmed.is_empty() || trimmed.len() > MAX_SYNTAX_BYTES {
        return base;
    }
    match cached_spans(p, trimmed, lang) {
        CachedSpans::Color(spans) => {
            if spans.is_empty() { base } else { base.color_spans_shared(spans) }
        }
        CachedSpans::Full(spans) => base.spans_shared(spans),
    }
}
