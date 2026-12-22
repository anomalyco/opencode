//! Server-scoped draft ownership and queue-edit stash helpers for [`super::QueueHost`].

#[cfg(feature = "perf-monitor")]
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::ops::Range;
#[cfg(feature = "perf-monitor")]
use std::sync::Arc;

use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

use super::{QUEUE_OPS, QueueHost, leave_edit, leave_edits, machine, park_edit, resume_edit};
use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

/// Whether `session`'s window-wide composer or parked draft slot belongs to the currently
/// checked-out server, so same-ID sessions on another server cannot read or overwrite it.
pub(crate) fn owns_session_draft(app: &App, session: &str) -> bool { owns_session_draft_for(app, app.checkout.active_untracked(), session) }
pub(super) fn owns_session_draft_for(app: &App, active: &ServerKey, session: &str) -> bool {
    if session.starts_with("draft_") {
        return true;
    }
    let Some(r) = app.kernel.slots.try_untracked(&crate::restore::RESTORE) else {
        return false;
    };
    let route = rune::Tracked::untracked(&app.route);
    let holds = match r.shown.as_deref() {
        Some(shown) => shown == session,
        None => matches!(route, Route::Session { id, .. } | Route::Draft(id) if id == session),
    };
    if holds {
        let shown_server = if r.shown.is_some() { r.shown_server() } else { None };
        return match shown_server {
            Some(sv) => same_peer_key(sv, active),
            None => matches!(
                route,
                Route::Session { server, id } if id == session && same_peer_key(server, active)
            ),
        };
    }
    match r.draft_owner(session) {
        Some(owner) => same_peer_key(owner, active),
        None => {
            !r.drafts.contains_key(session)
                && !r.parked.get(session).is_some_and(|p| !p.is_empty())
                && !r.has_any_draft_blobs(session)
                && !rune::Tracked::untracked(&app.tabs)
                    .iter()
                    .any(|t| !t.is_draft() && t.id == session && !same_peer_key(&t.server, active))
                && !matches!(
                    route,
                    Route::Session { server, id } if id == session && !same_peer_key(server, active)
                )
        }
    }
}

/// Server owning the draft currently held in the composer for `session`, if any.
fn shown_draft_server(app: &App, session: &str) -> Option<ServerKey> {
    let r = app.kernel.slots.try_untracked(&crate::restore::RESTORE)?;
    let route = rune::Tracked::untracked(&app.route);
    match r.shown.as_deref() {
        Some(shown) if shown == session => r.shown_server().cloned().or_else(|| match route {
            Route::Session { server, id } if id == session => Some(server.clone()),
            _ => None,
        }),
        None => match route {
            Route::Session { server, id } if id == session => Some(server.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Resolves the unique server whose queue edit for `session` should be left when no explicit
/// `ServerKey` was supplied by the caller.
fn queue_edit_server(app: &App, session: &str) -> Option<ServerKey> {
    if let Some(sv) = shown_draft_server(app, session) {
        return Some(sv);
    }
    let r = app.kernel.slots.try_untracked(&crate::restore::RESTORE)?;
    if let Some(owner) = r.draft_owner(session) {
        return Some(owner.clone());
    }
    let tabs = rune::Tracked::untracked(&app.tabs);
    let mut found: Option<&ServerKey> = None;
    for t in tabs.iter().filter(|t| !t.is_draft() && t.id == session) {
        match found {
            None => found = Some(&t.server),
            Some(prev) if same_peer_key(prev, &t.server) => {}
            Some(_) => return None,
        }
    }
    if let Some(sv) = found {
        return Some(sv.clone());
    }
    if let Route::Session { server, id } = rune::Tracked::untracked(&app.route)
        && id == session
    {
        return Some(server.clone());
    }
    app.kernel
        .slots
        .try_untracked(&QUEUE_OPS)
        .and_then(|ops| ops.unique_server_editing(session))
}

pub(super) fn composer_holds_session(app: &App, session: &str) -> bool {
    crate::restore::composer_holds(app, session) && owns_session_draft(app, session)
}

fn draft_has_content(draft: &machine::Draft) -> bool {
    !draft.entry.text.trim().is_empty()
        || !draft.files.is_empty()
        || !draft.paths.is_empty()
        || !draft.context.is_empty()
        || !draft.quotes.is_empty()
        || draft.shell
}

fn draft_is_dirty(app: &App, draft: &machine::Draft) -> bool {
    !draft.entry.text.is_empty()
        || draft_has_content(draft)
        || rune::Tracked::untracked(&app.composer).history_len() != (0, 0)
}

fn merge_input_draft(
    text: String,
    files: Vec<Attachment>,
    paths: Vec<PathAttachment>,
) -> machine::Draft {
    let caret = text.len();
    machine::Draft {
        caret,
        entry: opencode_ui::prompt_history::Entry { text, pills: Vec::new() },
        files,
        paths,
        ..Default::default()
    }
}

fn append_shifted_pills(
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

fn merge_drafts(into: &mut machine::Draft, incoming: machine::Draft) {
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

/// Queue or displaced composer draft parked per server with any pending/unhydrated blob stubs.
#[derive(Default)]
pub(super) struct ParkedDraft {
    draft: machine::Draft,
    dehydrated: Vec<(usize, opencode_runtime::DehydratedFile)>,
}

impl ParkedDraft {
    fn from_draft(draft: machine::Draft) -> Self { Self { draft, dehydrated: Vec::new() } }
}

fn parked_has_content(p: &ParkedDraft) -> bool { draft_has_content(&p.draft) || !p.dehydrated.is_empty() }

fn merge_parked_drafts(into: &mut ParkedDraft, incoming: ParkedDraft) {
    let base = into.draft.files.len().saturating_add(into.dehydrated.len());
    merge_drafts(&mut into.draft, incoming.draft);
    if !incoming.dehydrated.is_empty() {
        into.dehydrated.extend(incoming.dehydrated.into_iter().map(|(s, f)| (s.saturating_add(base), f)));
        into.dehydrated.sort_by_key(|(s, _)| *s);
    }
}

impl super::ServerQueues {
    fn has_parked_draft(&self, server: &ServerKey, session: &str) -> bool {
        !self.parked_drafts.is_empty()
            && self.parked_drafts.iter().any(|(k, m)| same_peer_key(k, server) && m.contains_key(session))
    }

    pub(super) fn has_parked_server(&self, server: &ServerKey) -> bool {
        !self.parked_drafts.is_empty() && self.parked_drafts.keys().any(|k| same_peer_key(k, server))
    }

    fn park_draft(&mut self, server: ServerKey, session: &str, draft: ParkedDraft) {
        let key = super::peer_key(&self.parked_drafts, &server).unwrap_or(server);
        let entry = self.parked_drafts.entry(key).or_default();
        match entry.get_mut(session) {
            Some(existing) => merge_parked_drafts(existing, draft),
            None => { entry.insert(session.to_owned(), draft); }
        }
        self.parked_drafts_rev = self.parked_drafts_rev.wrapping_add(1);
    }

    fn take_parked_draft(&mut self, server: &ServerKey, session: &str) -> Option<ParkedDraft> {
        if self.parked_drafts.is_empty() { return None; }
        let keys: Vec<ServerKey> = self.parked_drafts.keys().filter(|k| same_peer_key(k, server)).cloned().collect();
        let mut out: Option<ParkedDraft> = None;
        for k in keys {
            let empty = self.parked_drafts.get_mut(&k).is_some_and(|map| {
                if let Some(draft) = map.remove(session) {
                    match &mut out { Some(e) => merge_parked_drafts(e, draft), None => out = Some(draft) }
                    if !map.is_empty() { shrink_map(map); }
                }
                map.is_empty()
            });
            if empty { self.parked_drafts.remove(&k); }
        }
        if out.is_some() { self.parked_drafts_rev = self.parked_drafts_rev.wrapping_add(1); shrink_map(&mut self.parked_drafts); }
        out
    }

    pub(super) fn forget_parked_session(&mut self, server: &ServerKey, session: &str) {
        let _ = self.alias_resume_skip.get_mut().take_if(|(k, sid)| same_peer_key(k, server) && sid.as_str() == session);
        if self.parked_drafts.is_empty() { return; }
        let mut removed = false;
        self.parked_drafts.retain(|k, map| {
            if same_peer_key(k, server) && map.remove(session).is_some() {
                removed = true;
                if !map.is_empty() { shrink_map(map); }
            }
            !map.is_empty()
        });
        if removed { self.parked_drafts_rev = self.parked_drafts_rev.wrapping_add(1); shrink_map(&mut self.parked_drafts); }
    }

    pub(super) fn forget_parked_server(&mut self, server: &ServerKey) {
        let _ = self.alias_resume_skip.get_mut().take_if(|(k, _)| same_peer_key(k, server));
        if self.parked_drafts.is_empty() { return; }
        let before = self.parked_drafts.len();
        self.parked_drafts.retain(|k, _| !same_peer_key(k, server));
        if self.parked_drafts.len() != before { self.parked_drafts_rev = self.parked_drafts_rev.wrapping_add(1); shrink_map(&mut self.parked_drafts); }
    }

    /// Approximate heap bytes retained by per-server queue edit stashes and parked cross-server
    /// drafts, deduplicating shared `ServerKey` and inline attachment buffers via `seen_bytes`.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = map_slot_bytes::<ServerKey, HashMap<String, machine::Queue>>(self.by_server.capacity())
            .saturating_add(map_slot_bytes::<ServerKey, FxHashMap<String, ParkedDraft>>(self.parked_drafts.capacity()));
        for (srv, queues) in &self.by_server {
            total = total.saturating_add(server_key_bytes(srv, seen_bytes))
                .saturating_add(map_slot_bytes::<String, machine::Queue>(queues.capacity()));
            for (sid, q) in queues {
                total = total.saturating_add(sid.capacity());
                if let Some(edit) = q.edit() {
                    total = total.saturating_add(edit.id.capacity())
                        .saturating_add(draft_estimated_bytes(&edit.loaded, seen_bytes))
                        .saturating_add(draft_estimated_bytes(&edit.draft, seen_bytes))
                        .saturating_add(draft_estimated_bytes(&edit.stash, seen_bytes));
                }
            }
        }
        for (srv, drafts) in &self.parked_drafts {
            total = total.saturating_add(server_key_bytes(srv, seen_bytes))
                .saturating_add(map_slot_bytes::<String, ParkedDraft>(drafts.capacity()));
            for (sid, parked) in drafts {
                total = total.saturating_add(sid.capacity())
                    .saturating_add(draft_estimated_bytes(&parked.draft, seen_bytes))
                    .saturating_add(parked.dehydrated.capacity().saturating_mul(size_of::<(usize, opencode_runtime::DehydratedFile)>()));
                for (_, stub) in &parked.dehydrated { total = total.saturating_add(stub.estimated_bytes()); }
            }
        }
        if let Ok(skip) = self.alias_resume_skip.try_borrow()
            && let Some((srv, sid)) = skip.as_ref()
        {
            total = total.saturating_add(server_key_bytes(srv, seen_bytes)).saturating_add(sid.capacity());
        }
        total
    }
}

#[cfg(feature = "perf-monitor")]
fn server_key_bytes(k: &ServerKey, seen_bytes: &mut HashSet<usize>) -> usize {
    if seen_bytes.insert(Arc::as_ptr(&k.0).cast::<()>().addr()) { k.0.len() } else { 0 }
}

#[cfg(feature = "perf-monitor")]
fn map_slot_bytes<K, V>(cap: usize) -> usize {
    cap.saturating_mul(size_of::<K>() + size_of::<V>() + 1)
}

#[cfg(feature = "perf-monitor")]
fn prompt_comment_bytes(comment: &opencode_kit::model::PromptComment) -> usize {
    use opencode_kit::model::PromptComment;
    let opt = |s: &Option<String>| s.as_ref().map_or(0, String::capacity);
    match comment {
        PromptComment::Quote(q) => q.text.capacity().saturating_add(opt(&q.comment)).saturating_add(
            q.source.as_ref().map_or(0, |s| opencode_kit::json::value_heap_bytes_capped(s, 65_536)),
        ),
        PromptComment::File(f) => f.path.capacity().saturating_add(f.comment.capacity())
            .saturating_add(opt(&f.preview)).saturating_add(opt(&f.id)),
        PromptComment::Note(n) => n.origin.capacity().saturating_add(n.label.capacity())
            .saturating_add(opt(&n.title)).saturating_add(opt(&n.subtitle)).saturating_add(opt(&n.icon))
            .saturating_add(n.subject.capacity()).saturating_add(n.comment.capacity())
            .saturating_add(opt(&n.href)).saturating_add(opt(&n.live_subject)).saturating_add(opt(&n.live_href)),
    }
}

#[cfg(feature = "perf-monitor")]
fn draft_estimated_bytes(draft: &machine::Draft, seen_bytes: &mut HashSet<usize>) -> usize {
    let mut total = draft.entry.text.capacity()
        .saturating_add(draft.entry.pills.capacity().saturating_mul(size_of::<(Range<usize>, String)>()))
        .saturating_add(draft.files.capacity().saturating_mul(size_of::<Attachment>()))
        .saturating_add(draft.paths.capacity().saturating_mul(size_of::<PathAttachment>()))
        .saturating_add(draft.context.capacity().saturating_mul(size_of::<opencode_runtime::ContextFile>()))
        .saturating_add(draft.quotes.capacity().saturating_mul(size_of::<opencode_kit::model::PromptComment>()));
    for (_, id) in &draft.entry.pills { total = total.saturating_add(id.capacity()); }
    for f in &draft.files {
        let raw = if !f.bytes.is_empty() && seen_bytes.insert(Arc::as_ptr(&f.bytes).cast::<()>().addr()) { f.bytes.len() } else { 0 };
        total = total.saturating_add(f.mime.capacity()).saturating_add(f.name.capacity())
            .saturating_add(f.media.as_ref().map_or(0, String::capacity)).saturating_add(raw);
    }
    for p in &draft.paths {
        total = total.saturating_add(p.name.capacity()).saturating_add(p.mime.capacity())
            .saturating_add(p.path.capacity())
            .saturating_add(p.mentions.capacity().saturating_mul(size_of::<opencode_kit::client::Mention>()));
        for m in &p.mentions { total = total.saturating_add(m.text.capacity()); }
    }
    for c in &draft.context { total = total.saturating_add(c.path.capacity()); }
    for q in &draft.quotes { total = total.saturating_add(prompt_comment_bytes(q)); }
    total
}

fn shrink_map<K: Eq + Hash, V>(map: &mut FxHashMap<K, V>) {
    if map.is_empty() {
        if map.capacity() > 0 { *map = FxHashMap::default(); }
    } else if map.capacity() > map.len().saturating_mul(2).saturating_add(16) {
        map.shrink_to(map.len());
    }
}

fn take_stub_snapshot(app: &App, session: &str, has_blobs: bool) -> Vec<(usize, opencode_runtime::DehydratedFile)> {
    if !has_blobs { return Vec::new(); }
    app.kernel.slots.try_untracked(&crate::restore::RESTORE).map_or_else(Vec::new, |r| r.draft_stub_files(session))
}

fn hydrate_shifted(app: &mut App, session: &str, mut dehydrated: Vec<(usize, opencode_runtime::DehydratedFile)>, offset: usize) {
    if dehydrated.is_empty() { return; }
    if offset > 0 { for (slot, _) in &mut dehydrated { *slot = slot.saturating_add(offset); } }
    crate::restore::hydrate_draft_files(app, session, dehydrated);
}

fn take_parked_draft(app: &mut App, server: &ServerKey, session: &str) -> Option<ParkedDraft> {
    if !app.kernel.slots.try_untracked(&QUEUE_OPS).is_some_and(|ops| ops.has_parked_draft(server, session)) {
        return None;
    }
    app.kernel.slots.get_mut(&QUEUE_OPS).take_parked_draft(server, session)
}

fn merge_full_draft_into_restore(app: &mut App, server: &ServerKey, key: String, incoming: ParkedDraft) {
    if !parked_has_content(&incoming) { return; }
    let ParkedDraft { draft, dehydrated } = incoming;
    if draft.shell {
        app.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).park(key.clone(), session_view::composer::mode::Mode::Shell);
    }
    let r = app.kernel.slots.get_mut(&crate::restore::RESTORE);
    let current = r.draft_text_owned(&key).unwrap_or_default();
    let (current_blank, incoming_blank) = (current.trim_end().is_empty(), draft.entry.text.trim().is_empty());
    let merged = if current_blank { draft.entry.text.clone() } else if incoming_blank { current.clone() } else { machine::merged_text(&current, &draft.entry.text) };
    let caret = if current_blank {
        draft.entry.text.floor_char_boundary(draft.caret.min(draft.entry.text.len()))
    } else if incoming_blank { current.len() } else { merged.len() };
    r.set_draft_text(key.clone(), merged.clone());
    if !key.starts_with("draft_") && r.draft_owner(&key).is_none() { r.set_draft_owner(key.clone(), server.clone()); }
    let needs_parked = !draft.files.is_empty() || !dehydrated.is_empty() || !draft.paths.is_empty()
        || !draft.context.is_empty() || !draft.quotes.is_empty()
        || (!incoming_blank && (!draft.entry.pills.is_empty() || caret != merged.len()))
        || r.parked.contains_key(&key);
    if needs_parked {
        let parked = r.parked.entry(key).or_default();
        if !incoming_blank {
            let prefix_len = (!current_blank).then(|| current.trim_end().len());
            append_shifted_pills(&mut parked.pills, draft.entry.pills, prefix_len, &merged);
            parked.caret = Some(caret);
        }
        let extra = crate::restore::Parked::from_parts_with_dehydrated(Vec::new(), None, draft.files, dehydrated, Vec::new(), Vec::new(), Vec::new());
        parked.files.extend(extra.files);
        parked.paths.extend(draft.paths);
        parked.context.extend(draft.context);
        for q in draft.quotes { if !parked.quotes.contains(&q) { parked.quotes.push(q); } }
        r.note_parked_drafts_changed();
    }
}

fn put_composer_draft(app: &mut App, draft: machine::Draft, write_text: bool, replace: bool) {
    let mode_changed = draft.shell != QueueHost::composer_shell(app);
    if mode_changed {
        QueueHost::sync_composer_shell(app, draft.shell);
    }
    if write_text || mode_changed {
        let caret = draft.entry.text.floor_char_boundary(draft.caret.min(draft.entry.text.len()));
        let composer = QueueHost::composer_mut(app);
        if replace {
            let focused = composer.focused;
            *composer = rune::TextEdit::new("");
            composer.focused = focused;
            if !draft.entry.text.is_empty() {
                draft.entry.put(composer, caret);
            }
        } else {
            draft.entry.put(composer, caret);
        }
    }
    QueueHost::set_composer_attachments(app, draft.files, draft.paths);
    QueueHost::set_composer_context(app, draft.context);
    if replace {
        QueueHost::set_composer_quotes(app, draft.quotes);
    }
}

fn take_alias_resume_skip(app: &App, server: &ServerKey, session: &str) -> bool {
    app.kernel.slots.try_untracked(&QUEUE_OPS)
        .and_then(|ops| ops.alias_resume_skip.borrow_mut().take())
        .is_some_and(|(k, sid)| same_peer_key(&k, server) && sid.as_str() == session)
}

fn to_restore_parts(entry: &ParkedDraft) -> (session_view::composer::mode::Mode, crate::restore::Parked) {
    let d = &entry.draft;
    let mode = if d.shell { session_view::composer::mode::Mode::Shell } else { session_view::composer::mode::Mode::Normal };
    let caret = d.entry.text.floor_char_boundary(d.caret.min(d.entry.text.len()));
    let parked = crate::restore::Parked::from_parts_with_dehydrated(
        d.entry.pills.clone(), Some(caret), d.files.clone(), entry.dehydrated.clone(),
        d.paths.clone(), d.context.clone(), d.quotes.clone(),
    );
    (mode, parked)
}

fn save_to_restore(app: &mut App, server: &ServerKey, session: &str, entry: &ParkedDraft) {
    if !parked_has_content(entry) { return; }
    let Some(key) = crate::restore::draft_key(&Route::session(server.clone(), session)) else { return };
    let (mode, parked) = to_restore_parts(entry);
    app.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).park(key.clone(), mode);
    if !key.starts_with("draft_") {
        app.kernel.slots.get_mut(&crate::restore::RESTORE).set_draft_owner(key.clone(), server.clone());
    }
    app.park_draft(key, entry.draft.entry.text.clone(), parked);
}

fn park_outgoing_same_id_draft(app: &mut App, prev: &ServerKey, session: &str) {
    if session.starts_with("draft_") { return; }
    let (has_blobs, prev_owns_restore) = app
        .kernel
        .slots
        .try_untracked(&crate::restore::RESTORE)
        .map_or((false, false), |r| (r.has_any_draft_blobs(session), r.draft_owner(session).is_none_or(|o| same_peer_key(o, prev))));
    let current = super::composer_draft(&*app);
    let dirty = has_blobs || draft_is_dirty(app, &current);
    let prev_parked = ParkedDraft { draft: current, dehydrated: take_stub_snapshot(app, session, has_blobs) };
    if has_blobs {
        app.kernel.slots.get_mut(&crate::restore::RESTORE).cancel_draft_blobs(session);
    }
    if parked_has_content(&prev_parked) {
        // Keep the outgoing server's persisted `RESTORE` record intact; never wipe it on swap.
        if prev_owns_restore { save_to_restore(app, prev, session, &prev_parked); }
        app.kernel.slots.get_mut(&QUEUE_OPS).park_draft(prev.clone(), session, prev_parked);
    }
    if dirty { put_composer_draft(app, machine::Draft::default(), true, true); }
    app.suggest_drop();
}

fn restore_parked_draft(app: &mut App, server: &ServerKey, session: &str) {
    let has_parked = app.kernel.slots.try_untracked(&QUEUE_OPS).is_some_and(|ops| ops.has_parked_draft(server, session));
    let (other_owner, alias_owner, has_blobs) = if session.starts_with("draft_") {
        (None, false, false)
    } else {
        app.kernel.slots.try_untracked(&crate::restore::RESTORE).map_or((None, false, false), |r| {
            let owner = r.draft_owner(session);
            let other = owner.filter(|o| !same_peer_key(o, server)).cloned();
            let alias = owner.is_some_and(|o| same_peer_key(o, server) && o != server);
            (other, alias, r.has_any_draft_blobs(session))
        })
    };
    if alias_owner {
        app.kernel.slots.get_mut(&crate::restore::RESTORE).set_draft_owner(session.to_owned(), server.clone());
    }
    if !has_parked && other_owner.is_none() { return; }
    let parked = if has_parked { app.kernel.slots.get_mut(&QUEUE_OPS).take_parked_draft(server, session) } else { None };
    let current = super::composer_draft(&*app);
    if let Some(prev_server) = other_owner {
        let prev_parked = ParkedDraft { draft: current, dehydrated: take_stub_snapshot(app, session, has_blobs) };
        let dirty = has_blobs || draft_is_dirty(app, &prev_parked.draft);
        if has_blobs {
            app.kernel.slots.get_mut(&crate::restore::RESTORE).cancel_draft_blobs(session);
        }
        if parked_has_content(&prev_parked) {
            // Preserve the owning server's `RESTORE` record (and parked parts/stubs) across swaps.
            save_to_restore(app, &prev_server, session, &prev_parked);
            app.kernel.slots.get_mut(&QUEUE_OPS).park_draft(prev_server, session, prev_parked);
        }
        if let Some(ParkedDraft { draft, dehydrated }) = parked {
            put_composer_draft(app, draft, true, true);
            hydrate_shifted(app, session, dehydrated, 0);
        } else if dirty {
            put_composer_draft(app, machine::Draft::default(), true, true);
        }
        return;
    }
    let Some(ParkedDraft { draft: mut incoming, dehydrated }) = parked else { return };
    let existing = take_stub_snapshot(app, session, has_blobs);
    if !draft_has_content(&current) {
        put_composer_draft(app, incoming, true, true);
        if !dehydrated.is_empty() && existing != dehydrated {
            hydrate_shifted(app, session, dehydrated, existing.len());
        }
        return;
    }
    if current == incoming {
        if !dehydrated.is_empty() && existing != dehydrated {
            hydrate_shifted(app, session, dehydrated, current.files.len().saturating_add(existing.len()));
        }
        return;
    }
    let base_slots = current.files.len().saturating_add(existing.len());
    let mut merged = current;
    let text_changed = !incoming.entry.text.trim().is_empty();
    let incoming_quotes = std::mem::take(&mut incoming.quotes);
    merge_drafts(&mut merged, incoming);
    put_composer_draft(app, merged, text_changed, false);
    if !incoming_quotes.is_empty() {
        let q = app.kernel.slots.get_mut(&crate::quote::QUOTE);
        for c in incoming_quotes { if !q.items.iter().any(|i| i.comment == c) { q.push(c); } }
    }
    hydrate_shifted(app, session, dehydrated, base_slots);
}

pub(super) fn set_parked_draft(app: &mut App, session: &str, draft: machine::Draft) {
    let server = app.checkout.active_untracked().clone();
    if !owns_session_draft(app, session) {
        if draft_has_content(&draft) {
            app.kernel.slots.get_mut(&QUEUE_OPS).park_draft(server, session, ParkedDraft::from_draft(draft));
        }
        return;
    }
    let mut out = ParkedDraft::from_draft(draft);
    if let Some(mut prior) = take_parked_draft(app, &server, session) {
        merge_parked_drafts(&mut prior, out);
        out = prior;
    }
    let ParkedDraft { draft, dehydrated } = out;
    if let Some(key) = crate::restore::draft_key(&Route::session(server.clone(), session)) {
        let mode = if draft.shell { session_view::composer::mode::Mode::Shell } else { session_view::composer::mode::Mode::Normal };
        app.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).park(key.clone(), mode);
        let caret = draft.entry.text.floor_char_boundary(draft.caret.min(draft.entry.text.len()));
        let parked = crate::restore::Parked::from_parts_with_dehydrated(
            draft.entry.pills, Some(caret), draft.files, dehydrated, draft.paths, draft.context, draft.quotes,
        );
        if !key.starts_with("draft_") {
            let r = app.kernel.slots.get_mut(&crate::restore::RESTORE);
            if r.draft_owner(&key).is_none() { r.set_draft_owner(key.clone(), server); }
        }
        app.park_draft(key, draft.entry.text, parked);
    }
}

pub(super) fn merge_parked_draft(app: &mut App, session: &str, text: String, files: Vec<Attachment>, paths: Vec<PathAttachment>) {
    let server = app.checkout.active_untracked().clone();
    merge_parked_draft_for(app, server, session, text, files, paths);
}
pub(super) fn merge_parked_draft_for(app: &mut App, server: ServerKey, session: &str, text: String, files: Vec<Attachment>, paths: Vec<PathAttachment>) {
    if !owns_session_draft_for(app, &server, session) {
        let draft = merge_input_draft(text, files, paths);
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
            merge_drafts(&mut prior.draft, merge_input_draft(text, files, paths));
            merge_full_draft_into_restore(app, &server, key, prior);
            return;
        }
        let r = app.kernel.slots.get_mut(&crate::restore::RESTORE);
        let current = r.draft_text_owned(&key).unwrap_or_default();
        let merged = machine::merged_text(&current, &text);
        let has_content = !merged.trim().is_empty() || !files.is_empty() || !paths.is_empty();
        r.set_draft_text(key.clone(), merged);
        if has_content && !key.starts_with("draft_") && r.draft_owner(&key).is_none() {
            r.set_draft_owner(key.clone(), server);
        }
        if !files.is_empty() || !paths.is_empty() {
            let parked = r.parked.entry(key).or_default();
            parked.files.extend(files.into_iter().map(crate::restore::ParkedFile::loaded));
            parked.paths.extend(paths);
        }
    }
}

impl App {
    /// True when `session`'s composer or parked draft slot belongs strictly to `server`
    /// (window-wide, not swapped by `Half::swap`).
    pub(super) fn owns_queue_draft(&self, server: &ServerKey, session: &str) -> bool {
        let Some(r) = self.kernel.slots.try_untracked(&crate::restore::RESTORE) else {
            return false;
        };
        let same = |sv: &ServerKey| same_peer_key(sv, server);
        match (r.shown.as_deref(), rune::Tracked::untracked(&self.route)) {
            (Some(s), _) if s == session => r.shown_server().is_some_and(same),
            (None, Route::Session { server: sv, id }) if id == session => same(sv),
            (None, Route::Draft(id)) if id == session => false,
            _ => {
                r.draft_owner(session).is_some_and(same) && {
                    let t = rune::Tracked::untracked(&self.tabs);
                    t.iter().any(|x| !x.is_draft() && same(&x.server) && x.id == session)
                        && !t.iter().any(|x| !x.is_draft() && !same(&x.server) && x.id == session)
                }
            }
        }
    }

    fn run_session_queue_edit(&mut self, target: Option<ServerKey>, session: &str, f: fn(&mut App, &str)) {
        let Some(target) = target else { return };
        if same_peer_key(self.checkout.active_untracked(), &target)
            && self.queue_ops().get(session).and_then(machine::Queue::editing).is_some()
        {
            f(self, session);
        } else if let Some(key) = self.kernel.slots.untracked(&QUEUE_OPS).server_editing_for(&target, session) {
            if key == *self.checkout.active_untracked() {
                f(self, session);
            } else if crate::servers::runtime::with_server_no_snap(self, &key, |s| f(s, session)).is_none()
                && key != target
            {
                let _ = crate::servers::runtime::with_server_no_snap(self, &target, |s| f(s, session));
            }
        }
    }

    pub(crate) fn park_queue_edit(&mut self, session: &str) {
        let same_id_switch = self.kernel.slots.try_untracked(&crate::restore::RESTORE)
            .filter(|r| r.shown.as_deref() == Some(session))
            .and_then(|r| r.shown_server().cloned())
            .and_then(|prev| match rune::Tracked::untracked(&self.route) {
                Route::Session { server, id } if id == session && *server != prev => Some((prev, server.clone())),
                _ => None,
            });
        if let Some((prev, next)) = same_id_switch {
            if same_peer_key(&prev, &next) {
                if let Some(ops) = self.kernel.slots.try_untracked(&QUEUE_OPS) {
                    *ops.alias_resume_skip.borrow_mut() = Some((next.clone(), session.to_owned()));
                }
                if self.kernel.slots.try_untracked(&crate::restore::RESTORE)
                    .and_then(|r| r.draft_owner(session))
                    .is_some_and(|o| same_peer_key(o, &next) && *o != next)
                {
                    self.kernel.slots.get_mut(&crate::restore::RESTORE).set_draft_owner(session.to_owned(), next);
                }
                return;
            }
            self.run_session_queue_edit(Some(prev.clone()), session, |s, sid| park_edit(s, sid));
            park_outgoing_same_id_draft(self, &prev, session);
            return;
        }
        let target = shown_draft_server(self, session);
        self.run_session_queue_edit(target, session, |s, sid| park_edit(s, sid));
    }

    pub(crate) fn resume_queue_edit(&mut self, session: &str) {
        let target = shown_draft_server(self, session);
        if let Some(server) = target.as_ref() {
            if take_alias_resume_skip(self, server, session) {
                return;
            }
            restore_parked_draft(self, server, session);
        }
        self.run_session_queue_edit(target, session, |s, sid| resume_edit(s, sid));
    }

    /// Leaves any active queue edit for `session` on the currently checked-out server only.
    pub(crate) fn leave_session_queue_edit_local(&mut self, session: &str) {
        if self.queue_ops().get(session).and_then(machine::Queue::editing).is_some() {
            leave_edit(self, session);
        }
    }

    pub(crate) fn leave_session_queue_edit(&mut self, session: &str) {
        let target = queue_edit_server(self, session);
        self.run_session_queue_edit(target, session, |s, sid| leave_edit(s, sid));
    }

    pub(crate) fn has_parked_queue_drafts(&self) -> bool {
        self.kernel.slots.try_untracked(&QUEUE_OPS).is_some_and(|ops| !ops.parked_drafts.is_empty())
    }

    pub(crate) fn parked_queue_drafts(
        &self,
        out: &mut Vec<(ServerKey, String, String, session_view::composer::mode::Mode, crate::restore::Parked)>,
    ) {
        let Some(ops) = self.kernel.slots.try_untracked(&QUEUE_OPS) else { return };
        for (server, sessions) in &ops.parked_drafts {
            for (session, entry) in sessions {
                if !parked_has_content(entry) { continue; }
                let (mode, parked) = to_restore_parts(entry);
                out.push((server.clone(), session.clone(), entry.draft.entry.text.clone(), mode, parked));
            }
        }
    }

    pub(crate) fn leave_queue_edits(&mut self) {
        for key in self.kernel.slots.untracked(&QUEUE_OPS).servers_with_edits() {
            crate::servers::runtime::with_server_no_snap(self, &key, |s| leave_edits(s));
        }
    }

    pub(crate) fn active_queue_edit_stash(
        &self,
        session: &str,
    ) -> Option<(
        opencode_runtime::SavedDraft,
        Vec<opencode_runtime::ContextFile>,
        session_view::composer::mode::Mode,
    )> {
        if !crate::restore::composer_holds(self, session) {
            return None;
        }
        let server = shown_draft_server(self, session)?;
        let edit = self
            .kernel
            .slots
            .get(&QUEUE_OPS)
            .for_server(&server)
            .get(session)
            .and_then(machine::Queue::edit)?;
        let stash = &edit.stash;
        let mode = if stash.shell {
            session_view::composer::mode::Mode::Shell
        } else {
            session_view::composer::mode::Mode::Normal
        };
        Some((
            opencode_runtime::SavedDraft {
                entry: opencode_runtime::Entry {
                    text: stash.entry.text.clone(),
                    pills: stash.entry.pills.clone(),
                },
                caret: stash.caret,
                files: stash.files.clone(),
                paths: stash.paths.clone(),
                quotes: stash.quotes.clone(),
            },
            stash.context.clone(),
            mode,
        ))
    }
}
