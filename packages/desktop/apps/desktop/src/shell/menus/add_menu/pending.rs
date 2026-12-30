//! In-flight `/command` and `!shell` draft snapshots (`PendingExec`) and failure-restore logic.
//!
//! [`PendingExec`] and non-command draft promotion ([`App::promote_draft_only`]) remain eager in
//! `main.wasm`. Matched-`PendingExec` promotion, confirmation, and failure-restore logic execute
//! behind `#[rune::split("add_menu")]` via [`super::split`].

#![deny(unsafe_code)]

use opencode_feature_annotations::line_comments::LineComment;
use opencode_kit::model::PromptComment;
use opencode_kit::servers::ServerKey;
use opencode_runtime::SendResult;
use session_view::composer::mode::{Event, Mode};

use crate::line_comments::LINE_COMMENTS;
use crate::quote::QUOTE;
use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

use super::{ADD_MENU, split};

/// Where an in-flight `/command` or `!shell` submission came from, and so where it settles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecOrigin {
    /// A `/command` from the composer: a failure restores its draft.
    Composer,
    /// A shell-mode command: a failure restores its draft in shell mode.
    Shell,
    /// A `/command` from one quote's comment editor, which alone hears how it went.
    Comment,
}

/// In-flight `/command` or `!shell` submission held until the server confirms (`PromptAccepted`)
/// or refuses (`SendFailed`), so submitted attachments and quotes never leak into subsequent
/// prompts and auth/network failures restore draft text, shell mode, attachments, and quotes cleanly.
pub(super) struct PendingExec {
    pub(super) server: ServerKey,
    pub(super) target: String,
    pub(super) draft: crate::prompt_history::Entry,
    pub(super) files: Vec<opencode_kit::model::Attachment>,
    pub(super) paths: Vec<opencode_kit::prompt::PathAttachment>,
    pub(super) quotes: Vec<PromptComment>,
    pub(super) line_comments: Vec<LineComment>,
    pub(super) origin: ExecOrigin,
}

impl PendingExec {
    pub(super) fn new(server: ServerKey, target: String, draft: crate::prompt_history::Entry, origin: ExecOrigin) -> Self {
        Self { server, target, draft, files: Vec::new(), paths: Vec::new(), quotes: Vec::new(), line_comments: Vec::new(), origin }
    }

    /// Approximate heap bytes held by the quotes and line comments kept for a restore.
    #[cfg(feature = "perf-monitor")]
    pub(super) fn comments_bytes(&self) -> usize {
        let mut total = self.quotes.capacity().saturating_mul(size_of::<PromptComment>())
            .saturating_add(self.line_comments.capacity().saturating_mul(size_of::<LineComment>()));
        for c in &self.quotes {
            let body = c.quote().map_or(0, |q| q.text.capacity());
            total = total.saturating_add(body).saturating_add(c.comment().map_or(0, str::len));
        }
        for c in &self.line_comments {
            total = total.saturating_add(c.id.capacity() + c.file.capacity() + c.comment.capacity());
        }
        total
    }
}

const MAX_PENDING_EXEC: usize = 32;

impl App {
    pub(super) fn push_pending_exec(&mut self, req_id: String, entry: PendingExec) {
        let pending = &mut self.kernel.slots.get_mut(&ADD_MENU).pending_exec;
        if let Some(pos) = pending.iter().position(|(id, _)| id == &req_id) {
            pending.remove(pos);
        }
        while pending.len() >= MAX_PENDING_EXEC {
            pending.pop_front();
        }
        pending.push_back((req_id, entry));
    }

    /// Clears the open session's line comments, whose cards went with a command, and returns them.
    pub(super) fn take_line_comments(&mut self) -> Vec<LineComment> {
        let Route::Session { id, .. } = (*self.route).clone() else { return Vec::new() };
        let server = self.comment_server_for_session(&id);
        let list = self.kernel.slots.get(&LINE_COMMENTS)
            .session_matching(&server, &id, same_peer_key)
            .map(|session| session.list().to_vec())
            .unwrap_or_default();
        self.clear_line_comments(&id);
        list
    }

    fn restore_line_comments(&mut self, server: &ServerKey, sid: &str, list: Vec<LineComment>) {
        let Some((id, comment)) = list.first().map(|c| (c.id.clone(), c.comment.clone())) else { return };
        if self.kernel.slots.get(&LINE_COMMENTS)
            .session_matching(server, sid, same_peer_key)
            .is_some_and(|session| !session.list().is_empty())
        {
            return;
        }
        let lc = self.kernel.slots.get_mut(&LINE_COMMENTS);
        if let Some(session) = lc.session_mut_matching(server, sid, same_peer_key) {
            session.replace_list(list);
        } else {
            // A closed session's emptied entry is pruned.
            let bucket = lc.resolve_server_key(server, same_peer_key, |k| {
                if cfg!(target_arch = "wasm32") && same_peer_key(k, &ServerKey::sidecar()) { ServerKey::sidecar() } else { k.clone() }
            });
            lc.by_server.entry(bucket).or_default().entry(sid.to_owned()).or_default().replace_list(list);
        }
        // `replace_list` doesn't mark the session for saving; an unchanged update does.
        crate::line_comments::update_comment_by_id(self, server, sid, &id, comment);
    }

    fn take_pending_exec(&mut self, id: &str) -> Option<PendingExec> {
        let pos = self.kernel.slots.try_untracked(&ADD_MENU)?.pending_exec.iter().position(|(req_id, _)| req_id == id)?;
        self.kernel.slots.get_mut(&ADD_MENU).pending_exec.remove(pos).map(|(_, entry)| entry)
    }

    /// Handles draft promotion on `Incoming::Created`. When `req_id` matches a queued
    /// `PendingExec` on the active server, promotes strictly that entry's originating draft tab
    /// (whether currently visible or parked behind another tab) and returns `true` only when that
    /// draft was actively shown so focus is never hijacked from an unrelated tab. Otherwise keeps
    /// the existing active-draft promotion path for non-command creates.
    pub(crate) fn promote_created(
        &mut self,
        req_id: Option<&str>,
        session: &str,
        directory: &str,
        tx: &mut rune::Tx,
    ) -> bool {
        split::promote_created(self, req_id, session, directory, tx)
    }

    pub(super) fn promote_draft_only(&mut self, session: &str, directory: &str, tx: &mut rune::Tx) {
        if let Some(draft) = self.promote_draft(session, directory, tx) {
            self.promote_draft_composer(&draft, session);
            self.composer_ext.pickers.promote_draft(&draft, session);
            crate::pickers::saved::save(self, &draft);
            crate::pickers::saved::save(self, session);
        }
    }

    pub(super) fn promote_created_impl(
        &mut self,
        req_id: Option<&str>,
        session: &str,
        directory: &str,
        tx: &mut rune::Tx,
    ) -> bool {
        let active = crate::servers::runtime::active(self).clone();
        let matched = req_id.and_then(|req| {
            self.kernel.slots.try_untracked(&ADD_MENU).and_then(|slot| {
                slot.pending_exec
                    .iter()
                    .position(|(id, e)| id == req && crate::servers::runtime::same_peer_key(&e.server, &active))
                    .map(|pos| (pos, slot.pending_exec[pos].1.target.clone()))
            })
        });
        let Some((pos, draft)) = matched else {
            self.promote_draft_only(session, directory, tx);
            return true;
        };
        if !draft.starts_with("draft_") {
            return false;
        }
        if let Some((_, entry)) = self.kernel.slots.get_mut(&ADD_MENU).pending_exec.get_mut(pos) {
            entry.target.clear();
            entry.target.push_str(session);
        }
        let tab_idx = self.tabs.iter().position(|t| {
            t.is_draft() && t.id == draft && crate::servers::runtime::same_peer_key(&t.server, &active)
        });
        let Some(idx) = tab_idx else {
            return false;
        };
        let was_shown = matches!(&*self.route, Route::Draft(cur) if cur == &draft)
            && self
                .kernel
                .slots
                .get(&crate::restore::RESTORE)
                .shown_server()
                .is_none_or(|sv| crate::servers::runtime::same_peer_key(sv, &active));
        self.tabs[idx] = crate::tabs::Tab::session_on(session, active, "", directory);
        if was_shown {
            crate::view::sidebar::rows::start_at_top(self, tx);
        }
        self.promote_draft_blobs(&draft, session);
        self.forget_draft_history(&draft);
        crate::view::forget_editor_scroll(self, &draft);
        self.save_tabs();
        self.promote_draft_composer(&draft, session);
        self.composer_ext.pickers.promote_draft(&draft, session);
        crate::pickers::saved::save(self, &draft);
        crate::pickers::saved::save(self, session);
        was_shown
    }

    /// Migrates live or parked composer state (and parked shell mode) from `draft` to `session`
    /// before `App::open` runs `show_draft`, so waiting chips and newly typed text are not parked
    /// under the obsolete `draft_` key.
    fn promote_draft_composer(&mut self, draft: &str, session: &str) {
        let server = crate::servers::runtime::active(self).clone();
        let outcome = crate::restore::promote_draft_state(self, draft, session, &server);
        let has_parked = self
            .kernel
            .slots
            .try_untracked(&ADD_MENU)
            .is_some_and(|slot| slot.parked().any(|(k, _)| k == draft || k == session));
        if !has_parked {
            return;
        }
        let add = self.kernel.slots.get_mut(&ADD_MENU);
        let src = add.parked.remove(draft);
        match outcome {
            crate::restore::DraftPromotion::KeptShown => {
                add.parked.remove(session);
            }
            crate::restore::DraftPromotion::MovedParked => {
                if let Some(mode) = src && !add.parked.contains_key(session) {
                    add.park(session.to_owned(), mode);
                }
            }
            crate::restore::DraftPromotion::TargetOccupied => {}
        }
    }

    /// Server confirmed an in-flight `/command` or `!shell` request: settle and drop its
    /// [`PendingExec`] snapshot without touching any newly staged composer files or blobs.
    pub(crate) fn confirm_pending_exec(&mut self, id: &str) -> bool {
        split::confirm_pending_exec(self, id)
    }

    pub(super) fn confirm_pending_exec_impl(&mut self, id: &str) -> bool {
        let Some(exec) = self.take_pending_exec(id) else { return false };
        if exec.origin == ExecOrigin::Comment {
            crate::send::settle_comment_send(self, id, SendResult::Accepted);
        }
        true
    }

    /// Server refused or failed an in-flight `/command` or `!shell` request: restore draft text,
    /// shell mode, attachments, and quotes ONLY to the owning draft when it is still empty of
    /// conflicting content (leaving untouched context, quote chips the submission never consumed,
    /// and attachments for `!shell`); if the user has already started a new draft, leave
    /// it untouched and keep the failed entry in prompt recall history so it remains accessible.
    /// A command from a quote's comment editor fails back into that editor instead.
    pub(crate) fn fail_pending_exec_in(
        &mut self,
        session: &str,
        id: &str,
        error: &opencode_kit::wire_error::WireError,
    ) -> bool {
        split::fail_pending_exec_in(self, session, id, error)
    }

    pub(super) fn fail_pending_exec_in_impl(
        &mut self,
        session: &str,
        id: &str,
        error: &opencode_kit::wire_error::WireError,
    ) -> bool {
        let Some(mut exec) = self.take_pending_exec(id) else {
            return false;
        };
        crate::status_toast::from_wire(self, error.clone());
        if exec.origin == ExecOrigin::Comment {
            crate::send::settle_comment_send(self, id, SendResult::Failed);
            return true;
        }
        if exec.target.is_empty() {
            return true;
        }
        let shell = exec.origin == ExecOrigin::Shell;
        let same_srv = |other: &opencode_kit::servers::ServerKey| {
            crate::servers::runtime::same_peer_key(other, &exec.server)
        };
        // If a command started from a draft tab whose `create_session` succeeded (`session` is
        // non-empty) and the draft tab is already gone (for example closed before `Created`
        // arrived), restore into the newly created session instead of dropping the draft.
        if exec.target.starts_with("draft_")
            && !session.is_empty()
            && same_srv(crate::servers::runtime::active(self))
        {
            let draft_shown = {
                let r = self.kernel.slots.get(&crate::restore::RESTORE);
                r.shown.as_deref() == Some(exec.target.as_str()) && r.shown_server().is_none_or(same_srv)
            } || matches!(&*self.route, Route::Draft(d) if *d == exec.target);
            let draft_open = self
                .tabs
                .iter()
                .any(|t| t.is_draft() && t.id == exec.target && same_srv(&t.server));
            if !draft_shown && !draft_open {
                exec.target = session.to_owned();
            }
        }
        let is_draft = exec.target.starts_with("draft_");
        let draft_tab_ok = !self.tabs.iter().any(|t| t.is_draft() && t.id == exec.target && !same_srv(&t.server));
        let (shown_key_matches, shown_srv_matches) = {
            let r = self.kernel.slots.get(&crate::restore::RESTORE);
            let draft_owner_ok = draft_tab_ok && r.draft_owner(&exec.target).is_none_or(same_srv);
            match r.shown.as_deref() {
                Some(shown) if shown == exec.target.as_str() => {
                    let srv_ok = match r.shown_server() {
                        Some(sv) => same_srv(sv) && (!is_draft || draft_owner_ok),
                        None if is_draft => draft_owner_ok,
                        None => matches!(
                            &*self.route,
                            Route::Session { server: route_srv, id }
                                if *id == exec.target && same_srv(route_srv)
                        ),
                    };
                    (true, srv_ok)
                }
                Some(_) => (false, false),
                None => match &*self.route {
                    Route::Session { server: route_srv, id } if *id == exec.target => (true, same_srv(route_srv)),
                    Route::Draft(id) if *id == exec.target => (true, draft_owner_ok),
                    _ => (false, false),
                },
            }
        };
        let mut restored = false;
        if shown_key_matches && shown_srv_matches {
            // `send_command` leaves context waiting in the composer, and quotes when the command
            // takes none; `submit_shell` also leaves inline and path attachments untouched. Only
            // block restore on slots that this submission cleared.
            let files_ok = shell
                || (self.composer_ext.attach.files.is_empty()
                    && self.composer_ext.attach.paths.is_empty()
                    && !self.kernel.slots.get(&crate::restore::RESTORE).has_any_draft_blobs(&exec.target));
            let quotes_ok = exec.quotes.is_empty() || !self.kernel.slots.get(&QUOTE).any();
            let composer_empty = self.composer.text.is_empty()
                && files_ok
                && quotes_ok
                && self.kernel.slots.get(&crate::queue::QUEUE_OPS).edit_any(&exec.target).is_none();
            if composer_empty {
                let target_mode = if shell { Mode::Shell } else { Mode::Normal };
                if shell || self.kernel.slots.get(&ADD_MENU).mode != target_mode {
                    self.composer_mode(if shell { Event::Shell } else { Event::Normal });
                }
                let caret = exec.draft.text.len();
                exec.draft.put(&mut self.composer, caret);
                for file in exec.files {
                    self.composer_ext.attach.add(file);
                }
                for path in exec.paths {
                    self.composer_ext.attach.add_path(path);
                }
                if !exec.quotes.is_empty() {
                    let q = self.kernel.slots.get_mut(&QUOTE);
                    for quote in exec.quotes {
                        q.push(quote);
                    }
                    self.restore_line_comments(&exec.server, &exec.target, exec.line_comments);
                }
                restored = true;
            }
        } else if !shown_key_matches {
            let draft_open = !is_draft
                || (draft_tab_ok
                    && self.tabs.iter().any(|t| t.is_draft() && t.id == exec.target && same_srv(&t.server)));
            let can_park = draft_open
                && {
                    let r = self.kernel.slots.get(&crate::restore::RESTORE);
                    let owner_ok = match r.draft_owner(&exec.target) {
                        Some(owner) => same_srv(owner),
                        None => {
                            !self
                                .tabs
                                .iter()
                                .any(|t| t.is_draft() == is_draft && t.id == exec.target && !same_srv(&t.server))
                                && !matches!(
                                    &*self.route,
                                    Route::Session { server: route_srv, id }
                                        if !is_draft && *id == exec.target && !same_srv(route_srv)
                                )
                        }
                    };
                    let files_ok = shell
                        || (r.parked.get(&exec.target).is_none_or(|p| p.files.is_empty() && p.paths.is_empty())
                            && !r.has_any_draft_blobs(&exec.target));
                    let quotes_ok = exec.quotes.is_empty()
                        || r.parked.get(&exec.target).is_none_or(|p| p.quotes.is_empty());
                    owner_ok
                        && r.drafts.get(&exec.target).is_none_or(crate::restore::DraftText::is_empty)
                        && files_ok
                        && quotes_ok
                }
                && self.kernel.slots.get(&crate::queue::QUEUE_OPS).edit_any(&exec.target).is_none();
            if can_park {
                let target_mode = if shell { Mode::Shell } else { Mode::Normal };
                if shell || self.kernel.slots.get(&ADD_MENU).parked().any(|(k, _)| k == exec.target.as_str()) {
                    self.kernel.slots.get_mut(&ADD_MENU).park(exec.target.clone(), target_mode);
                }
                let caret = exec.draft.text.len();
                let mut parked = self
                    .kernel
                    .slots
                    .get(&crate::restore::RESTORE)
                    .parked
                    .get(&exec.target)
                    .cloned()
                    .unwrap_or_default();
                parked.pills = exec.draft.pills.clone();
                parked.caret = Some(caret);
                if !exec.files.is_empty() {
                    parked.files = crate::restore::Parked::from_parts(
                        Vec::new(),
                        None,
                        exec.files,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                    )
                    .files;
                }
                if !exec.paths.is_empty() {
                    parked.paths = exec.paths;
                }
                if !exec.quotes.is_empty() {
                    parked.quotes = exec.quotes;
                    self.restore_line_comments(&exec.server, &exec.target, exec.line_comments);
                }
                if !is_draft {
                    self.kernel
                        .slots
                        .get_mut(&crate::restore::RESTORE)
                        .set_draft_owner(exec.target.clone(), exec.server);
                }
                self.park_draft(exec.target, exec.draft.text.clone(), parked);
                restored = true;
            }
        }
        if restored {
            self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).remove(&exec.draft, shell);
        }
        true
    }
}
