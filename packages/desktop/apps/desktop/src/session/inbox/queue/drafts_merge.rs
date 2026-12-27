//! Draft merge helpers for [`super::drafts`] and [`super::QueueHost::merge_parked_draft`].

use std::ops::Range;

use opencode_kit::client::PathAttachment;
use opencode_kit::model::{Attachment, PromptComment};
use opencode_kit::servers::ServerKey;

use super::drafts::{
    ParkedDraft, draft_has_content, merge_full_draft_into_restore, owns_session_draft_for,
    take_parked_draft,
};
use super::{QUEUE_OPS, machine};
use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

fn merge_input_draft(
    entry: opencode_ui::prompt_history::Entry,
    files: Vec<Attachment>,
    paths: Vec<PathAttachment>,
    quotes: Vec<PromptComment>,
) -> machine::Draft {
    let caret = entry.text.len();
    machine::Draft { caret, entry, files, paths, quotes, ..Default::default() }
}

pub(super) fn append_shifted_pills(
    target: &mut Vec<(Range<usize>, String)>,
    incoming: Vec<(Range<usize>, String)>,
    prefix_len: Option<usize>,
    merged: &str,
) {
    let shift = match prefix_len {
        Some(len) => {
            target.retain(|(r, _)| r.end <= len);
            len.saturating_add(2)
        }
        None => {
            target.clear();
            0
        }
    };
    for (r, id) in incoming {
        let start = r.start.saturating_add(shift);
        let end = r.end.saturating_add(shift);
        if merged.get(start..end).is_some() {
            target.push((start..end, id));
        }
    }
}

pub(super) fn merge_drafts(into: &mut machine::Draft, incoming: machine::Draft) {
    let into_blank = into.entry.text.trim_end().is_empty();
    let incoming_blank = incoming.entry.text.trim().is_empty();
    if into_blank {
        if !incoming_blank {
            let caret = incoming
                .entry
                .text
                .floor_char_boundary(incoming.caret.min(incoming.entry.text.len()));
            into.entry = incoming.entry;
            into.caret = caret;
        }
    } else if !incoming_blank {
        let prefix_len = into.entry.text.trim_end().len();
        let merged = machine::merged_text(&into.entry.text, &incoming.entry.text);
        append_shifted_pills(&mut into.entry.pills, incoming.entry.pills, Some(prefix_len), &merged);
        into.caret = merged.len();
        into.entry.text = merged;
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

pub(super) fn merge_parked_draft(app: &mut App, session: &str, entry: opencode_ui::prompt_history::Entry, files: Vec<Attachment>, paths: Vec<PathAttachment>, quotes: Vec<PromptComment>) {
    let server = app.checkout.active_untracked().clone();
    merge_parked_draft_for(app, server, session, entry, files, paths, quotes);
}
pub(super) fn merge_parked_draft_for(app: &mut App, server: ServerKey, session: &str, entry: opencode_ui::prompt_history::Entry, files: Vec<Attachment>, paths: Vec<PathAttachment>, quotes: Vec<PromptComment>) {
    if !owns_session_draft_for(app, &server, session) {
        let draft = merge_input_draft(entry, files, paths, quotes);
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
    let prior = take_parked_draft(app, &server, session);
    if let Some(key) = crate::restore::draft_key(&Route::session(server.clone(), session)) {
        if let Some(mut prior) = prior {
            merge_drafts(&mut prior.draft, merge_input_draft(entry, files, paths, quotes));
            merge_full_draft_into_restore(app, &server, key, prior);
            return;
        }
        if !entry.pills.is_empty() {
            merge_full_draft_into_restore(app, &server, key, ParkedDraft::from_draft(merge_input_draft(entry, files, paths, quotes)));
            return;
        }
        let text = entry.text;
        let r = app.kernel.slots.get_mut(&crate::restore::RESTORE);
        let current = r.draft_text_owned(&key).unwrap_or_default();
        let merged = machine::merged_text(&current, &text);
        let has_content = !merged.trim().is_empty() || !files.is_empty() || !paths.is_empty() || !quotes.is_empty();
        r.set_draft_text(key.clone(), merged);
        if has_content && !key.starts_with("draft_") && r.draft_owner(&key).is_none() {
            r.set_draft_owner(key.clone(), server);
        }
        if !files.is_empty() || !paths.is_empty() || !quotes.is_empty() {
            let parked = r.parked.entry(key).or_default();
            parked.files.extend(files.into_iter().map(crate::restore::ParkedFile::loaded));
            parked.paths.extend(paths);
            for q in quotes {
                if !parked.quotes.contains(&q) {
                    parked.quotes.push(q);
                }
            }
        }
    }
}
