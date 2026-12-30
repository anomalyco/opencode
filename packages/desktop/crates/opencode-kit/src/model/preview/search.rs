//! Streaming search-body scanner over versioned preview wire bytes (`MIN_VERSION..=VERSION`).
//!
//! Emits the exact `(message_id, is_user, body)` records that FTS5 indexing derives from
//! [`super::decode_for_search`] without constructing `Vec<Message>`, `Part`, `ToolPayload`,
//! `ProseText`, `Tokens`, `ModelRef`, or per-message heap allocations, and reuses the thread-local
//! zstd decompression scratch on native targets for known-size `v7` frames.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use super::super::tool::ColdStr;
#[cfg(not(target_arch = "wasm32"))]
use super::CODEC_ZSTD;
use super::{
    CODEC_RAW, FIRST_CODEC_VERSION, MAX_DECOMPRESSED_BYTES, R, decompress_body, skip_extras,
    supported,
};

/// Streams every non-empty searchable `(message_id, is_user, body)` record from preview `bytes`
/// (`MIN_VERSION..=VERSION`) into `on_body` in wire order.
///
/// `is_user` is `true` for `Message::User` and `Message::Note` (`"user"`), and `false` for
/// `Message::Assistant` (all `Part::Text` payloads joined with `'\n'`) and `Message::Compaction`
/// (`summary`). `Message::Notice` and empty bodies are skipped.
///
/// Returns `true` only when the header, every message, and all UTF-8 string fields validate cleanly
/// through exact EOF (matching [`super::decode_for_search`]); callers must discard any emitted
/// records and avoid committing updates when this returns `false`.
#[must_use]
pub fn for_each_search_body(bytes: &[u8], on_body: &mut dyn FnMut(&str, bool, &str)) -> bool {
    scan(bytes, on_body).is_some()
}

fn scan(bytes: &[u8], on_body: &mut dyn FnMut(&str, bool, &str)) -> Option<()> {
    let mut r = R::new(bytes);
    let version = r.u8()?;
    if !supported(version) {
        return None;
    }
    let n = r.n()?;
    if version < FIRST_CODEC_VERSION {
        return visit_messages(&mut r, n, version, on_body);
    }
    let codec = r.u8()?;
    let payload = &bytes[r.at..];
    if codec == CODEC_RAW {
        return visit_messages(&mut R::new(payload), n, version, on_body);
    }
    if payload.is_empty() {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if codec == CODEC_ZSTD
        && let Ok(Some(raw_len)) = zstd::zstd_safe::get_frame_content_size(payload)
        && raw_len <= MAX_DECOMPRESSED_BYTES as u64
        && let Ok(len) = usize::try_from(raw_len)
        && zstd::zstd_safe::find_frame_compressed_size(payload) == Ok(payload.len())
        && let Some(res) = ColdStr::with_zstd_decompressed_tls(payload, len, |raw| {
            visit_messages(&mut R::new(raw), n, version, &mut *on_body)
        })
    {
        return res;
    }
    let raw = decompress_body(codec, payload, MAX_DECOMPRESSED_BYTES)?;
    visit_messages(&mut R::new(&raw), n, version, on_body)
}

fn visit_messages(
    r: &mut R<'_>,
    n: usize,
    version: u8,
    on_body: &mut dyn FnMut(&str, bool, &str),
) -> Option<()> {
    let mut joined = String::new();
    for _ in 0..n {
        visit_message(r, version, &mut joined, on_body)?;
    }
    r.is_eof().then_some(())
}

fn visit_message(
    r: &mut R<'_>,
    version: u8,
    joined: &mut String,
    on_body: &mut dyn FnMut(&str, bool, &str),
) -> Option<()> {
    match r.u8()? {
        0 => {
            let id = r.str_slice()?;
            let text = r.str_slice()?;
            skip_extras(r, version)?;
            if !text.is_empty() {
                on_body(id, true, text);
            }
        }
        1 => visit_assistant(r, version, joined, on_body, true)?,
        2 => {
            let id = r.str_slice()?;
            let text = r.str_slice()?;
            r.b()?;
            visit_assistant(r, version, joined, on_body, false)?;
            if !text.is_empty() {
                on_body(id, true, text);
            }
        }
        3 => {
            let id = r.str_slice()?;
            r.u8()?;
            r.b()?;
            let summary = r.str_slice()?;
            skip_tokens(r)?;
            r.b()?;
            if r.b()? {
                r.str_slice()?;
                r.str_slice()?;
            }
            r.i()?;
            if !summary.is_empty() {
                on_body(id, false, summary);
            }
        }
        4 => skip_notice(r)?,
        _ => return None,
    }
    Some(())
}

fn visit_assistant(
    r: &mut R<'_>,
    version: u8,
    joined: &mut String,
    on_body: &mut dyn FnMut(&str, bool, &str),
    collect: bool,
) -> Option<()> {
    let id = r.str_slice()?;
    r.oi()?;
    let part_count = r.n()?;
    let mut first: Option<&str> = None;
    let mut multi = false;
    for _ in 0..part_count {
        if let Some(text) = visit_part(r, version)?
            && collect
        {
            if multi {
                joined.push('\n');
                joined.push_str(text);
            } else if let Some(prev) = first {
                joined.clear();
                joined.push_str(prev);
                joined.push('\n');
                joined.push_str(text);
                multi = true;
            } else {
                first = Some(text);
            }
        }
    }
    r.f()?;
    skip_tokens(r)?;
    if version == 3 {
        r.oi()?;
    }
    skip_opt_str(r)?;
    if r.b()? {
        skip_step_error(r)?;
    }
    if r.b()? {
        u32::try_from(r.u64()?).ok()?;
        r.i()?;
        r.str_slice()?;
    }
    r.i()?;
    r.oi()?;
    r.oi()?;
    skip_model(r, false)?;
    skip_opt_str(r)?;
    for _ in 0..r.n()? {
        r.str_slice()?;
    }
    if collect {
        let body = if multi { joined.as_str() } else { first.unwrap_or("") };
        if !body.is_empty() {
            on_body(id, false, body);
        }
    }
    Some(())
}

fn visit_part<'a>(r: &mut R<'a>, version: u8) -> Option<Option<&'a str>> {
    Some(match r.u8()? {
        0 => Some(r.str_slice()?),
        1 => {
            r.str_slice()?;
            r.i()?;
            r.oi()?;
            None
        }
        2 => {
            r.str_slice()?;
            r.str_slice()?;
            r.u8()?;
            r.str_slice()?;
            if version < 6 {
                skip_legacy_tool_payload(r)?;
            } else {
                skip_files(r)?;
                r.str_slice()?;
                r.str_slice()?;
                skip_opt_str(r)?;
                skip_opt_str(r)?;
                skip_opt_str(r)?;
                r.oi()?;
            }
            None
        }
        _ => return None,
    })
}

fn skip_notice(r: &mut R<'_>) -> Option<()> {
    r.str_slice()?;
    match r.u8()? {
        0 => {
            r.str_slice()?;
            skip_opt_str(r)?;
        }
        1 => {
            skip_model(r, true)?;
            skip_model(r, false)?;
        }
        2 | 6 => {
            r.str_slice()?;
        }
        3 => {
            for _ in 0..r.n()? {
                r.str_slice()?;
            }
        }
        4 | 7 => {}
        tag @ (5 | 14) => {
            skip_opt_str(r)?;
            r.b()?;
            r.u8()?;
            skip_opt_str(r)?;
            r.b()?;
            skip_opt_str(r)?;
            skip_opt_str(r)?;
            if tag == 14 {
                skip_opt_str(r)?;
                r.oi()?;
                skip_opt_str(r)?;
                r.u8()?;
            }
        }
        8 | 10 | 11 => {
            r.str_slice()?;
            r.str_slice()?;
        }
        tag @ (9 | 12) => {
            r.str_slice()?;
            r.str_slice()?;
            r.u8()?;
            if tag == 12 {
                r.str_slice()?;
            }
        }
        13 => {
            skip_step_error(r)?;
            r.i()?;
        }
        _ => return None,
    }
    Some(())
}

fn skip_tokens(r: &mut R<'_>) -> Option<()> {
    if r.b()? {
        for _ in 0..5 {
            r.u64()?;
        }
    }
    Some(())
}

fn skip_step_error(r: &mut R<'_>) -> Option<()> {
    r.str_slice()?;
    r.str_slice()?;
    r.oi()?;
    r.oi()?;
    skip_opt_str(r)
}

fn skip_model(r: &mut R<'_>, required: bool) -> Option<()> {
    if !r.b()? {
        return (!required).then_some(());
    }
    r.str_slice()?;
    r.str_slice()?;
    r.str_slice()?;
    Some(())
}

fn skip_files(r: &mut R<'_>) -> Option<()> {
    for _ in 0..r.n()? {
        r.str_slice()?;
        r.str_slice()?;
        r.raw()?;
        skip_opt_str(r)?;
    }
    Some(())
}

fn skip_opt_str(r: &mut R<'_>) -> Option<()> {
    if r.b()? {
        r.str_slice()?;
    }
    Some(())
}

fn skip_legacy_tool_payload(r: &mut R<'_>) -> Option<()> {
    skip_legacy_json(r, 0)?;
    skip_files(r)?;
    skip_legacy_json(r, 0)
}

fn skip_legacy_json(r: &mut R<'_>, depth: usize) -> Option<()> {
    if depth > 128 {
        return None;
    }
    match r.u8()? {
        0..=2 => {}
        3 => {
            r.i()?;
        }
        4 => {
            r.f()?;
        }
        5 => {
            r.str_slice()?;
        }
        6 => {
            for _ in 0..r.n()? {
                skip_legacy_json(r, depth + 1)?;
            }
        }
        7 => {
            for _ in 0..r.n()? {
                r.str_slice()?;
                skip_legacy_json(r, depth + 1)?;
            }
        }
        _ => return None,
    }
    Some(())
}
