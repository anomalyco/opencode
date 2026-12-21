//! Starting a session from the new-session page. Send shows the new session at once, its prompt
//! the first message with the start's status line under it, while the start runs its phases
//! (Desktop's `new-session/machine.ts`): a new worktree is made first, then the folder's MCP
//! toggles in flight settle, then the server creates the session and takes the prompt
//! (`Write::StartAs`, through the outbox). The id is chosen here, as Desktop does, so nothing
//! swaps when the server's copy lands. Any server proof that the session exists (create ack,
//! streamed event, session snapshot, or outbox admission) promotes the pending start immediately;
//! Stop/Escape cancels it back to the draft tab; a phase that fails or runs out of time rolls back
//! with the prompt restored in the composer.

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories;

pub use opencode_runtime::machines::new_session::FAILED;
pub(crate) use opencode_runtime::machines::new_session::Place;
use opencode_runtime::machines::new_session::{
    self as machine, Effect, Event, HeaderEvent, Held, ParkedStamp, Why, has_non_user,
};

use crate::pickers::PickerHost as _;
use opencode_kit::client::{Incoming, Prompt, Request, Write};
use opencode_kit::model::{Message, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::{Tracked, Tx};
use rune::machine::Attempt;

use crate::send_failed::{Phase, Sent};
use crate::{App, Route, Source};

/// Desktop wrapper over [`machine::Starts`] binding peer-key checks to `same_peer_key`.
#[derive(Default)]
pub struct Starts(machine::Starts);
impl std::ops::Deref for Starts { type Target = machine::Starts; fn deref(&self) -> &Self::Target { &self.0 } }
impl std::ops::DerefMut for Starts { fn deref_mut(&mut self) -> &mut Self::Target { &mut self.0 } }
impl Starts {
    pub(crate) fn has_for(&self, server: &ServerKey, session: &str) -> bool { self.0.has_for(server, session, crate::servers::runtime::same_peer_key) }
    fn belongs_to(&self, server: &ServerKey, session: &str) -> bool { self.0.belongs_to(server, session, crate::servers::runtime::same_peer_key) }
}

impl App {
    fn step_start(&mut self, id: &str, event: Event, tx: &mut Tx) -> bool {
        let effects = self.queue.starts.step(id, event);
        let acted = !effects.is_empty();
        self.start_effects(id, effects, tx);
        acted
    }

    /// Whether `id` already has confirmed server execution or a non-user reply in its transcript.
    pub(crate) fn has_server_turn(&self, id: &str) -> bool {
        Tracked::untracked(&self.running).contains(id) || has_non_user(Tracked::untracked(&self.transcripts).get(id))
    }

    /// Drops pre-ack rollback retention once actual server turn/reply activity or `PromptAccepted`
    /// confirms the initial prompt landed, while keeping `AwaitingAck::Confirmed` to absorb a
    /// trailing worker `Incoming::Created` without `App::open` (`tx.settle()`).
    pub(crate) fn confirm_start_turn(&mut self, id: &str) {
        let starts = Tracked::untracked(&self.queue.starts);
        if starts.belongs_to(crate::servers::runtime::active(self), id) && starts.has_promoted_rollback(id) {
            let _ = self.queue.starts.step(id, Event::TurnStarted);
        }
    }

    /// Reconciles one live `session.*` SSE event against [`Starts`]: rolls back on pre-turn
    /// `session.deleted`, promotes pending starts on first server event, and confirms pre-ack
    /// promoted starts once a server turn or reply arrives.
    pub(crate) fn note_start_event(&mut self, ty: &str, id: &str, tx: &mut Tx) -> bool {
        if !Tracked::untracked(&self.queue.starts).belongs_to(crate::servers::runtime::active(self), id) {
            return false;
        }
        if ty == "session.deleted" {
            return self.start_deleted(id, tx);
        }
        let mut promoted = false;
        if Tracked::untracked(&self.queue.starts).has(id) {
            promoted = self.promote_start(id, None, tx);
        }
        if Tracked::untracked(&self.queue.starts).has_promoted_rollback(id) && self.has_server_turn(id) {
            self.confirm_start_turn(id);
        }
        promoted
    }

    /// Reconciles a loaded message page against [`Starts`].
    pub(crate) fn note_start_page(&mut self, id: &str, has_non_user: bool, tx: &mut Tx) {
        if !Tracked::untracked(&self.queue.starts).belongs_to(crate::servers::runtime::active(self), id) {
            return;
        }
        if Tracked::untracked(&self.queue.starts).has(id) {
            self.promote_start(id, None, tx);
        }
        if (has_non_user || self.has_server_turn(id))
            && Tracked::untracked(&self.queue.starts).has_promoted_rollback(id)
        {
            self.confirm_start_turn(id);
        }
    }

    /// Prepares session `id`'s provisional metadata and promotes the open draft tab before
    /// registering the start in `queue.starts` and routing to it via `open_with(KeepMotion)`.
    /// Returns the draft's id, or None when no draft showed.
    fn prepare_start(&mut self, id: &str, directory: &str, tx: &mut Tx) -> Option<String> {
        let draft_route = match &*self.route {
            Route::Draft(d) => Some(d.clone()),
            _ => None,
        };
        let selection = self.selection();
        // The models the draft's agents were given go with the session
        // (`new-session/composer-adapter.ts` `choices: model.remembered()`).
        let from = self.picker_scope();
        self.composer_ext.pickers.promote_draft(&from, id);
        crate::pickers::saved::save(self, &from);
        crate::pickers::saved::save(self, id);
        let mut info = SessionInfo {
            // Provisional until `started` takes the server's create response.
            created: *self.now_ms,
            updated: *self.now_ms,
            id: id.into(),
            directory: opencode_kit::model::intern_directory(directory),
            agent: opencode_kit::model::intern_agent_opt(&selection.agent),
            model: opencode_kit::model::intern_model_opt(selection.model),
            ..Default::default()
        };
        info.project = self.project_for_session(&info).map(|p| opencode_kit::model::intern_project(&p.id)).unwrap_or_default();
        self.sessions.insert(0, info);
        crate::windows::peer::touch(self);
        // The draft's tab becomes the session's, where it stands.
        let draft = self.promote_draft(id, directory, tx);
        if let Some(tok) = draft.as_deref().or(draft_route.as_deref()) {
            let header_view_run = session_view::TimelineHost::smooth_timeline(self)
                .then(|| self.view_runs());
            self.queue.starts.note_launch(id, tok, header_view_run);
        }
        draft
    }

    /// A start that can't journal (a fixture or a read-only window): the session shows, and a
    /// live one waits for the server's answer to the write already sent.
    pub(crate) fn start(&mut self, id: &str, tx: &mut Tx) {
        let directory = self.draft_dir().to_owned();
        let draft = self.prepare_start(id, &directory, tx);
        if self.live() {
            crate::windows::peer::watch_session(self, id);
            let server = crate::servers::runtime::active(self).clone();
            let held = self.unsent.latest_for_session(id).map(|pid| Held { id: pid.to_owned() });
            let now = *self.clock;
            let _ = self.queue.starts.step(id, Event::BeginCreating { server, directory, draft, held, now });
        }
        self.open_with(id, crate::session::meta::open::OpenCommit::KeepMotion, tx);
        self.pages.mark_exhausted(id);
    }

    /// Send on the new-session page, live: the session shows and its start runs its phases,
    /// holding `sent` and `prompt` until the server is asked to create it. False (the draft
    /// stays) when the outbox couldn't take a start that needed no phase.
    pub(crate) fn begin_start(&mut self, id: &str, sent: Sent, prompt: Prompt, tx: &mut Tx) -> bool {
        let place = self.start_place();
        let (directory, toggling) = match &place {
            Place::Existing(d) => (d.clone(), self.mcp_toggling_in(d)),
            Place::New { from, .. } => (from.clone(), Vec::new()),
        };
        let held = Held { id: sent.id.clone() };
        // A start with nothing to wait for journals at once, as before, so a write the outbox
        // refuses leaves the draft where it is.
        crate::windows::peer::watch_session(self, id);
        if !matches!(place, Place::New { .. }) && toggling.is_empty() {
            if !self.enqueue_prompt(sent, Write::StartAs { session: id.to_owned(), directory: directory.clone(), prompt }) {
                return false;
            }
            let server = crate::servers::runtime::active(self).clone();
            let draft = self.prepare_start(id, &directory, tx);
            let now = *self.clock;
            let _ = self.queue.starts.step(id, Event::BeginCreating { server, directory, draft, held: Some(held), now });
            self.open_with(id, crate::session::meta::open::OpenCommit::KeepMotion, tx);
            self.pages.mark_exhausted(id);
            return true;
        }
        // Its row first: a start that has to wait keeps its words in the outbox from now on.
        let write = match &place {
            Place::New { project, from, branch } => Write::StartInNewWorktree { session: id.to_owned(), project: project.clone(), from: from.clone(), branch: branch.clone(), prompt },
            Place::Existing(d) => Write::StartAs { session: id.to_owned(), directory: d.clone(), prompt },
        };
        if !self.enqueue_prepared(sent, write) { return false; }
        let server = crate::servers::runtime::active(self).clone();
        let draft = self.prepare_start(id, &directory, tx);
        let now = *self.clock;
        // Register in `queue.starts` before `open_with` so its pending-start guard skips
        // server reads while the worktree or MCP setup is still running.
        let effects = self.queue.starts.step(id, Event::Begin { server, place, draft, held, toggling, now });
        self.open_with(id, crate::session::meta::open::OpenCommit::KeepMotion, tx);
        self.pages.mark_exhausted(id);
        self.start_effects(id, effects, tx);
        true
    }

    /// One of the folder `directory`'s MCP toggles ended (`mcp::mcp_settled`).
    pub(crate) fn start_mcp_settled(&mut self, directory: &str, toggle: Attempt, ok: bool, tx: &mut Tx) {
        let active = crate::servers::runtime::active(self);
        let waiting = Tracked::untracked(&self.queue.starts).mcp_waiting_for(active, directory);
        if waiting.is_empty() { return; }
        let now = *self.clock;
        for id in waiting { self.step_start(&id, Event::McpSettled { directory: directory.to_owned(), toggle, ok, now }, tx); }
    }

    pub(crate) fn clear_header_launch(&mut self) {
        if Tracked::untracked(&self.queue.starts).header_armed() {
            self.queue.starts.step_header(HeaderEvent::Clear);
        }
    }

    /// Each frame: reconciles pending starts against outbox/transcript state and rolls back any
    /// phase whose timer ran out. Parked servers swap only when a deadline is due or their
    /// read-only watch inputs changed since the last reconcile.
    pub(crate) fn start_timers(&mut self, tx: &mut Tx) {
        // Fixture starts have no rollback. Keep every layout pass of the first view armed.
        if Tracked::untracked(&self.queue.starts).header_armed() {
            let view_run = self.view_runs();
            self.queue.starts.step_header(HeaderEvent::Poll { view_run });
        }
        let starts_u = Tracked::untracked(&self.queue.starts);
        if !starts_u.has_any_rollback() { starts_u.retain_parked(&[]); return; }
        let now = *self.clock;
        let servers = starts_u.servers_with_rollback();
        starts_u.retain_parked(&servers);
        let active = crate::servers::runtime::active(self).clone();
        for srv in servers {
            let is_active = srv == active;
            if is_active { Tracked::untracked(&self.queue.starts).forget_parked(&srv); }
            else if !self.checkout.keys_untracked_ref().any(|k| *k == srv) { self.queue.starts.drop_server(&srv); continue; }
            let starts_ref = Tracked::untracked(&self.queue.starts);
            let watch_sig = starts_ref.watching_sig_for(&srv);
            let has_due = starts_ref.due_for(&srv).is_some_and(|d| now + 1e-9 >= d);
            match watch_sig {
                Some(sig) if !is_active && !has_due && self.parked_start_stamp(&srv, starts_ref, sig).is_some_and(|st| starts_ref.parked_matches(&srv, st)) => continue,
                None => { starts_ref.forget_parked(&srv); if !has_due { continue; } }
                Some(_) => {}
            }
            let watching = if watch_sig.is_some() { starts_ref.watching_for(&srv) } else { Vec::new() };
            if is_active { self.tick_starts_for(&srv, watching, has_due, now, tx); }
            else { self.tick_parked_starts(&srv, watching, has_due, now, tx); }
        }
        if let Some(due) = Tracked::untracked(&self.queue.starts).due().filter(|d| d.is_finite()) {
            tx.wake_after(std::time::Duration::from_secs_f64((due - now).max(0.0)));
        }
    }

    fn tick_parked_starts(&mut self, srv: &ServerKey, watching: Vec<(String, Option<String>, bool)>, has_due: bool, now: f64, tx: &mut Tx) {
        use crate::servers::runtime::{with_server, with_server_no_snap};
        let ran = if has_due {
            with_server(self, srv, |s| { s.tick_starts_for(srv, watching, true, now, tx); }).is_some()
        } else if let Some(snap) = with_server_no_snap(self, srv, |s| s.tick_starts_for(srv, watching, false, now, tx)) {
            !snap || with_server(self, srv, |_| {}).is_some()
        } else { false };
        if !ran { self.queue.starts.drop_server(srv); return; }
        let starts_ref = Tracked::untracked(&self.queue.starts);
        starts_ref.set_parked_stamp(srv, starts_ref.watching_sig_for(srv).and_then(|sig| self.parked_start_stamp(srv, starts_ref, sig)));
    }

    fn parked_start_stamp(&self, srv: &ServerKey, starts: &Starts, watch_sig: u64) -> Option<ParkedStamp> {
        self.checkout.with_parked_nav(srv, |link, _, _, _, _| {
            link.parked_vault_cells().map(|cells| {
                let has_reply = link.with_home_data(|_, _, t, _, _| starts.any_watching_reply(srv, t)).unwrap_or(true);
                ParkedStamp::from_parked(watch_sig, cells.running, link.hibernate_data_stamp(), has_reply)
            }).or_else(|| {
                crate::servers::runtime::same_peer_key(self.checkout.active_untracked(), srv).then(|| {
                    starts.shared_stamp_for(srv, (Tracked::id(&self.running), Tracked::version(&self.running)), Tracked::version(&self.unsent), Tracked::untracked(&self.transcripts), watch_sig)
                })
            })
        }).flatten()
    }

    fn tick_starts_for(&mut self, srv: &ServerKey, watching: Vec<(String, Option<String>, bool)>, has_due: bool, now: f64, tx: &mut Tx) -> bool {
        let mut changed = !watching.is_empty() && self.reconcile_starts(watching, tx);
        if has_due { for id in Tracked::untracked(&self.queue.starts).due_ids_for(srv, now) { changed |= self.step_start(&id, Event::Tick { now }, tx); } }
        changed
    }

    /// Reconciles `Start::Creating` and pre-ack `AwaitingAck::Promoted` entries against
    /// already-arrived server truth and outbox state; returns whether a promotion or rollback
    /// mutated session/tab state (so a parked checkout needs `snap::snap`).
    fn reconcile_starts(&mut self, watching: Vec<(String, Option<String>, bool)>, tx: &mut Tx) -> bool {
        let mut changed = false;
        for (id, held_id, is_creating) in watching {
            if self.has_server_turn(&id) {
                if is_creating { changed |= self.promote_start(&id, None, tx); }
                self.confirm_start_turn(&id);
                continue;
            }
            let Some(prompt_id) = held_id else { continue };
            enum Action { None, PromoteOnly, Confirm, Failed(String), Probe }
            let action = match Tracked::untracked(&self.unsent).get(&prompt_id) {
                Some(sent) if sent.phase == Phase::Accepted => Action::Confirm,
                Some(sent) if matches!(sent.phase, Phase::Failed { .. }) => Action::Failed(crate::send_failed::reason::localize(sent.why()).to_owned()),
                Some(sent) if is_creating && !sent.creates() => Action::PromoteOnly,
                Some(_) => Action::None,
                None if is_creating && !Tracked::untracked(&self.unsent).is_reading() => Action::Probe,
                None => Action::None,
            };
            match action {
                Action::None => {}
                Action::PromoteOnly => { changed |= self.promote_start(&id, None, tx); }
                Action::Confirm => {
                    if is_creating { changed |= self.promote_start(&id, None, tx); }
                    self.confirm_start_turn(&id);
                }
                Action::Failed(message) => {
                    if let Some(Effect::Rollback { directory, draft, held, worktree, .. }) = self.queue.starts.step(&id, Event::Failed).into_iter().next() {
                        self.roll_back_start(&id, directory, draft, held, worktree, Why::Failed { title: FAILED, message }, tx);
                        changed = true;
                    }
                }
                Action::Probe => { self.step_start(&id, Event::Probe { force: false }, tx); }
            }
        }
        changed
    }

    /// Reconnect / stream open: quietly probes the server (`Request::Lookup`) for every pending
    /// `Start::Creating` so a session created before the drop promotes even if the create ack was
    /// lost and the session falls outside `Request::Sessions`.
    pub(crate) fn reconnected_starts(&mut self, tx: &mut Tx) {
        let active = crate::servers::runtime::active(self);
        let ids = Tracked::untracked(&self.queue.starts).creating_ids_for(active);
        for id in ids { self.step_start(&id, Event::Probe { force: true }, tx); }
    }

    /// `Incoming::LookupMissing` for a pending `Start::Creating`: if the durable outbox still has
    /// a live create write waiting to run, keep waiting; otherwise roll back cleanly.
    pub(crate) fn start_lookup_missing(&mut self, id: &str, tx: &mut Tx) -> bool {
        if !Tracked::untracked(&self.queue.starts).belongs_to(crate::servers::runtime::active(self), id) {
            return false;
        }
        if !self.queue.starts.has(id) { return false; }
        let has_pending_write = self.unsent.is_reading() || self.unsent.has_pending_start(id);
        self.step_start(id, Event::Missing { has_pending_write }, tx)
    }

    /// Cancels a pending start on Stop / Escape: rolls back to the draft tab with the prompt
    /// restored. If server-side activity is already present, promotes/confirms the start instead of
    /// discarding the session (returning `false` when the session is actively running so `App::stop`
    /// proceeds immediately to interrupt it).
    pub(crate) fn cancel_start(&mut self, sid: &str, tx: &mut Tx) -> bool {
        let starts = Tracked::untracked(&self.queue.starts);
        if !starts.has_rollback(sid) { return false; }
        let Some(srv) = starts.server_of(sid).cloned() else { return false };
        if *crate::servers::runtime::active(self) == srv {
            return self.cancel_start_here(sid, tx);
        }
        if matches!(&*self.route, Route::Session { server, id } if id == sid && *server != srv) {
            return !(self.running.contains(sid) || self.inbox_busy(sid));
        }
        if crate::servers::runtime::with_server(self, &srv, |s| {
            if !s.cancel_start_here(sid, tx)
                && matches!(&*s.route, Route::Session { server, id } if *server == srv && id == sid)
                && !Tracked::untracked(&s.queue.starts).has_rollback(sid)
            { s.stop_tx(tx); }
        }).is_none() { self.queue.starts.drop_session(sid); }
        true
    }

    fn cancel_start_here(&mut self, sid: &str, tx: &mut Tx) -> bool {
        if self.has_server_turn(sid) {
            if self.queue.starts.has(sid) { self.promote_start(sid, None, tx); }
            self.confirm_start_turn(sid);
            return !self.running.contains(sid);
        }
        self.step_start(sid, Event::Cancel, tx);
        true
    }

    /// Server emitted `session.deleted`: rolls back any pending or pre-ack promoted start whose
    /// first turn has not been confirmed yet, and drops any stale awaiting-ack entry.
    pub(crate) fn start_deleted(&mut self, sid: &str, tx: &mut Tx) -> bool {
        if !Tracked::untracked(&self.queue.starts).belongs_to(crate::servers::runtime::active(self), sid) {
            return false;
        }
        if !Tracked::untracked(&self.queue.starts).has_pending_or_awaiting(sid) { return false; }
        self.step_start(sid, Event::Failed, tx)
    }

    /// Handles `Incoming::Created` against [`Starts`]:
    /// - Promotes a still-pending `Start::Creating`.
    /// - Absorbs a trailing create ack for a start already promoted earlier by SSE/snapshot/outbox
    ///   without calling `App::open` (`tx.settle()`), preserving in-flight launch motion and active
    ///   tab focus.
    /// - Interrupts an orphaned server run for a cancelled/timed-out start.
    ///
    /// Returns `None` only for non-`Starts` server-chosen creates (`Write::Start` / `Create`).
    pub(crate) fn created_ack(&mut self, info: &mut SessionInfo, tx: &mut Tx) -> Option<bool> {
        let owner = Tracked::untracked(&self.queue.starts).server_of(&info.id);
        if owner != Some(crate::servers::runtime::active(self)) { return owner.map(|_| false); }
        let id = info.id.to_string();
        match self.queue.starts.step(&id, Event::CreateAck).into_iter().next() {
            Some(Effect::Promote) => {
                self.finish_promote_start(&id, Some(std::mem::take(info)), tx);
                Some(true)
            }
            Some(Effect::AbsorbCreated) => {
                let mut info = std::mem::take(info);
                if let Some(old) = self.session_untracked(&id) {
                    info.updated = info.updated.max(old.updated);
                    info.viewed = info.viewed.max(old.viewed);
                    if info.busy.is_none() {
                        info.busy = old.busy;
                    }
                    if info.idle.is_none() {
                        info.idle = old.idle;
                    }
                    if info.title.is_empty() && !old.title.is_empty() {
                        info.title.clone_from(&old.title);
                    }
                    if info.project.is_empty() && !old.project.is_empty() {
                        info.project.clone_from(&old.project);
                    }
                    if info.agent.is_empty() && !old.agent.is_empty() {
                        info.agent.clone_from(&old.agent);
                    }
                    if info.model.is_none() && old.model.is_some() {
                        info.model.clone_from(&old.model);
                    }
                }
                Some(crate::incoming::reply(self, Incoming::Info(info), tx))
            }
            Some(Effect::CancelCreated) => {
                if self.session(&id).is_none() {
                    self.sessions.insert(0, std::mem::take(info));
                }
                self.write_quiet(Write::Interrupt(id)).ok();
                Some(true)
            }
            _ => None,
        }
    }

    /// A late `Incoming::SendFailed` for a start the user already cancelled (or that timed out):
    /// the create request may have reached the server before failing, leaving an empty session
    /// behind; removing one the server never made is harmless
    /// (`packages/app/src/new-session/composer-adapter.ts:198-226`, `opencode#68093`).
    pub(crate) fn handle_cancelled_failed(&mut self, session: &str) -> bool {
        if !Tracked::untracked(&self.queue.starts).belongs_to(crate::servers::runtime::active(self), session) {
            return false;
        }
        if !Tracked::untracked(&self.queue.starts).has_pending_or_awaiting(session)
            || !self.queue.starts.take_cancelled(session)
        {
            return false;
        }
        if self.session(session).is_none() {
            let id = session.to_owned();
            self.job_async(move |srv| async move {
                srv.delete_session(&id).await.ok();
                Box::new(|_: &mut App, _: &mut Tx| {}) as crate::jobs::Apply
            });
        }
        true
    }

    fn start_effects(&mut self, id: &str, effects: Vec<Effect>, tx: &mut Tx) {
        for effect in effects {
            match effect {
                // The request isn't cut off when the phase ends: that could stop the project's
                // setup script midway. A worktree it makes after that stays, and lists.
                Effect::CreateWorktree { attempt, project, from, branch } => {
                    let (session, key) = (id.to_owned(), crate::servers::runtime::active(self).clone());
                    self.job_async(move |srv| async move {
                        let result = srv.create_worktree(&project, &from, branch.as_deref()).await.map_err(|e| e.to_string());
                        Box::new(move |s: &mut App, tx: &mut Tx| {
                            crate::servers::runtime::with_server(s, &key, |s| {
                                if let Ok(dir) = &result {
                                    opencode_kit::model::add_project_sandbox(&project, dir.clone());
                                    s.worktree_updated(&project);
                                }
                                let now = *s.clock;
                                let effects = s.queue.starts.step(&session, Event::WorktreeMade { attempt, result, now });
                                if let Some(dir) = s.queue.starts.directory(&session).map(str::to_owned) {
                                    s.set_start_directory(&session, &dir);
                                }
                                s.start_effects(&session, effects, tx);
                            });
                        }) as crate::jobs::Apply
                    });
                }
                Effect::Create { directory, held } => {
                    self.set_start_directory(id, &directory);
                    // Its row goes from Preparing to Waiting, on to the folder the session runs in.
                    self.release_prepared(&held.id, Some(directory));
                }
                Effect::Lookup => {
                    if let Source::Live { requests: Some(r), .. } = &*self.source { r.send(Request::Lookup(id.to_owned())).ok(); }
                }
                Effect::Promote | Effect::AbsorbCreated | Effect::CancelCreated => {}
                Effect::Rollback { directory, draft, held, worktree, why } => self.roll_back_start(id, directory, draft, held, worktree, why, tx),
            }
        }
    }

    fn set_start_directory(&mut self, id: &str, directory: &str) {
        if let Some(info) = self.sessions.iter_mut().find(|s| s.id == id) {
            info.directory = opencode_kit::model::intern_directory(directory);
        }
        let server = crate::servers::runtime::active(self).clone();
        if let Some(tab) = self.tabs.iter_mut().find(|t| !t.is_draft() && t.server == server && t.id == id)
            && tab.directory != directory
        {
            tab.directory.clear();
            tab.directory.push_str(directory);
            self.save_tabs();
        }
    }

    /// Where the open draft's session runs: a new worktree of its project, or its folder.
    fn start_place(&self) -> Place {
        match self.draft_project().filter(|_| self.draft_creates()) {
            Some(project) => Place::New { project: project.id.clone(), from: project.directory.clone(), branch: self.draft_base().map(str::to_owned) },
            None => Place::Existing(self.draft_dir().to_owned()),
        }
    }

    /// `Incoming::Info` / `Incoming::Sessions` for a pending start: the server has the session.
    /// Takes the server's details and reads what opening it would have.
    pub(crate) fn started(&mut self, info: SessionInfo, tx: &mut Tx) {
        if !Tracked::untracked(&self.queue.starts).belongs_to(crate::servers::runtime::active(self), &info.id) {
            return;
        }
        let id = info.id.to_string();
        self.promote_start(&id, Some(info), tx);
    }

    /// Promotes a `Start::Creating` entry once non-ack server proof shows session `id` exists
    /// (from a streamed event, a session/page/inbox/active snapshot, or outbox admission).
    pub(crate) fn promote_start(&mut self, id: &str, info: Option<SessionInfo>, tx: &mut Tx) -> bool {
        if !Tracked::untracked(&self.queue.starts).belongs_to(crate::servers::runtime::active(self), id) {
            return false;
        }
        if !matches!(self.queue.starts.step(id, Event::Created).first(), Some(Effect::Promote)) {
            return false;
        }
        self.finish_promote_start(id, info, tx);
        true
    }

    fn finish_promote_start(&mut self, id: &str, info: Option<SessionInfo>, tx: &mut Tx) {
        let had_info = info.is_some();
        let info_busy = info.as_ref().is_some_and(|i| i.busy.is_some());
        if let Some(mut info) = info {
            if let Some(old) = self.sessions.iter_mut().find(|s| s.id == id) {
                info.viewed = info.viewed.max(old.viewed);
                *old = info;
            } else {
                self.sessions.insert(0, info);
            }
            self.note_tab_titles();
        }
        if info_busy || self.has_server_turn(id) {
            self.confirm_start_turn(id);
        }
        crate::session_state::known(self, id, tx);
        if matches!(&*self.source, Source::Live { requests: Some(_), .. }) {
            if let Source::Live { requests: Some(r), .. } = &*self.source {
                if !had_info { r.send(Request::Info(id.to_owned())).ok(); }
                if !self.pages.has_pool() { r.send(Request::Session(id.to_owned())).ok(); }
            }
            self.send_inbox_request(id);
            self.list_children(id);
            self.window_opened(id);
            if let Some(dir) = self.session(id).map(|i| i.directory.clone()) {
                crate::subagents::shells::list(self, &dir);
                self.prefetch_review_vcs(&dir);
            }
            self.ensure_session_worktrees(id, false);
            crate::subagents::jobs::list(self, id);
        }
        self.read_requests(id);
        self.open_page(id, tx);
        self.tail_moves(id);
    }

    /// `Incoming::SendFailed` for a start: the session goes (the server has deleted whatever it
    /// made), and the new-session page comes back with the prompt in its composer. False when
    /// `session` no longer holds an unconfirmed start rollback.
    pub(crate) fn start_failed(&mut self, session: &str, prompt: &str, error: &opencode_kit::wire_error::WireError, tx: &mut Tx) -> bool {
        if !Tracked::untracked(&self.queue.starts).belongs_to(crate::servers::runtime::active(self), session) {
            return false;
        }
        if !Tracked::untracked(&self.queue.starts).has_rollback(session) {
            return false;
        }
        let effects = self.queue.starts.step(session, Event::Failed);
        match effects.into_iter().next() {
            Some(Effect::Rollback { directory, draft, held, worktree, .. }) => {
                let held = held.or_else(|| (!prompt.is_empty()).then(|| Held { id: prompt.to_owned() }));
                let why = Why::Failed { title: FAILED, message: crate::errors::said(self, "", error) };
                self.roll_back_start(session, directory, draft, held, worktree, why, tx);
                true
            }
            _ => false,
        }
    }

    /// `tab.rollback`: the session goes and the draft tab comes back, with its words in the
    /// composer. A worktree this start made becomes the draft's folder.
    #[allow(clippy::too_many_arguments)]
    fn roll_back_start(&mut self, session: &str, directory: String, draft: Option<String>, held: Option<Held>, worktree: bool, why: Why, tx: &mut Tx) {
        self.queue.starts.forget_launch(session);
        let directory = if worktree { directory } else { self.session(session).map(|i| i.directory.clone()).unwrap_or(directory) };
        let fallback_text = self.transcripts.get(session).and_then(|t| {
            t.messages.iter().find_map(|m| match m { Message::User { text, .. } if !text.is_empty() => Some(text.as_cow().into_owned()), _ => None })
        });
        let active_srv = crate::servers::runtime::active(self).clone();
        let on_session = matches!(&*self.route, Route::Session { server, id } if *server == active_srv && id == session);
        self.sessions.retain(|s| s.id != session);
        self.transcript_edits.remove(&mut self.transcripts, session);
        self.pages.forget(session);
        self.inboxes.remove(session);
        self.running.remove(session);
        crate::windows::peer::touch(self);
        let draft = draft.unwrap_or_else(crate::tabs::draft_id);
        // The draft's agents get their models back.
        self.composer_ext.pickers.demote_session(session, &draft);
        crate::pickers::saved::save(self, session);
        crate::pickers::saved::save(self, &draft);
        self.demote_session(&active_srv, session, &draft, &directory);
        self.forget_history(|_, id| id == session);
        let follow_up = crate::restore::draft_key(&Route::here(session.to_owned())).and_then(|key| {
            let captured = Some(self.capture_draft(&key)).filter(|d| !d.is_empty());
            self.kernel.slots.get_mut(&crate::restore::RESTORE).clear_draft_memory(&key);
            captured
        });
        if on_session {
            self.drop_shown_draft();
            *self.route = Route::Draft(draft.clone());
            // The composer swaps to the draft's words now, so the prompt below lands in them.
            self.show_draft();
            if worktree { self.set_draft_dir(directory); }
            if crate::auto_focus_composer(tx) { self.composer.focused = true; }
            tx.settle();
        }
        if let Some(sent) = held.and_then(|h| self.unsent.take(&h.id)) {
            let existing = self.capture_draft(&draft);
            if on_session && existing.is_empty() {
                self.restore_draft(sent);
                if let Some(next) = follow_up {
                    let mut combined = self.capture_draft(&draft);
                    merge_saved_drafts(&mut combined, next);
                    self.apply_draft(&draft, combined);
                }
            } else {
                self.composer_ext.attach.echoes.retain(|e| e.1 != sent.id);
                self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).remove(&sent.draft, false);
                let (quotes, secrets) = sent
                    .prompt
                    .map(|p| (p.comments, p.secrets))
                    .unwrap_or_default();
                let caret = sent.draft.text.len();
                let original = crate::rewind::SavedDraft {
                    entry: sent.draft,
                    caret,
                    files: sent.files,
                    dehydrated: Vec::new(),
                    paths: sent.paths,
                    context: Vec::new(),
                    quotes,
                };
                let mut combined = if existing.is_empty() || existing.same_words(&original) {
                    original
                } else {
                    let mut out = existing;
                    merge_saved_drafts(&mut out, original);
                    out
                };
                if let Some(next) = follow_up {
                    merge_saved_drafts(&mut combined, next);
                }
                self.apply_draft(&draft, combined);
                if !secrets.is_empty() {
                    let key = if on_session { crate::session::composer::secrets::scope_key(self) } else { format!("draft:{}\0{draft}", active_srv.as_str()) };
                    crate::session::composer::secrets::restore_for(self, key, secrets);
                }
            }
        } else if let Some(next) = follow_up {
            let mut out = self.capture_draft(&draft);
            if let Some(text) = fallback_text {
                let caret = text.len();
                let entry = opencode_ui::prompt_history::Entry { text, pills: Vec::new() };
                merge_saved_drafts(&mut out, crate::rewind::SavedDraft { entry, caret, ..Default::default() });
            }
            let merged = if out.is_empty() { next } else { merge_saved_drafts(&mut out, next); out };
            self.apply_draft(&draft, merged);
        } else if let Some(text) = fallback_text {
            let entry = opencode_ui::prompt_history::Entry { text, pills: Vec::new() };
            let caret = entry.text.len();
            if on_session {
                if self.composer.text.is_empty() && !self.composer_ext.attach.any() && !self.kernel.slots.get(&crate::quote::QUOTE).any() {
                    entry.put(&mut self.composer, caret);
                }
            } else if self.capture_draft(&draft).is_empty() {
                self.apply_draft(&draft, crate::rewind::SavedDraft { entry, caret, ..Default::default() });
            }
        }
        match why {
            Why::Quiet => {}
            Why::Failed { title, message } => crate::status_toast::fail(self, title, crate::status_toast::plain(&message)),
            Why::TimedOut { title } => crate::status_toast::fail(self, title, opencode_i18n::t!("session.new.timedOut")),
        }
    }
}

/// Merges a parked follow-up draft into a rolled-back original prompt so neither is lost.
fn merge_saved_drafts(base: &mut crate::rewind::SavedDraft, next: crate::rewind::SavedDraft) {
    match (base.entry.text.trim().is_empty(), next.entry.text.trim().is_empty()) {
        (true, false) => {
            base.entry = next.entry;
            base.caret = next.caret;
        }
        (false, false) if base.entry.text == next.entry.text => {
            for pill in next.entry.pills {
                if !base.entry.pills.contains(&pill) {
                    base.entry.pills.push(pill);
                }
            }
            base.entry.pills.sort_by_key(|(r, _)| r.start);
        }
        (false, false) => {
            const SEP: &str = "\n\n";
            let offset = base.entry.text.len() + SEP.len();
            base.entry.text.push_str(SEP);
            base.entry.text.push_str(&next.entry.text);
            base.entry.pills.extend(
                next.entry.pills.into_iter().map(|(r, id)| (r.start + offset..r.end + offset, id)),
            );
            base.caret = base.entry.text.len();
        }
        (_, true) => {}
    }
    let mut ordered = saved_files_ordered(
        std::mem::take(&mut base.files),
        std::mem::take(&mut base.dehydrated),
    );
    for item in saved_files_ordered(next.files, next.dehydrated) {
        if let Some(pos) = ordered.iter().position(|existing| same_parked_file(existing, &item)) {
            if matches!(ordered[pos], crate::restore::ParkedFile::Dehydrated(_))
                && matches!(item, crate::restore::ParkedFile::Loaded { .. })
            {
                ordered[pos] = item;
            }
        } else {
            ordered.push(item);
        }
    }
    for (slot, pf) in ordered.into_iter().enumerate() {
        match pf {
            crate::restore::ParkedFile::Loaded { attachment, .. } => base.files.push(attachment),
            crate::restore::ParkedFile::Dehydrated(stub) => base.dehydrated.push((slot, stub)),
        }
    }
    for p in next.paths {
        if !base.paths.iter().any(|x| x.path == p.path) {
            base.paths.push(p);
        }
    }
    for c in next.context {
        if !base.context.contains(&c) {
            base.context.push(c);
        }
    }
    for q in next.quotes {
        if !base.quotes.contains(&q) {
            base.quotes.push(q);
        }
    }
}

fn saved_files_ordered(
    files: Vec<opencode_kit::model::Attachment>,
    mut dehydrated: Vec<(usize, opencode_runtime::DehydratedFile)>,
) -> Vec<crate::restore::ParkedFile> {
    let mut out: Vec<crate::restore::ParkedFile> =
        files.into_iter().map(crate::restore::ParkedFile::loaded).collect();
    dehydrated.sort_by_key(|(slot, _)| *slot);
    for (slot, stub) in dehydrated {
        let idx = slot.min(out.len());
        out.insert(idx, crate::restore::ParkedFile::Dehydrated(stub));
    }
    out
}

fn same_parked_file(a: &crate::restore::ParkedFile, b: &crate::restore::ParkedFile) -> bool {
    use crate::restore::ParkedFile;
    match (a, b) {
        (ParkedFile::Loaded { attachment: x, .. }, ParkedFile::Loaded { attachment: y, .. }) => x == y,
        (ParkedFile::Dehydrated(x), ParkedFile::Dehydrated(y)) => x.blob_id == y.blob_id,
        (ParkedFile::Loaded { attachment, .. }, ParkedFile::Dehydrated(stub))
        | (ParkedFile::Dehydrated(stub), ParkedFile::Loaded { attachment, .. }) => {
            attachment.media.is_none()
                && !attachment.bytes.is_empty()
                && (stub.size == 0 || attachment.bytes.len() == stub.size)
                && opencode_storage::chunk::blob_id(&attachment.bytes) == stub.blob_id
        }
    }
}
