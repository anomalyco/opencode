//! Thin `wasm32` forwarders for tall-table (`tables`) and tall-fence (`index::fences`) helpers
//! after `workspace_markdown_tall` folded into `workspace_markdown` (`#75252`).
//!
//! Compiled strictly under `target_arch = "wasm32"` via `split_bridge`. Every caller lives inside
//! `workspace_markdown` (`tables`, `index::fences`, and `virtualize`), so non-generic helpers call
//! their crate-local implementations directly while [`tall_configure_slice`] and
//! [`tall_wire_fence_copy`] dispatch through the host-erased pointers stored in [`HOOKS`].

use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use rune::{Direction, El, Waker};
use rune_kit::Markdown;

use super::HOOKS;
use crate::markdown::index::fences::{FenceSyntaxCache, SplitFenceKind, SplitFenceMeta};
use crate::markdown::index::{self, RowEntry, VirtualDoc};
use crate::markdown::tables::{self, SplitTableMeta, TablePlanCache};
use crate::markdown::{MdView, blocks, cache, math_gen_tracked};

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

/// No-op: tall tables and fences now load synchronously with `workspace_markdown`.
#[inline]
pub(in crate::markdown) fn subscribe_tall_if_pending(_sid: &str, _path: &str) {}

#[inline]
pub(in crate::markdown) fn try_push_split_table(
    args: TrySplitTableCall<'_>,
    split_tables: &mut Vec<SplitTableMeta>,
    rows: &mut Vec<RowEntry>,
) -> bool {
    tables::try_push_split_table_wasm(args, split_tables, rows)
}

#[inline]
pub(in crate::markdown) fn try_push_split_fence(
    args: TrySplitFenceCall<'_>,
    split_fences: &mut Vec<SplitFenceMeta>,
    rows: &mut Vec<RowEntry>,
) -> bool {
    index::fences::try_push_split_fence_wasm(args, split_fences, rows)
}

#[inline]
pub(in crate::markdown) fn render_table_piece(cache: &RefCell<TablePlanCache>, args: TablePieceCall<'_>) -> El {
    tables::render_piece_wasm(cache, args)
}

#[inline]
pub(in crate::markdown) fn render_fence_piece(
    cache: &RefCell<FenceSyntaxCache>,
    args: FencePieceRenderCall<'_>,
) -> El {
    index::fences::render_piece_wasm(cache, args)
}

#[inline] pub(in crate::markdown) fn estimate_table_piece(id: u64, tidx: u16, ord: u32, stamp: u64, w: f32) -> Option<f32> { tables::tall_store::estimate_piece(id, tidx, ord, stamp, w) }
#[inline] pub(in crate::markdown) fn table_cache_is_empty(id: u64) -> bool { tables::tall_store::is_empty(id) }
#[inline] pub(in crate::markdown) fn table_cache_bytes(id: u64) -> usize { tables::tall_store::bytes(id) }
#[inline] pub(in crate::markdown) fn drop_table_cache(id: u64) { tables::tall_store::drop_cache(id); }
#[inline] pub(in crate::markdown) fn fence_cache_is_empty(id: u64) -> bool { index::fences::tall_store::is_empty(id) }
#[inline] pub(in crate::markdown) fn fence_cache_bytes(id: u64, sessions: bool) -> usize { index::fences::tall_store::bytes(id, sessions) }
#[inline] pub(in crate::markdown) fn fence_cache_band_state(id: u64, fi: u16, ord: u32) -> (u8, u64) { index::fences::tall_store::band_state(id, fi, ord) }
#[inline] pub(in crate::markdown) fn fence_cache_has_pending(id: u64) -> bool { index::fences::tall_store::has_pending(id) }
#[inline] pub(in crate::markdown) fn fence_cache_step_pending(id: u64) -> (bool, bool) { index::fences::tall_store::step_pending(id) }
#[inline] pub(in crate::markdown) fn drop_fence_cache(id: u64) { index::fences::tall_store::drop_cache(id); }
#[inline] pub(in crate::markdown) fn tall_enforce_budget() { cache::enforce_budget_after_growth(); }
#[inline] pub(in crate::markdown) fn tall_math_gen_tracked() -> u64 { math_gen_tracked() }
#[inline] pub(in crate::markdown) fn tall_fence_open(rest: &str) -> Option<(u8, usize)> { blocks::fence_open(rest) }
#[inline] pub(in crate::markdown) fn tall_is_fence_close(rest: &str, ch: u8, run: usize) -> bool { blocks::is_fence_close(rest, ch, run) }

#[inline]
pub(in crate::markdown) fn tall_configure_slice(md: Markdown, args: ConfigureSliceCall<'_>) -> Option<Markdown> {
    HOOKS.get().map(|h| (h.configure_slice)(md, args))
}

#[inline]
pub(in crate::markdown) fn tall_wire_fence_copy(
    btn: El,
    sid: &str,
    path: &str,
    vdoc: &Rc<VirtualDoc>,
    body_range: Range<usize>,
) -> El {
    match HOOKS.get() {
        Some(h) => (h.wire_fence_copy)(btn, sid, path, vdoc, body_range),
        None => btn,
    }
}
