//! Single-scroller block virtualizer (`El::virtual_rows`) for settled Files Markdown (`C7-10`).
//!
//! Mounts only visible + overscan (`0.5` viewports each side) top-level blocks inside the existing
//! `scroller(scroll_key)` viewport, keeping frontmatter in flow above the virtual stack, preserving
//! cross-block drag/keyboard/`Cmd+A` selection and clipboard copy, per-row `rune::memo` isolation
//! on Find match stepping, measured + conservative lower-bound height estimates, and cross-tab
//! reading-anchor restoration.

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::style::markdown_mark;
use rune::{El, GrowthSpec, ScrollAnchor, TextSelection, Tx, col, el, memo};
use rune_kit::markdown::{Block, Inline, parse_with};
use rustc_hash::FxHashSet;

use super::blocks::unpad_inline;
use super::cache::{self, AnchorEffect, PreparedDoc, SavedScroll, VirtualSlot};
use super::index::VirtualDoc;
use super::{MdSliceOpts, PropertiesShown, build_markdown_slice, heading_key, scroll_key};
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
    env_stamp: u64,
    style_stamp: u64,
    table_layout_stamp: u64,
    paths_rev: Option<u64>,
}

/// Resolves the actual reading-column width from the scroller's last drawn viewport rect
/// (quantized to whole points so subpixel jitter never invalidates `TablePlan` caches),
/// falling back to `768.0` in artifact-sheet `page` mode and `READ_W` in standard panel mode.
fn effective_read_width(slot: &VirtualSlot, page: bool) -> f32 {
    let [_, _, vw, _] = slot.recall.view_drawn.get();
    let max_w = if page { 768.0 } else { super::READ_W };
    if !(vw > 0.0 && vw.is_finite()) {
        return max_w;
    }
    let avail = if page {
        if vw <= 600.0 {
            vw - 48.0
        } else {
            vw * 0.75 - opencode_ui::scroller::GUTTER * 0.25
        }
    } else {
        vw - 56.0
    };
    avail.clamp(160.0, max_w).round()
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

fn compute_style_stamp(p: &Pal, env_stamp: u64) -> u64 {
    let mut h = DefaultHasher::new();
    (
        p.theme,
        p.generation,
        p.dark,
        p.forced,
        env_stamp,
        opencode_i18n::locale().id(),
        crate::link_tip::version(),
        (rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation()),
    )
        .hash(&mut h);
    h.finish()
}

/// Attaches scroll-anchor live rect tracking and one-shot `El::on_mount` reading-place restoration
/// onto `(viewport, content)` for a virtualized Markdown scroller.
pub(super) fn attach_scroll_recall<H: FilesHost + 'static>(
    sid: &str,
    path: &str,
    slot: &VirtualSlot,
    viewport: El,
    content: El,
) -> (El, El) {
    let recall = Rc::clone(&slot.recall);
    let vdoc = Rc::clone(&slot.doc);
    let skey = scroll_key(sid, path);
    let content = content.drawn_rect_into(&recall.content_drawn);
    let viewport =
        viewport
            .drawn_rect_into(&recall.view_drawn)
            .on_mount(move |_: &mut H, tx: &mut Tx| match recall.on_mount() {
                AnchorEffect::None => tx.live_only(),
                AnchorEffect::Restore(SavedScroll::OffsetY(y)) => {
                    tx.scroll_to_y(skey.clone(), y);
                    tx.live_only();
                }
                AnchorEffect::Restore(SavedScroll::RowAnchor { row, rel_top }) => {
                    if (row as usize) < vdoc.rows.len() {
                        let anchor = ScrollAnchor::from_viewport_offset(
                            vdoc.row_key(row as usize),
                            f64::from(rel_top),
                        );
                        tx.scroll_to_anchor(anchor);
                    }
                    tx.live_only();
                }
            });
    (viewport, content)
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
    page: bool,
) -> El {
    let vdoc = Rc::clone(&slot.doc);
    let heights = Rc::clone(&slot.heights);
    let recall = Rc::clone(&slot.recall);
    let tables = Rc::clone(&slot.tables);
    let fences = Rc::clone(&slot.fences);
    let mount_guard = recall.acquire_mount();

    let read_w = effective_read_width(slot, page);
    let env_stamp = compute_env_stamp(p);
    let style_stamp = compute_style_stamp(p, env_stamp);
    let paths_rev = paths.map(|c| c.rev);
    let table_layout_stamp = super::tables::table_layout_stamp(
        vdoc.keys_rev,
        vdoc.doc_rev,
        style_stamp,
        paths_rev,
        read_w,
    );

    let base: Rc<str> = Rc::from(opencode_kit::path::parent(path));
    let found = slot.resolve_found(paths);
    let ctx = Rc::new(SharedRowCtx {
        sid: sid.to_owned(),
        path: path.to_owned(),
        base,
        found,
        pal: *p,
        read_w,
        env_stamp,
        style_stamp,
        table_layout_stamp,
        paths_rev,
    });

    let count = vdoc.rows.len();
    let key_vdoc = Rc::clone(&vdoc);

    let est_vdoc = Rc::clone(&vdoc);
    let est_heights = Rc::clone(&heights);
    let est_tables = Rc::clone(&tables);
    let estimate_fn = move |_: &H, row_idx: usize| -> Option<f32> {
        let row = est_vdoc.rows.get(row_idx)?;
        let fallback = row
            .table_piece()
            .and_then(|(tidx, ord)| {
                let tbls = est_tables.try_borrow().ok()?;
                let plan = tbls.get_for_layout(tidx, table_layout_stamp)?;
                super::tables::estimate_piece_height(plan, ord, read_w)
                    .map(|h| h + row.top_margin)
            })
            .unwrap_or(row.min_height);
        let h = est_heights
            .try_borrow()
            .map_or(fallback, |tbl| tbl.estimate(env_stamp, row_idx, fallback));
        Some(h)
    };

    let build_vdoc = Rc::clone(&vdoc);
    let build_heights = Rc::clone(&heights);
    let build_recall = Rc::clone(&recall);
    let build_tables = Rc::clone(&tables);
    let build_fences = Rc::clone(&fences);
    let build_ctx = Rc::clone(&ctx);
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
    let copy_vdoc = Rc::clone(&vdoc);

    let mut stack = col()
        .key(vdoc.list_key())
        .w_full()
        .selection_group(true)
        .virtual_selection_skip_eager(true)
        .growth(GrowthSpec::default())
        .on_visible_rows(move |_: &mut H, range| {
            vis_recall.note_visible(range);
            false
        })
        .virtual_rows(
            count,
            DEFAULT_BLOCK_ESTIMATE,
            move |_: &H, row_idx| Cow::Owned(key_vdoc.row_key(row_idx)),
            build_fn,
        )
        .virtual_rows_version((vdoc.keys_rev, vdoc.doc_rev, vdoc.pane_tag, rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation()))
        .virtual_overscan(BLOCK_OVERSCAN_VP, BLOCK_EDGE_VP)
        .virtual_row_estimates(estimate_fn)
        .virtual_row_estimates_version((vdoc.keys_rev, vdoc.doc_rev, env_stamp, table_layout_stamp))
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

    match slot.properties.as_deref() {
        Some(list) => col()
            .w_full()
            .child(crate::frontmatter::view::<H>(p, sid, path, list, shown))
            .child(stack),
        None => stack,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_virtual_row<H: FilesHost + 'static>(
    host: &H,
    ctx: &SharedRowCtx,
    vdoc: &Rc<VirtualDoc>,
    heights: &Rc<std::cell::RefCell<super::cache::HeightTable>>,
    recall: &Rc<super::cache::DocRecall>,
    tables: &Rc<std::cell::RefCell<super::tables::TablePlanCache>>,
    fences: &Rc<std::cell::RefCell<super::index::fences::FenceSyntaxCache>>,
    row_idx: usize,
) -> El {
    let Some(&row_meta) = vdoc.rows.get(row_idx) else {
        return el();
    };
    let Some(ws) = host.files().sessions.get(&ctx.sid) else {
        return el();
    };
    let Some(doc) = ws.docs.get(&ctx.path) else {
        return el();
    };
    if doc.rev != vdoc.doc_rev {
        return el();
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
    let row_pictures = (vdoc.images
        && row_meta.table_piece().is_none()
        && row_meta.fence_piece().is_none()
        && vdoc
            .body_str(doc.text())
            .and_then(|body| body.get(row_meta.src_range()))
            .is_some_and(super::index::writes_image))
    .then(|| super::FilePictures::new(host, &ctx.sid))
    .flatten();
    let row_memo_key = vdoc.row_key(row_idx);
    let memo_stamp = (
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
        (fence_syntax_state, row_pictures.as_ref().map(super::FilePictures::version)),
    );

    let live_rect = recall.row_live(row_idx as u32);
    let heights_ref = Rc::clone(heights);
    let env_stamp = ctx.env_stamp;

    let inner = memo(format!("{row_memo_key}-inner"), memo_stamp, || {
        let Some(body) = vdoc.body_str(doc.text()) else {
            return el();
        };
        if let Some((table_idx, ordinal)) = row_meta.table_piece() {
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
        if let Some((fence_idx, ordinal)) = row_meta.fence_piece() {
            return super::index::fences::render_piece::<H>(
                &ctx.pal,
                &ctx.sid,
                &ctx.path,
                vdoc,
                body,
                row_meta,
                find_view,
                match_range,
                active_in_row,
                fences,
                host.files().waker.as_ref(),
                fence_idx,
                ordinal,
            );
        }
        let Some(raw_slice) = body.get(row_meta.src_range()) else {
            return el();
        };
        let owned_with_refs;
        let render_src: &str = if row_meta.uses_ref_defs() && !vdoc.ref_defs.is_empty() {
            owned_with_refs = format!("{raw_slice}\n\n{}", vdoc.ref_defs);
            owned_with_refs.as_str()
        } else {
            raw_slice
        };

        let base_off = row_meta.src_start as usize;
        let shifted_matches: Vec<(Vec<Range<usize>>, rune_kit::Highlight)> = match find_view {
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

        let block_keys: Vec<(usize, String)> = vdoc
            .row_headings(row_idx)
            .map(|(rel_at, h_slug)| (rel_at, heading_key(h_slug)))
            .collect();

        build_markdown_slice::<H>(
            &ctx.pal,
            ctx.read_w,
            &ctx.sid,
            &ctx.path,
            &ctx.base,
            &ctx.found,
            render_src,
            MdSliceOpts {
                highlights: shifted_matches,
                block_keys,
                inherited_dir: row_meta.inherited_dir(),
                join_outer_selection: true,
                pictures: row_pictures,
            },
        )
    });

    let shell = if row_meta.top_margin > 0.0 {
        col().w_full().pt(row_meta.top_margin).child(inner)
    } else {
        col().w_full().child(inner)
    };
    shell
        .drawn_rect_into(&live_rect)
        .on_layout_any(move |rect, tx| {
            if let Ok(mut tbl) = heights_ref.try_borrow_mut() {
                tbl.record(env_stamp, rect[2], row_idx, rect[3]);
            }
            tx.live_only();
        })
}

fn truncated_copy_fallback(vdoc: &VirtualDoc, sel: &TextSelection) -> Option<String> {
    let src = vdoc.owned_body.as_deref()?;
    let mut bounds: Option<(usize, usize)> = None;
    for piece in sel.texts().iter().filter(|t| t.is_selected()) {
        if let Some(r) = vdoc.parse_row_index(piece.path()) {
            bounds = Some(bounds.map_or((r, r), |(a, b)| (a.min(r), b.max(r))));
        }
    }
    let (r0, r1) = bounds.unwrap_or((0, vdoc.rows.len().saturating_sub(1)));
    let out = format_plain_range(src, vdoc, r0..(r1 + 1).min(vdoc.rows.len()));
    (!out.is_empty()).then_some(out)
}

/// Source-backed plain-text formatter used if a massive (`> 10,000`-row) selection hits Rune's
/// default `MAX_VIRTUAL_COPY_ROWS` cap (`TextSelection::truncated() == true`).
fn format_plain_range(src: &str, vdoc: &VirtualDoc, rows: Range<usize>) -> String {
    let mut pieces: Vec<([u8; 2], String)> = Vec::new();
    let mut cur = rows.start;
    while cur < rows.end {
        if let Some((fi, ord0)) = vdoc.rows.get(cur).and_then(super::index::RowEntry::fence_piece)
            && let Some(meta) = vdoc.split_fences.get(fi as usize)
        {
            let mut end = cur + 1;
            while end < rows.end
                && vdoc
                    .rows
                    .get(end)
                    .and_then(super::index::RowEntry::fence_piece)
                    .is_some_and(|(f, _)| f == fi)
            {
                end += 1;
            }
            let last_ord = vdoc.rows[end - 1].piece_ordinal;
            let c0 = if ord0 == 0 { meta.body_start as usize } else { vdoc.rows[cur].src_start as usize };
            let c1 = if last_ord.saturating_add(1) >= meta.band_count {
                meta.body_end as usize
            } else {
                vdoc.rows[end - 1].src_end as usize
            };
            if let Some(raw) = src.get(c0..c1.min(src.len())) {
                pieces.push(([2, 2], raw.trim_end_matches('\n').to_owned()));
            }
            cur = end;
            continue;
        }
        let mut end = cur + 1;
        while end < rows.end && vdoc.rows.get(end).and_then(super::index::RowEntry::fence_piece).is_none() {
            end += 1;
        }
        let s0 = vdoc.rows.get(cur).map_or(0, |r| r.src_start as usize);
        let s1 = vdoc.rows.get(end - 1).map_or(src.len(), |r| r.src_end as usize);
        if let Some(span_src) = src.get(s0..s1.min(src.len())) {
            append_plain_blocks(span_src, &vdoc.ref_defs, &mut pieces);
        }
        cur = end;
    }

    let cap: usize = pieces.iter().map(|(_, t)| t.len() + 2).sum();
    let mut out = String::with_capacity(cap);
    let mut prev_after = 0u8;
    for (i, (breaks, text)) in pieces.into_iter().enumerate() {
        if i > 0 {
            let nl = usize::from(prev_after.max(breaks[0]).max(1));
            out.extend(std::iter::repeat_n('\n', nl));
        }
        out.push_str(&text);
        prev_after = breaks[1];
    }
    out
}

fn append_plain_blocks(span_src: &str, ref_defs: &str, pieces: &mut Vec<([u8; 2], String)>) {
    enum Step<'a> {
        Blocks {
            slice: &'a [Block],
            idx: usize,
            cols: usize,
            lists: u32,
            lead: Option<(String, u8)>,
        },
        List {
            start: Option<u64>,
            items: &'a [Vec<Block>],
            idx: usize,
            cols: usize,
            lists: u32,
        },
    }

    let blocks = if !ref_defs.is_empty() && span_src.contains('[') {
        parse_with(&format!("{span_src}\n\n{ref_defs}"), super::DIALECT)
    } else {
        parse_with(span_src, super::DIALECT)
    };
    let mut stack = vec![Step::Blocks {
        slice: &blocks,
        idx: 0,
        cols: 0,
        lists: 0,
        lead: None,
    }];

    while let Some(top) = stack.last_mut() {
        match top {
            Step::Blocks {
                slice,
                idx,
                cols,
                lists,
                lead,
            } => {
                let slice_ref = *slice;
                if *idx >= slice_ref.len() {
                    stack.pop();
                    continue;
                }
                let b = &slice_ref[*idx];
                *idx += 1;
                let here = lead.take();
                match b {
                    Block::Para(inl) | Block::Heading(_, inl) => {
                        let clean = unpad_inline(&inl.text).into_owned();
                        match here {
                            Some((marker, before)) => pieces.push(([before, 1], marker + &clean)),
                            None => pieces.push(([2, 2], clean)),
                        }
                    }
                    Block::Code(s) | Block::Diff(s) | Block::Mermaid(s) => {
                        pieces.push(([2, 2], s.trim_end_matches('\n').to_owned()));
                    }
                    Block::Quote(inner) => {
                        let (c, l) = (*cols, *lists);
                        stack.push(Step::Blocks {
                            slice: inner,
                            idx: 0,
                            cols: c,
                            lists: l,
                            lead: here,
                        });
                    }
                    Block::List { start, items } => {
                        let (c, l) = (*cols, *lists);
                        stack.push(Step::List {
                            start: *start,
                            items,
                            idx: 0,
                            cols: c,
                            lists: l,
                        });
                    }
                    Block::Table(t) => {
                        let fmt_row = |cells: &[Inline]| {
                            cells
                                .iter()
                                .map(|c| unpad_inline(&c.text).into_owned())
                                .collect::<Vec<_>>()
                                .join("\t")
                        };
                        let all: Vec<String> = std::iter::once(fmt_row(&t.head))
                            .chain(t.rows.iter().map(|r| fmt_row(r)))
                            .collect();
                        pieces.push(([1, 1], all.join("\n")));
                    }
                    Block::Image { .. } | Block::Rule => {}
                }
            }
            Step::List {
                start,
                items,
                idx,
                cols,
                lists,
            } => {
                let items_ref = *items;
                if *idx >= items_ref.len() {
                    stack.pop();
                    continue;
                }
                let k = *idx;
                *idx += 1;
                let item_slice = &items_ref[k];
                let (marker_str, width) = match *start {
                    Some(n) => {
                        let m = format!("{}. ", n.saturating_add(k as u64));
                        let w = m.len();
                        (m, w)
                    }
                    None => ("- ".to_owned(), 2usize),
                };
                let full_marker = format!("{}{marker_str}", " ".repeat(*cols));
                let before = if k == 0 && *lists == 0 { 2 } else { 1 };
                let (nc, nl) = (*cols + width, *lists + 1);
                stack.push(Step::Blocks {
                    slice: item_slice,
                    idx: 0,
                    cols: nc,
                    lists: nl,
                    lead: Some((full_marker, before)),
                });
            }
        }
    }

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
    page: bool,
) -> El {
    let key = scroll_key(sid, path);
    if page {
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
        // 75% of (S - GUTTER) by GUTTER/8 per side to get 0.75*S - GUTTER. The 768 pt
        // cap binds before the CSS padding reaches its 134 pt maximum.
        let column = if narrow {
            col().w_full().px(24.0)
        } else {
            col().w_frac(0.75).px(opencode_ui::scroller::GUTTER * 0.125)
        };
        let content = col()
            .w_full()
            .items_center()
            .py(pad_y)
            .child(column.items_center().child(body.w_full().max_w(768.0)));
        let (viewport, content) = match virtual_slot {
            Some(slot) => attach_scroll_recall::<H>(sid, path, slot, viewport, content),
            None => (viewport, content),
        };
        // `scrollbar-gutter: stable` (`document-surface.css:23-26`): the bar's 8 pt gutter is there
        // whether or not the document overflows, inside the sheet's right edge.
        let scroll = opencode_ui::scroller::scroller(key)
            .stable_gutter()
            .build::<H>(p, viewport, content);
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
        return col()
            .key(pane)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(gutter)
            .pt(1.0)
            .pb(gutter)
            .fill(p.layer1)
            .child(sheet);
    }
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
        .child(body.w_full().max_w(super::READ_W));
    let (viewport, content) = match virtual_slot {
        Some(slot) => attach_scroll_recall::<H>(sid, path, slot, viewport, content),
        None => (viewport, content),
    };
    opencode_ui::scroller::scroller(key).build::<H>(p, viewport, content)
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
