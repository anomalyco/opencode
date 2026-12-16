use rune_kit::diff::FileStatus;

/// Zero-allocation byte decoder over an already-validated JSON string interior (`"..."` stripped),
/// returning ASCII bytes directly and collapsing any non-ASCII byte or `\uXXXX >= 0x80` to `0x80`.
struct JsonPatchBytes<'a> {
    raw: &'a str,
    pos: usize,
}

impl<'a> JsonPatchBytes<'a> {
    #[inline]
    fn new(raw: &'a str) -> Self { Self { raw, pos: 0 } }

    /// Returns the next decoded ASCII byte (collapsing non-ASCII to `0x80`), skipping ANSI CSI
    /// (`ESC [ ...`) and two-byte Fe (`ESC 0x40..=0x5f`) sequences to match
    /// `rune_kit::diff::strip_ansi` without allocating.
    #[inline]
    fn next_ascii(&mut self) -> Option<u8> {
        let b = self.next_raw_ascii()?;
        if b != 0x1b {
            return Some(b);
        }
        self.skip_ansi_after_esc()
    }

    #[cold]
    fn skip_ansi_after_esc(&mut self) -> Option<u8> {
        loop {
            if !self.skip_one_ansi() {
                return Some(0x1b);
            }
            let next = self.next_raw_ascii()?;
            if next != 0x1b {
                return Some(next);
            }
        }
    }

    #[cold]
    fn skip_one_ansi(&mut self) -> bool {
        let after_esc = self.pos;
        match self.next_raw_ascii() {
            Some(b'[') => {
                let mut saved = self.pos;
                let mut cur = self.next_raw_ascii();
                while cur.is_some_and(|c| (0x30..=0x3f).contains(&c)) {
                    saved = self.pos;
                    cur = self.next_raw_ascii();
                }
                while cur.is_some_and(|c| (0x20..=0x2f).contains(&c)) {
                    saved = self.pos;
                    cur = self.next_raw_ascii();
                }
                if cur.is_some_and(|c| !(0x40..=0x7e).contains(&c)) {
                    self.pos = saved;
                }
                true
            }
            Some(0x40..=0x5f) | None => true,
            Some(_) => {
                self.pos = after_esc;
                false
            }
        }
    }

    /// Skips ANSI escapes and leading Unicode whitespace (`char::is_whitespace`, matching
    /// `str::trim_start()`), returning `(first_byte, indented)` where non-ASCII collapses to
    /// `0x80` and `indented` is true when whitespace preceded `first_byte` on the same line.
    #[inline]
    fn next_after_leading_ws(&mut self) -> Option<(u8, bool)> {
        let mut indented = false;
        loop {
            let ch = self.next_raw_char()?;
            if ch == '\x1b' && self.skip_one_ansi() {
                continue;
            }
            if ch.is_whitespace() {
                indented = ch != '\n';
                continue;
            }
            return Some((if ch.is_ascii() { ch as u8 } else { 0x80 }, indented));
        }
    }

    #[inline]
    fn next_raw_char(&mut self) -> Option<char> {
        let &b = self.raw.as_bytes().get(self.pos)?;
        if b.is_ascii() && b != b'\\' {
            self.pos += 1;
            return Some(char::from(b));
        }
        self.next_raw_char_slow()
    }

    #[cold]
    fn next_raw_char_slow(&mut self) -> Option<char> {
        let bytes = self.raw.as_bytes();
        let &b = bytes.get(self.pos)?;
        if !b.is_ascii() {
            let ch = self.raw.get(self.pos..)?.chars().next()?;
            self.pos += ch.len_utf8();
            return Some(ch);
        }
        if bytes.get(self.pos + 1) == Some(&b'u') {
            self.pos += 2;
            let code = self.read_hex4()?;
            return Some(char::from_u32(u32::from(code)).unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        self.next_raw_ascii().map(char::from)
    }

    fn read_hex4(&mut self) -> Option<u16> {
        let hex = self.pos.checked_add(4).and_then(|e| self.raw.as_bytes().get(self.pos..e))?;
        self.pos += 4;
        let mut code = 0u16;
        for &h in hex {
            let d = match h { b'0'..=b'9' => h - b'0', b'a'..=b'f' => h - b'a' + 10, b'A'..=b'F' => h - b'A' + 10, _ => return Some(0xfffd) };
            code = (code << 4) | u16::from(d);
        }
        Some(code)
    }

    #[inline]
    fn next_raw_ascii(&mut self) -> Option<u8> {
        let bytes = self.raw.as_bytes();
        let &b = bytes.get(self.pos)?;
        if b != b'\\' {
            self.pos += 1;
            return Some(if b < 0x80 { b } else { 0x80 });
        }
        let &esc = bytes.get(self.pos + 1)?;
        self.pos += 2;
        Some(match esc {
            b'"' => b'"', b'\\' => b'\\', b'/' => b'/', b'b' => 0x08, b'f' => 0x0c,
            b'n' => b'\n', b'r' => b'\r', b't' => b'\t',
            b'u' => {
                let code = self.read_hex4()?;
                if code < 0x80 { code as u8 } else { 0x80 }
            }
            _ => 0x80,
        })
    }

    #[inline]
    fn skip_to_eol(&mut self) {
        // `b'\n'` (`0x0a`) never appears inside an ANSI CSI or two-byte Fe sequence.
        while let Some(b) = self.next_raw_ascii() {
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
pub(super) fn scan_raw_json_patch(raw: &str, count_lines: bool) -> (Option<FileStatus>, u32, u32) {
    let mut iter = JsonPatchBytes::new(raw);
    let mut state = HunkScanState::Header;
    let (mut status, mut additions, mut deletions) = (None, 0u32, 0u32);
    let (mut seen_diff_git, mut seen_old_file, mut seen_hunk) = (false, false, false);
    // Trim leading Unicode whitespace (after ANSI stripping) only before an initial bare `@@ `
    // hunk header to match `review.rs::parse_diff_fields`, leaving later lines and indented
    // hunk-body `@@` lines untrimmed.
    let mut pending = match iter.next_after_leading_ws() {
        Some((b, true)) if b != b'@' => {
            iter.skip_to_eol();
            None
        }
        Some((b, _)) => Some(b),
        None => return (None, 0, 0),
    };
    while let Some(first) = pending.take().or_else(|| iter.next_ascii()) {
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
