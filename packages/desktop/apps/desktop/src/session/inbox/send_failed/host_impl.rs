//! `SendFailedHost` implementation for `App`.
//!
//! Coercions from `&App` / `&mut App` to `dyn SendFailedHost` live exclusively inside
//! `#[rune::split("inbox_send_failed")]` (or unsplit `wasm32` startup) via [`super::outbox_split`]
//! so the `<App as SendFailedHost>` vtable stays out of `main.wasm`, `inbox.wasm`, and
//! `shared.wasm`.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use opencode_feature_inbox::send_failed::{SendFailedHost, SendResult};
use opencode_kit::async_task::AsyncQueue;
use opencode_kit::client::{PathAttachment, Prompt, Server, Write};
use opencode_kit::model::{Attachment, Inbox, ModelRef, PromptComment, Transcript};
use opencode_kit::servers::ServerKey;
use rune::TextEdit;
use session_view::composer::history::Entry;

use super::{
    Log, Phase, SIDECAR_URL_KEY, SIDECAR_URL_NS, is_outbox_sidecar_settled,
    mark_outbox_sidecar_settled, outbox_server_for, recorded_sidecar_urls,
};
use crate::{App, Route, Source};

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
        outbox_server_for(self.checkout.active_untracked(), server)
    }

    fn outbox_sidecar_adopt(&self) -> (Vec<String>, bool) {
        let Source::Live { server, .. } = &*self.source else { return (Vec::new(), false) };
        let (active, sidecar_base) = crate::servers::runtime::canonical_outbox_endpoint(self.checkout.active_untracked(), &server.base);
        let Some(canonical) = sidecar_base else {
            if !active.as_str().contains("://") { return (Vec::new(), false); }
            let (target, raw) = (active.as_str().trim_end_matches('/'), server.base.trim_end_matches('/'));
            let (mut urls, _) = crate::servers::runtime::same_auth_saved_urls(server);
            if !raw.is_empty() && crate::servers::runtime::same_endpoint_base(raw, target) && !urls.iter().any(|u| u == raw) { urls.push(raw.to_owned()); }
            urls.retain(|u| u != target && u != ServerKey::SIDECAR);
            return (urls, false);
        };
        if crate::servers::local_server_disabled() { return (Vec::new(), false); }
        if !crate::servers::has_local_server_slot() || !server.is_local() {
            if canonical.is_empty() || canonical == ServerKey::SIDECAR || is_outbox_sidecar_settled(&canonical) { return (Vec::new(), false); }
            let (saved, conflict) = crate::servers::runtime::same_auth_saved_urls(server);
            if conflict { if self.persists() { mark_outbox_sidecar_settled(&canonical); } return (Vec::new(), false); }
            let mut urls = Vec::new();
            for raw in [server.base.as_str(), canonical.as_str()].into_iter().chain(saved.iter().map(String::as_str)) {
                let clean = raw.trim_end_matches('/');
                if !clean.is_empty() && clean != ServerKey::SIDECAR && !urls.iter().any(|u| u == clean) { urls.push(clean.to_owned()); }
            }
            return (urls, false);
        }
        let excluded: Vec<String> = crate::servers::list().into_iter().map(|s| s.url.trim_end_matches('/').to_owned()).collect();
        let is_excluded = |url: &str| excluded.iter().any(|e| e == url);
        let mut urls = Vec::new();
        let mut push = |raw: &str| {
            let clean = raw.trim_end_matches('/');
            if !clean.is_empty() && clean != ServerKey::SIDECAR && !is_excluded(clean) && !urls.iter().any(|u: &String| u == clean) {
                urls.push(clean.to_owned());
            }
        };
        push(&server.base);
        for recorded in recorded_sidecar_urls() { push(&recorded); }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(actual) = crate::servers::sidecar::current() && actual.is_local() { push(&actual.base); }
            if let Some(svc) = opencode_kit::local_service::read_local_service() { push(&svc.base); }
        }
        (urls, !is_excluded(opencode_kit::client::DEFAULT_SERVER))
    }

    fn note_outbox_sidecar_url(&mut self, url: &str) {
        if !self.persists() { return; }
        if let Some(base) = url.strip_prefix("sidecar:") { mark_outbox_sidecar_settled(base); return; }
        let clean = url.trim_end_matches('/');
        if clean.is_empty() || clean == ServerKey::SIDECAR || crate::servers::list().iter().any(|s| s.url.trim_end_matches('/') == clean) { return; }
        let mut list = recorded_sidecar_urls();
        if list.first().map(String::as_str) == Some(clean) { return; }
        list.retain(|u| u != clean);
        list.insert(0, clean.to_owned());
        list.truncate(2);
        crate::storage::set_json_owned(SIDECAR_URL_NS, SIDECAR_URL_KEY, serde_json::Value::Array(list.into_iter().map(serde_json::Value::String).collect()));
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
    }

    fn add_composer_file(&mut self, file: Attachment) { self.composer_ext.attach.add(file); }
    fn add_composer_path(&mut self, path: PathAttachment) { self.composer_ext.attach.add_path(path); }
    fn push_composer_quote(&mut self, quote: PromptComment) { self.kernel.slots.get_mut(&crate::quote::QUOTE).push(quote); }
    fn retain_echoes_without(&mut self, id: &str) { self.composer_ext.attach.echoes.retain(|e| e.1 != id); }
    fn remove_prompt_history(&mut self, entry: &Entry) { self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).remove(entry, false); }

    fn restore_inactive_draft(&mut self, session: &str, entry: Entry, files: Vec<Attachment>, paths: Vec<PathAttachment>, quotes: Vec<PromptComment>) {
        if self.capture_draft(session).is_empty() {
            let caret = entry.text.len();
            self.apply_draft(session, crate::rewind::SavedDraft { entry, caret, files, dehydrated: Vec::new(), paths, context: Vec::new(), quotes });
        }
    }

    fn picked_choice(&self) -> (Option<String>, Option<ModelRef>) { crate::pickers::PickerHost::picked_choice(self) }

    fn on_send_result(&mut self, id: &str, result: SendResult) {
        if result == SendResult::Failed && let Some(sid) = rune::Tracked::untracked(&self.unsent).get(id).map(|s| s.session.clone()) {
            crate::stop::send_failed(self, &sid, id);
        }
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
                if let Some(pos) = q.items.iter().position(|i| i.key != key && i.comment == item.comment) { q.items.remove(pos); }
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
