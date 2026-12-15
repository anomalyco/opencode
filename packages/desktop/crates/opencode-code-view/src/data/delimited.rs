//! The document behind a CSV or TSV preview. Drawing and Find must read the same decoded
//! cells: a quote escaped as `""` is one visible character, not two hits in the file source.
//! Mirrors `gui-plugins/src/file/artifact.ts::parseDelimited`. The first retained row is the
//! header; empty lines are omitted, but a row of empty fields separated by a delimiter is real.

use std::ops::Range;

const ROW_LIMIT: usize = 1_000; // Includes the header, as in official.
// Rows virtualize vertically. Until columns virtualize too, leave very wide sheets in the
// source viewer instead of building thousands of off-screen cells for a single visible row.
const COLUMN_LIMIT: usize = 128;

/// The scroll key is scoped to both the session and the open file, never the basename alone.
pub fn scroll_key(sid: &str, path: &str) -> String {
    format!("file-table-{sid}-{path}-scroll")
}

pub fn row_key(row: usize) -> String {
    format!("tr-{row}")
}

/// Formats `"tc-{row}-{column}"` into a caller-owned 48-byte stack buffer with zero heap
/// allocation (`"tc-"` plus two decimal `usize` values is at most 44 bytes).
#[inline]
pub fn format_cell_key(row: usize, column: usize, buf: &mut [u8; 48]) -> &str {
    let mut pos = buf.len();
    let mut c = column;
    loop {
        pos -= 1;
        buf[pos] = b'0' + (c % 10) as u8;
        c /= 10;
        if c == 0 {
            break;
        }
    }
    pos -= 1;
    buf[pos] = b'-';
    let mut r = row;
    loop {
        pos -= 1;
        buf[pos] = b'0' + (r % 10) as u8;
        r /= 10;
        if r == 0 {
            break;
        }
    }
    pos -= 3;
    buf[pos..pos + 3].copy_from_slice(b"tc-");
    std::str::from_utf8(&buf[pos..]).unwrap_or("tc-0-0")
}

pub fn cell_key(row: usize, column: usize) -> String {
    let mut buf = [0u8; 48];
    format_cell_key(row, column, &mut buf).to_owned()
}

/// Sparse rows in document order. Empty trailing cells in shorter rows need no storage.
/// All offsets refer to the contiguous decoded UTF-8 buffer, never to the original CSV markup.
pub struct Table {
    text: Box<str>,
    /// Exclusive byte end in `text` for each contiguous decoded cell (`4 B/cell`).
    cell_ends: Box<[u32]>,
    /// Exclusive cell index end in `cell_ends` for each row (`4 B/row`).
    row_ends: Box<[u32]>,
    /// Intrinsic column widths in character units, capped at the upstream 40ch. Calculated
    /// when the read lands, not when scrolling or when a search result changes.
    widths: Box<[u8]>,
    /// One SEARCH slab row per displayed cell, including embedded newlines in that cell.
    slab: opencode_search::SlabFind,
    pub columns: usize,
    pub total_rows: usize,
}

impl std::fmt::Debug for Table {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Table").field("rows", &self.total_rows).field("columns", &self.columns).finish()
    }
}

fn finish_row(
    text_len: usize,
    row_start: usize,
    cell_ends: &mut Vec<u32>,
    row_ends: &mut Vec<u32>,
    columns: &mut usize,
    total_rows: &mut usize,
) -> Option<()> {
    if *total_rows < ROW_LIMIT {
        cell_ends.push(u32::try_from(text_len).ok()?);
        let end = cell_ends.len();
        *columns = (*columns).max(end - row_start);
        row_ends.push(u32::try_from(end).ok()?);
    }
    *total_rows += 1;
    Some(())
}

impl Table {
    pub fn parse(path: &str, src: &str) -> Option<Self> {
        let ext = std::path::Path::new(path).extension()?.to_str()?;
        let delimiter = if ext.eq_ignore_ascii_case("csv") {
            ','
        } else if ext.eq_ignore_ascii_case("tsv") {
            '\t'
        } else {
            return None;
        };
        if src.len() > super::RENDER_LIMIT || u32::try_from(src.len()).is_err() {
            return None;
        }
        let mut text = String::new();
        let mut cell_ends: Vec<u32> = Vec::new();
        let mut row_ends: Vec<u32> = Vec::new();
        let mut columns = 0usize;
        let mut total_rows = 0usize;
        let mut chars = src.chars().peekable();
        let mut quoted = false;
        let mut field_has_text = false;
        let mut quoted_field = false;
        let mut separated = false;
        let mut row_start = 0;
        while let Some(ch) = chars.next() {
            if quoted {
                if ch == '"' && chars.next_if_eq(&'"').is_none() {
                    quoted = false;
                    continue;
                }
            } else if ch == '"' && !field_has_text {
                quoted = true;
                quoted_field = true;
                continue;
            } else if ch == delimiter {
                if total_rows < ROW_LIMIT {
                    cell_ends.push(u32::try_from(text.len()).ok()?);
                    if cell_ends.len() - row_start >= COLUMN_LIMIT {
                        return None;
                    }
                }
                separated = true;
                field_has_text = false;
                quoted_field = false;
                continue;
            } else if ch == '\r' || ch == '\n' {
                if ch == '\r' {
                    chars.next_if_eq(&'\n');
                }
                if separated || field_has_text || quoted_field {
                    finish_row(
                        text.len(),
                        row_start,
                        &mut cell_ends,
                        &mut row_ends,
                        &mut columns,
                        &mut total_rows,
                    )?;
                }
                row_start = cell_ends.len();
                separated = false;
                field_has_text = false;
                quoted_field = false;
                continue;
            }
            // Past the display limit keep just the parser state and count, not the cell text.
            if total_rows < ROW_LIMIT {
                text.push(ch);
            }
            field_has_text = true;
        }
        if separated || field_has_text || quoted_field {
            finish_row(
                text.len(),
                row_start,
                &mut cell_ends,
                &mut row_ends,
                &mut columns,
                &mut total_rows,
            )?;
        }
        if u32::try_from(text.len()).is_err() {
            return None;
        }
        let mut table = Self {
            text: text.into_boxed_str(),
            cell_ends: cell_ends.into_boxed_slice(),
            row_ends: row_ends.into_boxed_slice(),
            widths: Vec::new().into_boxed_slice(),
            slab: Default::default(),
            columns,
            total_rows,
        };
        let mut widths = vec![1; table.columns];
        let mut slab = opencode_search::SlabFind::default();
        for ((_, col), value) in table.labels() {
            slab.push(value);
            widths[col] = widths[col].max(value.lines().map(|line| line.chars().take(40).count() as u8).max().unwrap_or(0));
        }
        table.widths = widths.into_boxed_slice();
        table.slab = slab;
        Some(table)
    }

    #[inline]
    fn row_range(&self, row: usize) -> Option<Range<usize>> {
        let end = *self.row_ends.get(row)? as usize;
        let start = row
            .checked_sub(1)
            .map_or(0, |prev| self.row_ends[prev] as usize);
        Some(start..end)
    }

    #[inline]
    fn cell_text(&self, at: usize) -> &str {
        let start = at
            .checked_sub(1)
            .map_or(0, |prev| self.cell_ends[prev] as usize);
        let end = self.cell_ends[at] as usize;
        &self.text[start..end]
    }

    pub fn shown(&self) -> usize {
        self.row_ends.len()
    }

    /// Approximate heap bytes owned by this decoded table and its Find slab.
    pub fn estimated_bytes(&self) -> usize {
        self.text
            .len()
            .saturating_add(
                self.cell_ends
                    .len()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                self.row_ends
                    .len()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(self.widths.len())
            .saturating_add(self.slab.estimated_bytes())
    }

    pub fn widths(&self) -> &[u8] {
        &self.widths
    }

    pub fn matches(&self, query: &str) -> Vec<opencode_search::SlabMatch> {
        let mut hits = Vec::new();
        self.slab.find(query, |hit| hits.push(hit));
        hits
    }

    pub fn coordinates(&self, cell: usize) -> Option<(usize, usize)> {
        let cell_u32 = u32::try_from(cell).ok()?;
        let r = self.row_ends.partition_point(|&end| end <= cell_u32);
        let range = self.row_range(r)?;
        Some((r, cell.checked_sub(range.start)?))
    }

    pub fn cell_id(&self, row: usize, column: usize) -> Option<usize> {
        let cells = self.row_range(row)?;
        let at = cells.start.checked_add(column)?;
        (at < cells.end).then_some(at)
    }

    /// Drawing, tooltips and copying use the full cell value rather than the ellipsized text.
    pub fn cell(&self, row: usize, column: usize) -> Option<&str> {
        let at = self.cell_id(row, column)?;
        Some(self.cell_text(at))
    }

    /// SEARCH's unit is a visible cell. Matches cannot cross from one cell to the next, even
    /// though the backing text happens to be contiguous. Coordinates survive scrolling.
    pub fn labels(&self) -> impl Iterator<Item = ((usize, usize), &str)> {
        (0..self.row_ends.len()).flat_map(move |row| {
            let start = row
                .checked_sub(1)
                .map_or(0, |prev| self.row_ends[prev] as usize);
            let end = self.row_ends[row] as usize;
            (start..end)
                .enumerate()
                .map(move |(column, at)| ((row, column), self.cell_text(at)))
        })
    }
}
