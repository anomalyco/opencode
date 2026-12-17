//! Server-scoped draft ownership and queue-edit stash helpers for [`super::QueueHost`].

use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Range;

use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use opencode_kit::servers::ServerKey;

use super::{QUEUE_OPS, QueueHost, leave_edit, leave_edits, machine, park_edit, resume_edit};
use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

/// Whether `session`'s window-wide composer or parked draft slot belongs to the currently
/// checked-out server, so same-ID sessions on another server cannot read or overwrite it.
pub(crate) fn owns_session_draft(app: &App, session: &str) -> bool {
    if session.starts_with("draft_") {
        return true;
    }
    let active = app.checkout.active_untracked();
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

impl super::ServerQueues {
    fn has_parked_draft(&self, server: &ServerKey, session: &str) -> bool {
        !self.parked_drafts.is_empty()
            && self
                .parked_drafts
                .iter()
                .any(|(k, m)| same_peer_key(k, server) && m.contains_key(session))
    }

    pub(super) fn has_parked_server(&self, server: &ServerKey) -> bool {
        !self.parked_drafts.is_empty()
            && self.parked_drafts.keys().any(|k| same_peer_key(k, server))
    }

    fn park_draft(&mut self, server: ServerKey, session: &str, draft: machine::Draft) {
        let key = super::peer_key(&self.parked_drafts, &server).unwrap_or(server);
        let entry = self.parked_drafts.entry(key).or_default();
        match entry.get_mut(session) {
            Some(existing) => merge_drafts(existing, draft),
            None => {
                entry.insert(session.to_owned(), draft);
            }
        }
    }

    fn take_parked_draft(&mut self, server: &ServerKey, session: &str) -> Option<machine::Draft> {
        if self.parked_drafts.is_empty() {
            return None;
        }
        let keys: Vec<ServerKey> = self
            .parked_drafts
            .keys()
            .filter(|k| same_peer_key(k, server))
            .cloned()
            .collect();
        let mut out: Option<machine::Draft> = None;
        for k in keys {
            let empty = self.parked_drafts.get_mut(&k).is_some_and(|map| {
                if let Some(draft) = map.remove(session) {
                    match &mut out {
                        Some(existing) => merge_drafts(existing, draft),
                        None => out = Some(draft),
                    }
                    if !map.is_empty() {
                        shrink_map(map);
                    }
                }
                map.is_empty()
            });
            if empty {
                self.parked_drafts.remove(&k);
            }
        }
        if out.is_some() {
            shrink_map(&mut self.parked_drafts);
        }
        out
    }

    pub(super) fn forget_parked_session(&mut self, server: &ServerKey, session: &str) {
        if self.parked_drafts.is_empty() {
            return;
        }
        self.parked_drafts.retain(|k, map| {
            if same_peer_key(k, server) && map.remove(session).is_some() && !map.is_empty() {
                shrink_map(map);
            }
            !map.is_empty()
        });
        shrink_map(&mut self.parked_drafts);
    }

    pub(super) fn forget_parked_server(&mut self, server: &ServerKey) {
        if self.parked_drafts.is_empty() {
            return;
        }
        self.parked_drafts.retain(|k, _| !same_peer_key(k, server));
        shrink_map(&mut self.parked_drafts);
    }
}

fn shrink_map<K: Eq + Hash, V>(map: &mut HashMap<K, V>) {
    if map.is_empty() {
        if map.capacity() > 0 {
            *map = HashMap::new();
        }
    } else if map.capacity() > map.len().saturating_mul(2).saturating_add(16) {
        map.shrink_to(map.len());
    }
}

fn take_parked_draft(app: &mut App, server: &ServerKey, session: &str) -> Option<machine::Draft> {
    let has = app
        .kernel
        .slots
        .try_untracked(&QUEUE_OPS)
        .is_some_and(|ops| ops.has_parked_draft(server, session));
    if !has {
        return None;
    }
    app.kernel.slots.get_mut(&QUEUE_OPS).take_parked_draft(server, session)
}

fn merge_full_draft_into_restore(app: &mut App, server: &ServerKey, key: String, draft: machine::Draft) {
    if !draft_has_content(&draft) {
        return;
    }
    if draft.shell {
        app.kernel
            .slots
            .get_mut(&crate::add_menu::ADD_MENU)
            .park(key.clone(), session_view::composer::mode::Mode::Shell);
    }
    let r = app.kernel.slots.get_mut(&crate::restore::RESTORE);
    let current = r.draft_text_owned(&key).unwrap_or_default();
    let current_blank = current.trim_end().is_empty();
    let incoming_blank = draft.entry.text.trim().is_empty();
    let merged = if current_blank {
        draft.entry.text.clone()
    } else if incoming_blank {
        current.clone()
    } else {
        machine::merged_text(&current, &draft.entry.text)
    };
    let caret = if current_blank {
        draft.entry.text.floor_char_boundary(draft.caret.min(draft.entry.text.len()))
    } else if incoming_blank {
        current.len()
    } else {
        merged.len()
    };
    r.set_draft_text(key.clone(), merged.clone());
    if !key.starts_with("draft_") && r.draft_owner(&key).is_none() {
        r.set_draft_owner(key.clone(), server.clone());
    }
    let needs_parked = !draft.files.is_empty()
        || !draft.paths.is_empty()
        || !draft.context.is_empty()
        || !draft.quotes.is_empty()
        || (!incoming_blank && (!draft.entry.pills.is_empty() || caret != merged.len()))
        || r.parked.contains_key(&key);
    if needs_parked {
        let parked = r.parked.entry(key).or_default();
        if !incoming_blank {
            let prefix_len = (!current_blank).then(|| current.trim_end().len());
            append_shifted_pills(&mut parked.pills, draft.entry.pills, prefix_len, &merged);
            parked.caret = Some(caret);
        }
        parked.files.extend(draft.files.into_iter().map(crate::restore::ParkedFile::loaded));
        parked.paths.extend(draft.paths);
        parked.context.extend(draft.context);
        for q in draft.quotes {
            if !parked.quotes.contains(&q) {
                parked.quotes.push(q);
            }
        }
        r.note_parked_drafts_changed();
    }
}

fn put_composer_draft(app: &mut App, draft: machine::Draft, write_text: bool, replace_quotes: bool) {
    let mode_changed = draft.shell != QueueHost::composer_shell(app);
    if mode_changed {
        QueueHost::sync_composer_shell(app, draft.shell);
    }
    if write_text || mode_changed {
        let caret = draft.entry.text.floor_char_boundary(draft.caret.min(draft.entry.text.len()));
        draft.entry.put(QueueHost::composer_mut(app), caret);
    }
    QueueHost::set_composer_attachments(app, draft.files, draft.paths);
    QueueHost::set_composer_context(app, draft.context);
    if replace_quotes {
        QueueHost::set_composer_quotes(app, draft.quotes);
    }
}

fn restore_parked_draft(app: &mut App, server: &ServerKey, session: &str) {
    let has = app
        .kernel
        .slots
        .try_untracked(&QUEUE_OPS)
        .is_some_and(|ops| ops.has_parked_draft(server, session));
    if !has {
        return;
    }
    let (other_owner, has_blobs) = if session.starts_with("draft_") {
        (None, false)
    } else {
        app.kernel
            .slots
            .try_untracked(&crate::restore::RESTORE)
            .map_or((None, false), |r| {
                let other = r
                    .draft_owner(session)
                    .filter(|owner| !same_peer_key(owner, server))
                    .cloned();
                (other, r.has_any_draft_blobs(session))
            })
    };
    if other_owner.is_some() && has_blobs {
        return;
    }
    let Some(draft) = app.kernel.slots.get_mut(&QUEUE_OPS).take_parked_draft(server, session) else {
        return;
    };
    let current = super::composer_draft(&*app);
    if let Some(prev_server) = other_owner {
        if draft_has_content(&current) {
            app.kernel.slots.get_mut(&QUEUE_OPS).park_draft(prev_server, session, current);
        }
        let r = app.kernel.slots.get_mut(&crate::restore::RESTORE);
        if r.drafts.contains_key(session) {
            r.set_draft_text(session.to_owned(), String::new());
        }
        r.set_draft_owner(session.to_owned(), server.clone());
        put_composer_draft(app, draft, true, true);
        return;
    }
    if !draft_has_content(&current) {
        put_composer_draft(app, draft, true, true);
        return;
    }
    let mut merged = current;
    let mut incoming = draft;
    let text_changed = !incoming.entry.text.trim().is_empty();
    let incoming_quotes = std::mem::take(&mut incoming.quotes);
    merge_drafts(&mut merged, incoming);
    put_composer_draft(app, merged, text_changed, false);
    if !incoming_quotes.is_empty() {
        let q = app.kernel.slots.get_mut(&crate::quote::QUOTE);
        for c in incoming_quotes {
            if !q.items.iter().any(|i| i.comment == c) {
                q.push(c);
            }
        }
    }
}

pub(super) fn set_parked_draft(app: &mut App, session: &str, mut draft: machine::Draft) {
    let server = app.checkout.active_untracked().clone();
    if !owns_session_draft(app, session) {
        if draft_has_content(&draft) {
            app.kernel.slots.get_mut(&QUEUE_OPS).park_draft(server, session, draft);
        }
        return;
    }
    if let Some(mut prior) = take_parked_draft(app, &server, session) {
        merge_drafts(&mut prior, draft);
        draft = prior;
    }
    if let Some(key) = crate::restore::draft_key(&Route::session(server.clone(), session)) {
        let mode = if draft.shell {
            session_view::composer::mode::Mode::Shell
        } else {
            session_view::composer::mode::Mode::Normal
        };
        app.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).park(key.clone(), mode);
        let caret = draft.entry.text.floor_char_boundary(draft.caret.min(draft.entry.text.len()));
        let parked = crate::restore::Parked::from_parts(
            draft.entry.pills,
            Some(caret),
            draft.files,
            draft.paths,
            draft.context,
            draft.quotes,
        );
        if !key.starts_with("draft_") {
            let r = app.kernel.slots.get_mut(&crate::restore::RESTORE);
            if r.draft_owner(&key).is_none() {
                r.set_draft_owner(key.clone(), server);
            }
        }
        app.park_draft(key, draft.entry.text, parked);
    }
}

pub(super) fn merge_parked_draft(
    app: &mut App,
    session: &str,
    text: String,
    files: Vec<Attachment>,
    paths: Vec<PathAttachment>,
) {
    let server = app.checkout.active_untracked().clone();
    if !owns_session_draft(app, session) {
        let incoming = merge_input_draft(text, files, paths);
        if draft_has_content(&incoming) {
            app.kernel.slots.get_mut(&QUEUE_OPS).park_draft(server, session, incoming);
        }
        return;
    }
    let prior = take_parked_draft(app, &server, session);
    if let Some(key) = crate::restore::draft_key(&Route::session(server.clone(), session)) {
        if let Some(mut prior) = prior {
            merge_drafts(&mut prior, merge_input_draft(text, files, paths));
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
        let target = shown_draft_server(self, session);
        self.run_session_queue_edit(target, session, |s, sid| park_edit(s, sid));
    }

    pub(crate) fn resume_queue_edit(&mut self, session: &str) {
        let target = shown_draft_server(self, session);
        if let Some(server) = target.as_ref() {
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
