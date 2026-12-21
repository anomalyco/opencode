//! Execute's View code sheet (`ExecuteDetails`): an Editor Sheet (`10 pt` corners, `38 pt` header)
//! that shows what the script returned first, as wrapped console output filling the sheet, with
//! `Code` and `Calls` folded below it. Text keeps its line breaks, an array of text gets one
//! numbered block per item, other JSON is indented and highlighted, and an error reads in red.
//! The header names the one call worth naming (the only one, or the one that failed, in red); the
//! only status it carries is a running ring. Each zone scrolls on its own, soft-wraps at the
//! sheet's width, and has a top-right hover-reveal copy icon and passive triple-click-to-copy.
//! Escape or a click outside closes it.

use std::cell::{Cell, RefCell};
use std::fmt::Write;
use std::rc::Rc;

use opencode_kit::model::{InternedToolName, Message, Part, ToolPart, ToolStatus};
use rune::{Cx, El, Key, KeyEvent, TextStyle, Tx};
use serde_json::Value;

use super::Call;
use super::log::Excerpt;
use crate::TimelineHost;
use crate::palette::Pal;
use crate::scroller::GUTTER as BAR_GUTTER;
use crate::style::CODE;

mod calls;
mod chrome;
mod lines;
mod tree;
mod zone;

use calls::NamedCall;
use chrome::{
    body_frame, close_button_face, code_content, code_spec, fold_face, folds, heights, result_content, result_spec, rule,
    sheet_frame, sheet_size,
};
use lines::{PreparedLines, wrapped_counts};
use tree::{TreeLine, build_tree};
use zone::SheetPal;

const RADIUS: f32 = 10.0;
const HEADER_H: f32 = 38.0;
const FOLD_H: f32 = 36.0;
const GUTTER_MIN_W: f32 = 36.0;
const LINE_H: f32 = 22.0;
const PAD_Y: f32 = 7.0;
const OVERSIZED_BANNER_H: f32 = 28.0;
const CODE_PL: f32 = 14.0;
const CODE_PR: f32 = 38.0;

const MAX_JSON_FORMAT_BYTES: usize = 256 * 1024;
const MAX_SYNTAX_BYTES: usize = 64 * 1024;
const MAX_SHAPED_LINE_BYTES: usize = 4096;
/// A string this long, or one with a line break, makes a JSON result read better laid out by
/// shape than as escaped JSON.
const TEXT_IN_JSON_CHARS: usize = 60;
const TITLE_FONT: TextStyle = TextStyle::new(13.5, 530.0).lh(18.0).tracking(-0.08);
const STATUS_FONT: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const CODE_FONT: TextStyle = CODE.lh(LINE_H);
const GUTTER_FONT: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(LINE_H);

/// The key in [`TimelineHost::expanded`] that holds the dialog open on call `id` of `session`.
pub fn key(session: &str, id: &str) -> String {
    format!("execute-details:{session}:{id}")
}

/// Extracts the call id from an Execute details disclosure key for `session` without allocating.
#[inline]
fn strip_key<'a>(k: &'a str, session: &str) -> Option<&'a str> {
    k.strip_prefix("execute-details:")?.strip_prefix(session)?.strip_prefix(':')
}

mod ops {
    use opencode_kit::model::Transcript;
    use rune::El;

    use super::zone::{SheetPal, ZoneContent, ZoneSpec, zone};
    use super::{NamedCall, calls, close_button_face, close_overlay, fold_row, on_close_press};
    use crate::TimelineHost;
    use crate::disclosure::Disclosures;
    use crate::palette::Pal;

    /// Lightweight state-only boundary for `is_open`, `on_key`, and closed-state `overlay`
    /// checks so the eager `main.wasm` path never emits the heavy UI `<S as DetailsOps>` vtable.
    pub(super) trait DetailsStateOps: 'static {
        fn active_session_id(&self) -> Option<&str>;
        fn expanded(&self) -> &Disclosures;
        fn expanded_mut(&mut self) -> &mut Disclosures;
        fn transcript_source_id(&self) -> u64;
        fn transcript_version(&self, session: &str) -> Option<u64>;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
    }

    const _: Option<&dyn DetailsStateOps> = None;

    impl<S: TimelineHost> DetailsStateOps for S {
        fn active_session_id(&self) -> Option<&str> { <S as TimelineHost>::active_session_id(self) }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn expanded_mut(&mut self) -> &mut Disclosures { <S as TimelineHost>::expanded_mut(self) }
        fn transcript_source_id(&self) -> u64 { <S as TimelineHost>::transcript_source_id(self) }
        fn transcript_version(&self, session: &str) -> Option<u64> {
            <S as TimelineHost>::transcript_version(self, session)
        }
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) {
            let _visited = <S as TimelineHost>::with_transcript(self, session, f);
        }
    }

    pub(super) trait DetailsOps: 'static {
        fn active_session_id(&self) -> Option<&str>;
        fn expanded(&self) -> &Disclosures;
        fn transcript_source_id(&self) -> u64;
        fn transcript_version(&self, session: &str) -> Option<u64>;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
        fn reduced_motion(&self) -> bool;
        fn close_button(&self, p: &Pal) -> El;
        fn zone(&self, p: &Pal, sp: &SheetPal, spec: ZoneSpec<'_>, content: ZoneContent<'_>) -> El;
        fn fold_row(&self, p: &Pal, sp: &SheetPal, key_label: (&'static str, &'static str), open: bool, toggle: String) -> El;
        fn calls_list(&self, p: &Pal, sp: &SheetPal, key_prefix: &str, list: &[NamedCall], max_h: f32) -> El;
        fn wrap_modal(&self, sheet: El) -> El;
    }

    const _: Option<&dyn DetailsOps> = None;

    impl<S: TimelineHost> DetailsOps for S {
        fn active_session_id(&self) -> Option<&str> { <S as TimelineHost>::active_session_id(self) }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn transcript_source_id(&self) -> u64 { <S as TimelineHost>::transcript_source_id(self) }
        fn transcript_version(&self, session: &str) -> Option<u64> {
            <S as TimelineHost>::transcript_version(self, session)
        }
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) {
            let _ = <S as TimelineHost>::with_transcript(self, session, f);
        }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn close_button(&self, p: &Pal) -> El { close_button_face(p).on_press(on_close_press::<S>) }
        fn zone(&self, p: &Pal, sp: &SheetPal, spec: ZoneSpec<'_>, content: ZoneContent<'_>) -> El {
            zone(self, p, sp, spec, content)
        }
        fn fold_row(&self, p: &Pal, sp: &SheetPal, (key, label): (&'static str, &'static str), open: bool, toggle: String) -> El {
            fold_row::<S>(p, sp, key, label, open, toggle)
        }
        fn calls_list(&self, p: &Pal, sp: &SheetPal, key_prefix: &str, list: &[NamedCall], max_h: f32) -> El {
            calls::list(self, p, sp, key_prefix, list, max_h)
        }
        fn wrap_modal(&self, sheet: El) -> El { sheet.modal(true, close_overlay::<S>) }
    }
}

/// Whether an Execute details sheet is currently mounted for the displayed session.
#[inline]
pub fn is_open<S: TimelineHost>(s: &S) -> bool { is_open_inner(s) }

#[inline(never)]
fn is_open_inner(s: &dyn ops::DetailsStateOps) -> bool {
    let Some(session) = s.active_session_id() else { return false };
    let expanded = s.expanded();
    if !expanded.has_open_prefix_parts("execute-details:", session, ":") { return false; }
    let mut ids = expanded.iter().filter_map(|k| strip_key(k, session));
    let Some(first) = ids.next() else { return false };
    let source = s.transcript_source_id();
    let version = s.transcript_version(session).filter(|_| source != 0);
    std::iter::once(first).chain(ids).any(|id| {
        if let Some(ver) = version
            && let Some(cached) = cached_has_call(source, session, ver, id)
        {
            return cached;
        }
        let mut found = false;
        s.visit_transcript(session, &mut |t| found = has_call(t, id));
        found
    })
}

/// Closes the open Execute sheet on unmodified Escape before session-level Escape handlers run.
#[inline]
pub fn on_key<S: TimelineHost>(s: &mut S, ev: &KeyEvent, _tx: &mut Tx) -> bool { on_key_inner(s, ev) }

#[inline(never)]
fn on_key_inner(s: &mut dyn ops::DetailsStateOps, ev: &KeyEvent) -> bool {
    if ev.key != Key::Escape || ev.mods.shift || ev.mods.ctrl || ev.mods.alt || ev.mods.cmd {
        return false;
    }
    if !s.expanded().has_open_prefix_parts("execute-details:", "", "") { return false; }
    let open = is_open_inner(s);
    let sid = s.active_session_id().map(str::to_owned);
    s.expanded_mut().retain_for(sid.as_deref(), |k| !k.starts_with("execute-details:"));
    open
}

/// What the dialog shows, read from the call.
struct Details {
    id: String,
    code: Rc<str>,
    output: String,
    error: Option<Rc<str>>,
    status: ToolStatus,
    /// The Code Mode calls the script made (`metadata.toolCalls`).
    calls: Vec<NamedCall>,
}

impl Details {
    fn heap_bytes(&self) -> usize {
        let base = self
            .id
            .capacity()
            .saturating_add(self.code.len())
            .saturating_add(self.output.capacity())
            .saturating_add(self.error.as_deref().map_or(0, str::len))
            .saturating_add(self.calls.capacity().saturating_mul(std::mem::size_of::<NamedCall>()));
        self.calls.iter().fold(base, |acc, call| acc.saturating_add(call.heap_bytes()))
    }
}

/// The result zone's content, from what the script returned.
enum Shown {
    /// Nothing returned (yet): the code takes the result's place.
    Nothing,
    /// `Details::error`, in red.
    Error(PreparedLines),
    Text(PreparedLines),
    Json { lines: PreparedLines, limit: usize },
    /// A top-level array's item indices number the gutter.
    Tree { raw: Rc<str>, lines: Rc<[TreeLine]> },
    Oversized { raw: Rc<str>, first: Rc<str>, last: Rc<str>, bytes: usize },
}

impl Shown {
    fn heap_bytes(&self, shared_error: Option<&Rc<str>>) -> usize {
        match self {
            Self::Nothing => 0,
            Self::Error(lines) => lines.heap_bytes(shared_error),
            Self::Text(lines) | Self::Json { lines, .. } => lines.heap_bytes(None),
            Self::Tree { raw, lines } => lines.iter().fold(
                raw.len().saturating_add(lines.len().saturating_mul(std::mem::size_of::<TreeLine>())),
                |acc, line| acc.saturating_add(line.heap_bytes()),
            ),
            Self::Oversized { raw, first, last, .. } => {
                raw.len().saturating_add(first.len()).saturating_add(last.len())
            }
        }
    }
}

#[derive(PartialEq, Eq)]
struct DetailsCacheKey {
    source: u64,
    session: String,
    transcript_version: u64,
    call_id: String,
    text_w_bits: u32,
    ch_bits: u32,
    gutter_ch_bits: u32,
    font_epoch: u64,
    web_syntax_gen: u64,
}

impl DetailsCacheKey {
    fn matches_slot(&self, source: u64, session: &str, id: &str, m: &Metrics, web_syntax_gen: u64) -> bool {
        self.source == source
            && self.text_w_bits == m.text_w.to_bits() && self.ch_bits == m.ch.to_bits()
            && self.gutter_ch_bits == m.gutter_ch.to_bits() && self.font_epoch == m.font_epoch
            && self.web_syntax_gen == web_syntax_gen && self.session == session && self.call_id == id
    }
}

/// Inline stamp of every [`ToolPart`] field read by [`build_details`] (zero decompression, no
/// pinned `ToolPayload` `Arc`). `ToolSummary`'s precomputed seeded XXH3 hashes cover raw `input`
/// and `(metadata, content_output, meta_output, error, ran)` on every rebuild, including `Running`.
#[derive(Clone, PartialEq, Eq)]
struct ToolContentStamp {
    status: ToolStatus, name: InternedToolName,
    input_hash: u64, metadata_hash: u64, output_len: usize,
    ran: Option<i64>, error_len: Option<usize>, meta_error: Option<bool>,
    has_content_output: bool, is_bg_placeholder: bool,
}

impl ToolContentStamp {
    fn from_tool(tool: &ToolPart) -> Self {
        let sum = tool.payload.summary();
        Self {
            status: tool.status.clone(), name: tool.name.clone(),
            input_hash: sum.input.input_hash, metadata_hash: sum.metadata_hash,
            output_len: tool.payload.output_len(&tool.status), ran: sum.ran(),
            error_len: sum.error().map(str::len), meta_error: sum.meta_error,
            has_content_output: tool.payload.has_content_output(), is_bg_placeholder: sum.is_bg_placeholder(),
        }
    }
}

/// Cached per-`(source, session, call_id, metrics, font_epoch, web_syntax_gen)` extraction of
/// `build_details`, keyed first by `transcript_version` and validated on version bumps by
/// [`ToolContentStamp`] so unrelated transcript deltas never decompress `ColdStr` or re-wrap text.
struct PreparedDetails {
    details: Details,
    shown: Shown,
    result_rows: usize,
    result_gutter_w: f32,
    result_cols: usize,
    code_lines: PreparedLines,
    code_rows: usize,
    code_gutter_w: f32,
    code_cols: usize,
}

/// Monospace columns that fit beside a `gutter_w` rail in `text_w` points of row width.
fn cols_at(text_w: f32, gutter_w: f32, ch: f32) -> usize {
    ((text_w - gutter_w) / ch).floor().max(20.0) as usize
}

/// Rail width for numbers up to `max`: `>= 36 pt`, wider for more digits.
fn gutter_for(max: usize, gutter_ch: f32) -> f32 {
    (12.0 + gutter_ch * max.to_string().len() as f32).max(GUTTER_MIN_W)
}

impl PreparedDetails {
    fn build(mut details: Details, text_w: f32, ch: f32, gutter_ch: f32) -> Self {
        let code_gutter_w = gutter_for(details.code.split('\n').count(), gutter_ch);
        let code_cols = cols_at(text_w, code_gutter_w, ch);
        let code_lines = PreparedLines::new(Rc::clone(&details.code), Some(code_cols));
        let code_rows = code_lines.row_count();
        let plain_cols = cols_at(text_w, 0.0, ch);
        let output = std::mem::take(&mut details.output);
        let (shown, result_rows, result_gutter_w) = match &details.error {
            Some(e) => {
                let lines = PreparedLines::new(Rc::clone(e), Some(plain_cols));
                let rows = lines.row_count();
                (Shown::Error(lines), rows, 0.0)
            }
            None if output.is_empty() => (Shown::Nothing, 0, 0.0),
            None => {
                let (result, rest) = sections(&output);
                let json = (result.len() <= MAX_JSON_FORMAT_BYTES && (result.starts_with('{') || result.starts_with('[')))
                    .then(|| serde_json::from_str::<Value>(result).ok())
                    .flatten();
                match json {
                    Some(v) if rest.is_none() && has_text(&v) => {
                        let items = v.as_array().map_or(0, Vec::len);
                        let gutter_w = if items > 0 { gutter_for(items - 1, gutter_ch) } else { 0.0 };
                        let lines = Rc::<[TreeLine]>::from(build_tree(&v, cols_at(text_w, gutter_w, ch)));
                        let rows = lines.len();
                        (Shown::Tree { raw: Rc::<str>::from(output), lines }, rows, gutter_w)
                    }
                    Some(v) => {
                        let pretty = serde_json::to_string_pretty(&v).unwrap_or_default();
                        let limit = pretty.len();
                        let text = match rest {
                            Some(r) => format!("{pretty}\n\n{r}"),
                            None => pretty,
                        };
                        let lines = PreparedLines::new(Rc::<str>::from(text), Some(plain_cols));
                        let rows = lines.row_count();
                        (Shown::Json { lines, limit }, rows, 0.0)
                    }
                    None => {
                        // A script that only logs has nothing before `Logs:`: the logs are the result.
                        let text = match rest {
                            Some(r) if result.is_empty() => r.to_owned(),
                            _ => output,
                        };
                        match Excerpt::new(&text) {
                            Excerpt::Whole(_) => {
                                let lines = PreparedLines::new(Rc::<str>::from(text), Some(plain_cols));
                                let rows = lines.row_count();
                                (Shown::Text(lines), rows, 0.0)
                            }
                            Excerpt::Ends { first, last, bytes } => {
                                let rows = wrapped_counts(first, Some(plain_cols)).1 + 1 + wrapped_counts(last, Some(plain_cols)).1;
                                let (first, last) = (Rc::<str>::from(first), Rc::<str>::from(last));
                                (Shown::Oversized { raw: Rc::<str>::from(text), first, last, bytes }, rows, 0.0)
                            }
                        }
                    }
                }
            }
        };
        let result_cols = cols_at(text_w, result_gutter_w, ch);
        Self { details, shown, result_rows, result_gutter_w, result_cols, code_lines, code_rows, code_gutter_w, code_cols }
    }

    /// The text the result zone's copy button copies, shared across frames without cloning.
    fn copy_text(&self) -> Rc<str> {
        match &self.shown {
            Shown::Nothing => Rc::<str>::from(""),
            Shown::Error(lines) | Shown::Text(lines) | Shown::Json { lines, .. } => lines.raw_rc(),
            Shown::Tree { raw, .. } | Shown::Oversized { raw, .. } => Rc::clone(raw),
        }
    }

    /// Cached wrapped-line data for the result zone when rendered through `build_lines`.
    fn result_lines(&self) -> Option<&PreparedLines> {
        match &self.shown {
            Shown::Error(lines) | Shown::Text(lines) | Shown::Json { lines, .. } => Some(lines),
            Shown::Nothing | Shown::Tree { .. } | Shown::Oversized { .. } => None,
        }
    }

    /// Approximate heap bytes retained by this entry (including its boxed `Rc<PreparedDetails>`
    /// payload), deduplicating `Rc<str>` buffers shared with `self.details`.
    fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.details.heap_bytes())
            .saturating_add(self.shown.heap_bytes(self.details.error.as_ref()))
            .saturating_add(self.code_lines.heap_bytes(Some(&self.details.code)))
    }
}

/// Whether a JSON result hides text: a string with a line break or longer than a short line.
fn has_text(v: &Value) -> bool {
    match v {
        Value::String(s) => s.contains('\n') || s.chars().count() > TEXT_IN_JSON_CHARS,
        Value::Array(a) => a.iter().any(has_text),
        Value::Object(o) => o.values().any(has_text),
        _ => false,
    }
}

struct DetailsCacheEntry {
    key: DetailsCacheKey,
    stamp: Option<ToolContentStamp>,
    prepared: Option<Rc<PreparedDetails>>,
}

thread_local! {
    static DETAILS_CACHE: RefCell<Option<DetailsCacheEntry>> = const { RefCell::new(None) };
    static DETAILS_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn clear_details_cache() {
    DETAILS_CACHE.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = None;
        }
    }).unwrap_or_default();
}

pub(super) fn clear_on_rest() {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    clear_on_rest_impl();
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split_bridge::clear_on_rest_hook();
}

fn clear_on_rest_impl() {
    clear_details_cache();
    chrome::clear_char_widths();
}

/// Approximate UI-thread heap bytes retained in `DETAILS_CACHE` (`CHAR_WIDTHS` is an inline `Copy`
/// `Cell<Option<CharWidths>>` with `0` heap bytes).
pub(super) fn cache_bytes() -> usize {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { cache_bytes_impl() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::cache_bytes() }
}

fn cache_bytes_impl() -> usize {
    DETAILS_CACHE
        .try_with(|cell| {
            let Ok(slot) = cell.try_borrow() else { return 0 };
            let Some(entry) = slot.as_ref() else { return 0 };
            entry
                .key
                .session
                .capacity()
                .saturating_add(entry.key.call_id.capacity())
                .saturating_add(entry.prepared.as_deref().map_or(0, PreparedDetails::heap_bytes))
        })
        .unwrap_or(0)
}

fn ensure_details_rest_hook() {
    DETAILS_REST_HOOK.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(clear_on_rest);
        }
    });
}

fn cached_has_call(source: u64, session: &str, transcript_version: u64, id: &str) -> Option<bool> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { cached_has_call_impl(source, session, transcript_version, id) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::cached_has_call(source, session, transcript_version, id) }
}

fn cached_has_call_impl(source: u64, session: &str, transcript_version: u64, id: &str) -> Option<bool> {
    DETAILS_CACHE.with(|cell| {
        let Ok(slot) = cell.try_borrow() else { return None };
        let entry = slot.as_ref()?;
        let matches = entry.key.source == source
            && entry.key.transcript_version == transcript_version
            && entry.key.session == session
            && entry.key.call_id == id;
        matches.then(|| entry.prepared.is_some())
    })
}

struct Metrics {
    text_w: f32,
    ch: f32,
    gutter_ch: f32,
    font_epoch: u64,
}

#[inline(never)]
fn resolve_prepared(s: &dyn ops::DetailsOps, session: &str, id: &str, m: &Metrics) -> Option<Rc<PreparedDetails>> {
    ensure_details_rest_hook();
    let web_syntax_gen = rune_kit::syntax::web_ready_generation();
    let source = s.transcript_source_id();
    let Some(transcript_version) = s.transcript_version(session).filter(|_| source != 0) else {
        let mut found = None;
        s.visit_transcript(session, &mut |t| found = find_tool(t, id).map(|tool| build_details(id, tool)));
        return found.map(|d| Rc::new(PreparedDetails::build(d, m.text_w, m.ch, m.gutter_ch)));
    };
    let mut hit = None;
    let prev = DETAILS_CACHE.with(|cell| {
        let Ok(slot) = cell.try_borrow() else { return None };
        let e = slot.as_ref().filter(|e| e.key.matches_slot(source, session, id, m, web_syntax_gen))?;
        if e.key.transcript_version == transcript_version { hit = Some(e.prepared.clone()); return None; }
        e.stamp.clone().zip(e.prepared.clone())
    });
    if let Some(cached) = hit { return cached; }
    let (mut unchanged, mut loaded) = (false, None);
    s.visit_transcript(session, &mut |t| {
        let Some(tool) = find_tool(t, id) else { (unchanged, loaded) = (false, None); return };
        let stamp = ToolContentStamp::from_tool(tool);
        if prev.as_ref().is_some_and(|(old, _)| *old == stamp) { (unchanged, loaded) = (true, None); }
        else { (unchanged, loaded) = (false, Some((stamp, build_details(id, tool)))); }
    });
    if unchanged && let Some((old_stamp, cached)) = prev {
        DETAILS_CACHE.with(|cell| if let Ok(mut slot) = cell.try_borrow_mut() && let Some(e) = slot.as_mut()
            && e.key.matches_slot(source, session, id, m, web_syntax_gen) && e.stamp.as_ref() == Some(&old_stamp)
        { e.key.transcript_version = transcript_version; });
        return Some(cached);
    }
    let (stamp, prepared) = match loaded {
        Some((stamp, d)) => (Some(stamp), Some(Rc::new(PreparedDetails::build(d, m.text_w, m.ch, m.gutter_ch)))),
        None => (None, None),
    };
    DETAILS_CACHE.with(|cell| if let Ok(mut slot) = cell.try_borrow_mut() {
        let key = DetailsCacheKey { source, session: session.to_owned(), transcript_version, call_id: id.to_owned(), text_w_bits: m.text_w.to_bits(), ch_bits: m.ch.to_bits(), gutter_ch_bits: m.gutter_ch.to_bits(), font_epoch: m.font_epoch, web_syntax_gen };
        *slot = Some(DetailsCacheEntry { key, stamp, prepared: prepared.clone() });
    });
    prepared
}

#[inline(never)]
fn close_overlay_inner(s: &mut dyn ops::DetailsStateOps) {
    let sid = s.active_session_id().map(str::to_owned);
    s.expanded_mut().retain_for(sid.as_deref(), |k| !k.starts_with("execute-details:"));
}

fn close_overlay<S: TimelineHost>(s: &mut S) { close_overlay_inner(s); }

fn on_close_press<S: TimelineHost>(s: &mut S, _tx: &mut Tx) { close_overlay_inner(s); }

/// The open dialog, over the whole window: a scrim, and the Editor Sheet dialog.
#[inline]
pub fn overlay<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { overlay_inner(s, p, &|| cx.layout_size("zoomed").or_else(|| cx.layout_size("window")).unwrap_or([1280.0, 820.0])) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::overlay(s, p, cx) }
}

#[inline(never)]
fn overlay_inner(s: &dyn ops::DetailsOps, p: &Pal, window_size: &dyn Fn() -> [f32; 2]) -> Vec<El> {
    let Some(session) = s.active_session_id() else {
        clear_details_cache();
        return Vec::new();
    };
    // Read `s.expanded()` and exit before `cx.layout_size`, font measurement, or `format!` while
    // the sheet is closed, keeping expansion reads intact for reactive hosts.
    let expanded = s.expanded();
    if !expanded.has_open_prefix_parts("execute-details:", session, ":") { clear_details_cache(); return Vec::new(); }
    let mut ids = expanded.iter().filter_map(|k| strip_key(k, session));
    let Some(first) = ids.next() else {
        clear_details_cache();
        return Vec::new();
    };
    let [win_w, win_h] = window_size();
    let size = sheet_size(win_w, win_h);
    let Some((id, prep)) = std::iter::once(first)
        .chain(ids)
        .find_map(|id| resolve_prepared(s, session, id, &size.metrics).map(|prep| (id, prep)))
    else {
        clear_details_cache();
        return Vec::new();
    };
    let d = &prep.details;
    let sp = SheetPal::new(p);

    let code_key = format!("execute-details-code:{session}:{id}");
    let calls_key = format!("execute-details-calls:{session}:{id}");
    let mut call_prefix = format!("execute-details-call:{session}:{id}:");
    let prefix_len = call_prefix.len();
    let f = folds(&prep, s.expanded().contains(&code_key), s.expanded().contains(&calls_key));
    let calls_natural = f.calls_open.then(|| {
        call_prefix.reserve(20);
        let natural = calls::natural_h(&d.calls, &mut |n| {
            call_prefix.truncate(prefix_len); write!(&mut call_prefix, "{n}").ok(); s.expanded().contains(&call_prefix)
        });
        call_prefix.truncate(prefix_len);
        natural
    });
    let h = heights(&prep, &size, &f, calls_natural);

    let close_btn = s.close_button(p);
    let mut body = body_frame(p, &sp, d, size.hairline, close_btn);

    if f.has_result {
        body = body.child(s.zone(p, &sp, result_spec(&prep, &size, &h), result_content(&prep, p, session, id)));
        if f.has_code {
            body = body
                .child(rule("code-rule", size.hairline, p))
                .child(s.fold_row(p, &sp, ("code-fold", opencode_i18n::t!("ui.tool.execute.code")), f.code_open, code_key));
        }
    }

    if f.code_open {
        body = body.child(rule("code-zone-rule", size.hairline, p)).child(s.zone(p, &sp, code_spec(&prep, &size, &h), code_content(d)));
    }

    if f.calls_row {
        body = body
            .child(rule("calls-rule", size.hairline, p))
            .child(s.fold_row(p, &sp, ("calls-fold", opencode_i18n::t!("rune.execute.calls")), f.calls_open, calls_key));
        if let Some(calls_h) = h.calls {
            body = body.child(rule("calls-list-rule", size.hairline, p)).child(s.calls_list(p, &sp, &call_prefix, &d.calls, calls_h));
        }
    }

    let (scrim, sheet) = sheet_frame(&sp, win_w, &size, s.reduced_motion(), body);
    vec![scrim, s.wrap_modal(sheet)]
}

/// A `Code` or `Calls` row toggling `toggle` in the reader's state. The section opens and shuts
/// at once, with no fade or layout motion.
fn fold_row<S: TimelineHost>(p: &Pal, sp: &SheetPal, key: &'static str, label: &'static str, open: bool, toggle: String) -> El {
    fold_face(p, sp, key, label, open).on_press(move |s: &mut S, tx: &mut Tx| {
        tx.instant();
        let expanded = s.expanded_mut();
        if !expanded.remove(&toggle) {
            expanded.insert(toggle.clone());
        }
    })
}
/// Splits `execute` output into the returned value and its trailing `Warnings:` / `Logs:`
/// sections (`packages/util/src/execute-output.ts`). A script that only logs has nothing before
/// `Logs:`, so a leading one counts too; leading `Warnings:` keep their label, being diagnostics
/// rather than output.
pub(super) fn sections(output: &str) -> (&str, Option<&str>) {
    if let Some(body) = output.strip_prefix("Logs:\n") {
        return ("", Some(body.trim()));
    }
    let split_at = output.find("\n\nWarnings:\n").into_iter().chain(output.find("\n\nLogs:\n")).min();
    match split_at {
        Some(at) => (&output[..at], Some(output[at..].trim())),
        None => (output, None),
    }
}

/// Pretty-prints compact JSON results from Code Mode `execute` output while preserving any
/// trailing `Warnings:` / `Logs:` section, returning the byte length of the JSON prefix when
/// valid JSON was formatted.
pub(super) fn format_execute_output(output: &str) -> (String, Option<usize>) {
    let (result, rest) = sections(output);
    let pretty = (result.starts_with('{') || result.starts_with('['))
        .then(|| serde_json::from_str::<Value>(result).ok())
        .flatten()
        .and_then(|v| serde_json::to_string_pretty(&v).ok());
    let json_len = pretty.as_ref().map(String::len);
    let head = pretty.as_deref().unwrap_or(result);
    let text = match rest {
        Some(r) if head.is_empty() => r.to_owned(),
        Some(r) => format!("{head}\n\n{r}"),
        None => head.to_owned(),
    };
    (text, json_len)
}

pub(super) fn assistant_parts(t: &opencode_kit::model::Transcript) -> impl Iterator<Item = &Part> {
    t.messages
        .iter()
        .filter_map(|m| match m {
            Message::Assistant(a) => Some(&a.parts),
            Message::Note { step, .. } => Some(&step.parts),
            _ => None,
        })
        .flatten()
}

fn assistant_parts_rev(t: &opencode_kit::model::Transcript) -> impl Iterator<Item = &Part> {
    t.messages
        .iter()
        .rev()
        .filter_map(|m| match m {
            Message::Assistant(a) => Some(&a.parts),
            Message::Note { step, .. } => Some(&step.parts),
            _ => None,
        })
        .flat_map(|parts| parts.iter().rev())
}

fn find_tool<'a>(t: &'a opencode_kit::model::Transcript, id: &str) -> Option<&'a ToolPart> {
    assistant_parts_rev(t).find_map(|part| match part {
        Part::Tool(tool) if &*tool.id == id => Some(tool.as_ref()),
        _ => None,
    })
}

fn has_call(t: &opencode_kit::model::Transcript, id: &str) -> bool { find_tool(t, id).is_some() }

/// Call `id` of the transcript, as the dialog shows it.
fn build_details(id: &str, tool: &ToolPart) -> Details {
    let norm = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n");
    let (status, payload) = (&tool.status, &tool.payload);
    let c = Call::from_payload(id, &tool.name, status, payload);
    let error = super::execute::error(&c).map(|e| Rc::<str>::from(norm(&e)));
    let output = if *status != ToolStatus::Completed || error.is_some() {
        String::new()
    } else {
        let t = norm(&super::plain::clean(&super::output(&c))).trim_end().to_owned();
        if t.is_empty() || t == "undefined" { String::new() } else { t }
    };
    let code = Rc::<str>::from(norm(payload.input()["code"].as_str().unwrap_or("")).trim_end());
    let calls = calls::parse(&payload.raw_metadata());
    Details { id: id.to_owned(), code, output, error, status: status.clone(), calls }
}
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge {
    use std::any::Any;
    use std::cell::Cell;
    use rune::{Cx, El, Tx};
    use super::{cache_bytes_impl, cached_has_call_impl, clear_details_cache, clear_on_rest_impl, close_overlay_inner, is_open_inner, overlay_inner};
    use crate::TimelineHost;
    use crate::diagram::{DetailsSplitBridge, LightboxLoadState, lightbox_state, request_lightbox_load, subscribe_lightbox_ready, unloaded_lightbox_overlay};
    use crate::palette::Pal;

    #[derive(Clone, Copy)]
    struct SplitHooks {
        #[allow(clippy::type_complexity)]
        overlay: fn(&dyn Any, &Pal, &dyn Fn() -> [f32; 2]) -> Vec<El>,
        clear_cache: fn(),
        clear_on_rest: fn(),
        cache_bytes: fn() -> usize,
        cached_has_call: fn(u64, &str, u64, &str) -> Option<bool>,
    }

    thread_local! {
        static HOOKS: Cell<Option<SplitHooks>> = const { Cell::new(None) };
        static WAS_OPEN: Cell<bool> = const { Cell::new(false) };
    }

    fn overlay_impl<S: TimelineHost>(h: &dyn Any, p: &Pal, ws: &dyn Fn() -> [f32; 2]) -> Vec<El> {
        h.downcast_ref::<S>().map_or_else(Vec::new, |s| overlay_inner(s, p, ws))
    }

    impl DetailsSplitBridge {
        #[doc(hidden)]
        pub fn install_for<S: TimelineHost>() {
            HOOKS.set(Some(SplitHooks {
                overlay: overlay_impl::<S>,
                clear_cache: clear_details_cache,
                clear_on_rest: clear_on_rest_impl,
                cache_bytes: cache_bytes_impl,
                cached_has_call: cached_has_call_impl,
            }));
        }
    }

    fn close_overlay_tx<S: TimelineHost>(s: &mut S, tx: &mut Tx) { close_overlay_inner(s); tx.instant(); }
    pub(super) fn clear_on_rest_hook() { if let Some(h) = HOOKS.get() { (h.clear_on_rest)(); } }
    pub(super) fn cache_bytes() -> usize { HOOKS.get().map_or(0, |h| (h.cache_bytes)()) }
    pub(super) fn cached_has_call(src: u64, sid: &str, ver: u64, id: &str) -> Option<bool> { HOOKS.get().and_then(|h| (h.cached_has_call)(src, sid, ver, id)) }

    pub(super) fn overlay<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
        if !is_open_inner(s) {
            if WAS_OPEN.replace(false) && let Some(h) = HOOKS.get() { (h.clear_cache)(); }
            return Vec::new();
        }
        subscribe_lightbox_ready();
        if let Some(h) = HOOKS.get() {
            WAS_OPEN.set(true);
            return (h.overlay)(s, p, &|| cx.layout_size("zoomed").or_else(|| cx.layout_size("window")).unwrap_or([1280.0, 820.0]));
        }
        if lightbox_state() == LightboxLoadState::Idle { request_lightbox_load(); }
        unloaded_lightbox_overlay(p, "tool-details-split", "tool details", close_overlay_tx::<S>)
    }
}
