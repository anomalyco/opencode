//! Lenient JSON decoding for payloads emitted by OpenCode's JavaScript runtime.
//!
//! JavaScript's `JSON.stringify` writes unpaired UTF-16 surrogates as `\uD800`–`\uDFFF` escapes,
//! and `JSON.parse` (used by the official app) accepts them. `serde_json` rejects them because
//! Rust strings must hold valid Unicode scalar values (UTF-8).
//!
//! [`from_str`] runs `serde_json` directly with no extra scan or allocation on valid JSON, scanning
//! for lone surrogate escapes only when parsing fails. [`from_slice`] validates UTF-8 across the
//! entire buffer up front (including inside fields that `T` skips, with no allocation) and
//! delegates to [`from_str`] so callers share the single `StrRead` deserializer family.
//! [`parse_utf8_with`] (used when borrowing raw `&str` / `&RawValue` slices that `serde_json`
//! skips without validating `\uXXXX` escapes) runs [`sanitize_lone_surrogates`] up front, using a
//! fast linear byte check for `\ud` / `\uD` so clean buffers allocate nothing and parse once.
//! Each unpaired escape inside a quoted RFC 8259 string is replaced in place with `\ufffd`
//! (U+FFFD, same 6-byte length so byte offsets and line/column numbers stay intact).

pub mod lenient;
pub mod packed;

pub use rune_deflate::decompress_raw_limit;
#[doc(hidden)]
pub use serde as __serde;

use std::borrow::Cow;

use serde::de::DeserializeOwned;

/// Inflates an RFC 1951 raw DEFLATE stream of exact expected length `raw_len` into a UTF-8
/// `String`, returning `None` on decode error, length mismatch, or invalid UTF-8.
#[cold]
#[inline(never)]
pub fn decompress_raw_utf8_exact(data: &[u8], raw_len: usize) -> Option<String> {
    let bytes = decompress_raw_limit(data, raw_len).ok()?;
    if bytes.len() != raw_len {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Defines a module holding a compile-time RFC 1951 raw DEFLATE stream (`DATA`) and uncompressed
/// length (`RAW_LEN`) for a byte slice up to `512 KiB` (`8` `64 KiB` sync-flushed blocks).
///
/// Pass `include_str!(...).as_bytes()` or `include_bytes!(...)` directly as `$raw` so paths
/// resolve relative to the caller file.
#[macro_export]
macro_rules! pack_raw_deflate {
    ($vis:vis $mod_name:ident, $raw:expr $(,)?) => {
        $vis mod $mod_name {
            const RAW: &[u8] = $raw;
            pub(super) const RAW_LEN: usize = RAW.len();
            const MAX_BLOCKS: usize = 8;

            const _: () = ::core::assert!(
                RAW_LEN <= MAX_BLOCKS * $crate::json::packed::BLOCK_LEN,
                "payload exceeds 512 KiB (MAX_BLOCKS * BLOCK_LEN); extend BLOCK_SLOTS",
            );

            struct Block<const I: usize>;

            impl<const I: usize> Block<I> {
                const DATA: $crate::json::packed::BlockBuf =
                    $crate::json::packed::pack_slice_block(RAW, I);
            }

            const BLOCK_SLOTS: [&$crate::json::packed::BlockBuf; MAX_BLOCKS] = [
                &Block::<0>::DATA,
                &Block::<1>::DATA,
                &Block::<2>::DATA,
                &Block::<3>::DATA,
                &Block::<4>::DATA,
                &Block::<5>::DATA,
                &Block::<6>::DATA,
                &Block::<7>::DATA,
            ];

            const PACKED_LEN: usize = {
                let mut total = 0;
                let mut i = 0;
                while i < MAX_BLOCKS {
                    total += BLOCK_SLOTS[i].len;
                    i += 1;
                }
                total
            };

            pub(super) static DATA: [u8; PACKED_LEN] = {
                let mut out = [0u8; PACKED_LEN];
                let mut off = 0;
                let mut i = 0;
                while i < MAX_BLOCKS {
                    let block = BLOCK_SLOTS[i];
                    if block.len > 0 {
                        let (src, _) = block.bytes.split_at(block.len);
                        let (_, tail) = out.split_at_mut(off);
                        let (dst, _) = tail.split_at_mut(block.len);
                        dst.copy_from_slice(src);
                        off += block.len;
                    }
                    i += 1;
                }
                ::core::assert!(off == PACKED_LEN);
                out
            };
        }
    };
}

const REPLACEMENT_ESCAPE: &[u8; 6] = b"\\ufffd";

/// Whether the scanner is outside or inside a quoted RFC 8259 JSON string.
enum ScanState {
    Outside,
    InString,
}

/// Decodes UTF-8 JSON bytes, replacing unpaired UTF-16 surrogate escapes (`\uD800`–`\uDFFF`) inside
/// JSON strings with `\ufffd` only if the initial `serde_json::from_str` fails.
///
/// Validates UTF-8 up front across the whole slice and routes through [`from_str`] so callers share
/// the single `StrRead` deserializer family instead of instantiating `SliceRead` for every `T`.
/// Because UTF-8 is checked eagerly, malformed UTF-8 bytes are rejected even inside skipped fields
/// (unlike `serde_json::from_slice` with `serde::de::IgnoredAny`), while preserving positioned
/// JSON syntax diagnostics for errors preceding the invalid UTF-8 byte via
/// [`lenient::StrictIgnored`].
pub fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    match std::str::from_utf8(bytes) {
        Ok(text) => from_str(text),
        Err(utf8_err) => Err(invalid_utf8_slice_err(bytes, utf8_err)),
    }
}

#[cold]
#[inline(never)]
fn invalid_utf8_slice_err(bytes: &[u8], utf8_err: std::str::Utf8Error) -> serde_json::Error {
    // Parse only the leading valid UTF-8 prefix via `StrRead` (so `SliceRead` is never
    // instantiated), preserving positioned `(line, column)` errors before the bad byte.
    if let Some(prefix) = bytes
        .get(..utf8_err.valid_up_to())
        .and_then(|slice| std::str::from_utf8(slice).ok())
        && let Err(err) = serde_json::from_str::<lenient::StrictIgnored>(prefix)
        && !err.is_eof()
    {
        return err;
    }
    serde::de::Error::custom(utf8_err)
}

/// Decodes a JSON string, replacing unpaired UTF-16 surrogate escapes (`\uD800`–`\uDFFF`) inside
/// JSON strings with `\ufffd` only if the initial `serde_json::from_str` fails.
///
/// Outlined with a single `serde_json::from_str` call site so each `T` emits one `StrRead`
/// deserializer and no generic retry wrapper.
#[inline(never)]
pub fn from_str<T: DeserializeOwned>(text: &str) -> Result<T, serde_json::Error> {
    let mut sanitized: Option<String> = None;
    loop {
        let input = sanitized.as_deref().unwrap_or(text);
        let result = serde_json::from_str::<T>(input);
        match result {
            Ok(value) => return Ok(value),
            Err(err) if sanitized.is_none() => match sanitize_for_retry(text) {
                Some(clean) => sanitized = Some(clean),
                None => return Err(err),
            },
            Err(err) => return Err(err),
        }
    }
}

#[cold]
#[inline(never)]
fn sanitize_for_retry(text: &str) -> Option<String> {
    String::from_utf8(sanitize_lone_surrogates(text.as_bytes())?).ok()
}

/// Decodes UTF-8 JSON `bytes` through `parse` (allowing zero-copy `&str` / `&RawValue`
/// borrowing). Sanitizes any unpaired `\uD800`–`\uDFFF` escapes up front so raw JSON sub-slices
/// retained inside [`crate::model::ToolPayload`] never fail later summary or `Value` scans.
pub fn parse_utf8_with<T>(
    bytes: &[u8],
    mut parse: impl FnMut(&str) -> Result<T, serde_json::Error>,
) -> Result<T, serde_json::Error> {
    let text = prepare_utf8_cow(bytes)?;
    parse(&text)
}

#[inline(never)]
fn prepare_utf8_cow(bytes: &[u8]) -> Result<Cow<'_, str>, serde_json::Error> {
    let utf8_err = match sanitize_lone_surrogates(bytes) {
        Some(sanitized) => match String::from_utf8(sanitized) {
            Ok(clean) => return Ok(Cow::Owned(clean)),
            Err(err) => err.utf8_error(),
        },
        None => match std::str::from_utf8(bytes) {
            Ok(text) => return Ok(Cow::Borrowed(text)),
            Err(err) => err,
        },
    };
    Err(serde::de::Error::custom(utf8_err))
}
/// Fast-path precheck: every UTF-16 surrogate escape (`\uD800`–`\uDFFF`) begins with `\ud` or
/// `\uD`. Scanning for `\u` and advancing by 2 bytes after each match ensures an escaped
/// backslash before `\ud800` (`"\\\ud800"`) is never missed while skipping other escapes.
fn may_contain_surrogate_escape(bytes: &[u8]) -> bool {
    let mut pos = 0;
    while let Some(off) = memchr::memmem::find(&bytes[pos..], b"\\u") {
        let i = pos + off;
        if bytes.get(i + 2).is_some_and(|&hi| matches!(hi, b'd' | b'D')) {
            return true;
        }
        // Byte `i + 1` is `b'u'`, so advancing by 2 cannot skip a following `\u`.
        pos = i + 2;
    }
    false
}

/// Parses a 6-byte `\uXXXX` escape starting at `bytes[pos]` into its UTF-16 code unit.
fn parse_u_escape(bytes: &[u8], pos: usize) -> Option<u16> {
    let end = pos.checked_add(6)?;
    let slice = bytes.get(pos..end)?;
    if slice[0] != b'\\' || slice[1] != b'u' {
        return None;
    }
    let mut code = 0u16;
    for &b in &slice[2..6] {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        code = (code << 4) | u16::from(digit);
    }
    Some(code)
}

fn is_high_surrogate(code: u16) -> bool {
    (0xD800..=0xDBFF).contains(&code)
}

fn is_low_surrogate(code: u16) -> bool {
    (0xDC00..=0xDFFF).contains(&code)
}

/// Replaces unpaired `\uD800`–`\uDFFF` escapes inside JSON strings with `\ufffd`.
///
/// Operates directly on raw bytes: multi-byte UTF-8 sequences only contain bytes `>= 0x80`, so
/// they never collide with `"`, `\`, `u`, or ASCII hex digits. Returns `None` without allocating
/// when no unpaired surrogate escape is present.
pub(crate) fn sanitize_lone_surrogates(bytes: &[u8]) -> Option<Vec<u8>> {
    if !may_contain_surrogate_escape(bytes) {
        return None;
    }
    let mut out: Option<Vec<u8>> = None;
    let mut state = ScanState::Outside;
    let mut i = 0;

    while i < bytes.len() {
        match state {
            ScanState::Outside => {
                let Some(offset) = memchr::memchr(b'"', &bytes[i..]) else {
                    break;
                };
                state = ScanState::InString;
                i += offset + 1;
            }
            ScanState::InString => {
                let Some(offset) = memchr::memchr2(b'"', b'\\', &bytes[i..]) else {
                    break;
                };
                i += offset;
                if bytes[i] == b'"' {
                    state = ScanState::Outside;
                    i += 1;
                    continue;
                }
                let Some(&next) = bytes.get(i + 1) else {
                    // Trailing backslash at EOF; leave untouched for serde_json to report.
                    break;
                };
                if next != b'u' {
                    // Consume both bytes so `\\` never escapes a following `u` or `"`, and `\"`
                    // never closes the string.
                    i += 2;
                    continue;
                }
                let Some(code) = parse_u_escape(bytes, i) else {
                    // Truncated or non-hex `\u` escape; advance past `\u` so any following `"` or
                    // `\` is still scanned accurately.
                    i += 2;
                    continue;
                };
                let unpaired = if is_high_surrogate(code) {
                    if parse_u_escape(bytes, i + 6).is_some_and(is_low_surrogate) {
                        // Valid UTF-16 surrogate pair; preserve all 12 bytes untouched.
                        i += 12;
                        continue;
                    }
                    // Lone high surrogate (including before another high surrogate that may start
                    // a valid pair): replace only these 6 bytes.
                    true
                } else {
                    is_low_surrogate(code)
                };
                if unpaired {
                    let buf = out.get_or_insert_with(|| bytes.to_vec());
                    if let Some(dst) = buf.get_mut(i..i + 6) {
                        dst.copy_from_slice(REPLACEMENT_ESCAPE);
                    }
                }
                i += 6;
            }
        }
    }

    out
}

/// Replaces unpaired UTF-16 surrogate escapes inside JSON strings in `text` with `\ufffd`.
/// Returns `Cow::Borrowed(text)` with zero allocation on clean JSON (the common case).
pub(crate) fn sanitize_str(text: &str) -> Cow<'_, str> {
    match sanitize_lone_surrogates(text.as_bytes()) {
        Some(sanitized) => Cow::Owned(String::from_utf8(sanitized).unwrap_or_else(|_| text.to_owned())),
        None => Cow::Borrowed(text),
    }
}

/// Serializes `value` as compact JSON into a type-erased [`std::io::Write`] sink so callers with
/// distinct custom writers share a single `serde_json::Serializer<&mut dyn std::io::Write>`
/// backend instead of monomorphizing a separate serializer and formatter per writer type.
#[inline(never)]
pub fn to_writer_dyn<T: serde::Serialize + ?Sized>(
    writer: &mut dyn std::io::Write,
    value: &T,
) -> Result<(), serde_json::Error> {
    serde_json::to_writer(writer, value)
}

/// Approximate heap bytes owned by a `serde_json::Value` tree (iterative walk capped at 4,096 nodes).
pub fn value_heap_bytes(root: &serde_json::Value) -> usize {
    value_heap_bytes_capped(root, 4096)
}

/// Approximate heap bytes owned by a `serde_json::Value` tree (iterative walk capped at `max_nodes`).
pub fn value_heap_bytes_capped(root: &serde_json::Value, max_nodes: usize) -> usize {
    use serde_json::Value;
    let mut total = 0usize;
    let mut visited = 0usize;
    let mut stack = vec![root];
    while let Some(v) = stack.pop() {
        visited += 1;
        if visited > max_nodes {
            break;
        }
        let room = max_nodes.saturating_sub(visited.saturating_add(stack.len()));
        match v {
            Value::String(s) => total = total.saturating_add(s.capacity()),
            Value::Array(items) => {
                total = total.saturating_add(items.capacity().saturating_mul(size_of::<Value>()));
                for item in items.iter().take(room) {
                    stack.push(item);
                }
            }
            Value::Object(map) => {
                total = total.saturating_add(map.len().saturating_mul(size_of::<(String, Value)>()));
                for (k, val) in map.iter().take(room) {
                    total = total.saturating_add(k.capacity());
                    stack.push(val);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    total
}
