//! Public & private IPv4/IPv6, private-domain, email, and `<user>@<box>` scrubbers for
//! [`super::Redactor`]. Strictly linear `O(n)` worst-case runtime.

use std::borrow::Cow;

use super::{finish_cow, next_char_len, push_replacement};

#[inline]
fn is_email_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

#[inline]
fn is_host_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.')
}

/// Scrubs public & private IPv4/IPv6 addresses (preserving loopback/unspecified), private domains
/// (`*.ts.net`, `*.local`, `*.internal`, ...), emails, and `<user>@<box>` identifiers.
pub(super) fn scrub_network_and_emails(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut out = None;
    let mut i = 0;
    let mut copy_from = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let is_token_start = i == 0 || !is_email_local_byte(bytes[i - 1]);
        if b.is_ascii_alphanumeric() && is_token_start {
            let mut p = i + 1;
            let mut has_dot = false;
            let mut has_ipv6_break = false;
            while p < bytes.len() {
                let c = bytes[p];
                if c == b'.' {
                    has_dot = true;
                    break;
                }
                if !is_email_local_byte(c) {
                    break;
                }
                if matches!(c, b'-' | b'%' | b'+') {
                    has_ipv6_break = true;
                }
                p += 1;
            }
            if !has_dot {
                match bytes.get(p) {
                    Some(&b'@') => {
                        if let Some(end) = match_email(bytes, i) {
                            push_replacement(&mut out, input, copy_from, i, "<email>");
                            i = end;
                            copy_from = i;
                            continue;
                        }
                        if let Some(end) = match_user_at_host(bytes, i) {
                            push_replacement(
                                &mut out,
                                input,
                                copy_from,
                                i,
                                "<USER>@<redacted-host>",
                            );
                            i = end;
                            copy_from = i;
                            continue;
                        }
                        i = p;
                        continue;
                    }
                    Some(&b':') if has_ipv6_break => {}
                    Some(&b':') => {
                        if b.is_ascii_hexdigit()
                            && (i == 0 || bytes[i - 1] != b':')
                            && let Some(end) = match_ipv6(bytes, i)
                        {
                            push_replacement(&mut out, input, copy_from, i, "<redacted-ip>");
                            i = end;
                            copy_from = i;
                            continue;
                        }
                        i = p;
                        continue;
                    }
                    _ => {
                        i = p;
                        continue;
                    }
                }
            }
        }
        if b.is_ascii_digit()
            && (i == 0 || !matches!(bytes[i - 1], b'0'..=b'9' | b'.' | b'v' | b'V'))
            && let Some(end) = match_ipv4(bytes, i)
        {
            push_replacement(&mut out, input, copy_from, i, "<redacted-ip>");
            i = end;
            copy_from = i;
            continue;
        }
        if (b.is_ascii_hexdigit() || b == b':')
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b':' | b'_')))
            && let Some(end) = match_ipv6(bytes, i)
        {
            push_replacement(&mut out, input, copy_from, i, "<redacted-ip>");
            i = end;
            copy_from = i;
            continue;
        }
        if b.is_ascii_alphanumeric() && is_token_start {
            if let Some(end) = match_email(bytes, i) {
                push_replacement(&mut out, input, copy_from, i, "<email>");
                i = end;
                copy_from = i;
                continue;
            }
            if let Some(end) = match_user_at_host(bytes, i) {
                push_replacement(&mut out, input, copy_from, i, "<USER>@<redacted-host>");
                i = end;
                copy_from = i;
                continue;
            }
        }
        if bytes[i].is_ascii_alphanumeric()
            && (i == 0 || !is_host_byte(bytes[i - 1]))
            && let Some(end) = match_private_domain(bytes, i)
        {
            push_replacement(&mut out, input, copy_from, i, "<redacted-host>");
            i = end;
            copy_from = i;
            continue;
        }
        i += next_char_len(bytes, i);
    }
    finish_cow(out, input, copy_from)
}

/// Matches any public or private IPv4 address, preserving loopback (`127.*`) and unspecified (`0.*`).
fn match_ipv4(bytes: &[u8], start: usize) -> Option<usize> {
    let mut p = start;
    let mut octets = [0u16; 4];
    for (idx, slot) in octets.iter_mut().enumerate() {
        if idx > 0 {
            if bytes.get(p) != Some(&b'.') {
                return None;
            }
            p += 1;
        }
        let digit_start = p;
        let mut val = 0u16;
        while p < bytes.len() && bytes[p].is_ascii_digit() {
            val = val.saturating_mul(10).saturating_add(u16::from(bytes[p] - b'0'));
            p += 1;
            if p - digit_start > 3 {
                return None;
            }
        }
        if p == digit_start || val > 255 {
            return None;
        }
        *slot = val;
    }
    if bytes.get(p).is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'.') {
        return None;
    }
    (octets[0] != 0 && octets[0] != 127).then_some(p)
}

/// Matches any private or global IPv6 address (including optional `%zone`), preserving `::` and
/// `::1` and ignoring timestamps (`12:34:56`) or Rust paths (`std::io::Error`).
fn match_ipv6(bytes: &[u8], start: usize) -> Option<usize> {
    let cap = (start + 64).min(bytes.len());
    let mut p = start;
    let mut colons = 0usize;
    let mut dots = 0usize;
    while p < cap && (bytes[p].is_ascii_hexdigit() || matches!(bytes[p], b':' | b'.')) {
        if bytes[p] == b':' {
            colons += 1;
        } else if bytes[p] == b'.' {
            dots += 1;
        }
        p += 1;
    }
    if colons < 2 || p == start {
        return None;
    }
    // Trim trailing `.` (sentence period) or a single trailing `:` (`2001:db8::1: message`).
    while p > start && bytes[p - 1] == b'.' {
        p -= 1;
        dots -= 1;
    }
    if p > start && bytes[p - 1] == b':' && (p < start + 2 || bytes[p - 2] != b':') {
        p -= 1;
        colons -= 1;
    }
    if colons < 2 || bytes.get(p).is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_') {
        return None;
    }
    let addr = std::str::from_utf8(&bytes[start..p]).ok()?;
    if !is_valid_non_loopback_ipv6(addr, colons, dots) {
        return None;
    }
    // Optional `%zone` identifier (e.g. `fe80::1%eth0`).
    if bytes.get(p) == Some(&b'%') && p + 1 < bytes.len() {
        let z_cap = (p + 32).min(bytes.len());
        let mut z = p + 1;
        while z < z_cap
            && (bytes[z].is_ascii_alphanumeric() || matches!(bytes[z], b'-' | b'_' | b'.'))
        {
            z += 1;
        }
        if z > p + 1 {
            p = z;
        }
    }
    Some(p)
}

fn is_valid_non_loopback_ipv6(addr: &str, colons: usize, dots: usize) -> bool {
    if addr == "::" || addr == "::1" {
        return false;
    }
    let double_count = addr.matches("::").count();
    if double_count > 1 || addr.contains(":::") {
        return false;
    }
    let (v6_part, has_v4) = if dots > 0 {
        if dots != 3 {
            return false;
        }
        let Some((head, tail)) = addr.rsplit_once(':') else {
            return false;
        };
        if match_ipv4(tail.as_bytes(), 0) != Some(tail.len()) {
            return false;
        }
        (head, true)
    } else {
        (addr, false)
    };
    let mut groups = 0usize;
    let mut non_zero_groups = 0usize;
    for part in v6_part.split(':') {
        if part.is_empty() {
            continue;
        }
        if part.len() > 4 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        groups += 1;
        if let Ok(val) = u16::from_str_radix(part, 16)
            && val != 0
        {
            non_zero_groups += 1;
        }
    }
    if non_zero_groups == 0 && !has_v4 {
        return false;
    }
    let last_group_is_one = v6_part
        .rsplit(':')
        .next()
        .is_some_and(|g| !g.is_empty() && u16::from_str_radix(g, 16) == Ok(1));
    if non_zero_groups == 1 && last_group_is_one && !has_v4 {
        return false;
    }
    let target_groups = if has_v4 { 6 } else { 8 };
    if double_count == 0 {
        return groups == target_groups;
    }
    if groups >= target_groups {
        return false;
    }
    if colons >= 3 || has_v4 {
        return true;
    }
    // 2-colon compressed IPv6 (e.g. `fe80::1`, `fd00::1`, `2001::1`): require canonical prefix.
    let ab = addr.as_bytes();
    let starts_ci = |prefix: &[u8]| {
        ab.len() >= prefix.len() && ab[..prefix.len()].eq_ignore_ascii_case(prefix)
    };
    starts_ci(b"fe80::")
        || starts_ci(b"fc")
        || starts_ci(b"fd")
        || starts_ci(b"ff")
        || (addr.starts_with(['2', '3'])
            && addr.split("::").next().is_some_and(|first| first.len() == 4))
}

fn match_private_domain(bytes: &[u8], start: usize) -> Option<usize> {
    const SUFFIXES: &[&[u8]] = &[
        b".ts.net",
        b".local",
        b".internal",
        b".lan",
        b".corp",
        b".home.arpa",
    ];
    let cap = (start + 255).min(bytes.len());
    let mut p = start;
    while p < cap && is_host_byte(bytes[p]) {
        p += 1;
    }
    let slice = &bytes[start..p];
    if slice.len() < 7 || !slice.contains(&b'.') {
        return None;
    }
    SUFFIXES
        .iter()
        .any(|suf| {
            slice.len() > suf.len() && slice[slice.len() - suf.len()..].eq_ignore_ascii_case(suf)
        })
        .then_some(p)
}

fn match_email(bytes: &[u8], start: usize) -> Option<usize> {
    let local_cap = (start + 128).min(bytes.len());
    let mut p = start;
    while p < local_cap && is_email_local_byte(bytes[p]) {
        p += 1;
    }
    if p == start || bytes.get(p) != Some(&b'@') {
        return None;
    }
    let domain_start = p + 1;
    let domain_cap = (domain_start + 255).min(bytes.len());
    p = domain_start;
    let mut last_dot = None;
    while p < domain_cap && is_host_byte(bytes[p]) {
        if bytes[p] == b'.' {
            last_dot = Some(p);
        }
        p += 1;
    }
    let dot = last_dot?;
    let tld_len = p.saturating_sub(dot + 1);
    (dot > domain_start && tld_len >= 2 && bytes[dot + 1..p].iter().all(u8::is_ascii_alphabetic))
        .then_some(p)
}

/// Matches bare `<user>@<box>` shell/SSH identifiers (e.g. `alice@macbook-pro`) while preserving
/// package specs (`opencode@latest`, `opencode@1.2.3`, `rune@f83c7ac`).
fn match_user_at_host(bytes: &[u8], start: usize) -> Option<usize> {
    const DIST_TAGS: &[&[u8]] = &[
        b"latest",
        b"next",
        b"beta",
        b"alpha",
        b"canary",
        b"dev",
        b"stable",
        b"nightly",
        b"edge",
        b"rc",
        b"main",
        b"master",
        b"head",
        b"workspace",
        b"catalog",
        b"file",
        b"link",
        b"npm",
        b"jsr",
    ];
    if !bytes[start].is_ascii_alphabetic() {
        return None;
    }
    let user_cap = (start + 64).min(bytes.len());
    let mut p = start;
    while p < user_cap && (bytes[p].is_ascii_alphanumeric() || matches!(bytes[p], b'.' | b'_' | b'-')) {
        p += 1;
    }
    if p == start || bytes.get(p) != Some(&b'@') {
        return None;
    }
    let host_start = p + 1;
    if !bytes.get(host_start).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let host_cap = (host_start + 64).min(bytes.len());
    p = host_start;
    while p < host_cap && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'-') {
        p += 1;
    }
    if p - host_start < 2 || bytes[p - 1] == b'-' {
        return None;
    }
    if bytes.get(p).is_some_and(|b| matches!(b, b'.' | b'/' | b'_')) {
        return None;
    }
    let host = &bytes[host_start..p];
    if DIST_TAGS.iter().any(|tag| host.eq_ignore_ascii_case(tag)) {
        return None;
    }
    if host.len() >= 7 && host.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    Some(p)
}
