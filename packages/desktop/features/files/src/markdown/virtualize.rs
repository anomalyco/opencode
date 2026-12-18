//! Single-scroller block virtualizer (`El::virtual_rows`) for settled Files Markdown (`C7-10`).
//!
//! Mounts only visible + overscan (`0.5` viewports each side) top-level blocks inside the existing
//! `scroller(scroll_key)` viewport, keeping frontmatter in flow above the virtual stack, preserving
//! cross-block drag/keyboard/`Cmd+A` selection and clipboard copy, per-row `rune::memo` isolation
//! on Find match stepping, measured + conservative lower-bound height estimates, and cross-tab
//! reading-anchor restoration.

mod copy;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::style::markdown_mark;
use rune::{El, GrowthSpec, Tx, col, el, memo};
use rustc_hash::FxHashSet;

pub(super) use self::copy::format_plain_range;
use self::copy::truncated_copy_fallback;
use super::cache::{self, HeightTable, PreparedDoc, VirtualSlot};
use super::index::fences::FenceSyntaxCache;
use super::index::{RowEntry, VirtualDoc};
use super::tables::TablePlanCache;
use super::{MdSliceOpts, MdView, PropertiesShown, ReadFrame, ReadWidth, build_markdown_slice, heading_key, scroll_key};
use crate::FilesHost;

/// Default uniform fallback row height before per-row lower-bound estimates are queried.
const DEFAULT_BLOCK_ESTIMATE: f32 = 44.0;
/// Overscan and refill edge (in viewports) matching `session_view::timeline::BOTTOM_OVERSCAN` so
/// multi-screen Markdown files mount ~10–22 blocks instead of 400–2,000.
const BLOCK_OVERSCAN_VP: f32 = 0.5;
const BLOCK_EDGE_VP: f32 = 0.25;

struct SharedRowCtx {
    sid: String,
    path: String,
    base: Rc<str>,
    found: Rc<FxHashSet<String>>,
    pal: Pal,
    read_w: f32,
    width: ReadWidth,
    env_stamp: u64,
    style_stamp: u64,
    table_layout_stamp: u64,
    paths_rev: Option<u64>,
    math_gen: Option<u64>,
}

fn compute_env_stamp(p: &Pal) -> u64 {
    let mut h = DefaultHasher::new();
    (
        opencode_ui::scroller::device_scale().to_bits(),
        p.readable,
        opencode_ui::readability::stamp(),
        rune::text::font_epoch(),
        rune_kit::mermaid::web_ready_generation(),
    )
        .hash(&mut h);
    h.finish()
}

fn compute_style_stamp(p: &Pal, env_stamp: u64, width: ReadWidth) -> u64 {
    let mut h = DefaultHasher::new();
    (
        p.theme,
        p.generation,
        p.dark,
        p.forced,
        env_stamp,
        width,
        opencode_i18n::locale().id(),
        crate::link_tip::version(),
        (
            rune_kit::syntax::web_ready_generation(),
            rune_kit::mermaid::web_ready_generation(),
        ),
    )
        .hash(&mut h);
    h.finish()
}

#[inline(never)]
fn prepare_body_ctx(
    p: &Pal,
    sid: &str,
    path: &str,
    paths: Option<&crate::code_paths::CodePaths>,
    slot: &VirtualSlot,
    frame: ReadFrame,
) -> Rc<SharedRowCtx> {
    let read_w = cache::effective_read_width(sid, path, slot, frame);
    let env_stamp = compute_env_stamp(p);
    let style_stamp = compute_style_stamp(p, env_stamp, frame.width);
    let paths_rev = paths.map(|c| c.rev);
    let table_layout_stamp = super::tables::table_layout_stamp(
        slot.doc.keys_rev,
        slot.doc.doc_rev,
        style_stamp,
        paths_rev,
        read_w,
    );
    let base: Rc<str> = Rc::from(opencode_kit::path::parent(path));
    let found = slot.resolve_found(paths);
    let math_gen = slot.doc.math.then(super::math_gen_tracked);
    Rc::new(SharedRowCtx {
        sid: sid.to_owned(),
        path: path.to_owned(),
        base,
        found,
        pal: *p,
        read_w,
        width: frame.width,
        env_stamp,
        style_stamp,
        table_layout_stamp,
        paths_rev,
        math_gen,
    })
}

#[inline(never)]
fn estimate_virtual_row(
    vdoc: &VirtualDoc,
    heights: &RefCell<HeightTable>,
    tables: &RefCell<TablePlanCache>,
    env_stamp: u64,
    table_layout_stamp: u64,
    read_w: f32,
    row_idx: usize,
) -> Option<f32> {
    let row = vdoc.rows.get(row_idx)?;
    let fallback = row
        .table_piece()
        .and_then(|(tidx, ord)| {
            let tbls = tables.try_borrow().ok()?;
            let plan = tbls.get_for_layout(tidx, table_layout_stamp)?;
            super::tables::estimate_piece_height(plan, ord, read_w).map(|h| h + row.top_margin)
        })
        .unwrap_or(row.min_height);
    let h = heights
        .try_borrow()
        .map_or(fallback, |tbl| tbl.estimate(env_stamp, row_idx, fallback));
    Some(h)
}

#[inline(never)]
fn stack_base(vdoc: &VirtualDoc) -> El {
    let base = col()
        .key(vdoc.list_key())
        .w_full()
        .selection_group(true)
        .virtual_selection_skip_eager(true)
        .growth(GrowthSpec::default());
    if opencode_ui::style::a11y_active() { base.caret_browsing(true).tab_index(-1).no_focus_ring() } else { base }
}

#[inline(never)]
fn finish_stack_body(
    stack: El,
    vdoc: Rc<VirtualDoc>,
    ctx: &SharedRowCtx,
    frontmatter: Option<El>,
) -> El {
    let copy_vdoc = Rc::clone(&vdoc);
    let mut stack = stack
        .virtual_rows_version((
            vdoc.keys_rev,
            vdoc.doc_rev,
            vdoc.pane_tag,
            ctx.read_w.to_bits(),
            rune_kit::syntax::web_ready_generation(),
            rune_kit::mermaid::web_ready_generation(),
            ctx.math_gen,
        ))
        .virtual_overscan(BLOCK_OVERSCAN_VP, BLOCK_EDGE_VP)
        .virtual_row_estimates_version((
            vdoc.keys_rev,
            vdoc.doc_rev,
            ctx.env_stamp,
            ctx.table_layout_stamp,
            ctx.math_gen,
        ))
        .selection_copy(move |sel| {
            // Yield to Rune's native `CopyJoin` + `copy_html()` for all normal (`<= 10,000`-row)
            // selections; engage source-backed plain-text synthesis only if a massive selection
            // hit `MAX_VIRTUAL_COPY_ROWS`.
            if !sel.truncated() {
                return None;
            }
            truncated_copy_fallback(&copy_vdoc, sel)
        });
    if let Some(dir) = vdoc.root_dir {
        stack = stack.dir(dir);
    }
    match frontmatter {
        Some(fm) => col().w_full().child(fm).child(stack),
        None => stack,
    }
}

/// Builds the virtualized Markdown body (with optional leading frontmatter properties) inside the
/// outer reading column.
pub(super) fn build_body<H: FilesHost + 'static>(
    p: &Pal,
    sid: &str,
    path: &str,
    shown: PropertiesShown,
    paths: Option<&crate::code_paths::CodePaths>,
    slot: &VirtualSlot,
    frame: ReadFrame,
) -> El {
    let vdoc = Rc::clone(&slot.doc);
    let heights = Rc::clone(&slot.heights);
    let recall = Rc::clone(&slot.recall);
    let tables = Rc::clone(&slot.tables);
    let fences = Rc::clone(&slot.fences);
    let mount_guard = recall.acquire_mount();
    let ctx = prepare_body_ctx(p, sid, path, paths, slot, frame);
    let count = vdoc.rows.len();

    let key_vdoc = Rc::clone(&vdoc);
    let (est_vdoc, est_heights, est_tables) =
        (Rc::clone(&vdoc), Rc::clone(&heights), Rc::clone(&tables));
    let (env_stamp, table_layout_stamp, read_w) =
        (ctx.env_stamp, ctx.table_layout_stamp, ctx.read_w);
    let estimate_fn = move |_: &H, row_idx: usize| -> Option<f32> {
        estimate_virtual_row(
            &est_vdoc,
            &est_heights,
            &est_tables,
            env_stamp,
            table_layout_stamp,
            read_w,
            row_idx,
        )
    };

    let (build_vdoc, build_heights, build_recall, build_tables, build_fences, build_ctx) = (
        Rc::clone(&vdoc),
        Rc::clone(&heights),
        Rc::clone(&recall),
        Rc::clone(&tables),
        Rc::clone(&fences),
        Rc::clone(&ctx),
    );
    let build_fn = move |s: &H, row_idx: usize| -> El {
        let _keep_mounted = &mount_guard;
        render_virtual_row::<H>(
            s,
            &build_ctx,
            &build_vdoc,
            &build_heights,
            &build_recall,
            &build_tables,
            &build_fences,
            row_idx,
        )
    };

    let vis_recall = Rc::clone(&recall);
    let stack = stack_base(&vdoc)
        .on_visible_rows(move |_: &mut H, range| {
            vis_recall.note_visible(range);
            false
        })
        .virtual_rows_key_with(
            count,
            DEFAULT_BLOCK_ESTIMATE,
            move |_: &H, row_idx, emit| key_vdoc.emit_row_key(row_idx, emit),
            build_fn,
        )
        .virtual_row_estimates(estimate_fn);
    let frontmatter = slot
        .properties
        .as_deref()
        .map(|list| crate::frontmatter::view::<H>(p, sid, path, list, shown));
    finish_stack_body(stack, vdoc, &ctx, frontmatter)
}

/// Stack buffer holding `"mdr-{pane_tag:016x}-{row_idx}-inner"` (`<= 47` bytes on 64-bit) so
/// both the row key (`as_str`) and memo key (`inner`) reuse [`VirtualDoc::emit_row_key`] with zero
/// heap allocations.
struct RowKeyBuf {
    bytes: [u8; 64],
    key_len: usize,
}

impl RowKeyBuf {
    const INNER_SUFFIX: &[u8] = b"-inner";

    #[inline]
    fn new(vdoc: &VirtualDoc, row_idx: usize) -> Self {
        let mut bytes = [0u8; 64];
        let mut key_len = 0usize;
        vdoc.emit_row_key(row_idx, &mut |key| {
            let kb = key.as_bytes();
            if let Some(end) = kb.len().checked_add(Self::INNER_SUFFIX.len())
                && end <= bytes.len()
            {
                bytes[..kb.len()].copy_from_slice(kb);
                bytes[kb.len()..end].copy_from_slice(Self::INNER_SUFFIX);
                key_len = kb.len();
            }
        });
        Self { bytes, key_len }
    }

    #[inline]
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.key_len]).unwrap_or("")
    }

    #[inline]
    fn inner(&self) -> &str {
        let end = if self.key_len > 0 {
            self.key_len + Self::INNER_SUFFIX.len()
        } else {
            0
        };
        std::str::from_utf8(&self.bytes[..end]).unwrap_or("")
    }
}

struct PreparedRow {
    row_meta: RowEntry,
    match_range: Range<usize>,
    active_in_row: Option<usize>,
    memo_stamp: u64,
    row_pictures: Option<super::FilePictures>,
    diagram_shown: Option<u64>,
    collect_math: bool,
}

#[inline(never)]
fn prepare_virtual_row(
    host: &dyn FilesHost,
    ctx: &SharedRowCtx,
    vdoc: &VirtualDoc,
    fences: &RefCell<FenceSyntaxCache>,
    row_idx: usize,
) -> Option<PreparedRow> {
    let &row_meta = vdoc.rows.get(row_idx)?;
    let ws = host.files().sessions.get(&ctx.sid)?;
    let doc = ws.docs.get(&ctx.path)?;
    if doc.rev != vdoc.doc_rev {
        return None;
    }
    let find_view = ws.md.get(&ctx.path).filter(|_| doc.find_open());
    let (match_range, active_in_row, applied_hash) = match find_view {
        Some(v) if !v.matches.is_empty() => {
            let mr = vdoc.matches_in_row(&v.matches, row_idx);
            if mr.is_empty() {
                (0..0, None, 0u64)
            } else {
                let act = mr.contains(&v.active).then_some(v.active);
                let mut h = DefaultHasher::new();
                v.applied.hash(&mut h);
                v.matches.len().hash(&mut h);
                (mr, act, h.finish())
            }
        }
        _ => (0..0, None, 0u64),
    };
    let fence_syntax_state = row_meta
        .fence_piece()
        .map_or((0u8, 0u64), |(fi, ord)| fences.borrow().band_state(fi, ord));
    // A block that writes an image reads the picture store as the row builds (not when the body
    // did), which subscribes it, so it builds again as its picture lands. Split table and fence
    // pieces get none: Rune's Markdown draws only an image that is its own block, and an image
    // in a table cell stays its alt text in a short document's table too (`lift_image` in
    // rune-kit's `markdown/parser/builder.rs`).
    let body_str = vdoc.body_str(doc.text());
    let row_slice = (row_meta.table_piece().is_none() && row_meta.fence_piece().is_none())
        .then(|| body_str.and_then(|body| body.get(row_meta.src_range())))
        .flatten();
    let row_pictures = (vdoc.images && row_slice.is_some_and(super::index::writes_image))
        .then(|| super::FilePictures::new(host, &ctx.sid))
        .flatten();
    let diagram_shown = row_slice.and_then(|slice| super::shown_diagram(host, slice));
    let (collect_math, math_stamp) = if !vdoc.math {
        (false, 0u64)
    } else if let Some((table_idx, _)) = row_meta.table_piece() {
        let has_math = vdoc
            .split_tables
            .get(table_idx as usize)
            .is_some_and(super::tables::SplitTableMeta::has_math);
        (false, if has_math { super::math_gen_tracked() } else { 0 })
    } else if row_slice.is_some_and(rune_kit::math::may_have_math) {
        let mut stamp = 0u64;
        vdoc.emit_row_key(row_idx, &mut |key| {
            stamp = super::math_key_version_tracked(key);
        });
        (true, stamp)
    } else {
        (false, 0u64)
    };
    let mut h = DefaultHasher::new();
    (
        vdoc.keys_rev,
        vdoc.doc_rev,
        ctx.style_stamp,
        ctx.read_w.to_bits(),
        ctx.paths_rev,
        (row_meta.source_idx, row_meta.diff_idx, row_meta.task_idx),
        applied_hash,
        match_range.start,
        match_range.end,
        active_in_row,
        (
            fence_syntax_state,
            row_pictures
                .as_ref()
                .map(|p| (p.version(), p.viewing_for(&ctx.sid, &ctx.path))),
            diagram_shown,
            math_stamp,
        ),
    )
        .hash(&mut h);
    Some(PreparedRow {
        row_meta,
        match_range,
        active_in_row,
        memo_stamp: h.finish(),
        row_pictures,
        diagram_shown,
        collect_math,
    })
}

struct SliceInputs<'a> {
    render_src: Cow<'a, str>,
    highlights: Vec<(Vec<Range<usize>>, rune_kit::Highlight)>,
    block_keys: Vec<(usize, String)>,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn prepare_slice_inputs<'a>(
    ctx: &SharedRowCtx,
    vdoc: &VirtualDoc,
    body: &'a str,
    row_idx: usize,
    row_meta: RowEntry,
    find_view: Option<&MdView>,
    match_range: &Range<usize>,
    active_in_row: Option<usize>,
) -> Option<SliceInputs<'a>> {
    let raw_slice = body.get(row_meta.src_range())?;
    let render_src = if row_meta.uses_ref_defs() && !vdoc.ref_defs.is_empty() {
        Cow::Owned(format!("{raw_slice}\n\n{}", vdoc.ref_defs))
    } else {
        Cow::Borrowed(raw_slice)
    };
    let base_off = row_meta.src_start as usize;
    let highlights = match find_view {
        Some(v) if !match_range.is_empty() => (match_range.start..match_range.end)
            .filter_map(|mi| {
                let ranges = v.matches.get(mi)?;
                let local: Vec<Range<usize>> = ranges
                    .iter()
                    .filter_map(|r| {
                        let a = r.start.saturating_sub(base_off);
                        let b = r.end.saturating_sub(base_off).min(raw_slice.len());
                        (a < b).then_some(a..b)
                    })
                    .collect();
                (!local.is_empty()).then(|| {
                    (
                        local,
                        markdown_mark(&ctx.pal, mi, Some(mi) == active_in_row),
                    )
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    let block_keys = vdoc
        .row_headings(row_idx)
        .map(|(rel_at, h_slug)| (rel_at, heading_key(h_slug)))
        .collect();
    Some(SliceInputs {
        render_src,
        highlights,
        block_keys,
    })
}

#[inline(never)]
fn wrap_virtual_row_shell(
    inner: El,
    top_margin: f32,
    row_yh: Rc<Cell<(f32, f32)>>,
    heights_ref: Rc<RefCell<HeightTable>>,
    env_stamp: u64,
    row_idx: usize,
) -> El {
    let shell = if top_margin > 0.0 {
        col().w_full().pt(top_margin).child(inner)
    } else {
        col().w_full().child(inner)
    };
    shell.on_layout_any(move |rect, tx| {
        row_yh.set((rect[1], rect[3]));
        if let Ok(mut tbl) = heights_ref.try_borrow_mut() {
            tbl.record(env_stamp, rect[2], row_idx, rect[3]);
        }
        tx.live_only();
    })
}

#[allow(clippy::too_many_arguments)]
fn render_virtual_row<H: FilesHost + 'static>(
    host: &H,
    ctx: &SharedRowCtx,
    vdoc: &Rc<VirtualDoc>,
    heights: &Rc<RefCell<HeightTable>>,
    recall: &Rc<super::cache::DocRecall>,
    tables: &Rc<RefCell<TablePlanCache>>,
    fences: &Rc<RefCell<FenceSyntaxCache>>,
    row_idx: usize,
) -> El {
    let Some(prep) = prepare_virtual_row(host, ctx, vdoc, fences, row_idx) else {
        return el();
    };
    let row_yh = recall.row_yh(row_idx as u32);
    let row_key = RowKeyBuf::new(vdoc, row_idx);
    let inner = memo(
        row_key.inner(),
        prep.memo_stamp,
        || {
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
                return super::tables::render_piece::<H>(
                    &ctx.pal,
                    ctx.read_w,
                    &ctx.sid,
                    &ctx.path,
                    &ctx.base,
                    &ctx.found,
                    ctx.table_layout_stamp,
                    vdoc,
                    body,
                    find_view,
                    tables,
                    table_idx,
                    ordinal,
                );
            }
            if let Some((fence_idx, ordinal)) = prep.row_meta.fence_piece() {
                return super::index::fences::render_piece::<H>(
                    &ctx.pal,
                    &ctx.sid,
                    &ctx.path,
                    vdoc,
                    body,
                    prep.row_meta,
                    find_view,
                    prep.match_range,
                    prep.active_in_row,
                    fences,
                    host.files().waker.as_ref(),
                    fence_idx,
                    ordinal,
                );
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
                build_markdown_slice::<H>(
                    &ctx.pal,
                    ctx.read_w,
                    &ctx.sid,
                    &ctx.path,
                    &ctx.base,
                    &ctx.found,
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
        },
    );
    wrap_virtual_row_shell(
        inner,
        prep.row_meta.top_margin,
        row_yh,
        Rc::clone(heights),
        ctx.env_stamp,
        row_idx,
    )
}

#[inline(never)]
fn prepare_page_scroller(sid: &str, path: &str, body: El, width: ReadWidth) -> (String, String, f32, El, El) {
    let key = scroll_key(sid, path);
    let pane = format!("{key}-pane");
    let narrow = memo::layout_with(&pane, |r| r[2] <= 600.0).unwrap_or(false);
    let (gutter, pad_y) = if narrow { (12.0, 32.0) } else { (20.0, 64.0) };
    let viewport = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll_anchor()
        .scroll_fade(top_fade());
    // packages/gui-plugins/src/file/artifact-view.css: 12.5% padding on each side
    // of the sheet. The scroller already removed GUTTER from its width S, so inset
    // 75% of (S - GUTTER) by GUTTER/8 per side to get 0.75*S - GUTTER. The `READ_W`
    // cap binds before the CSS padding reaches its 134 pt maximum. Full width drops both.
    let column = if narrow || width == ReadWidth::Full {
        col().w_full().px(24.0)
    } else {
        col().w_frac(0.75).px(opencode_ui::scroller::GUTTER * 0.125)
    };
    let content = col()
        .w_full()
        .items_center()
        .py(pad_y)
        .child(column.items_center().child(width.cap(body.w_full())));
    (key, pane, gutter, viewport, content)
}

#[inline(never)]
fn finish_page_scroller(p: &Pal, pane: String, gutter: f32, scroll: El) -> El {
    // `min-height: 100%`: the sheet runs to the view's foot however short the text.
    let sheet = col()
        .key("artifact-markdown-page")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .radius(8.0)
        .fill(p.bg_base)
        .elevate(p.raised)
        // `p.raised` already supplies the 0.5 pt outer ring; omit `document-surface.css`'s
        // inner `::after` border so the sheet does not paint two adjacent 0.5 pt rings.
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .clip_rounded(8.0)
                .child(scroll),
        );
    // `[data-document-surface-inset]`: 1 pt above keeps the raised shadow's top edge.
    col()
        .key(pane)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(gutter)
        .pt(1.0)
        .pb(gutter)
        .fill(p.layer1)
        .child(sheet)
}

#[inline(never)]
fn prepare_panel_scroller(p: &Pal, sid: &str, path: &str, body: El, width: ReadWidth) -> (String, El, El) {
    let key = scroll_key(sid, path);
    let viewport = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(p.bg_base)
        .scroll_anchor()
        .scroll_fade(top_fade());
    let content = col()
        .w_full()
        .items_center()
        .px(28.0)
        .pt(20.0)
        .pb(48.0)
        .child(width.cap(body.w_full()));
    (key, viewport, content)
}

/// Wraps `body` inside the single `scroller(scroll_key)` owner (either the raised `page` sheet
/// with `stable_gutter` or the standard panel scroller), attaching reading-anchor restoration when
/// `virtual_slot` is active.
pub(super) fn wrap_scroller<H: FilesHost + 'static>(
    p: &Pal,
    sid: &str,
    path: &str,
    body: El,
    virtual_slot: Option<&VirtualSlot>,
    frame: ReadFrame,
) -> El {
    let scope_key = virtual_slot.map_or_else(|| super::flat_scope_key(sid, path), |slot| slot.doc.list_key());
    let vdoc = virtual_slot.map(|slot| Rc::clone(&slot.doc));
    if frame.page {
        let (key, pane, gutter, viewport, content) = prepare_page_scroller(sid, path, body, frame.width);
        let scroll_key = key.clone();
        // `scrollbar-gutter: stable` (`document-surface.css:23-26`): the bar's 8 pt gutter is there
        // whether or not the document overflows, inside the sheet's right edge.
        let build = |vp, ct| {
            opencode_ui::scroller::scroller(key)
                .stable_gutter()
                .build::<H>(p, vp, ct)
        };
        let scroll = match virtual_slot {
            Some(slot) => {
                cache::attach_scroll_recall::<H>(sid, path, slot, frame, viewport, content, build)
            }
            None => build(viewport, content),
        };
        let scroll = super::quote::attach::<H>(scroll, sid, path, &scroll_key, scope_key, vdoc);
        return finish_page_scroller(p, pane, gutter, scroll);
    }
    let (key, viewport, content) = prepare_panel_scroller(p, sid, path, body, frame.width);
    let scroll_key = key.clone();
    let build = |vp, ct| opencode_ui::scroller::scroller(key).build::<H>(p, vp, ct);
    let scroll = match virtual_slot {
        Some(slot) => {
            cache::attach_scroll_recall::<H>(sid, path, slot, frame, viewport, content, build)
        }
        None => build(viewport, content),
    };
    super::quote::attach::<H>(scroll, sid, path, &scroll_key, scope_key, vdoc)
}

/// The rendered file's top edge: text scrolled up under the toolbar (or a page's sheet edge)
/// fades out over 20 pt rather than cutting off, at nothing while the file is at its top.
fn top_fade() -> rune::ScrollFade {
    rune::ScrollFade::strength(20.0).with_end(rune::ScrollFade::strength(0.0))
}

/// Seeks the active Find match by block index first (mounting offscreen rows and centring the
/// real laid-out `"find-active"` highlight rect), or centres `"find-active"` directly in eager mode.
pub(super) fn reveal_rendered_match(
    sid: &str,
    path: &str,
    (keys_rev, doc_rev): (u64, u64),
    raw_text: &str,
    matches: &[Vec<Range<usize>>],
    active: usize,
    tx: &mut Tx,
) {
    let Some(target_match) = matches.get(active) else {
        return;
    };
    let skey = scroll_key(sid, path);
    match cache::resolve_plan_for_nav(sid, path, keys_rev, doc_rev, raw_text) {
        PreparedDoc::Virtual(slot) => {
            slot.recall.note_explicit_seek();
            if let Some(row_idx) = slot.doc.row_for_match(target_match) {
                tx.scroll_center_highlight_in_instant(
                    skey,
                    slot.doc.row_key(row_idx),
                    "find-active",
                );
            } else {
                tx.scroll_center_in_instant(skey, "find-active");
            }
        }
        PreparedDoc::Eager(_) => {
            tx.scroll_center_in_instant(skey, "find-active");
        }
    }
}
