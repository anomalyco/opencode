//! Numbers, plural categories and lists as Desktop's `Intl.NumberFormat`, `Intl.PluralRules`
//! and `Intl.ListFormat` give them, from the symbols, rules and separators `sync.ts` reads out of
//! Desktop's own Electron. Chromium's ICU data is cut down, so some locales write these as en-US
//! or root does there, and so do these.

use crate::{PluralCategory, t};

/// `n` with the locale's digits, grouping and minus.
pub fn integer(n: i64) -> String {
    signed(n < 0, local(&group(&n.unsigned_abs().to_string())))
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
    let shortest = n.abs().to_string();
    let (whole, fraction) = shortest.split_once('.').unwrap_or((&shortest, ""));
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
    buf[1..1 + whole.len()].copy_from_slice(whole.as_bytes());
    buf[1 + whole.len()..].copy_from_slice(&fraction.as_bytes()[..keep]);
    let mut start = 1;
    if fraction.as_bytes().get(keep).is_some_and(|&b| b >= b'5') {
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
    let fraction = format!("{trimmed:0<width$}", width = (min_fraction as usize).max(trimmed.len()));
    let body = if fraction.is_empty() {
        group(whole)
    } else {
        format!("{}{}{fraction}", group(whole), t!("intl.number.decimal"))
    };
    signed(n < 0.0, local(&body))
}

/// `items` as `Intl.ListFormat(locale, { style: "long", type: "conjunction" })` joins them.
#[inline]
pub fn list<S: AsRef<str>>(items: &[S]) -> String {
    list_inner(items.len(), &|i: usize| items[i].as_ref())
}

fn starts_with_i_sound(last: &str) -> bool {
    let mut chars = last.chars().take(3).flat_map(char::to_lowercase);
    match chars.next() {
        Some('i') => true,
        Some('h') => matches!(chars.next(), Some('i')) && !matches!(chars.next(), Some('a' | 'e')),
        _ => false,
    }
}

fn list_inner<'a>(len: usize, at: &dyn Fn(usize) -> &'a str) -> String {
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

/// ASCII digits split into the locale's groups (`1,234,567`, Indian `12,34,567`), unless there
/// are too few to group (Spanish leaves `1234`).
fn group(digits: &str) -> String {
    let (primary, secondary) = match t!("intl.number.grouping").split_once(',') {
        Some((p, s)) => (p.parse().unwrap_or(3), s.parse().unwrap_or(3)),
        None => {
            let p = t!("intl.number.grouping").parse().unwrap_or(3);
            (p, p)
        }
    };
    let min: usize = t!("intl.number.minGrouping").parse().unwrap_or(1);
    if digits.len() < primary + min {
        return digits.to_owned();
    }
    let separator = t!("intl.number.group");
    let (head, tail) = digits.split_at(digits.len() - primary);
    let mut groups = vec![tail];
    let mut rest = head;
    while rest.len() > secondary {
        let (before, last) = rest.split_at(rest.len() - secondary);
        groups.push(last);
        rest = before;
    }
    groups.push(rest);
    groups.reverse();
    groups.join(separator)
}

/// ASCII digits in the locale's own.
fn local(text: &str) -> String {
    let digits: Vec<char> = t!("intl.number.digits").chars().collect();
    if digits.len() != 10 || digits[0] == '0' {
        return text.to_owned();
    }
    text.chars().map(|c| c.to_digit(10).map_or(c, |d| digits[d as usize])).collect()
}

fn signed(negative: bool, body: String) -> String {
    if !negative {
        return body;
    }
    t!("intl.number.negative", value = body)
}
