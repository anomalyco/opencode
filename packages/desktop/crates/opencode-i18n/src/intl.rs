//! Numbers, plural categories and lists as Desktop's `Intl.NumberFormat`, `Intl.PluralRules`
//! and `Intl.ListFormat` give them, from the symbols, rules and separators `sync.ts` reads out of
//! Desktop's own Electron. Chromium's ICU data is cut down, so some locales write these as en-US
//! or root does there, and so do these.

use std::fmt::{self, Write};

use crate::{PluralCategory, t};

/// `n` with the locale's digits, grouping and minus.
pub fn integer(n: i64) -> String {
    // `u64::MAX` is 20 decimal digits (`18_446_744_073_709_551_615`).
    let mut buf = [0u8; 20];
    let mut abs = n.unsigned_abs();
    let mut start = buf.len();
    loop {
        start -= 1;
        buf[start] = b'0' + (abs % 10) as u8;
        abs /= 10;
        if abs == 0 { break; }
    }
    std::str::from_utf8(&buf[start..]).map_or_else(|_| n.to_string(), |w| format_number(n < 0, w, "", 0))
}

/// `n` rounded half away from zero to at most `max_fraction` fraction digits, trailing zeros
/// dropped, as `Intl.NumberFormat(locale, { maximumFractionDigits })` writes it.
pub fn decimal(n: f64, max_fraction: u8) -> String {
    fraction_digits(n, 0, max_fraction)
}

/// `decimal` with at least `min_fraction` fraction digits, zeros added, as
/// `Intl.NumberFormat(locale, { minimumFractionDigits, maximumFractionDigits })` writes it.
pub fn fraction_digits(n: f64, min_fraction: u8, max_fraction: u8) -> String {
    if !n.is_finite() {
        return n.to_string();
    }
    // The shortest digits that read back as `n`, as Intl rounds from.
    let mut raw = StackBuf([0u8; 32], 0);
    let overflow;
    let shortest: &[u8] = if write!(raw, "{}", n.abs()).is_ok() {
        &raw.0[..raw.1]
    } else {
        overflow = n.abs().to_string();
        overflow.as_bytes()
    };
    let (whole, fraction): (&[u8], &[u8]) = match shortest.iter().position(|&b| b == b'.') {
        Some(dot) => (&shortest[..dot], &shortest[dot + 1..]),
        None => (shortest, b"".as_slice()),
    };
    let keep = fraction.len().min(max_fraction as usize);
    let digit_len = whole.len() + keep;
    let mut stack = [0u8; 32];
    let mut heap = Vec::new();
    let buf: &mut [u8] = if digit_len < stack.len() {
        &mut stack[..=digit_len]
    } else {
        heap.resize(digit_len + 1, 0);
        heap.as_mut_slice()
    };
    buf[1..1 + whole.len()].copy_from_slice(whole);
    buf[1 + whole.len()..].copy_from_slice(&fraction[..keep]);
    let mut start = 1;
    if fraction.get(keep).is_some_and(|&b| b >= b'5') {
        let mut carry = true;
        for d in buf[1..].iter_mut().rev() {
            if *d == b'9' {
                *d = b'0';
            } else {
                *d += 1;
                carry = false;
                break;
            }
        }
        if carry {
            buf[0] = b'1';
            start = 0;
        }
    }
    let rounded = &buf[start..];
    let point = rounded.len() - keep;
    let Ok(text) = std::str::from_utf8(rounded) else {
        return n.to_string();
    };
    let (whole, fraction) = text.split_at(point);
    let trimmed = fraction.trim_end_matches('0');
    let trailing_zeros = (min_fraction as usize).saturating_sub(trimmed.len());
    format_number(n < 0.0, whole, trimmed, trailing_zeros)
}

fn starts_with_i_sound(last: &str) -> bool {
    let mut chars = last.chars().take(3).flat_map(char::to_lowercase);
    match chars.next() {
        Some('i') => true,
        Some('h') => matches!(chars.next(), Some('i')) && !matches!(chars.next(), Some('a' | 'e')),
        _ => false,
    }
}

/// `items` as `Intl.ListFormat(locale, { style: "long", type: "conjunction" })` joins them.
pub(crate) fn list_inner<'a>(len: usize, at: &dyn Fn(usize) -> &'a str) -> String {
    match len {
        0 => return String::new(),
        1 => return at(0).to_owned(),
        _ => {}
    }
    let first = at(0);
    let last = at(len - 1);
    let hebrew = last.chars().next().is_some_and(|c| ('\u{5d0}'..='\u{5ea}').contains(&c));
    let i_sound = starts_with_i_sound(last);
    let (pair, end) = match () {
        _ if hebrew => (t!("intl.list.pair.hebrew"), t!("intl.list.end.hebrew")),
        _ if i_sound => (t!("intl.list.pair.i"), t!("intl.list.end.i")),
        _ => (t!("intl.list.pair"), t!("intl.list.end")),
    };
    if len == 2 {
        let mut out = String::with_capacity(first.len() + pair.len() + last.len());
        out.push_str(first);
        out.push_str(pair);
        out.push_str(last);
        return out;
    }
    let start_sep = t!("intl.list.start");
    let mid_sep = t!("intl.list.middle");
    let middle_count = len - 2;
    let mut cap = first.len() + start_sep.len() + mid_sep.len() * (middle_count - 1) + end.len() + last.len();
    for i in 1..len - 1 {
        cap += at(i).len();
    }
    let mut out = String::with_capacity(cap);
    out.push_str(first);
    for i in 1..len - 1 {
        out.push_str(if i == 1 { start_sep } else { mid_sep });
        out.push_str(at(i));
    }
    out.push_str(end);
    out.push_str(last);
    out
}

/// `n`'s CLDR category in the current locale, as `Intl.PluralRules(locale).select(n)`.
pub fn plural_category(n: u64) -> PluralCategory {
    category(t!("intl.plural"), n)
}

/// `n`'s category under the rules the locale's relative times use.
pub(crate) fn relative_category(n: u64) -> PluralCategory {
    category(t!("intl.relative.plural"), n)
}

/// A rule table's category for `n`: a letter for each of 0–199, then 1000000's; past 199 the
/// last two digits decide, but for whole millions.
fn category(table: &str, n: u64) -> PluralCategory {
    let at = match n {
        0..200 => n as usize,
        _ if n.is_multiple_of(1_000_000) => 200,
        _ => 100 + (n % 100) as usize,
    };
    match table.as_bytes().get(at) {
        Some(b'z') => PluralCategory::Zero,
        Some(b'o') => PluralCategory::One,
        Some(b't') => PluralCategory::Two,
        Some(b'f') => PluralCategory::Few,
        Some(b'm') => PluralCategory::Many,
        _ => PluralCategory::Other,
    }
}

/// Fixed-capacity UTF-8 scratch buffer so common `f64::Display` outputs stay off the heap.
struct StackBuf([u8; 32], usize);
impl fmt::Write for StackBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.1.checked_add(s.len()).ok_or(fmt::Error)?;
        self.0.get_mut(self.1..end).ok_or(fmt::Error)?.copy_from_slice(s.as_bytes());
        self.1 = end;
        Ok(())
    }
}

struct Grouping { sep: &'static str, head: usize, first: usize, secondary: usize, count: usize }

/// Plans left-to-right grouping (`1,234,567`, Indian `12,34,567`) for `len` ASCII whole digits,
/// or `None` when too short (Spanish leaves `1234`) or grouping is empty/zero.
fn grouping_plan(len: usize) -> Option<Grouping> {
    let spec = t!("intl.number.grouping");
    let (primary, secondary): (usize, usize) = match spec.split_once(',') {
        Some((p, s)) => (p.parse().unwrap_or(3), s.parse().unwrap_or(3)),
        None => { let p = spec.parse().unwrap_or(3); (p, p) }
    };
    let min: usize = t!("intl.number.minGrouping").parse().unwrap_or(1);
    if primary == 0 || secondary == 0 || len < primary.saturating_add(min) { return None; }
    let sep = t!("intl.number.group");
    if sep.is_empty() { return None; }
    let head = len - primary;
    let count = if head == 0 { 1 } else { head.div_ceil(secondary) };
    let first = if head == 0 { 0 } else { head - (count - 1) * secondary };
    Some(Grouping { sep, head, first, secondary, count })
}

/// The locale's ten decimal digits (`0`–`9`), or `None` when it keeps ASCII digits.
fn locale_digits() -> Option<[char; 10]> {
    let raw = t!("intl.number.digits");
    // Latin (`0123456789`) and any table starting with `0` stay ASCII, matching `date.rs`.
    if raw.starts_with('0') { return None; }
    let mut chars = raw.chars();
    let mut local = ['0'; 10];
    for slot in &mut local { *slot = chars.next()?; }
    chars.next().is_none().then_some(local)
}

/// Appends ASCII decimal digits (`0`–`9`), remapping through `table` for non-Latin scripts.
fn push_digits(out: &mut String, digits: &str, table: Option<&[char; 10]>) {
    let Some(local) = table else { out.push_str(digits); return; };
    for &byte in digits.as_bytes() { out.push(local[usize::from(byte - b'0')]); }
}

/// Formats ASCII `whole` and `fraction` digits plus `trailing_zeros` with the active locale's
/// grouping, decimal point, digits, and sign into one pre-sized `String`.
fn format_number(negative: bool, whole: &str, fraction: &str, trailing_zeros: usize) -> String {
    let affixes = if negative {
        t!("intl.number.negative")
            .split_once("{{value}}")
            .filter(|(pre, suf)| !pre.contains("{{") && !suf.contains("{{"))
    } else {
        Some(("", ""))
    };
    let (prefix, suffix) = affixes.unwrap_or(("", ""));
    let digits = locale_digits();
    let grouping = grouping_plan(whole.len());
    let has_fraction = !fraction.is_empty() || trailing_zeros > 0;
    let decimal = if has_fraction { t!("intl.number.decimal") } else { "" };
    let total_digits = whole.len() + fraction.len() + trailing_zeros;
    let digit_bytes = digits.map_or(total_digits, |table| {
        total_digits * table.into_iter().map(char::len_utf8).max().unwrap_or(1)
    });
    let sep_bytes = grouping.as_ref().map_or(0, |g| g.count * g.sep.len());
    let mut out = String::with_capacity(prefix.len() + digit_bytes + sep_bytes + decimal.len() + suffix.len());
    out.push_str(prefix);
    if let Some(g) = grouping {
        push_digits(&mut out, &whole[..g.first], digits.as_ref());
        let mut cursor = g.first;
        while cursor < g.head {
            out.push_str(g.sep);
            push_digits(&mut out, &whole[cursor..cursor + g.secondary], digits.as_ref());
            cursor += g.secondary;
        }
        out.push_str(g.sep);
        push_digits(&mut out, &whole[g.head..], digits.as_ref());
    } else {
        push_digits(&mut out, whole, digits.as_ref());
    }
    if has_fraction {
        out.push_str(decimal);
        push_digits(&mut out, fraction, digits.as_ref());
        let zero = digits.map_or('0', |table| table[0]);
        for _ in 0..trailing_zeros { out.push(zero); }
    }
    out.push_str(suffix);
    if affixes.is_none() { return t!("intl.number.negative", value = out); }
    out
}
