//! Keep a session's stored line comments, focus, and composer cards in sync.

use opencode_kit::model::{CommentOrigin, DiffSide, FileComment, PromptComment};
use rune::Tx;
use rune_kit::diff::Side;

use super::{LineComment, LineComments, LineCommentsHost, Range, Spot, Surface, focus};

fn ordered_selection(selection: Range) -> ((u32, u32), Option<DiffSide>, Option<DiffSide>) {
    let to_side = |s| match s {
        Side::Old => DiffSide::Deletions,
        Side::New => DiffSide::Additions,
    };
    let (mut start, mut end) = (selection.start, selection.end);
    let mut side = selection.side.map(to_side);
    let mut end_side = selection.end_side.map(to_side).or(side);
    if start > end {
        std::mem::swap(&mut start, &mut end);
        std::mem::swap(&mut side, &mut end_side);
    }
    ((start, end), side, end_side.filter(|&s| Some(s) != side))
}

fn step_focus(lc: &mut LineComments, sid: &str, event: focus::Event, tx: &mut Tx) {
    let session = lc.sessions.entry(sid.to_owned()).or_default();
    for focus::Effect::WakeAt(due) in focus::step(&mut lc.focus_seq, &mut session.focus, event) {
        tx.wake_at(due);
    }
}

#[allow(clippy::too_many_arguments)]
fn store_and_attach_comment(
    host: &mut dyn LineCommentsHost, sid: &str, id: String, file: String, selection: Range,
    comment: String, preview: Option<String>, origin: Option<CommentOrigin>, tx: &mut Tx,
) -> u64 {
    let (time, now) = (host.now_ms(), tx.clock());
    {
        let lc = host.line_comments_mut();
        lc.sessions.entry(sid.to_owned()).or_default().list.push(LineComment {
            id: id.clone(), file: file.clone(), selection, comment: comment.clone(), time,
        });
        lc.saved.touch(sid);
        step_focus(lc, sid, focus::Event::Set(Some(focus::Target { file: file.clone(), id: id.clone() }), now), tx);
    }
    let (lines, side, end_side) = ordered_selection(selection);
    host.quotes_mut().push(FileComment {
        path: file, lines: Some(lines), side, end_side, comment, preview, origin, id: Some(id),
    })
}

fn trim_comment_buf(buf: &mut String) {
    if buf.capacity() > 4096 && buf.len() < 512 {
        buf.shrink_to(512);
    }
}

fn update_card_comment(host: &mut dyn LineCommentsHost, id: &str, selection: Range, comment: &str, preview: Option<&str>) -> Option<u64> {
    let (_, side, end_side) = ordered_selection(selection);
    let mut key = None;
    for item in &mut host.quotes_mut().items {
        if let PromptComment::File(f) = &mut item.comment
            && f.id.as_deref() == Some(id)
        {
            f.side = side;
            f.end_side = end_side;
            comment.clone_into(&mut f.comment);
            trim_comment_buf(&mut f.comment);
            if let Some(p) = preview {
                if let Some(buf) = &mut f.preview {
                    p.clone_into(buf);
                    trim_comment_buf(buf);
                } else {
                    f.preview = Some(p.to_owned());
                }
            }
            key = Some(item.key);
        }
    }
    key
}

/// `comment.add` and `composer.attach`: the comment shows under its lines and waits in the
/// composer as a card, and the view that wrote it reveals it (`focus.set`). When `send` is true
/// (`Mod+Enter`, `UP-137`), sends it straight to the session and drops it once sent.
pub(super) fn add_line_comment(host: &mut dyn LineCommentsHost, spot: &Spot, selection: Range, comment: String, send: bool, tx: &mut Tx) {
    let preview = host.line_preview(spot, selection);
    let time = host.now_ms();
    let id = {
        let lc = host.line_comments_mut();
        lc.next += 1;
        // Unique across launches, for the store that will keep comments across them.
        format!("lc-{time}-{}", lc.next)
    };
    let key = store_and_attach_comment(
        host, &spot.session, id.clone(), spot.path.clone(), selection, comment, preview, Some(spot.surface.origin()), tx,
    );
    let from = spot.field_key();
    if send && host.send_comment(key, Some(&from), tx).is_some() {
        remove_line_comment(host, &spot.session, &id);
    }
}

/// `comment.update` and `composer.update`; when `send` is true (`Mod+Enter`), sends the updated
/// comment straight to the session and drops it once sent.
pub(super) fn update_line_comment(host: &mut dyn LineCommentsHost, spot: &Spot, id: &str, selection: Range, comment: String, send: bool, tx: &mut Tx) {
    let preview = host.line_preview(spot, selection);
    {
        let lc = host.line_comments_mut();
        if let Some(c) = lc.sessions.get_mut(&spot.session).and_then(|s| s.list.iter_mut().find(|c| c.id == id)) {
            c.comment.clone_from(&comment);
            trim_comment_buf(&mut c.comment);
            lc.saved.touch(&spot.session);
        }
    }
    let key = update_card_comment(host, id, selection, &comment, preview.as_deref());
    let from = spot.field_key();
    if send && let Some(key) = key && host.send_comment(key, Some(&from), tx).is_some() {
        remove_line_comment(host, &spot.session, id);
    }
}

/// Adds a draft line comment with caller-chosen `id` into the unified session store and composer
/// cards, persisting it and revealing it via the focus machine.
#[allow(clippy::too_many_arguments)]
pub fn add_comment_with_id(
    host: &mut dyn LineCommentsHost, sid: &str, id: String, file: String,
    selection: Range, comment: String, origin: Option<CommentOrigin>, tx: &mut Tx,
) {
    let surface = if origin == Some(CommentOrigin::Review) { Surface::Review } else { Surface::Files };
    let preview = host.line_preview(
        &Spot { server: host.comment_server(), session: sid.to_owned(), surface, path: file.clone() },
        selection,
    );
    store_and_attach_comment(host, sid, id, file, selection, comment, preview, origin.or(Some(CommentOrigin::File)), tx);
}

/// Updates draft line comment `id` on session `sid` in both the unified comment store and its
/// matching composer card. Returns `true` when found.
pub fn update_comment_by_id(host: &mut dyn LineCommentsHost, sid: &str, id: &str, comment: String) -> bool {
    let selection = {
        let lc = host.line_comments_mut();
        let Some(c) = lc.sessions.get_mut(sid).and_then(|s| s.list.iter_mut().find(|c| c.id == id)) else {
            return false;
        };
        c.comment.clone_from(&comment);
        trim_comment_buf(&mut c.comment);
        lc.saved.touch(sid);
        c.selection
    };
    update_card_comment(host, id, selection, &comment, None);
    true
}

/// Returns the active or pending-focus draft comment id for session `sid`.
pub fn focused_comment_id<'a>(lc: &'a LineComments, sid: &str) -> Option<&'a str> {
    let s = lc.sessions.get(sid)?;
    s.focus.active().or_else(|| s.focus.target()).map(|t| t.id.as_str())
}

/// Focuses and reveals draft comment `id` on session `sid`, or clears focus when `None`.
pub fn set_focused_comment(host: &mut dyn LineCommentsHost, sid: &str, id: Option<&str>, tx: &mut Tx) {
    let Some(id) = id else {
        let lc = host.line_comments_mut();
        lc.active_card = None;
        if let Some(session) = lc.sessions.get_mut(sid) {
            drop(focus::step(&mut lc.focus_seq, &mut session.focus, focus::Event::Reset));
        }
        return;
    };
    let Some(file) = host
        .line_comments()
        .sessions
        .get(sid)
        .and_then(|s| s.list.iter().find(|c| c.id == id))
        .map(|c| c.file.clone())
    else {
        return;
    };
    let (card_key, origin) = host
        .quotes()
        .items
        .iter()
        .find(|q| q.comment.file().is_some_and(|f| f.id.as_deref() == Some(id)))
        .map(|q| (Some(q.key), q.comment.file().and_then(|f| f.origin)))
        .unwrap_or((None, None));
    host.open_comment_source(sid, &file, origin, tx);
    let now = tx.clock();
    let lc = host.line_comments_mut();
    lc.active_card = card_key;
    step_focus(lc, sid, focus::Event::Opened(focus::Target { file, id: id.to_owned() }, now), tx);
}

/// `comment.remove` and `composer.detach`.
pub fn remove_line_comment(host: &mut dyn LineCommentsHost, sid: &str, id: &str) {
    let removed_card = host
        .quotes()
        .items
        .iter()
        .find(|q| q.comment.file().is_some_and(|f| f.id.as_deref() == Some(id)))
        .map(|q| q.key);
    {
        let lc = host.line_comments_mut();
        if removed_card.is_some() && lc.active_card == removed_card {
            lc.active_card = None;
        }
        if let Some(session) = lc.sessions.get_mut(sid)
            && let Some(gone) = session.list.iter().position(|c| c.id == id).map(|i| session.list.remove(i))
        {
            drop(focus::step(&mut lc.focus_seq, &mut session.focus, focus::Event::Removed(focus::Target { file: gone.file, id: gone.id })));
            lc.saved.touch(sid);
        }
    }
    host.quotes_mut().items.retain(|q| q.comment.file().is_none_or(|f| f.id.as_deref() != Some(id)));
}

/// A sent prompt took the session's comments with it (`input.comments.clear()`).
pub fn clear_line_comments(host: &mut dyn LineCommentsHost, sid: &str) {
    let lc = host.line_comments_mut();
    if let Some(session) = lc.sessions.get_mut(sid) {
        session.list.clear();
        drop(focus::step(&mut lc.focus_seq, &mut session.focus, focus::Event::Reset));
        lc.saved.touch(sid);
    }
}

/// A composer card's click (`toggleContext`, `openComment`): it lights or goes dark, and the
/// view the comment was written in opens its file and reveals it.
pub fn open_line_comment_card(host: &mut dyn LineCommentsHost, key: u64, tx: &mut Tx) {
    tx.instant();
    {
        let lc = host.line_comments_mut();
        lc.active_card = if lc.active_card == Some(key) { None } else { Some(key) };
    }
    let Some(f) = host.quotes().items.iter().find(|q| q.key == key).and_then(|q| q.comment.file()).cloned() else { return };
    let (Some(id), Some(sid)) = (f.id.clone(), host.active_session_id().map(str::to_owned)) else { return };
    host.open_comment_source(&sid, &f.path, f.origin, tx);
    let now = tx.clock();
    step_focus(host.line_comments_mut(), &sid, focus::Event::Opened(focus::Target { file: f.path, id }, now), tx);
}

/// The composer card's remove (`onContextRemove`): the comment goes too.
pub fn remove_line_comment_card(host: &mut dyn LineCommentsHost, key: u64) {
    let Some(id) = host
        .quotes()
        .items
        .iter()
        .find(|q| q.key == key)
        .and_then(|q| q.comment.file())
        .and_then(|f| f.id.clone())
    else {
        host.quotes_mut().remove(key);
        return;
    };
    let Some(sid) = host.active_session_id().map(str::to_owned) else {
        host.quotes_mut().remove(key);
        if host.line_comments().active_card == Some(key) {
            host.line_comments_mut().active_card = None;
        }
        return;
    };
    remove_line_comment(host, &sid, &id);
    if host.line_comments().active_card == Some(key) {
        host.line_comments_mut().active_card = None;
    }
}
