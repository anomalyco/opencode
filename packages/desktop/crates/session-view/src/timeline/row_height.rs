//! Resting-height seeds are opt-in per row. Prose and settled user prompts dominate remount
//! cost; folding tool, footer and Working rows deliberately use Rune's estimate until laid out.
//! Never key a historical row on the transcript revision or another tab's disclosures.
mod inner;
mod summary;
mod text_scan;
mod text_scan_bytes;

use opencode_kit::model::Transcript;
use crate::{TimelineHost, palette::Pal};
use super::RowSpec;

pub(super) use text_scan::{
    FLAG_DISPLAY_MATH, FLAG_FENCE, FLAG_IMG, FLAG_INDENT_FENCE, FLAG_LINK, FLAG_MATH, FLAG_MERMAID, FLAG_PIPE,
    FLAG_SES, FLAG_SES_RAW, FLAG_TICK, FLAG_UI, FLAG_VIDEO, TextScan, reply_facts, thought_facts, with_reply, text_scan, text_scan_prefix, text_scan_prose,
};

/// Minimum column width (pt) below which cold estimation bails out rather than clamping upward.
const MIN_ESTIMATE_COL_W: f32 = 160.0;
const MIN_ROW_ESTIMATE: f32 = PROSE_LINE_H;
const MAX_ESTIMATE: f32 = 4096.0;
/// Hard O(1) prefix byte cap scanned per cold row before any trimming or splitting.
const ESTIMATE_MAX_BYTES: usize = 16_384;
// Conservative per-line floors (pt), strictly below actual typography:
// prose `MD` 22.4 / `MD_H` 21.0..25.5 (>= 19.0 pt after `prose_bottom_trim`),
// code `CODE` 20.0 (+24 pad omitted), table header 34.0 / body 36.0, bubble `BUBBLE` 21.0 (+16 pad).
const PROSE_LINE_H: f32 = 18.0;
const CODE_LINE_H: f32 = 18.0;
const TABLE_ROW_H: f32 = 18.0;
const USER_LINE_H: f32 = 19.0;
const USER_PAD_Y: f32 = 12.0;
/// Strictly below the real folded user-bubble height (`8 * 21 + 26 toggle + 16 pad = 210 pt`).
const USER_FOLDED_CAP: f32 = (crate::fold::SHOW as f32) * USER_LINE_H + 20.0;

#[derive(Clone, Copy)]
pub(super) struct LayoutInfo { pub(super) hash: u64, pub(super) widthless: u64, pub(super) col_w: Option<f32> }

/// Layout key published by `panels::view::resize_handle` while a horizontal divider drag or
/// sidebar/side-region width spring is in flight.
pub(super) const ESTIMATE_WIDTH_KEY: &str = "timeline-estimate-width";

fn held_width_bits(r: [f32; 4]) -> u32 {
    r[2].to_bits()
}

fn keep_rect_unit(_: [f32; 4]) {}

/// Pre-flight timeline width while a horizontal divider drag or width spring is active. Uses a
/// single non-capturing `Same::Static` projection so all readers share one `LayoutRead` entry and
/// invalidate only on hold entry or exit.
#[inline]
pub(crate) fn held_width() -> Option<f32> {
    rune::memo::layout_with(ESTIMATE_WIDTH_KEY, held_width_bits)
        .map(f32::from_bits)
        .filter(|w| w.is_finite())
}

/// Keeps `key` warm in Rune's layout-read cache without tracking geometry changes, returning
/// whether `key` currently has a recorded rect.
#[inline]
pub(crate) fn keep_layout_rect(key: &str) -> bool {
    rune::memo::layout_with(key, keep_rect_unit).is_some()
}

/// Returns `true` when `timeline-estimate-width` is active and keeps every key in `keys` warm in
/// Rune's layout-read cache without tracking width or position changes until settle.
#[inline]
pub(crate) fn hold_layout_rects(keys: &[&str]) -> bool {
    if held_width().is_none() {
        return false;
    }
    for &key in keys {
        let _ = keep_layout_rect(key);
    }
    true
}

/// 4 pt bucketed column width for wrap-sensitive `Calls::Files` height-shape checks.
#[inline]
pub(super) fn files_col_bucket<S: TimelineHost>(s: &S) -> Option<u32> {
    inner::files_col_bucket(s)
}

#[inline]
pub(super) fn layout<S: TimelineHost>(s: &S, p: &Pal, scroll_key: &str) -> LayoutInfo {
    inner::layout(s, p, scroll_key)
}

thread_local! {
    /// UI-thread `Tracked` cell touched when `crate::poll_math` reports a finished LaTeX render,
    /// so `VirtualList::sync_known_heights_checked` invalidates cached scans for timelines with
    /// resting math rows even while the enclosing `timeline-fade` region is reused.
    static MATH_GEN: rune::Tracked<()> = rune::Tracked::new(());
}

/// Records that at least one background display-math render finished on this thread.
pub(crate) fn note_math_changed() {
    MATH_GEN.with(rune::Tracked::touch);
}

#[inline]
fn record_math_read() {
    MATH_GEN.with(|m| rune::Tracked::token(m).record());
}

#[inline]
fn math_version() -> u64 {
    MATH_GEN.with(rune::Tracked::version)
}

/// Reads and subscribes the active memo/region to `MATH_GEN`, bumped whenever `poll_math` lands a
/// finished background LaTeX rasterization.
#[inline]
pub(crate) fn math_version_tracked() -> u64 {
    record_math_read();
    math_version()
}

/// Subscribes the active memo/region to `MATH_GEN` and returns row `key`'s per-row math version.
#[inline]
pub(super) fn math_row_version_tracked(key: &str) -> u64 {
    record_math_read();
    rune_kit::math::version(key)
}

/// Version stamp for `El::virtual_row_heights_version`.
///
/// Pauses `Tracked` recording so reading version inputs never subscribes the enclosing
/// `timeline-fade` region to extra cells (`media_store`, `speech`, etc.). Covers every
/// non-`Tracked` / session-wide input read inside `.virtual_row_heights(...)`,
/// `Marks::height_for`, `layout`, and `shape` so steady-state commits (composer keystrokes,
/// `plugin:perf` ticks, live scrolling, warm tab returns) skip scanning `0..specs.len()`.
/// `marks.resting_stamp()` is decoupled from live layout rect updates, new mark insertions,
/// and LRU evictions so scrolling never triggers `invalidate_generation()` storms.
///
/// Tail content and appended row count deliberately do not enter the stamp: the newest span
/// of a busy turn has no supplied known heights, so Rune measures it while keeping the prefix. Edits
/// before that span and new turn boundaries advance `Projection::heights_generation`.
///
/// Includes per-session stamps for untracked `TimelineHost` accessors (`expanded`, `working_state`,
/// `line_hold`, `code_wrap_session_stamp`) so warm `RecentVirtuals` height scans stay reactive without
/// subscribing to global `Tracked` cells across unrelated tabs.
#[inline]
pub(super) fn heights_version<S: TimelineHost>(
    s: &S,
    session: &str,
    specs: &super::Projection,
    marks: &crate::recall::Marks,
    layout: u64,
) -> u64 {
    inner::heights_version(s, session, specs, marks, layout)
}

/// Whether `TurnText` row `row_key` on `session` is currently in `Handoff::Settling`.
/// Reads `working_state` tracked so `VirtualList::row_reads` invalidates on `Settling -> Settled`.
#[inline]
pub(super) fn is_turn_text_settling<S: TimelineHost>(s: &S, session: &str, row_key: &str) -> bool {
    s.working_state().is_settling_row_key(session, row_key)
}

#[inline]
pub(super) fn shape<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: LayoutInfo) -> Option<u64> {
    inner::shape(s, t, r, layout, false)
}

/// Prefix edits have their own revision; pause reveal/working reads to keep the suffix cache hot.
#[inline]
pub(super) fn prefix_shape<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: LayoutInfo) -> Option<u64> {
    inner::shape(s, t, r, layout, true)
}

/// Version stamp for `El::virtual_row_estimates_version`: omits `marks.resting_stamp()` and async
/// media/math versions so recalled writes, image decodes, and tail token deltas never trigger a
/// `0..specs.len()` scan. Rune skips already-measured rows even when this version bumps.
#[inline]
pub(super) fn estimates_version<S: TimelineHost>(s: &S, session: &str, specs: &super::Projection, layout: u64, settling: Option<&str>) -> u64 {
    inner::estimates_version(s, session, specs, layout, settling)
}

/// Active `Handoff::Settling` `TurnText` row key on `session` (if any), snapshotted once per
/// timeline build under `Paused` so `estimate` skips only that settling row in O(1).
#[inline]
pub(super) fn settling_row<S: TimelineHost>(s: &S, session: &str) -> Option<Box<str>> {
    let _paused = rune::tracked::Paused::new();
    (!s.is_session_live(session)).then(|| s.working_state().settling_row_key(session).map(Box::from)).flatten()
}

pub(super) fn rest_trim(has_active: bool, full_rest: bool) {
    text_scan::rest_trim(has_active, full_rest); summary::rest_trim(has_active, full_rest);
    super::user_markdown::rest_trim(has_active, full_rest); crate::fold::rest_trim(has_active, full_rest);
}
pub(super) fn cache_bytes() -> usize {
    text_scan::cache_bytes().saturating_add(summary::cache_bytes()).saturating_add(super::user_markdown::cache_bytes()).saturating_add(crate::fold::cache_bytes())
}

/// Conservative unmeasured-only lower-bound row height estimate for `El::virtual_row_estimates`.
/// Only estimates `User` prompts and settled `TurnText` rows; collapsible/media rows return `None`.
/// Caller (`timeline/mod.rs`) holds `rune::tracked::Paused` around this call.
#[inline]
pub(super) fn estimate<S: TimelineHost>(
    s: &S, t: &Transcript, r: &RowSpec, col_w: f32, fold_user: bool, wrap_code: bool, settling_row: Option<&str>,
) -> Option<f32> {
    inner::estimate(s, t, r, col_w, fold_user, wrap_code, settling_row)
}

/// Safe UTF-8 prefix slice capped at `max_bytes` BEFORE any scanning, trimming, or splitting.
#[inline]
fn cap_utf8(s: &str, max_bytes: usize) -> &str {
    let mut end = s.len().min(max_bytes);
    while end > 0 && !s.is_char_boundary(end) { end -= 1; }
    &s[..end]
}

#[inline]
fn finalize_estimate(h: f32) -> Option<f32> {
    (h.is_finite() && h > 0.0).then(|| h.clamp(MIN_ROW_ESTIMATE, MAX_ESTIMATE))
}

#[inline]
fn wrapped_lines(tenths: usize, width_tenths: usize) -> usize {
    if tenths == 0 || width_tenths == 0 { 1 } else { 1usize.saturating_add(tenths.saturating_sub(1) / width_tenths) }
}

/// Lower-bound advance width in tenths of a point (0 for control, combining marks including kana
/// `U+3099..=U+309A`, Arabic tatweel `U+0640`, ZWJ, format, and unknown symbols). Hebrew and
/// Arabic stay at `25` tenths even in mono blocks to match proportional fallback widths.
#[inline]
fn glyph_min_tenths(c: char, mono: bool) -> usize {
    match c as u32 {
        0x20 => if mono { 0 } else { 25 },
        0x21..=0x7E if mono => 60, // 13 pt IBM Plex Mono real advance ~7.8 pt
        0x21..=0x7E => match c {
            'i' | 'l' | 'I' | 'j' | 't' | 'f' | 'r' | '.' | ',' | ':' | ';' | '!' | '|'
            | '\'' | '"' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '/' | '\\' | '-' | '^' => 25,
            _ => 50,
        },
        0x3099..=0x309A | 0x0640 => 0,
        0x3040..=0x30FF | 0x3400..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF01..=0xFF60 => 100,
        0x00C0..=0x024F | 0x0386..=0x03CE | 0x0400..=0x0481 | 0x048A..=0x052F | 0x0660..=0x0669 => if mono { 50 } else { 25 },
        0x05D0..=0x05EA | 0x0621..=0x064A => 25,
        _ => 0,
    }
}

fn plain_visible_tenths(line: &str) -> usize {
    let (mut tenths, mut prev_space) = (0usize, true);
    for c in line.trim_end().chars() {
        if matches!(c, ' ' | '\t') { if !prev_space { tenths = tenths.saturating_add(25); prev_space = true; } }
        else { prev_space = false; tenths = tenths.saturating_add(glyph_min_tenths(c, false)); }
    }
    tenths
}

fn estimate_user(id: &str, text: &str, col_w: f32, fold_user: bool) -> Option<f32> {
    let slice = cap_utf8(text, ESTIMATE_MAX_BYTES).trim_end();
    // Narrow comment-card bubbles use a fixed 342 pt width (`parts.rs`, > `col_w * 0.82` when `col_w < 417.1`).
    if slice.is_empty() || slice.contains("ses_") || !opencode_kit::mention::user_mentions(id).is_empty()
        || (col_w * 0.82 < 342.0 && !opencode_kit::model::user_comments(id).is_empty()) { return None; }
    let bubble_w = (col_w * 0.82).min(crate::style::bubble_max()) - 24.0;
    if !bubble_w.is_finite() || bubble_w <= 0.0 { return None; }
    let bubble_w_tenths = (bubble_w * 10.0).ceil() as usize;
    if bubble_w_tenths == 0 { return None; }
    let (cap, mut lines) = (if fold_user { USER_FOLDED_CAP } else { MAX_ESTIMATE }, 0usize);
    for raw in slice.split('\n') {
        lines = lines.saturating_add(wrapped_lines(plain_visible_tenths(raw.strip_suffix('\r').unwrap_or(raw)), bubble_w_tenths));
        if (lines as f32) * USER_LINE_H + USER_PAD_Y >= cap { return finalize_estimate(cap); }
    }
    finalize_estimate(((lines as f32) * USER_LINE_H + USER_PAD_Y).min(cap))
}

/// Explicit inline scanner mode carried across soft-joined prose lines, stripping link targets
/// `](...)`, reference labels `][...]`, image alt text `![...]`, inline HTML tags `<...>`,
/// entities `&...;` (0 tenths for `&zwj;`/`&#8203;`/`&shy;`), `ses_[A-Za-z0-9]+` chips, and syntax.
enum InlineMode { Text { prev_space: bool }, LinkDest { depth: usize }, BracketSkip { depth: usize }, HtmlTag }
impl Default for InlineMode { fn default() -> Self { Self::Text { prev_space: true } } }

const ASCII_PROSE_TENTHS: [u8; 128] = {
    let mut t = [0u8; 128];
    let mut b = 0x20usize;
    while b <= 0x7E {
        t[b] = match b as u8 {
            b' ' | b'i' | b'l' | b'I' | b'j' | b't' | b'f' | b'r' | b'.' | b',' | b':' | b';'
            | b'!' | b'|' | b'\'' | b'"' | b'`' | b'(' | b')' | b'[' | b']' | b'{' | b'}'
            | b'/' | b'\\' | b'-' | b'^' => 25,
            _ => 50,
        };
        b += 1;
    }
    t
};

/// Fast-path proportional tenths (`0` marks bytes requiring inline dispatch: control chars,
/// whitespace, Markdown/HTML/entity/`ses_` triggers, and non-ASCII UTF-8 bytes).
const ASCII_FAST_TENTHS: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut b = 0x21usize;
    while b <= 0x7E {
        t[b] = match b as u8 {
            b'!' | b'&' | b'*' | b'<' | b'[' | b'\\' | b']' | b'_' | b'`' | b's' | b'~' => 0,
            _ => ASCII_PROSE_TENTHS[b],
        };
        b += 1;
    }
    t
};

#[inline]
fn next_char_end(s: &str, i: usize) -> usize {
    match s.as_bytes().get(i) {
        Some(&b) if b < 0x80 => i + 1,
        Some(_) => i + s[i..].chars().next().map_or(1, char::len_utf8),
        None => i,
    }
}

#[inline]
fn prose_visible_tenths(line: &str, mode: &mut InlineMode) -> usize {
    prose_visible_tenths_trimmed(line.trim(), mode)
}

fn prose_visible_tenths_trimmed(trimmed: &str, mode: &mut InlineMode) -> usize {
    if let InlineMode::Text { prev_space } = mode { *prev_space = true; }
    let bytes = trimmed.as_bytes();
    let (mut tenths, mut i) = (0usize, 0usize);
    while i < bytes.len() {
        match mode {
            InlineMode::Text { prev_space } => {
                while i < bytes.len() {
                    let b = bytes[i];
                    let w = ASCII_FAST_TENTHS[b as usize];
                    if w != 0 {
                        let mut sum = usize::from(w);
                        i += 1;
                        while i < bytes.len() {
                            let nw = ASCII_FAST_TENTHS[bytes[i] as usize];
                            if nw == 0 { break; }
                            sum = sum.saturating_add(usize::from(nw));
                            i += 1;
                        }
                        if bytes.get(i) == Some(&b' ') {
                            sum = sum.saturating_add(25);
                            *prev_space = true;
                            i += 1;
                        } else {
                            *prev_space = false;
                        }
                        tenths = tenths.saturating_add(sum);
                        continue;
                    }
                    if b >= 0x80 {
                        let Some(c) = trimmed[i..].chars().next() else { return tenths };
                        i += c.len_utf8();
                        *prev_space = false;
                        tenths = tenths.saturating_add(glyph_min_tenths(c, false));
                        continue;
                    }
                    let idx = i;
                    i += 1;
                    match b {
                        b'!' | b']' if bytes.get(i) == Some(&b'[') => { i += 1; *mode = InlineMode::BracketSkip { depth: 1 }; break; }
                        b']' if bytes.get(i) == Some(&b'(') => { i += 1; *mode = InlineMode::LinkDest { depth: 1 }; break; }
                        b'<' if bytes.get(i).is_some_and(|n| n.is_ascii_alphabetic() || matches!(n, b'/' | b'!' | b'?')) => { *mode = InlineMode::HtmlTag; break; }
                        b'&' => {
                            let rest = &bytes[i..];
                            if let Some(semi) = rest.iter().take(32).position(|&x| x == b';')
                                && semi > 0 && rest[..semi].iter().all(|x| x.is_ascii_alphanumeric() || *x == b'#')
                            {
                                i += semi + 1;
                            } else { *prev_space = false; tenths = tenths.saturating_add(50); }
                        }
                        b's' if bytes[idx..].starts_with(b"ses_") && bytes.get(idx + 4).is_some_and(u8::is_ascii_alphanumeric) => {
                            i = idx + 5;
                            while bytes.get(i).is_some_and(u8::is_ascii_alphanumeric) { i += 1; }
                        }
                        b'*' | b'_' | b'~' | b'`' | b'\\' | b'[' | b']' => {}
                        b' ' | b'\t' => if !*prev_space { tenths = tenths.saturating_add(25); *prev_space = true; },
                        _ if b.is_ascii_whitespace() => {}
                        _ => { *prev_space = false; tenths = tenths.saturating_add(usize::from(ASCII_PROSE_TENTHS[b as usize])); }
                    }
                }
            }
            InlineMode::HtmlTag => {
                if let Some(off) = bytes[i..].iter().position(|&b| b == b'>') {
                    i += off + 1;
                    *mode = InlineMode::Text { prev_space: false };
                } else {
                    return tenths;
                }
            }
            InlineMode::LinkDest { depth } => {
                while i < bytes.len() {
                    let b = bytes[i];
                    i += 1;
                    match b {
                        b'\\' => i = next_char_end(trimmed, i),
                        b'(' => *depth = depth.saturating_add(1),
                        b')' => { *depth = depth.saturating_sub(1); if *depth == 0 { *mode = InlineMode::Text { prev_space: false }; break; } }
                        _ => {}
                    }
                }
            }
            InlineMode::BracketSkip { depth } => {
                while i < bytes.len() {
                    let b = bytes[i];
                    i += 1;
                    match b {
                        b'\\' => i = next_char_end(trimmed, i),
                        b'[' => *depth = depth.saturating_add(1),
                        b']' => {
                            *depth = depth.saturating_sub(1);
                            if *depth == 0 {
                                *mode = match bytes.get(i) {
                                    Some(b'(') => { i += 1; InlineMode::LinkDest { depth: 1 } }
                                    Some(b'[') => { i += 1; InlineMode::BracketSkip { depth: 1 } }
                                    _ => InlineMode::Text { prev_space: false },
                                };
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    tenths
}

fn leading_indent(line: &str) -> (usize, usize) {
    let (bytes, mut i, mut indent) = (line.as_bytes(), 0usize, 0usize);
    while let Some(&b) = bytes.get(i) {
        match b { b' ' => indent = indent.saturating_add(1), b'\t' => indent = indent.saturating_add(4), _ => break }
        i += 1;
    }
    (i, indent)
}

enum FenceOpen { None, Bail, Code { marker: u8, len: usize, wrappable: bool } }

fn parse_fence_open(line: &str) -> FenceOpen {
    let bytes = line.as_bytes();
    let (mut i, indent) = leading_indent(line);
    let Some(&marker) = bytes.get(i).filter(|&&b| b == b'`' || b == b'~') else { return FenceOpen::None };
    let start = i;
    while bytes.get(i) == Some(&marker) { i += 1; }
    let (len, info) = (i - start, &line[i..]);
    if len < 3 || (marker == b'`' && info.contains('`')) { return FenceOpen::None; }
    // Bail on HTML entities/escapes in info strings (e.g. `merm&#97;id`) and compact card/math langs.
    if info.contains(['&', '\\']) { return FenceOpen::Bail; }
    let w = info.trim_start_matches([' ', '\t']).split([' ', '\t', ',', ';', '{', ':']).next().unwrap_or("");
    if w.eq_ignore_ascii_case("ui") || w.eq_ignore_ascii_case("mermaid") || w.eq_ignore_ascii_case("math") || w.eq_ignore_ascii_case("latex") {
        return FenceOpen::Bail;
    }
    if indent <= 3 { FenceOpen::Code { marker, len, wrappable: !(w.eq_ignore_ascii_case("diff") || w.eq_ignore_ascii_case("patch")) } }
    else { FenceOpen::None }
}

fn is_fence_close(line: &str, marker: u8, open_len: usize) -> bool {
    let bytes = line.as_bytes();
    let mut i = bytes.iter().take(3).take_while(|&&b| b == b' ').count();
    let start = i;
    while bytes.get(i) == Some(&marker) { i += 1; }
    i - start >= open_len && bytes[i..].iter().all(|&b| b == b' ' || b == b'\t')
}

fn strip_blockquote_max(mut line: &str, max: usize) -> (usize, &str) {
    if max == 0 || !line.as_bytes().first().is_some_and(|&b| b == b'>' || b == b' ') { return (0, line); }
    let mut depth = 0usize;
    while depth < max && let Some(rest) = Some(line.trim_start_matches(' ')).filter(|t| line.len() - t.len() <= 3).and_then(|t| t.strip_prefix('>')) {
        depth = depth.saturating_add(1);
        line = rest.strip_prefix(' ').unwrap_or(rest);
    }
    (depth, line)
}

/// CommonMark Type 1 (`style`/`script`/`pre`/`textarea`), 3 (`<?`), 4 (`<!A`), 5 (`<![`) raw HTML.
fn is_unbounded_html_open(trimmed: &str) -> bool {
    let Some(a) = trimmed.strip_prefix('<') else { return false };
    if a.starts_with('?') || a.starts_with("![") || a.strip_prefix('!').and_then(|s| s.as_bytes().first()).is_some_and(u8::is_ascii_alphabetic) { return true; }
    let t = a.split(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/')).next().unwrap_or("");
    t.eq_ignore_ascii_case("style") || t.eq_ignore_ascii_case("script") || t.eq_ignore_ascii_case("pre") || t.eq_ignore_ascii_case("textarea")
}

fn is_thematic_break(trimmed: &str) -> bool {
    let (mut marker, mut count) = (0u8, 0usize);
    for b in trimmed.bytes() {
        match b {
            b' ' | b'\t' => {}
            b'-' | b'*' | b'_' if marker == 0 || marker == b => { marker = b; count = count.saturating_add(1); }
            _ => return false,
        }
    }
    count >= 3
}

fn parse_atx_heading(trimmed: &str) -> Option<&str> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    let rest = (1..=6).contains(&hashes).then(|| &trimmed[hashes..])?;
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) { return None; }
    let body = rest.trim().trim_end_matches('#');
    Some(if body.ends_with([' ', '\t']) || body.is_empty() { body.trim_end() } else { rest.trim() })
}

fn parse_list_item(trimmed: &str, can_interrupt_ordered: bool) -> Option<&str> {
    let bytes = trimmed.as_bytes();
    if bytes.first().is_some_and(|&b| matches!(b, b'-' | b'*' | b'+')) && bytes.get(1).is_some_and(|&b| b == b' ' || b == b'\t') {
        let r = trimmed[2..].trim_start_matches([' ', '\t']);
        let r = r.strip_prefix("[ ] ").or_else(|| r.strip_prefix("[x] ")).or_else(|| r.strip_prefix("[X] ")).unwrap_or(r);
        return (!r.is_empty()).then_some(r);
    }
    let d = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if (1..=9).contains(&d) && bytes.get(d).is_some_and(|&b| b == b'.' || b == b')')
        && bytes.get(d + 1).is_some_and(|&b| b == b' ' || b == b'\t') && (can_interrupt_ordered || &trimmed[..d] == "1")
    {
        let r = trimmed[d + 2..].trim_start_matches([' ', '\t']);
        return (!r.is_empty()).then_some(r);
    }
    None
}

fn table_cell_count(trimmed: &str) -> usize {
    if !trimmed.contains('|') || trimmed.contains("\\|") { return 0; }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    if inner.trim().is_empty() { return 0; }
    let (mut in_code, mut cells) = (false, 1usize);
    for b in inner.bytes() {
        match b { b'`' => in_code = !in_code, b'|' if in_code => return 0, b'|' => cells = cells.saturating_add(1), _ => {} }
    }
    cells
}

fn table_separator_cells(trimmed: &str) -> usize {
    if !trimmed.contains('|') { return 0; }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut count = 0usize;
    for seg in inner.split('|') {
        let s = seg.trim_matches([' ', '\t']);
        let s = s.strip_prefix(':').unwrap_or(s);
        let s = s.strip_suffix(':').unwrap_or(s);
        if s.is_empty() || !s.bytes().all(|b| b == b'-') { return 0; }
        count = count.saturating_add(1);
    }
    count
}

#[inline]
fn code_line_tenths(body: &str) -> usize {
    let s = body.trim_end();
    if s.is_ascii() {
        return s.bytes().filter(|&b| (0x21..=0x7E).contains(&b)).count().saturating_mul(60);
    }
    s.chars().fold(0usize, |a, c| a.saturating_add(glyph_min_tenths(c, true)))
}

#[derive(Default)]
struct ProseAcc { prev_tenths: usize, last_tenths: usize, last_table_cells: usize, inline: InlineMode, in_list: bool, quote_depth: usize }
impl ProseAcc {
    #[inline]
    fn join(a: usize, b: usize) -> usize { if a > 0 && b > 0 { a.saturating_add(25).saturating_add(b) } else { a.saturating_add(b) } }
}

/// Explicit block-level state machine shared by [`estimate_markdown`] and [`summary`].
enum ScanMode { Idle, Prose(ProseAcc), Fence { marker: u8, len: usize, wrappable: bool, quote_depth: usize }, Table, HtmlBlock, HtmlComment, MathBlock }
enum ScanEffect { Continue, Bail }

trait MarkdownSink {
    fn push_prose(&mut self, tenths: usize);
    fn push_code(&mut self, wrappable: bool, body: &str);
    fn push_table_row(&mut self);
}

const _: Option<&dyn MarkdownSink> = None;

struct DirectTotals { col_w_tenths: usize, wrap_code: bool, prose_lines: usize, code_lines: usize, table_rows: usize }
impl MarkdownSink for DirectTotals {
    #[inline]
    fn push_prose(&mut self, tenths: usize) {
        if tenths > 0 { self.prose_lines = self.prose_lines.saturating_add(wrapped_lines(tenths, self.col_w_tenths)); }
    }
    #[inline]
    fn push_code(&mut self, wrappable: bool, body: &str) {
        let n = if self.wrap_code && wrappable { wrapped_lines(code_line_tenths(body), self.col_w_tenths) } else { 1 };
        self.code_lines = self.code_lines.saturating_add(n);
    }
    #[inline]
    fn push_table_row(&mut self) { self.table_rows = self.table_rows.saturating_add(1); }
}

fn flush_mode(mode: &mut ScanMode, sink: &mut dyn MarkdownSink) {
    if let ScanMode::Prose(acc) = std::mem::replace(mode, ScanMode::Idle) {
        sink.push_prose(ProseAcc::join(acc.prev_tenths, acc.last_tenths));
    }
}

#[inline(never)]
fn step_markdown_line(mode: &mut ScanMode, sink: &mut dyn MarkdownSink, raw: &str, has_comment: bool, has_pipe: bool) -> ScanEffect {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    // Inside a fence, strip AT MOST the fence's own `quote_depth` so literal `> ``` ` cannot close it.
    if let ScanMode::Fence { marker, len, wrappable, quote_depth: qd } = *mode {
        let (depth, body) = strip_blockquote_max(line, qd);
        if depth < qd { *mode = ScanMode::Idle; }
        else if is_fence_close(body, marker, len) { *mode = ScanMode::Idle; return ScanEffect::Continue; }
        else {
            sink.push_code(wrappable, body);
            return ScanEffect::Continue;
        }
    }
    let (quote_depth, rest) = strip_blockquote_max(line, usize::MAX);
    // Bail on any fence marker inside skip modes to prevent fence desync.
    match mode {
        ScanMode::HtmlComment => { if rest.contains("```") || rest.contains("~~~") { return ScanEffect::Bail; } else if line.contains("-->") { *mode = ScanMode::Idle; } return ScanEffect::Continue; }
        ScanMode::MathBlock => { if rest.contains("```") || rest.contains("~~~") { return ScanEffect::Bail; } else if rest.contains("$$") { *mode = ScanMode::Idle; } return ScanEffect::Continue; }
        ScanMode::HtmlBlock => { if rest.trim().is_empty() { *mode = ScanMode::Idle; } else if rest.contains("```") || rest.contains("~~~") { return ScanEffect::Bail; } return ScanEffect::Continue; }
        ScanMode::Idle | ScanMode::Prose(_) | ScanMode::Table | ScanMode::Fence { .. } => {}
    }
    let (lead_i, indent) = leading_indent(rest);
    if lead_i == rest.len() { flush_mode(mode, sink); return ScanEffect::Continue; }
    let rest_bytes = rest.as_bytes();
    let first_non_tab = rest_bytes[lead_i];
    let last_byte = rest_bytes[rest_bytes.len() - 1];
    let trimmed = if first_non_tab > b' ' && first_non_tab < 0x80 && last_byte > b' ' && last_byte < 0x80 {
        &rest[lead_i..]
    } else {
        rest[lead_i..].trim()
    };
    if trimmed.is_empty() { flush_mode(mode, sink); return ScanEffect::Continue; }
    let tbytes = trimmed.as_bytes();
    let first = tbytes[0];
    // Bail on 4-space/tab indented blocks when `Idle` (indented code vs loose-list continuation).
    if matches!(mode, ScanMode::Idle) && indent >= 4 { return ScanEffect::Bail; }
    if matches!(first_non_tab, b'`' | b'~') {
        match parse_fence_open(rest) {
            FenceOpen::Bail => return ScanEffect::Bail,
            FenceOpen::Code { marker, len, wrappable } => {
                flush_mode(mode, sink);
                *mode = ScanMode::Fence { marker, len, wrappable, quote_depth };
                return ScanEffect::Continue;
            }
            FenceOpen::None => {}
        }
    }
    // Bail on list-indented fence openers (`indent >= 4` inside a list continuation).
    if indent >= 4 && matches!(first, b'`' | b'~') && matches!(mode, ScanMode::Prose(acc) if acc.in_list) && !matches!(parse_fence_open(trimmed), FenceOpen::None) {
        return ScanEffect::Bail;
    }
    if has_comment && memchr::memchr(b'<', tbytes).is_some() && let Some(pos) = trimmed.rfind("<!--") && !trimmed[pos + 4..].contains("-->") {
        flush_mode(mode, sink); *mode = ScanMode::HtmlComment; return ScanEffect::Continue;
    }
    if first == b'<' {
        if is_unbounded_html_open(trimmed) { return ScanEffect::Bail; }
        if tbytes.get(1).is_some_and(|&b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?')) {
            flush_mode(mode, sink); *mode = ScanMode::HtmlBlock; return ScanEffect::Continue;
        }
    }
    if first == b'$' || first == b'\\' {
        if trimmed == "$" || trimmed.starts_with("\\[") { return ScanEffect::Bail; }
        if let Some(after) = trimmed.strip_prefix("$$") {
            flush_mode(mode, sink); if !after.contains("$$") { *mode = ScanMode::MathBlock; } return ScanEffect::Continue;
        }
    }
    if has_pipe && quote_depth == 0 && indent <= 3 && let ScanMode::Prose(acc) = mode && acc.last_table_cells > 0 && memchr::memchr(b'|', tbytes).is_some() && table_separator_cells(trimmed) == acc.last_table_cells {
        sink.push_prose(acc.prev_tenths);
        sink.push_table_row();
        *mode = ScanMode::Table;
        return ScanEffect::Continue;
    }
    if (matches!(first, b'-' | b'*' | b'_') && is_thematic_break(trimmed))
        || (first == b'=' && matches!(mode, ScanMode::Prose(_)) && tbytes.iter().all(|&b| b == b'='))
    {
        flush_mode(mode, sink); return ScanEffect::Continue;
    }
    if first == b'#' && let Some(heading) = parse_atx_heading(trimmed) {
        flush_mode(mode, sink);
        sink.push_prose(prose_visible_tenths(heading, &mut InlineMode::default()));
        return ScanEffect::Continue;
    }
    // Bail on link reference definitions (`[id]: url` can hide multi-line invisible titles).
    if first == b'[' && trimmed.contains("]:") { return ScanEffect::Bail; }
    if matches!(mode, ScanMode::Table) {
        if has_pipe && quote_depth == 0 && memchr::memchr(b'|', tbytes).is_some() && (!matches!(first, b'-' | b'*' | b'+' | b'0'..=b'9') || parse_list_item(trimmed, true).is_none()) {
            if table_separator_cells(trimmed) == 0 { sink.push_table_row(); }
            return ScanEffect::Continue;
        }
        *mode = ScanMode::Idle;
    }
    let can_interrupt_ordered = match mode { ScanMode::Prose(acc) => acc.in_list, _ => true };
    if matches!(first, b'-' | b'*' | b'+' | b'0'..=b'9') && let Some(item) = parse_list_item(trimmed, can_interrupt_ordered) {
        if item.as_bytes().first().is_some_and(|&b| matches!(b, b' ' | b'\t' | b'`' | b'~')) && !matches!(parse_fence_open(item), FenceOpen::None) { return ScanEffect::Bail; }
        flush_mode(mode, sink);
        let mut inline = InlineMode::default();
        let last_tenths = prose_visible_tenths(item, &mut inline);
        *mode = ScanMode::Prose(ProseAcc { last_tenths, inline, in_list: true, quote_depth, ..ProseAcc::default() });
        return ScanEffect::Continue;
    }
    if let ScanMode::Prose(acc) = mode && quote_depth <= acc.quote_depth {
        let tenths = prose_visible_tenths_trimmed(trimmed, &mut acc.inline);
        acc.prev_tenths = ProseAcc::join(acc.prev_tenths, acc.last_tenths);
        acc.last_tenths = tenths;
        acc.last_table_cells = if has_pipe && quote_depth == 0 && indent <= 3 && matches!(acc.inline, InlineMode::Text { .. }) && memchr::memchr(b'|', tbytes).is_some() { table_cell_count(trimmed) } else { 0 };
        acc.quote_depth = quote_depth;
        return ScanEffect::Continue;
    }
    flush_mode(mode, sink);
    let mut inline = InlineMode::default();
    let last_tenths = prose_visible_tenths_trimmed(trimmed, &mut inline);
    let last_table_cells = if has_pipe && quote_depth == 0 && indent <= 3 && matches!(inline, InlineMode::Text { .. }) && memchr::memchr(b'|', tbytes).is_some() { table_cell_count(trimmed) } else { 0 };
    *mode = ScanMode::Prose(ProseAcc { last_tenths, last_table_cells, inline, quote_depth, ..ProseAcc::default() });
    ScanEffect::Continue
}

#[inline(never)]
fn scan_markdown(body: &str, sink: &mut dyn MarkdownSink) -> bool {
    let capped = cap_utf8(body, ESTIMATE_MAX_BYTES);
    let cbytes = capped.as_bytes();
    let has_comment = memchr::memmem::find(cbytes, b"<!--").is_some();
    let has_pipe = memchr::memchr(b'|', cbytes).is_some();
    let mut mode = ScanMode::Idle;
    let mut start = 0usize;
    while let Some(off) = memchr::memchr(b'\n', &cbytes[start..]) {
        let end = start + off;
        if matches!(step_markdown_line(&mut mode, sink, &capped[start..end], has_comment, has_pipe), ScanEffect::Bail) { return false; }
        start = end + 1;
    }
    if matches!(step_markdown_line(&mut mode, sink, &capped[start..], has_comment, has_pipe), ScanEffect::Bail) { return false; }
    flush_mode(&mut mode, sink);
    true
}

fn estimate_markdown(body: &str, col_w_tenths: usize, wrap_code: bool) -> Option<f32> {
    let mut totals = DirectTotals { col_w_tenths, wrap_code, prose_lines: 0, code_lines: 0, table_rows: 0 };
    if !scan_markdown(body, &mut totals) { return None; }
    finalize_estimate((totals.prose_lines as f32) * PROSE_LINE_H + (totals.code_lines as f32) * CODE_LINE_H + (totals.table_rows as f32) * TABLE_ROW_H)
}
