//! Server-qualified thread-local staging for background uploads and async inline attachments
//! that finish while their draft is not in the active composer.

use std::cell::RefCell;
use std::collections::HashMap;

use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use opencode_kit::servers::ServerKey;

use super::{Parked, ParkedFile};
use crate::RestoreHost;

const MAX_PARKED_UPLOAD_SLOTS: usize = 64;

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
        for ((w, s, k), v) in m.borrow().iter() {
            if w == window_id && !v.is_empty() && !keys.iter().any(|(ps, pk)| ps == s && pk == k) {
                keys.push((s.clone(), k.clone()));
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
    for r in uploads {
        if !p.paths.iter().any(|x| x.path == r.path) { p.paths.push(r); }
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
