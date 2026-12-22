//! Inline syntax-highlighted code snippet host node (`ui.code`, contract 1.15).
//!
//! Highlights an inline string using `opencode_code_view` without requiring a workspace file or
//! `CodeDocument`, backed by an entry- and byte-bounded SipHash highlight cache and memoized row
//! subtrees.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use opencode_code_view::{CodeLook, HighlightChunk, LINE_H, SourceLines, lang_for_path};
use rune::memo::PairHasher;
use rune::{El, col, el, row, text};
use rune_psychoscript::NodeArgs;

use crate::App;
use crate::files::split::CodeNodeArgs;
use crate::palette::{Pal, pal};
use crate::plugin_host::cx;

const MAX_CACHE_ENTRIES: usize = 64;
const MAX_CACHE_BYTES: usize = 4 * 1024 * 1024;
const TRIM_CACHE_BYTES: usize = 512 * 1024;
const MAX_CACHE_ITEM_BYTES: usize = 256 * 1024;
const MAX_SNIPPET_LINES: u32 = 2_000;
const MAX_SNIPPET_BYTES: usize = 512 * 1024;
/// Domain tag (`b"plg_code"`) isolating `ui.code` row subtrees from sibling `rune::memo::cached` callers.
const ROWS_DIGEST_TAG: u64 = 0x706c_675f_636f_6465;

struct CachedSnippet {
    lang: Option<String>,
    source: SourceLines,
    chunk: Arc<HighlightChunk>,
    approx_bytes: usize,
    web_gen: u64,
}

#[derive(Default)]
struct SnippetCache {
    /// Keyed by a `RandomState`-seeded SipHash digest of `(content, lang)` inside a SipHash
    /// `HashMap`, verified against `lang`, `source.text()`, and browser fallback `web_gen` on hit.
    map: HashMap<u64, CachedSnippet>,
    order: VecDeque<u64>,
    total_bytes: usize,
}

impl SnippetCache {
    fn evict_one(&mut self) -> bool {
        let Some(evict) = self.order.pop_front() else { return false };
        if let Some(old) = self.map.remove(&evict) {
            self.total_bytes = self.total_bytes.saturating_sub(old.approx_bytes);
        }
        true
    }

    fn shrink_slack(&mut self) {
        if self.map.is_empty() {
            if self.map.capacity() > 0 {
                self.map.shrink_to_fit();
            }
            if self.order.capacity() > 0 {
                self.order.shrink_to_fit();
            }
        } else {
            if self.map.capacity() > self.map.len().saturating_mul(2).max(16) {
                self.map.shrink_to(self.map.len().max(8));
            }
            if self.order.capacity() > self.order.len().saturating_mul(2).max(16) {
                self.order.shrink_to(self.order.len().max(8));
            }
        }
    }

    fn trim(&mut self, max_bytes: usize) -> bool {
        let before = self.map.len();
        if max_bytes == 0 {
            self.map.clear();
            self.order.clear();
            self.total_bytes = 0;
        } else {
            while self.total_bytes > max_bytes && self.evict_one() {}
        }
        self.shrink_slack();
        self.map.len() != before
    }

    #[cfg(feature = "perf-monitor")]
    fn estimated_bytes(&self) -> usize {
        if self.map.is_empty() && self.map.capacity() == 0 && self.order.capacity() == 0 {
            return 0;
        }
        let table = self
            .map
            .capacity()
            .saturating_mul(std::mem::size_of::<u64>() + std::mem::size_of::<CachedSnippet>() + 1)
            .saturating_add(self.order.capacity().saturating_mul(std::mem::size_of::<u64>()));
        self.map.values().fold(table, |acc, item| {
            acc.saturating_add(item.source.estimated_bytes())
                .saturating_add(item.chunk.estimated_bytes())
                .saturating_add(item.lang.as_ref().map_or(0, String::capacity))
        })
    }

    fn get_or_build(&mut self, content: &str, lang: Option<&str>, web_gen: u64) -> (SourceLines, Arc<HighlightChunk>) {
        let key = self.map.hasher().hash_one((content, lang));
        if let Some(hit) = self.map.get(&key)
            && hit.lang.as_deref() == lang
            && hit.source.text() == content
            && (!hit.chunk.is_fallback_auto() || hit.web_gen == web_gen)
        {
            return (hit.source.clone(), Arc::clone(&hit.chunk));
        }
        let source = SourceLines::new(content);
        let total = source.len().clamp(1, MAX_SNIPPET_LINES);
        let chunk = HighlightChunk::from_source(lang, source.text(), 1, total);
        let approx_bytes = source.estimated_bytes().saturating_add(chunk.estimated_bytes()).max(256);
        if content.len() <= MAX_CACHE_ITEM_BYTES {
            if let Some(old) = self.map.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(old.approx_bytes);
                self.order.retain(|k| *k != key);
            }
            while (self.map.len() >= MAX_CACHE_ENTRIES || self.total_bytes + approx_bytes > MAX_CACHE_BYTES)
                && self.evict_one()
            {}
            self.order.push_back(key);
            self.total_bytes = self.total_bytes.saturating_add(approx_bytes);
            self.map.insert(
                key,
                CachedSnippet {
                    lang: lang.map(str::to_owned),
                    source: source.clone(),
                    chunk: Arc::clone(&chunk),
                    approx_bytes,
                    web_gen,
                },
            );
        }
        (source, chunk)
    }
}

thread_local! {
    static CACHE: RefCell<SnippetCache> = RefCell::new(SnippetCache::default());
}

/// Trims the UI-thread `ui.canvas` SVG path cache (`0 B` when `clear_all`, `256 KiB` otherwise)
/// and `ui.code` syntax-highlight cache (`0 B` when `clear_all`, `512 KiB` otherwise), shrinking
/// freed table slack.
pub(crate) fn trim_cache(clear_all: bool) -> bool {
    let canvas_pruned = super::canvas::trim_cache(clear_all);
    crate::files::split::code_node_trim_cache(clear_all) || canvas_pruned
}

pub(crate) fn trim_cache_impl(clear_all: bool) -> bool {
    let limit = if clear_all { 0 } else { TRIM_CACHE_BYTES };
    CACHE
        .try_with(|c| c.try_borrow_mut().is_ok_and(|mut cache| cache.trim(limit)))
        .unwrap_or(false)
}

/// Approximate UI-thread heap bytes retained by the `ui.code` highlight and `ui.canvas` SVG path
/// caches.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    crate::files::split::code_node_estimated_bytes().saturating_add(super::canvas::estimated_bytes())
}

#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes_impl() -> usize {
    CACHE
        .try_with(|c| c.try_borrow().map_or(0, |cache| cache.estimated_bytes()))
        .unwrap_or(0)
}

fn resolve_lang(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();
    if let Some(mapped) = lang_for_path(&format!("snippet.{lowered}")) {
        return Some(mapped.to_owned());
    }
    if let Some(mapped) = lang_for_path(&lowered) {
        return Some(mapped.to_owned());
    }
    Some(lowered)
}

/// Bounds raw input to `MAX_SNIPPET_LINES` lines and `MAX_SNIPPET_BYTES` bytes before allocating
/// `SourceLines`, preserving UTF-8 char boundaries.
fn cap_input(raw: &str) -> &str {
    let byte_capped = if raw.len() > MAX_SNIPPET_BYTES {
        let mut end = MAX_SNIPPET_BYTES;
        while end > 0 && !raw.is_char_boundary(end) {
            end -= 1;
        }
        &raw[..end]
    } else {
        raw
    };
    let mut newlines = 0u32;
    for (i, b) in byte_capped.bytes().enumerate() {
        if b == b'\n' {
            newlines += 1;
            if newlines >= MAX_SNIPPET_LINES {
                return &byte_capped[..i];
            }
        }
    }
    byte_capped
}

fn cache_key(content: &str, lang: Option<&str>) -> u64 {
    let mut h = DefaultHasher::new();
    content.hash(&mut h);
    lang.hash(&mut h);
    h.finish()
}

/// `ui.code({ content, language?, wrap?, lineNumbers?, maxLines? })`:
/// renders an inline syntax-highlighted code block using `opencode_code_view`.
pub(crate) fn node(a: &mut NodeArgs) -> Result<El, String> {
    let raw = a.string("content").or_else(|| a.content()).unwrap_or_default();
    let content = cap_input(raw);
    let language = a.string("language");
    let wrap = a.flag("wrap");
    let line_numbers = a.flag("lineNumbers");
    let max_lines = a.number("maxLines").and_then(|n| {
        (n.is_finite() && n >= 1.0).then(|| n.floor().min(f64::from(MAX_SNIPPET_LINES)) as u32)
    });
    let key = a.string("key").map(str::to_owned);
    let plugin = cx::rendering().unwrap_or_else(|| std::rc::Rc::from("plugin"));
    let pal: Pal = *pal(a.dark());
    let args = crate::files::split::CodeNodeArgs {
        content,
        language,
        wrap,
        line_numbers,
        max_lines,
        key: key.clone(),
        plugin: &plugin,
    };
    if let Some(el) = cx::with_app(|app| {
        if let Some(m) = crate::files::split::ready_module(app) {
            return Some((m.code_node_render)(&pal, args));
        }
        crate::files::split::request_load_from_render(app, true);
        None
    })
    .flatten()
    {
        return Ok(el);
    }
    let preview = match max_lines {
        Some(limit) if !wrap => content
            .match_indices('\n')
            .nth((limit as usize).saturating_sub(1))
            .map_or(content, |(idx, _)| &content[..idx]),
        _ => content,
    };
    let plain = text(preview.to_owned()).font(crate::view::CODE).color(pal.text);
    let plain = if wrap { plain.wrap_anywhere().w_full() } else { plain };
    let body = match max_lines {
        Some(limit) => col().w_full().max_h(limit as f32 * LINE_H).clip_soft(0.0).child(plain),
        None => col().w_full().child(plain),
    };
    let card = col()
        .w_full()
        .padding(10.0)
        .radius(6.0)
        .fill(pal.layer1)
        .border(0.5, pal.border_muted)
        .border_layout()
        .clip_rounded(6.0)
        .child(body);
    Ok(match key { Some(k) => card.key(k), None => card })
}

/// Whether `SourceLines::new(content).len().clamp(1, MAX_SNIPPET_LINES) > limit`, short-circuiting
/// at `limit` newlines without allocating.
fn exceeds_lines(content: &str, limit: u32) -> bool {
    if limit >= MAX_SNIPPET_LINES {
        return false;
    }
    let Some(idx) = limit.checked_sub(1) else { return true };
    let trimmed = content.strip_suffix('\n').unwrap_or(content);
    trimmed.bytes().filter(|&b| b == b'\n').nth(idx as usize).is_some()
}

/// 128-bit `RandomState`-seeded SipHash digest of every input read by [`build_rows`].
///
/// Window environment inputs (`dark`, scale, reduced motion, contrast, sRGB blend) and active
/// `Provided` values are mixed separately by `rune::memo::cached`.
fn rows_digest(pal: &Pal, args: &CodeNodeArgs<'_>, syntax_gen: u64) -> (u64, u64) {
    let mut h = PairHasher::new();
    ROWS_DIGEST_TAG.hash(&mut h);
    (pal.theme, pal.generation, pal.dark, pal.forced, pal.readable).hash(&mut h);
    let s = &pal.syntax;
    for c in [
        pal.faint, pal.diff_add, pal.diff_del, s.comment, s.string, s.keyword, s.primitive,
        s.property, s.ty, s.constant, s.punctuation, s.variable, s.parameter, s.info, s.operator,
        s.regexp,
    ] {
        [c.r, c.g, c.b, c.a].map(f32::to_bits).hash(&mut h);
    }
    (args.content, args.language, args.wrap, args.line_numbers, syntax_gen).hash(&mut h);
    h.finish128()
}

fn build_rows(pal: &Pal, args: &CodeNodeArgs<'_>, syntax_gen: u64) -> El {
    let lang = resolve_lang(args.language);
    let look = CodeLook::new(pal);
    let (source, chunk) = CACHE.with(|c| c.borrow_mut().get_or_build(args.content, lang.as_deref(), syntax_gen));
    let display_lines = source.len().clamp(1, MAX_SNIPPET_LINES);
    let digits = display_lines.ilog10() + 1;
    let gutter_w = if args.line_numbers { look.number_w(digits) } else { 0.0 };
    let mut rows = col().w_full().py(6.0);
    for line_no in 1..=display_lines {
        let raw_line = source.line(line_no).unwrap_or("");
        let code_text = if raw_line.is_empty() {
            text(" ").font(look.mono).color(look.plain)
        } else {
            let offset = (line_no - 1) as usize;
            let base = text(raw_line.to_owned()).font(look.mono).color(look.plain);
            if let Some(cspans) = look.chunk_color_spans(Some(chunk.as_ref()), offset, raw_line.len()) {
                if cspans.is_empty() { base } else { base.color_spans_shared(cspans) }
            } else {
                let hl = chunk.line_highlights(offset);
                let spans = look.spans(raw_line.len(), &hl, &[], None);
                if spans.is_empty() { base } else { base.spans(spans) }
            }
        };
        let code_text = if args.wrap { code_text.wrap_anywhere().grow(1.0).shrink().min_w(0.0) } else { code_text.single_line() };
        let mut line_row = row().w_full().min_h(LINE_H).pr(12.0).items_start();
        if args.line_numbers {
            line_row = line_row.child(row().w(gutter_w).h(LINE_H).pr(look.adv).justify_end().center_y().child(text(line_no.to_string()).font(look.mono).color(look.faint)));
        } else {
            line_row = line_row.pl(12.0);
        }
        rows = rows.child(line_row.child(code_text));
    }
    rows
}

pub(crate) fn render_impl(pal: &Pal, args: CodeNodeArgs<'_>) -> El {
    let syntax_gen = if args.language.is_some_and(|l| !l.trim().is_empty()) {
        rune_kit::syntax::web_ready_generation()
    } else {
        0
    };
    // Memoize only the pure `rows` subtree so the outer `scroller` (which tracks native overflow
    // gutter state) and `card` (which carries `args.key` and host-node props) stay outside the
    // memo placeholder.
    let rows = rune::memo::cached(rows_digest(pal, &args, syntax_gen), || build_rows(pal, &args, syntax_gen));
    let make_scroll_id = || match args.key.as_deref() {
        Some(k) => format!("plugin-code-{}-{k}", args.plugin),
        None => {
            let lang = resolve_lang(args.language);
            let ckey = cache_key(args.content, lang.as_deref());
            format!("plugin-code-{}-{ckey:x}", args.plugin)
        }
    };
    let body = match args.max_lines {
        Some(limit) if args.wrap || exceeds_lines(args.content, limit) => {
            let max_h = limit as f32 * LINE_H + 12.0;
            let vp = if args.wrap { col().w_full().max_h(max_h) } else { col().w_full().max_h(max_h).scroll_xy() };
            session_view::scroller::scroller(make_scroll_id()).build::<App>(pal, vp, rows)
        }
        _ if !args.wrap => el().key(make_scroll_id()).w_full().scroll_x().child(rows),
        _ => rows,
    };
    let card = col().w_full().radius(6.0).fill(pal.code_bg).border(0.5, pal.border_muted).border_layout().clip_rounded(6.0).child(body);
    match args.key { Some(k) => card.key(k), None => card }
}
