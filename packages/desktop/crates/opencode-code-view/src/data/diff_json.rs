//! Zero-DOM streaming RFC 8259 JSON decoder for review [`ChangeList`] payloads (`[...]` or
//! `{"data": [...]}`).
//!
//! Borrows unescaped strings directly from the response buffer, delegates escaped strings to
//! `opencode_kit::json::from_str` (preserving lone UTF-16 surrogate tolerance), skips unused
//! fields (such as raw `before`/`after` bodies) with zero heap allocations, and drops each row's
//! decoded patch string as soon as its `FileDiff` is built.

use std::borrow::Cow;
use std::collections::HashMap;

use rune_kit::diff::{FileDiff, FileStatus};
use serde_json::Value;

use super::review::{
    ChangeList, ReviewFileMeta, normalize_path, parse_diff_fields, sort_review_paths,
};

const MAX_JSON_DEPTH: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DecodeMode {
    Full,
    SummaryOnly,
}

#[derive(Default)]
struct RawDiffRow<'a> {
    file: Option<Cow<'a, str>>,
    status: Option<Cow<'a, str>>,
    patch: Option<Cow<'a, str>>,
    /// Raw JSON string slice of `"patch"` (between quotes) used in [`DecodeMode::SummaryOnly`]
    /// as a zero-allocation fallback when explicit `additions`/`deletions` counts are omitted.
    patch_raw: Option<&'a str>,
    additions: Option<u64>,
    deletions: Option<u64>,
    more: bool,
}

struct ChangeListBuilder {
    mode: DecodeMode,
    by_path: HashMap<String, (Option<FileDiff>, ReviewFileMeta)>,
    raw_paths: Vec<String>,
    folders: Vec<String>,
    rows: usize,
    more: bool,
}

impl ChangeListBuilder {
    fn new(mode: DecodeMode) -> Self {
        Self {
            mode,
            by_path: HashMap::new(),
            raw_paths: Vec::new(),
            folders: Vec::new(),
            rows: 0,
            more: false,
        }
    }

    fn push_row(&mut self, row: RawDiffRow<'_>) {
        self.rows += 1;
        if row.more {
            self.more = true;
            return;
        }
        let Some(raw_file) = row.file.as_deref() else {
            return;
        };
        if raw_file.ends_with('/') {
            let folder = normalize_path(raw_file);
            if !folder.is_empty() {
                self.folders.push(folder);
            }
            return;
        }
        match self.mode {
            DecodeMode::Full => {
                let Some(fd) = parse_diff_fields(
                    raw_file,
                    row.status.as_deref().unwrap_or("modified"),
                    row.patch.as_deref().unwrap_or(""),
                ) else {
                    return;
                };
                let path = fd.path().to_owned();
                if path.is_empty() || self.by_path.contains_key(&path) {
                    return;
                }
                let meta = ReviewFileMeta {
                    path: path.clone(),
                    status: fd.status,
                    additions: row.additions.map_or_else(|| fd.additions() as u32, |n| n as u32),
                    deletions: row.deletions.map_or_else(|| fd.deletions() as u32, |n| n as u32),
                    listed: self.raw_paths.len(),
                };
                self.raw_paths.push(path.clone());
                self.by_path.insert(path, (Some(fd), meta));
            }
            DecodeMode::SummaryOnly => {
                let path = normalize_path(raw_file);
                if path.is_empty() || self.by_path.contains_key(&path) {
                    return;
                }
                let explicit_status = match row.status.as_deref() {
                    Some("added") => Some(FileStatus::Added),
                    Some("deleted") => Some(FileStatus::Deleted),
                    Some("renamed") => Some(FileStatus::Renamed),
                    Some("copied") => Some(FileStatus::Copied),
                    _ => None,
                };
                let need_counts = row.additions.is_none() || row.deletions.is_none();
                let (inferred_status, pa, pd) = match row.patch_raw {
                    Some(raw) if need_counts || explicit_status.is_none() => {
                        scan_raw_json_patch(raw, need_counts)
                    }
                    _ => (None, 0, 0),
                };
                let meta = ReviewFileMeta {
                    path: path.clone(),
                    status: explicit_status.or(inferred_status).unwrap_or(FileStatus::Modified),
                    additions: row.additions.map_or(pa, |n| n as u32),
                    deletions: row.deletions.map_or(pd, |n| n as u32),
                    listed: self.raw_paths.len(),
                };
                self.raw_paths.push(path.clone());
                self.by_path.insert(path, (None, meta));
            }
        }
    }

    fn finish(mut self) -> ChangeList {
        let sorted = sort_review_paths(&self.raw_paths);
        let mut files = match self.mode {
            DecodeMode::Full => Vec::with_capacity(sorted.len()),
            DecodeMode::SummaryOnly => Vec::new(),
        };
        let mut meta = Vec::with_capacity(sorted.len());
        for p in sorted {
            if let Some((fd, m)) = self.by_path.remove(&p) {
                if let Some(fd) = fd {
                    files.push(fd);
                }
                meta.push(m);
            }
        }
        ChangeList {
            files,
            meta,
            folders: self.folders,
            count: self.rows.saturating_sub(usize::from(self.more)),
            more: self.more,
        }
    }
}

/// Zero-allocation byte decoder over an already-validated JSON string interior (`"..."` stripped),
/// returning ASCII bytes directly and collapsing any non-ASCII byte or `\uXXXX >= 0x80` to `0x80`.
struct JsonPatchBytes<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonPatchBytes<'a> {
    #[inline]
    fn new(raw: &'a str) -> Self { Self { bytes: raw.as_bytes(), pos: 0 } }

    #[inline]
    fn next_ascii(&mut self) -> Option<u8> {
        let &b = self.bytes.get(self.pos)?;
        if b != b'\\' {
            self.pos += 1;
            return Some(if b < 0x80 { b } else { 0x80 });
        }
        let &esc = self.bytes.get(self.pos + 1)?;
        self.pos += 2;
        Some(match esc {
            b'"' => b'"', b'\\' => b'\\', b'/' => b'/', b'b' => 0x08, b'f' => 0x0c,
            b'n' => b'\n', b'r' => b'\r', b't' => b'\t',
            b'u' => {
                let hex = self.pos.checked_add(4).and_then(|e| self.bytes.get(self.pos..e))?;
                self.pos += 4;
                let mut code = 0u16;
                for &h in hex {
                    let d = match h { b'0'..=b'9' => h - b'0', b'a'..=b'f' => h - b'a' + 10, b'A'..=b'F' => h - b'A' + 10, _ => return Some(0x80) };
                    code = (code << 4) | u16::from(d);
                }
                if code < 0x80 { code as u8 } else { 0x80 }
            }
            _ => 0x80,
        })
    }

    #[inline]
    fn skip_to_eol(&mut self) {
        while let Some(b) = self.next_ascii() {
            if b == b'\n' { break; }
        }
    }

    /// Matches `prefix` against upcoming decoded bytes, returning `(matched, hit_eol)`.
    fn match_prefix(&mut self, prefix: &[u8]) -> (bool, bool) {
        for &want in prefix {
            match self.next_ascii() {
                Some(b) if b == want => {}
                Some(b'\n') | None => return (false, true),
                Some(_) => return (false, false),
            }
        }
        (true, false)
    }

    fn match_prefix_eol(&mut self, prefix: &[u8]) -> bool {
        let (ok, eol) = self.match_prefix(prefix);
        if !eol { self.skip_to_eol(); }
        ok
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderLine {
    Other,
    DiffGit,
    Index,
    OldFile,
    OldDevNull,
    NewDevNull,
    NewFileMode,
    DeletedFileMode,
    RenameFrom,
    CopyFrom,
}

fn classify_header_line(first: u8, iter: &mut JsonPatchBytes<'_>) -> HeaderLine {
    match first {
        b'd' => match iter.next_ascii() {
            Some(b'i') => if iter.match_prefix_eol(b"ff --git ") { HeaderLine::DiffGit } else { HeaderLine::Other },
            Some(b'e') => if iter.match_prefix_eol(b"leted file mode ") { HeaderLine::DeletedFileMode } else { HeaderLine::Other },
            Some(b'\n') | None => HeaderLine::Other,
            Some(_) => { iter.skip_to_eol(); HeaderLine::Other }
        },
        b'I' => if iter.match_prefix_eol(b"ndex: ") { HeaderLine::Index } else { HeaderLine::Other },
        b'n' => if iter.match_prefix_eol(b"ew file mode ") { HeaderLine::NewFileMode } else { HeaderLine::Other },
        b'r' => if iter.match_prefix_eol(b"ename from ") { HeaderLine::RenameFrom } else { HeaderLine::Other },
        b'c' => if iter.match_prefix_eol(b"opy from ") { HeaderLine::CopyFrom } else { HeaderLine::Other },
        b'-' => {
            let (is_old, eol) = iter.match_prefix(b"-- ");
            if !is_old {
                if !eol { iter.skip_to_eol(); }
                return HeaderLine::Other;
            }
            let (is_null, eol) = iter.match_prefix(b"/dev/null");
            if is_null {
                let term = iter.next_ascii();
                let ok = matches!(term, None | Some(b'\n' | b'\r' | b'\t' | b' '));
                if !matches!(term, None | Some(b'\n')) { iter.skip_to_eol(); }
                if ok { HeaderLine::OldDevNull } else { HeaderLine::OldFile }
            } else {
                if !eol { iter.skip_to_eol(); }
                HeaderLine::OldFile
            }
        }
        b'+' => {
            let (is_null, eol) = iter.match_prefix(b"++ /dev/null");
            if is_null {
                let term = iter.next_ascii();
                let ok = matches!(term, None | Some(b'\n' | b'\r' | b'\t' | b' '));
                if !matches!(term, None | Some(b'\n')) { iter.skip_to_eol(); }
                if ok { HeaderLine::NewDevNull } else { HeaderLine::Other }
            } else {
                if !eol { iter.skip_to_eol(); }
                HeaderLine::Other
            }
        }
        _ => { iter.skip_to_eol(); HeaderLine::Other }
    }
}

#[derive(Clone, Copy)]
enum HunkScanState {
    Header,
    Counted { old_rem: u32, new_rem: u32 },
}

/// Parses the remainder of a unified diff hunk header after column-0 `@` (requiring closing
/// `" @@"` delimiter to match `rune-headless`), returning `(Option<(old_count, new_count)>, hit_eol)`.
fn parse_hunk_header(iter: &mut JsonPatchBytes<'_>) -> (Option<(u32, u32)>, bool) {
    let read_u32 = |it: &mut JsonPatchBytes<'_>| -> (Option<u32>, Option<u8>) {
        let mut val: Option<u32> = None;
        while let Some(b) = it.next_ascii() {
            if b.is_ascii_digit() {
                val = Some(val.unwrap_or(0).saturating_mul(10).saturating_add(u32::from(b - b'0')));
            } else {
                return (val, Some(b));
            }
        }
        (val, None)
    };
    let (ok, eol) = iter.match_prefix(b"@ -");
    if !ok { return (None, eol); }
    let (old_start, after_old_start) = read_u32(iter);
    if old_start.is_none() { return (None, matches!(after_old_start, None | Some(b'\n'))); }
    let (old_count, after_old) = match after_old_start {
        Some(b',') => {
            let (c, next) = read_u32(iter);
            let Some(c) = c else { return (None, matches!(next, None | Some(b'\n'))) };
            (c, next)
        }
        other => (1, other),
    };
    if after_old != Some(b' ') { return (None, matches!(after_old, None | Some(b'\n'))); }
    let Some(plus) = iter.next_ascii() else { return (None, true) };
    if plus != b'+' { return (None, plus == b'\n'); }
    let (new_start, after_new_start) = read_u32(iter);
    if new_start.is_none() { return (None, matches!(after_new_start, None | Some(b'\n'))); }
    let (new_count, after_new) = match after_new_start {
        Some(b',') => {
            let (c, next) = read_u32(iter);
            let Some(c) = c else { return (None, matches!(next, None | Some(b'\n'))) };
            (c, next)
        }
        other => (1, other),
    };
    if after_new != Some(b' ') { return (None, matches!(after_new, None | Some(b'\n'))); }
    let (closed, eol) = iter.match_prefix(b"@@");
    if !closed { return (None, eol); }
    (Some((old_count, new_count)), false)
}

/// Scans a raw JSON-escaped `"patch"` slice with zero heap allocations: infers file status from
/// the first file's header (`--- /dev/null`, `+++ /dev/null`, `new/deleted file mode`,
/// `rename/copy from`), and when `count_lines` is true counts `(additions, deletions)` for the
/// first file's hunks (stopping at any second file header, matching `parse_diff_fields`).
fn scan_raw_json_patch(raw: &str, count_lines: bool) -> (Option<FileStatus>, u32, u32) {
    let mut iter = JsonPatchBytes::new(raw);
    let mut state = HunkScanState::Header;
    let (mut status, mut additions, mut deletions) = (None, 0u32, 0u32);
    let (mut seen_diff_git, mut seen_old_file, mut seen_hunk) = (false, false, false);
    while let Some(first) = iter.next_ascii() {
        if first == b'\n' {
            if let HunkScanState::Counted { old_rem, new_rem } = &mut state {
                if *old_rem > 0 && *new_rem > 0 {
                    *old_rem -= 1;
                    *new_rem -= 1;
                    if *old_rem == 0 && *new_rem == 0 { state = HunkScanState::Header; }
                } else {
                    state = HunkScanState::Header;
                }
            }
            continue;
        }
        match state {
            HunkScanState::Header => {
                if first == b'@' {
                    let (counts, hit_eol) = parse_hunk_header(&mut iter);
                    if !hit_eol { iter.skip_to_eol(); }
                    if let Some((old_rem, new_rem)) = counts {
                        if !count_lines { break; }
                        seen_hunk = true;
                        if old_rem > 0 || new_rem > 0 {
                            state = HunkScanState::Counted { old_rem, new_rem };
                        }
                    }
                    continue;
                }
                let hdr = classify_header_line(first, &mut iter);
                let second_file = match hdr {
                    HeaderLine::DiffGit => seen_hunk || seen_diff_git || seen_old_file,
                    HeaderLine::OldFile | HeaderLine::OldDevNull => seen_hunk || seen_old_file,
                    HeaderLine::Index => seen_hunk || seen_old_file || seen_diff_git,
                    _ => false,
                };
                if second_file { break; }
                match hdr {
                    HeaderLine::DiffGit => seen_diff_git = true,
                    HeaderLine::OldFile => seen_old_file = true,
                    HeaderLine::OldDevNull => { seen_old_file = true; status = Some(FileStatus::Added); }
                    HeaderLine::NewDevNull => status = Some(FileStatus::Deleted),
                    HeaderLine::NewFileMode => if status.is_none() { status = Some(FileStatus::Added); },
                    HeaderLine::DeletedFileMode => if status.is_none() { status = Some(FileStatus::Deleted); },
                    HeaderLine::RenameFrom => if status.is_none() { status = Some(FileStatus::Renamed); },
                    HeaderLine::CopyFrom => if status.is_none() { status = Some(FileStatus::Copied); },
                    HeaderLine::Index | HeaderLine::Other => {}
                }
            }
            HunkScanState::Counted { mut old_rem, mut new_rem } => {
                let mut broke_non_hunk = false;
                match first {
                    b'+' if new_rem > 0 => { additions = additions.saturating_add(1); new_rem -= 1; iter.skip_to_eol(); }
                    b'-' if old_rem > 0 => { deletions = deletions.saturating_add(1); old_rem -= 1; iter.skip_to_eol(); }
                    b' ' if old_rem > 0 && new_rem > 0 => { old_rem -= 1; new_rem -= 1; iter.skip_to_eol(); }
                    b'\\' => iter.skip_to_eol(),
                    b'\r' => match iter.next_ascii() {
                        Some(b'\n') if old_rem > 0 && new_rem > 0 => { old_rem -= 1; new_rem -= 1; }
                        Some(b'\n') | None => broke_non_hunk = true,
                        Some(_) => { iter.skip_to_eol(); broke_non_hunk = true; }
                    },
                    b'@' => {
                        let (counts, hit_eol) = parse_hunk_header(&mut iter);
                        if !hit_eol { iter.skip_to_eol(); }
                        if let Some((o, n)) = counts { old_rem = o; new_rem = n; } else { broke_non_hunk = true; }
                    }
                    _ => {
                        broke_non_hunk = true;
                        let hdr = classify_header_line(first, &mut iter);
                        if matches!(hdr, HeaderLine::DiffGit | HeaderLine::Index | HeaderLine::OldFile | HeaderLine::OldDevNull) {
                            break;
                        }
                    }
                }
                state = if broke_non_hunk || (old_rem == 0 && new_rem == 0) {
                    HunkScanState::Header
                } else {
                    HunkScanState::Counted { old_rem, new_rem }
                };
            }
        }
    }
    (status, additions, deletions)
}

pub(super) fn read_value_rows(v: &Value) -> ChangeList {
    let rows = v["data"].as_array().or_else(|| v.as_array()).map_or(&[][..], Vec::as_slice);
    let mut builder = ChangeListBuilder::new(DecodeMode::Full);
    for item in rows {
        builder.push_row(RawDiffRow {
            file: item["file"].as_str().map(Cow::Borrowed),
            status: item["status"].as_str().map(Cow::Borrowed),
            patch: item["patch"].as_str().map(Cow::Borrowed),
            patch_raw: None,
            additions: item["additions"].as_u64(),
            deletions: item["deletions"].as_u64(),
            more: item["more"] == true,
        });
    }
    builder.finish()
}

pub(super) fn read_json_bytes(bytes: &[u8]) -> Result<ChangeList, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    DiffJsonScanner::new(text, DecodeMode::Full).read_root()
}

pub(super) fn read_json_bytes_summary_only(bytes: &[u8]) -> Result<ChangeList, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    DiffJsonScanner::new(text, DecodeMode::SummaryOnly).read_root()
}

struct DiffJsonScanner<'a> {
    src: &'a str,
    pos: usize,
    mode: DecodeMode,
}

impl<'a> DiffJsonScanner<'a> {
    fn new(src: &'a str, mode: DecodeMode) -> Self {
        Self { src, pos: 0, mode }
    }

    #[inline]
    fn bytes(&self) -> &'a [u8] {
        self.src.as_bytes()
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while self
            .bytes()
            .get(self.pos)
            .is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        self.skip_ws();
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected `{}` at byte {}", byte as char, self.pos))
        }
    }

    /// Enters `open`..`close`; returns `Ok(false)` if the container is immediately empty.
    fn enter_container(&mut self, open: u8, close: u8) -> Result<bool, String> {
        self.expect(open)?;
        self.skip_ws();
        if self.peek() == Some(close) {
            self.pos += 1;
            Ok(false)
        } else {
            Ok(true)
        }
    }

    fn next_delim(&mut self, close: u8) -> Result<bool, String> {
        self.skip_ws();
        match self.peek() {
            Some(b',') => {
                self.pos += 1;
                Ok(true)
            }
            Some(c) if c == close => {
                self.pos += 1;
                Ok(false)
            }
            _ => Err(format!("expected `,` or `{}` at byte {}", close as char, self.pos)),
        }
    }

    fn scan_string_end(&mut self) -> Result<(usize, usize, bool), String> {
        self.expect(b'"')?;
        let (start, bytes, mut escaped) = (self.pos, self.bytes(), false);
        while self.pos < bytes.len() {
            match bytes[self.pos] {
                b'"' => {
                    let end = self.pos;
                    self.pos += 1;
                    return Ok((start, end, escaped));
                }
                b'\\' => {
                    escaped = true;
                    let Some(&esc) = bytes.get(self.pos + 1) else {
                        return Err("unterminated string escape".into());
                    };
                    self.pos += 2;
                    match esc {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                        b'u' => {
                            let Some(hex) = self.pos.checked_add(4).and_then(|e| bytes.get(self.pos..e)) else {
                                return Err("truncated \\u escape".into());
                            };
                            if !hex.iter().all(u8::is_ascii_hexdigit) {
                                return Err("invalid \\u escape".into());
                            }
                            self.pos += 4;
                        }
                        _ => return Err("invalid string escape".into()),
                    }
                }
                0x00..=0x1f => return Err(format!("control character at byte {}", self.pos)),
                _ => self.pos += 1,
            }
        }
        Err("unterminated string".into())
    }

    fn read_string(&mut self) -> Result<Cow<'a, str>, String> {
        let (start, end, escaped) = self.scan_string_end()?;
        if !escaped {
            return Ok(Cow::Borrowed(&self.src[start..end]));
        }
        opencode_kit::json::from_str::<String>(&self.src[start - 1..self.pos])
            .map(Cow::Owned)
            .map_err(|e| e.to_string())
    }

    fn consume_digits(&mut self) -> bool {
        let start = self.pos;
        while self.bytes().get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        self.pos > start
    }

    fn scan_number(&mut self) -> Result<&'a str, String> {
        self.skip_ws();
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.consume_digits();
            }
            _ => return Err(format!("invalid number at byte {start}")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.consume_digits() {
                return Err("invalid fraction".into());
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.consume_digits() {
                return Err("invalid exponent".into());
            }
        }
        Ok(&self.src[start..self.pos])
    }

    fn match_literal(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.pos.checked_add(lit.len()).and_then(|e| self.bytes().get(self.pos..e)) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("unexpected token at byte {}", self.pos))
        }
    }

    fn skip_value(&mut self, depth: usize) -> Result<(), String> {
        if depth >= MAX_JSON_DEPTH {
            return Err("nesting limit exceeded".into());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => self.scan_string_end().map(|_| ()),
            Some(b'-' | b'0'..=b'9') => self.scan_number().map(|_| ()),
            Some(b't') => self.match_literal(b"true"),
            Some(b'f') => self.match_literal(b"false"),
            Some(b'n') => self.match_literal(b"null"),
            Some(b'[') => {
                if self.enter_container(b'[', b']')? {
                    loop {
                        self.skip_value(depth + 1)?;
                        if !self.next_delim(b']')? {
                            break;
                        }
                    }
                }
                Ok(())
            }
            Some(b'{') => {
                if self.enter_container(b'{', b'}')? {
                    loop {
                        self.scan_string_end()?;
                        self.expect(b':')?;
                        self.skip_value(depth + 1)?;
                        if !self.next_delim(b'}')? {
                            break;
                        }
                    }
                }
                Ok(())
            }
            _ => Err(format!("unexpected byte at {}", self.pos)),
        }
    }

    fn read_opt_string(&mut self, depth: usize) -> Result<Option<Cow<'a, str>>, String> {
        self.skip_ws();
        if self.peek() == Some(b'"') {
            self.read_string().map(Some)
        } else {
            self.skip_value(depth)?;
            Ok(None)
        }
    }

    fn skip_opt_string_slice(&mut self, depth: usize) -> Result<Option<&'a str>, String> {
        self.skip_ws();
        if self.peek() == Some(b'"') {
            let (start, end, _) = self.scan_string_end()?;
            Ok(Some(&self.src[start..end]))
        } else {
            self.skip_value(depth)?;
            Ok(None)
        }
    }

    fn read_opt_u64(&mut self, depth: usize) -> Result<Option<u64>, String> {
        self.skip_ws();
        if self.peek().is_some_and(|b| b.is_ascii_digit()) {
            Ok(self.scan_number()?.parse::<u64>().ok())
        } else {
            self.skip_value(depth)?;
            Ok(None)
        }
    }

    fn read_row_object(&mut self, depth: usize) -> Result<RawDiffRow<'a>, String> {
        if depth >= MAX_JSON_DEPTH {
            return Err("nesting limit exceeded".into());
        }
        let mut row = RawDiffRow::default();
        if !self.enter_container(b'{', b'}')? {
            return Ok(row);
        }
        let field_depth = depth + 1;
        loop {
            let key = self.read_string()?;
            self.expect(b':')?;
            match key.as_ref() {
                "file" => row.file = self.read_opt_string(field_depth)?,
                "status" => row.status = self.read_opt_string(field_depth)?,
                "patch" => match self.mode {
                    DecodeMode::Full => row.patch = self.read_opt_string(field_depth)?,
                    DecodeMode::SummaryOnly => row.patch_raw = self.skip_opt_string_slice(field_depth)?,
                },
                "additions" => row.additions = self.read_opt_u64(field_depth)?,
                "deletions" => row.deletions = self.read_opt_u64(field_depth)?,
                "more" => {
                    self.skip_ws();
                    if self.peek() == Some(b't') {
                        self.match_literal(b"true")?;
                        row.more = true;
                    } else {
                        self.skip_value(field_depth)?;
                        row.more = false;
                    }
                }
                _ => self.skip_value(field_depth)?,
            }
            if !self.next_delim(b'}')? {
                return Ok(row);
            }
        }
    }

    fn read_rows_array(&mut self, depth: usize) -> Result<ChangeList, String> {
        if depth >= MAX_JSON_DEPTH {
            return Err("nesting limit exceeded".into());
        }
        let mut builder = ChangeListBuilder::new(self.mode);
        if !self.enter_container(b'[', b']')? {
            return Ok(builder.finish());
        }
        let elem_depth = depth + 1;
        loop {
            self.skip_ws();
            if self.peek() == Some(b'{') {
                let row = self.read_row_object(elem_depth)?;
                builder.push_row(row);
            } else {
                self.skip_value(elem_depth)?;
                builder.rows += 1;
            }
            if !self.next_delim(b']')? {
                return Ok(builder.finish());
            }
        }
    }

    fn read_root(&mut self) -> Result<ChangeList, String> {
        self.skip_ws();
        let out = match self.peek() {
            None => return Err("unexpected end of input".into()),
            Some(b'[') => self.read_rows_array(0)?,
            Some(b'{') => {
                let mut found = None;
                if self.enter_container(b'{', b'}')? {
                    loop {
                        let key = self.read_string()?;
                        self.expect(b':')?;
                        if key.as_ref() == "data" {
                            self.skip_ws();
                            if self.peek() == Some(b'[') {
                                found = Some(self.read_rows_array(1)?);
                            } else {
                                self.skip_value(1)?;
                                found = None;
                            }
                        } else {
                            self.skip_value(1)?;
                        }
                        if !self.next_delim(b'}')? {
                            break;
                        }
                    }
                }
                found.unwrap_or_default()
            }
            _ => {
                self.skip_value(0)?;
                ChangeList::default()
            }
        };
        self.skip_ws();
        if self.pos != self.bytes().len() {
            return Err(format!("trailing data at byte {}", self.pos));
        }
        Ok(out)
    }
}