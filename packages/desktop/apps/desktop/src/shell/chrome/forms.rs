//! Answering open permission requests and structured forms (`Pending`).

use std::cell::Cell;

use opencode_kernel::Slot;
use opencode_kit::model::Pending;
use rune::{TextEdit, Tracked};
use serde_json::Value;

use crate::App;
use crate::question::reply::Action;

#[derive(Clone, Copy, PartialEq, Eq)]
struct DockFaceStamp {
    pending: (u64, u64),
    route: (u64, u64),
    sessions_structural: (u64, u64),
    session_states: (u64, u64),
    projects: (u64, u64),
    project_sandboxes: u64,
    settings: u64,
    question: (u64, u64),
    new_worktree: (u64, u64),
    checkout: u64,
}

#[derive(Default)]
pub(crate) struct DockFaceCache(Cell<Option<(DockFaceStamp, Option<usize>)>>);

pub(crate) static DOCK_FACE_CACHE: Slot<DockFaceCache> = Slot::new();

impl App {
    /// The open requests in a session's family (a subagent's question shows on its root), followed
    /// by location-matching global forms (`sessionID == "global"`, e.g. MCP elicitations;
    /// `packages/app/src/session/requests/model.ts:121-141`,
    /// `packages/client/src/solid/data.ts:2310`).
    pub fn pending_for(&self, id: &str) -> Vec<&Pending> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let root = self.root_of(id);
        let mut out: Vec<&Pending> = self
            .pending
            .iter()
            .filter(|p| self.root_of(p.session()) == root)
            .collect();
        if root != "global"
            && self.pending.iter().any(|p| p.session() == "global")
            && let Some(sdir) = self.session_untracked(id).map(|s| s.directory.as_str()).filter(|d| !d.is_empty())
        {
            let sdir = opencode_kit::path::trim(sdir);
            out.extend(self.pending.iter().filter(|p| {
                p.session() == "global"
                    && p.directory().is_some_and(|fdir| {
                        opencode_kit::path::same(opencode_kit::path::trim(fdir), sdir)
                    })
            }));
        }
        out
    }

    /// Whether `session` is `top` or a subagent somewhere under it (zero-allocation counterpart to
    /// `session_view::dock::permission::under`).
    fn is_under_session(&self, session: &str, top: &str) -> bool {
        let mut at = Some(session);
        for _ in 0..32 {
            match at {
                Some(x) if x == top => return true,
                Some(x) => at = self.session(x).and_then(|i| i.parent.as_deref()),
                None => return false,
            }
        }
        false
    }

    #[inline]
    fn dock_face_stamp(&self) -> DockFaceStamp {
        let sl = &self.kernel.slots;
        DockFaceStamp {
            pending: (Tracked::id(&self.pending), Tracked::version(&self.pending)),
            route: (Tracked::id(&self.route), Tracked::version(&self.route)),
            sessions_structural: crate::session_cost::sessions_structural_version(self),
            session_states: (
                Tracked::id(&self.services.session_states),
                Tracked::version(&self.services.session_states),
            ),
            projects: (Tracked::id(&self.projects), Tracked::version(&self.projects)),
            project_sandboxes: opencode_kit::model::project_sandboxes_version(),
            settings: Tracked::version(&self.settings),
            question: (sl.cell_id(&crate::question::QUESTION), sl.version(&crate::question::QUESTION)),
            new_worktree: (
                sl.cell_id(&crate::new_worktree::NEW_WORKTREE),
                sl.version(&crate::new_worktree::NEW_WORKTREE),
            ),
            checkout: self.checkout.version(),
        }
    }

    /// Zero-allocation equivalent of `session_view::dock::shown(self)`: returns the active dock
    /// face's request ID borrowed from `self.pending`, preserving `question > secret > permission`
    /// precedence and FIFO / pinned-permission ordering.
    pub fn dock_face_str(&self) -> Option<&str> {
        self.dock_request().map(Pending::id)
    }

    /// Borrow the winning request without cloning the form or its fields.
    pub(crate) fn dock_request(&self) -> Option<&Pending> {
        if self.pending.is_empty() {
            return None;
        }
        let crate::Route::Session { id: active, .. } = &*self.route else {
            return None;
        };
        let stamp = self.dock_face_stamp();
        let cache = self.kernel.slots.try_untracked(&DOCK_FACE_CACHE);
        if let Some(cache) = cache
            && let Some((cached, idx)) = cache.0.get()
            && cached == stamp
        {
            Tracked::token(&self.sessions).record();
            Tracked::token(&self.services.session_states).record();
            Tracked::token(&self.projects).record();
            Tracked::token(&self.settings).record();
            Tracked::token(self.checkout.tracked()).record();
            let _ = self.kernel.slots.get(&crate::question::QUESTION);
            let _ = self.kernel.slots.get(&crate::new_worktree::NEW_WORKTREE);
            return idx.and_then(|i| self.pending.get(i));
        }
        let active = active.as_str();
        let is_child = self.session(active).and_then(|i| i.parent.as_deref()).is_some();
        let root = self.root_of(active);
        let global_dir = (root != "global" && self.pending.iter().any(|p| p.session() == "global"))
            .then(|| {
                self.session(active)
                    .map(|s| s.directory.as_str())
                    .filter(|d| !d.is_empty())
                    .map(opencode_kit::path::trim)
            })
            .flatten();

        let mut first_secret: Option<usize> = None;
        let mut first_perm: Option<usize> = None;
        let mut pinned_perm: Option<usize> = None;
        let mut pinned_slot: Option<Option<&str>> = None;

        let family = self.pending.iter().enumerate().filter(|(_, p)| self.root_of(p.session()) == root);
        let globals = global_dir.into_iter().flat_map(|sdir| {
            self.pending.iter().enumerate().filter(move |(_, p)| {
                p.session() == "global"
                    && p.directory().is_some_and(|fdir| {
                        opencode_kit::path::same(opencode_kit::path::trim(fdir), sdir)
                    })
            })
        });
        let mut winning_form: Option<usize> = None;
        for (idx, p) in family.chain(globals) {
            match p {
                Pending::Form { session, fields, secret: None, .. }
                    if !fields.is_empty()
                        && (!is_child || self.is_under_session(session, active)) =>
                {
                    winning_form = Some(idx);
                    break;
                }
                Pending::Form { session, secret: Some(_), .. }
                    if session.as_str() != active
                        && (!is_child || self.is_under_session(session, active))
                        && first_secret.is_none() =>
                {
                    first_secret = Some(idx);
                }
                Pending::Permission { id, session, required, .. } => {
                    let pinned = *pinned_slot.get_or_insert_with(|| {
                        match &self.kernel.slots.get(&crate::question::QUESTION).permission {
                            session_view::dock::permission::QueueState::Showing {
                                session: cur,
                                request_id,
                                ..
                            } if cur.as_str() == active => Some(request_id.as_str()),
                            _ => None,
                        }
                    });
                    if (!self.auto_accepts(session) || *required)
                        && (!is_child || self.is_under_session(session, active))
                    {
                        if first_perm.is_none() {
                            first_perm = Some(idx);
                        }
                        if pinned == Some(id.as_str()) {
                            pinned_perm = Some(idx);
                        }
                    }
                }
                _ => {}
            }
        }
        let chosen = winning_form.or(first_secret).or(pinned_perm).or(first_perm);
        if let Some(cache) = cache {
            cache.0.set(Some((stamp, chosen)));
        }
        chosen.and_then(|i| self.pending.get(i))
    }

    pub(crate) fn add_pending(&mut self, p: Pending) -> bool {
        // An answered permission: a re-read before the server drops it doesn't bring it back.
        if self
            .kernel
            .slots
            .get(&crate::permission::PERMISSION_SENT)
            .for_server(self.checkout.active_untracked())
            .replied(p.id())
        {
            return false;
        }
        let mut changed = self.requests.insert((p.session().to_owned(), p.id().to_owned()));
        if !self.pending.iter().any(|x| x.id() == p.id()) {
            let id = p.id().to_owned();
            self.pending.push(p);
            self.auto_answer(&id);
            changed = true;
        }
        changed
    }

    pub(crate) fn forget(&mut self, id: &str) {
        self.pending.retain(|p| p.id() != id);
        self.requests.retain(|(_, r)| r != id);
        self.request_reads.forget_sse(id);
        if self.kernel.slots.try_untracked(&crate::question::QUESTION).is_some_and(|d| d.has_request(id)) {
            self.kernel.slots.get_mut(&crate::question::QUESTION).forget(id);
        }
        self.remove_permission_sent(id);
        crate::notifications::answered(self, id);
    }

    pub fn typed_mut(&mut self, form: &str, key: &str) -> &mut TextEdit {
        self.kernel.slots.get_mut(&crate::question::QUESTION).typed_mut(form, key)
    }

    /// The answer to send, or None while a required field is empty.
    pub fn form_answer(&self, id: &str) -> Option<Value> {
        let Some(Pending::Form { fields, .. }) = self.pending.iter().find(|p| p.id() == id) else {
            return None;
        };
        self.kernel.slots.get(&crate::question::QUESTION).answer(id, fields)
    }

    pub fn submit_form(&mut self, id: &str) {
        let Some(answer) = self.form_answer(id) else {
            crate::status_toast::say(self, "Answer the questions first", "");
            return;
        };
        self.send_form(id, Action::Reply(answer));
    }

    pub fn dismiss_form(&mut self, id: &str) {
        self.send_form(id, Action::Dismiss);
    }

    /// Pending primary-session `env-secret` form matching `call_id` or `name` (`request_secret`).
    pub fn pending_secret_form(
        &self,
        call_id: &str,
        name: &str,
    ) -> Option<session_view::dock::secret::PendingSecretForm> {
        let crate::Route::Session { id: active, .. } = &*self.route else {
            return None;
        };
        let mut by_name = None;
        for p in &self.pending {
            let Pending::Form { id, session, directory, secret: Some(meta), .. } = p else {
                continue;
            };
            if session != active {
                continue;
            }
            let make = || session_view::dock::secret::PendingSecretForm {
                form_id: id.clone(),
                session_id: session.clone(),
                directory: directory.clone(),
                name: meta.name.clone(),
                reason: meta.reason.clone(),
                default_scope: meta.default_scope,
                project_id: meta.project_id.clone(),
                call_id: meta.call_id.clone(),
            };
            if !call_id.is_empty() && meta.call_id.as_deref() == Some(call_id) {
                return Some(make());
            }
            if by_name.is_none() && !name.is_empty() && meta.name == name {
                by_name = Some(make());
            }
        }
        by_name
    }

    /// Writes a secret via `PUT /api/experimental/secret` and replies to its `env-secret` form.
    pub fn save_secret_form(&mut self, req: session_view::dock::secret::SaveRequest) {
        let form = req.form_id.clone();
        let sent = self.write(opencode_kit::client::Write::SaveSecretForm {
            name: req.name,
            value: req.value,
            scope: req.scope,
            project_id: req.project_id,
            session: req.session_id,
            form: req.form_id,
            directory: req.directory,
        });
        if !sent && let Some(d) = self.kernel.slots.get_mut(&crate::question::QUESTION).secret.get_mut(&form) {
            d.busy = false;
            d.error = Some(opencode_i18n::t!("common.requestFailed").to_owned());
        }
    }

    /// Applies the worker outcome of `Write::SaveSecretForm` (`Incoming::SecretFormSettled`).
    pub fn secret_form_settled(
        &mut self,
        form: &str,
        name: &str,
        error: Option<opencode_kit::wire_error::WireError>,
    ) {
        match error {
            None => {
                self.forget(form);
                crate::status_toast::succeed(
                    self,
                    opencode_i18n::t!("settings.secrets.toast.saved", name = name),
                    "",
                );
            }
            Some(err) => {
                if let Some(d) = self.kernel.slots.get_mut(&crate::question::QUESTION).secret.get_mut(form) {
                    d.busy = false;
                    d.error = Some(err.to_string());
                } else {
                    crate::status_toast::failed_wire(self, opencode_i18n::t!("common.requestFailed"), &err);
                }
            }
        }
    }
}
