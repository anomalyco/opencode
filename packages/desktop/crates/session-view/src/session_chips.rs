//! Session ids in a reply's Markdown as chips: `ses_` and its letters, written as plain text
//! or alone in inline code, read as the session's title in the session-mention chip's colours.
//! A press opens it, a right-click offers Copy Session ID, and resting on it says where it sits
//! and what it's doing. Code blocks, links and ids the host doesn't know stay as written.

use std::hash::{Hash, Hasher};

pub use opencode_kit::mention::{SessionRef, find_session_ids as find, plain_session_ids as plain_ids};
use rune::{LinkPaint, Span};

use crate::TimelineHost;
use crate::palette::Pal;
use crate::user_parts::{session_link, session_of_link, session_of_raw_link};

/// Appends `t` with Markdown's punctuation escaped into `out`, to sit inside a link's words.
pub(crate) fn escape_into(out: &mut String, t: &str) {
    out.reserve(t.len());
    for c in t.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '~' | '|' | '!' | '(' | ')') {
            out.push('\\');
        }
        out.push(if c == '\n' { ' ' } else { c });
    }
}

/// `src` with each id [`find`] finds rewritten: known sessions become `[@Title](session:<id>)`,
/// while unknown, archived, or active-session IDs stay inline code wrapped in `session-raw:<id>`
/// so right-clicking still opens the session reference menu (`markdown-session-links.ts`, #63083).
pub fn rewrite(src: &str, known: impl Fn(&str) -> Option<SessionRef>) -> Option<String> {
    rewrite_tracked(src, known).map(|(out, _)| out)
}

pub(crate) type RewriteEdit = (std::ops::Range<usize>, usize);

pub(crate) fn rewrite_tracked(
    src: &str,
    known: impl Fn(&str) -> Option<SessionRef>,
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
                escape_into(&mut out, info.label(id));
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

/// What the ids in `src` read as now, for a row's memo: it changes when one is looked up, renamed,
/// starts or stops, and each minute while any is known, so the hover's "5m ago" stays true.
pub fn version<S: TimelineHost>(s: &S, src: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut any = false;
    for (_, id) in find(src) {
        let r = s.session_ref(id);
        any |= r.is_some();
        (id, r).hash(&mut h);
    }
    if any {
        (s.now_minute_ms() / 60_000).hash(&mut h);
    }
    h.finish()
}

/// Rewrites `src`'s ids for drawing, when the host knows them.
pub fn chips<S: TimelineHost>(s: &S, src: &str) -> Option<String> {
    rewrite(src, |id| s.session_ref(id))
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
    find(src)
        .into_iter()
        .filter_map(|(_, id)| Some((session_link(id), tip(&s.session_ref(id)?, id, s.now_minute_ms()))))
        .collect()
}

/// "5m ago"-style age from milliseconds, in the interface's language, as Desktop's short
/// relative times (`common.time.*.short`).
fn ago(now: i64, then: i64) -> String {
    let s = ((now - then) / 1000).max(0);
    match s {
        0..60 => opencode_i18n::t!("common.time.justNow").to_owned(),
        60..3600 => opencode_i18n::t!("common.time.minutesAgo.short", count = s / 60),
        3600..86_400 => opencode_i18n::t!("common.time.hoursAgo.short", count = s / 3600),
        _ => opencode_i18n::t!("common.time.daysAgo.short", count = s / 86_400),
    }
}
