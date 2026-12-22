//! Secondary `workspace_markdown_tall` hook bridge (`tables` row virtualization and tall `fences`
//! band rendering/syntax cache), isolated behind `TallMarkdownHooks` so ordinary Markdown files
//! never pull `TablePlan` or `FenceSyntaxCache` into `workspace_markdown.wasm`.
//!
//! `TallHostOps` is populated by `workspace_markdown` inside [`super::install_for`] so
//! `workspace_markdown_tall` reaches `configure_markdown_slice`, `MD_VIRTUAL_CACHE` budget
//! trimming, `MATH_GEN`, fence markers, and copy closures indirectly without hoisting them into
//! `shared.wasm`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::mem::take;
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use rune::{Direction, El, Waker, el};
use rune_kit::Markdown;

use super::{HOOKS, bump_ready_gen, subscribe_ready};
use crate::markdown::MdView;
use crate::markdown::index::fences::{FenceSyntaxCache, SplitFenceKind, SplitFenceMeta};
use crate::markdown::index::{RowEntry, VirtualDoc};
use crate::markdown::tables::{SplitTableMeta, TablePlanCache};

const MAX_DEFERRED_DOCS: usize = 64;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum TallState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed,
}

pub(in crate::markdown) struct TrySplitTableCall<'a> {
    pub src: &'a str,
    pub src_range: Range<usize>,
    pub body_rows: usize,
    pub top_margin: f32,
    pub flags: u8,
    pub counters: (u32, u32, u32),
}

pub(in crate::markdown) struct TrySplitFenceCall<'a> {
    pub src: &'a str,
    pub src_range: Range<usize>,
    pub kind: SplitFenceKind,
    pub top_margin: f32,
    pub flags: u8,
    pub fence_flag: u8,
    pub counters: (u32, u32, u32),
}

pub(in crate::markdown) struct TablePieceCall<'a> {
    pub p: &'a Pal,
    pub read_w: f32,
    pub sid: &'a str,
    pub path: &'a str,
    pub base: &'a Rc<str>,
    pub found: &'a Rc<HashSet<String>>,
    pub layout_stamp: u64,
    pub vdoc: &'a VirtualDoc,
    pub body: &'a str,
    pub find_view: Option<&'a MdView>,
    pub table_idx: u16,
    pub ordinal: u32,
}

pub(in crate::markdown) struct FencePieceRenderCall<'a> {
    pub p: &'a Pal,
    pub sid: &'a str,
    pub path: &'a str,
    pub vdoc: &'a Rc<VirtualDoc>,
    pub body: &'a str,
    pub row_meta: RowEntry,
    pub find_view: Option<&'a MdView>,
    pub match_range: Range<usize>,
    pub active_in_row: Option<usize>,
    pub waker: Option<&'a Waker>,
    pub fence_idx: u16,
    pub ordinal: u32,
}

pub(in crate::markdown) struct ConfigureSliceCall<'a> {
    pub p: &'a Pal,
    pub read_w: f32,
    pub sid: &'a str,
    pub path: &'a str,
    pub base: &'a Rc<str>,
    pub found: &'a Rc<HashSet<String>>,
    pub highlights: Vec<(Vec<Range<usize>>, rune_kit::Highlight)>,
    pub inherited_dir: Option<Direction>,
}

#[derive(Clone, Copy)]
pub(super) struct TallHostOps {
    pub configure_slice: fn(Markdown, ConfigureSliceCall<'_>) -> Markdown,
    pub enforce_budget: fn(),
    pub evict_all: fn(),
    pub math_gen_tracked: fn() -> u64,
    pub fence_open: fn(&str) -> Option<(u8, usize)>,
    pub is_fence_close: fn(&str, u8, usize) -> bool,
    pub wire_fence_copy: fn(El, &str, &str, &Rc<VirtualDoc>, Range<usize>) -> El,
}

type TrySplitTableFn = fn(TrySplitTableCall<'_>, &mut Vec<SplitTableMeta>, &mut Vec<RowEntry>) -> bool;
type TrySplitFenceFn = fn(TrySplitFenceCall<'_>, &mut Vec<SplitFenceMeta>, &mut Vec<RowEntry>) -> bool;

#[derive(Clone, Copy)]
struct TallMarkdownHooks {
    try_push_split_table: TrySplitTableFn,
    try_push_split_fence: TrySplitFenceFn,
    render_table_piece: fn(&RefCell<TablePlanCache>, TablePieceCall<'_>) -> El,
    render_fence_piece: fn(&RefCell<FenceSyntaxCache>, FencePieceRenderCall<'_>) -> El,
    estimate_table_piece: fn(u64, u16, u32, u64, f32) -> Option<f32>,
    table_cache_is_empty: fn(u64) -> bool,
    table_cache_bytes: fn(u64) -> usize,
    drop_table_cache: fn(u64),
    fence_cache_is_empty: fn(u64) -> bool,
    fence_cache_bytes: fn(u64, bool) -> usize,
    fence_cache_band_state: fn(u64, u16, u32) -> (u8, u64),
    fence_cache_has_pending: fn(u64) -> bool,
    fence_cache_step_pending: fn(u64) -> (bool, bool),
    drop_fence_cache: fn(u64),
}

thread_local! {
    static TALL_HOOKS: Cell<Option<TallMarkdownHooks>> = const { Cell::new(None) };
    static TALL_HOST_OPS: Cell<Option<TallHostOps>> = const { Cell::new(None) };
    static TALL_STATE: Cell<TallState> = const { Cell::new(TallState::Idle) };
    static TALL_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static TALL_LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static TALL_DEFER_TICK: Cell<u64> = const { Cell::new(0) };
    static TALL_ACTIVE_BASE: Cell<Option<u64>> = const { Cell::new(None) };
    static TALL_DEFERRED_OVERFLOWED: Cell<bool> = const { Cell::new(false) };
    static TALL_DEFERRED_DOCS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

pub(super) struct DeferScope(Option<u64>);

impl Drop for DeferScope {
    fn drop(&mut self) {
        let _ok = TALL_ACTIVE_BASE.try_with(|cell| cell.set(self.0));
    }
}

pub(super) fn enter_defer_scope(before: u64) -> DeferScope {
    DeferScope(TALL_ACTIVE_BASE.replace(Some(before)))
}

pub(super) fn install_host_ops(ops: TallHostOps) {
    if TALL_HOST_OPS.get().is_none() {
        TALL_HOST_OPS.set(Some(ops));
    }
}

#[inline]
pub(super) fn is_ready() -> bool {
    TALL_HOOKS.get().is_some()
}

#[inline]
pub(super) fn defer_tick() -> u64 {
    TALL_DEFER_TICK.get()
}

/// Returns `true` once `workspace_markdown_tall` is installed or settled failed (`SilentSettle`).
#[inline]
pub fn is_tall_settled() -> bool {
    TALL_HOOKS.get().is_some() || matches!(TALL_STATE.get(), TallState::Ready | TallState::Failed)
}

/// Registers the host wake callback used to schedule `workspace_markdown_tall` loads.
pub fn register_tall_wake(wake: fn()) {
    if !is_tall_settled() {
        TALL_WAKE.set(Some(wake));
    }
}

#[inline] pub fn has_tall_request() -> bool { TALL_LOAD_REQ.get() }
#[inline] pub fn take_tall_request() -> bool { TALL_LOAD_REQ.replace(false) }

pub fn mark_tall_loading() {
    if TALL_STATE.get() == TallState::Idle {
        TALL_STATE.set(TallState::Loading);
    }
}

/// Marks `workspace_markdown_tall` terminally failed so tall blocks stay unsplit without retrying.
pub fn mark_tall_failed() {
    if TALL_HOOKS.get().is_some() { return; }
    TALL_LOAD_REQ.set(false);
    TALL_WAKE.set(None);
    TALL_STATE.set(TallState::Failed);
    TALL_DEFERRED_OVERFLOWED.set(false);
    let _cleared = TALL_DEFERRED_DOCS.try_with(|cell| {
        if let Ok(mut list) = cell.try_borrow_mut() {
            let _dropped = take(&mut *list);
        }
    });
}

fn drain_deferred_docs() -> bool {
    let overflowed = TALL_DEFERRED_OVERFLOWED.try_with(|c| c.replace(false)).unwrap_or(false);
    let docs = TALL_DEFERRED_DOCS
        .try_with(|cell| cell.try_borrow_mut().map(|mut l| take(&mut *l)).unwrap_or_default())
        .unwrap_or_default();
    if overflowed {
        if let Some(ops) = TALL_HOST_OPS.try_with(Cell::get).ok().flatten() {
            (ops.evict_all)();
        }
        return true;
    }
    let had = !docs.is_empty();
    if had && let Some(h) = HOOKS.try_with(Cell::get).ok().flatten() {
        for (sid, path) in docs {
            (h.evict_doc)(&sid, &path);
        }
    }
    had
}

/// Clears pending tall-chunk requests and evicts deferred unsplit plans on window close.
pub fn reset_tall_on_close() {
    TALL_LOAD_REQ.set(false);
    TALL_WAKE.set(None);
    if !is_tall_settled() {
        TALL_STATE.set(TallState::Idle);
        let _evicted = drain_deferred_docs();
    }
}

/// Installs the live `TallMarkdownHooks` table (idempotent) and evicts cached plans that skipped
/// tall table/fence splitting while unloaded. Returns `true` when any deferred plan was evicted.
#[inline(never)]
pub fn install_tall() -> bool {
    if TALL_HOOKS.get().is_none() {
        TALL_HOOKS.set(Some(tall_cold::build()));
    }
    TALL_LOAD_REQ.set(false);
    TALL_WAKE.set(None);
    TALL_STATE.set(TallState::Ready);
    let deferred = drain_deferred_docs();
    if deferred {
        bump_ready_gen();
    }
    deferred
}

fn request_load() {
    if TALL_STATE.get() == TallState::Idle
        && !TALL_LOAD_REQ.replace(true)
        && let Some(wake) = TALL_WAKE.get()
    {
        wake();
    }
}

fn note_deferred() {
    let _ok = TALL_STATE.try_with(|state| {
        if state.get() == TallState::Failed || TALL_HOOKS.get().is_some() { return; }
        TALL_DEFER_TICK.set(TALL_DEFER_TICK.get().wrapping_add(1));
        request_load();
    });
}

#[inline(never)]
pub(super) fn record_deferred_doc(sid: &str, path: &str) {
    if TALL_STATE.get() == TallState::Failed || TALL_HOOKS.get().is_some() { return; }
    if TALL_DEFERRED_OVERFLOWED.get() {
        request_load();
        return;
    }
    let _ok = TALL_DEFERRED_DOCS.try_with(|cell| {
        let Ok(mut list) = cell.try_borrow_mut() else {
            TALL_DEFERRED_OVERFLOWED.set(true);
            return;
        };
        if let Some(pos) = list.iter().position(|(s, p)| s == sid && p == path) {
            let item = list.remove(pos);
            list.push(item);
            return;
        }
        if list.len() >= MAX_DEFERRED_DOCS {
            TALL_DEFERRED_OVERFLOWED.set(true);
            let _dropped = take(&mut *list);
            return;
        }
        list.push((sid.to_owned(), path.to_owned()));
    });
    request_load();
}

pub(super) fn clear_deferred_for(sid: &str, path: Option<&str>) {
    let _ok = TALL_DEFERRED_DOCS.try_with(|cell| {
        if let Ok(mut list) = cell.try_borrow_mut() {
            list.retain(|(s, p)| !(s == sid && path.is_none_or(|want| p == want)));
        }
    });
}

pub(in crate::markdown) fn subscribe_tall_if_pending(sid: &str, path: &str) {
    if is_tall_settled() { return; }
    let deferred_now = TALL_ACTIVE_BASE.get().is_some_and(|base| TALL_DEFER_TICK.get() != base);
    let pending = deferred_now
        || TALL_DEFERRED_OVERFLOWED.get()
        || TALL_DEFERRED_DOCS
            .try_with(|cell| cell.try_borrow().is_ok_and(|l| l.iter().any(|(s, p)| s == sid && p == path)))
            .unwrap_or(false);
    if pending {
        subscribe_ready();
    }
}

pub(in crate::markdown) fn try_push_split_table(
    args: TrySplitTableCall<'_>,
    split_tables: &mut Vec<SplitTableMeta>,
    rows: &mut Vec<RowEntry>,
) -> bool {
    if let Some(h) = TALL_HOOKS.try_with(Cell::get).ok().flatten() {
        return (h.try_push_split_table)(args, split_tables, rows);
    }
    note_deferred();
    false
}

pub(in crate::markdown) fn try_push_split_fence(
    args: TrySplitFenceCall<'_>,
    split_fences: &mut Vec<SplitFenceMeta>,
    rows: &mut Vec<RowEntry>,
) -> bool {
    if let Some(h) = TALL_HOOKS.try_with(Cell::get).ok().flatten() {
        return (h.try_push_split_fence)(args, split_fences, rows);
    }
    note_deferred();
    false
}

pub(in crate::markdown) fn render_table_piece(cache: &RefCell<TablePlanCache>, args: TablePieceCall<'_>) -> El {
    TALL_HOOKS.get().map_or_else(el, |h| (h.render_table_piece)(cache, args))
}

pub(in crate::markdown) fn render_fence_piece(
    cache: &RefCell<FenceSyntaxCache>,
    args: FencePieceRenderCall<'_>,
) -> El {
    TALL_HOOKS.get().map_or_else(el, |h| (h.render_fence_piece)(cache, args))
}

pub(in crate::markdown) fn estimate_table_piece(id: u64, tidx: u16, ord: u32, stamp: u64, w: f32) -> Option<f32> {
    TALL_HOOKS.get().and_then(|h| (h.estimate_table_piece)(id, tidx, ord, stamp, w))
}

pub(in crate::markdown) fn table_cache_is_empty(id: u64) -> bool {
    TALL_HOOKS.get().is_none_or(|h| (h.table_cache_is_empty)(id))
}

pub(in crate::markdown) fn table_cache_bytes(id: u64) -> usize {
    TALL_HOOKS.get().map_or(0, |h| (h.table_cache_bytes)(id))
}

pub(in crate::markdown) fn drop_table_cache(id: u64) {
    if let Some(h) = TALL_HOOKS.try_with(Cell::get).ok().flatten() {
        (h.drop_table_cache)(id);
    }
}

pub(in crate::markdown) fn fence_cache_is_empty(id: u64) -> bool {
    TALL_HOOKS.get().is_none_or(|h| (h.fence_cache_is_empty)(id))
}

pub(in crate::markdown) fn fence_cache_bytes(id: u64, sessions: bool) -> usize {
    TALL_HOOKS.get().map_or(0, |h| (h.fence_cache_bytes)(id, sessions))
}

pub(in crate::markdown) fn fence_cache_band_state(id: u64, fi: u16, ord: u32) -> (u8, u64) {
    TALL_HOOKS.get().map_or((0, 0), |h| (h.fence_cache_band_state)(id, fi, ord))
}

pub(in crate::markdown) fn fence_cache_has_pending(id: u64) -> bool {
    TALL_HOOKS.get().is_some_and(|h| (h.fence_cache_has_pending)(id))
}

pub(in crate::markdown) fn fence_cache_step_pending(id: u64) -> (bool, bool) {
    TALL_HOOKS.get().map_or((false, false), |h| (h.fence_cache_step_pending)(id))
}

pub(in crate::markdown) fn drop_fence_cache(id: u64) {
    if let Some(h) = TALL_HOOKS.try_with(Cell::get).ok().flatten() {
        (h.drop_fence_cache)(id);
    }
}

pub(in crate::markdown) fn tall_configure_slice(md: Markdown, args: ConfigureSliceCall<'_>) -> Option<Markdown> {
    Some((TALL_HOST_OPS.get()?.configure_slice)(md, args))
}

pub(in crate::markdown) fn tall_enforce_budget() {
    if let Some(ops) = TALL_HOST_OPS.get() {
        (ops.enforce_budget)();
    }
}

pub(in crate::markdown) fn tall_math_gen_tracked() -> u64 {
    TALL_HOST_OPS.get().map_or(0, |ops| (ops.math_gen_tracked)())
}

pub(in crate::markdown) fn tall_fence_open(rest: &str) -> Option<(u8, usize)> {
    TALL_HOST_OPS.get().and_then(|ops| (ops.fence_open)(rest))
}

pub(in crate::markdown) fn tall_is_fence_close(rest: &str, ch: u8, run: usize) -> bool {
    TALL_HOST_OPS.get().is_some_and(|ops| (ops.is_fence_close)(rest, ch, run))
}

pub(in crate::markdown) fn tall_wire_fence_copy(
    btn: El,
    sid: &str,
    path: &str,
    vdoc: &Rc<VirtualDoc>,
    body_range: Range<usize>,
) -> El {
    match TALL_HOST_OPS.get() {
        Some(ops) => (ops.wire_fence_copy)(btn, sid, path, vdoc, body_range),
        None => btn,
    }
}

/// Cold tall-table and tall-fence bindings reachable exclusively through [`install_tall`].
mod tall_cold {
    use super::TallMarkdownHooks;
    use crate::markdown::{index, tables};

    #[inline(never)]
    pub(super) fn build() -> TallMarkdownHooks {
        TallMarkdownHooks {
            try_push_split_table: tables::try_push_split_table_wasm,
            try_push_split_fence: index::fences::try_push_split_fence_wasm,
            render_table_piece: tables::render_piece_wasm,
            render_fence_piece: index::fences::render_piece_wasm,
            estimate_table_piece: tables::tall_store::estimate_piece,
            table_cache_is_empty: tables::tall_store::is_empty,
            table_cache_bytes: tables::tall_store::bytes,
            drop_table_cache: tables::tall_store::drop_cache,
            fence_cache_is_empty: index::fences::tall_store::is_empty,
            fence_cache_bytes: index::fences::tall_store::bytes,
            fence_cache_band_state: index::fences::tall_store::band_state,
            fence_cache_has_pending: index::fences::tall_store::has_pending,
            fence_cache_step_pending: index::fences::tall_store::step_pending,
            drop_fence_cache: index::fences::tall_store::drop_cache,
        }
    }
}
