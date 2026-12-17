//! Server-scoped draft ownership and queue-edit stash helpers for [`super::QueueHost`].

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

pub(super) fn set_parked_draft(app: &mut App, session: &str, draft: machine::Draft) {
    if !owns_session_draft(app, session) {
        return;
    }
    let server = app.checkout.active_untracked().clone();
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
    if !owns_session_draft(app, session) {
        return;
    }
    let server = app.checkout.active_untracked().clone();
    if let Some(key) = crate::restore::draft_key(&Route::session(server.clone(), session)) {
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
