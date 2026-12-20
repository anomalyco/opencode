//! Desktop host adapter for `opencode-feature-inbox::send_failed` (`features/inbox`).
//!
//! `Log`, `Sent`, `State`, and `Phase` remain eagerly accessible on `App::unsent` for direct
//! `O(1)` status checks. Every outbox, receipt-check, footer, and `<App as SendFailedHost>` vtable
//! dispatch is routed through `#[rune::split("inbox")]` in `crate::queue::split`.

#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) mod stories;

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use opencode_feature_inbox::send_failed::machine;
pub use opencode_feature_inbox::send_failed::{
    AfterCheck, Log, OutboxReadiness, Phase, SLOW_SEND, SendFailedHost, SendResult, Sent,
    SlowSend, State, StorageOp, reason,
};

use std::collections::HashMap;

use opencode_kit::async_task::AsyncQueue;
use opencode_kit::client::{PathAttachment, Prompt, Server, Write};
use opencode_kit::model::{Attachment, Inbox, Message, ModelRef, PromptComment, Transcript};
use opencode_kit::wire_error::WireError;
use opencode_ui::palette::Pal;
use rune::{El, TextEdit, Tx};
use session_view::composer::history::Entry;

use crate::{App, Route, Source};

const SIDECAR_URL_NS: &str = "opencode.global.dat";
const SIDECAR_URL_KEY: &str = "rune.outbox.sidecar_url";

fn recorded_sidecar_urls() -> Vec<String> {
    let Some(val) = crate::storage::json(SIDECAR_URL_NS, SIDECAR_URL_KEY) else { return Vec::new() };
    match val {
        serde_json::Value::String(s) if !s.is_empty() => vec![s],
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|v| match v {
                serde_json::Value::String(s) if !s.is_empty() => Some(s),
                _ => None,
            })
            .take(2)
            .collect(),
        _ => Vec::new(),
    }
}

/// Temporarily lifts unresolved local outbox echoes not yet present in `incoming` out of `t`
/// so a live page merge never anchors a history gap on a local echo or appends server turns after it.
pub(crate) fn lift_unresolved_echoes(unsent: &Log, t: &mut Transcript, incoming: &[Message]) -> Vec<Message> {
    let mut lifted = Vec::new();
    let mut i = 0;
    while i < t.messages.len() {
        let mid = t.messages[i].id();
        if unsent.get(mid).is_some_and(|s| s.phase != Phase::Accepted) && !incoming.iter().any(|m| m.id() == mid) {
            lifted.push(t.messages.remove(i));
        } else {
            i += 1;
        }
    }
    if !lifted.is_empty() {
        t.bump_structural_rev();
    }
    lifted
}

/// Fingerprint of [`footer`] for timeline row memoization (`TimelineHost::user_status_version`).
pub fn footer_version(host: &App, id: &str) -> u64 { crate::queue::split::footer_version(host, id) }

/// Status line under a user prompt bubble while sending, waiting, checking delivery, or failed.
pub fn footer(host: &App, p: &Pal, id: &str) -> Option<El> { crate::queue::split::footer(host, p, id) }

impl SendFailedHost for App {
    fn unsent(&self) -> &Log { &self.unsent }
    fn unsent_untracked(&self) -> &Log { rune::Tracked::untracked(&self.unsent) }
    fn unsent_mut(&mut self) -> &mut Log { &mut self.unsent }
    fn inboxes(&self) -> &HashMap<String, Inbox> { &self.inboxes }
    fn inboxes_mut(&mut self) -> &mut HashMap<String, Inbox> { &mut self.inboxes }
    fn transcripts(&self) -> &HashMap<String, Transcript> { &self.transcripts }
    fn transcripts_mut(&mut self) -> &mut HashMap<String, Transcript> { &mut self.transcripts }

    fn remove_transcript_echo(&mut self, session: &str, id: &str) {
        let Some(pos) = rune::Tracked::untracked(&self.transcripts)
            .get(session)
            .and_then(|t| t.messages.iter().position(|m| m.id() == id))
        else {
            return;
        };
        let now_empty = self.transcript_edits.edit(&mut self.transcripts, session, |t| {
            t.messages.retain(|m| m.id() != id);
            t.bump_structural_rev();
            (Some(pos), t.messages.is_empty() && !t.has_cold())
        });
        if now_empty == Some(true) && !rune::Tracked::untracked(&self.pages).sync.live(session) {
            self.transcript_edits.remove(&mut self.transcripts, session);
            if rune::Tracked::untracked(&self.launch).cold_transcripts.contains_key(session) {
                self.launch.cold_transcripts.remove(session);
            }
        }
    }

    fn window_id(&self) -> &str { &self.window.id }
    fn peer_token(&self) -> u64 { crate::windows::peer::token(self) }
    fn active_draft_document(&self) -> Option<String> { crate::restore::draft_key(&self.route).and_then(|k| self.draft_document_of(&k)) }
    fn is_fixture(&self) -> bool { matches!(*self.source, Source::Fixture) }
    fn is_reconnect_down(&self) -> bool { crate::reconnect::down(self) }

    fn live_server(&self) -> Option<Server> {
        match &*self.source {
            Source::Live { server, .. } => Some(server.clone()),
            Source::Fixture => None,
        }
    }

    fn outbox_server(&self) -> Option<String> {
        let Source::Live { server, .. } = &*self.source else { return None };
        let is_managed_sidecar = self.checkout.active_untracked().is_sidecar()
            && crate::servers::has_local_server_slot()
            && !crate::servers::local_server_disabled()
            && server.is_local();
        Some(if is_managed_sidecar { opencode_kit::servers::ServerKey::SIDECAR.to_owned() } else { server.base.clone() })
    }

    fn outbox_sidecar_adopt(&self) -> (Vec<String>, bool) {
        if !self.checkout.active_untracked().is_sidecar()
            || !crate::servers::has_local_server_slot()
            || crate::servers::local_server_disabled()
        {
            return (Vec::new(), false);
        }
        let excluded: Vec<String> = crate::servers::list().into_iter().map(|s| s.url.trim_end_matches('/').to_owned()).collect();
        let is_excluded = |url: &str| excluded.iter().any(|e| e == url);
        let mut urls = Vec::new();
        let mut push = |raw: &str| {
            let clean = raw.trim_end_matches('/');
            if !clean.is_empty()
                && clean != opencode_kit::servers::ServerKey::SIDECAR
                && !is_excluded(clean)
                && !urls.iter().any(|u: &String| u == clean)
            {
                urls.push(clean.to_owned());
            }
        };
        if let Source::Live { server, .. } = &*self.source && server.is_local() {
            push(&server.base);
        }
        for recorded in recorded_sidecar_urls() {
            push(&recorded);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(actual) = crate::servers::sidecar::current() && actual.is_local() {
                push(&actual.base);
            }
            if let Some(svc) = opencode_kit::local_service::read_local_service() {
                push(&svc.base);
            }
        }
        (urls, !is_excluded(opencode_kit::client::DEFAULT_SERVER))
    }

    fn note_outbox_sidecar_url(&mut self, url: &str) {
        if !self.persists() { return; }
        let clean = url.trim_end_matches('/');
        if clean.is_empty()
            || clean == opencode_kit::servers::ServerKey::SIDECAR
            || crate::servers::list().iter().any(|s| s.url.trim_end_matches('/') == clean)
        {
            return;
        }
        let mut list = recorded_sidecar_urls();
        if list.first().map(String::as_str) == Some(clean) { return; }
        list.retain(|u| u != clean);
        list.insert(0, clean.to_owned());
        list.truncate(2);
        crate::storage::set_json_owned(
            SIDECAR_URL_NS,
            SIDECAR_URL_KEY,
            serde_json::Value::Array(list.into_iter().map(serde_json::Value::String).collect()),
        );
    }

    fn is_transcript_cold(&self, session: &str) -> bool { rune::Tracked::untracked(&self.launch).cold_transcripts.contains_key(session) }
    fn live_allow_send(&self) -> bool { matches!(*self.source, Source::Live { allow_send: true, .. }) }

    fn live_writer(&self) -> Option<AsyncQueue<Write>> {
        match &*self.source {
            Source::Live { writes: Some(writer), .. } => Some(writer.clone()),
            _ => None,
        }
    }

    fn write(&mut self, write: Write) -> bool { App::write(self, write) }
    fn send_write(&self, session: &str, prompt: Prompt) -> Write { App::send_write(self, session, prompt) }

    fn is_session_here(&self, session: &str) -> bool {
        matches!(
            &*self.route,
            Route::Session { server, id }
                if id == session && crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(self))
        )
    }

    fn is_session_starting(&self, session: &str) -> bool { self.queue.starts.has(session) }
    fn composer(&self) -> &TextEdit { &self.composer }
    fn composer_mut(&mut self) -> &mut TextEdit { &mut self.composer }
    fn composer_files(&self) -> &[Attachment] { &self.composer_ext.attach.files }
    fn composer_paths(&self) -> &[PathAttachment] { &self.composer_ext.attach.paths }
    fn composer_has_attachments(&self) -> bool { self.composer_ext.attach.any() || self.has_any_draft_blobs() }

    fn composer_has_context_or_uploads(&self) -> bool {
        let draft = crate::restore::draft_key(&self.route);
        let server = crate::servers::runtime::active(self);
        !self.composer_ext.attach.context.is_empty()
            || self.composer_ext.attach.has_pending_uploads_for(server, draft.as_deref())
            || self.composer_ext.attach.has_pending_reads_for(server, draft.as_deref())
    }

    fn composer_quotes(&self) -> Vec<PromptComment> { self.kernel.slots.get(&crate::quote::QUOTE).quotes() }
    fn composer_has_quotes(&self) -> bool { self.kernel.slots.get(&crate::quote::QUOTE).any() }

    fn clear_composer_attachments_and_quotes(&mut self) {
        self.composer_ext.attach.files.clear();
        self.composer_ext.attach.paths.clear();
        let _ = self.kernel.slots.get_mut(&crate::quote::QUOTE).take();
        crate::session::composer::secrets::clear_attached(self);
    }

    fn add_composer_file(&mut self, file: Attachment) { self.composer_ext.attach.add(file); }
    fn add_composer_path(&mut self, path: PathAttachment) { self.composer_ext.attach.add_path(path); }
    fn push_composer_quote(&mut self, quote: PromptComment) { self.kernel.slots.get_mut(&crate::quote::QUOTE).push(quote); }
    fn composer_secrets(&self) -> Vec<opencode_kit::model::AttachedSecret> { crate::session::composer::secrets::capture(self) }

    fn restore_composer_secrets(&mut self, session: Option<&str>, secrets: Vec<opencode_kit::model::AttachedSecret>) {
        let key = match session {
            Some(sid) => crate::session::composer::secrets::session_scope_key(crate::servers::runtime::active(self), sid),
            None => crate::session::composer::secrets::scope_key(self),
        };
        crate::session::composer::secrets::restore_for(self, key, secrets);
    }

    fn retain_echoes_without(&mut self, id: &str) { self.composer_ext.attach.echoes.retain(|e| e.1 != id); }
    fn remove_prompt_history(&mut self, entry: &Entry) { self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).remove(entry, false); }

    fn restore_inactive_draft(&mut self, session: &str, entry: Entry, files: Vec<Attachment>, paths: Vec<PathAttachment>, quotes: Vec<PromptComment>) -> bool {
        let key = crate::session::composer::secrets::session_scope_key(crate::servers::runtime::active(self), session);
        if !self.capture_draft(session).is_empty() || crate::session::composer::secrets::has_attached_for(self, &key) {
            return false;
        }
        let caret = entry.text.len();
        self.apply_draft(session, crate::rewind::SavedDraft { entry, caret, files, dehydrated: Vec::new(), paths, context: Vec::new(), quotes });
        true
    }

    fn picked_choice(&self) -> (Option<String>, Option<ModelRef>) { crate::pickers::PickerHost::picked_choice(self) }

    fn on_send_result(&mut self, id: &str, result: SendResult) {
        let active_server = self.checkout.active_untracked().clone();
        let in_flight = self.kernel.slots.try_untracked(&crate::quote::QUOTE).and_then(|q| {
            let (_, prompt) = q.comment.send()?;
            if prompt != Some(id) { return None; }
            let key = q.comment.key()?;
            let (owner_session, owner_server, detached) = q.comment.sending_owner()?;
            let item = (result == SendResult::Failed)
                .then(|| q.comment.sending_item().filter(|i| i.key == key).or_else(|| q.items.iter().find(|i| i.key == key)).cloned())
                .flatten();
            Some((key, owner_session.map(str::to_owned), owner_server.map(str::to_owned), detached, item))
        });
        let Some((key, owner_session, owner_server, detached, failed_item)) = in_flight else { return };
        if let Some(ref owner_srv) = owner_server
            && !crate::servers::runtime::same_peer_key(&opencode_kit::servers::ServerKey::new(owner_srv), &active_server)
        {
            return;
        }
        let here = !detached && owner_session.as_deref().is_none_or(|sid| self.is_session_here(sid));
        if result != SendResult::Failed {
            if !here && !detached { self.kernel.slots.get_mut(&crate::quote::QUOTE).comment.detach(); }
            crate::quote::send_result(self, id, result);
            return;
        }
        // Verify draft ownership and restore eligibility before settling so a same-ID session on
        // another server never loses the original quote or deletes its failed outbox prompt.
        let can_keep_or_restore = failed_item.is_some()
            && match owner_session.as_deref() {
                Some(session) => {
                    if !crate::queue::owns_session_draft(self, session) {
                        false
                    } else if here {
                        true
                    } else {
                        let session_exists = self.session_untracked(session).is_some()
                            || rune::Tracked::untracked(&self.tabs).iter().any(|t| {
                                !t.is_draft()
                                    && t.id == session
                                    && crate::servers::runtime::same_peer_key(&t.server, &active_server)
                            });
                        session_exists && (self.is_session_here(session) || !self.composer_holds(session))
                    }
                }
                None => here && self.active_session_id().is_none(),
            };
        if !can_keep_or_restore {
            let q = self.kernel.slots.get_mut(&crate::quote::QUOTE);
            if q.comment.send().and_then(|(_, p)| p) == Some(id) && q.comment.key() == Some(key) {
                q.comment = crate::quote::comment::Comment::Closed;
            }
            return;
        }
        let outbox_restored = self.unsent().get(id).is_some_and(|s| matches!(s.phase, Phase::Failed { restored: true, .. }));
        if !here && !detached { self.kernel.slots.get_mut(&crate::quote::QUOTE).comment.detach(); }
        crate::quote::send_result(self, id, result);
        let Some(item) = failed_item else { return };
        let still_held = self.kernel.slots.try_untracked(&crate::quote::QUOTE).is_some_and(|q| q.items.iter().any(|i| i.key == key));
        if still_held {
            if outbox_restored {
                let q = self.kernel.slots.get_mut(&crate::quote::QUOTE);
                if let Some(pos) = q.items.iter().position(|i| i.key != key && i.comment == item.comment) {
                    q.items.remove(pos);
                }
            }
            return;
        }
        let Some(session) = owner_session else { return };
        if self.is_session_here(&session) {
            let q = self.kernel.slots.get_mut(&crate::quote::QUOTE);
            if !q.items.iter().any(|i| i.comment == item.comment) { q.push_from(item.comment, item.source); }
        } else if !self.composer_holds(&session) {
            let r = self.kernel.slots.get_mut(&crate::restore::RESTORE);
            let parked = r.parked.entry(session.clone()).or_default();
            if !parked.quotes.contains(&item.comment) {
                parked.quotes.push(item.comment);
                if !session.starts_with("draft_") && r.draft_owner(&session).is_none() {
                    r.set_draft_owner(session, active_server);
                }
                r.note_parked_drafts_changed();
            }
        }
    }

    fn is_session_busy(&self, session: &str) -> bool { self.busy(session) }
    fn is_queue_busy(&self, session: &str) -> bool { crate::queue::QueueHost::queue_ops(self).get(session).is_some_and(crate::queue::machine::Queue::busy) }
    fn on_admitted_first(&mut self, session: &str, id: &str, after: Vec<String>, force: bool) { self.first_queued(session, id, after, force); }
}

impl App {
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(crate) fn step_send(&mut self, id: &str, event: machine::Event) -> bool {
        opencode_feature_inbox::send_failed::step_send(self, id, event)
    }

    pub(crate) fn send_result(&self, id: &str) -> Option<SendResult> { self.unsent.get(id).and_then(Sent::result) }
    pub(crate) fn newest_send(&self, before: Option<&str>) -> Option<String> { crate::queue::split::newest_send(self, before) }
    pub fn send_failed(&mut self, id: &str, error: &WireError) -> bool { self.send_failed_in("", id, error) }

    pub(crate) fn send_failed_in(&mut self, session: &str, id: &str, error: &WireError) -> bool {
        if error.is_auth_or_redirect() {
            crate::reconnect::call_failed(self, error, &mut Tx::default());
        }
        if self.fail_pending_exec_in(session, id, error) {
            return true;
        }
        crate::queue::split::send_failed(self, id, error)
    }

    pub fn check_sends(&mut self) { crate::queue::split::check_sends(self); }

    pub(crate) fn poll_sends(&mut self) -> bool {
        let changed = crate::queue::split::poll_sends(self);
        if changed { crate::windows::peer::touch(self); }
        changed
    }

    pub fn judge_sends_by_page(&mut self, session: &str, messages: &[Message]) -> bool { crate::queue::split::judge_sends_by_page(self, session, messages) }
    pub fn judge_sends_by_inbox(&mut self, session: &str, ids: &[String]) -> bool { crate::queue::split::judge_sends_by_inbox(self, session, ids) }

    pub(crate) fn admitted_send(&mut self, id: &str) -> bool {
        let confirmed = self.confirm_pending_exec(id);
        let admitted = crate::queue::split::admitted_send(self, id);
        admitted || confirmed
    }

    pub(crate) fn open_outbox(&mut self) { crate::queue::split::open_outbox(self); }
    pub(crate) fn listen_outbox(&self) { crate::queue::split::listen_outbox(self); }
    pub(crate) fn show_outbox(&mut self) { crate::queue::split::show_outbox(self); }
    pub(crate) fn enqueue_prepared(&mut self, sent: Sent, write: Write) -> bool { crate::queue::split::enqueue_prepared(self, sent, write) }
    pub(crate) fn release_prepared(&mut self, id: &str, directory: Option<String>) { crate::queue::split::release_prepared(self, id, directory); }
    pub(crate) fn enqueue_prompt(&mut self, sent: Sent, write: Write) -> bool { crate::queue::split::enqueue_prompt(self, sent, write) }

    pub(crate) fn tick_outbox(&mut self, tx: &mut Tx) -> bool {
        let changed = crate::queue::split::tick_outbox(self, tx);
        if changed { crate::windows::peer::touch(self); }
        changed
    }

    pub(crate) fn pump_outbox(&mut self) -> bool { crate::queue::split::pump_outbox(self) }
    pub(crate) fn restore_draft(&mut self, sent: Sent) { crate::queue::split::restore_draft(self, sent); }
    pub(crate) fn retry_restored(&mut self) -> bool { crate::queue::split::retry_restored(self) }
    pub(crate) fn outbox_action(&mut self, id: &str, action: &str) { crate::queue::split::outbox_action(self, id, action); }
}
