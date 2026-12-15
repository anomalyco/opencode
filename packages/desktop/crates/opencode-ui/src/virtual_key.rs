//! Stack-buffered virtual-row key formatting helpers for Rune's `El::virtual_rows_key_with`.
//!
//! Virtualized lists call their key closure for every visible row on every frame; formatting into
//! a small stack buffer eliminates per-row `String` heap allocations while preserving exact key
//! bytes.

use std::borrow::Cow;

/// Formats `"{prefix}{n}"` onto a 64-byte stack buffer (falling back to a heap `String` only when
/// `prefix.len() + decimal_digits(n) > 64`) and passes the short-lived `&str` directly to `emit`.
#[inline]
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
    let digits = &buf[pos..];
    let mut owned = String::with_capacity(p.len().saturating_add(digits.len()));
    owned.push_str(prefix);
    if let Ok(ds) = std::str::from_utf8(digits) {
        owned.push_str(ds);
    }
    emit(&owned);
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
    let mut owned = String::with_capacity(prefix.len().saturating_add(buf.len() - pos));
    match std::str::from_utf8(prefix) {
        Ok(p) => owned.push_str(p),
        Err(_) => owned.push_str(&String::from_utf8_lossy(prefix)),
    }
    if let Ok(ds) = std::str::from_utf8(&buf[pos..]) {
        owned.push_str(ds);
    }
    Cow::Owned(owned)
}

/// Emits `"{prefix}{body}"` using a 256-byte stack buffer for ordinary paths and keys, falling
/// back to a single `String` only when `prefix.len() + body.len() > 256`.
#[inline]
pub fn emit_prefixed_key(prefix: &str, body: &str, emit: &mut dyn FnMut(&str)) {
    let total = prefix.len().saturating_add(body.len());
    if total <= 256 {
        let mut buf = [0u8; 256];
        buf[..prefix.len()].copy_from_slice(prefix.as_bytes());
        buf[prefix.len()..total].copy_from_slice(body.as_bytes());
        if let Ok(s) = std::str::from_utf8(&buf[..total]) {
            emit(s);
        }
        return;
    }
    let mut owned = String::with_capacity(total);
    owned.push_str(prefix);
    owned.push_str(body);
    emit(&owned);
}
