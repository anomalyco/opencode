//! Safe `Copy` function-pointer table installed by the `workspace_code` WebAssembly chunk so
//! `workspace_diff` and `workspace_file` call shared tab-expansion and syntax-highlighting helpers
//! indirectly without hoisting them (or `tabs::COMBINING_MARKS` / `highlight::{pool,queue,worker}`)
//! into `shared.wasm`.
//!
//! Compiled strictly under `target_arch = "wasm32"` (`opencode-code-view` has no build-script
//! check-cfg for split web builds). Native builds call the underlying `*_impl` and submodule
//! functions directly. Only [`install_core_ops`] references [`build`]; every reader loads the
//! zero-initialized thread-local `Cell` and returns a safe, non-panicking fallback if invoked
//! before installation.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use rune::{ColorSpan, Span};
use rune_kit::syntax::{Highlight, SyntaxTheme};

use crate::TAB;
use crate::highlight::{
    self, ChunkQuery, FilePrewarm, HighlightChunk, RefreshOutcome, SessionKey, SessionLease,
};
use crate::tabs;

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
    ui_chunk: UiChunkFn,
    try_refresh_chunk: TryRefreshChunkFn,
    request_settle: RequestStepFn,
    request_recovery: RequestStepFn,
    prewarm_file_chunks: PrewarmFileChunksFn,
    prewarm_diff_chunk: PrewarmDiffChunkFn,
}

thread_local! {
    static CORE_OPS: Cell<Option<CodeViewCoreOps>> = const { Cell::new(None) };
}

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
        ui_chunk: highlight::raw::ui_chunk,
        try_refresh_chunk: highlight::raw::try_refresh_chunk,
        request_settle: highlight::raw::request_settle,
        request_recovery: highlight::raw::request_recovery,
        prewarm_file_chunks: highlight::raw::prewarm_file_chunks,
        prewarm_diff_chunk: highlight::raw::prewarm_diff_chunk,
    }
}

/// Installs the `workspace_code`-owned tab-expansion and syntax-highlighting table (idempotent).
///
/// Must run before Frame 0 (and before diff/file hook installation) on unsplit `wasm32` builds,
/// and exclusively from inside the `workspace_code` chunk on split `wasm32` builds.
#[inline(never)]
pub fn install_core_ops() {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(build()));
    }
}

/// Returns `true` once [`install_core_ops`] has populated the thread-local core hook table.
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
