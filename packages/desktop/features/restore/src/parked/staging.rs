//! Server-qualified thread-local staging for background uploads and async inline attachments
//! that finish while their draft is not in the active composer.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use opencode_kit::servers::ServerKey;

use super::{Parked, ParkedFile};
use crate::RestoreHost;

const MAX_PARKED_UPLOAD_SLOTS: usize = 64;
const INDEX_THRESHOLD: usize = 16;

thread_local! {
    /// Server-qualified remote uploads parked off the active composer, keyed by
    /// `(window_id, ServerKey, draft_key)` so remote paths from Server A can never restore onto
    /// Server B under the same draft key and never pollute persisted `Restore::parked` keys.
    static PARKED_UPLOADS: RefCell<HashMap<(String, ServerKey, String), Vec<PathAttachment>>> =
        RefCell::new(HashMap::new());
    /// Server-qualified async inline attachments parked off the active composer while another
    /// draft is shown, keyed identically by `(window_id, ServerKey, draft_key)`.
    static PARKED_INLINE_FILES: RefCell<HashMap<(String, ServerKey, String), Vec<Attachment>>> =
        RefCell::new(HashMap::new());
}

pub(super) fn push_parked_upload(window_id: &str, server: &ServerKey, draft: &str, r: PathAttachment) {
    PARKED_UPLOADS.with(|map| {
        let mut map = map.borrow_mut();
        if map.len() >= MAX_PARKED_UPLOAD_SLOTS {
            map.retain(|_, paths| !paths.is_empty());
        }
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        let paths = map.entry(key).or_default();
        if !paths.iter().any(|x| x.path == r.path) {
            paths.push(r);
        }
    });
}

pub(super) fn take_parked_uploads(window_id: &str, server: &ServerKey, draft: &str) -> Vec<PathAttachment> {
    PARKED_UPLOADS.with(|map| {
        let mut map = map.borrow_mut();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.remove(&key).unwrap_or_default()
    })
}

pub(super) fn clone_parked_uploads(window_id: &str, server: &ServerKey, draft: &str) -> Vec<PathAttachment> {
    PARKED_UPLOADS.with(|map| {
        let map = map.borrow();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.get(&key).cloned().unwrap_or_default()
    })
}

fn has_parked_uploads(window_id: &str, server: &ServerKey, draft: &str) -> bool {
    PARKED_UPLOADS.with(|map| {
        let map = map.borrow();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.get(&key).is_some_and(|v| !v.is_empty())
    })
}

pub(super) fn push_parked_inline(window_id: &str, server: &ServerKey, draft: &str, file: Attachment) {
    PARKED_INLINE_FILES.with(|map| {
        let mut map = map.borrow_mut();
        if map.len() >= MAX_PARKED_UPLOAD_SLOTS {
            map.retain(|_, files| !files.is_empty());
        }
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        let files = map.entry(key).or_default();
        if !files.iter().any(|x| x.bytes == file.bytes && x.media == file.media) {
            files.push(file);
        }
    });
}

pub(super) fn take_parked_inlines(window_id: &str, server: &ServerKey, draft: &str) -> Vec<Attachment> {
    PARKED_INLINE_FILES.with(|map| {
        let mut map = map.borrow_mut();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.remove(&key).unwrap_or_default()
    })
}

pub(super) fn clone_parked_inlines(window_id: &str, server: &ServerKey, draft: &str) -> Vec<Attachment> {
    PARKED_INLINE_FILES.with(|map| {
        let map = map.borrow();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.get(&key).cloned().unwrap_or_default()
    })
}

fn has_parked_inlines(window_id: &str, server: &ServerKey, draft: &str) -> bool {
    PARKED_INLINE_FILES.with(|map| {
        let map = map.borrow();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.get(&key).is_some_and(|v| !v.is_empty())
    })
}

pub(crate) fn has_any_staged() -> bool {
    PARKED_UPLOADS.with(|m| !m.borrow().is_empty())
        || PARKED_INLINE_FILES.with(|m| !m.borrow().is_empty())
}

pub(crate) fn has_staged_attachments(window_id: &str, server: &ServerKey, draft: &str) -> bool {
    has_parked_uploads(window_id, server, draft) || has_parked_inlines(window_id, server, draft)
}

pub(super) fn server_for_staged(window_id: &str, draft: &str) -> Option<ServerKey> {
    PARKED_UPLOADS
        .with(|m| {
            m.borrow()
                .iter()
                .find_map(|((w, s, k), v)| (w == window_id && k == draft && !v.is_empty()).then(|| s.clone()))
        })
        .or_else(|| {
            PARKED_INLINE_FILES.with(|m| {
                m.borrow()
                    .iter()
                    .find_map(|((w, s, k), v)| (w == window_id && k == draft && !v.is_empty()).then(|| s.clone()))
            })
        })
}

pub(super) fn has_staged_any_server(window_id: &str, draft: &str) -> bool {
    PARKED_UPLOADS.with(|m| m.borrow().iter().any(|((w, _, k), v)| w == window_id && k == draft && !v.is_empty()))
        || PARKED_INLINE_FILES
            .with(|m| m.borrow().iter().any(|((w, _, k), v)| w == window_id && k == draft && !v.is_empty()))
}

pub(crate) fn parked_attachment_keys(window_id: &str) -> Vec<(ServerKey, String)> {
    let mut keys = Vec::new();
    PARKED_UPLOADS.with(|m| {
        for ((w, s, k), v) in m.borrow().iter() {
            if w == window_id && !v.is_empty() { keys.push((s.clone(), k.clone())); }
        }
    });
    PARKED_INLINE_FILES.with(|m| {
        let map = m.borrow();
        if map.is_empty() { return; }
        let upload_count = keys.len();
        if upload_count > INDEX_THRESHOLD {
            let mut extra = Vec::new();
            {
                let seen: HashSet<(&ServerKey, &str)> = keys.iter().map(|(s, k)| (s, k.as_str())).collect();
                for ((w, s, k), v) in map.iter() {
                    if w == window_id && !v.is_empty() && !seen.contains(&(s, k.as_str())) {
                        extra.push((s.clone(), k.clone()));
                    }
                }
            }
            keys.extend(extra);
        } else {
            for ((w, s, k), v) in map.iter() {
                if w == window_id
                    && !v.is_empty()
                    && !keys[..upload_count].iter().any(|(ps, pk)| ps == s && pk == k)
                {
                    keys.push((s.clone(), k.clone()));
                }
            }
        }
    });
    keys
}

pub(crate) fn all_parked_inlines(window_id: &str) -> Vec<Attachment> {
    PARKED_INLINE_FILES.with(|m| {
        m.borrow().iter().filter(|((w, _, _), _)| w == window_id).flat_map(|(_, f)| f.iter().cloned()).collect()
    })
}

fn merge_parked_attachments(mut p: Parked, uploads: Vec<PathAttachment>, inlines: Vec<Attachment>) -> Parked {
    let mut seen_paths: Option<HashSet<String>> = None;
    for r in uploads {
        if seen_paths.is_none() && p.paths.len() > INDEX_THRESHOLD {
            seen_paths = Some(p.paths.iter().map(|x| x.path.clone()).collect());
        }
        let is_new = match &mut seen_paths {
            Some(set) => set.insert(r.path.clone()),
            None => !p.paths.iter().any(|x| x.path == r.path),
        };
        if is_new { p.paths.push(r); }
    }
    for f in inlines {
        if !p.files.iter().any(|x| x.as_loaded().is_some_and(|a| a.bytes == f.bytes && a.media == f.media)) {
            p.files.push(ParkedFile::loaded(f));
        }
    }
    p
}

/// Returns a merged [`Parked`] view for inactive draft `key` on `server` when background uploads
/// or async inline files landed for `(window_id, server, key)`, or `None` on the fast path.
pub(crate) fn merged_inactive_parked(host: &dyn RestoreHost, server: &ServerKey, key: &str) -> Option<Parked> {
    let w = host.window_id();
    let (uploads, inlines) = (clone_parked_uploads(w, server, key), clone_parked_inlines(w, server, key));
    if uploads.is_empty() && inlines.is_empty() { return None; }
    let base = host.restore().parked.get(key).cloned().unwrap_or_default();
    Some(merge_parked_attachments(base, uploads, inlines))
}

/// Builds a server-isolated [`Parked`] containing only completed background attachments for
/// `(window_id, server, key)` (without reading `Restore::parked` belonging to another server).
pub(crate) fn parked_attachments_only(window_id: &str, server: &ServerKey, key: &str) -> Option<Parked> {
    let (uploads, inlines) = (clone_parked_uploads(window_id, server, key), clone_parked_inlines(window_id, server, key));
    if uploads.is_empty() && inlines.is_empty() { return None; }
    Some(merge_parked_attachments(Parked::default(), uploads, inlines))
}

/// Outcome of migrating composer state from a promoted draft tab to its newly created session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftPromotion {
    /// `from` owned the live composer and `to` had no stored draft state; `shown` was rebound to `to`.
    KeptShown,
    /// `from` was parked and `to` had no stored draft state; stored state moved from `from` to `to`.
    MovedParked,
    /// `to` already held non-empty stored draft state; `to` was preserved and `from` was dropped.
    TargetOccupied,
}

/// Transfers live or parked composer state (text, chips, undo editor, blobs, and staged
/// attachments) from promoted draft `from` to session `to` on `server` without overwriting any
/// existing non-empty state under `to`, and clears obsolete `from` entries so nothing leaks.
pub fn promote_draft_state(host: &mut dyn RestoreHost, from: &str, to: &str, server: &ServerKey) -> DraftPromotion {
    if from == to {
        return DraftPromotion::KeptShown;
    }
    let window_id = host.window_id().to_owned();
    let (was_shown, shown_none, target_occupied) = {
        let r = host.restore();
        let occupied = r.drafts.get(to).is_some_and(|d| !d.is_empty())
            || r.parked.get(to).is_some_and(|p| !p.is_empty())
            || r.edits.get(to).is_some_and(|e| !e.text.is_empty() || e.history_len() != (0, 0));
        (r.shown.as_deref() == Some(from), r.shown.is_none(), occupied)
    };
    let live_non_empty = shown_none
        && crate::draft_key(&host.route()).as_deref() == Some(from)
        && (!host.composer().text.is_empty()
            || !host.attach_files().is_empty()
            || !host.attach_paths().is_empty()
            || !host.attach_context().is_empty()
            || host.quote_any());
    let uploads = take_parked_uploads(&window_id, server, from);
    let inlines = take_parked_inlines(&window_id, server, from);
    if target_occupied {
        if was_shown {
            super::drop_shown_draft(host);
        }
        host.restore_mut().clear_draft_memory(from);
        return DraftPromotion::TargetOccupied;
    }
    if was_shown || live_non_empty {
        let r = host.restore_mut();
        r.drafts.remove(from);
        r.parked.remove(from);
        r.edits.remove(from);
        r.draft_owners.remove(from);
        r.blobs.promote_draft(from, to);
        r.record_promoted_draft(server, from, to);
        r.shown = Some(to.to_owned());
        r.shown_server = Some(server.clone());
        if r.shown_unhydrated.as_deref() == Some(from) {
            r.shown_unhydrated = None;
        }
        r.reset_draft_debounce();
        r.note_parked_drafts_changed();
        for f in inlines {
            let _ = host.add_attach_file(f);
        }
        for p in uploads {
            host.add_attach_path(p);
        }
        return DraftPromotion::KeptShown;
    }
    let migrated_edit = {
        let r = host.restore_mut();
        let src_text = r.drafts.remove(from);
        let src_parked = r.parked.remove(from);
        let src_edit = r.edits.remove(from);
        r.draft_owners.remove(from);
        r.blobs.promote_draft(from, to);
        r.record_promoted_draft(server, from, to);
        if r.shown_unhydrated.as_deref() == Some(from) {
            r.shown_unhydrated = None;
        }
        let has_text = src_text.as_ref().is_some_and(|d| !d.is_empty());
        let keep_parked = src_parked
            .as_ref()
            .is_some_and(|p| !p.is_empty() || (has_text && (!p.pills.is_empty() || p.caret.is_some())));
        if let Some(t) = src_text.filter(|d| !d.is_empty()) {
            r.drafts.insert(to.to_owned(), t);
        }
        if keep_parked && let Some(p) = src_parked {
            r.parked.insert(to.to_owned(), p);
        }
        if has_text || keep_parked {
            r.set_draft_owner(to.to_owned(), server.clone());
        }
        r.note_parked_drafts_changed();
        // Match `snapshot_edit`: retain empty editors that still carry undo/redo history.
        src_edit.filter(|e| !e.text.is_empty() || e.history_len() != (0, 0))
    };
    if let Some(e) = migrated_edit && !host.restore().edits.contains_key(to) {
        super::keep_edit(host, to.to_owned(), Some(e));
    }
    for f in inlines {
        push_parked_inline(&window_id, server, to, f);
    }
    for p in uploads {
        push_parked_upload(&window_id, server, to, p);
    }
    DraftPromotion::MovedParked
}

/// Resolves a draft key through the window's bounded promoted-draft redirect table on `server`,
/// returning `Some(session_id)` when `key` was promoted so late uploads and inline reads land on
/// the session instead of the obsolete `draft_` key.
pub fn resolve_promoted_draft(host: &dyn RestoreHost, server: &ServerKey, key: &str) -> Option<String> {
    let r = host.restore();
    let mut cur = key;
    let mut found = false;
    for _ in 0..4 {
        let Some((_, _, to)) = r
            .promoted_drafts
            .iter()
            .rev()
            .find(|(srv, from, _)| from == cur && host.same_peer_key(srv, server))
        else {
            break;
        };
        cur = to.as_str();
        found = true;
    }
    found.then(|| cur.to_owned())
}

/// Drops promoted-draft redirects pointing at any deleted session in `ids` on `server` (and any
/// parked staged attachments queued under those sessions or their source draft keys).
pub fn prune_promoted_sessions(host: &mut dyn RestoreHost, server: &ServerKey, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let matched: Vec<(usize, String)> = host
        .restore()
        .promoted_drafts
        .iter()
        .enumerate()
        .filter(|(_, (srv, _, to))| host.same_peer_key(srv, server) && ids.iter().any(|id| id == to))
        .map(|(i, (_, from, _))| (i, from.clone()))
        .collect();
    if !matched.is_empty() {
        let promoted = &mut host.restore_mut().promoted_drafts;
        for (i, _) in matched.iter().rev() {
            promoted.remove(*i);
        }
    }
    let any_staged = PARKED_UPLOADS.with(|m| !m.borrow().is_empty())
        || PARKED_INLINE_FILES.with(|m| !m.borrow().is_empty());
    if !any_staged {
        return;
    }
    let window_id = host.window_id().to_owned();
    let matches = |w: &str, srv: &ServerKey, k: &str| {
        w == window_id
            && host.same_peer_key(srv, server)
            && (ids.iter().any(|id| id == k) || matched.iter().any(|(_, from)| from == k))
    };
    let mut removed = false;
    PARKED_UPLOADS.with(|m| {
        let mut map = m.borrow_mut();
        let before = map.len();
        map.retain(|(w, srv, k), _| !matches(w, srv, k));
        removed |= map.len() != before;
    });
    PARKED_INLINE_FILES.with(|m| {
        let mut map = m.borrow_mut();
        let before = map.len();
        map.retain(|(w, srv, k), _| !matches(w, srv, k));
        removed |= map.len() != before;
    });
    if removed {
        host.restore().note_parked_drafts_changed();
    }
}

/// Replace the attachments of a secondary editor `key` on `server` in `host`.
/// `parked` already includes completed transfers from `draft_parked`. Consume
/// the staging entries so a removed or submitted file cannot reappear.
pub fn replace_secondary(host: &mut dyn RestoreHost, server: ServerKey, key: String, parked: Parked) {
    let _ = take_parked_uploads(host.window_id(), &server, &key);
    let _ = take_parked_inlines(host.window_id(), &server, &key);
    // The replacement already includes any saved file stubs the editor retained.
    host.restore_mut().cancel_draft_blobs(&key);
    super::park_draft_for(host, key, String::new(), parked, Some(server));
    host.restore().note_parked_drafts_changed();
}
