//! Zero-DOM streaming RFC 8259 JSON decoder for review [`ChangeList`] payloads (`[...]` or
//! `{"data": [...]}`).
//!
//! Borrows unescaped strings directly from the response buffer, delegates escaped strings to
//! `opencode_kit::json::from_str` (preserving lone UTF-16 surrogate tolerance), skips unused
//! fields (such as raw `before`/`after` bodies) with zero heap allocations, and drops each row's
//! decoded patch string as soon as its `FileDiff` is built.

mod patch;

use std::borrow::Cow;
use std::collections::HashSet;

use rune_kit::diff::{FileDiff, FileStatus};
use serde_json::Value;

use super::review::{
    ChangeList, ReviewFileMeta, normalize_path, parse_diff_fields, sort_review_indices,
};
use patch::scan_raw_json_patch;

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
    entries: Vec<(Option<FileDiff>, ReviewFileMeta)>,
    /// SipHash set of admitted paths (workspace paths are untrusted keys) so first-seen entries
    /// win without storing `(Option<FileDiff>, ReviewFileMeta)` values inside the hash table.
    seen: HashSet<Box<str>>,
    folders: Vec<String>,
    rows: usize,
    more: bool,
}

impl ChangeListBuilder {
    fn new(mode: DecodeMode) -> Self {
        Self {
            mode,
            entries: Vec::new(),
            seen: HashSet::new(),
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
                let raw_path = fd.path();
                if raw_path.is_empty() || self.seen.contains(raw_path) {
                    return;
                }
                let path = raw_path.to_owned();
                let meta = ReviewFileMeta {
                    path,
                    status: fd.status,
                    additions: row.additions.map_or_else(|| fd.additions() as u32, |n| n as u32),
                    deletions: row.deletions.map_or_else(|| fd.deletions() as u32, |n| n as u32),
                    listed: self.entries.len(),
                };
                self.seen.insert(Box::from(meta.path.as_str()));
                self.entries.push((Some(fd), meta));
            }
            DecodeMode::SummaryOnly => {
                let path = normalize_path(raw_file);
                if path.is_empty() || self.seen.contains(path.as_str()) {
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
                    path,
                    status: explicit_status.or(inferred_status).unwrap_or(FileStatus::Modified),
                    additions: row.additions.map_or(pa, |n| n as u32),
                    deletions: row.deletions.map_or(pd, |n| n as u32),
                    listed: self.entries.len(),
                };
                self.seen.insert(Box::from(meta.path.as_str()));
                self.entries.push((None, meta));
            }
        }
    }

    fn finish(self) -> ChangeList {
        drop(self.seen);
        let sorted = sort_review_indices(self.entries.iter().map(|(_, m)| m.path.as_str()));
        let mut files = match self.mode {
            DecodeMode::Full => Vec::with_capacity(sorted.len()),
            DecodeMode::SummaryOnly => Vec::new(),
        };
        let mut meta = Vec::with_capacity(sorted.len());
        let mut slots: Vec<Option<(Option<FileDiff>, ReviewFileMeta)>> =
            self.entries.into_iter().map(Some).collect();
        for idx in sorted {
            if let Some((fd, m)) = slots.get_mut(idx).and_then(Option::take) {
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
