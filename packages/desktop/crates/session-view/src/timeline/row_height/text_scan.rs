//! Incremental, single-pass content scanner and streamable SipHash for `Part::Text`.
//!
//! Replaces 9 separate full-body substring passes and full-body `DefaultHasher` re-hashing on
//! every streamed token with:
//! - One fused byte pass over `body` for cold/settled rows (cached in a 512-entry LRU keyed by
//!   `Assistant::part_gen`), and
//! - An explicit `LiveState` machine (`step_live`) for the active streaming part that verifies an
//!   exact prefix match (`starts_with`), advances a cloned SipHash state over only the newly
//!   appended delta (terminating a clone with `0xff` so `TextScan.hash` is bit-identical to
//!   `str::hash`), scans only the overlap window `prev_len.saturating_sub(MAX_OVERLAP)..`, and
//!   tracks line-level mermaid/indented-fence state only across lines at or after the last `\n`.

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hasher};
use std::num::NonZeroU64;

use super::super::lru::{SessionLru, ensure_rest_hook};

pub(in crate::timeline) const FLAG_UI: u16 = 1 << 0;
pub(in crate::timeline) const FLAG_MERMAID: u16 = 1 << 1;
pub(in crate::timeline) const FLAG_FENCE: u16 = 1 << 2;
pub(in crate::timeline) const FLAG_MATH: u16 = 1 << 3;
pub(in crate::timeline) const FLAG_IMG: u16 = 1 << 4;
pub(in crate::timeline) const FLAG_LINK: u16 = 1 << 5;
pub(in crate::timeline) const FLAG_SES: u16 = 1 << 6;
pub(in crate::timeline) const FLAG_TICK: u16 = 1 << 7;
pub(in crate::timeline) const FLAG_VIDEO: u16 = 1 << 8;
pub(in crate::timeline) const FLAG_PIPE: u16 = 1 << 9;
pub(in crate::timeline) const FLAG_INDENT_FENCE: u16 = 1 << 10;
pub(in crate::timeline) const FLAG_SES_RAW: u16 = 1 << 11;

// Internal monotonic helper bits kept only in `LiveState::Incremental::mono_flags`.
const MONO_INLINE_MATH: u16 = 1 << 12;
const MONO_MATH_WORD: u16 = 1 << 13;
const MONO_MERMAID_WORD: u16 = 1 << 14;

const PUBLIC_MONO_MASK: u16 = FLAG_UI
    | FLAG_FENCE
    | FLAG_IMG
    | FLAG_LINK
    | FLAG_SES
    | FLAG_TICK
    | FLAG_VIDEO
    | FLAG_PIPE
    | FLAG_INDENT_FENCE
    | FLAG_SES_RAW;

/// Longest monotonic ASCII needle (`"session-raw:"`, 12 bytes) minus 1.
const MAX_OVERLAP: usize = 11;
/// Hard byte cap on the single live streaming prefix buffer retained in TLS.
const MAX_LIVE_PREFIX_BYTES: usize = 128 * 1024;
/// Minimum prefix length required before a settled-row miss with a new `part_gen` can adopt and
/// clear `LIVE_SCAN` (avoids evicting a live 1-word stream when scrolling past historical rows).
const MIN_SETTLE_ADOPT_LEN: usize = 16;
const TEXT_SCAN_KEPT: usize = 512;

/// Cached content-flag bitmask and full-body hash for a `Part::Text`.
#[derive(Clone, Copy)]
pub(in crate::timeline) struct TextScan {
    pub(in crate::timeline) flags: u16,
    pub(in crate::timeline) hash: u64,
}

impl TextScan {
    #[inline]
    pub(in crate::timeline) fn has(self, bit: u16) -> bool {
        self.flags & bit != 0
    }
}

/// Explicit state machine for the active streaming `Part::Text` slot.
enum LiveState {
    Empty,
    Incremental {
        part_gen: NonZeroU64,
        prefix: String,
        hasher: DefaultHasher,
        mono_flags: u16,
        settled_mermaid: bool,
        last_nl: usize,
        scan: TextScan,
    },
    Oversized {
        part_gen: NonZeroU64,
        scan: TextScan,
    },
}

enum LiveEvent<'a> {
    Stream { g: NonZeroU64, body: &'a str },
    Settle { g: NonZeroU64, body: &'a str },
    Trim,
}

enum LiveEffect {
    None,
    EnsureRestHook,
    Promote(NonZeroU64, TextScan),
}

impl LiveState {
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Incremental { prefix, .. } => prefix.capacity(),
            Self::Empty | Self::Oversized { .. } => 0,
        }
    }
}

thread_local! {
    static TEXT_SCANS: RefCell<SessionLru<NonZeroU64, TextScan, TEXT_SCAN_KEPT>> = RefCell::new(SessionLru::new());
    static LIVE_SCAN: RefCell<LiveState> = const { RefCell::new(LiveState::Empty) };
}

/// Matches `str::hash` (`write(bytes)` followed by `0xff` terminator) without mutating the
/// streaming `DefaultHasher` state used for future appends.
#[inline]
fn finish_str_hash(hasher: &DefaultHasher) -> u64 {
    let mut done = hasher.clone();
    done.write_u8(0xff);
    done.finish()
}

/// Geometric growth capped at `cap` so `prefix.capacity()` never overshoots `MAX_LIVE_PREFIX_BYTES`.
fn push_str_capped(buf: &mut String, s: &str, cap: usize) {
    let needed = buf.len() + s.len();
    if needed > buf.capacity() {
        let target = buf.capacity().max(256).saturating_mul(2).max(needed).min(cap);
        buf.reserve_exact(target - buf.len());
    }
    buf.push_str(s);
}

#[inline]
fn finalize_flags(mono: u16, has_mermaid: bool) -> u16 {
    let mut flags = mono & PUBLIC_MONO_MASK;
    if mono & MONO_INLINE_MATH != 0 || (mono & FLAG_FENCE != 0 && mono & MONO_MATH_WORD != 0) {
        flags |= FLAG_MATH;
    }
    if has_mermaid {
        flags |= FLAG_MERMAID;
    }
    flags
}

#[inline]
fn matches_video_ext(tail: &[u8]) -> bool {
    if tail.len() < 3 {
        return false;
    }
    match tail[0].to_ascii_lowercase() {
        b'm' => {
            tail[1..3].eq_ignore_ascii_case(b"p4")
                || tail[1..3].eq_ignore_ascii_case(b"4v")
                || tail[1..3].eq_ignore_ascii_case(b"ov")
                || tail[1..3].eq_ignore_ascii_case(b"kv")
        }
        b'o' => tail[1..3].eq_ignore_ascii_case(b"gv"),
        b'w' => tail.len() >= 4 && tail[1..4].eq_ignore_ascii_case(b"ebm"),
        _ => false,
    }
}

/// Single-pass byte scan for all monotonic ASCII patterns. Safe on arbitrary byte slices because
/// every pattern consists strictly of 7-bit ASCII bytes (`< 0x80`), which never occur inside UTF-8
/// multi-byte sequences.
fn scan_mono_bytes(bytes: &[u8]) -> u16 {
    let mut flags = 0u16;
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        match bytes[i] {
            b'|' => flags |= FLAG_PIPE,
            b'$' => flags |= MONO_INLINE_MATH,
            b'`' => {
                flags |= FLAG_TICK;
                if i + 3 <= len && bytes[i + 1] == b'`' && bytes[i + 2] == b'`' {
                    flags |= FLAG_FENCE;
                    if i + 5 <= len && bytes[i + 3] == b'u' && bytes[i + 4] == b'i' {
                        flags |= FLAG_UI;
                    }
                }
            }
            b'~' => {
                if i + 3 <= len && bytes[i + 1] == b'~' && bytes[i + 2] == b'~' {
                    flags |= FLAG_FENCE;
                    if i + 5 <= len && bytes[i + 3] == b'u' && bytes[i + 4] == b'i' {
                        flags |= FLAG_UI;
                    }
                }
            }
            b'\\' => {
                if i + 1 < len && matches!(bytes[i + 1], b'(' | b'[') {
                    flags |= MONO_INLINE_MATH;
                }
            }
            b'!' => {
                if i + 1 < len && bytes[i + 1] == b'[' {
                    flags |= FLAG_IMG;
                }
            }
            b':' => {
                if i + 3 <= len && bytes[i + 1] == b'/' && bytes[i + 2] == b'/' {
                    flags |= FLAG_LINK;
                }
            }
            b'w' => {
                if i + 4 <= len && &bytes[i + 1..i + 4] == b"ww." {
                    flags |= FLAG_LINK;
                }
            }
            // HTML entity-encoded link schemes such as `[docs](https&#58;//...)` or `&colon;`.
            b'&' => {
                if flags & FLAG_LINK == 0
                    && ((i + 2 <= len && bytes[i + 1] == b'#')
                        || (i + 7 <= len && bytes[i + 1..i + 7].eq_ignore_ascii_case(b"colon;")))
                {
                    flags |= FLAG_LINK;
                }
            }
            b's' => {
                if i + 4 <= len && &bytes[i + 1..i + 4] == b"es_" {
                    flags |= FLAG_SES;
                } else if i + 12 <= len && &bytes[i + 1..i + 12] == b"ession-raw:" {
                    flags |= FLAG_SES_RAW;
                }
            }
            b'.' => {
                if flags & FLAG_VIDEO == 0 && matches_video_ext(&bytes[i + 1..]) {
                    flags |= FLAG_VIDEO;
                }
            }
            b'l' | b'L' => {
                if flags & MONO_MATH_WORD == 0
                    && i + 5 <= len
                    && bytes[i + 1..i + 5].eq_ignore_ascii_case(b"atex")
                {
                    flags |= MONO_MATH_WORD;
                }
            }
            b'm' | b'M' => {
                if flags & MONO_MATH_WORD == 0
                    && i + 4 <= len
                    && bytes[i + 1..i + 4].eq_ignore_ascii_case(b"ath")
                {
                    flags |= MONO_MATH_WORD;
                }
                if flags & MONO_MERMAID_WORD == 0
                    && i + 7 <= len
                    && bytes[i + 1..i + 7].eq_ignore_ascii_case(b"ermaid")
                {
                    flags |= MONO_MERMAID_WORD;
                }
            }
            _ => {}
        }
        i += 1;
    }
    flags
}

fn strip_container_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(rest) = trimmed.strip_prefix('>') {
            line = rest;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(['-', '*', '+']).and_then(|r| r.strip_prefix([' ', '\t'])) {
            line = rest;
            continue;
        }
        let digits = trimmed.trim_start_matches(|c: char| c.is_ascii_digit());
        if digits.len() < trimmed.len()
            && let Some(rest) = digits.strip_prefix(['.', ')']).and_then(|r| r.strip_prefix([' ', '\t']))
        {
            line = rest;
            continue;
        }
        return trimmed;
    }
}

fn is_mermaid_fence_line(raw: &str) -> bool {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    let rest = strip_container_prefix(line);
    let Some(&mark) = rest.as_bytes().first() else { return false };
    if mark != b'`' && mark != b'~' {
        return false;
    }
    let run = rest.bytes().take_while(|&b| b == mark).count();
    if run < 3 {
        return false;
    }
    let info = &rest[run..];
    if mark == b'`' && info.as_bytes().contains(&b'`') {
        return false;
    }
    let lang = info
        .trim_start_matches([' ', '\t'])
        .split(|c: char| c.is_whitespace() || c == ',')
        .next()
        .unwrap_or("");
    lang.eq_ignore_ascii_case("mermaid")
}

fn is_indented_fence_line(raw: &str) -> bool {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    !(line.starts_with("```") || line.starts_with("~~~")) && {
        let rest = strip_container_prefix(line);
        rest.starts_with("```") || rest.starts_with("~~~")
    }
}

/// Scans lines in `body[old_last_nl..]` for mermaid and indented fence openers, searching only the
/// newly appended slice `body[prev_len..]` for the latest `\n`.
fn scan_fence_lines(
    body: &str,
    old_last_nl: usize,
    prev_len: usize,
    mono_flags: &mut u16,
    settled_mermaid: &mut bool,
) -> (usize, bool) {
    let new_last_nl = body[prev_len..]
        .rfind('\n')
        .map_or(old_last_nl, |rel| prev_len + rel + 1);
    if *mono_flags & FLAG_FENCE == 0 {
        return (new_last_nl, false);
    }
    let want_mermaid = !*settled_mermaid && (*mono_flags & MONO_MERMAID_WORD != 0);
    let want_indent = *mono_flags & FLAG_INDENT_FENCE == 0;
    if !want_mermaid && !want_indent {
        return (new_last_nl, false);
    }
    if old_last_nl < new_last_nl {
        for line in body[old_last_nl..new_last_nl - 1].split('\n') {
            if !*settled_mermaid && want_mermaid && is_mermaid_fence_line(line) {
                *settled_mermaid = true;
            }
            if *mono_flags & FLAG_INDENT_FENCE == 0 && is_indented_fence_line(line) {
                *mono_flags |= FLAG_INDENT_FENCE;
            }
            if (*settled_mermaid || !want_mermaid) && *mono_flags & FLAG_INDENT_FENCE != 0 {
                break;
            }
        }
    }
    let tail = &body[new_last_nl..];
    let trailing_mermaid = if !tail.is_empty() {
        if *mono_flags & FLAG_INDENT_FENCE == 0 && is_indented_fence_line(tail) {
            *mono_flags |= FLAG_INDENT_FENCE;
        }
        !*settled_mermaid && want_mermaid && is_mermaid_fence_line(tail)
    } else {
        false
    };
    (new_last_nl, trailing_mermaid)
}

fn compute_full_parts(body: &str) -> (TextScan, DefaultHasher, u16, bool, usize) {
    let mut mono_flags = scan_mono_bytes(body.as_bytes());
    let mut settled_mermaid = false;
    let (last_nl, trailing_mermaid) = scan_fence_lines(body, 0, 0, &mut mono_flags, &mut settled_mermaid);
    let mut hasher = DefaultHasher::new();
    hasher.write(body.as_bytes());
    let scan = TextScan {
        flags: finalize_flags(mono_flags, settled_mermaid || trailing_mermaid),
        hash: finish_str_hash(&hasher),
    };
    (scan, hasher, mono_flags, settled_mermaid, last_nl)
}

#[inline]
fn compute_full(body: &str) -> TextScan {
    compute_full_parts(body).0
}

/// Advances incremental state across `body[prev_len..]` and returns the updated `TextScan`.
fn advance_incremental(
    body: &str,
    prev_len: usize,
    hasher: &mut DefaultHasher,
    mono_flags: &mut u16,
    settled_mermaid: &mut bool,
    last_nl: &mut usize,
) -> TextScan {
    let delta = &body[prev_len..];
    if !delta.is_empty() {
        hasher.write(delta.as_bytes());
        let win_start = prev_len.saturating_sub(MAX_OVERLAP);
        *mono_flags |= scan_mono_bytes(&body.as_bytes()[win_start..]);
    }
    let (new_last_nl, trailing_mermaid) =
        scan_fence_lines(body, *last_nl, prev_len, mono_flags, settled_mermaid);
    *last_nl = new_last_nl;
    TextScan {
        flags: finalize_flags(*mono_flags, *settled_mermaid || trailing_mermaid),
        hash: finish_str_hash(hasher),
    }
}

fn step_live(state: &mut LiveState, event: LiveEvent<'_>) -> (Option<TextScan>, LiveEffect) {
    match event {
        LiveEvent::Trim => {
            *state = LiveState::Empty;
            (None, LiveEffect::None)
        }
        LiveEvent::Settle { g, body } => match state {
            LiveState::Incremental { part_gen, scan, .. } | LiveState::Oversized { part_gen, scan }
                if *part_gen == g =>
            {
                let out = *scan;
                *state = LiveState::Empty;
                (Some(out), LiveEffect::Promote(g, out))
            }
            LiveState::Incremental { prefix, hasher, mono_flags, settled_mermaid, last_nl, .. }
                if !prefix.is_empty()
                    && body.len() >= prefix.len()
                    && (prefix.len() >= MIN_SETTLE_ADOPT_LEN || body == prefix.as_str())
                    && body.as_bytes().starts_with(prefix.as_bytes()) =>
            {
                let prev_len = prefix.len();
                let out = advance_incremental(body, prev_len, hasher, mono_flags, settled_mermaid, last_nl);
                *state = LiveState::Empty;
                (Some(out), LiveEffect::Promote(g, out))
            }
            _ => (None, LiveEffect::None),
        },
        LiveEvent::Stream { g, body } => {
            match state {
                LiveState::Incremental { part_gen, scan, .. } | LiveState::Oversized { part_gen, scan }
                    if *part_gen == g =>
                {
                    return (Some(*scan), LiveEffect::None);
                }
                LiveState::Incremental { part_gen, prefix, hasher, mono_flags, settled_mermaid, last_nl, scan }
                    if body.len() >= prefix.len() && body.as_bytes().starts_with(prefix.as_bytes()) =>
                {
                    let prev_len = prefix.len();
                    let next_scan = advance_incremental(body, prev_len, hasher, mono_flags, settled_mermaid, last_nl);
                    if body.len() <= MAX_LIVE_PREFIX_BYTES {
                        push_str_capped(prefix, &body[prev_len..], MAX_LIVE_PREFIX_BYTES);
                        *part_gen = g;
                        *scan = next_scan;
                    } else {
                        *state = LiveState::Oversized { part_gen: g, scan: next_scan };
                    }
                    return (Some(next_scan), LiveEffect::None);
                }
                _ => {}
            }
            if body.len() <= MAX_LIVE_PREFIX_BYTES {
                let (scan, hasher, mono_flags, settled_mermaid, last_nl) = compute_full_parts(body);
                let mut prefix = String::new();
                push_str_capped(&mut prefix, body, MAX_LIVE_PREFIX_BYTES);
                *state = LiveState::Incremental {
                    part_gen: g,
                    prefix,
                    hasher,
                    mono_flags,
                    settled_mermaid,
                    last_nl,
                    scan,
                };
                (Some(scan), LiveEffect::EnsureRestHook)
            } else {
                let scan = compute_full(body);
                *state = LiveState::Oversized { part_gen: g, scan };
                (Some(scan), LiveEffect::None)
            }
        }
    }
}

fn run_live_effect(effect: LiveEffect) {
    match effect {
        LiveEffect::None => {}
        LiveEffect::EnsureRestHook => ensure_rest_hook(),
        LiveEffect::Promote(g, scan) => {
            TEXT_SCANS.with_borrow_mut(|m| { m.insert_or_evict(g, scan); });
        }
    }
}

/// Returns cached content flags and body hash keyed by authoritative `Assistant::part_gen`.
/// Streaming (`live`) updates stay in a single incremental slot so per-token writes never evict
/// settled rows from the 512-entry LRU, then promote once the part stops streaming.
pub(in crate::timeline) fn text_scan(part_gen: Option<NonZeroU64>, body: &str, live: bool) -> TextScan {
    let Some(g) = part_gen else { return compute_full(body) };
    if live {
        let (scan, effect) = LIVE_SCAN.with_borrow_mut(|state| step_live(state, LiveEvent::Stream { g, body }));
        run_live_effect(effect);
        return scan.unwrap_or_else(|| compute_full(body));
    }
    if let Some(hit) = TEXT_SCANS.with_borrow_mut(|m| m.get_mut(&g).copied()) {
        return hit;
    }
    let (promoted, effect) = LIVE_SCAN.with_borrow_mut(|state| step_live(state, LiveEvent::Settle { g, body }));
    run_live_effect(effect);
    if let Some(scan) = promoted {
        return scan;
    }
    TEXT_SCANS.with_borrow_mut(|m| *m.get_or_insert_with(g, || compute_full(body)).0)
}

pub(super) fn rest_trim(has_active: bool, full_rest: bool) {
    TEXT_SCANS.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.trim_to(if !has_active { 0 } else if full_rest { 64 } else { 128 });
        }
    });
    LIVE_SCAN.with(|c| {
        if let Ok(mut s) = c.try_borrow_mut() {
            let (_, effect) = step_live(&mut s, LiveEvent::Trim);
            run_live_effect(effect);
        }
    });
}

pub(super) fn cache_bytes() -> usize {
    TEXT_SCANS
        .with(|c| c.try_borrow().map_or(0, |m| m.table_bytes()))
        .saturating_add(LIVE_SCAN.with(|c| c.try_borrow().map_or(0, |s| s.heap_bytes())))
}
