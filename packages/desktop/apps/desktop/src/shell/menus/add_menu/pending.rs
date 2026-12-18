//! In-flight `/command` and `!shell` draft snapshots (`PendingExec`) and failure-restore logic.

use session_view::composer::mode::{Event, Mode};

use crate::{App, Route};

use super::ADD_MENU;

/// In-flight `/command` or `!shell` submission held until the server confirms (`PromptAccepted`)
/// or refuses (`SendFailed`), so submitted inline attachments never leak into subsequent prompts
/// and auth/network failures restore draft text, shell mode, and attachments cleanly.
pub(super) struct PendingExec {
    pub(super) server: opencode_kit::servers::ServerKey,
    pub(super) target: String,
    pub(super) draft: crate::prompt_history::Entry,
    pub(super) files: Vec<opencode_kit::model::Attachment>,
    pub(super) shell: bool,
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

    fn take_pending_exec(&mut self, id: &str) -> Option<PendingExec> {
        let pos = self.kernel.slots.try_untracked(&ADD_MENU)?.pending_exec.iter().position(|(req_id, _)| req_id == id)?;
        self.kernel.slots.get_mut(&ADD_MENU).pending_exec.remove(pos).map(|(_, entry)| entry)
    }

    /// Re-targets any in-flight `/command` snapshot belonging to `draft` on the active server once
    /// `Incoming::Created` promotes that draft tab to `session`, so a subsequent command rejection
    /// (for example HTTP 400 on `POST /api/session/{id}/command`) restores into `session` instead
    /// of dropping because the draft tab no longer exists.
    pub(crate) fn promote_pending_exec(&mut self, draft: &str, session: &str) {
        let active = crate::servers::runtime::active(self).clone();
        let has_match = self.kernel.slots.try_untracked(&ADD_MENU).is_some_and(|slot| {
            slot.pending_exec
                .iter()
                .any(|(_, e)| e.target == draft && crate::servers::runtime::same_peer_key(&e.server, &active))
        });
        if !has_match {
            return;
        }
        for (_, entry) in &mut self.kernel.slots.get_mut(&ADD_MENU).pending_exec {
            if entry.target == draft && crate::servers::runtime::same_peer_key(&entry.server, &active) {
                entry.target.clear();
                entry.target.push_str(session);
            }
        }
    }

    /// Server confirmed an in-flight `/command` or `!shell` request: settle and drop its
    /// [`PendingExec`] snapshot without touching any newly staged composer files or blobs.
    pub(crate) fn confirm_pending_exec(&mut self, id: &str) -> bool {
        self.take_pending_exec(id).is_some()
    }

    /// Server refused or failed an in-flight `/command` or `!shell` request: restore draft text,
    /// shell mode, and inline attachments ONLY to the owning draft when it is still empty of
    /// conflicting content (leaving untouched path attachments, context, and quote chips that
    /// `/command` and `!shell` never consumed); if the user has already started a new draft, leave
    /// it untouched and keep the failed entry in prompt recall history so it remains accessible.
    pub(crate) fn fail_pending_exec_in(
        &mut self,
        session: &str,
        id: &str,
        error: &opencode_kit::wire_error::WireError,
    ) -> bool {
        let Some(mut exec) = self.take_pending_exec(id) else {
            return false;
        };
        crate::status_toast::from_wire(self, error.clone());
        if exec.target.is_empty() {
            return true;
        }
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
            let draft_shown = self
                .kernel
                .slots
                .get(&crate::restore::RESTORE)
                .shown
                .as_deref()
                .is_some_and(|s| s == exec.target.as_str())
                || matches!(&*self.route, Route::Draft(d) if *d == exec.target);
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
            // `send_command` leaves path attachments, context, and quotes waiting in the composer;
            // `submit_shell` also leaves inline files untouched. Only block restore on slots that
            // this submission cleared.
            let files_ok = exec.shell
                || (self.composer_ext.attach.files.is_empty()
                    && !self.kernel.slots.get(&crate::restore::RESTORE).has_any_draft_blobs(&exec.target));
            let composer_empty = self.composer.text.is_empty()
                && files_ok
                && self.kernel.slots.get(&crate::queue::QUEUE_OPS).edit_any(&exec.target).is_none();
            if composer_empty {
                if exec.shell {
                    self.composer_mode(Event::Shell);
                }
                let caret = exec.draft.text.len();
                exec.draft.put(&mut self.composer, caret);
                for file in exec.files {
                    self.composer_ext.attach.add(file);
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
                    let files_ok = exec.shell
                        || (r.parked.get(&exec.target).is_none_or(|p| p.files.is_empty())
                            && !r.has_any_draft_blobs(&exec.target));
                    owner_ok
                        && r.drafts.get(&exec.target).is_none_or(crate::restore::DraftText::is_empty)
                        && files_ok
                }
                && self.kernel.slots.get(&crate::queue::QUEUE_OPS).edit_any(&exec.target).is_none();
            if can_park {
                if exec.shell {
                    self.kernel.slots.get_mut(&ADD_MENU).park(exec.target.clone(), Mode::Shell);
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
            self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).remove(&exec.draft, exec.shell);
        }
        true
    }
}
