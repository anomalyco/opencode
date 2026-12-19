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
pub fn parse_fixture_reader<R: Read>(
    reader: R,
) -> Result<(Value, FixtureMessages), serde_json::Error> {
    let mut src = BufReader::with_capacity(READ_BUF_CAP, reader);
    let mut scratch = Vec::new();
    let mut rest = Map::new();
    let mut transcripts = Vec::new();

    expect_byte(&mut src, b'{', "expected fixture JSON object")?;
    let mut first = true;
    loop {
        match peek_non_ws(&mut src)? {
            Some(b'}') => {
                src.consume(1);
                break;
            }
            Some(_) => {
                if !first {
                    expect_byte(&mut src, b',', "expected ',' or '}' in fixture object")?;
                }
                first = false;
                let key = read_json_string(&mut src, &mut scratch)?;
                expect_byte(&mut src, b':', "expected ':' after object key")?;
                if key == "messages" {
                    transcripts = read_messages_map(&mut src, &mut scratch)?;
                } else {
                    let val: Value = read_parsed_value(&mut src, &mut scratch, Some(MAX_JSON_DEPTH - 1), |clean| {
                        serde_json::from_str(clean)
                    })?;
                    rest.insert(key, val);
                }
            }
            None => return Err(de::Error::custom("EOF while parsing fixture JSON object")),
        }
    }
    if peek_non_ws(&mut src)?.is_some() {
        return Err(de::Error::custom("trailing characters after fixture JSON"));
    }
    Ok((Value::Object(rest), transcripts))
}

fn read_messages_map<R: BufRead>(
    src: &mut R,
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

fn read_session_messages<R: BufRead>(
    src: &mut R,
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

fn append_raw_value<R: BufRead>(
    src: &mut R,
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
        ScanOutcome::NeedMore => match first {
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
        },
    }
}

fn read_json_string<R: BufRead>(
    src: &mut R,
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

fn read_parsed_value<R: BufRead, T>(
    src: &mut R,
    scratch: &mut Vec<u8>,
    max_depth: Option<usize>,
    mut parse: impl FnMut(&str) -> Result<T, serde_json::Error>,
) -> Result<T, serde_json::Error> {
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
                crate::json::parse_utf8_with(&buf[..end], &mut parse)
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
fn read_parsed_value_slow<R: BufRead, T>(
    src: &mut R,
    scratch: &mut Vec<u8>,
    first: u8,
    max_depth: Option<usize>,
    parse: impl FnMut(&str) -> Result<T, serde_json::Error>,
) -> Result<T, serde_json::Error> {
    scratch.clear();
    match first {
        b'"' => {
            scratch.push(b'"');
            src.consume(1);
            read_string_slow(src, scratch)?;
        }
        b'{' | b'[' => {
            if max_depth == Some(0) {
                return Err(de::Error::custom("recursion limit exceeded"));
            }
            scratch.push(first);
            src.consume(1);
            read_container_slow(src, scratch, max_depth)?;
        }
        _ => read_primitive_slow(src, scratch)?,
    }
    let res = crate::json::parse_utf8_with(scratch, parse);
    scratch.clear();
    if scratch.capacity() > MAX_RETAINED_SCRATCH {
        *scratch = Vec::new();
    }
    res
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
                let Some(off) = buf[i..]
                    .iter()
                    .position(|&b| matches!(b, b'"' | b'{' | b'}' | b'[' | b']'))
                else {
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

fn read_string_slow<R: BufRead>(src: &mut R, dst: &mut Vec<u8>) -> Result<(), serde_json::Error> {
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

fn read_container_slow<R: BufRead>(
    src: &mut R,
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
                let Some(off) = buf[i..]
                    .iter()
                    .position(|&b| matches!(b, b'"' | b'{' | b'}' | b'[' | b']'))
                else {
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

fn read_primitive_slow<R: BufRead>(
    src: &mut R,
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

fn peek_non_ws<R: BufRead>(src: &mut R) -> Result<Option<u8>, serde_json::Error> {
    loop {
        let buf = src.fill_buf().map_err(de::Error::custom)?;
        if buf.is_empty() {
            return Ok(None);
        }
        if let Some(off) = buf
            .iter()
            .position(|&b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            let b = buf[off];
            src.consume(off);
            return Ok(Some(b));
        }
        let len = buf.len();
        src.consume(len);
    }
}

fn expect_byte<R: BufRead>(src: &mut R, expected: u8, msg: &str) -> Result<(), serde_json::Error> {
    match peek_non_ws(src)? {
        Some(b) if b == expected => {
            src.consume(1);
            Ok(())
        }
        _ => Err(de::Error::custom(msg)),
    }
}
