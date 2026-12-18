//! A row kept between frames: its hash covers what the row draws, not the whole list.

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::SessionInfo;
use opencode_ui::dialog as dlg;
use opencode_ui::palette::Pal;
use opencode_ui::style::touch_controls;
use rune::{Color, El};

use super::entry_row::{entry_row, file_parts};
use super::parts::{project_of, relative_time};
use super::snippet::{SnippetQuery, snippet};
use super::stacked;
use crate::entries::{Action, Entry};
use crate::{FullTextRow, SwitcherHost, SwitcherMode};

/// A landing may change a few visible rows; re-use the rest, including their handlers. Use the
/// actual age string and match spans, not a ticking clock or the generation of the whole list.
#[allow(clippy::too_many_arguments)]
pub(super) fn memo_row<H: SwitcherHost + 'static>(
    s: &H,
    p: &Pal,
    e: &Entry,
    lit: bool,
    q: &str,
    sq: Option<&SnippetQuery>,
    w: f32,
    place: (usize, usize),
    fulltext: &[FullTextRow],
) -> El {
    let hash = memo_hash(s, p, e, lit, q, sq, w, place, fulltext);
    // `rune::memo` assigns its ID as the root element's key, so reuse `sw-*` to match
    // `switcher-input`'s `active_descendant` and `scroll_into_view_in` lookups.
    let (mut buf, mut overflow) = ([0u8; 192], String::new());
    let key = with_prefixed_key(&mut buf, &mut overflow, "sw-", e.key.as_str());
    rune::memo(key, hash, || entry_row(s, p, e, lit, q, sq, w, fulltext).position_in_set(place.0, place.1))
}

/// Formats `"{prefix}{key}"` into a 192-byte stack buffer, falling back to `overflow` only when
/// `prefix.len() + key.len() > 192`.
#[inline]
fn with_prefixed_key<'a>(
    buf: &'a mut [u8; 192],
    overflow: &'a mut String,
    prefix: &str,
    key: &str,
) -> &'a str {
    let len = prefix.len().saturating_add(key.len());
    if let Some(dst) = buf.get_mut(..len) {
        dst[..prefix.len()].copy_from_slice(prefix.as_bytes());
        dst[prefix.len()..].copy_from_slice(key.as_bytes());
        if let Ok(s) = std::str::from_utf8(dst) {
            return s;
        }
    }
    overflow.clear();
    overflow.reserve(len);
    overflow.push_str(prefix);
    overflow.push_str(key);
    overflow.as_str()
}

#[allow(clippy::too_many_arguments)]
fn memo_hash(
    s: &dyn SwitcherHost,
    p: &Pal,
    e: &Entry,
    lit: bool,
    q: &str,
    sq: Option<&SnippetQuery>,
    w: f32,
    place: (usize, usize),
    fulltext: &[FullTextRow],
) -> u64 {
    let mut v = DefaultHasher::new();
    // Not the query itself: what the row draws from it, its highlights and its line of context, so
    // a row a new query leaves as it was is kept.
    (e, w.to_bits(), lit, place, stacked(s, e), touch_controls()).hash(&mut v);
    let mark = |t: &str| dlg::first_match_span(t, q, Color::TRANSPARENT).map(|m| (m.start, m.end));
    match &e.action {
        Action::File(path) => {
            let (dir, name) = file_parts(path);
            (mark(&dir), mark(name)).hash(&mut v);
        }
        _ => (mark(&e.title), mark(&e.description)).hash(&mut v),
    }
    let found_snippet = snippet(e, sq, fulltext);
    found_snippet.is_some().hash(&mut v);
    let sw = s.switcher();
    (sw.mode as u8, p.theme, p.generation, p.dark, p.forced, opencode_i18n::locale().id(), e.hint.map(|b| b.keycaps())).hash(&mut v);
    let own = matches!(e.action, Action::Session(_)).then(|| s.active_server());
    let session = match (&e.action, own.as_ref()) {
        (Action::Session(id), Some(server)) => Some((server, id, None)),
        (Action::RemoteSession { server, id }, _) => Some((server, id, sw.remotes.iter().find(|r| r.server == *server))),
        _ => None,
    };
    if let Action::Project { server, .. } = &e.action {
        s.avatar_memo_version().hash(&mut v);
        if let Some(proj) = project_of(s, server, &e.project) {
            (&proj.name, &proj.directory, &proj.icon.color, proj.icon.source(&proj.id)).hash(&mut v);
        }
    }
    if let Some((server, id, remote)) = session {
        let (marks, open) = match &e.action {
            Action::RemoteSession { server, .. } => (s.remote_session_marks(server, id, remote.and_then(|r| r.session(id))), false),
            _ => (crate::cached_session_marks(s, id), remote.is_none() && s.is_session_open(id)),
        };
        (server, marks.busy, marks.attention, marks.unread, open, e.updated.map(|t| relative_time(s.now_minute_ms(), t))).hash(&mut v);
        s.avatar_memo_version().hash(&mut v);
        if let Some(remote) = remote {
            remote.session(id).map(SessionInfo::unread).hash(&mut v);
            if let Some(proj) = remote.project(&e.project) {
                (&proj.name, &proj.directory, &proj.icon.color, proj.icon.source(&proj.id)).hash(&mut v);
            }
        }
        if matches!(sw.mode, SwitcherMode::Sessions | SwitcherMode::Archived | SwitcherMode::QuickOpen) {
            s.is_session_hidden(server, id).hash(&mut v);
        }
        if let Some(r) = found_snippet {
            (r.kind, &r.snippet.text, &r.snippet.marks, r.snippet.cut_before, r.snippet.cut_after, r.more).hash(&mut v);
        }
    }
    v.finish()
}
