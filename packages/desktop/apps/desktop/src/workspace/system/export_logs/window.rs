//! Line-level 24-hour retention filter for exported `.log` and `.jsonl` payloads.
//!
//! Scans bytes in linear time with bounded per-line timestamp parsing (no regex, no heap
//! allocation during timestamp inspection) so long-lived log files stay within the 24-hour export
//! window while keeping multi-line continuation blocks attached to their owning entry.

#![forbid(unsafe_code)]

/// Maximum leading ASCII whitespace bytes skipped before inspecting a line's prefix.
const MAX_LEADING_WS: usize = 64;
/// Maximum bytes scanned from a line start for non-JSON timestamp prefixes.
const MAX_PREFIX_BYTES: usize = 64;
/// Maximum bytes scanned from a JSON object's opening `{` for top-level timestamp keys.
const MAX_JSON_KEY_SCAN: usize = 256;
/// Maximum bytes inspected for a single ISO-8601 or integer JSON timestamp value.
const MAX_TS_VALUE_BYTES: usize = 64;

/// Result of applying the 24-hour line filter to a single log payload.
pub(super) enum WindowOutcome {
    /// No recognized timestamp appeared anywhere in the file; caller keeps raw bytes as-is.
    Undated,
    /// Every timestamped entry fell before `cutoff_ms`; caller omits the file from the archive.
    AllOutsideWindow,
    /// Filtered payload to pass to redaction.
    Filtered {
        bytes: Vec<u8>,
        trimmed_old: bool,
        partial_first_already_dropped: bool,
    },
}

#[derive(Clone, Copy)]
enum State {
    /// Non-truncated input, zero timestamps seen yet; `scan[..leading_end]` is buffered pending
    /// the first timestamp.
    BeforeFirstTimestamp { leading_end: usize },
    /// Truncated tail, zero timestamps seen yet; orphan leading lines are discarded so a split
    /// pre-cutoff entry or PEM body is never flushed ahead of the first complete entry.
    BeforeFirstTimestampTruncated,
    /// Dropping initial entries older than `cutoff_ms` before any entry has been retained.
    DroppingInitialOld,
    /// Dropping entries older than `cutoff_ms` after at least one recent entry was retained.
    DroppingOldAfterKeep,
    /// Currently retaining entries at or after `cutoff_ms` and their continuation lines.
    KeepingRecent { trimmed_old: bool },
}

enum Event {
    Timestamp(i64),
    Continuation { line_end: usize },
}

enum Decision {
    Buffer,
    Drop,
    Keep,
    FlushBufferedAndKeep(usize),
}

fn step(state: &mut State, event: Event, cutoff_ms: i64) -> Decision {
    match (*state, event) {
        (State::BeforeFirstTimestamp { .. }, Event::Continuation { line_end }) => {
            *state = State::BeforeFirstTimestamp { leading_end: line_end };
            Decision::Buffer
        }
        (State::BeforeFirstTimestamp { leading_end }, Event::Timestamp(ts)) => {
            if ts >= cutoff_ms {
                *state = State::KeepingRecent { trimmed_old: false };
                Decision::FlushBufferedAndKeep(leading_end)
            } else {
                *state = State::DroppingInitialOld;
                Decision::Drop
            }
        }
        (State::BeforeFirstTimestampTruncated, Event::Continuation { .. }) => Decision::Drop,
        (State::BeforeFirstTimestampTruncated, Event::Timestamp(ts)) => {
            if ts >= cutoff_ms {
                *state = State::KeepingRecent { trimmed_old: false };
                Decision::Keep
            } else {
                *state = State::DroppingInitialOld;
                Decision::Drop
            }
        }
        (State::DroppingInitialOld | State::DroppingOldAfterKeep, Event::Timestamp(ts))
            if ts >= cutoff_ms =>
        {
            *state = State::KeepingRecent { trimmed_old: true };
            Decision::Keep
        }
        (State::DroppingInitialOld | State::DroppingOldAfterKeep, _) => Decision::Drop,
        (State::KeepingRecent { .. }, Event::Timestamp(ts)) if ts < cutoff_ms => {
            *state = State::DroppingOldAfterKeep;
            Decision::Drop
        }
        (State::KeepingRecent { .. }, _) => Decision::Keep,
    }
}

/// Returns whether `entry_name` should undergo line-level 24-hour window filtering.
pub(super) fn should_filter_entry(entry_name: &str) -> bool {
    if entry_name == "desktop/last-fault.txt" {
        return false;
    }
    let bytes = entry_name.as_bytes();
    ends_with_ascii_ci(bytes, b".log") || ends_with_ascii_ci(bytes, b".jsonl")
}

/// Matches `redact::Redactor::redact_log_file`'s JSONL classification so truncated tails without
/// a newline keep `UNPARSEABLE_JSONL_PLACEHOLDER`.
fn is_jsonl_entry(entry_name: &str) -> bool {
    matches!(
        entry_name,
        "desktop/browser-page.log"
            | "desktop/browser-page.prev.log"
            | "desktop/browser-tunnel.log"
            | "desktop/browser-tunnel.prev.log"
    ) || ends_with_ascii_ci(entry_name.as_bytes(), b".jsonl")
}

/// Drops timestamped entries (and their trailing continuation lines) strictly older than
/// `cutoff_ms`.
///
/// When `was_truncated` is `true`, the leading partial line up through the first `\n` is
/// discarded before scanning (which also skips any split UTF-8 sequence) so redaction does not
/// later discard the first valid retained line. Truncated JSONL tails with no newline return
/// `Undated` so redaction emits its unparseable-line placeholder unchanged.
pub(super) fn filter_log(
    entry_name: &str,
    raw: &[u8],
    was_truncated: bool,
    cutoff_ms: i64,
) -> WindowOutcome {
    let (scan, partial_first_already_dropped, mut state) = if was_truncated {
        match raw.iter().position(|&b| b == b'\n') {
            Some(nl) => (&raw[nl + 1..], true, State::BeforeFirstTimestampTruncated),
            None if is_jsonl_entry(entry_name) => return WindowOutcome::Undated,
            None => {
                return WindowOutcome::Filtered {
                    bytes: Vec::new(),
                    trimmed_old: false,
                    partial_first_already_dropped: true,
                };
            }
        }
    } else {
        (raw, false, State::BeforeFirstTimestamp { leading_end: 0 })
    };
    if scan.is_empty() && partial_first_already_dropped {
        return WindowOutcome::Filtered {
            bytes: Vec::new(),
            trimmed_old: false,
            partial_first_already_dropped: true,
        };
    }

    let mut out: Vec<u8> = Vec::new();
    let mut offset = 0usize;
    for line in scan.split_inclusive(|&b| b == b'\n') {
        let line_start = offset;
        let line_end = line_start + line.len();
        offset = line_end;
        let event = match parse_line_timestamp_ms(line) {
            Some(ts) => Event::Timestamp(ts),
            None => Event::Continuation { line_end },
        };
        match step(&mut state, event, cutoff_ms) {
            Decision::Buffer | Decision::Drop => {}
            Decision::FlushBufferedAndKeep(leading_end) => {
                out.reserve(scan.len());
                out.extend_from_slice(&scan[..leading_end]);
                out.extend_from_slice(line);
            }
            Decision::Keep => {
                if out.capacity() == 0 {
                    out.reserve(scan.len() - line_start);
                }
                out.extend_from_slice(line);
            }
        }
    }

    match state {
        State::BeforeFirstTimestamp { .. } | State::BeforeFirstTimestampTruncated => {
            WindowOutcome::Undated
        }
        State::DroppingInitialOld => WindowOutcome::AllOutsideWindow,
        State::DroppingOldAfterKeep => WindowOutcome::Filtered {
            bytes: out,
            trimmed_old: true,
            partial_first_already_dropped,
        },
        State::KeepingRecent { trimmed_old } => {
            WindowOutcome::Filtered { bytes: out, trimmed_old, partial_first_already_dropped }
        }
    }
}

fn ends_with_ascii_ci(bytes: &[u8], suffix: &[u8]) -> bool {
    bytes.len() > suffix.len() && bytes[bytes.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn skip_spaces(bytes: &[u8], mut i: usize, max: usize) -> usize {
    let end = bytes.len().min(i + max);
    while i < end && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    i
}

fn parse_line_timestamp_ms(line: &[u8]) -> Option<i64> {
    let lead = skip_spaces(line, 0, MAX_LEADING_WS);
    let trimmed = &line[lead..];
    if trimmed.is_empty() {
        return None;
    }
    if trimmed[0] == b'{' {
        return parse_json_timestamp_ms(trimmed);
    }
    let head = &trimmed[..trimmed.len().min(MAX_PREFIX_BYTES)];
    if let Some(rest) = head.strip_prefix(b"timestamp=") {
        return parse_iso_delimited(rest);
    }
    if let Some(rest) = head.strip_prefix(b"[") {
        return parse_iso_ms(rest).filter(|&(_, n)| rest.get(n) == Some(&b']')).map(|(ts, _)| ts);
    }
    if let Some(ts) = parse_iso_delimited(head) {
        return Some(ts);
    }
    let level_len = head.iter().take(9).take_while(|b| b.is_ascii_uppercase()).count();
    if (1..=8).contains(&level_len) {
        let mut after = level_len;
        let end = head.len().min(level_len + 16);
        while after < end && head[after] == b' ' {
            after += 1;
        }
        if after > level_len {
            return parse_iso_delimited(&head[after..]);
        }
    }
    None
}

fn parse_json_timestamp_ms(b: &[u8]) -> Option<i64> {
    let limit = b.len().min(MAX_JSON_KEY_SCAN);
    let str_end = b.len().min(limit + 32);
    let mut i = 1;
    let mut depth = 1usize;
    let mut prev = b'{';
    while i < limit {
        match b[i] {
            b'"' => {
                let start = i + 1;
                i = start;
                while i < str_end {
                    match b[i] {
                        b'\\' => i += 2,
                        b'"' => break,
                        _ => i += 1,
                    }
                }
                if i >= str_end || b[i] != b'"' {
                    return None;
                }
                let key = &b[start..i];
                i += 1;
                if depth == 1
                    && matches!(prev, b'{' | b',')
                    && matches!(key, b"timestamp" | b"time" | b"ts" | b"at")
                {
                    let mut v = skip_spaces(b, i, 16);
                    if b.get(v) == Some(&b':') {
                        v = skip_spaces(b, v + 1, 16);
                        let end = b.len().min(v + MAX_TS_VALUE_BYTES);
                        if let Some(ts) = parse_json_ts_value(&b[v..end]) {
                            return Some(ts);
                        }
                    }
                }
                prev = b'"';
                continue;
            }
            b'{' | b'[' => {
                depth += 1;
                prev = b[i];
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return None;
                }
                prev = b[i];
            }
            b' ' | b'\t' => {}
            other => prev = other,
        }
        i += 1;
    }
    None
}

fn parse_json_ts_value(v: &[u8]) -> Option<i64> {
    if let Some(rest) = v.strip_prefix(b"\"") {
        return parse_iso_ms(rest).filter(|&(_, n)| rest.get(n) == Some(&b'"')).map(|(ts, _)| ts);
    }
    let len = v.iter().take_while(|c| c.is_ascii_digit()).count();
    if !v.get(len).is_none_or(|c| matches!(c, b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n')) {
        return None;
    }
    match len {
        10 => {
            let secs = parse_digits(&v[..10])?;
            (1_000_000_000..=9_999_999_999).contains(&secs).then_some((secs * 1000) as i64)
        }
        13 => {
            let ms = parse_digits(&v[..13])?;
            (1_000_000_000_000..=9_999_999_999_999).contains(&ms).then_some(ms as i64)
        }
        _ => None,
    }
}

fn parse_iso_delimited(b: &[u8]) -> Option<i64> {
    let (ts, n) = parse_iso_ms(b)?;
    b.get(n).is_none_or(|c| !c.is_ascii_alphanumeric() && *c != b':').then_some(ts)
}

fn parse_iso_ms(b: &[u8]) -> Option<(i64, usize)> {
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let y = parse_digits(&b[0..4])? as i64;
    let mo = parse_digits(&b[5..7])? as i64;
    let d = parse_digits(&b[8..10])? as i64;
    let h = parse_digits(&b[11..13])? as i64;
    let mi = parse_digits(&b[14..16])? as i64;
    let sec = parse_digits(&b[17..19])? as i64;
    if !(2000..=2100).contains(&y)
        || !(1..=12).contains(&mo)
        || !(1..=days_in_month(y, mo)).contains(&d)
        || h > 23
        || mi > 59
        || sec > 60
    {
        return None;
    }
    let mut i = 19;
    let mut ms = 0i64;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        let mut mul = 100i64;
        while i < b.len() && b[i].is_ascii_digit() {
            if mul > 0 {
                ms += i64::from(b[i] - b'0') * mul;
                mul /= 10;
            }
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    let offset_secs = match *b.get(i)? {
        b'Z' | b'z' => {
            i += 1;
            0
        }
        sign @ (b'+' | b'-') => {
            let tz = b.get(i + 1..i + 6)?;
            if tz[2] != b':' {
                return None;
            }
            let oh = parse_digits(&tz[0..2])? as i64;
            let om = parse_digits(&tz[3..5])? as i64;
            if oh > 23 || om > 59 {
                return None;
            }
            i += 6;
            let mag = oh * 3600 + om * 60;
            if sign == b'-' { -mag } else { mag }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d)
        .checked_mul(86_400)?
        .checked_add(h * 3600 + mi * 60 + sec.min(59) - offset_secs)?;
    Some((secs.checked_mul(1000)?.checked_add(ms)?, i))
}

fn parse_digits(b: &[u8]) -> Option<u64> {
    let mut acc = 0u64;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        acc = acc * 10 + u64::from(c - b'0');
    }
    Some(acc)
}

fn days_in_month(y: i64, mo: i64) -> i64 {
    match mo {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days conversion (days since Unix epoch `1970-01-01`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}
