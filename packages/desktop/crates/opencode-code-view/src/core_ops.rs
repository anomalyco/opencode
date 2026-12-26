//! Safe `Copy` function-pointer table installed by the `workspace_code` WebAssembly chunk so
//! `workspace_diff` and `workspace_file` call shared helpers (`tabs`, `highlight`, `notes`,
//! `find_bar`, `look`, `scroll`, `spans`, `file::state`, `lang_for_path`, and `DiffState`)
//! indirectly without hoisting them into `shared.wasm`.
//!
//! Compiled strictly under `target_arch = "wasm32"` (`opencode-code-view` has no build-script
//! check-cfg for split web builds). Native builds call the underlying `*_impl` and submodule
//! functions directly. Only [`install_core_ops`] references [`build`]; every reader reads the
//! zero-initialized `OnceLock` (`Option<&'static CodeViewCoreOps>`) and returns a safe,
//! non-panicking fallback if invoked before installation.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use opencode_ui::palette::Pal;
use rune::{Color, ColorSpan, El, KeyEvent, SelectionChange, Span, TextEdit, TextStyle, Tx, el};
use rune_kit::ScrollBarStyle;
use rune_kit::diff::Side;
use rune_kit::line_selection::LineEvent;
use rune_kit::syntax::{Highlight, Paint, SyntaxTheme};

use crate::file::state::{CodeDocState, FileLineSelection};
use crate::find_bar::{self, FindBarOps, FindBarProps, FindKeyAction};
use crate::highlight::{
    self, ChunkQuery, FilePrewarm, HighlightChunk, RefreshOutcome, SessionKey, SessionLease,
};
use crate::notes::{self, LineRange};
use crate::{CHUNK_LINES, CodeLook, DiffTints, LINE_H, ScrollMetrics, TAB, look, scroll, spans, tabs};

type ExpandTabsFn = fn(&str, Vec<Span>) -> (String, Vec<Span>);
type ExpandTabsColorCowFn = for<'a> fn(&'a str, Vec<ColorSpan>) -> (Cow<'a, str>, Vec<ColorSpan>);
type ChunkEmptyFn = fn(usize, bool) -> Arc<HighlightChunk>;
type ChunkFromSourceFn =
    for<'a, 'b> fn(Option<&'a str>, &'b str, u32, u32) -> Arc<HighlightChunk>;
type LineHighlightsFn = fn(&HighlightChunk, usize) -> Vec<Highlight>;
type LineColorSpansFn =
    for<'a, 'b> fn(&'a HighlightChunk, usize, usize, &'b SyntaxTheme) -> Option<Rc<[ColorSpan]>>;
type UiChunkFn =
    for<'a, 'b> fn(ChunkQuery<'a>, &'b mut dyn FnMut() -> Arc<str>) -> Arc<HighlightChunk>;
type TryRefreshChunkFn = for<'a> fn(
    SessionKey,
    &'static str,
    u64,
    u32,
    u32,
    u32,
    Option<&'a HighlightChunk>,
) -> RefreshOutcome;
type RequestStepFn = fn(SessionKey, &'static str, u64, u32, Option<Arc<str>>, u32);
type PrewarmFileChunksFn =
    for<'a> fn(FilePrewarm<'a>) -> (Vec<(u32, Arc<HighlightChunk>)>, Option<SessionLease>);
type PrewarmDiffChunkFn = for<'a> fn(
    SessionKey,
    &'static str,
    u64,
    u32,
    u32,
    u32,
    &'a mut dyn FnMut() -> Arc<str>,
) -> Arc<HighlightChunk>;
type NotesDecodeSelectionFn = fn(&SelectionChange) -> Option<(usize, LineRange, bool)>;
type FindBarInnerFn = fn(&Pal, &FindBarProps<'_>, &dyn FindBarOps) -> El;
type CodeLookColorSpansFn = fn(
    &CodeLook,
    usize,
    &[(Range<usize>, Paint)],
    &[(Range<usize>, Color)],
    Option<(Color, Color)>,
) -> Option<Vec<ColorSpan>>;
type CodeLookChunkColorSpansFn =
    fn(&CodeLook, Option<&HighlightChunk>, usize, usize) -> Option<Rc<[ColorSpan]>>;
type CodeLookSpansFn = fn(
    &CodeLook,
    usize,
    &[(Range<usize>, Paint)],
    &[(Range<usize>, Color)],
    Option<(Color, Color)>,
) -> Vec<Span>;
type LayerSpansFn = fn(usize, &[(Range<usize>, Color)], &[(Range<usize>, Color)]) -> Vec<Span>;
type FileScrollToLineFn = fn(&mut CodeDocState, &str, u32, bool, &mut Tx);

#[derive(Clone, Copy)]
pub(crate) struct CodeViewCoreOps {
    visual_columns: fn(&str) -> u32,
    visual_and_wide_columns: fn(&str) -> (u32, u32),
    expand_tabs: ExpandTabsFn,
    expand_tabs_color_cow: ExpandTabsColorCowFn,
    chunk_empty: ChunkEmptyFn,
    chunk_from_source: ChunkFromSourceFn,
    line_highlights: LineHighlightsFn,
    line_color_spans: LineColorSpansFn,
    empty_color_spans: fn() -> Rc<[ColorSpan]>,
    remove_diff_doc: fn(u64),
    remove_file_doc: fn(u64),
    remove_if_content: fn(SessionKey, u64),
    remove_session: fn(SessionKey),
    has_any_diff_job: fn(u64, u64) -> bool,
    has_job_for: fn(SessionKey, u64) -> bool,
    queue_has_capacity: fn() -> bool,
    settled_epoch: fn() -> u64,
    worker_available: fn() -> bool,
    step_wasm_slice: fn() -> bool,
    ui_chunk: UiChunkFn,
    try_refresh_chunk: TryRefreshChunkFn,
    request_settle: RequestStepFn,
    request_recovery: RequestStepFn,
    prewarm_file_chunks: PrewarmFileChunksFn,
    prewarm_diff_chunk: PrewarmDiffChunkFn,
    notes_decode_selection: NotesDecodeSelectionFn,
    notes_text_key: fn(usize, Option<Side>, u32) -> String,
    notes_comment_bg: fn(&Pal) -> Color,
    notes_annotation_row: fn(&Pal, f32, Vec<El>) -> El,
    notes_annotation_slots: fn(Vec<El>) -> El,
    notes_plus_button_shell: fn(&Pal, f32, &str) -> El,
    find_bar_classify_key: fn(&KeyEvent, &Tx) -> FindKeyAction,
    find_bar_focus_input: fn(&mut TextEdit, &mut Tx),
    find_bar_inner: FindBarInnerFn,
    find_bar_over: fn(El, Option<El>) -> El,
    code_look_new: fn(&Pal) -> CodeLook,
    code_look_color_spans: CodeLookColorSpansFn,
    code_look_chunk_color_spans: CodeLookChunkColorSpansFn,
    code_look_spans: CodeLookSpansFn,
    scroll_gutter: fn(&ScrollBarStyle, &str, &str) -> f32,
    scroll_bar: fn(&Pal) -> ScrollBarStyle,
    scroll_metrics_seed: fn(&ScrollMetrics, &str, &str),
    scroll_metrics_on_view: fn(&ScrollMetrics, f32, f32, bool) -> bool,
    scroll_metrics_on_rows: fn(&ScrollMetrics, f32, f32, bool) -> bool,
    layer_spans: LayerSpansFn,
    file_step_loaded_text: fn(&mut CodeDocState, usize),
    file_retain_heights_prefix: fn(&CodeDocState, u32),
    file_mounted_range: fn(&CodeDocState) -> (u32, u32),
    file_bump_keys: fn(&mut CodeDocState),
    file_line: fn(&CodeDocState, u32) -> Option<&str>,
    file_selection: fn(&CodeDocState) -> Option<FileLineSelection>,
    file_step_lines: fn(&mut CodeDocState, LineEvent<u32>),
    file_line_gesture_active: fn(&CodeDocState) -> bool,
    file_scroll_to_line: FileScrollToLineFn,
    lang_for_path: fn(&str) -> Option<&'static str>,
    diff: diff::DiffCoreOps,
}

static CORE_OPS: OnceLock<CodeViewCoreOps> = OnceLock::new();

fn build() -> CodeViewCoreOps {
    CodeViewCoreOps {
        visual_columns: tabs::visual_columns_impl,
        visual_and_wide_columns: tabs::visual_and_wide_columns_impl,
        expand_tabs: tabs::expand_tabs_impl,
        expand_tabs_color_cow: tabs::expand_tabs_color_cow_impl,
        chunk_empty: highlight::raw::chunk_empty,
        chunk_from_source: highlight::raw::chunk_from_source,
        line_highlights: highlight::raw::line_highlights,
        line_color_spans: highlight::raw::line_color_spans,
        empty_color_spans: highlight::raw::empty_color_spans,
        remove_diff_doc: highlight::raw::remove_diff_doc,
        remove_file_doc: highlight::raw::remove_file_doc,
        remove_if_content: highlight::raw::remove_if_content,
        remove_session: highlight::raw::remove_session,
        has_any_diff_job: highlight::raw::has_any_diff_job,
        has_job_for: highlight::raw::has_job_for,
        queue_has_capacity: highlight::raw::queue_has_capacity,
        settled_epoch: highlight::raw::settled_epoch,
        worker_available: highlight::raw::worker_available,
        step_wasm_slice: highlight::raw::step_wasm_slice,
        ui_chunk: highlight::raw::ui_chunk,
        try_refresh_chunk: highlight::raw::try_refresh_chunk,
        request_settle: highlight::raw::request_settle,
        request_recovery: highlight::raw::request_recovery,
        prewarm_file_chunks: highlight::raw::prewarm_file_chunks,
        prewarm_diff_chunk: highlight::raw::prewarm_diff_chunk,
        notes_decode_selection: notes::decode_selection_impl,
        notes_text_key: notes::text_key_impl,
        notes_comment_bg: notes::comment_bg_impl,
        notes_annotation_row: notes::annotation_row_impl,
        notes_annotation_slots: notes::annotation_slots_impl,
        notes_plus_button_shell: notes::plus_button_shell_impl,
        find_bar_classify_key: find_bar::classify_find_key_impl,
        find_bar_focus_input: find_bar::focus_find_input_impl,
        find_bar_inner: find_bar::find_bar_inner_impl,
        find_bar_over: find_bar::over_impl,
        code_look_new: look::CodeLook::new_impl,
        code_look_color_spans: look::CodeLook::color_spans_impl,
        code_look_chunk_color_spans: look::CodeLook::chunk_color_spans_impl,
        code_look_spans: look::CodeLook::spans_impl,
        scroll_gutter: scroll::scroll_gutter_impl,
        scroll_bar: scroll::scroll_bar_impl,
        scroll_metrics_seed: ScrollMetrics::seed_from_layout_impl,
        scroll_metrics_on_view: ScrollMetrics::on_view_layout_impl,
        scroll_metrics_on_rows: ScrollMetrics::on_rows_layout_impl,
        layer_spans: spans::layer_spans_impl,
        file_step_loaded_text: CodeDocState::step_loaded_text_impl,
        file_retain_heights_prefix: CodeDocState::retain_heights_prefix_impl,
        file_mounted_range: CodeDocState::mounted_range_impl,
        file_bump_keys: CodeDocState::bump_keys_impl,
        file_line: CodeDocState::line_impl,
        file_selection: CodeDocState::selection_impl,
        file_step_lines: CodeDocState::step_lines_impl,
        file_line_gesture_active: CodeDocState::line_gesture_active_impl,
        file_scroll_to_line: CodeDocState::scroll_to_line_impl,
        lang_for_path: crate::lang_for_path,
        diff: diff::build(),
    }
}

/// Installs the `workspace_code`-owned core helper table (idempotent).
///
/// Must run before Frame 0 (and before diff/file hook installation) on unsplit `wasm32` builds,
/// and exclusively from inside the `workspace_code` chunk on split `wasm32` builds.
#[inline(never)]
pub fn install_core_ops() {
    CORE_OPS.get_or_init(build);
}

/// Returns `true` once [`install_core_ops`] has populated the core hook table.
#[inline]
pub fn has_core_ops() -> bool {
    CORE_OPS.get().is_some()
}

fn ascii_tab_columns(line: &str) -> u32 {
    let mut col = 0u32;
    for b in line.bytes() {
        col = col.saturating_add(if b == b'\t' { TAB - (col % TAB) } else { 1 });
    }
    col
}

pub(crate) fn visual_columns(line: &str) -> u32 {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.visual_columns)(line);
    }
    ascii_tab_columns(line)
}

pub(crate) fn visual_and_wide_columns(line: &str) -> (u32, u32) {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.visual_and_wide_columns)(line);
    }
    let n = ascii_tab_columns(line);
    (n, n)
}

pub(crate) fn expand_tabs(line: &str, spans: Vec<Span>) -> (String, Vec<Span>) {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.expand_tabs)(line, spans);
    }
    (line.to_owned(), spans)
}

pub(crate) fn expand_tabs_color_cow<'a>(
    line: &'a str,
    spans: Vec<ColorSpan>,
) -> (Cow<'a, str>, Vec<ColorSpan>) {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.expand_tabs_color_cow)(line, spans);
    }
    (Cow::Borrowed(line), spans)
}

pub(crate) fn chunk_empty(line_count: usize, pending: bool) -> Arc<HighlightChunk> {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.chunk_empty)(line_count, pending);
    }
    HighlightChunk::empty_unloaded()
}

pub(crate) fn chunk_from_source(
    lang: Option<&str>,
    src: &str,
    first: u32,
    last: u32,
) -> Arc<HighlightChunk> {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.chunk_from_source)(lang, src, first, last);
    }
    HighlightChunk::empty_unloaded()
}

pub(crate) fn line_highlights(chunk: &HighlightChunk, offset: usize) -> Vec<Highlight> {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.line_highlights)(chunk, offset);
    }
    Vec::new()
}

pub(crate) fn line_color_spans(
    chunk: &HighlightChunk,
    offset: usize,
    len: usize,
    syntax: &SyntaxTheme,
) -> Option<Rc<[ColorSpan]>> {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.line_color_spans)(chunk, offset, len, syntax);
    }
    Some(Rc::from([]))
}

pub(crate) fn empty_color_spans() -> Rc<[ColorSpan]> {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.empty_color_spans)();
    }
    Rc::from([])
}

pub(crate) fn remove_diff_doc(doc_id: u64) {
    if let Some(ops) = CORE_OPS.get() {
        (ops.remove_diff_doc)(doc_id);
    }
}

pub(crate) fn remove_file_doc(doc_id: u64) {
    if let Some(ops) = CORE_OPS.get() {
        (ops.remove_file_doc)(doc_id);
    }
}

pub(crate) fn remove_if_content(key: SessionKey, content_id: u64) {
    if let Some(ops) = CORE_OPS.get() {
        (ops.remove_if_content)(key, content_id);
    }
}

pub(crate) fn remove_session(key: SessionKey) {
    if let Some(ops) = CORE_OPS.get() {
        (ops.remove_session)(key);
    }
}

pub(crate) fn has_any_diff_job(doc: u64, content_id: u64) -> bool {
    CORE_OPS.get().is_some_and(|ops| (ops.has_any_diff_job)(doc, content_id))
}

pub(crate) fn has_job_for(key: SessionKey, content_id: u64) -> bool {
    CORE_OPS.get().is_some_and(|ops| (ops.has_job_for)(key, content_id))
}

pub(crate) fn queue_has_capacity() -> bool {
    CORE_OPS.get().is_some_and(|ops| (ops.queue_has_capacity)())
}

pub(crate) fn settled_epoch() -> u64 {
    CORE_OPS.get().map_or(0, |ops| (ops.settled_epoch)())
}

pub(crate) fn worker_available() -> bool {
    CORE_OPS.get().is_some_and(|ops| (ops.worker_available)())
}

pub fn step_wasm_slice() -> bool {
    CORE_OPS.get().is_some_and(|ops| (ops.step_wasm_slice)())
}

pub(crate) fn ui_chunk(
    query: ChunkQuery<'_>,
    build_source: &mut dyn FnMut() -> Arc<str>,
) -> Arc<HighlightChunk> {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.ui_chunk)(query, build_source);
    }
    HighlightChunk::empty_unloaded()
}

pub(crate) fn try_refresh_chunk(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    first: u32,
    last: u32,
    fallback: Option<&HighlightChunk>,
) -> RefreshOutcome {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.try_refresh_chunk)(key, lang, content_id, base_line, first, last, fallback);
    }
    RefreshOutcome::Evicted
}

pub(crate) fn request_settle(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    source: Option<Arc<str>>,
    last_line: u32,
) {
    if let Some(ops) = CORE_OPS.get() {
        (ops.request_settle)(key, lang, content_id, base_line, source, last_line);
    }
}

pub(crate) fn request_recovery(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    source: Option<Arc<str>>,
    last_line: u32,
) {
    if let Some(ops) = CORE_OPS.get() {
        (ops.request_recovery)(key, lang, content_id, base_line, source, last_line);
    }
}

pub(crate) fn prewarm_file_chunks(
    req: FilePrewarm<'_>,
) -> (Vec<(u32, Arc<HighlightChunk>)>, Option<SessionLease>) {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.prewarm_file_chunks)(req);
    }
    (Vec::new(), None)
}

pub(crate) fn prewarm_diff_chunk(
    key: SessionKey,
    lang: &'static str,
    content_id: u64,
    base_line: u32,
    first: u32,
    last: u32,
    build_source: &mut dyn FnMut() -> Arc<str>,
) -> Arc<HighlightChunk> {
    if let Some(ops) = CORE_OPS.get() {
        return (ops.prewarm_diff_chunk)(key, lang, content_id, base_line, first, last, build_source);
    }
    HighlightChunk::empty_unloaded()
}

#[cold]
#[inline(never)]
fn fallback_code_look(p: &Pal) -> CodeLook {
    let mono = TextStyle::new(13.0, 440.0).mono().lh(LINE_H);
    let label = TextStyle::new(12.5, 450.0).lh(18.0);
    let empty = DiffTints { line: p.code_bg, word: p.code_bg, word_text: p.text, number: p.faint, bar: p.faint };
    CodeLook {
        dark: p.dark,
        mono,
        mono_small: TextStyle::new(11.5, 400.0).mono().lh(16.0),
        label,
        label_med: label,
        adv: 0.6 * mono.size,
        bg: p.code_bg,
        header_bg: p.layer1,
        text: p.text,
        plain: p.text,
        muted: p.muted,
        faint: p.faint,
        border: p.border,
        border_muted: p.border_muted,
        hover: p.hover,
        add: empty,
        del: empty,
        empty_bg: p.code_bg,
        selected: p.hover,
        selected_number: p.accent,
        selection: p.selection,
        match_bg: p.warning,
        active_match_bg: p.warning,
        accent: p.info,
        syntax: SyntaxTheme::from_kit(&opencode_ui::palette::kit(p)),
        version: 0,
    }
}

pub(crate) fn notes_decode_selection(change: &SelectionChange) -> Option<(usize, LineRange, bool)> {
    CORE_OPS.get().and_then(|ops| (ops.notes_decode_selection)(change))
}
pub(crate) fn notes_text_key(file: usize, side: Option<Side>, line: u32) -> String {
    CORE_OPS.get().map_or_else(String::new, |ops| (ops.notes_text_key)(file, side, line))
}
pub(crate) fn notes_comment_bg(p: &Pal) -> Color {
    CORE_OPS.get().map_or(p.code_bg, |ops| (ops.notes_comment_bg)(p))
}
pub(crate) fn notes_annotation_row(p: &Pal, gutter_w: f32, items: Vec<El>) -> El {
    CORE_OPS.get().map_or_else(el, |ops| (ops.notes_annotation_row)(p, gutter_w, items))
}
pub(crate) fn notes_annotation_slots(items: Vec<El>) -> El {
    CORE_OPS.get().map_or_else(el, |ops| (ops.notes_annotation_slots)(items))
}
pub(crate) fn notes_plus_button_shell(p: &Pal, cell_w: f32, label: &str) -> El {
    CORE_OPS.get().map_or_else(el, |ops| (ops.notes_plus_button_shell)(p, cell_w, label))
}

pub(crate) fn find_bar_classify_key(ev: &KeyEvent, tx: &Tx) -> FindKeyAction {
    CORE_OPS.get().map_or(FindKeyAction::Ignore, |ops| (ops.find_bar_classify_key)(ev, tx))
}
pub(crate) fn find_bar_focus_input(edit: &mut TextEdit, tx: &mut Tx) {
    if let Some(ops) = CORE_OPS.get() { (ops.find_bar_focus_input)(edit, tx); }
}
pub(crate) fn find_bar_inner(p: &Pal, props: &FindBarProps<'_>, ops: &dyn FindBarOps) -> El {
    if let Some(table) = CORE_OPS.get() {
        return (table.find_bar_inner)(p, props, ops);
    }
    el()
}
pub(crate) fn find_bar_over(content: El, bar: Option<El>) -> El {
    match CORE_OPS.get() { Some(ops) => (ops.find_bar_over)(content, bar), None => content }
}

pub(crate) fn code_look_new(p: &Pal) -> CodeLook {
    CORE_OPS.get().map_or_else(|| fallback_code_look(p), |ops| (ops.code_look_new)(p))
}
pub(crate) fn code_look_color_spans(
    l: &CodeLook, len: usize, highlights: &[(Range<usize>, Paint)], bgs: &[(Range<usize>, Color)], word: Option<(Color, Color)>,
) -> Option<Vec<ColorSpan>> {
    CORE_OPS.get().and_then(|ops| (ops.code_look_color_spans)(l, len, highlights, bgs, word))
}
pub(crate) fn code_look_chunk_color_spans(
    l: &CodeLook, chunk: Option<&HighlightChunk>, offset: usize, len: usize,
) -> Option<Rc<[ColorSpan]>> {
    CORE_OPS.get().and_then(|ops| (ops.code_look_chunk_color_spans)(l, chunk, offset, len))
}
pub(crate) fn code_look_spans(
    l: &CodeLook, len: usize, highlights: &[(Range<usize>, Paint)], bgs: &[(Range<usize>, Color)], word: Option<(Color, Color)>,
) -> Vec<Span> {
    CORE_OPS.get().map_or_else(Vec::new, |ops| (ops.code_look_spans)(l, len, highlights, bgs, word))
}

pub(crate) fn scroll_gutter(bar: &ScrollBarStyle, viewport: &str, rows: &str) -> f32 {
    CORE_OPS.get().map_or(0.0, |ops| (ops.scroll_gutter)(bar, viewport, rows))
}
pub(crate) fn scroll_bar(p: &Pal) -> ScrollBarStyle {
    CORE_OPS.get().map_or_else(|| opencode_ui::palette::scroll_bar(p), |ops| (ops.scroll_bar)(p))
}
pub(crate) fn scroll_metrics_seed(m: &ScrollMetrics, viewport: &str, rows: &str) {
    if let Some(ops) = CORE_OPS.get() { (ops.scroll_metrics_seed)(m, viewport, rows); }
}
pub(crate) fn scroll_metrics_on_view(m: &ScrollMetrics, w: f32, h: f32, track_h: bool) -> bool {
    CORE_OPS.get().is_some_and(|ops| (ops.scroll_metrics_on_view)(m, w, h, track_h))
}
pub(crate) fn scroll_metrics_on_rows(m: &ScrollMetrics, w: f32, h: f32, track_h: bool) -> bool {
    CORE_OPS.get().is_some_and(|ops| (ops.scroll_metrics_on_rows)(m, w, h, track_h))
}

pub(crate) fn layer_spans(len: usize, syntax: &[(Range<usize>, Color)], bgs: &[(Range<usize>, Color)]) -> Vec<Span> {
    CORE_OPS.get().map_or_else(Vec::new, |ops| (ops.layer_spans)(len, syntax, bgs))
}

pub(crate) fn file_step_loaded_text(doc: &mut CodeDocState, size: usize) {
    if let Some(ops) = CORE_OPS.get() { (ops.file_step_loaded_text)(doc, size); }
}
pub(crate) fn file_retain_heights_prefix(doc: &CodeDocState, prefix: u32) {
    if let Some(ops) = CORE_OPS.get() { (ops.file_retain_heights_prefix)(doc, prefix); }
}
pub(crate) fn file_mounted_range(doc: &CodeDocState) -> (u32, u32) {
    CORE_OPS.get().map_or((1, CHUNK_LINES * 2), |ops| (ops.file_mounted_range)(doc))
}
pub(crate) fn file_bump_keys(doc: &mut CodeDocState) {
    if let Some(ops) = CORE_OPS.get() { (ops.file_bump_keys)(doc); }
}
pub(crate) fn file_line(doc: &CodeDocState, n: u32) -> Option<&str> {
    if let Some(ops) = CORE_OPS.get() { return (ops.file_line)(doc, n); }
    None
}
pub(crate) fn file_selection(doc: &CodeDocState) -> Option<FileLineSelection> {
    CORE_OPS.get().and_then(|ops| (ops.file_selection)(doc))
}
pub(crate) fn file_step_lines(doc: &mut CodeDocState, event: LineEvent<u32>) {
    if let Some(ops) = CORE_OPS.get() { (ops.file_step_lines)(doc, event); }
}
pub(crate) fn file_line_gesture_active(doc: &CodeDocState) -> bool {
    CORE_OPS.get().is_some_and(|ops| (ops.file_line_gesture_active)(doc))
}
pub(crate) fn file_scroll_to_line(doc: &mut CodeDocState, scroll_key: &str, line: u32, select: bool, tx: &mut Tx) {
    if let Some(ops) = CORE_OPS.get() { (ops.file_scroll_to_line)(doc, scroll_key, line, select, tx); }
}

pub(crate) fn lang_for_path(path: &str) -> Option<&'static str> {
    CORE_OPS.get().and_then(|ops| (ops.lang_for_path)(path))
}

/// Indirect `DiffState` queries and mutations populated strictly inside [`super::install_core_ops`].
pub(crate) mod diff {
    use std::ops::Range;
    use std::sync::Arc;

    use rune::Tx;
    use rune_kit::diff::{
        DiffMode, DiffRowMeta, DiffState, Expand, FileDiff, LineRange, LineRef, ProvidedHighlights, Side,
    };

    use super::CORE_OPS;

    #[derive(Clone, Copy)]
    pub(super) struct DiffCoreOps {
        files: fn(&DiffState) -> &[FileDiff],
        rev: fn(&DiffState) -> u64,
        keys_rev: fn(&DiffState) -> u64,
        row_count: fn(&DiffState) -> usize,
        visible_rows: fn(&DiffState) -> Range<usize>,
        sticky_file: fn(&DiffState) -> Option<usize>,
        only: fn(&DiffState) -> Option<usize>,
        mode: fn(&DiffState) -> DiffMode,
        wrap: fn(&DiffState) -> bool,
        collapsed: fn(&DiffState, usize) -> bool,
        can_expand: fn(&DiffState, usize) -> bool,
        hidden: fn(&DiffState, usize, usize) -> Option<u32>,
        single_column: fn(&DiffState, usize) -> Option<Side>,
        row_meta: fn(&DiffState, usize) -> Option<DiffRowMeta>,
        row_of_line: fn(&DiffState, usize, Side, u32) -> Option<usize>,
        is_file_monotonic: fn(&DiffState, usize) -> bool,
        line_text: fn(&DiffState, usize, LineRef) -> Option<&str>,
        line_highlights: fn(&DiffState, usize, LineRef, &str) -> ProvidedHighlights,
        selection: fn(&DiffState) -> Option<LineRange>,
        show_only: fn(&mut DiffState, Option<usize>),
        set_collapsed: fn(&mut DiffState, usize, bool),
        set_gaps_expanded: fn(&mut DiffState, bool),
        set_selection: fn(&mut DiffState, Option<LineRange>),
        invalidate_highlights: fn(&mut DiffState),
        scroll_to_file: fn(&mut DiffState, usize, &mut Tx),
        scroll_to_line: fn(&mut DiffState, usize, LineRef, &mut Tx),
        request_expand: fn(&mut DiffState, usize, usize, Expand) -> bool,
        request_expand_around: fn(&mut DiffState, usize, usize) -> bool,
        attach_file_text: fn(&mut DiffState, usize, Arc<str>) -> bool,
        detach_file_text: fn(&mut DiffState, usize) -> Option<Arc<str>>,
    }

    fn attach_file_text_impl(s: &mut DiffState, f: usize, text: Arc<str>) -> bool {
        s.attach_file_text(f, text)
    }

    pub(super) fn build() -> DiffCoreOps {
        DiffCoreOps {
            files: DiffState::files,
            rev: DiffState::rev,
            keys_rev: DiffState::keys_rev,
            row_count: DiffState::row_count,
            visible_rows: DiffState::visible_rows,
            sticky_file: DiffState::sticky_file,
            only: DiffState::only,
            mode: DiffState::mode,
            wrap: DiffState::wrap,
            collapsed: DiffState::collapsed,
            can_expand: DiffState::can_expand,
            hidden: DiffState::hidden,
            single_column: DiffState::single_column,
            row_meta: DiffState::row_meta,
            row_of_line: DiffState::row_of_line,
            is_file_monotonic: DiffState::is_file_monotonic,
            line_text: DiffState::line_text,
            line_highlights: DiffState::line_highlights,
            selection: DiffState::selection,
            show_only: DiffState::show_only,
            set_collapsed: DiffState::set_collapsed,
            set_gaps_expanded: DiffState::set_gaps_expanded,
            set_selection: DiffState::set_selection,
            invalidate_highlights: DiffState::invalidate_highlights,
            scroll_to_file: DiffState::scroll_to_file,
            scroll_to_line: DiffState::scroll_to_line,
            request_expand: DiffState::request_expand,
            request_expand_around: DiffState::request_expand_around,
            attach_file_text: attach_file_text_impl,
            detach_file_text: DiffState::detach_file_text,
        }
    }

    pub(crate) fn files(s: &DiffState) -> &[FileDiff] {
        if let Some(ops) = CORE_OPS.get() { return (ops.diff.files)(s); }
        &[]
    }
    pub(crate) fn rev(s: &DiffState) -> u64 { CORE_OPS.get().map_or(0, |ops| (ops.diff.rev)(s)) }
    pub(crate) fn keys_rev(s: &DiffState) -> u64 { CORE_OPS.get().map_or(0, |ops| (ops.diff.keys_rev)(s)) }
    pub(crate) fn row_count(s: &DiffState) -> usize { CORE_OPS.get().map_or(0, |ops| (ops.diff.row_count)(s)) }
    pub(crate) fn visible_rows(s: &DiffState) -> Range<usize> { CORE_OPS.get().map_or(0..0, |ops| (ops.diff.visible_rows)(s)) }
    pub(crate) fn sticky_file(s: &DiffState) -> Option<usize> { CORE_OPS.get().and_then(|ops| (ops.diff.sticky_file)(s)) }
    pub(crate) fn only(s: &DiffState) -> Option<usize> { CORE_OPS.get().and_then(|ops| (ops.diff.only)(s)) }
    pub(crate) fn mode(s: &DiffState) -> DiffMode { CORE_OPS.get().map_or(DiffMode::Unified, |ops| (ops.diff.mode)(s)) }
    pub(crate) fn wrap(s: &DiffState) -> bool { CORE_OPS.get().is_some_and(|ops| (ops.diff.wrap)(s)) }
    pub(crate) fn collapsed(s: &DiffState, f: usize) -> bool { CORE_OPS.get().is_some_and(|ops| (ops.diff.collapsed)(s, f)) }
    pub(crate) fn can_expand(s: &DiffState, f: usize) -> bool { CORE_OPS.get().is_some_and(|ops| (ops.diff.can_expand)(s, f)) }
    pub(crate) fn hidden(s: &DiffState, f: usize, g: usize) -> Option<u32> { CORE_OPS.get().and_then(|ops| (ops.diff.hidden)(s, f, g)) }
    pub(crate) fn single_column(s: &DiffState, f: usize) -> Option<Side> { CORE_OPS.get().and_then(|ops| (ops.diff.single_column)(s, f)) }
    pub(crate) fn row_meta(s: &DiffState, i: usize) -> Option<DiffRowMeta> { CORE_OPS.get().and_then(|ops| (ops.diff.row_meta)(s, i)) }
    pub(crate) fn row_of_line(s: &DiffState, f: usize, side: Side, line: u32) -> Option<usize> { CORE_OPS.get().and_then(|ops| (ops.diff.row_of_line)(s, f, side, line)) }
    pub(crate) fn is_file_monotonic(s: &DiffState, f: usize) -> bool { CORE_OPS.get().is_some_and(|ops| (ops.diff.is_file_monotonic)(s, f)) }
    pub(crate) fn line_text(s: &DiffState, f: usize, at: LineRef) -> Option<&str> {
        if let Some(ops) = CORE_OPS.get() { return (ops.diff.line_text)(s, f, at); }
        None
    }
    pub(crate) fn line_highlights(s: &DiffState, f: usize, at: LineRef, text: &str) -> ProvidedHighlights {
        CORE_OPS.get().map_or_else(ProvidedHighlights::default, |ops| (ops.diff.line_highlights)(s, f, at, text))
    }
    pub(crate) fn selection(s: &DiffState) -> Option<LineRange> { CORE_OPS.get().and_then(|ops| (ops.diff.selection)(s)) }
    pub(crate) fn show_only(s: &mut DiffState, f: Option<usize>) { if let Some(ops) = CORE_OPS.get() { (ops.diff.show_only)(s, f); } }
    pub(crate) fn set_collapsed(s: &mut DiffState, f: usize, c: bool) { if let Some(ops) = CORE_OPS.get() { (ops.diff.set_collapsed)(s, f, c); } }
    pub(crate) fn set_gaps_expanded(s: &mut DiffState, e: bool) { if let Some(ops) = CORE_OPS.get() { (ops.diff.set_gaps_expanded)(s, e); } }
    pub(crate) fn set_selection(s: &mut DiffState, sel: Option<LineRange>) { if let Some(ops) = CORE_OPS.get() { (ops.diff.set_selection)(s, sel); } }
    pub(crate) fn invalidate_highlights(s: &mut DiffState) { if let Some(ops) = CORE_OPS.get() { (ops.diff.invalidate_highlights)(s); } }
    pub(crate) fn scroll_to_file(s: &mut DiffState, f: usize, tx: &mut Tx) { if let Some(ops) = CORE_OPS.get() { (ops.diff.scroll_to_file)(s, f, tx); } }
    pub(crate) fn scroll_to_line(s: &mut DiffState, f: usize, at: LineRef, tx: &mut Tx) { if let Some(ops) = CORE_OPS.get() { (ops.diff.scroll_to_line)(s, f, at, tx); } }
    pub(crate) fn request_expand(s: &mut DiffState, f: usize, g: usize, how: Expand) -> bool { CORE_OPS.get().is_some_and(|ops| (ops.diff.request_expand)(s, f, g, how)) }
    pub(crate) fn request_expand_around(s: &mut DiffState, f: usize, g: usize) -> bool { CORE_OPS.get().is_some_and(|ops| (ops.diff.request_expand_around)(s, f, g)) }
    pub(crate) fn attach_file_text(s: &mut DiffState, f: usize, text: Arc<str>) -> bool { CORE_OPS.get().is_some_and(|ops| (ops.diff.attach_file_text)(s, f, text)) }
    pub(crate) fn detach_file_text(s: &mut DiffState, f: usize) -> Option<Arc<str>> { CORE_OPS.get().and_then(|ops| (ops.diff.detach_file_text)(s, f)) }
}
