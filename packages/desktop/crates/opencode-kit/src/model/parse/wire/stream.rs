//! Bounded-memory streaming fixture JSON parser.
//!
//! Splits the top-level `"messages"` map's per-session message arrays into single complete JSON
//! elements without loading the whole file into RAM. Top-level non-message fields fitting inside
//! the active `2 MiB` `BufReader` slice are parsed directly in place through
//! [`crate::json::parse_utf8_with`] and `serde_json::Deserializer::from_str`, spilling into a
//! reusable `scratch` `Vec<u8>` only when straddling a buffer boundary. Message-array elements are
//! scanned via SIMD `memchr(b'"')` and copied into a reusable batch buffer that flushes into
//! [`super::parallel::BatchPool`] after appending a complete element once the batch reaches
//! `3.75 MiB` (`4 MiB - 256 KiB`) or `128` elements. Because [`super::parallel::BatchPool`]
//! double-buffers one in-flight batch against the caller's next batch, a single oversized element
//! may transiently exceed `3.75 MiB`, and each buffer's retained capacity is trimmed back to
//! `4 MiB` whenever it grows past `4 MiB` (keeping `256 KiB` of headroom above the flush
//! threshold and `<= 8 MiB` retained across both buffers). On `wasm32`,
//! each element flushes immediately so no extra batch is queued. Completed buffered envelopes are
//! always flushed before returning a later delimiter, EOF, or I/O error so earlier decode errors
//! and user-message side effects keep sequential precedence.

use std::io::{BufRead, BufReader, Read};

use serde::de;
use serde_json::{Map, Value};

use super::parallel::{
    BatchPool, PARALLEL_BATCH_BYTES, PARALLEL_BATCH_ITEMS,
};
use super::{DataField, FixtureMessages, finalize_messages};
use crate::model::{Message, SharedStr};

const READ_BUF_CAP: usize = 2 * 1024 * 1024;
const MAX_RETAINED_SCRATCH: usize = 4 * 1024 * 1024;
/// Matches `serde_json::Deserializer`'s default recursion limit (`remaining_depth = 128`,
/// decremented before checking `== 0`, allowing at most 127 nested containers) for recursively
/// deserialized top-level `Value` fields. Message envelopes pass `None` because `EnvVisitor` skips
/// unknown fields and `metadata` via iterative `&RawValue` without consuming Serde's depth budget.
const MAX_JSON_DEPTH: usize = 127;

/// Streams a fixture JSON object from `reader` without loading the entire file into memory.
#[inline]
pub fn parse_fixture_reader<R: Read>(
    reader: R,
) -> Result<(Value, FixtureMessages), serde_json::Error> {
    let mut src = BufReader::with_capacity(READ_BUF_CAP, reader);
    parse_fixture_buf(&mut src)
}

#[inline(never)]
fn parse_fixture_buf(
    src: &mut dyn BufRead,
) -> Result<(Value, FixtureMessages), serde_json::Error> {
    let mut scratch = Vec::new();
    let mut rest = Map::new();
    let mut transcripts = Vec::new();

    expect_byte(src, b'{', "expected fixture JSON object")?;
    let mut first = true;
    loop {
        match peek_non_ws(src)? {
            Some(b'}') => {
                src.consume(1);
                break;
            }
            Some(_) => {
                if !first {
                    expect_byte(src, b',', "expected ',' or '}' in fixture object")?;
                }
                first = false;
                let key = read_json_string(src, &mut scratch)?;
                expect_byte(src, b':', "expected ':' after object key")?;
                if key == "messages" {
                    transcripts = read_messages_map(src, &mut scratch)?;
                } else {
                    let val: Value = read_parsed_value(src, &mut scratch, Some(MAX_JSON_DEPTH - 1), |clean| {
                        serde_json::from_str(clean)
                    })?;
                    rest.insert(key, val);
                }
            }
            None => return Err(de::Error::custom("EOF while parsing fixture JSON object")),
        }
    }
    if peek_non_ws(src)?.is_some() {
        return Err(de::Error::custom("trailing characters after fixture JSON"));
    }
    Ok((Value::Object(rest), transcripts))
}

fn read_messages_map(
    src: &mut dyn BufRead,
    scratch: &mut Vec<u8>,
) -> Result<FixtureMessages, serde_json::Error> {
    let mut pool = BatchPool::new();
    let mut batch_buf = Vec::new();
    let mut ranges = Vec::new();
    match peek_non_ws(src)? {
        Some(b'{') => src.consume(1),
        Some(_) => {
            read_parsed_value(src, scratch, None, |clean| {
                let mut de = serde_json::Deserializer::from_str(clean);
                let unit: Option<()> = serde::Deserialize::deserialize(&mut de)?;
                de.end()?;
                if unit.is_some() {
                    return Err(de::Error::custom("expected fixture messages map or null"));
                }
                Ok(())
            })?;
            return Ok(Vec::new());
        }
        None => return Err(de::Error::custom("EOF while parsing fixture messages")),
    }
    let mut out = Vec::new();
    let mut first = true;
    loop {
        match peek_non_ws(src)? {
            Some(b'}') => {
                src.consume(1);
                return Ok(out);
            }
            Some(_) => {
                if !first {
                    expect_byte(src, b',', "expected ',' or '}' in messages map")?;
                }
                first = false;
                let id = read_json_string(src, scratch)?;
                expect_byte(src, b':', "expected ':' after session id")?;
                let msgs = read_session_messages(src, scratch, &mut pool, &mut batch_buf, &mut ranges)?;
                out.push((id, msgs));
            }
            None => return Err(de::Error::custom("EOF while parsing fixture messages map")),
        }
    }
}

fn read_session_messages(
    src: &mut dyn BufRead,
    scratch: &mut Vec<u8>,
    pool: &mut BatchPool,
    batch_buf: &mut Vec<u8>,
    ranges: &mut Vec<(usize, usize)>,
) -> Result<Vec<Message>, serde_json::Error> {
    if peek_non_ws(src)? != Some(b'[') {
        let DataField(msgs, _) =
            read_parsed_value(src, scratch, None, |clean| serde_json::from_str(clean))?;
        return Ok(msgs);
    }
    src.consume(1);
    let mut items: Vec<(i64, Option<SharedStr>, Message)> = Vec::new();
    let mut first = true;
    loop {
        let next = match peek_non_ws(src) {
            Ok(b) => b,
            Err(err) => {
                flush_pending_messages(pool, batch_buf, ranges, &mut items)?;
                return Err(err);
            }
        };
        match next {
            Some(b']') => {
                src.consume(1);
                flush_pending_messages(pool, batch_buf, ranges, &mut items)?;
                return Ok(finalize_messages(items));
            }
            Some(_) => {
                if !first
                    && let Err(err) = expect_byte(src, b',', "expected ',' or ']' in messages array")
                {
                    flush_pending_messages(pool, batch_buf, ranges, &mut items)?;
                    return Err(err);
                }
                first = false;
                let start = batch_buf.len();
                if let Err(err) = append_raw_value(src, batch_buf, None) {
                    batch_buf.truncate(start);
                    flush_pending_messages(pool, batch_buf, ranges, &mut items)?;
                    return Err(err);
                }
                ranges.push((start, batch_buf.len()));
                if cfg!(target_arch = "wasm32")
                    || batch_buf.len() >= PARALLEL_BATCH_BYTES
                    || ranges.len() >= PARALLEL_BATCH_ITEMS
                {
                    submit_pending_messages(pool, batch_buf, ranges, &mut items)?;
                }
            }
            None => {
                flush_pending_messages(pool, batch_buf, ranges, &mut items)?;
                return Err(de::Error::custom("EOF while parsing messages array"));
            }
        }
    }
}

fn push_decoded(
    items: &mut Vec<(i64, Option<SharedStr>, Message)>,
    env: Option<super::envelope::ParsedEnvelope>,
) {
    if let Some(env) = env
        && let Some(m) = env.message
    {
        items.push((env.sort_created, env.sort_id, m));
    }
}

fn submit_pending_messages(
    pool: &mut BatchPool,
    batch_buf: &mut Vec<u8>,
    ranges: &mut Vec<(usize, usize)>,
    items: &mut Vec<(i64, Option<SharedStr>, Message)>,
) -> Result<(), serde_json::Error> {
    if ranges.is_empty() {
        return Ok(());
    }
    pool.submit_batch(batch_buf, ranges, |env| push_decoded(items, env))
}

fn flush_pending_messages(
    pool: &mut BatchPool,
    batch_buf: &mut Vec<u8>,
    ranges: &mut Vec<(usize, usize)>,
    items: &mut Vec<(i64, Option<SharedStr>, Message)>,
) -> Result<(), serde_json::Error> {
    pool.flush_batch(batch_buf, ranges, |env| push_decoded(items, env))
}

fn append_raw_value(
    src: &mut dyn BufRead,
    dst: &mut Vec<u8>,
    max_depth: Option<usize>,
) -> Result<(), serde_json::Error> {
    let Some(first) = peek_non_ws(src)? else {
        return Err(de::Error::custom("EOF while parsing JSON value"));
    };
    let outcome = {
        let buf = src.fill_buf().map_err(de::Error::custom)?;
        scan_value_end(buf, first, max_depth)
    };
    match outcome {
        ScanOutcome::End(end) => {
            let buf = src.fill_buf().map_err(de::Error::custom)?;
            dst.extend_from_slice(&buf[..end]);
            src.consume(end);
            Ok(())
        }
        ScanOutcome::DepthExceeded => Err(de::Error::custom("recursion limit exceeded")),
        ScanOutcome::NeedMore => read_value_slow(src, dst, first, max_depth),
    }
}

fn read_json_string(
    src: &mut dyn BufRead,
    scratch: &mut Vec<u8>,
) -> Result<String, serde_json::Error> {
    if peek_non_ws(src)? != Some(b'"') {
        return Err(de::Error::custom("expected JSON string key"));
    }
    read_parsed_value(src, scratch, Some(0), |clean| serde_json::from_str(clean))
}

pub(super) enum ScanOutcome {
    End(usize),
    NeedMore,
    DepthExceeded,
}

#[inline]
fn read_parsed_value<T>(
    src: &mut dyn BufRead,
    scratch: &mut Vec<u8>,
    max_depth: Option<usize>,
    mut parse: impl FnMut(&str) -> Result<T, serde_json::Error>,
) -> Result<T, serde_json::Error> {
    let mut out = None;
    read_parsed_value_dyn(src, scratch, max_depth, &mut |clean| {
        out = Some(parse(clean)?);
        Ok(())
    })?;
    out.ok_or_else(missing_parsed_value)
}

#[cold]
#[inline(never)]
fn missing_parsed_value() -> serde_json::Error {
    de::Error::custom("missing parsed JSON value")
}

#[inline(never)]
fn read_parsed_value_dyn(
    src: &mut dyn BufRead,
    scratch: &mut Vec<u8>,
    max_depth: Option<usize>,
    parse: &mut dyn FnMut(&str) -> Result<(), serde_json::Error>,
) -> Result<(), serde_json::Error> {
    let Some(first) = peek_non_ws(src)? else {
        return Err(de::Error::custom("EOF while parsing JSON value"));
    };
    let outcome = {
        let buf = src.fill_buf().map_err(de::Error::custom)?;
        scan_value_end(buf, first, max_depth)
    };
    match outcome {
        ScanOutcome::End(end) => {
            let res = {
                let buf = src.fill_buf().map_err(de::Error::custom)?;
                crate::json::parse_utf8_with(&buf[..end], parse)
            };
            src.consume(end);
            res
        }
        ScanOutcome::DepthExceeded => Err(de::Error::custom("recursion limit exceeded")),
        ScanOutcome::NeedMore => read_parsed_value_slow(src, scratch, first, max_depth, parse),
    }
}

#[cold]
#[inline(never)]
fn read_value_slow(
    src: &mut dyn BufRead,
    dst: &mut Vec<u8>,
    first: u8,
    max_depth: Option<usize>,
) -> Result<(), serde_json::Error> {
    match first {
        b'"' => {
            dst.push(b'"');
            src.consume(1);
            read_string_slow(src, dst)
        }
        b'{' | b'[' => {
            if max_depth == Some(0) {
                return Err(de::Error::custom("recursion limit exceeded"));
            }
            dst.push(first);
            src.consume(1);
            read_container_slow(src, dst, max_depth)
        }
        _ => read_primitive_slow(src, dst),
    }
}

#[cold]
#[inline(never)]
fn read_parsed_value_slow(
    src: &mut dyn BufRead,
    scratch: &mut Vec<u8>,
    first: u8,
    max_depth: Option<usize>,
    parse: &mut dyn FnMut(&str) -> Result<(), serde_json::Error>,
) -> Result<(), serde_json::Error> {
    scratch.clear();
    read_value_slow(src, scratch, first, max_depth)?;
    let res = crate::json::parse_utf8_with(scratch, parse);
    scratch.clear();
    if scratch.capacity() > MAX_RETAINED_SCRATCH {
        *scratch = Vec::new();
    }
    res
}

/// Returns a word whose byte `k` has bit 7 set iff byte `k` of `w` differs from `b`.
/// Because `(x & 0x7f) + 0x7f <= 0xfe`, lanes never carry or borrow into neighbors.
#[inline(always)]
fn neq_byte(w: u64, b: u8) -> u64 {
    const LO: u64 = 0x0101_0101_0101_0101;
    const MASK: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    let x = w ^ (u64::from(b) * LO);
    (x & MASK).wrapping_add(MASK) | x
}

/// Returns the offset of the first JSON structural framing byte (`"`, `{`, `}`, `[`, `]`) in
/// `bytes`, scanning 8-byte little-endian chunks via borrow-free SWAR with no `unsafe`.
#[inline]
fn find_struct_byte(bytes: &[u8]) -> Option<usize> {
    const FOLD: u64 = 0x2020_2020_2020_2020;
    const HI: u64 = 0x8080_8080_8080_8080;
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, &chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(chunk);
        // Setting bit 5 folds `'['`/`'{'` (`0x5b`/`0x7b`) and `']'`/`'}'` (`0x5d`/`0x7d`)
        // with no other byte matching either target.
        let folded = w | FOLD;
        let m = !(neq_byte(w, b'"') & neq_byte(folded, b'{') & neq_byte(folded, b'}')) & HI;
        if m != 0 {
            return Some(idx * 8 + (m.trailing_zeros() >> 3) as usize);
        }
    }
    tail.iter()
        .position(|&b| matches!(b, b'"' | b'{' | b'}' | b'[' | b']'))
        .map(|off| chunks.len() * 8 + off)
}

#[inline(always)]
fn is_json_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// Returns the index of the first non-whitespace JSON byte at or after `start` (or `bytes.len()`
/// when the remainder is all whitespace), scanning 8-byte little-endian chunks via borrow-free
/// SWAR with no `unsafe`.
#[inline]
pub(super) fn skip_ws(bytes: &[u8], start: usize) -> usize {
    const HI: u64 = 0x8080_8080_8080_8080;
    let Some(&first) = bytes.get(start) else {
        return start;
    };
    if !is_json_ws(first) {
        return start;
    }
    let base = start + 1;
    let (chunks, tail) = bytes[base..].as_chunks::<8>();
    for (idx, &chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(chunk);
        let m = neq_byte(w, b' ')
            & neq_byte(w, b'\t')
            & neq_byte(w, b'\r')
            & neq_byte(w, b'\n')
            & HI;
        if m != 0 {
            return base + idx * 8 + (m.trailing_zeros() >> 3) as usize;
        }
    }
    let tail_off = tail.iter().position(|&b| !is_json_ws(b)).unwrap_or(tail.len());
    base + chunks.len() * 8 + tail_off
}

/// Counts trailing `\` bytes at the end of `slice` (1-byte fast path when none).
#[inline(always)]
fn trailing_backslashes(slice: &[u8]) -> usize {
    let len = slice.len();
    if len == 0 || slice[len - 1] != b'\\' {
        return 0;
    }
    let mut n = 1;
    while n < len && slice[len - 1 - n] == b'\\' {
        n += 1;
    }
    n
}

/// Returns `true` when the `"` at `buf[quote_idx]` is escaped by an odd run of preceding `\` bytes.
#[inline(always)]
fn is_escaped_quote(buf: &[u8], quote_idx: usize, leading_bs: usize) -> bool {
    if quote_idx == 0 {
        return (leading_bs & 1) == 1;
    }
    if buf[quote_idx - 1] != b'\\' {
        return false;
    }
    let run = trailing_backslashes(&buf[..quote_idx]);
    let total = if run == quote_idx { run + leading_bs } else { run };
    (total & 1) == 1
}

/// Finds the byte index immediately after the closing unescaped `"` starting search at `start`
/// (which is inside an open JSON string), skipping `\n`/`\t`/`\\` escapes without stopping.
#[inline]
fn find_string_end(buf: &[u8], mut i: usize, leading_bs: usize) -> Option<usize> {
    while let Some(off) = memchr::memchr(b'"', &buf[i..]) {
        let q = i + off;
        if !is_escaped_quote(buf, q, leading_bs) {
            return Some(q + 1);
        }
        i = q + 1;
    }
    None
}

/// Fast single-buffer scan returning `Some(end)` when the entire JSON value starting at `buf[0]`
/// (`== first`) fits inside `buf`, or `None` when it continues into subsequent reads.
#[inline]
pub(super) fn scan_value_end(buf: &[u8], first: u8, max_depth: Option<usize>) -> ScanOutcome {
    match first {
        b'"' => find_string_end(buf, 1, 0).map_or(ScanOutcome::NeedMore, ScanOutcome::End),
        b'{' | b'[' => {
            if max_depth == Some(0) {
                return ScanOutcome::DepthExceeded;
            }
            let mut depth: usize = 1;
            let mut i = 1;
            while i < buf.len() {
                let Some(off) = find_struct_byte(&buf[i..]) else {
                    return ScanOutcome::NeedMore;
                };
                i += off;
                match buf[i] {
                    b'"' => {
                        let Some(end) = find_string_end(buf, i + 1, 0) else {
                            return ScanOutcome::NeedMore;
                        };
                        i = end;
                    }
                    b'{' | b'[' => {
                        depth += 1;
                        if max_depth.is_some_and(|limit| depth > limit) {
                            return ScanOutcome::DepthExceeded;
                        }
                        i += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        i += 1;
                        if depth == 0 {
                            return ScanOutcome::End(i);
                        }
                    }
                    _ => unreachable!(),
                }
            }
            ScanOutcome::NeedMore
        }
        _ => buf
            .iter()
            .position(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']' | b':'))
            .map_or(ScanOutcome::NeedMore, ScanOutcome::End),
    }
}

fn read_string_slow(src: &mut dyn BufRead, dst: &mut Vec<u8>) -> Result<(), serde_json::Error> {
    let mut leading_bs = 0;
    loop {
        let buf = src.fill_buf().map_err(de::Error::custom)?;
        if buf.is_empty() {
            return Ok(());
        }
        if let Some(end) = find_string_end(buf, 0, leading_bs) {
            dst.extend_from_slice(&buf[..end]);
            src.consume(end);
            return Ok(());
        }
        let run = trailing_backslashes(buf);
        leading_bs = if run == buf.len() { leading_bs + run } else { run };
        dst.extend_from_slice(buf);
        let len = buf.len();
        src.consume(len);
    }
}

fn read_container_slow(
    src: &mut dyn BufRead,
    dst: &mut Vec<u8>,
    max_depth: Option<usize>,
) -> Result<(), serde_json::Error> {
    let mut depth: usize = 1;
    let mut in_string = false;
    let mut leading_bs = 0;
    loop {
        let buf = src.fill_buf().map_err(de::Error::custom)?;
        if buf.is_empty() {
            return Ok(());
        }
        let mut i = 0;
        while i < buf.len() {
            if in_string {
                if let Some(end) = find_string_end(buf, i, leading_bs) {
                    in_string = false;
                    leading_bs = 0;
                    i = end;
                } else {
                    let run = trailing_backslashes(buf);
                    leading_bs = if run == buf.len() { leading_bs + run } else { run };
                    break;
                }
            } else {
                let Some(off) = find_struct_byte(&buf[i..]) else {
                    break;
                };
                i += off;
                match buf[i] {
                    b'"' => {
                        in_string = true;
                        leading_bs = 0;
                        i += 1;
                    }
                    b'{' | b'[' => {
                        depth += 1;
                        if max_depth.is_some_and(|limit| depth > limit) {
                            return Err(de::Error::custom("recursion limit exceeded"));
                        }
                        i += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        i += 1;
                        if depth == 0 {
                            dst.extend_from_slice(&buf[..i]);
                            src.consume(i);
                            return Ok(());
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }
        dst.extend_from_slice(buf);
        let len = buf.len();
        src.consume(len);
    }
}

fn read_primitive_slow(
    src: &mut dyn BufRead,
    dst: &mut Vec<u8>,
) -> Result<(), serde_json::Error> {
    loop {
        let buf = src.fill_buf().map_err(de::Error::custom)?;
        if buf.is_empty() {
            return Ok(());
        }
        if let Some(off) = buf
            .iter()
            .position(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']' | b':'))
        {
            dst.extend_from_slice(&buf[..off]);
            src.consume(off);
            return Ok(());
        }
        dst.extend_from_slice(buf);
        let len = buf.len();
        src.consume(len);
    }
}

fn peek_non_ws(src: &mut dyn BufRead) -> Result<Option<u8>, serde_json::Error> {
    loop {
        let buf = src.fill_buf().map_err(de::Error::custom)?;
        if buf.is_empty() {
            return Ok(None);
        }
        let off = skip_ws(buf, 0);
        if off < buf.len() {
            let b = buf[off];
            src.consume(off);
            return Ok(Some(b));
        }
        let len = buf.len();
        src.consume(len);
    }
}

fn expect_byte(src: &mut dyn BufRead, expected: u8, msg: &str) -> Result<(), serde_json::Error> {
    match peek_non_ws(src)? {
        Some(b) if b == expected => {
            src.consume(1);
            Ok(())
        }
        _ => Err(de::Error::custom(msg)),
    }
}
