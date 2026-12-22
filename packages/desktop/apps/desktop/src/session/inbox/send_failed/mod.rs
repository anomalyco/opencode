//! Desktop host adapter for `opencode-feature-inbox::send_failed` (`features/inbox`).
//!
//! `Log`, `Sent`, `State`, and `Phase` remain eagerly accessible on `App::unsent` for direct
//! `O(1)` status checks. Every outbox, receipt-check, and `<App as SendFailedHost>` vtable
//! dispatch is routed through `#[rune::split("inbox_send_failed")]` in [`outbox_split`]; status
//! footers dispatch through `crate::queue::split::footer` (`inbox_ui`).

#![deny(unsafe_code)]

mod host_impl;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod ledger;
pub(crate) mod outbox_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) mod stories;

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use opencode_feature_inbox::send_failed::{SlowSend, machine};
pub use opencode_feature_inbox::send_failed::{
    Log, OutboxReadiness, Phase, Sent, State, reason,
};

use opencode_feature_inbox::send_failed::SendResult;
use opencode_kit::client::{Server, Write};
use opencode_kit::model::{Message, Transcript};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_ui::palette::Pal;
use rune::{El, Tx};

use crate::App;

pub(super) const SIDECAR_URL_NS: &str = "opencode.global.dat";
pub(super) const SIDECAR_URL_KEY: &str = "rune.outbox.sidecar_url";
const SIDECAR_SETTLED_PREFIX: &str = "rune.outbox.sidecar_settled:";

pub(super) fn recorded_sidecar_urls() -> Vec<String> {
    match crate::storage::json(SIDECAR_URL_NS, SIDECAR_URL_KEY) {
        Some(serde_json::Value::String(s)) if !s.is_empty() => vec![s],
        Some(serde_json::Value::Array(items)) => items.into_iter()
            .filter_map(|v| match v { serde_json::Value::String(s) if !s.is_empty() => Some(s), _ => None })
            .take(2).collect(),
        _ => Vec::new(),
    }
}

fn sidecar_settled_key(canonical_base: &str) -> String { format!("{SIDECAR_SETTLED_PREFIX}{canonical_base}") }

pub(super) fn is_outbox_sidecar_settled(canonical_base: &str) -> bool {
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
pub fn footer_version(host: &App, id: &str) -> u64 { outbox_split::footer_version(host, id) }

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

impl App {
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(crate) fn step_send(&mut self, id: &str, event: machine::Event) -> bool {
        opencode_feature_inbox::send_failed::step_send(self, id, event)
    }

    pub(crate) fn send_result(&self, id: &str) -> Option<SendResult> { self.unsent.get(id).and_then(Sent::result) }
    pub(crate) fn newest_send(&self, before: Option<&str>) -> Option<String> { outbox_split::newest_send(self, before) }
    pub fn send_failed(&mut self, id: &str, error: &WireError) -> bool { self.send_failed_in("", id, error) }

    pub(crate) fn send_failed_in(&mut self, session: &str, id: &str, error: &WireError) -> bool {
        if error.is_auth_or_redirect() { crate::reconnect::call_failed(self, error, &mut Tx::default()); }
        if self.fail_pending_exec_in(session, id, error) { return true; }
        outbox_split::send_failed(self, id, error)
    }

    pub fn check_sends(&mut self) { outbox_split::check_sends(self); }
    pub(crate) fn poll_sends(&mut self) -> bool { let c = outbox_split::poll_sends(self); if c { crate::windows::peer::touch(self); } c }
    pub fn judge_sends_by_page(&mut self, session: &str, messages: &[Message]) -> bool { outbox_split::judge_sends_by_page(self, session, messages) }
    pub fn judge_sends_by_inbox(&mut self, session: &str, ids: &[String]) -> bool { outbox_split::judge_sends_by_inbox(self, session, ids) }
    pub(crate) fn admitted_send(&mut self, id: &str) -> bool { let c = self.confirm_pending_exec(id); let a = outbox_split::admitted_send(self, id); a || c }
    pub(crate) fn open_outbox(&mut self) { outbox_split::open_outbox(self); }
    pub(crate) fn listen_outbox(&self) { outbox_split::listen_outbox(self); }
    pub(crate) fn show_outbox(&mut self) { outbox_split::show_outbox(self); }
    pub(crate) fn enqueue_prepared(&mut self, sent: Sent, write: Write) -> bool { outbox_split::enqueue_prepared(self, sent, write) }
    pub(crate) fn release_prepared(&mut self, id: &str, directory: Option<String>) { outbox_split::release_prepared(self, id, directory); }
    pub(crate) fn enqueue_prompt(&mut self, sent: Sent, write: Write) -> bool { outbox_split::enqueue_prompt(self, sent, write) }
    pub(crate) fn tick_outbox(&mut self, tx: &mut Tx) -> bool {
        let c = outbox_split::tick_outbox(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] fallback::flush_wakes(self, tx);
        if c { crate::windows::peer::touch(self); } c
    }
    pub(crate) fn pump_outbox(&mut self) -> bool { outbox_split::pump_outbox(self) }
    pub(crate) fn restore_draft(&mut self, sent: Sent) { outbox_split::restore_draft(self, sent); }
    pub(crate) fn retry_restored(&mut self) -> bool {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if split::consume_restored_unjournaled(self) { return false; }
        outbox_split::retry_restored(self)
    }
    pub(crate) fn outbox_action(&mut self, id: &str, action: &str) { outbox_split::outbox_action(self, id, action); }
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

    /// Even ASCII `WakeKey`s (LSB `0`) for `inbox_send_failed` retry cooldown (`snd_fld0`) and `inbox` gate fallback (`snd_gtw0`).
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
        if st.outbox.phase == LoadPhase::Initialized { st.lazy.wake_gate.cancel_load(tx); }
    }
    pub(crate) fn sync_load_wake(s: &App, due: Option<f64>, tx: &mut Tx) {
        let Some(st) = s.kernel.slots.try_untracked(&crate::queue::split::INBOX_SPLIT) else { return };
        let (gate, active) = (&st.lazy.wake_gate, s.checkout.active_untracked());
        if let Some(until) = due.filter(|d| d.is_finite() && matches!(st.outbox.phase, LoadPhase::Failed { stale: false }) && !st.outbox.slot.is_waiting_retry()) {
            { let mut v = gate.load_servers.lock().unwrap_or_else(std::sync::PoisonError::into_inner); if !v.iter().any(|k| same_peer_key(k, active)) { v.push(active.clone()); } }
            let (bits, clock) = (until.to_bits(), tx.clock());
            if gate.load_armed.load(Ordering::Acquire) && gate.load_bits.load(Ordering::Acquire) == bits && clock.is_finite() && clock < until { return; }
            gate.load_bits.store(bits, Ordering::Release); gate.load_armed.store(true, Ordering::Release); tx.wake_at_key(SEND_FAILED_LOAD_WAKE_KEY, until); return;
        }
        if !gate.load_armed.load(Ordering::Acquire) { return; }
        let now = *s.clock;
        let done = !matches!(st.outbox.phase, LoadPhase::Failed { stale: false }) || st.outbox.slot.is_waiting_retry() || !matches!(st.outbox.retry, crate::send_failed::outbox_split::RetryState::Cooldown { until } if until.is_finite() && now.is_finite() && until > now);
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
