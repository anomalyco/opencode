//! Draft merge helpers for [`super::drafts`] and [`super::QueueHost::merge_parked_draft`].

use opencode_kit::servers::ServerKey;

use super::drafts::{
    ParkedDraft, draft_has_content, merge_full_draft_into_restore, owns_session_draft_for,
    take_parked_draft,
};
use super::{QUEUE_OPS, machine};
use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

pub(super) fn merge_drafts(into: &mut machine::Draft, incoming: machine::Draft) {
    if !incoming.entry.text.trim().is_empty() {
        let empty = into.entry.text.trim_end().is_empty();
        machine::merge_entry(&mut into.entry, incoming.entry);
        let text = &into.entry.text;
        into.caret = if empty { text.floor_char_boundary(incoming.caret.min(text.len())) } else { text.len() };
    }
    into.files.extend(incoming.files);
    into.paths.extend(incoming.paths);
    into.context.extend(incoming.context);
    for q in incoming.quotes {
        if !into.quotes.contains(&q) {
            into.quotes.push(q);
        }
    }
    into.shell |= incoming.shell;
}

pub(super) fn merge_parked_drafts(into: &mut ParkedDraft, incoming: ParkedDraft) {
    let base = into.draft.files.len().saturating_add(into.dehydrated.len());
    merge_drafts(&mut into.draft, incoming.draft);
    if !incoming.dehydrated.is_empty() {
        into.dehydrated.extend(incoming.dehydrated.into_iter().map(|(s, f)| (s.saturating_add(base), f)));
        into.dehydrated.sort_by_key(|(s, _)| *s);
    }
}

pub(super) fn merge_parked_draft(app: &mut App, session: &str, draft: machine::Draft) {
    let server = app.checkout.active_untracked().clone();
    merge_parked_draft_for(app, server, session, draft);
}

pub(super) fn merge_parked_draft_for(app: &mut App, server: ServerKey, session: &str, draft: machine::Draft) {
    if !owns_session_draft_for(app, &server, session) {
        if draft_has_content(&draft) {
            let owns_restore = !session.starts_with("draft_")
                && app.kernel.slots.try_untracked(&crate::restore::RESTORE)
                    .is_some_and(|r| r.draft_owner(session).is_some_and(|o| same_peer_key(o, &server)));
            if owns_restore && let Some(key) = crate::restore::draft_key(&Route::session(server.clone(), session)) {
                merge_full_draft_into_restore(app, &server, key, ParkedDraft::from_draft(draft.clone()));
            }
            app.kernel.slots.get_mut(&QUEUE_OPS).park_draft(server, session, ParkedDraft::from_draft(draft));
        }
        return;
    }
    if let Some(key) = crate::restore::draft_key(&Route::session(server.clone(), session)) {
        let parked = match take_parked_draft(app, &server, session) {
            Some(mut prior) => {
                merge_drafts(&mut prior.draft, draft);
                prior
            }
            None => ParkedDraft::from_draft(draft),
        };
        merge_full_draft_into_restore(app, &server, key, parked);
    }
}
