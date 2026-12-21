//! Pure-safe SWAR fast path for large settled/streaming assistant envelopes in `wire`.
//!
//! Assistant messages in long transcripts are ~99% JSON-escaped `"text"` strings (both prose parts
//! and `tool.state.content[0].text` outputs). This parser extracts tiny metadata slices
//! (`header`, `time`, `input`, `metadata`) for `serde_json` + [`crate::json::sanitize_lone_surrogates`]
//! and unescapes large `"text"` strings once via 8-byte little-endian SWAR directly into a
//! caller-reused scratch buffer (borrowing straight into [`ProseText::settled`] and
//! [`ToolPayload::from_preview_borrowed`] without intermediate `String` copies).
//!
//! Any unexpected shape, unknown or duplicate key, `\uXXXX` escape, control character (`< 0x20`),
//! invalid UTF-8, or oversized non-text slice returns `None` so the caller falls back cleanly to
//! the canonical `serde_json` decoder with identical semantics and diagnostics.

#![forbid(unsafe_code)]

use std::borrow::Cow;

use serde_json::value::RawValue;

use super::envelope::{RawEnvelope, parse_envelope_parallel};
use super::fields::WireEnvTime;
use super::part::WirePartTime;
use super::stream::{ScanOutcome, scan_value_end};
use crate::model::tool::PlainAsciiScan;
use crate::model::{Message, Part, ProseText, ToolPayload, ToolStatus};

const MIN_FAST_BYTES: usize = 1024;
const MAX_HEADER_FIELD_BYTES: usize = 4096;
const MAX_RAW_TOOL_FIELD_BYTES: usize = 16 * 1024;
const MAX_TIME_BYTES: usize = 1024;
const MAX_SCAN_DEPTH: usize = 128;

#[cfg(not(all(target_arch = "aarch64", target_endian = "little", target_feature = "neon")))]
#[inline(always)]
fn has_zero(x: u64) -> u64 {
    x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080
}

#[cfg(not(all(target_arch = "aarch64", target_endian = "little", target_feature = "neon")))]
#[inline(always)]
fn has_lt_0x20(x: u64) -> u64 {
    x.wrapping_sub(0x2020_2020_2020_2020) & !x & 0x8080_8080_8080_8080
}

#[cfg(not(all(target_arch = "aarch64", target_endian = "little", target_feature = "neon")))]
#[inline(always)]
fn special_mask(w: u64) -> u64 {
    has_zero(w ^ 0x5c5c_5c5c_5c5c_5c5c) | has_zero(w ^ 0x2222_2222_2222_2222) | has_lt_0x20(w)
}

#[inline(always)]
pub(super) fn decode_escape(esc: u8) -> Option<u8> {
    match esc {
        b'n' => Some(b'\n'),
        b'"' => Some(b'"'),
        b'\\' => Some(b'\\'),
        b't' => Some(b'\t'),
        b'r' => Some(b'\r'),
        b'/' => Some(b'/'),
        b'b' => Some(0x08),
        b'f' => Some(0x0c),
        _ => None,
    }
}

#[inline(always)]
pub(super) fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while let Some(&b) = bytes.get(*pos) {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            *pos += 1;
        } else {
            break;
        }
    }
}

#[inline(always)]
fn take_byte(bytes: &[u8], pos: &mut usize, expected: u8) -> Option<()> {
    skip_ws(bytes, pos);
    if *bytes.get(*pos)? != expected {
        return None;
    }
    *pos += 1;
    Some(())
}

/// Reads an unescaped ASCII JSON string starting at `"`, returning `(raw_with_quotes, inner_str)`.
#[inline]
fn read_plain_ascii<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<(&'a [u8], &'a str)> {
    skip_ws(bytes, pos);
    let start = *pos;
    if *bytes.get(start)? != b'"' {
        return None;
    }
    let mut i = start + 1;
    while let Some(&b) = bytes.get(i) {
        if b == b'"' {
            let inner = std::str::from_utf8(&bytes[start + 1..i]).ok()?;
            *pos = i + 1;
            return Some((&bytes[start..=i], inner));
        }
        if b == b'\\' || !(0x20..0x80).contains(&b) {
            return None;
        }
        i += 1;
    }
    None
}

/// Reads a JSON value starting at `pos` via [`scan_value_end`], capping length at `max_bytes`.
#[inline]
fn take_raw_value<'a>(bytes: &'a [u8], pos: &mut usize, max_bytes: usize) -> Option<&'a [u8]> {
    skip_ws(bytes, pos);
    let first = *bytes.get(*pos)?;
    let rest = &bytes[*pos..];
    let ScanOutcome::End(len) = scan_value_end(rest, first, Some(MAX_SCAN_DEPTH)) else {
        return None;
    };
    if len == 0 || len > max_bytes {
        return None;
    }
    let slice = &rest[..len];
    *pos += len;
    Some(slice)
}

#[inline]
fn sanitize_and_validate_raw(raw: &[u8]) -> Option<Cow<'_, str>> {
    let cow = match crate::json::sanitize_lone_surrogates(raw) {
        Some(buf) => Cow::Owned(String::from_utf8(buf).ok()?),
        None => Cow::Borrowed(std::str::from_utf8(raw).ok()?),
    };
    let mut de = serde_json::Deserializer::from_str(&cow);
    let _: &RawValue = serde::Deserialize::deserialize(&mut de).ok()?;
    de.end().ok()?;
    Some(cow)
}

/// Unescapes a JSON string starting at opening `"` into `scratch`, returning `(len, pre_scan)`.
/// When `TRACK_FACTS` is true, `pre_scan` is `Some(PlainAsciiScan { lf_count })` whenever no byte
/// `>= 0x80` and no `\r` escape was seen (and thus no `0x1b` ESC or `U+009B` C1 CSI, since `< 0x20`
/// and `\uXXXX` are rejected; non-ASCII bytes after the closing `"` in the final 8-byte word only
/// yield a conservative `None`).
#[cfg(not(all(target_arch = "aarch64", target_endian = "little", target_feature = "neon")))]
fn unescape_swar_into<const TRACK_FACTS: bool>(
    bytes: &[u8],
    pos: &mut usize,
    scratch: &mut Vec<u8>,
) -> Option<(usize, Option<PlainAsciiScan>)> {
    skip_ws(bytes, pos);
    if *bytes.get(*pos)? != b'"' {
        return None;
    }
    let src = &bytes[*pos + 1..];
    let n = src.len();
    if scratch.len() < n {
        scratch.resize(n, 0);
    }
    let dst = &mut scratch[..n];
    let mut i = 0usize;
    let mut w = 0usize;
    let mut lf = 0usize;
    let mut hi = 0u64;
    let mut has_cr = false;
    while i + 8 <= n {
        let word = u64::from_le_bytes(src[i..i + 8].try_into().ok()?);
        if TRACK_FACTS {
            hi |= word;
        }
        dst[w..w + 8].copy_from_slice(&src[i..i + 8]);
        let m = special_mask(word);
        if m == 0 {
            i += 8;
            w += 8;
            continue;
        }
        // Lowest matching byte has no incoming borrow from earlier lanes.
        let off = (m.trailing_zeros() >> 3) as usize;
        i += off;
        w += off;
        let b = src[i];
        if b == b'"' {
            *pos += 1 + i + 1;
            let pre = (TRACK_FACTS && !has_cr && (hi & 0x8080_8080_8080_8080) == 0)
                .then_some(PlainAsciiScan { lf_count: lf });
            return Some((w, pre));
        }
        if b < 0x20 {
            return None;
        }
        let esc = *src.get(i + 1)?;
        dst[w] = decode_escape(esc)?;
        if TRACK_FACTS {
            lf += usize::from(esc == b'n');
            has_cr |= esc == b'r';
        }
        i += 2;
        w += 1;
    }
    while i < n {
        let b = src[i];
        if b == b'"' {
            *pos += 1 + i + 1;
            let pre = (TRACK_FACTS && !has_cr && (hi & 0x8080_8080_8080_8080) == 0)
                .then_some(PlainAsciiScan { lf_count: lf });
            return Some((w, pre));
        }
        if b < 0x20 {
            return None;
        }
        if b == b'\\' {
            let esc = *src.get(i + 1)?;
            dst[w] = decode_escape(esc)?;
            if TRACK_FACTS {
                lf += usize::from(esc == b'n');
                has_cr |= esc == b'r';
            }
            i += 2;
            w += 1;
        } else {
            if TRACK_FACTS {
                hi |= u64::from(b);
            }
            dst[w] = b;
            i += 1;
            w += 1;
        }
    }
    None
}

#[inline(always)]
fn unescape_str_into<'s, const TRACK_FACTS: bool>(
    bytes: &[u8],
    pos: &mut usize,
    scratch: &'s mut Vec<u8>,
) -> Option<(&'s str, Option<PlainAsciiScan>)> {
    #[cfg(all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"))]
    {
        super::fast_env_neon::unescape_str_into::<TRACK_FACTS>(bytes, pos, scratch)
    }
    #[cfg(not(all(target_arch = "aarch64", target_endian = "little", target_feature = "neon")))]
    {
        let (len, pre) = unescape_swar_into::<TRACK_FACTS>(bytes, pos, scratch)?;
        Some((std::str::from_utf8(&scratch[..len]).ok()?, pre))
    }
}

fn read_text_part(
    bytes: &[u8],
    pos: &mut usize,
    scratch: &mut Vec<u8>,
    completed_known_some: bool,
) -> Option<Part> {
    let mut scratch = Some(scratch);
    let mut text_str: Option<&str> = None;
    loop {
        skip_ws(bytes, pos);
        match *bytes.get(*pos)? {
            b'}' => {
                *pos += 1;
                break;
            }
            b',' => {
                *pos += 1;
                let (_, key) = read_plain_ascii(bytes, pos)?;
                take_byte(bytes, pos, b':')?;
                if key != "text" {
                    return None;
                }
                let buf = scratch.take()?;
                text_str = Some(unescape_str_into::<false>(bytes, pos, buf)?.0);
            }
            _ => return None,
        }
    }
    let text = match text_str {
        Some(s) => {
            if completed_known_some { ProseText::settled(s) } else { ProseText::live(s.to_owned()) }
        }
        None if completed_known_some => ProseText::settled(""),
        None => ProseText::live(String::new()),
    };
    Some(Part::Text { text })
}

fn read_tool_state_content<'s>(
    bytes: &[u8],
    pos: &mut usize,
    scratch: &'s mut Vec<u8>,
) -> Option<Option<(&'s str, Option<PlainAsciiScan>)>> {
    take_byte(bytes, pos, b'[')?;
    skip_ws(bytes, pos);
    if *bytes.get(*pos)? == b']' {
        *pos += 1;
        return Some(None);
    }
    // Only fast-path a single `{"type":"text","text":"..."}` item (fall back on attachments/multi).
    take_byte(bytes, pos, b'{')?;
    let mut seen_type = false;
    let mut scratch = Some(scratch);
    let mut text_val: Option<(&'s str, Option<PlainAsciiScan>)> = None;
    let mut first = true;
    loop {
        skip_ws(bytes, pos);
        if *bytes.get(*pos)? == b'}' {
            *pos += 1;
            break;
        }
        if !first {
            take_byte(bytes, pos, b',')?;
        }
        first = false;
        let (_, key) = read_plain_ascii(bytes, pos)?;
        take_byte(bytes, pos, b':')?;
        match key {
            "type" if !seen_type => {
                let (_, ty) = read_plain_ascii(bytes, pos)?;
                if ty != "text" {
                    return None;
                }
                seen_type = true;
            }
            "text" => {
                let buf = scratch.take()?;
                text_val = Some(unescape_str_into::<true>(bytes, pos, buf)?);
            }
            _ => return None,
        }
    }
    if !seen_type {
        return None;
    }
    take_byte(bytes, pos, b']')?;
    Some(text_val)
}

fn read_tool_part(bytes: &[u8], pos: &mut usize, scratch: &mut Vec<u8>) -> Option<Part> {
    let mut id: Option<&str> = None;
    let mut name: Option<&str> = None;
    let mut seen_executed = false;
    let mut time_raw: Option<&[u8]> = None;
    let mut seen_state = false;
    let mut status: Option<ToolStatus> = None;
    let mut input_raw: Option<&[u8]> = None;
    let mut meta_raw: Option<&[u8]> = None;
    let mut scratch = Some(scratch);
    let mut content_val: Option<Option<(&str, Option<PlainAsciiScan>)>> = None;

    loop {
        skip_ws(bytes, pos);
        match *bytes.get(*pos)? {
            b'}' => {
                *pos += 1;
                break;
            }
            b',' => {
                *pos += 1;
                let (_, key) = read_plain_ascii(bytes, pos)?;
                take_byte(bytes, pos, b':')?;
                match key {
                    "id" if id.is_none() => id = Some(read_plain_ascii(bytes, pos)?.1),
                    "name" if name.is_none() => name = Some(read_plain_ascii(bytes, pos)?.1),
                    "executed" if !seen_executed => {
                        skip_ws(bytes, pos);
                        if bytes[*pos..].starts_with(b"true") {
                            *pos += 4;
                        } else if bytes[*pos..].starts_with(b"false") {
                            *pos += 5;
                        } else {
                            return None;
                        }
                        seen_executed = true;
                    }
                    "time" if time_raw.is_none() => {
                        time_raw = Some(take_raw_value(bytes, pos, MAX_TIME_BYTES)?);
                    }
                    "state" if !seen_state => {
                        seen_state = true;
                        take_byte(bytes, pos, b'{')?;
                        let mut first = true;
                        loop {
                            skip_ws(bytes, pos);
                            if *bytes.get(*pos)? == b'}' {
                                *pos += 1;
                                break;
                            }
                            if !first {
                                take_byte(bytes, pos, b',')?;
                            }
                            first = false;
                            let (_, sk) = read_plain_ascii(bytes, pos)?;
                            take_byte(bytes, pos, b':')?;
                            match sk {
                                "status" if status.is_none() => {
                                    let (_, sv) = read_plain_ascii(bytes, pos)?;
                                    status = Some(super::super::tool_status_str(sv));
                                }
                                "input" if input_raw.is_none() => {
                                    input_raw = Some(take_raw_value(bytes, pos, MAX_RAW_TOOL_FIELD_BYTES)?);
                                }
                                "metadata" if meta_raw.is_none() => {
                                    meta_raw = Some(take_raw_value(bytes, pos, MAX_RAW_TOOL_FIELD_BYTES)?);
                                }
                                "content" if content_val.is_none() => {
                                    content_val = Some(read_tool_state_content(bytes, pos, scratch.take()?)?);
                                }
                                _ => return None,
                            }
                        }
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
    }

    let time = match time_raw {
        Some(raw) => crate::json::parse_utf8_with(raw, |s| serde_json::from_str::<WirePartTime>(s)).ok()?,
        None => WirePartTime::default(),
    };
    let input = match input_raw {
        Some(raw) => sanitize_and_validate_raw(raw)?,
        None => Cow::Borrowed("null"),
    };
    let meta = match meta_raw {
        Some(raw) => sanitize_and_validate_raw(raw)?,
        None => Cow::Borrowed("null"),
    };
    let (content_out, content_pre) = match content_val.flatten() {
        Some((s, pre)) => (Some(s), pre),
        None => (None, None),
    };
    let id = id.unwrap_or_default().to_owned();
    let name = name.unwrap_or_default();
    let status = status.unwrap_or(ToolStatus::Pending);
    let settled = matches!(status, ToolStatus::Completed | ToolStatus::Error);
    let ran = time.ran.or(time.created);
    let payload = ToolPayload::from_preview_borrowed_prescanned(
        name,
        &input,
        &meta,
        content_out,
        content_pre,
        None,
        None,
        ran,
        settled,
    );
    Some(Part::tool(id, name, status, Vec::new(), payload))
}

fn read_content_array(
    bytes: &[u8],
    pos: &mut usize,
    scratch: &mut Vec<u8>,
    completed_known_some: bool,
) -> Option<Vec<Part>> {
    take_byte(bytes, pos, b'[')?;
    let mut parts = Vec::new();
    let mut first = true;
    loop {
        skip_ws(bytes, pos);
        if *bytes.get(*pos)? == b']' {
            *pos += 1;
            return Some(parts);
        }
        if !first {
            take_byte(bytes, pos, b',')?;
        }
        first = false;
        take_byte(bytes, pos, b'{')?;
        let (_, k) = read_plain_ascii(bytes, pos)?;
        if k != "type" {
            return None;
        }
        take_byte(bytes, pos, b':')?;
        let (_, ty) = read_plain_ascii(bytes, pos)?;
        let part = match ty {
            "text" => read_text_part(bytes, pos, scratch, completed_known_some)?,
            "tool" => read_tool_part(bytes, pos, scratch)?,
            _ => return None,
        };
        parts.push(part);
    }
}

pub(super) fn try_parse_assistant_envelope(
    bytes: &[u8],
    scratch: &mut Vec<u8>,
    header_buf: &mut Vec<u8>,
) -> Option<Result<RawEnvelope, serde_json::Error>> {
    if bytes.len() < MIN_FAST_BYTES {
        return None;
    }
    let mut pos = 0usize;
    take_byte(bytes, &mut pos, b'{')?;
    header_buf.clear();
    header_buf.push(b'{');
    let mut header_first = true;
    let mut seen_type = false;
    let mut seen_time = false;
    let mut completed_known_some = false;
    let mut parts: Option<Vec<Part>> = None;
    let mut first = true;

    loop {
        skip_ws(bytes, &mut pos);
        if *bytes.get(pos)? == b'}' {
            pos += 1;
            break;
        }
        if !first {
            take_byte(bytes, &mut pos, b',')?;
        }
        first = false;
        let (raw_key, key) = read_plain_ascii(bytes, &mut pos)?;
        take_byte(bytes, &mut pos, b':')?;
        if key == "content" {
            if parts.is_some() {
                return None;
            }
            parts = Some(read_content_array(bytes, &mut pos, scratch, completed_known_some)?);
            continue;
        }
        let raw_val = take_raw_value(bytes, &mut pos, MAX_HEADER_FIELD_BYTES)?;
        if key == "type" {
            if seen_type || raw_val != b"\"assistant\"" {
                return None;
            }
            seen_type = true;
        } else if key == "time" {
            if seen_time {
                return None;
            }
            seen_time = true;
            if parts.is_none() {
                let t = crate::json::parse_utf8_with(raw_val, |s| serde_json::from_str::<WireEnvTime>(s)).ok()?;
                completed_known_some = t.completed.is_some();
            }
        }
        if !header_first {
            header_buf.push(b',');
        }
        header_first = false;
        header_buf.extend_from_slice(raw_key);
        header_buf.push(b':');
        header_buf.extend_from_slice(raw_val);
    }
    skip_ws(bytes, &mut pos);
    if pos != bytes.len() || !seen_type {
        return None;
    }
    let mut parts = parts?;
    header_buf.push(b'}');

    let parsed = crate::json::parse_utf8_with(header_buf, parse_envelope_parallel).ok()?;
    let RawEnvelope::Ready(Some(mut env)) = parsed else {
        return None;
    };
    let Some(Message::Assistant(ref mut asst)) = env.message else {
        return None;
    };
    if asst.completed.is_some() && !completed_known_some {
        for p in &mut parts {
            if let Part::Text { text } = p {
                text.settle();
            }
        }
    }
    asst.parts = parts.into();
    Some(Ok(RawEnvelope::Ready(Some(env))))
}
