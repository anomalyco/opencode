//! Selection, scroll reveal, and keyboard navigation (`j`/`k`, `]`/`[`, `←`/`→`, `⌘C`) for [`DiffDocState`].

use std::cmp::Ordering;
use std::collections::HashSet;
use std::io::Write as _;
use std::ops::Range;

use rune::{Key, KeyEvent, Tx};
use rune_kit::diff::{DiffLine, DiffMode, Expand, FileDiff, LineKind, LineRange, LineRef, Side};
use rune_kit::line_selection::{Column, LineEvent};

use super::state::{DiffDocState, DiffRow, FileUi, GapSpan, hunk_end, hunk_first, row_line_in};
use crate::{HEADER_H, KeyMatch};

/// Allocation-free structured row key matching `df{f}[.note|.g{gap}|.c{old}|.o{old}|.n{new}]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKey {
    File(u32),
    Note(u32),
    Gap(u32, u32),
    Ctx(u32, u32),
    Old(u32, u32),
    New(u32, u32),
}

impl RowKey {
    pub(crate) fn file(self) -> usize {
        match self {
            Self::File(f)
            | Self::Note(f)
            | Self::Gap(f, _)
            | Self::Ctx(f, _)
            | Self::Old(f, _)
            | Self::New(f, _) => f as usize,
        }
    }

    pub(crate) fn fmt_into(self, buf: &mut [u8; 32]) -> &str {
        let mut cursor: &mut [u8] = buf;
        let _ = match self {
            Self::File(f) => write!(cursor, "df{f}"),
            Self::Note(f) => write!(cursor, "df{f}.note"),
            Self::Gap(f, gap) => write!(cursor, "df{f}.g{gap}"),
            Self::Ctx(f, old) => write!(cursor, "df{f}.c{old}"),
            Self::Old(f, old) => write!(cursor, "df{f}.o{old}"),
            Self::New(f, new) => write!(cursor, "df{f}.n{new}"),
        };
        let written = 32 - cursor.len();
        std::str::from_utf8(&buf[..written]).unwrap_or("")
    }

    pub(crate) fn into_string(self) -> String {
        let mut buf = [0u8; 32];
        self.fmt_into(&mut buf).to_owned()
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        let rest = s.strip_prefix("df")?;
        let Some((f_str, suffix)) = rest.split_once('.') else {
            return Some(Self::File(parse_u32_canon(rest)?));
        };
        let f = parse_u32_canon(f_str)?;
        if suffix == "note" {
            return Some(Self::Note(f));
        }
        let (&tag, num) = suffix.as_bytes().split_first()?;
        let n = parse_u32_canon(std::str::from_utf8(num).ok()?)?;
        match tag {
            b'g' => Some(Self::Gap(f, n)),
            b'c' => Some(Self::Ctx(f, n)),
            b'o' => Some(Self::Old(f, n)),
            b'n' => Some(Self::New(f, n)),
            _ => None,
        }
    }
}

fn parse_u32_canon(s: &str) -> Option<u32> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0] == b'0') || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    s.parse().ok()
}

pub(super) fn is_file_monotonic(file: &FileDiff, side_lines: &[[Box<[u32]>; 2]]) -> bool {
    let (mut old_cur, mut new_cur) = (1u32, 1u32);
    for (hi, h) in file.hunks.iter().enumerate() {
        let (of, nf) = (hunk_first(h, Side::Old), hunk_first(h, Side::New));
        if of < old_cur || nf < new_cur || (of - old_cur) != (nf - new_cur) {
            return false;
        }
        let (Some(oe), Some(ne)) = (of.checked_add(h.old_count), nf.checked_add(h.new_count)) else {
            return false;
        };
        for (side, first, count) in [(Side::Old, of, h.old_count), (Side::New, nf, h.new_count)] {
            let sl = &side_lines[hi][side as usize];
            if sl.len() != count as usize
                || !sl.iter().enumerate().all(|(k, &li)| h.lines[li as usize].number(side) == Some(first + k as u32))
            {
                return false;
            }
        }
        let len = h.lines.len();
        if !h.lines.iter().enumerate().all(|(i, l)| match (l.kind, l.pair) {
            (LineKind::Added, Some(del)) => {
                del < len && h.lines[del].kind == LineKind::Removed && h.lines[del].pair == Some(i)
            }
            (LineKind::Removed, Some(add)) => {
                add < len && h.lines[add].kind == LineKind::Added && h.lines[add].pair == Some(i)
            }
            _ => true,
        }) {
            return false;
        }
        (old_cur, new_cur) = (oe, ne);
    }
    true
}

fn file_row_range_in(file_rows: &[u32], total_rows: usize, file: usize) -> Range<usize> {
    let Some(&start) = file_rows.get(file) else {
        return 0..0;
    };
    let end = file_rows.get(file + 1).copied().unwrap_or(total_rows as u32);
    (start as usize).min(total_rows)..(end as usize).min(total_rows)
}

#[allow(clippy::too_many_arguments)]
fn row_of_line_in(
    files: &[FileDiff],
    rows: &[DiffRow],
    file_rows: &[u32],
    side_lines: &[Vec<[Box<[u32]>; 2]>],
    gaps: &[Vec<GapSpan>],
    ui: &[FileUi],
    mode: DiffMode,
    file: usize,
    side: Side,
    line: u32,
) -> Option<u32> {
    let range = file_row_range_in(file_rows, rows.len(), file);
    if range.is_empty() {
        return None;
    }
    let slice = &rows[range.clone()];
    let f = files.get(file)?;
    if !ui.get(file).is_some_and(|u| u.monotonic) {
        return slice
            .iter()
            .rposition(|&r| row_line_in(files, r, side) == Some(line))
            .map(|off| (range.start + off) as u32);
    }
    let h = f.hunks.partition_point(|hk| hunk_end(hk, side) <= line);
    if let Some(hunk) = f.hunks.get(h).filter(|hk| hunk_first(hk, side) <= line) {
        let j = *side_lines[file][h][side as usize].get((line - hunk_first(hunk, side)) as usize)? as usize;
        let want_i = match (mode, hunk.lines[j].kind, hunk.lines[j].pair) {
            (DiffMode::Split, LineKind::Added, Some(del)) if del < hunk.lines.len() => del as u32,
            _ => j as u32,
        };
        let hu = h as u32;
        let h_old_first = hunk_first(hunk, Side::Old);
        let off = slice
            .binary_search_by(|&r| match r {
                DiffRow::File(_) | DiffRow::Note(_) => Ordering::Less,
                DiffRow::Gap { gap, .. } => if gap <= hu { Ordering::Less } else { Ordering::Greater },
                DiffRow::Ctx { old, .. } => if old < h_old_first { Ordering::Less } else { Ordering::Greater },
                DiffRow::Line { h: rh, i, .. } => (rh, i).cmp(&(hu, want_i)),
                DiffRow::Pair { h: rh, del, .. } => (rh, del).cmp(&(hu, want_i)),
            })
            .ok()?;
        let row_idx = range.start + off;
        return (row_line_in(files, rows[row_idx], side) == Some(line)).then_some(row_idx as u32);
    }
    let g = *gaps.get(file)?.get(h)?;
    let g_len = g.len?;
    let g_first = if side == Side::Old { g.old } else { g.new };
    if line < g_first || line >= g_first.saturating_add(g_len) {
        return None;
    }
    let (top, _) = ui[file].folds[h].shown(g.len);
    let gap_u = h as u32;
    let split_line = g_first.saturating_add(top);
    let off = slice
        .binary_search_by(|&r| match r {
            DiffRow::File(_) | DiffRow::Note(_) => Ordering::Less,
            DiffRow::Line { h: rh, .. } | DiffRow::Pair { h: rh, .. } => {
                if rh < gap_u { Ordering::Less } else { Ordering::Greater }
            }
            DiffRow::Gap { gap: rg, .. } => match rg.cmp(&gap_u) {
                Ordering::Equal => if line < split_line { Ordering::Greater } else { Ordering::Less },
                ord => ord,
            },
            DiffRow::Ctx { old, new, .. } => {
                let n = if side == Side::Old { old } else { new };
                n.cmp(&line)
            }
        })
        .ok()?;
    Some((range.start + off) as u32)
}

impl DiffDocState {
    pub(crate) fn row_key(&self, r: DiffRow) -> RowKey {
        match r {
            DiffRow::File(f) => RowKey::File(f),
            DiffRow::Note(f) => RowKey::Note(f),
            DiffRow::Gap { f, gap } => RowKey::Gap(f, gap),
            DiffRow::Ctx { f, old, .. } => RowKey::Ctx(f, old),
            DiffRow::Line { f, h, i } => {
                let l = &self.files[f as usize].hunks[h as usize].lines[i as usize];
                match l.kind {
                    LineKind::Context => RowKey::Ctx(f, l.old.unwrap_or(0)),
                    LineKind::Removed => RowKey::Old(f, l.old.unwrap_or(0)),
                    LineKind::Added => RowKey::New(f, l.new.unwrap_or(0)),
                }
            }
            DiffRow::Pair { f, h, del, .. } => RowKey::Old(
                f,
                self.files[f as usize].hunks[h as usize].lines[del as usize]
                    .old
                    .unwrap_or(0),
            ),
        }
    }

    pub(crate) fn row_key_at(&self, i: usize) -> Option<RowKey> {
        self.rows.get(i).map(|&r| self.row_key(r))
    }

    pub(crate) fn row_key_string(&self, i: usize) -> Option<String> {
        self.row_key_at(i).map(RowKey::into_string)
    }

    pub(crate) fn find_row_key(&self, key: RowKey) -> Option<usize> {
        let range = file_row_range_in(&self.file_rows, self.rows.len(), key.file());
        self.rows[range.clone()]
            .iter()
            .position(|&r| self.row_key(r) == key)
            .map(|off| range.start + off)
    }

    pub(crate) fn row_of_line(&self, file: usize, side: Side, line: u32) -> Option<u32> {
        row_of_line_in(
            &self.files,
            &self.rows,
            &self.file_rows,
            &self.side_lines,
            &self.gaps,
            &self.ui,
            self.mode,
            file,
            side,
            line,
        )
    }
    pub fn selection(&self) -> Option<LineRange> {
        self.lines.selected().map(LineRange::from)
    }

    /// Selects `sel`, ending any press on the line numbers.
    pub fn set_selection(&mut self, sel: Option<LineRange>) {
        let _ = self.lines.step(LineEvent::Set(sel.map(LineRange::lines)), |_| None);
    }

    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection()?;
        let side = sel.start.side;
        let (a, b) = self.selected_rows(&sel)?;
        let mut out = Vec::new();
        for r in a..=b {
            if let Some(n) = self.row_line(self.rows[r as usize], side) {
                out.push(self.side_line(sel.file, side, n).unwrap_or_default().to_owned());
            }
        }
        Some(out.join("\n"))
    }

    fn selected_rows(&self, sel: &LineRange) -> Option<(u32, u32)> {
        let a = self.row_of_line(sel.file, sel.start.side, sel.start.line)?;
        let b = self.row_of_line(sel.file, sel.end.side, sel.end.line)?;
        Some((a.min(b), a.max(b)))
    }

    pub(crate) fn row_selected(&self, r: usize) -> bool {
        let Some(sel) = self.selection() else { return false };
        let Some((a, b)) = self.selected_rows(&sel) else { return false };
        self.rows[r].file() == sel.file && (a as usize..=b as usize).contains(&r)
    }

    /// A press on line `at`'s number (rune-kit's shared gesture, as Pierre's line numbers).
    pub(crate) fn press_line(&mut self, file: usize, at: LineRef, shift: bool) {
        let event = LineEvent::Press { at: DiffLine { file, at }, column: Column::Numbers, shift };
        let (files, rows, file_rows, side_lines, gaps, ui, mode) =
            (&self.files, &self.rows, &self.file_rows, &self.side_lines, &self.gaps, &self.ui, self.mode);
        let _ = self.lines.step(event, |p| {
            row_of_line_in(files, rows, file_rows, side_lines, gaps, ui, mode, p.file, p.at.side, p.at.line)
        });
    }

    /// The held press reached line `at`; a row without one (a fold) sends nothing.
    pub(crate) fn drag_to(&mut self, file: usize, at: LineRef) {
        let _ = self.lines.step(LineEvent::Move { at: DiffLine { file, at } }, |_| None);
    }

    /// A click on line `at`'s code: it selects that line, or clears it when it was the
    /// selection (`selection-machine.ts`, the `text` column).
    pub(crate) fn click_code(&mut self, file: usize, at: LineRef) {
        let (files, rows, file_rows, side_lines, gaps, ui, mode) =
            (&self.files, &self.rows, &self.file_rows, &self.side_lines, &self.gaps, &self.ui, self.mode);
        let _ = self.lines.step(
            LineEvent::Press { at: DiffLine { file, at }, column: Column::Text, shift: false },
            |p| row_of_line_in(files, rows, file_rows, side_lines, gaps, ui, mode, p.file, p.at.side, p.at.line),
        );
        let _ = self.lines.step(LineEvent::Release, |_| None);
    }

    /// The one selected line, while a press on its number waits to see whether it drags.
    pub(crate) fn unselecting(&self) -> Option<LineRange> {
        match self.lines {
            rune_kit::line_selection::LineSelection::Unselecting { line } => Some(LineRange::from(line)),
            _ => None,
        }
    }

    pub(crate) fn release_line(&mut self) -> Option<LineRange> {
        let _ = self.lines.step(LineEvent::Release, |_| None);
        self.selection()
    }

    pub(crate) fn cancel_line(&mut self) {
        let _ = self.lines.step(LineEvent::Cancel, |_| None);
    }

    pub(crate) fn copy_side(&self) -> Side {
        self.copy_side
    }

    pub(crate) fn set_copy_side(&mut self, side: Side) {
        self.copy_side = side;
    }

    pub fn visible_file(&self) -> usize {
        self.visible
    }

    pub fn scroll_to_file(&mut self, file: usize, tx: &mut Tx) {
        if self.only.is_some_and(|o| o != file) {
            return;
        }
        let Some(&r) = self.file_rows.get(file).filter(|&&r| (r as usize) < self.rows.len()) else {
            return;
        };
        tx.instant();
        self.reveal_at_top(r, tx);
        self.visible = file;
        self.nav = Some(r);
    }

    pub fn scroll_to_line(&mut self, file: usize, at: LineRef, tx: &mut Tx) {
        if self.collapsed(file) {
            self.set_collapsed(file, false);
        }
        if self.row_of_line(file, at.side, at.line).is_none()
            && let Some(gap) = self.gaps.get(file).and_then(|gs| {
                gs.iter().position(|g| {
                    let first = if at.side == Side::Old { g.old } else { g.new };
                    at.line >= first && g.len.is_none_or(|n| at.line < first + n)
                })
            })
        {
            let _ = self.expand(file, gap, Expand::All);
        }
        let Some(r) = self.row_of_line(file, at.side, at.line) else { return };
        tx.instant();
        self.reveal_below_header(r, tx);
        self.visible = file;
        self.nav = Some(r);
    }

    pub fn next_hunk(&mut self, forward: bool, tx: &mut Tx) -> bool {
        let from = self.position();
        let target = if forward {
            self.hunk_rows.iter().copied().find(|&r| r > from)
        } else {
            self.hunk_rows.iter().rev().copied().find(|&r| r < from)
        };
        let Some(r) = target else { return false };
        tx.instant();
        self.reveal_below_header(r, tx);
        self.visible = self.rows[r as usize].file();
        self.nav = Some(r);
        true
    }

    pub fn next_file(&mut self, forward: bool, tx: &mut Tx) -> bool {
        if self.files.is_empty() {
            return false;
        }
        let at = self.visible.min(self.files.len() - 1);
        let len = self.files.len();
        let target = if forward {
            (at + 1) % len
        } else {
            (at + len - 1) % len
        };
        self.scroll_to_file(target, tx);
        true
    }

    fn position(&self) -> u32 {
        if let Some(n) = self.nav
            && self.visible_rows.contains(&(n as usize))
        {
            return n;
        }
        let top = self.row_below_header();
        match (self.nav, top) {
            (_, Some(t)) => t,
            (Some(n), None) => n,
            (None, None) => 0,
        }
    }

    fn row_below_header(&self) -> Option<u32> {
        if self.visible_rows.is_empty() {
            return None;
        }
        let mut r = self.visible_rows.start;
        if self.sticky().is_some() {
            let mut room = 0.0;
            while r + 1 < self.rows.len() && room < HEADER_H {
                room += self.estimate(r);
                r += 1;
            }
        }
        Some(r as u32)
    }

    /// Whether row `r` is a line of code (not a file's header, a note or a fold).
    pub(super) fn is_line(&self, r: usize) -> bool {
        matches!(self.rows.get(r), Some(DiffRow::Line { .. } | DiffRow::Ctx { .. } | DiffRow::Pair { .. }))
    }

    /// The line row that is the diff's Tab stop: the cursor, else the first line.
    pub(super) fn cursor_row(&self) -> Option<usize> {
        self.cursor
            .map(|c| c as usize)
            .filter(|&c| self.is_line(c))
            .or_else(|| (0..self.rows.len()).find(|&r| self.is_line(r)))
    }

    /// Up, Down, Home, End, Page Up and Page Down with focus on a line: the cursor moves to
    /// the next line (past headers and folds), takes focus and comes into view. True when the
    /// key was the cursor's.
    pub fn line_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift {
            return false;
        }
        let Some(at) = tx
            .focused()
            .and_then(RowKey::parse)
            .and_then(|rk| self.find_row_key(rk))
            .filter(|&r| self.is_line(r))
        else {
            return false;
        };
        let lines = |range: Box<dyn Iterator<Item = usize>>| range.filter(|&r| self.is_line(r)).collect::<Vec<_>>();
        let to = match ev.key {
            Key::Down => (at + 1..self.rows.len()).find(|&r| self.is_line(r)),
            Key::Up => (0..at).rev().find(|&r| self.is_line(r)),
            Key::Home => (0..self.rows.len()).find(|&r| self.is_line(r)),
            Key::End => (0..self.rows.len()).rev().find(|&r| self.is_line(r)),
            Key::PageDown => lines(Box::new(at + 1..self.rows.len())).into_iter().take(20).next_back(),
            Key::PageUp => lines(Box::new((0..at).rev())).into_iter().take(20).next_back(),
            _ => return false,
        };
        if let Some(to) = to
            && let Some(key) = self.row_key_string(to)
        {
            tx.instant();
            self.cursor = Some(to as u32);
            tx.scroll_into_view(key.clone());
            tx.focus(key, true);
        }
        true
    }

    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx, keys: &dyn KeyMatch) -> bool {
        if self.find_key(ev, tx, keys) {
            return true;
        }
        match &ev.key {
            _ if tx.focused().is_some() && !keys.is_copy_selection(ev, tx) => false,
            Key::Left if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.shift => {
                self.next_file(false, tx)
            }
            Key::Right if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.shift => {
                self.next_file(true, tx)
            }
            Key::Text(t) if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt => match t.as_str() {
                "j" => self.next_hunk(true, tx),
                "k" => self.next_hunk(false, tx),
                "]" => self.next_file(true, tx),
                "[" => self.next_file(false, tx),
                _ => false,
            },
            Key::Escape if self.selection().is_some() => {
                tx.instant();
                self.set_selection(None);
                true
            }
            _ if keys.is_copy_selection(ev, tx) => match self.selected_text() {
                Some(text) => {
                    tx.copy(text);
                    true
                }
                None => false,
            },
            _ => false,
        }
    }

    pub(crate) fn reveal_at_top(&self, r: u32, tx: &mut Tx) {
        if let Some(last) = self.rows.len().checked_sub(1).and_then(|i| self.row_key_string(i)) {
            tx.scroll_into_view(last);
        }
        if let Some(k) = self.row_key_string(r as usize) {
            tx.scroll_into_view(k);
        }
    }

    pub(crate) fn reveal_below_header(&self, r: u32, tx: &mut Tx) {
        let mut top = r as usize;
        if !self.hide_file_headers {
            let mut room = 0.0;
            while top > 0 && room < HEADER_H {
                if matches!(self.rows[top], DiffRow::File(_)) {
                    break;
                }
                top -= 1;
                room += self.estimate(top);
            }
        }
        self.reveal_at_top(top as u32, tx);
    }

    /// Approximate heap bytes owned by the shared `files` buffer alone.
    pub fn files_estimated_bytes(&self) -> usize {
        if self.files.is_empty() {
            return 0;
        }
        let mut total = self.files.capacity().saturating_mul(std::mem::size_of::<FileDiff>());
        for f in self.files.iter() {
            total = total
                .saturating_add(f.old_path.as_ref().map_or(0, String::capacity))
                .saturating_add(f.new_path.as_ref().map_or(0, String::capacity));
            if let Some(first) = f.hunks.first() {
                total = total.saturating_add(f.hunks.capacity().saturating_mul(std::mem::size_of_val(first)));
            }
            for hk in &f.hunks {
                total = total.saturating_add(hk.section.capacity());
                for line in &hk.lines {
                    total = total.saturating_add(std::mem::size_of_val(line)).saturating_add(line.text.capacity());
                }
            }
        }
        total
    }

    fn per_viewer_estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        for (k, src) in self.full_texts.iter() {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(src.text().len())
                .saturating_add((src.len() as usize).saturating_mul(std::mem::size_of::<(u32, u32)>()));
        }
        if let Ok(chunks) = self.chunks.try_borrow() {
            for c in chunks.values() {
                total = total.saturating_add(c.estimated_bytes());
            }
            total = total.saturating_add(chunks.capacity().saturating_mul(std::mem::size_of::<((u32, Side, u32), std::sync::Arc<crate::HighlightChunk>)>()));
        }
        total
            .saturating_add(self.rows.capacity().saturating_mul(std::mem::size_of::<DiffRow>()))
            .saturating_add(self.file_rows.capacity().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(self.hunk_rows.capacity().saturating_mul(std::mem::size_of::<u32>()))
    }

    /// Approximate heap bytes retained by diff hunks, full-file texts, highlight chunks, and rows.
    pub fn estimated_bytes(&self) -> usize {
        self.files_estimated_bytes().saturating_add(self.per_viewer_estimated_bytes())
    }

    /// Like [`Self::estimated_bytes`], counting each shared `Rc<Vec<FileDiff>>` at most once across
    /// viewers and cache entries tracked in `seen_files`.
    pub fn estimated_bytes_dedup(&self, seen_files: &mut HashSet<usize>) -> usize {
        let files = if !self.files.is_empty() && seen_files.insert(self.files_ptr()) {
            self.files_estimated_bytes()
        } else {
            0
        };
        files.saturating_add(self.per_viewer_estimated_bytes())
    }
}
