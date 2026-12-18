//! Session ids in a reply's Markdown as chips: `ses_` and its letters, written as plain text
//! or alone in inline code, read as the session's title in the session-mention chip's colours.
//! A press opens it, a right-click offers Copy Session ID, and resting on it says where it sits
//! and what it's doing. Code blocks, links and ids the host doesn't know stay as written.

use std::hash::{Hash, Hasher};

pub mod preview;

pub use opencode_kit::mention::{
    SessionRef, find_session_ids as find, plain_session_ids as plain_ids, short_session_label,
};
use rune::{LinkPaint, Span};

use crate::TimelineHost;
use crate::palette::Pal;
use crate::user_parts::{session_link, session_of_link, session_of_raw_link};

/// Appends `t` with Markdown's punctuation escaped into `out`, to sit inside a link's words.
/// `(` and `)` stay unescaped so they don't form `\(...\)` inline math; `$` is escaped.
pub(crate) fn escape_into(out: &mut String, t: &str) {
    out.reserve(t.len());
    for c in t.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '~' | '|' | '!' | '$') {
            out.push('\\');
        }
        out.push(if c == '\n' { ' ' } else { c });
    }
}

/// `src` with each id [`find`] finds rewritten: known sessions become `[@Title](session:<id>)`,
/// while unknown, archived, or active-session IDs stay inline code wrapped in `session-raw:<id>`
/// so right-clicking still opens the session reference menu (`markdown-session-links.ts`, #63083).
pub fn rewrite(src: &str, known: impl Fn(&str) -> Option<SessionRef>) -> Option<String> {
    rewrite_tracked_inner(src, &known).map(|(out, _)| out)
}

pub(crate) type RewriteEdit = (std::ops::Range<usize>, usize);

/// Pre-resolved chip match from [`resolve_with_version`] reused by [`rewrite_from_resolved`] so
/// `TurnText` row builds execute `find_session_ids` and `TimelineHost::session_ref` once.
pub(crate) struct ResolvedChip {
    replace: std::ops::Range<usize>,
    id: std::ops::Range<usize>,
    info: Option<SessionRef>,
}

/// Content features introduced by a session-chip rewrite so callers can update a cached
/// `TextScan` instead of discarding it.
#[derive(Clone, Copy, Default)]
pub(crate) struct RewriteAdded {
    pub(crate) has_raw: bool,
    pub(crate) has_tick: bool,
    pub(crate) has_img: bool,
    pub(crate) has_pipe: bool,
    pub(crate) has_inline_math: bool,
    pub(crate) has_math_word: bool,
    pub(crate) has_video: bool,
    pub(crate) consumed_backtick: bool,
}

pub(crate) struct ChipRewrite {
    pub(crate) text: String,
    pub(crate) tips: Vec<(String, String)>,
    pub(crate) added: RewriteAdded,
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

fn note_label_flags(label: &str, added: &mut RewriteAdded) {
    let bytes = label.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        match bytes[i] {
            b'`' => added.has_tick = true,
            b'|' => added.has_pipe = true,
            // `escape_into` turns `[` -> `\[` (and keeps `$` / `\(` as `\$` / `\\(`), matching `FLAG_MATH`.
            b'$' | b'[' => added.has_inline_math = true,
            b'\\' if i + 1 < len && bytes[i + 1] == b'(' => added.has_inline_math = true,
            b's' => {
                if !added.has_raw && i + 12 <= len && &bytes[i + 1..i + 12] == b"ession-raw:" {
                    added.has_raw = true;
                }
            }
            b'l' | b'L' => {
                if !added.has_math_word
                    && i + 5 <= len
                    && bytes[i + 1..i + 5].eq_ignore_ascii_case(b"atex")
                {
                    added.has_math_word = true;
                }
            }
            b'm' | b'M' => {
                if !added.has_math_word
                    && i + 4 <= len
                    && bytes[i + 1..i + 4].eq_ignore_ascii_case(b"ath")
                {
                    added.has_math_word = true;
                }
            }
            b'.' => {
                if !added.has_video && matches_video_ext(&bytes[i + 1..]) {
                    added.has_video = true;
                }
            }
            _ => {}
        }
        i += 1;
    }
}

type ChipEntry<'a> = (std::ops::Range<usize>, &'a str, Option<SessionRef>);

#[inline(never)]
fn write_chips<'a>(
    src: &'a str,
    count: usize,
    entries: &mut dyn Iterator<Item = ChipEntry<'a>>,
    now_minute_ms: &dyn Fn() -> i64,
    mut edits: Option<&mut Vec<RewriteEdit>>,
) -> ChipRewrite {
    let mut out = String::with_capacity(src.len() + count * 24);
    let mut tips = Vec::new();
    let mut added = RewriteAdded::default();
    let mut now: Option<i64> = None;
    let mut at = 0usize;
    let bytes = src.as_bytes();
    for (r, id, info) in entries {
        out.push_str(&src[at..r.start]);
        // `!ses_…` or `` !`ses_…` `` rewrites to `![…](…)`, introducing a Markdown image opener.
        if r.start > 0 && bytes[r.start - 1] == b'!' {
            added.has_img = true;
        }
        // Inline-code chip spans start with `` ` ``; replacing a backtick run can remove a fence
        // marker (e.g. blockquoted triple-backtick ID), so callers must not keep stale fence flags.
        if bytes[r.start] == b'`' {
            added.consumed_backtick = true;
        }
        let before = out.len();
        match info {
            Some(info) => {
                let label = info.short_label(id);
                note_label_flags(&label, &mut added);
                out.push_str("[@");
                escape_into(&mut out, &label);
                out.push_str("](session:");
                out.push_str(id);
                out.push(')');
                let now_ms = *now.get_or_insert_with(now_minute_ms);
                tips.push((session_link(id), tip(&info, id, now_ms)));
            }
            None => {
                added.has_raw = true;
                added.has_tick = true;
                out.push_str("[`");
                out.push_str(id);
                out.push_str("`](session-raw:");
                out.push_str(id);
                out.push(')');
            }
        }
        let end = r.end;
        if let Some(e) = edits.as_deref_mut() {
            e.push((r, out.len() - before));
        }
        at = end;
    }
    out.push_str(&src[at..]);
    ChipRewrite {
        text: out,
        tips,
        added,
    }
}

pub(crate) fn rewrite_tracked(
    src: &str,
    known: impl Fn(&str) -> Option<SessionRef>,
) -> Option<(String, Vec<RewriteEdit>)> {
    rewrite_tracked_inner(src, &known)
}

#[inline(never)]
fn rewrite_tracked_inner(
    src: &str,
    known: &dyn Fn(&str) -> Option<SessionRef>,
) -> Option<(String, Vec<RewriteEdit>)> {
    let found = find(src);
    if found.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(src.len() + found.len() * 24);
    let mut edits = Vec::with_capacity(found.len());
    let mut at = 0;
    for (r, id) in found {
        out.push_str(&src[at..r.start]);
        let before = out.len();
        match known(id) {
            Some(info) => {
                out.push_str("[@");
                escape_into(&mut out, &info.short_label(id));
                out.push_str("](session:");
                out.push_str(id);
                out.push(')');
            }
            None => {
                out.push_str("[`");
                out.push_str(id);
                out.push_str("`](session-raw:");
                out.push_str(id);
                out.push(')');
            }
        }
        edits.push((r.clone(), out.len() - before));
        at = r.end;
    }
    out.push_str(&src[at..]);
    Some((out, edits))
}

/// Computes the exact same memo version as [`version`] while retaining resolved chip matches for
/// [`rewrite_from_resolved`] on memo misses.
pub(crate) fn resolve_with_version<S: TimelineHost>(s: &S, src: &str) -> (u64, Vec<ResolvedChip>) {
    resolve_with_version_inner(src, &|id| s.session_ref(id), &|| s.now_minute_ms())
}

#[inline(never)]
fn resolve_with_version_inner(
    src: &str,
    lookup: &dyn Fn(&str) -> Option<SessionRef>,
    now_minute_ms: &dyn Fn() -> i64,
) -> (u64, Vec<ResolvedChip>) {
    let found = find(src);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut any = false;
    let mut resolved = Vec::with_capacity(found.len());
    for (replace, id) in found {
        let info = lookup(id);
        any |= info.is_some();
        (id, &info).hash(&mut h);
        let rel = src[replace.clone()].find("ses_").unwrap_or(0);
        let id_range = (replace.start + rel)..(replace.start + rel + id.len());
        resolved.push(ResolvedChip {
            replace,
            id: id_range,
            info,
        });
    }
    if any {
        (now_minute_ms() / 60_000).hash(&mut h);
    }
    (h.finish(), resolved)
}

/// Rewrites `src` and builds hover tooltips from matches pre-resolved by [`resolve_with_version`].
pub(crate) fn rewrite_from_resolved<S: TimelineHost>(
    s: &S,
    src: &str,
    resolved: Vec<ResolvedChip>,
) -> Option<ChipRewrite> {
    rewrite_from_resolved_inner(src, resolved, &|| s.now_minute_ms())
}

#[inline(never)]
fn rewrite_from_resolved_inner(
    src: &str,
    resolved: Vec<ResolvedChip>,
    now_minute_ms: &dyn Fn() -> i64,
) -> Option<ChipRewrite> {
    if resolved.is_empty() {
        return None;
    }
    let count = resolved.len();
    let mut entries = resolved
        .into_iter()
        .map(|c| (c.replace, &src[c.id], c.info));
    Some(write_chips(src, count, &mut entries, now_minute_ms, None))
}

/// Single-pass chip rewrite + tooltips executing `find` and `s.session_ref` once.
pub(crate) fn rewrite_with_tips<S: TimelineHost>(s: &S, src: &str) -> Option<ChipRewrite> {
    rewrite_with_tips_inner(src, &|id| s.session_ref(id), &|| s.now_minute_ms())
}

#[inline(never)]
fn rewrite_with_tips_inner(
    src: &str,
    lookup: &dyn Fn(&str) -> Option<SessionRef>,
    now_minute_ms: &dyn Fn() -> i64,
) -> Option<ChipRewrite> {
    let found = find(src);
    if found.is_empty() {
        return None;
    }
    let count = found.len();
    let mut entries = found.into_iter().map(|(r, id)| (r, id, lookup(id)));
    Some(write_chips(src, count, &mut entries, now_minute_ms, None))
}

/// Single-pass chip rewrite + tooltips + edit ranges for user-bubble mention remapping.
pub(crate) fn rewrite_tracked_with_tips<S: TimelineHost>(
    s: &S,
    src: &str,
) -> Option<(ChipRewrite, Vec<RewriteEdit>)> {
    rewrite_tracked_with_tips_inner(src, &|id| s.session_ref(id), &|| s.now_minute_ms())
}

#[inline(never)]
fn rewrite_tracked_with_tips_inner(
    src: &str,
    lookup: &dyn Fn(&str) -> Option<SessionRef>,
    now_minute_ms: &dyn Fn() -> i64,
) -> Option<(ChipRewrite, Vec<RewriteEdit>)> {
    let found = find(src);
    if found.is_empty() {
        return None;
    }
    let count = found.len();
    let mut edits = Vec::with_capacity(count);
    let mut entries = found.into_iter().map(|(r, id)| (r, id, lookup(id)));
    let chips = write_chips(src, count, &mut entries, now_minute_ms, Some(&mut edits));
    Some((chips, edits))
}

/// What the ids in `src` read as now, for a row's memo: it changes when one is looked up, renamed,
/// starts or stops, and each minute while any is known, so the hover's "5m ago" stays true.
pub fn version<S: TimelineHost>(s: &S, src: &str) -> u64 {
    version_inner(src, &|id| s.session_ref(id), &|| s.now_minute_ms())
}

#[inline(never)]
fn version_inner(
    src: &str,
    lookup: &dyn Fn(&str) -> Option<SessionRef>,
    now_minute_ms: &dyn Fn() -> i64,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut any = false;
    for (_, id) in find(src) {
        let r = lookup(id);
        any |= r.is_some();
        (id, r).hash(&mut h);
    }
    if any {
        (now_minute_ms() / 60_000).hash(&mut h);
    }
    h.finish()
}

/// Rewrites `src`'s ids for drawing, when the host knows them.
pub fn chips<S: TimelineHost>(s: &S, src: &str) -> Option<String> {
    rewrite_tracked_inner(src, &|id| s.session_ref(id)).map(|(out, _)| out)
}

/// A session reference's look (`markdown.css`'s `.markdown-session-link`, anomalyco/opencode#63083):
/// muted medium-weight text with hover underline for known sessions, plain mono for unknown IDs.
pub fn look(p: &Pal, url: &str) -> Option<(Span, LinkPaint)> {
    if session_of_link(url).is_some() {
        let rest = Span::new(0, 0).color(p.muted).weight(530.0);
        return Some((rest, LinkPaint::new().color(p.muted).underline(p.muted)));
    }
    if session_of_raw_link(url).is_some() {
        let rest = Span::new(0, 0).color(p.text).bg(p.inline_code_bg, 4.0);
        return Some((rest, LinkPaint::new()));
    }
    None
}

/// What resting on the chip for `id` says: its title, the session that started it, and whether
/// it runs or when it last did.
pub fn tip(info: &SessionRef, id: &str, now: i64) -> String {
    let mut lines = vec![info.label(id).to_owned()];
    match info.parent.as_deref() {
        Some("") => lines.push(opencode_i18n::t!("rune.session.chip.subagent").to_owned()),
        Some(parent) => lines.push(opencode_i18n::t!("rune.session.chip.subagentOf", parent = parent)),
        None => {}
    }
    if info.busy {
        lines.push(opencode_i18n::t!("rune.session.chip.running").to_owned());
    } else if info.updated > 0 {
        lines.push(opencode_i18n::t!("rune.session.chip.active", ago = ago(now, info.updated)));
    }
    lines.push(id.to_owned());
    lines.join("\n")
}

/// The tooltips for the chips [`chips`] drew from `src`, by link.
pub fn tips<S: TimelineHost>(s: &S, src: &str) -> Vec<(String, String)> {
    tips_inner(src, &|id| s.session_ref(id), &|| s.now_minute_ms())
}

#[inline(never)]
fn tips_inner(
    src: &str,
    lookup: &dyn Fn(&str) -> Option<SessionRef>,
    now_minute_ms: &dyn Fn() -> i64,
) -> Vec<(String, String)> {
    find(src)
        .into_iter()
        .filter_map(|(_, id)| Some((session_link(id), tip(&lookup(id)?, id, now_minute_ms()))))
        .collect()
}

/// "5m ago"-style age from milliseconds, in the interface's language, as Desktop's short
/// relative times (`common.time.*.short`).
pub(super) fn ago(now: i64, then: i64) -> String {
    let s = ((now - then) / 1000).max(0);
    match s {
        0..60 => opencode_i18n::t!("common.time.justNow").to_owned(),
        60..3600 => opencode_i18n::t!("common.time.minutesAgo.short", count = s / 60),
        3600..86_400 => opencode_i18n::t!("common.time.hoursAgo.short", count = s / 3600),
        _ => opencode_i18n::t!("common.time.daysAgo.short", count = s / 86_400),
    }
}
