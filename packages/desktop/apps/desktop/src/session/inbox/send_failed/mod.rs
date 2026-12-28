//! Desktop host adapter for `opencode-feature-inbox::send_failed` (`features/inbox`).
//!
//! `Log`, `Sent`, `State`, and `Phase` remain eagerly accessible on `App::unsent` for direct
//! `O(1)` status checks. Every outbox, receipt-check, footer, and `<App as SendFailedHost>` vtable
//! dispatch is routed through `#[rune::split("inbox")]` in `crate::queue::split`.

#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod ledger;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) mod stories;

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use opencode_feature_inbox::send_failed::{SlowSend, machine};
pub use opencode_feature_inbox::send_failed::{
    Log, OutboxReadiness, Phase, Sent, State, reason,
};

use std::collections::HashMap;

use opencode_feature_inbox::send_failed::{SendFailedHost, SendResult};
use opencode_kit::async_task::AsyncQueue;
use opencode_kit::client::{PathAttachment, Prompt, Server, Write};
use opencode_kit::model::{Attachment, Inbox, Message, ModelRef, PromptComment, Transcript};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_ui::palette::Pal;
use rune::{El, TextEdit, Tx};
use session_view::composer::history::Entry;

use crate::{App, Route, Source};

const SIDECAR_URL_NS: &str = "opencode.global.dat";
const SIDECAR_URL_KEY: &str = "rune.outbox.sidecar_url";
const SIDECAR_SETTLED_PREFIX: &str = "rune.outbox.sidecar_settled:";

fn recorded_sidecar_urls() -> Vec<String> {
    match crate::storage::json(SIDECAR_URL_NS, SIDECAR_URL_KEY) {
        Some(serde_json::Value::String(s)) if !s.is_empty() => vec![s],
        Some(serde_json::Value::Array(items)) => items.into_iter()
            .filter_map(|v| match v { serde_json::Value::String(s) if !s.is_empty() => Some(s), _ => None })
            .take(2).collect(),
        _ => Vec::new(),
    }
}

fn sidecar_settled_key(canonical_base: &str) -> String { format!("{SIDECAR_SETTLED_PREFIX}{canonical_base}") }

fn is_outbox_sidecar_settled(canonical_base: &str) -> bool {
    let key = sidecar_settled_key(canonical_base);
    #[cfg(target_arch = "wasm32")]
    let raw = crate::storage::text_fresh(SIDECAR_URL_NS, &key);
    #[cfg(not(target_arch = "wasm32"))]
    let raw = crate::storage::text(SIDECAR_URL_NS, &key);
    raw.is_some_and(|v| !matches!(v.trim(), "" | "false" | "null"))
}

/// Permanently records `url`'s canonical base as settled so legacy sidecar adoption runs at most once.
pub(crate) fn mark_outbox_sidecar_settled(url: &str) {
    let base = crate::servers::runtime::canonical_outbox_base(url);
    if base.is_empty() || base == ServerKey::SIDECAR || is_outbox_sidecar_settled(&base) { return; }
    crate::storage::set(SIDECAR_URL_NS, &sidecar_settled_key(&base), "true".to_owned());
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

/// Connection-scoped outbox storage/lease key for `(active, server)`.
pub(crate) fn outbox_server_for(active: &ServerKey, server: &Server) -> Option<String> {
    let (key, sidecar_base) = crate::servers::runtime::canonical_outbox_endpoint(active, &server.base);
    if let Some(canonical_base) = sidecar_base {
        if crate::servers::local_server_disabled() { None }
        else if crate::servers::has_local_server_slot() && server.is_local() { Some(ServerKey::SIDECAR.to_owned()) }
        else { Some(format!("sidecar:{canonical_base}")) }
    } else if key.as_str().contains("://") {
        Some(key.as_str().trim_end_matches('/').to_owned())
    } else {
        Some(server.base.clone())
    }
}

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
        if matches!(result, SendResult::Failed | SendResult::Accepted)
            && let Some(sid) = rune::Tracked::untracked(&self.unsent).get(id).map(|s| s.session.clone())
        {
            if result == SendResult::Failed { crate::stop::send_failed(self, &sid, id); } else { crate::stop::note_idle_send_accepted(self, &sid, id); }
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

impl App {
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(crate) fn step_send(&mut self, id: &str, event: machine::Event) -> bool {
        opencode_feature_inbox::send_failed::step_send(self, id, event)
    }

    pub(crate) fn send_result(&self, id: &str) -> Option<SendResult> { self.unsent.get(id).and_then(Sent::result) }
    pub(crate) fn newest_send(&self, before: Option<&str>) -> Option<String> { crate::queue::split::newest_send(self, before) }
    pub fn send_failed(&mut self, id: &str, error: &WireError) -> bool { self.send_failed_in("", id, error) }

    pub(crate) fn send_failed_in(&mut self, session: &str, id: &str, error: &WireError) -> bool {
        if error.is_auth_or_redirect() { crate::reconnect::call_failed(self, error, &mut Tx::default()); }
        if self.fail_pending_exec_in(session, id, error) { return true; }
        crate::queue::split::send_failed(self, id, error)
    }

    pub fn check_sends(&mut self) { crate::queue::split::check_sends(self); }
    pub(crate) fn poll_sends(&mut self) -> bool { let c = crate::queue::split::poll_sends(self); if c { crate::windows::peer::touch(self); } c }
    pub fn judge_sends_by_page(&mut self, session: &str, messages: &[Message]) -> bool {
        let changed = crate::queue::split::judge_sends_by_page(self, session, messages);
        crate::stop::reconcile_page(self, session, messages) || changed
    }
    pub fn judge_sends_by_inbox(&mut self, session: &str, ids: &[String]) -> bool { crate::queue::split::judge_sends_by_inbox(self, session, ids) }
    pub(crate) fn admitted_send(&mut self, id: &str) -> bool { let c = self.confirm_pending_exec(id); let a = crate::queue::split::admitted_send(self, id); a || c }
    pub(crate) fn open_outbox(&mut self) { crate::queue::split::open_outbox(self); }
    pub(crate) fn listen_outbox(&self) { crate::queue::split::listen_outbox(self); }
    pub(crate) fn show_outbox(&mut self) { crate::queue::split::show_outbox(self); }
    pub(crate) fn enqueue_prepared(&mut self, sent: Sent, write: Write) -> bool { crate::queue::split::enqueue_prepared(self, sent, write) }
    pub(crate) fn release_prepared(&mut self, id: &str, directory: Option<String>) { crate::queue::split::release_prepared(self, id, directory); }
    pub(crate) fn enqueue_prompt(&mut self, sent: Sent, write: Write) -> bool { crate::queue::split::enqueue_prompt(self, sent, write) }
    pub(crate) fn tick_outbox(&mut self, tx: &mut Tx) -> bool {
        let c = crate::queue::split::tick_outbox(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] fallback::flush_wakes(self, tx);
        if c { crate::windows::peer::touch(self); } c
    }
    pub(crate) fn pump_outbox(&mut self) -> bool { crate::queue::split::pump_outbox(self) }
    pub(crate) fn restore_draft(&mut self, sent: Sent) { crate::queue::split::restore_draft(self, sent); }
    pub(crate) fn retry_restored(&mut self) -> bool {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if split::consume_restored_unjournaled(self) { return false; }
        crate::queue::split::retry_restored(self)
    }
    pub(crate) fn outbox_action(&mut self, id: &str, action: &str) { crate::queue::split::outbox_action(self, id, action); }
}

/// Split-web-only durable outbox persistence, composer fingerprinting, and fallback chrome helpers.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod fallback {
    use std::hash::{Hash, Hasher};
    use std::ops::Range;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use opencode_feature_inbox::send_failed::Sent;
    use opencode_i18n::t;
    use opencode_kit::client::{PathAttachment, Write};
    use opencode_kit::model::{self, Attachment, CommentOrigin, DiffSide, InboxChange, Message, NoticeEffect, PromptComment, Transcript};
    use opencode_runtime::ContextFile;
    use opencode_runtime::machines::send_failed::Operation;
    use opencode_ui::focus::FocusExt;
    use opencode_ui::palette::Pal;
    use opencode_ui::prompt_history::Entry;
    use opencode_ui::style::{UI_MED, UI_SMALL, dock_w};
    use opencode_ui::virtual_key::with_prefixed_key;
    use rune::{El, Tracked, Transition, Tx, WakeKey, col, row, text};
    use rustc_hash::FxHasher;
    use serde_json::Value;

    use crate::queue::{QUEUE_OPS, QueueHost, machine};
    use crate::servers::runtime::same_peer_key;
    use crate::surfaces::split::{LoadPhase, skeleton_bar};
    use crate::{App, Route};

    pub(crate) struct PersistHandle {
        pub(crate) base: String,
        pub(crate) persist_failed: Arc<AtomicBool>,
    }

    pub(crate) fn write_to_operation(w: &Write, first: bool) -> Option<Operation> {
        let op = match w {
            Write::Send { .. } => Operation::Send,
            Write::StartAs { directory, .. } => Operation::Start(directory.clone()),
            Write::StartInNewWorktree { project, from, branch, .. } => Operation::Worktree { project: project.clone(), from: from.clone(), branch: branch.clone() },
            Write::SendFromRevert { .. } => Operation::Revert,
            _ => return None,
        };
        Some(if first { op.into_first() } else { op })
    }

    /// Writes an outbox row directly through `opencode-storage` (matching `outbox.rs` and `row::build`,
    /// including atomic `clear_documents` draft handoff) without instantiating `SendFailedHost` or UI.
    pub(crate) fn persist_outbox_row(
        base: String,
        seq: i64,
        mut snapshot: Sent,
        op: Operation,
        clear_documents: Vec<(String, u64)>,
        on_done: impl FnOnce(bool) + Send + 'static,
    ) -> PersistHandle {
        let op_json = serde_json::to_string(&op).unwrap_or_else(|_| "\"Send\"".into());
        let why = snapshot.why().to_owned();
        let row_id = snapshot.id.clone();
        let server_for_build = base.clone();
        let persist_failed = Arc::new(AtomicBool::new(false));
        let p_err = Arc::clone(&persist_failed);
        let build: opencode_storage::OutboxBuild = Box::new(move || {
            snapshot.journaled = true;
            let mut put = opencode_feature_inbox::send_failed::row::build(server_for_build, snapshot);
            put.row.seq = seq;
            put.row.state = "Waiting".into();
            put.row.why = why;
            put.row.after_check = None;
            put.row.restored = false;
            put.row.operation_json = op_json;
            put.row.durable = true;
            put.clear_documents = clear_documents;
            put
        });
        let done: opencode_storage::Done = Box::new(move |res| match res {
            Ok(()) => on_done(true),
            Err(e) => {
                opencode_kernel::diag_eprintln!("opencode-rune: outbox row {row_id} not saved: {e}");
                p_err.store(true, Ordering::Release);
                on_done(false);
            }
        });
        crate::storage::with_storage(move |storage| storage.outbox().put(build, Some(done)));
        PersistHandle { base, persist_failed }
    }

    pub(crate) fn delete_outbox_row(base: String, id: String) {
        crate::storage::with_storage(move |storage| storage.outbox().delete(&base, &id, None));
    }

    /// Probes storage metadata in read-only mode so an empty outbox never downloads `inbox`.
    pub(crate) fn probe_outbox_non_empty(base: String, adopt: Vec<String>, on_done: impl FnOnce(bool) + Send + 'static) {
        crate::storage::with_storage(move |storage| {
            let outbox = storage.outbox();
            if let Some(rows) = outbox.rows(&base) {
                on_done(!rows.is_empty() || adopt.iter().any(|k| outbox.rows(k).is_some_and(|r| !r.is_empty())));
                return;
            }
            outbox.load(Some(Box::new(move || {
                crate::storage::with_storage(move |storage| {
                    let outbox = storage.outbox();
                    if let Some(rows) = outbox.rows(&base) {
                        on_done(!rows.is_empty() || adopt.iter().any(|k| outbox.rows(k).is_some_and(|r| !r.is_empty())));
                    }
                });
            })));
        });
    }

    fn hash_bytes_sample(h: &mut FxHasher, bytes: &[u8]) {
        bytes.len().hash(h);
        if bytes.len() <= 4096 {
            bytes.hash(h);
        } else {
            let mid = bytes.len() / 2;
            (&bytes[..1024], &bytes[mid - 512..mid + 512], &bytes[bytes.len() - 1024..], bytes.as_ptr() as usize).hash(h);
        }
    }

    fn hash_draft_parts(
        h: &mut FxHasher,
        text: &str,
        pills: &[(Range<usize>, String)],
        files: &[Attachment],
        paths: &[PathAttachment],
        context: &[ContextFile],
        quotes: &[PromptComment],
    ) {
        (text, pills.len()).hash(h);
        for (r, id) in pills { (r.start, r.end, id.as_str()).hash(h); }
        files.len().hash(h);
        for f in files {
            (f.mime.as_str(), f.name.as_str(), f.media.as_deref()).hash(h);
            hash_bytes_sample(h, f.bytes.as_ref());
        }
        paths.len().hash(h);
        for p in paths {
            (p.name.as_str(), p.mime.as_str(), p.path.as_str(), p.mentions.len()).hash(h);
            for m in &p.mentions { (m.start, m.end, m.text.as_str()).hash(h); }
        }
        context.len().hash(h);
        for c in context { (c.path.as_str(), c.start, c.end).hash(h); }
        quotes.len().hash(h);
        for q in quotes {
            match q {
                PromptComment::Quote(v) => (0u8, v.text.as_str(), v.comment.as_deref(), v.source.as_ref().map(Value::to_string)).hash(h),
                PromptComment::File(v) => {
                    let side = v.side.map(|d| match d { DiffSide::Deletions => 0u8, DiffSide::Additions => 1u8 });
                    let end_side = v.end_side.map(|d| match d { DiffSide::Deletions => 0u8, DiffSide::Additions => 1u8 });
                    let origin = v.origin.map(|o| match o { CommentOrigin::Review => 0u8, CommentOrigin::File => 1u8 });
                    (1u8, v.path.as_str(), v.lines, side, end_side, v.comment.as_str(), v.preview.as_deref(), origin, v.id.as_deref()).hash(h);
                }
                PromptComment::Note(v) => (
                    2u8, v.origin.as_str(), v.label.as_str(), v.title.as_deref(), v.subtitle.as_deref(),
                    v.icon.as_deref(), v.subject.as_str(), v.comment.as_str(), v.href.as_deref(),
                    v.live_subject.as_deref(), v.live_href.as_deref(),
                ).hash(h),
            }
        }
    }

    pub(crate) fn composer_fingerprint(s: &App) -> u64 {
        let mut h = FxHasher::default();
        let entry = Entry::of(Tracked::untracked(&s.composer));
        let attach = &s.composer_ext.attach;
        let live_quotes = s.kernel.slots.try_untracked(&crate::quote::QUOTE).map_or_else(Vec::new, |q| {
            (std::mem::discriminant(&q.comment), q.comment.key(), q.comment.draft().map(|d| d.text.as_str())).hash(&mut h);
            q.quotes()
        });
        hash_draft_parts(&mut h, &entry.text, &entry.pills, &attach.files, &attach.paths, &attach.context, &live_quotes);
        if let Some(menu) = s.kernel.slots.try_untracked(&crate::add_menu::ADD_MENU) { menu.shell().hash(&mut h); }
        if let Route::Session { id, .. } = Tracked::untracked(&s.route)
            && let Some(ops) = s.kernel.slots.try_untracked(&QUEUE_OPS)
            && let Some(edit) = ops.for_server(s.checkout.active_untracked()).get(id.as_str()).and_then(machine::Queue::edit)
        {
            (true, edit.id.as_str(), edit.draft.shell, edit.stash.shell).hash(&mut h);
            hash_draft_parts(&mut h, &edit.draft.entry.text, &edit.draft.entry.pills, &edit.draft.files, &edit.draft.paths, &edit.draft.context, &edit.draft.quotes);
            hash_draft_parts(&mut h, &edit.stash.entry.text, &edit.stash.entry.pills, &edit.stash.files, &edit.stash.paths, &edit.stash.context, &edit.stash.quotes);
        } else {
            false.hash(&mut h);
        }
        h.finish()
    }

    pub(crate) fn start_target_fingerprint(s: &App) -> u64 {
        let mut h = FxHasher::default();
        let creates = s.draft_creates();
        (creates, s.draft_dir(), s.composer_directory(), s.draft_base()).hash(&mut h);
        if creates && let Some(project) = s.draft_project() {
            (true, project.id.as_str(), project.directory.as_str()).hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        let (agent, model) = crate::pickers::PickerHost::picked_choice(s);
        (agent, model).hash(&mut h);
        h.finish()
    }

    fn composer_empty(s: &App) -> bool {
        s.composer.text.is_empty()
            && !s.composer_ext.attach.any()
            && s.composer_ext.attach.context.is_empty()
            && !s.has_any_draft_blobs()
            && !s.kernel.slots.get(&crate::quote::QUOTE).any()
    }

    pub(crate) fn restore_draft_lite(s: &mut App, sent: Sent) { restore_draft_with_context(s, sent, Vec::new()); }

    fn restore_draft_with_context(s: &mut App, sent: Sent, context: Vec<ContextFile>) {
        s.composer_ext.attach.echoes.retain(|e| e.1 != sent.id);
        s.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).remove(&sent.draft, false);
        if !composer_empty(s) { return; }
        let caret = sent.draft.text.len();
        sent.draft.put(&mut s.composer, caret);
        for f in sent.files { s.composer_ext.attach.add(f); }
        for p in sent.paths { s.composer_ext.attach.add_path(p); }
        s.composer_ext.attach.context.extend(context);
        if let Some(prompt) = sent.prompt {
            for quote in prompt.comments { s.kernel.slots.get_mut(&crate::quote::QUOTE).push(quote); }
        }
    }

    pub(crate) fn restore_draft_if_empty(s: &mut App, session: &str, sent: Sent, context: Vec<ContextFile>) -> bool {
        let here = matches!(Tracked::untracked(&s.route), Route::Session { server, id } if id == session && same_peer_key(server, s.checkout.active_untracked()));
        if !here || !composer_empty(s) { return false; }
        restore_draft_with_context(s, sent, context);
        true
    }

    pub(crate) fn show_failed_bubble(s: &mut App, session: &str, id: &str, text_body: &str) {
        let has_t = Tracked::untracked(&s.transcripts).contains_key(session) && !Tracked::untracked(&s.launch).cold_transcripts.contains_key(session);
        if has_t && !Tracked::untracked(&s.transcripts).get(session).is_some_and(|t| t.contains_id(id)) {
            let t = s.transcripts.entry(session.to_owned()).or_insert_with(|| Transcript::new(session.to_owned(), vec![]));
            t.messages.push(Message::User { id: id.into(), text: text_body.into() });
            t.bump_structural_rev();
        }
    }

    pub(crate) fn finish_inbox_lite(s: &mut App, sid: &str, change: InboxChange) -> bool {
        let seen: Vec<String> = match (s.inboxes.get(sid), s.transcripts.get(sid)) {
            (Some(inbox), Some(t)) => inbox.items.iter().map(|i| i.id.as_str())
                .chain(inbox.waiting_notices().map(|n| n.id.as_str()))
                .filter(|id| t.contains_id(id)).map(str::to_owned).collect(),
            _ => Vec::new(),
        };
        let delivered = {
            let Some(inbox) = s.inboxes.get_mut(sid) else { return false };
            if !seen.is_empty() {
                inbox.retain_items(|i| !seen.iter().any(|id| id == &i.id));
                inbox.settle_notices(|id| seen.iter().any(|x| x == id));
                for id in &seen { model::forget_inbox_payload(id); }
            }
            inbox.take_notice_effects()
        };
        let notices = !delivered.is_empty();
        for NoticeEffect::ToTranscript(n) in delivered {
            if let Some(t) = s.transcripts.get_mut(sid) && !t.contains_id(&n.id) { t.messages.push(Message::Notice(n)); }
        }
        match change {
            InboxChange::None => notices,
            InboxChange::Changed => true,
            InboxChange::Delivered(item) => {
                if !item.files.is_empty() { model::set_user_files(&item.id, item.files); }
                if let Some(t) = s.transcripts.get_mut(sid) && !t.contains_id(&item.id) {
                    t.messages.push(Message::User { id: item.id, text: item.text.into() });
                }
                true
            }
        }
    }

    fn action_button(p: &Pal, key: &'static str, label: &'static str, on_press: fn(&mut App, &mut Tx)) -> El {
        row().key(key).role("button").label_static(label).help(label).h(20.0).px(6.0).center().radius(4.0)
            .hover(p.hover).press(p.pressed).focus_inset(p).on_press(on_press)
            .child(text(label).font(UI_SMALL).color(p.text))
    }

    pub(crate) fn panel_el(p: &Pal, phase: LoadPhase, has_queued: bool, on_retry: fn(&mut App, &mut Tx), on_reload: fn(&mut App, &mut Tx)) -> El {
        let shell = col().key("queue").w_full().max_w(dock_w()).radius(10.0).clip_soft(0.0);
        if !has_queued { return shell.h(0.0); }
        let inner = match phase {
            LoadPhase::Failed { stale } => {
                let (status, key, label, handler) = if stale {
                    (t!("plugin.browser.failed.generic.description"), "inbox-split-reload", t!("rune.plugins.reload"), on_reload)
                } else {
                    (t!("rune.queue.changeFailed"), "inbox-split-retry", t!("common.retry"), on_retry)
                };
                row().key("queue-split-failed").role("status").label_static(status).w_full().h(33.0).px(10.0).gap(8.0).center_y()
                    .child(text(status).font(UI_SMALL).color(p.muted).grow(1.0).shrink().min_w(0.0).truncate_fade())
                    .child(action_button(p, key, label, handler))
            }
            LoadPhase::Idle | LoadPhase::Requested { .. } | LoadPhase::Initialized => row()
                .key("queue-split-loading").role("status").label_static(t!("common.loading")).w_full().h(33.0).px(10.0).center_y()
                .child(skeleton_bar(p, 160.0, 10.0, 0.55).grow(1.0).shrink().min_w(24.0)),
        };
        shell.role("list").label_static(t!("rune.queue.label")).mb(-12.0).fill(p.bg_base)
            .box_shadow(Pal::ring_in(p.border)).transition(Transition::none()).pt(6.0).pb(18.0).child(inner)
    }

    pub(crate) fn footer_el(p: &Pal, id: &str, phase: LoadPhase, sending_ok: bool, on_retry: fn(&mut App, &mut Tx), on_reload: fn(&mut App, &mut Tx)) -> Option<El> {
        match phase {
            LoadPhase::Failed { stale } => {
                let (status, key, label, handler) = if stale {
                    (t!("plugin.browser.failed.generic.description"), "inbox-footer-reload", t!("rune.plugins.reload"), on_reload)
                } else {
                    (t!("rune.send.failed"), "inbox-footer-retry", t!("common.retry"), on_retry)
                };
                Some(with_prefixed_key("send-status-", id, |k| row().key(k)).h(20.0).gap(8.0).center_y()
                    .child(text(status).font(UI_SMALL).color(p.faint)).child(action_button(p, key, label, handler)))
            }
            LoadPhase::Requested { .. } if sending_ok => Some(
                with_prefixed_key("send-status-", id, |k| row().key(k)).h(20.0).gap(8.0).center_y()
                    .child(text(t!("rune.sendFailed.sending")).font(UI_SMALL).color(p.faint)),
            ),
            _ => None,
        }
    }

    pub(crate) fn alternate_hint_fallback<H: QueueHost + 'static>(p: &Pal, room_key: &str, sm: bool, steer: bool, has_queue: bool) -> Option<El> {
        let word = if steer { t!("ui.promptInput.steer") } else { t!("ui.promptInput.queue") };
        let labels = opencode_ui::keymap::Bind::SubmitAlternate.keycaps();
        let keys = if labels.is_empty() { 0.0 } else { 6.0 + opencode_ui::keycap::chord_width(&labels, opencode_ui::keycap::Size::Sm) };
        let width = rune::text::measure(word, &[], UI_MED, None).0 + 12.0 + 10.0;
        let tier = rune::memo::layout_with(room_key, move |r| if r[2] < width { 0u8 } else if sm && r[2] >= width + keys { 2u8 } else { 1u8 })
            .unwrap_or(if sm { 2 } else { 1 });
        let shown = match tier { 0 => return None, 2 => labels, _ => Vec::new() };
        let hint = row().key("alternate-delivery").role("button").label_static(word).h(24.0).px(6.0).mr(10.0).gap(6.0)
            .center_y().radius(4.0).hover(p.hover).press(p.pressed).transition(Transition::opacity())
            .on_press(H::submit_alternate)
            .child(text(word).font(UI_MED).color(p.faint))
            .children((!shown.is_empty()).then(|| opencode_ui::keycap::chord(p, &shown, opencode_ui::keycap::Size::Sm, opencode_ui::keycap::Tone::Row)));
        Some(if has_queue {
            hint.help(word).help_keys(opencode_ui::keymap::Bind::SubmitAlternate.keycaps())
                .help_row(t!("session.queue.first")).help_keys(opencode_ui::keymap::Bind::SubmitFirst.keycaps()).help_above()
        } else if steer {
            hint.help(t!("ui.promptInput.steerHint")).help_above()
        } else {
            hint
        })
    }

    /// Even ASCII `WakeKey`s (LSB `0`) for `inbox` retry cooldown (`snd_fld0`) and gate fallback (`snd_gtw0`).
    const SEND_FAILED_LOAD_WAKE_KEY: WakeKey = WakeKey::new(0x736e_645f_666c_6430);
    const SEND_FAILED_GATE_WAKE_KEY: WakeKey = WakeKey::new(0x736e_645f_6774_7730);
    /// Deduplicates `setTimeout` retry wakes and keyed fallback `Tx` wakes for the `inbox` split slot.
    #[derive(Default)]
    pub(crate) struct WakeGate { next_gen: AtomicU64, armed_gen: AtomicU64, bits: AtomicU64, tx_armed: AtomicBool, load_armed: AtomicBool, load_bits: AtomicU64, load_servers: std::sync::Mutex<Vec<opencode_kit::servers::ServerKey>> }
    impl WakeGate {
        fn arm(&self, bits: u64) -> Option<u64> {
            if self.armed_gen.load(Ordering::Acquire) != 0 && self.bits.load(Ordering::Acquire) == bits { return None; }
            let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            if id == 0 { id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1); }
            self.bits.store(bits, Ordering::Release); self.armed_gen.store(id, Ordering::Release); Some(id)
        }
        pub(crate) fn disarm(&self) { self.armed_gen.store(0, Ordering::Release); }
        fn take_fired(&self, id: u64) -> bool { self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() }
        fn cancel_tx(&self, tx: &mut Tx) { if self.tx_armed.swap(false, Ordering::AcqRel) { tx.cancel_wake(SEND_FAILED_GATE_WAKE_KEY); } }
        fn cancel_load(&self, tx: &mut Tx) { if self.load_armed.swap(false, Ordering::AcqRel) { self.load_servers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear(); tx.cancel_wake(SEND_FAILED_LOAD_WAKE_KEY); } }
    }
    pub(crate) fn flush_wakes(s: &App, tx: &mut Tx) {
        let Some(st) = s.kernel.slots.try_untracked(&crate::queue::split::INBOX_SPLIT) else { return };
        if st.lazy.wake_gate.armed_gen.load(Ordering::Acquire) == 0 { st.lazy.wake_gate.cancel_tx(tx); }
        if st.phase == LoadPhase::Initialized { st.lazy.wake_gate.cancel_load(tx); }
    }
    pub(crate) fn sync_load_wake(s: &App, due: Option<f64>, tx: &mut Tx) {
        let Some(st) = s.kernel.slots.try_untracked(&crate::queue::split::INBOX_SPLIT) else { return };
        let (gate, active) = (&st.lazy.wake_gate, s.checkout.active_untracked());
        if let Some(until) = due.filter(|d| d.is_finite() && matches!(st.phase, LoadPhase::Failed { stale: false }) && !st.slot.is_waiting_retry()) {
            { let mut v = gate.load_servers.lock().unwrap_or_else(std::sync::PoisonError::into_inner); if !v.iter().any(|k| same_peer_key(k, active)) { v.push(active.clone()); } }
            let (bits, clock) = (until.to_bits(), tx.clock());
            if gate.load_armed.load(Ordering::Acquire) && gate.load_bits.load(Ordering::Acquire) == bits && clock.is_finite() && clock < until { return; }
            gate.load_bits.store(bits, Ordering::Release); gate.load_armed.store(true, Ordering::Release); tx.wake_at_key(SEND_FAILED_LOAD_WAKE_KEY, until); return;
        }
        if !gate.load_armed.load(Ordering::Acquire) { return; }
        let now = *s.clock;
        let done = !matches!(st.phase, LoadPhase::Failed { stale: false }) || st.slot.is_waiting_retry() || !matches!(st.lazy.retry, crate::queue::split::lazy::RetryState::Cooldown { until } if until.is_finite() && now.is_finite() && until > now);
        if done || { let mut v = gate.load_servers.lock().unwrap_or_else(std::sync::PoisonError::into_inner); v.retain(|k| !same_peer_key(k, active) && s.checkout.keys_untracked_ref().any(|p| same_peer_key(p, k))); v.is_empty() } { gate.cancel_load(tx); }
    }
    pub(crate) fn sync_wake_timer(s: &App, tx: &mut Tx) {
        let now = tx.clock();
        let Some(st) = s.kernel.slots.try_untracked(&crate::queue::split::INBOX_SPLIT) else { return };
        let gate = &st.lazy.wake_gate;
        let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite() && now.is_finite() && now < *d) else { gate.disarm(); gate.cancel_tx(tx); return };
        let (Some(window), Some(schedule)) = (web_sys::window(), st.lazy.schedule_poll.clone()) else { gate.disarm(); gate.cancel_tx(tx); return };
        let Some(id) = gate.arm(due.to_bits()) else { return };
        let (gate_cb, delay_ms, mut scheduled) = (Arc::clone(gate), ((due - now) * 1000.0).ceil().clamp(1.0, 300_000.0), false);
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Ok(tfn) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout")) && let Ok(f) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(tfn) && f.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok() { scheduled = true; return; }
            drop(resolve.call0(&wasm_bindgen::JsValue::UNDEFINED));
        });
        if !scheduled { gate.tx_armed.store(true, Ordering::Release); tx.wake_at_key(SEND_FAILED_GATE_WAKE_KEY, due); return; }
        gate.cancel_tx(tx);
        wasm_bindgen_futures::spawn_local(async move { drop(wasm_bindgen_futures::JsFuture::from(promise).await); if gate_cb.take_fired(id) { schedule(); } });
    }
}
