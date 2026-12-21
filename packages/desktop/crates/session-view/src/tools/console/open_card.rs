//! Expanded and large-output console card rendering, syntax highlighting (`HIGHLIGHT_CACHE`),
//! `script_console`, `output_view_opt`, and copy-button `section` chrome.
//!
//! Inherits `#![forbid(unsafe_code)]` from `session_view`'s crate root. On split `wasm32`
//! (`all(target_arch = "wasm32", rune_wasm_split)`), `tools::console` dispatches here exclusively
//! through `tools::log::split_bridge` so unloaded Frame-0 builds retain zero static edges into
//! these helpers or `HIGHLIGHT_CACHE`.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use rune::{Color, El, GrowthSpec, Span, Tx, col, el, row, text};

use super::super::{details, diff, execute, plain, raw_output};
use super::{
    Call, CommandFold, ConsoleFold, Ctx, Display, OpenConsoleArgs, Part, Phase, RING,
    ScriptConsoleArgs, VIRTUAL_CHUNK_BYTES, console_shell, exceeds_inline_console, log, output,
    section_text, shell_notice, with_call,
};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{TOOL_CODE, readable};

const MAX_JSON_FORMAT_BYTES: usize = 256 * 1024;
const MAX_SYNTAX_BYTES: usize = 64 * 1024;
const VIRTUAL_CHUNK_LINES: usize = 4;

pub(in crate::tools) fn large_output_shell<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx<'_>,
    c: &Call<'_>,
    d: Display,
    out_len: usize,
) -> El {
    // Size and the recovery action are useful even while shut. Opening this card changes
    // only its two actual excerpts, never mounts another scrolling console or its chrome.
    let partial = c.summary().truncated || d.phase != Phase::Completed;
    let (session, id) = (cx.session.to_owned(), c.id.to_owned());
    let action = large_output_action_face(p, partial).on_press(move |s: &mut S, tx: &mut Tx| {
        if partial {
            if let Some(value) = raw_output(s, &session, &id) {
                tx.copy(value);
            }
        } else {
            s.save_tool_output(&session, &id, tx)
        }
    });
    let excerpt = d
        .mounted()
        .then(|| {
            large_output_excerpt(p, s.knobs(), &shell_notice::current_output(s, Some(cx.session), c), d.shutting)
        })
        .flatten();
    large_output_card(p, out_len, partial, action, excerpt)
}

#[inline(never)]
fn large_output_action_face(p: &Pal, partial: bool) -> El {
    let save = if partial { format!("{} · {}", opencode_i18n::t!("ui.message.copy"), opencode_i18n::t!("plugin.file.view.preview")) } else { opencode_i18n::t!("rune.scale.save").into() };
    row().key(if partial { "copy-preview" } else { "save-raw" }).role("button").label(save.clone())
        .focusable(true).focus_default(p).px(8.0).min_h(28.0).center().radius(6.0).fill(p.layer2).hover(p.hover)
        .child(text(save).font(crate::style::UI_MED).color(p.text))
}

#[inline(never)]
fn large_output_excerpt(p: &Pal, knobs: &rune_knobs::Knobs, out: &str, shutting: bool) -> Option<El> {
    let log::Excerpt::Ends { first, last, .. } = log::Excerpt::new(out) else { return None };
    let (head, tail) = (plain::clean(first), plain::clean(last));
    let excerpt = readable(p, rune::el::text_fmt(format_args!("{head}\n…\n{tail}")).font(TOOL_CODE).color(p.muted).wrap_anywhere()).key("excerpt").w_full().pt(4.0);
    // The size and its action stay; only the excerpt folds away, with top padding inside
    // the slot so a zero-height closing wrapper leaves no flex gap behind.
    Some(crate::disclosure::body_slot(crate::disclosure::reveal(knobs, excerpt), shutting))
}

#[inline(never)]
fn large_output_card(p: &Pal, out_len: usize, partial: bool, action: El, excerpt: Option<El>) -> El {
    let measure = format!("{}{} B", if partial { "≥ " } else { "" }, opencode_i18n::integer(out_len as i64));
    let label = opencode_i18n::t!("rune.scale.tooLarge", size = measure);
    let summary = row().key("size").w_full().gap(8.0).center_y().child(text(label).font(crate::style::UI).color(p.muted).wrap()).child(action);
    col().key("large-output").w_full().padding(12.0).fill(p.bg_base).child(summary).children(excerpt)
}

const HIGHLIGHT_CACHE_CAP: usize = 4;
const HIGHLIGHT_CACHE_MAX_BYTES: usize = 256 << 10;
const HIGHLIGHT_CACHE_MAINT_CAP: usize = 2;
const HIGHLIGHT_CACHE_MAINT_BYTES: usize = 128 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
struct HighlightKey {
    lang: &'static str,
    len: usize,
    hash_fx: u64,
    hash_sip: u64,
    theme_key: u64,
}

struct HighlightEntry {
    key: HighlightKey,
    spans: Rc<[Span]>,
}

impl HighlightEntry {
    fn retained_bytes(&self) -> usize {
        self.spans.len().saturating_mul(std::mem::size_of::<Span>())
    }
}

thread_local! {
    static HIGHLIGHT_CACHE: RefCell<Vec<HighlightEntry>> = const { RefCell::new(Vec::new()) };
    static HIGHLIGHT_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

pub(in crate::tools) fn highlight_cache_bytes() -> usize {
    HIGHLIGHT_CACHE.with(|cell| {
        cell.try_borrow()
            .map(|c| {
                c.capacity()
                    .saturating_mul(std::mem::size_of::<HighlightEntry>())
                    .saturating_add(c.iter().map(HighlightEntry::retained_bytes).sum::<usize>())
            })
            .unwrap_or(0)
    })
}

pub(in crate::tools) fn rest_trim(full_rest: bool) {
    HIGHLIGHT_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        if full_rest {
            cache.clear();
        } else {
            let mut total: usize = cache.iter().map(HighlightEntry::retained_bytes).sum();
            while cache.len() > HIGHLIGHT_CACHE_MAINT_CAP || total > HIGHLIGHT_CACHE_MAINT_BYTES {
                let evicted = cache.remove(0);
                total = total.saturating_sub(evicted.retained_bytes());
            }
        }
        cache.shrink_to_fit();
    });
}

fn ensure_highlight_rest_hook() {
    HIGHLIGHT_REST_HOOK.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(|| rest_trim(true));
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

fn cached_highlight_spans(p: &Pal, prefix: &str, lang: &'static str) -> Rc<[Span]> {
    ensure_highlight_rest_hook();
    let key = HighlightKey {
        lang,
        len: prefix.len(),
        hash_fx: {
            let mut h = rustc_hash::FxHasher::default();
            prefix.hash(&mut h);
            h.finish()
        },
        hash_sip: {
            let mut h = DefaultHasher::new();
            prefix.hash(&mut h);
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
        Some(Rc::clone(&cache[last].spans))
    });
    if let Some(spans) = hit {
        return spans;
    }
    let theme = diff::syntax(p);
    let hl = rune_kit::syntax::Highlighter::builtin().highlight(Some(lang), prefix);
    let spans: Rc<[Span]> = Rc::from(theme.spans(&hl, 0));
    let entry = HighlightEntry { key, spans: Rc::clone(&spans) };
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

fn chunk_ends(raw: &str) -> Vec<u32> {
    let mut ends = Vec::new();
    let mut start = 0usize;
    while start < raw.len() {
        let cut = raw.floor_char_boundary((start + VIRTUAL_CHUNK_BYTES).min(raw.len()));
        let part = &raw[start..cut];
        let mut lf = part.match_indices('\n').take(VIRTUAL_CHUNK_LINES).map(|(i, _)| i + 1);
        let n = lf
            .by_ref()
            .nth(VIRTUAL_CHUNK_LINES - 1)
            .or_else(|| (cut < raw.len()).then(|| part.rfind('\n').map(|i| i + 1)).flatten())
            .unwrap_or(part.len());
        let step = if n > 0 { n } else { raw.ceil_char_boundary(start + 1) - start };
        start += step;
        ends.push(start as u32);
    }
    ends
}

fn slice_chunk_spans(spans: &[Span], chunk_start: usize, shown_end: usize) -> Vec<Span> {
    if spans.is_empty() || chunk_start >= shown_end {
        return Vec::new();
    }
    let first = spans.partition_point(|sp| (sp.end as usize) <= chunk_start);
    let mut out = Vec::new();
    for sp in &spans[first..] {
        let s = sp.start as usize;
        if s >= shown_end {
            break;
        }
        let e = (sp.end as usize).min(shown_end);
        let a = s.max(chunk_start);
        if a < e {
            let mut shifted = sp.clone();
            shifted.start = (a - chunk_start) as u32;
            shifted.end = (e - chunk_start) as u32;
            out.push(shifted);
        }
    }
    out
}

#[inline(never)]
fn highlighted_chunk_row(pal: &Pal, text_rc: &str, ends: &[u32], spans: &[Span], i: usize) -> El {
    let begin = if i == 0 { 0 } else { ends[i - 1] as usize };
    let end = ends[i] as usize;
    let slice = &text_rc[begin..end];
    let shown = slice.strip_suffix('\n').unwrap_or(slice);
    let chunk_spans = slice_chunk_spans(spans, begin, begin + shown.len());
    let line = text(shown.to_owned()).font(TOOL_CODE).color(pal.text).spans(chunk_spans).wrap_anywhere();
    readable(pal, line).w_full().min_h(20.0)
}

fn highlighted_code<S: TimelineHost>(p: &Pal, raw: &str, lang: &'static str, limit: usize) -> El {
    if raw.len() > MAX_SYNTAX_BYTES {
        return log::visible::<S>(p, raw, TOOL_CODE, p.text, false, 20.0);
    }
    let trimmed = raw.strip_suffix('\n').unwrap_or(raw);
    let prefix = &trimmed[..trimmed.floor_char_boundary(limit.min(trimmed.len()))];
    let spans = cached_highlight_spans(p, prefix, lang);
    if !exceeds_inline_console(trimmed) {
        return text(trimmed.to_owned()).font(TOOL_CODE).color(p.text).spans_shared(spans).wrap_anywhere();
    }
    let ends: Rc<[u32]> = chunk_ends(trimmed).into();
    let row_count = ends.len();
    let text_rc: Rc<str> = Rc::from(trimmed);
    let pal = *p;
    col()
        .w_full()
        .key("code-rows")
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            row_count,
            20.0 * VIRTUAL_CHUNK_LINES as f32,
            |_: &S, i, emit| opencode_ui::virtual_key::emit_index_key("", i, emit),
            move |_: &S, i| highlighted_chunk_row(&pal, &text_rc, &ends, &spans, i),
        )
        .virtual_rows_version(())
        .virtual_rows_append_only()
        .virtual_overscan(0.5, 0.25)
}

fn command_words<S: TimelineHost>(f: CommandFold, p: &Pal, id: &str, cmd: &str, decorated: bool) -> El {
    let virtualized = exceeds_inline_console(cmd);
    let wrapped = || if virtualized {
        log::rows::<S>(p, cmd, TOOL_CODE, p.text, false, TOOL_CODE.line_px())
    } else {
        text(cmd.to_owned()).font(TOOL_CODE).color(p.text).wrap_anywhere()
    };
    let ink = if f.display.mounted() { wrapped() } else { CommandFold::collapsed_ink(p, cmd, virtualized) };
    let measure_node = (!f.display.open() && f.display.shutting).then(wrapped);
    f.wrap_words(p, id, ink, measure_node, virtualized, decorated)
}

pub(in crate::tools) fn open_console<S: TimelineHost>(s: &S, p: &Pal, args: OpenConsoleArgs<'_>) -> El {
    let mut stack = col().key("bash-body").w_full();
    let fold = args.command.map(|(_, d, _)| CommandFold::new(crate::disclosure::springing(s), s.knobs(), d));
    if let (Some((cmd, _, decorated)), Some(f)) = (args.command, fold) {
        // A shimmering Shell title has the ordinary label width. Its static
        // replacement uses a heavier font, so keep measuring that case.
        let bold = f.display.busy() && (s.reduced_motion() || s.software_decorative_reduced());
        let words = command_words::<S>(f, p, args.id, cmd, decorated || bold);
        let section = if f.display.mounted() {
            let (sess, cid) = (args.session.to_owned(), args.id.to_owned());
            let copy = move |s: &mut S| with_call(s, &sess, &cid, |c| c.summary().command().unwrap_or("").to_owned());
            section(s, p, args.id, Part { name: "command", fill: p.bg_base, label: opencode_i18n::t!("ui.message.copy"), rule: false }, words, copy)
        } else {
            col().key("command").w_full().child(section_text(p, words, 0.0))
        };
        stack = stack.child(section);
    }
    let fold = fold.map_or(ConsoleFold::Static, ConsoleFold::Command);
    output_console(s, p, args.session, args.id, (args.out, args.shared), stack, fold)
}

pub(in crate::tools) fn job_output<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx<'_>,
    c: &Call<'_>,
    d: Display,
) -> El {
    let stack = col().key("bash-body").w_full();
    output_console(s, p, cx.session, c.id, (&output(c), c.payload.output_arc(c.status)), stack, ConsoleFold::Job(d))
}

fn output_console<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, (out, shared): (&str, Option<Arc<str>>), mut stack: El, fold: ConsoleFold) -> El {
    if !out.is_empty() {
        // A line break that ends the output opens no empty line, as in a `pre`.
        let words = output_view_opt::<S>(p, session, Some(id), out, shared, true);
        let (sess, cid) = (session.to_owned(), id.to_owned());
        let copy = move |s: &mut S| with_call(s, &sess, &cid, |c| plain::clean(&shell_notice::current_output(s, Some(&sess), &c)).into_owned());
        let rule = matches!(fold, ConsoleFold::Command(_));
        let result = section(s, p, id, Part { name: "result", fill: p.layer1, label: opencode_i18n::t!("ui.message.copyOutput"), rule }, words, copy);
        stack = stack.child(if matches!(fold, ConsoleFold::Job(_)) { result.fill(Color::TRANSPARENT) } else { result });
    }
    console_shell(p, stack, fold, false)
}

pub(in crate::tools) fn script_console<S: TimelineHost>(
    s: &S,
    p: &Pal,
    args: ScriptConsoleArgs<'_>,
    copy_code: impl Fn(&mut S) -> Option<String> + 'static,
    copy_result: impl Fn(&mut S) -> Option<String> + 'static,
) -> El {
    let failed = matches!(args.result, Some((_, true)));
    let code = args.code.map(|src| {
        let words = highlighted_code::<S>(p, src, "js", src.len());
        section(s, p, args.notice_id, Part { name: "code", fill: p.bg_base, label: opencode_i18n::t!("ui.tool.execute.copyCode"), rule: failed }, words, copy_code)
    });
    let result = args.result.map(|(raw, is_error)| {
        let (fill, label, words) = if is_error {
            let tint = opencode_ui::palette::over(p.layer1, p.danger, if p.dark { 0.08 } else { 0.05 });
            let w = execute::report::<S>(p, raw);
            (tint, opencode_i18n::t!("ui.toolErrorCard.copyError"), w)
        } else {
            let (formatted, json_len) = if raw.len() <= MAX_JSON_FORMAT_BYTES {
                details::format_execute_output(raw)
            } else {
                (String::new(), None)
            };
            let shown = if formatted.is_empty() { raw } else { formatted.as_str() };
            let w = match json_len {
                Some(n) if shown.len() <= MAX_SYNTAX_BYTES => highlighted_code::<S>(p, shown, "json", n),
                _ => output_view_opt::<S>(p, args.session, args.call_id, shown, None, true),
            };
            (p.layer1, opencode_i18n::t!("ui.tool.execute.copyOutput"), w)
        };
        let part = Part { name: "result", fill, label, rule: !is_error && code.is_some() };
        section(s, p, args.notice_id, part, words, copy_result)
    });
    let stack = col().key("bash-body").w_full();
    let stack = if failed { stack.children(result).children(code) } else { stack.children(code).children(result) };
    console_shell(p, stack, ConsoleFold::Static, failed)
}

#[inline(never)]
fn save_raw_button_face(p: &Pal) -> El {
    let save = opencode_i18n::t!("rune.scale.save");
    row().key("save-raw").role("button").focusable(true).focus_default(p).label_static(save)
        .px(8.0).min_h(28.0).center().radius(6.0).fill(p.layer2).hover(p.hover)
        .child(text(save).font(crate::style::UI_MED).color(p.text))
}

#[inline(never)]
fn excerpt_card_frame(p: &Pal, bytes: usize, save_btn: Option<El>, body_el: El) -> El {
    let notice = opencode_i18n::t!("rune.scale.tooLarge", size = format!("{} B", opencode_i18n::integer(bytes as i64)));
    let head = row().w_full().gap(8.0).center_y().child(text(notice).font(crate::style::UI).color(p.muted).wrap()).children(save_btn);
    col().w_full().padding(12.0).radius(6.0).fill(p.bg_base).border(0.5, p.ring).gap(4.0).child(head).child(body_el)
}

pub(in crate::tools) fn output_view_opt<S: TimelineHost>(p: &Pal, session: &str, id: Option<&str>, raw: &str, shared: Option<Arc<str>>, shell: bool) -> El {
    let (font, ink, lh) = if shell { (TOOL_CODE, p.muted, 20.0) } else { (crate::style::MD, p.text, 22.4) };
    match log::Excerpt::new(raw) {
        log::Excerpt::Whole(t) => log::visible_shared::<S>(p, t, shared, font, ink, shell, lh),
        log::Excerpt::Ends { first, last, bytes } => {
            let save_btn = id.map(|id| {
                let (session, id) = (session.to_owned(), id.to_owned());
                save_raw_button_face(p).on_press(move |s: &mut S, tx: &mut Tx| s.save_tool_output(&session, &id, tx))
            });
            excerpt_card_frame(p, bytes, save_btn, log::visible::<S>(p, &format!("{first}\n…\n{last}"), font, ink, shell, lh))
        }
    }
}

#[inline(never)]
fn section_frame(p: &Pal, part: Part, words: El, button: El) -> El {
    let rule_h = if part.rule { crate::scroller::border_width(RING) } else { 0.0 };
    let backdrop = el().key("backdrop").absolute(-24.0, -4.0).size(52.0, 36.0).clip_fade_linear(24.0, 8.0, 0.0, 8.0).child(el().w_full().h_full().fill(part.fill));
    let holder = crate::style::hover_reveal(el().key("copy-holder").size(24.0, 24.0).pin(None, Some(4.0 + rule_h), Some(4.0), None)).child(backdrop).child(button);
    // `border-block-start: 0.5px` (`message-part.css:901`) takes one snapped device pixel above
    // `bash-pre`'s 10×12 pt padding (`timeline-next.css:745`, `opencode#67341`).
    let inset = section_text(p, words, rule_h);
    let mut sec = col().key(part.name).w_full().fill(part.fill).child(inset).child(holder);
    // `border-block-start: 0.5px solid border-base` (`message-part.css:901`): one whole device
    // pixel, drawn after the copy button's backdrop, which stops below it.
    if part.rule {
        sec = sec.child(el().key("rule").absolute(0.0, 0.0).w_full().h(rule_h).fill(p.border));
    }
    sec
}

/// One section of the console: its text on its fill, 12 pt in from each edge, and its copy
/// button 4 pt in from the top right. A backdrop of the section's fill sits behind the button,
/// fading out to its left, top and bottom, so text under it softens rather than being cut.
pub(super) fn section<S: TimelineHost>(
    s: &S, p: &Pal, id: &str, part: Part, words: El, copy: impl Fn(&mut S) -> Option<String> + 'static,
) -> El {
    let copy_key = format!("copy-tool-{id}-{}", part.name);
    let glyph = crate::copied::glyph(s, &copy_key, 14.0, p.icon_muted);
    let button = crate::copied::icon_button_with::<S>(
        p, "copy", copy_key.clone(), crate::copied::is_copied(s, &copy_key), part.label, true, glyph, copy,
    );
    section_frame(p, part, words, button)
}
