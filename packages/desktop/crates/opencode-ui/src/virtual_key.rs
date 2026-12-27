//! Stack-buffered key formatting helpers for Rune's `El::virtual_rows_key_with`, `rune::memo`,
//! `rune::region_with`, and `.key(...)` calls.
//!
//! Virtualized lists and retained views resolve per-item keys on every frame; formatting into a
//! small stack buffer eliminates per-item `String` heap allocations while preserving exact key
//! bytes.

use std::borrow::Cow;

#[cold]
#[inline(never)]
fn emit_index_key_heap(prefix: &str, digits: &[u8], emit: &mut dyn FnMut(&str)) {
    let mut owned = String::with_capacity(prefix.len().saturating_add(digits.len()));
    owned.push_str(prefix);
    if let Ok(ds) = std::str::from_utf8(digits) {
        owned.push_str(ds);
    }
    emit(&owned);
}

/// Formats `"{prefix}{n}"` onto a 64-byte stack buffer (falling back to a heap `String` only when
/// `prefix.len() + decimal_digits(n) > 64`) and passes the short-lived `&str` directly to `emit`.
#[inline(never)]
pub fn emit_index_key(prefix: &str, mut n: usize, emit: &mut dyn FnMut(&str)) {
    let mut buf = [0u8; 64];
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let p = prefix.as_bytes();
    if let Some(start) = pos.checked_sub(p.len()) {
        buf[start..pos].copy_from_slice(p);
        if let Ok(s) = std::str::from_utf8(&buf[start..]) {
            emit(s);
        }
        return;
    }
    emit_index_key_heap(prefix, &buf[pos..], emit);
}

#[cold]
#[inline(never)]
fn format_index_key_heap(prefix: &[u8], digits: &[u8]) -> String {
    let mut owned = String::with_capacity(prefix.len().saturating_add(digits.len()));
    match std::str::from_utf8(prefix) {
        Ok(p) => owned.push_str(p),
        Err(_) => owned.push_str(&String::from_utf8_lossy(prefix)),
    }
    if let Ok(ds) = std::str::from_utf8(digits) {
        owned.push_str(ds);
    }
    owned
}

/// Formats `"{prefix}{n}"` into a caller-owned 32-byte stack buffer with zero heap allocation
/// whenever `prefix.len() + decimal_digits(n) <= 32` (`Cow::Borrowed`), falling back losslessly
/// to `Cow::Owned` if a longer prefix exceeds the stack buffer.
#[inline]
pub fn format_index_key<'a>(prefix: &[u8], mut n: usize, buf: &'a mut [u8; 32]) -> Cow<'a, str> {
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if let Some(start) = pos.checked_sub(prefix.len()) {
        buf[start..pos].copy_from_slice(prefix);
        if let Ok(s) = std::str::from_utf8(&buf[start..]) {
            return Cow::Borrowed(s);
        }
    }
    Cow::Owned(format_index_key_heap(prefix, &buf[pos..]))
}

/// Inline byte capacity for stack-buffered key concatenation helpers in this module.
const STACK_KEY_CAP: usize = 256;

#[cold]
#[inline(never)]
fn key_not_emitted() -> ! {
    unreachable!()
}

#[cold]
#[inline(never)]
fn run_stack_key_parts_heap(parts: &[&str], total: Option<usize>, emit: &mut dyn FnMut(&str)) {
    let mut owned = total.map_or_else(String::new, String::with_capacity);
    for &part in parts {
        owned.push_str(part);
    }
    emit(&owned);
}

#[inline(never)]
fn run_stack_key_parts(parts: &[&str], emit: &mut dyn FnMut(&str)) {
    let total = parts
        .iter()
        .try_fold(0usize, |acc, part| acc.checked_add(part.len()));
    if let Some(len) = total
        && len <= STACK_KEY_CAP
    {
        let mut buf = [0u8; STACK_KEY_CAP];
        let dst = &mut buf[..len];
        let mut at = 0;
        for &part in parts {
            let end = at + part.len();
            dst[at..end].copy_from_slice(part.as_bytes());
            at = end;
        }
        if let Ok(s) = std::str::from_utf8(dst) {
            emit(s);
            return;
        }
    }
    run_stack_key_parts_heap(parts, total, emit);
}

/// Concatenates `parts` into a 256-byte stack buffer and passes the resulting `&str` to `f`,
/// falling back to a single heap `String` only when the combined byte length exceeds 256 or
/// overflows `usize`.
#[inline]
pub fn with_stack_key_parts<R>(parts: &[&str], f: impl FnOnce(&str) -> R) -> R {
    let mut f = Some(f);
    let mut out = None;
    run_stack_key_parts(parts, &mut |s: &str| {
        if let Some(run) = f.take() {
            out = Some(run(s));
        }
    });
    match out {
        Some(v) => v,
        None => key_not_emitted(),
    }
}

/// Concatenates `prefix` and `suffix` via [`emit_prefixed_key`] (zero heap allocation up to
/// 256 bytes) and passes the resulting `&str` to `f`.
#[inline]
pub fn with_prefixed_key<R>(prefix: &str, suffix: &str, f: impl FnOnce(&str) -> R) -> R {
    let mut f = Some(f);
    let mut out = None;
    emit_prefixed_key(prefix, suffix, &mut |s: &str| {
        if let Some(run) = f.take() {
            out = Some(run(s));
        }
    });
    match out {
        Some(v) => v,
        None => key_not_emitted(),
    }
}

/// Emits `"{prefix}{body}"` using a 256-byte stack buffer for ordinary paths and keys, falling
/// back to a single `String` only when `prefix.len() + body.len() > 256`.
#[inline(never)]
pub fn emit_prefixed_key(prefix: &str, body: &str, emit: &mut dyn FnMut(&str)) {
    run_stack_key_parts(&[prefix, body], emit);
}

/// Formats `n` as unpadded ASCII decimal digits into the tail of `buf` and returns the written
/// slice without heap allocation (lossless on both 32-bit `wasm32` and 64-bit targets).
#[inline]
pub fn format_u64(mut n: u64, buf: &mut [u8; 20]) -> &str {
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[pos..]).unwrap_or("0")
}

#[inline(never)]
fn run_u64_key(prefix: &str, n: u64, emit: &mut dyn FnMut(&str)) {
    let mut buf = [0u8; 20];
    run_stack_key_parts(&[prefix, format_u64(n, &mut buf)], emit);
}

/// Formats `"{prefix}{n}"` using [`format_u64`] and [`with_prefixed_key`] (zero heap allocation
/// whenever `prefix.len() + decimal_digits(n) <= 256`, falling back to a single `String` for
/// longer prefixes) and passes the resulting `&str` to `f`.
#[inline]
pub fn with_u64_key<R>(prefix: &str, n: u64, f: impl FnOnce(&str) -> R) -> R {
    let mut f = Some(f);
    let mut out = None;
    run_u64_key(prefix, n, &mut |s: &str| {
        if let Some(run) = f.take() {
            out = Some(run(s));
        }
    });
    match out {
        Some(v) => v,
        None => key_not_emitted(),
    }
}

#[cold]
#[inline(never)]
fn run_replaced_key_heap(
    prefix: &str,
    value: &str,
    from: &[u8],
    to: u8,
    emit: &mut dyn FnMut(&str),
) {
    let mut owned = prefix
        .len()
        .checked_add(value.len())
        .map_or_else(String::new, String::with_capacity);
    owned.push_str(prefix);
    let replacement = char::from(to);
    for ch in value.chars() {
        owned.push(if ch.is_ascii() && from.contains(&(ch as u8)) {
            replacement
        } else {
            ch
        });
    }
    emit(&owned);
}

#[inline(never)]
fn run_replaced_key(
    prefix: &str,
    value: &str,
    from: &[u8],
    to: u8,
    emit: &mut dyn FnMut(&str),
) {
    debug_assert!(from.iter().all(u8::is_ascii) && to.is_ascii());
    if let Some(len) = prefix.len().checked_add(value.len())
        && len <= STACK_KEY_CAP
    {
        let mut buf = [0u8; STACK_KEY_CAP];
        buf[..prefix.len()].copy_from_slice(prefix.as_bytes());
        for (dst, &b) in buf[prefix.len()..len].iter_mut().zip(value.as_bytes()) {
            *dst = if from.contains(&b) { to } else { b };
        }
        if let Ok(s) = std::str::from_utf8(&buf[..len]) {
            emit(s);
            return;
        }
    }
    run_replaced_key_heap(prefix, value, from, to, emit);
}

/// Formats `"{prefix}{value}"` into a 256-byte stack buffer while replacing every byte in `value`
/// matching `from` with `to`, passing the resulting `&str` to `f`, and falling back to a single
/// heap `String` only when `prefix.len() + value.len() > 256` or overflows `usize`.
///
/// Every byte in `from` and `to` must be ASCII (`< 0x80`), so single-byte replacement cannot match
/// or split any multi-byte UTF-8 sequence.
#[inline]
pub fn with_replaced_key<R>(
    prefix: &str,
    value: &str,
    from: &[u8],
    to: u8,
    f: impl FnOnce(&str) -> R,
) -> R {
    let mut f = Some(f);
    let mut out = None;
    run_replaced_key(prefix, value, from, to, &mut |s: &str| {
        if let Some(run) = f.take() {
            out = Some(run(s));
        }
    });
    match out {
        Some(v) => v,
        None => key_not_emitted(),
    }
}

/// Formats `"{prefix}{value}"` via [`with_replaced_key`], replacing ASCII `/`, `\`, and `:` in
/// `value` with `_` (zero heap allocation up to 256 bytes, single `String` fallback above 256
/// bytes).
#[inline]
pub fn with_sanitized_key<R>(prefix: &str, value: &str, f: impl FnOnce(&str) -> R) -> R {
    with_replaced_key(prefix, value, b"/\\:", b'_', f)
}
