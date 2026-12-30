//! Source-backed plain-text fallback for massive (`> 10,000`-row) virtual Markdown selections.

use std::ops::Range;

use rune::TextSelection;
use rune_kit::markdown::{Block, Inline, parse_with};

use super::super::DIALECT;
use super::super::blocks::unpad_inline;
use super::super::index::{RowEntry, VirtualDoc};

#[inline(never)]
pub(super) fn truncated_copy_fallback(vdoc: &VirtualDoc, sel: &TextSelection) -> Option<String> {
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
pub(in super::super) fn format_plain_range(src: &str, vdoc: &VirtualDoc, rows: Range<usize>) -> String {
    let mut pieces: Vec<([u8; 2], String)> = Vec::new();
    let mut cur = rows.start;
    while cur < rows.end {
        if let Some((fi, ord0)) = vdoc.rows.get(cur).and_then(RowEntry::fence_piece)
            && let Some(meta) = vdoc.split_fences.get(fi as usize)
        {
            let mut end = cur + 1;
            while end < rows.end
                && vdoc
                    .rows
                    .get(end)
                    .and_then(RowEntry::fence_piece)
                    .is_some_and(|(f, _)| f == fi)
            {
                end += 1;
            }
            let last_ord = vdoc.rows[end - 1].piece_ordinal;
            let c0 = if ord0 == 0 {
                meta.body_start as usize
            } else {
                vdoc.rows[cur].src_start as usize
            };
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
        while end < rows.end && vdoc.rows.get(end).and_then(RowEntry::fence_piece).is_none() {
            end += 1;
        }
        let s0 = vdoc.rows.get(cur).map_or(0, |r| r.src_start as usize);
        let s1 = vdoc
            .rows
            .get(end - 1)
            .map_or(src.len(), |r| r.src_end as usize);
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
        parse_with(&format!("{span_src}\n\n{ref_defs}"), DIALECT)
    } else {
        parse_with(span_src, DIALECT)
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
