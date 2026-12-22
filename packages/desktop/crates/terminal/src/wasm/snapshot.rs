//! Versioned incremental binary encoding and decoding for [`TerminalSnapshot`] over `terminal.wasm`.
//!
//! Preserves per-row `Arc<TerminalRow>` reuse across snapshots using a synchronized
//! [`WireRowCache`] (`ROW_TAG_REUSE` carries only `(id, content_hash)`).

#![forbid(unsafe_code)]

use std::sync::Arc;

use super::wire::{MAX_TEXT_BYTES, Reader, WIRE_VERSION, WireRowCache, Writer};
use crate::grapheme::Grapheme;
use crate::types::{
    BgSpan, CellFlags, CommandMark, CursorShape, CursorSnapshot, FindHit, FindView, HyperlinkSpan,
    HyperlinkView, MAX_HYPERLINK_BYTES, MAX_HYPERLINK_SPANS, MAX_HYPERLINK_URI_BYTES,
    MAX_HYPERLINK_URIS, RenderedCell, ScrollbarSnapshot, TerminalRow, TerminalSnapshot,
    UnderlineKind,
};

const MAX_ROWS: usize = 4_096;
const MAX_CELLS_PER_ROW: usize = 4_096;
const MAX_BG_SPANS: usize = 4_096;
const MAX_FIND_HITS: u32 = 131_072;
const MAX_MARKS: usize = 4_096;

const ROW_TAG_REUSE: u8 = 0;
const ROW_TAG_FULL: u8 = 1;

const CELL_FLAG_SELECTED: u8 = 1 << 3;
const CELL_FLAG_HAS_UL_COLOR: u8 = 1 << 4;

const BG_FLAG_SELECTED: u8 = 1 << 0;
const BG_FLAG_HAS_COLOR: u8 = 1 << 1;

/// Snapshot decode failure distinguishing a recoverable row-cache miss from a corrupt payload.
pub(crate) enum DecodeSnapshotError {
    CacheMiss,
    Malformed,
}

fn encode_underline(u: UnderlineKind) -> u8 {
    match u {
        UnderlineKind::None => 0,
        UnderlineKind::Single => 1,
        UnderlineKind::Double => 2,
        UnderlineKind::Curly => 3,
        UnderlineKind::Dotted => 4,
        UnderlineKind::Dashed => 5,
    }
}

fn decode_underline(v: u8) -> Option<UnderlineKind> {
    match v {
        0 => Some(UnderlineKind::None),
        1 => Some(UnderlineKind::Single),
        2 => Some(UnderlineKind::Double),
        3 => Some(UnderlineKind::Curly),
        4 => Some(UnderlineKind::Dotted),
        5 => Some(UnderlineKind::Dashed),
        _ => None,
    }
}

pub(crate) fn encode_snapshot(
    snap: &TerminalSnapshot,
    cache: &mut WireRowCache,
    out: &mut Vec<u8>,
) -> Option<()> {
    let mut w = Writer(out);
    w.u32(WIRE_VERSION);
    w.u16(snap.cols);
    w.u16(snap.rows);

    let c = snap.cursor;
    w.u16(c.col);
    w.u16(c.row);
    w.u8(match c.shape {
        CursorShape::Bar => 0,
        CursorShape::Block => 1,
        CursorShape::Underline => 2,
        CursorShape::HollowBlock => 3,
    });
    w.u8(
        u8::from(c.in_viewport)
            | (u8::from(c.wide_tail) << 1)
            | (u8::from(c.visible) << 2)
            | (u8::from(c.blinking) << 3)
            | (u8::from(c.password_input) << 4),
    );

    w.u64(snap.scrollbar.total);
    w.u64(snap.scrollbar.offset);
    w.u64(snap.scrollbar.len);
    w.bool(snap.scrollbar.at_bottom);

    w.rgb(snap.fg);
    w.rgb(snap.bg);
    w.rgb(snap.cursor_color);
    w.f32(snap.selection_alpha);

    w.u8(
        u8::from(snap.alt_screen)
            | (u8::from(snap.mouse_tracking) << 1)
            | (u8::from(snap.mouse_motion) << 2)
            | (u8::from(snap.mouse_sgr_pixels) << 3)
            | (u8::from(snap.bracketed_paste) << 4)
            | (u8::from(snap.focus_reporting) << 5),
    );
    w.u8(snap.kitty_keyboard_flags);
    w.u64(snap.bell_count);
    w.u64(snap.written);
    w.str(&snap.title)?;
    w.str(&snap.pwd)?;

    match &snap.find {
        None => w.u8(0),
        Some(find) => {
            w.u8(1);
            w.u64(find.total as u64);
            w.bool(find.selected.is_some());
            if let Some(sel) = find.selected { w.u64(sel as u64); }
            let hit_count = find.hits.len().min(MAX_FIND_HITS as usize);
            w.u32(hit_count as u32);
            for h in &find.hits[..hit_count] {
                w.u16(h.row); w.u16(h.start); w.u16(h.end); w.bool(h.selected);
            }
        }
    }

    w.u32(u32::try_from(snap.marks.len()).ok()?);
    for &(row, mark) in &snap.marks {
        w.u16(row);
        w.bool(mark.exit.is_some());
        if let Some(code) = mark.exit { w.i32(code); }
        w.u32(mark.ms);
    }

    match &snap.hyperlinks {
        None => w.u8(0),
        Some(links) => {
            w.u8(1);
            w.bool(links.truncated);
            w.u32(u32::try_from(links.uris.len()).ok()?);
            for uri in &links.uris {
                w.str(uri)?;
            }
            w.u32(u32::try_from(links.spans.len()).ok()?);
            for s in &links.spans {
                w.u16(s.row);
                w.u16(s.start);
                w.u16(s.end);
                w.u32(s.uri);
            }
        }
    }

    w.u32(u32::try_from(snap.screen_rows.len()).ok()?);
    let mut newly_sent = Vec::new();
    for row in &snap.screen_rows {
        let reused = cache
            .get(row.id)
            .is_some_and(|prev| Arc::ptr_eq(prev, row) && prev.content_hash == row.content_hash);
        if reused {
            w.u8(ROW_TAG_REUSE);
            w.u128(row.id);
            w.u64(row.content_hash);
            continue;
        }
        encode_row(&mut w, row)?;
        newly_sent.push(Arc::clone(row));
    }
    for row in newly_sent {
        cache.record(row);
    }
    cache.evict(&snap.screen_rows);
    Some(())
}

fn encode_row(w: &mut Writer<'_>, row: &TerminalRow) -> Option<()> {
    w.u8(ROW_TAG_FULL);
    w.u128(row.id);
    w.u64(row.content_hash);
    w.u8(u8::from(row.wrapped) | (u8::from(row.ascii_1to1) << 1));
    w.str(&row.text)?;
    w.u32(u32::try_from(row.cells.len()).ok()?);
    for cell in &row.cells {
        w.u32(cell.grapheme.to_raw());
        w.rgb(cell.fg);
        w.u16(cell.flags.0);
        w.u8(cell.width);
        let packed = encode_underline(cell.underline)
            | if cell.selected { CELL_FLAG_SELECTED } else { 0 }
            | if cell.underline_color.is_some() { CELL_FLAG_HAS_UL_COLOR } else { 0 };
        w.u8(packed);
        if let Some(ul) = cell.underline_color { w.rgb(ul); }
    }
    w.u32(u32::try_from(row.bg_spans.len()).ok()?);
    for span in &row.bg_spans {
        w.u16(span.start_col);
        w.u16(span.end_col);
        let packed = if span.selected { BG_FLAG_SELECTED } else { 0 }
            | if span.color.is_some() { BG_FLAG_HAS_COLOR } else { 0 };
        w.u8(packed);
        if let Some(color) = span.color { w.rgb(color); }
    }
    Some(())
}

pub(crate) fn decode_snapshot(
    bytes: &[u8],
    cache: &mut WireRowCache,
) -> Result<TerminalSnapshot, DecodeSnapshotError> {
    use DecodeSnapshotError::{CacheMiss, Malformed};
    let mut r = Reader::new(bytes);
    if r.u32().ok_or(Malformed)? != WIRE_VERSION { return Err(Malformed); }
    let cols = r.u16().ok_or(Malformed)?;
    let rows = r.u16().ok_or(Malformed)?;

    let cursor_col = r.u16().ok_or(Malformed)?;
    let cursor_row = r.u16().ok_or(Malformed)?;
    let cursor_shape = match r.u8().ok_or(Malformed)? {
        0 => CursorShape::Bar,
        1 => CursorShape::Block,
        2 => CursorShape::Underline,
        3 => CursorShape::HollowBlock,
        _ => return Err(Malformed),
    };
    let cflags = r.u8().ok_or(Malformed)?;
    let cursor = CursorSnapshot {
        col: cursor_col, row: cursor_row, shape: cursor_shape,
        in_viewport: (cflags & 1) != 0, wide_tail: (cflags & (1 << 1)) != 0,
        visible: (cflags & (1 << 2)) != 0, blinking: (cflags & (1 << 3)) != 0,
        password_input: (cflags & (1 << 4)) != 0,
    };

    let scrollbar = ScrollbarSnapshot {
        total: r.u64().ok_or(Malformed)?, offset: r.u64().ok_or(Malformed)?,
        len: r.u64().ok_or(Malformed)?, at_bottom: r.bool().ok_or(Malformed)?,
    };

    let fg = r.rgb().ok_or(Malformed)?;
    let bg = r.rgb().ok_or(Malformed)?;
    let cursor_color = r.rgb().ok_or(Malformed)?;
    let raw_alpha = r.f32().ok_or(Malformed)?;
    let selection_alpha = if raw_alpha.is_finite() { raw_alpha.clamp(0.0, 1.0) } else { 0.25 };

    let mflags = r.u8().ok_or(Malformed)?;
    let kitty_keyboard_flags = r.u8().ok_or(Malformed)?;
    let bell_count = r.u64().ok_or(Malformed)?;
    let written = r.u64().ok_or(Malformed)?;
    let title = r.str(MAX_TEXT_BYTES).ok_or(Malformed)?.to_owned();
    let pwd = r.str(MAX_TEXT_BYTES).ok_or(Malformed)?.to_owned();

    let find = match r.u8().ok_or(Malformed)? {
        0 => None,
        1 => Some(decode_find(&mut r, rows).ok_or(Malformed)?),
        _ => return Err(Malformed),
    };

    let mark_count = r.u32().ok_or(Malformed)? as usize;
    if mark_count > MAX_MARKS { return Err(Malformed); }
    let mut marks = Vec::with_capacity(mark_count);
    for _ in 0..mark_count {
        let row = r.u16().ok_or(Malformed)?;
        let exit = if r.bool().ok_or(Malformed)? { Some(r.i32().ok_or(Malformed)?) } else { None };
        let ms = r.u32().ok_or(Malformed)?;
        if row >= rows { return Err(Malformed); }
        marks.push((row, CommandMark { exit, ms }));
    }

    let hyperlinks = match r.u8().ok_or(Malformed)? {
        0 => None,
        1 => Some(Arc::new(decode_hyperlinks(&mut r, cols, rows).ok_or(Malformed)?)),
        _ => return Err(Malformed),
    };

    let row_count = r.u32().ok_or(Malformed)? as usize;
    if row_count > MAX_ROWS { return Err(Malformed); }
    let mut screen_rows = Vec::with_capacity(row_count);
    let mut newly_decoded = Vec::new();
    for _ in 0..row_count {
        match r.u8().ok_or(Malformed)? {
            ROW_TAG_REUSE => {
                let id = r.u128().ok_or(Malformed)?;
                let content_hash = r.u64().ok_or(Malformed)?;
                let Some(cached) = cache.get(id).filter(|row| row.content_hash == content_hash) else {
                    return Err(CacheMiss);
                };
                screen_rows.push(Arc::clone(cached));
            }
            ROW_TAG_FULL => {
                let arc = Arc::new(decode_row(&mut r).ok_or(Malformed)?);
                newly_decoded.push(Arc::clone(&arc));
                screen_rows.push(arc);
            }
            _ => return Err(Malformed),
        }
    }
    r.finish().ok_or(Malformed)?;
    for row in newly_decoded {
        cache.record(row);
    }
    cache.evict(&screen_rows);

    Ok(TerminalSnapshot {
        cols, rows, screen_rows, cursor, scrollbar, fg, bg, cursor_color, selection_alpha,
        alt_screen: (mflags & 1) != 0, mouse_tracking: (mflags & (1 << 1)) != 0,
        mouse_motion: (mflags & (1 << 2)) != 0, mouse_sgr_pixels: (mflags & (1 << 3)) != 0,
        bracketed_paste: (mflags & (1 << 4)) != 0, focus_reporting: (mflags & (1 << 5)) != 0,
        kitty_keyboard_flags, title, pwd, bell_count, find, marks, hyperlinks, written,
    })
}

fn decode_find(r: &mut Reader<'_>, rows: u16) -> Option<FindView> {
    let total = usize::try_from(r.u64()?).ok()?;
    let selected = if r.bool()? { Some(usize::try_from(r.u64()?).ok()?) } else { None };
    let hit_count = r.u32()?;
    if hit_count > MAX_FIND_HITS { return None; }
    let hit_count = hit_count as usize;
    let mut hits = Vec::with_capacity(hit_count);
    for _ in 0..hit_count {
        let row = r.u16()?;
        let start = r.u16()?;
        let end = r.u16()?;
        let is_selected = r.bool()?;
        if row >= rows || start > end { return None; }
        hits.push(FindHit { row, start, end, selected: is_selected });
    }
    Some(FindView { total, selected, hits })
}

fn decode_hyperlinks(r: &mut Reader<'_>, cols: u16, rows: u16) -> Option<HyperlinkView> {
    let truncated = r.bool()?;
    let uri_count = r.u32()? as usize;
    if uri_count > MAX_HYPERLINK_URIS { return None; }
    let mut uris = Vec::with_capacity(uri_count);
    let mut total_bytes = 0usize;
    for _ in 0..uri_count {
        let s = r.str(MAX_HYPERLINK_URI_BYTES)?;
        if s.is_empty() { return None; }
        total_bytes = total_bytes.checked_add(s.len())?;
        if total_bytes > MAX_HYPERLINK_BYTES { return None; }
        uris.push(Arc::from(s));
    }
    let span_count = r.u32()? as usize;
    if span_count > MAX_HYPERLINK_SPANS || (span_count == 0 && !truncated) { return None; }
    let mut spans = Vec::with_capacity(span_count);
    let mut prev: Option<(u16, u16)> = None;
    for _ in 0..span_count {
        let row = r.u16()?;
        let start = r.u16()?;
        let end = r.u16()?;
        let uri = r.u32()?;
        if row >= rows || start > end || end >= cols || (uri as usize) >= uris.len() { return None; }
        if let Some((pr, pe)) = prev && (row, start) <= (pr, pe) { return None; }
        prev = Some((row, end));
        spans.push(HyperlinkSpan { row, start, end, uri });
    }
    Some(HyperlinkView {
        uris: uris.into_boxed_slice(),
        spans: spans.into_boxed_slice(),
        truncated,
    })
}

fn decode_row(r: &mut Reader<'_>) -> Option<TerminalRow> {
    let id = r.u128()?;
    let content_hash = r.u64()?;
    let rflags = r.u8()?;
    let wrapped = (rflags & 1) != 0;
    let raw_ascii = (rflags & (1 << 1)) != 0;
    let text = r.str(MAX_TEXT_BYTES)?;
    let cell_count = r.u32()? as usize;
    if cell_count > MAX_CELLS_PER_ROW { return None; }
    let mut cells = Vec::with_capacity(cell_count);
    let mut has_hyperlinks = false;
    for _ in 0..cell_count {
        let grapheme = Grapheme::from_raw(r.u32()?);
        if !grapheme.is_empty() {
            if let Some(ch) = grapheme.single_char() {
                if ch == '\0' { return None; }
            } else if let Some((start, end)) = grapheme.slice_range() {
                text.get(start..end)?;
            } else {
                return None;
            }
        }
        let fg = r.rgb()?;
        let flags = CellFlags(r.u16()?);
        has_hyperlinks |= flags.contains(CellFlags::HYPERLINK);
        let width = r.u8()?;
        let packed = r.u8()?;
        let underline = decode_underline(packed & 0x07)?;
        let selected = (packed & CELL_FLAG_SELECTED) != 0;
        let underline_color = if (packed & CELL_FLAG_HAS_UL_COLOR) != 0 { Some(r.rgb()?) } else { None };
        cells.push(RenderedCell { grapheme, underline_color, flags, fg, width, underline, selected });
    }
    let bg_count = r.u32()? as usize;
    if bg_count > MAX_BG_SPANS { return None; }
    let mut bg_spans = Vec::with_capacity(bg_count);
    for _ in 0..bg_count {
        let start_col = r.u16()?;
        let end_col = r.u16()?;
        let packed = r.u8()?;
        let selected = (packed & BG_FLAG_SELECTED) != 0;
        let color = if (packed & BG_FLAG_HAS_COLOR) != 0 { Some(r.rgb()?) } else { None };
        bg_spans.push(BgSpan { start_col, end_col, color, selected });
    }
    let ascii_1to1 = raw_ascii
        && text.is_ascii()
        && text.len() == cells.len()
        && cells.iter().all(|c| {
            c.width == 1
                && !c.flags.contains(CellFlags::WIDE)
                && !c.flags.contains(CellFlags::WIDE_SPACER_TAIL)
                && c.grapheme.slice_range().is_none()
        });
    Some(TerminalRow {
        id, content_hash, wrapped, ascii_1to1, has_hyperlinks,
        cells: cells.into_boxed_slice(), bg_spans: bg_spans.into_boxed_slice(), text: Box::from(text),
    })
}