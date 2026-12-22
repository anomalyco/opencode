//! Non-generic virtual Markdown row memoization and dispatch outlined from [`super`].

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use rune::{El, Waker, el, memo};

use super::super::cache::{DocRecall, HeightTable};
use super::super::index::fences::FenceSyntaxCache;
use super::super::index::{RowEntry, VirtualDoc};
use super::super::{MdSliceOpts, MdView, ReadWidth};
use super::{
    RowKeyBuf, SharedRowCtx, prepare_slice_inputs, prepare_virtual_row, wrap_virtual_row_shell,
};
use crate::FilesHost;

type MdHighlight = (Vec<Range<usize>>, rune_kit::Highlight);
type TablePieceFn<'a> = &'a dyn Fn(&str, Option<&MdView>, u16, u32) -> El;
type FencePieceFn<'a> = &'a dyn Fn(FencePieceCall<'_>) -> El;
type SlicePieceFn<'a> = &'a dyn Fn(&str, MdSliceOpts<MdHighlight>) -> El;

pub(super) struct RowArgs<'a> {
    pub ctx: &'a SharedRowCtx,
    pub vdoc: &'a Rc<VirtualDoc>,
    pub heights: &'a Rc<RefCell<HeightTable>>,
    pub recall: &'a Rc<DocRecall>,
    pub fences: &'a Rc<RefCell<FenceSyntaxCache>>,
    pub row_idx: usize,
}

pub(super) struct FencePieceCall<'a> {
    pub body: &'a str,
    pub row_meta: RowEntry,
    pub find_view: Option<&'a MdView>,
    pub match_range: Range<usize>,
    pub active_in_row: Option<usize>,
    pub waker: Option<&'a Waker>,
    pub fence_idx: u16,
    pub ordinal: u32,
}

pub(super) struct RowHooks<'a> {
    pub table_piece: TablePieceFn<'a>,
    pub fence_piece: FencePieceFn<'a>,
    pub slice: SlicePieceFn<'a>,
}

#[inline(never)]
pub(super) fn render_virtual_row_inner(
    host: &dyn FilesHost,
    args: RowArgs<'_>,
    hooks: &RowHooks<'_>,
) -> El {
    let (ctx, vdoc, row_idx) = (args.ctx, args.vdoc, args.row_idx);
    let Some(prep) = prepare_virtual_row(host, ctx, vdoc, args.fences, row_idx) else {
        return el();
    };
    let row_yh = args.recall.row_yh(row_idx as u32);
    let row_key = RowKeyBuf::new(vdoc, row_idx);
    let inner = memo(row_key.inner(), prep.memo_stamp, || {
        let Some(ws) = host.files().sessions.get(&ctx.sid) else {
            return el();
        };
        let Some(doc) = ws.docs.get(&ctx.path) else {
            return el();
        };
        let Some(body) = vdoc.body_str(doc.text()) else {
            return el();
        };
        let find_view = ws.md.get(&ctx.path).filter(|_| doc.find_open());
        if let Some((table_idx, ordinal)) = prep.row_meta.table_piece() {
            return (hooks.table_piece)(body, find_view, table_idx, ordinal);
        }
        if let Some((fence_idx, ordinal)) = prep.row_meta.fence_piece() {
            return (hooks.fence_piece)(FencePieceCall {
                body,
                row_meta: prep.row_meta,
                find_view,
                match_range: prep.match_range,
                active_in_row: prep.active_in_row,
                waker: host.files().waker.as_ref(),
                fence_idx,
                ordinal,
            });
        }
        let Some(slice) = prepare_slice_inputs(
            ctx,
            vdoc,
            body,
            row_idx,
            prep.row_meta,
            find_view,
            &prep.match_range,
            prep.active_in_row,
        ) else {
            return el();
        };
        let build = || {
            (hooks.slice)(
                slice.render_src.as_ref(),
                MdSliceOpts {
                    highlights: slice.highlights,
                    block_keys: slice.block_keys,
                    inherited_dir: prep.row_meta.inherited_dir(),
                    join_outer_selection: true,
                    pictures: prep.row_pictures,
                    row: row_idx,
                    diagram_shown: prep.diagram_shown,
                    full_width: ctx.width == ReadWidth::Full,
                },
            )
        };
        if prep.collect_math {
            rune_kit::math::collect(row_key.as_str(), build)
        } else {
            build()
        }
    });
    wrap_virtual_row_shell(
        inner,
        prep.row_meta.top_margin,
        row_yh,
        Rc::clone(args.heights),
        ctx.env_stamp,
        row_idx,
    )
}
