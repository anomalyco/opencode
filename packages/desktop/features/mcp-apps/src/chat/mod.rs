//! Host-side support for MCP Apps `ui/message` and `ui/update-model-context`.
//!
//! Stored in its own `Slot<McpAppChat>` (separate from `McpApps`) so composer chips and the
//! confirmation modal subscribe only to chat/context changes, never to view loads or resizes.

mod consent;
mod parse;
mod view;

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use opencode_i18n::t;
use opencode_kit::client::{Prepared, message_id};
use opencode_kit::model::Delivery;
use opencode_kit::prompt::{FileInput, Prompt};
use opencode_kit::quote::{NoteComment, PromptComment};
use opencode_kit::servers::ServerKey;
use rune::{Key, KeyEvent, Tx, Waker};
use rustc_hash::FxHashSet;
use serde_json::{Value, json};

use super::host::McpAppsHost;
use super::protocol::{RpcId, rpc_error, rpc_result};
use super::server::McpAppHttpServer;
use super::state::ViewKey;
use consent::{ConsentEffect, ConsentEvent, ConsentState, PendingMessage, PurgeScope, step_consent};
use parse::{escape_attr, parse_message, parse_model_context, push_escaped_body, strip_bidi};

pub use view::{composer_chips, render_dialog};

/// Overlay identifier registered on `ACTION_DIALOG` for `ui/message` consent.
pub const OVERLAY_ID: &str = "dialog.mcp_app_message";

const MAX_TOTAL_CONTEXT_BYTES: usize = 512 * 1024;
const MAX_PENDING_CONTEXTS: usize = 64;
const MAX_ALLOWED_SERVERS: usize = 128;
const MAX_INFLIGHT_SENDS: usize = 8;
pub(super) const CANCEL_KEY: &str = "mcp-app-msg-cancel";

/// Latest pending `ui/update-model-context` snapshot retained for one view.
#[derive(Clone, Debug)]
pub struct PendingContext {
    pub(super) mcp_server: String,
    pub(super) resource_uri: String,
    pub(super) body: String,
    pub(super) summary: String,
    seq: u64,
    hash: u64,
}

impl PendingContext {
    fn byte_len(&self) -> usize {
        self.mcp_server.len() + self.resource_uri.len() + self.body.len() + self.summary.len()
    }
}

/// A pending context taken for an outgoing prompt; returned via [`restore_session_contexts`] on failure.
#[derive(Clone, Debug)]
pub struct TakenContext {
    key: ViewKey,
    entry: PendingContext,
}

enum SendOutcome {
    Ok,
    Failed { mcp_server: String, error: String, taken: Vec<TakenContext> },
}

/// Process-window state slot for MCP App pending model contexts and `ui/message` consent.
pub struct McpAppChat {
    contexts: HashMap<ViewKey, PendingContext>,
    context_bytes: usize,
    next_seq: u64,
    context_rev: u64,
    allowed: FxHashSet<(ServerKey, String, String)>,
    consent: ConsentState,
    next_attempt: u64,
    send_tx: mpsc::Sender<SendOutcome>,
    send_rx: mpsc::Receiver<SendOutcome>,
    send_ready: Arc<AtomicUsize>,
    inflight_sends: usize,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for McpAppChat {
    fn default() -> Self {
        let (send_tx, send_rx) = mpsc::channel();
        Self {
            contexts: HashMap::new(),
            context_bytes: 0,
            next_seq: 1,
            context_rev: 0,
            allowed: FxHashSet::default(),
            consent: ConsentState::Idle,
            next_attempt: 1,
            send_tx,
            send_rx,
            send_ready: Arc::new(AtomicUsize::new(0)),
            inflight_sends: 0,
            waker: None,
        }
    }
}

impl McpAppChat {
    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(Arc::new(move || waker()));
    }

    pub fn is_asking(&self) -> bool {
        matches!(self.consent, ConsentState::Asking { .. })
    }

    pub fn has_any_context(&self) -> bool {
        !self.contexts.is_empty()
    }

    /// Returns `0` when `(server, session)` has no pending context, else a non-zero revision stamp.
    pub fn context_stamp(&self, server: &ServerKey, session: &str) -> u64 {
        if self.contexts.is_empty() {
            return 0;
        }
        let mut h = DefaultHasher::new();
        let mut count = 0usize;
        for (k, v) in &self.contexts {
            if k.server == *server && k.session == session {
                count += 1;
                (v.seq, v.hash).hash(&mut h);
            }
        }
        if count == 0 {
            return 0;
        }
        (count, self.context_rev).hash(&mut h);
        h.finish().max(1)
    }

    fn bump_context_rev(&mut self) {
        self.context_rev = self.context_rev.wrapping_add(1).max(1);
    }

    fn insert_context(&mut self, key: ViewKey, entry: PendingContext) {
        let added = entry.byte_len();
        if let Some(prev) = self.contexts.insert(key.clone(), entry) {
            self.context_bytes = self.context_bytes.saturating_sub(prev.byte_len());
        }
        self.context_bytes = self.context_bytes.saturating_add(added);
        while self.contexts.len() > MAX_PENDING_CONTEXTS
            || (self.context_bytes > MAX_TOTAL_CONTEXT_BYTES && self.contexts.len() > 1)
        {
            let Some(oldest) = self
                .contexts
                .iter()
                .filter(|(k, _)| **k != key)
                .min_by_key(|(_, v)| v.seq)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = self.contexts.remove(&oldest) {
                self.context_bytes = self.context_bytes.saturating_sub(evicted.byte_len());
            }
        }
        self.bump_context_rev();
    }

    fn remove_context(&mut self, key: &ViewKey) -> bool {
        let Some(prev) = self.contexts.remove(key) else { return false };
        self.context_bytes = self.context_bytes.saturating_sub(prev.byte_len());
        self.bump_context_rev();
        true
    }

    fn retain_contexts(&mut self, mut keep: impl FnMut(&ViewKey) -> bool) {
        let before = self.contexts.len();
        let mut bytes = self.context_bytes;
        self.contexts.retain(|k, v| {
            let stay = keep(k);
            if !stay {
                bytes = bytes.saturating_sub(v.byte_len());
            }
            stay
        });
        if self.contexts.len() != before {
            self.context_bytes = bytes;
            self.bump_context_rev();
        }
    }

    pub(super) fn session_contexts(&self, server: &ServerKey, session: &str) -> Vec<(&ViewKey, &PendingContext)> {
        let mut list: Vec<_> = self
            .contexts
            .iter()
            .filter(|(k, _)| k.server == *server && k.session == session)
            .collect();
        list.sort_unstable_by_key(|(k, v)| (v.seq, k.tab_id.as_str()));
        list
    }

    #[cfg(feature = "perf-monitor")]
    pub fn estimated_bytes(&self) -> usize {
        use std::mem::size_of;
        let mut total = self
            .contexts
            .capacity()
            .saturating_mul(size_of::<(ViewKey, PendingContext)>() + 1)
            .saturating_add(self.context_bytes)
            .saturating_add(
                self.allowed.capacity().saturating_mul(size_of::<(ServerKey, String, String)>() + 1),
            );
        for k in self.contexts.keys() {
            total = total.saturating_add(k.session.capacity()).saturating_add(k.tab_id.capacity());
        }
        for (_, sid, srv) in &self.allowed {
            total = total.saturating_add(sid.capacity()).saturating_add(srv.capacity());
        }
        if let ConsentState::Asking { current, queued } = &self.consent {
            total = total
                .saturating_add(current.estimated_bytes())
                .saturating_add(queued.capacity().saturating_mul(size_of::<PendingMessage>()));
            for q in queued {
                total = total.saturating_add(q.estimated_bytes());
            }
        }
        total
    }
}

pub(super) fn has_pending_outcomes(host: &dyn McpAppsHost) -> bool {
    host.try_mcp_app_chat_untracked().is_some_and(|c| c.send_ready.load(Ordering::Acquire) > 0)
}

pub(super) fn drain_send_outcomes(host: &mut dyn McpAppsHost, tx: &mut Tx) -> bool {
    let outcomes: Vec<SendOutcome> = {
        let Some(chat) = host.try_mcp_app_chat_untracked() else { return false };
        if chat.send_ready.load(Ordering::Acquire) == 0 {
            return false;
        }
        let mut out = Vec::new();
        while let Ok(item) = chat.send_rx.try_recv() {
            out.push(item);
        }
        if !out.is_empty() {
            chat.send_ready.fetch_sub(out.len(), Ordering::AcqRel);
        }
        out
    };
    if outcomes.is_empty() {
        return false;
    }
    let mut changed = false;
    for outcome in outcomes {
        {
            let chat = host.mcp_app_chat_mut();
            chat.inflight_sends = chat.inflight_sends.saturating_sub(1);
        }
        if let SendOutcome::Failed { mcp_server, error, taken } = outcome {
            restore_session_contexts(host, taken);
            host.toast(t!("rune.mcpApp.message.failed", server = mcp_server.as_str()), error);
            changed = true;
        }
    }
    if changed {
        tx.instant();
    }
    changed
}

fn view_origin(host: &dyn McpAppsHost, key: &ViewKey) -> Option<(String, String)> {
    let entry = host.mcp_apps_untracked().entries.get(key)?;
    Some((entry.call.server.clone(), entry.call.resource_uri.clone()))
}

/// Handles `ui/update-model-context`. Returns `true` when composer-visible state changed.
pub(super) fn handle_update_model_context(
    host: &mut dyn McpAppsHost,
    key: &ViewKey,
    token: &str,
    id: &RpcId,
    params: Option<&Value>,
    srv: &McpAppHttpServer,
) -> bool {
    let Some((mcp_server, resource_uri)) = view_origin(host, key) else {
        srv.push_rpc(token, &rpc_error(id, -32000, "View is no longer active"));
        return false;
    };
    let parsed = match parse_model_context(params) {
        Ok(p) => p,
        Err(msg) => {
            srv.push_rpc(token, &rpc_error(id, -32602, msg));
            return false;
        }
    };
    let changed = match parsed {
        None => {
            host.mcp_app_chat_untracked().contexts.contains_key(key)
                && host.mcp_app_chat_mut().remove_context(key)
        }
        Some(ctx) => {
            let same = host
                .mcp_app_chat_untracked()
                .contexts
                .get(key)
                .is_some_and(|prev| prev.hash == ctx.hash && prev.body == ctx.body);
            if same {
                false
            } else {
                let chat = host.mcp_app_chat_mut();
                let seq = chat.next_seq;
                chat.next_seq = chat.next_seq.wrapping_add(1).max(1);
                chat.insert_context(
                    key.clone(),
                    PendingContext { mcp_server, resource_uri, body: ctx.body, summary: ctx.summary, seq, hash: ctx.hash },
                );
                true
            }
        }
    };
    srv.push_rpc(token, &rpc_result(id, json!({})));
    changed
}

/// Handles `ui/message`. Returns `true` when UI state changed.
pub(super) fn handle_message(
    host: &mut dyn McpAppsHost,
    key: &ViewKey,
    token: &str,
    id: &RpcId,
    params: Option<&Value>,
    srv: &McpAppHttpServer,
    tx: &mut Tx,
) -> bool {
    let Some((mcp_server, resource_uri)) = view_origin(host, key) else {
        srv.push_rpc(token, &rpc_result(id, json!({ "isError": true })));
        return false;
    };
    let parsed = match parse_message(params) {
        Ok(p) => p,
        Err(msg) => {
            srv.push_rpc(token, &rpc_error(id, -32602, msg));
            return false;
        }
    };
    if !host.can_send_to(&key.server) || host.live_server_for_key(&key.server).is_none() {
        srv.push_rpc(token, &rpc_result(id, json!({ "isError": true })));
        return false;
    }
    let allowed = host
        .mcp_app_chat_untracked()
        .allowed
        .contains(&(key.server.clone(), key.session.clone(), mcp_server.clone()));
    let attempt = {
        let chat = host.mcp_app_chat_mut();
        let a = chat.next_attempt;
        chat.next_attempt = chat.next_attempt.wrapping_add(1).max(1);
        a
    };
    let msg = Box::new(PendingMessage {
        attempt,
        key: key.clone(),
        token: token.to_owned(),
        id: id.clone(),
        mcp_server,
        resource_uri,
        text: parsed.text,
        images: parsed.images,
    });
    if allowed {
        return dispatch_send(host, *msg);
    }
    let effects = step_consent(&mut host.mcp_app_chat_mut().consent, ConsentEvent::Request(msg));
    let opened = effects.iter().any(|e| matches!(e, ConsentEffect::FocusCancel));
    run_effects(host, effects, Some(tx));
    if opened {
        tx.animated();
    }
    opened
}

fn run_effects(host: &mut dyn McpAppsHost, effects: Vec<ConsentEffect>, mut tx: Option<&mut Tx>) {
    for effect in effects {
        match effect {
            ConsentEffect::FocusCancel => {
                if let Some(tx) = tx.as_deref_mut() {
                    tx.focus(CANCEL_KEY, false);
                }
            }
            ConsentEffect::Reject { token, id } => {
                if let Some(srv) = McpAppHttpServer::try_global() {
                    srv.push_rpc(&token, &rpc_result(&id, json!({ "isError": true })));
                }
            }
            ConsentEffect::Send { msg, allow_session } => {
                if allow_session {
                    let chat = host.mcp_app_chat_mut();
                    if chat.allowed.len() < MAX_ALLOWED_SERVERS {
                        chat.allowed.insert((msg.key.server.clone(), msg.key.session.clone(), msg.mcp_server.clone()));
                    }
                }
                dispatch_send(host, *msg);
            }
        }
    }
}

fn dispatch_send(host: &mut dyn McpAppsHost, msg: PendingMessage) -> bool {
    let Some(srv) = McpAppHttpServer::try_global() else { return false };
    let client = host.can_send_to(&msg.key.server).then(|| host.live_server_for_key(&msg.key.server)).flatten();
    let Some(client) = client else {
        srv.push_rpc(&msg.token, &rpc_result(&msg.id, json!({ "isError": true })));
        return false;
    };
    if host.mcp_app_chat_untracked().inflight_sends >= MAX_INFLIGHT_SENDS {
        srv.push_rpc(&msg.token, &rpc_result(&msg.id, json!({ "isError": true })));
        return false;
    }
    let taken = take_session_contexts(host, &msg.key.server, &msg.key.session);
    let took_any = !taken.is_empty();
    let mut text = msg.text.clone();
    append_contexts(&mut text, &taken);
    let mut comments = Vec::with_capacity(1 + taken.len());
    comments.push(message_note(&msg.mcp_server, &msg.resource_uri));
    comments.extend(taken.iter().map(context_note));
    let files: Vec<FileInput> = msg
        .images
        .iter()
        .enumerate()
        .map(|(i, img)| FileInput::inline(&format!("image-{}.{}", i + 1, img.ext), img.mime, Arc::clone(&img.bytes)))
        .collect();
    // Queue behind an active turn so an app cannot steer/interrupt in-flight work.
    let delivery = host.session_is_busy(&msg.key.server, &msg.key.session).then_some(Delivery::Queue);
    let prompt = Prompt {
        id: Some(message_id()),
        text,
        files,
        delivery,
        display_text: Some(msg.text),
        comments,
        ..Default::default()
    };
    let (send_tx, send_ready, waker) = {
        let chat = host.mcp_app_chat_mut();
        chat.inflight_sends += 1;
        (chat.send_tx.clone(), Arc::clone(&chat.send_ready), chat.waker.clone())
    };
    let (sid, tok, rid, mcp_server) = (msg.key.session, msg.token, msg.id, msg.mcp_server);
    let (srv_ref, tok_err, rid_err) = (Arc::clone(&srv), tok.clone(), rid.clone());
    let spawned = std::thread::Builder::new().name("mcp-app-msg".into()).spawn(move || {
        // Post `body_bytes()` directly via `send_prepared` so app text never runs `@file` mention discovery.
        let body = Prepared::Prompt(prompt.body_bytes());
        let outcome = match opencode_kit::async_task::block_on_fast(client.send_prepared(&sid, &prompt, body)) {
            Ok(_) => {
                srv_ref.push_rpc(&tok, &rpc_result(&rid, json!({})));
                SendOutcome::Ok
            }
            Err(err) => {
                srv_ref.push_rpc(&tok, &rpc_result(&rid, json!({ "isError": true })));
                SendOutcome::Failed { mcp_server, error: err.to_string(), taken }
            }
        };
        if send_tx.send(outcome).is_ok() {
            send_ready.fetch_add(1, Ordering::Release);
            if let Some(w) = waker {
                w();
            }
        }
    });
    if spawned.is_err() {
        let chat = host.mcp_app_chat_mut();
        chat.inflight_sends = chat.inflight_sends.saturating_sub(1);
        srv.push_rpc(&tok_err, &rpc_result(&rid_err, json!({ "isError": true })));
    }
    took_any
}

/// Removes and returns all pending model contexts for `(server, session)` in update order.
pub fn take_session_contexts(host: &mut dyn McpAppsHost, server: &ServerKey, session: &str) -> Vec<TakenContext> {
    let has_any = host
        .try_mcp_app_chat_untracked()
        .is_some_and(|c| c.contexts.keys().any(|k| k.server == *server && k.session == session));
    if !has_any {
        return Vec::new();
    }
    let chat = host.mcp_app_chat_mut();
    let keys: Vec<ViewKey> = chat
        .contexts
        .keys()
        .filter(|k| k.server == *server && k.session == session)
        .cloned()
        .collect();
    let mut out = Vec::with_capacity(keys.len());
    for key in keys {
        if let Some(entry) = chat.contexts.remove(&key) {
            chat.context_bytes = chat.context_bytes.saturating_sub(entry.byte_len());
            out.push(TakenContext { key, entry });
        }
    }
    out.sort_unstable_by(|a, b| (a.entry.seq, a.key.tab_id.as_str()).cmp(&(b.entry.seq, b.key.tab_id.as_str())));
    chat.bump_context_rev();
    out
}

/// Restores previously taken contexts after a failed send without overwriting newer updates.
pub fn restore_session_contexts(host: &mut dyn McpAppsHost, taken: Vec<TakenContext>) {
    if taken.is_empty() {
        return;
    }
    let chat = host.mcp_app_chat_mut();
    for item in taken {
        if !chat.contexts.contains_key(&item.key) {
            chat.insert_context(item.key, item.entry);
        }
    }
}

/// Appends provenance-labeled `<mcp-app-context>` blocks to a prompt's model-visible `text`.
pub fn append_contexts(out: &mut String, contexts: &[TakenContext]) {
    for item in contexts {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("<mcp-app-context server=\"");
        out.push_str(&escape_attr(&item.entry.mcp_server));
        out.push_str("\" uri=\"");
        out.push_str(&escape_attr(&item.entry.resource_uri));
        out.push_str("\">\n");
        push_escaped_body(out, &item.entry.body);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("</mcp-app-context>");
    }
}

/// Durable `metadata.comments` badge for an attached app context block.
/// `comment` stays empty so `with_mentions` never scans app-supplied text for `@file` paths.
pub fn context_note(item: &TakenContext) -> PromptComment {
    let server = strip_bidi(&item.entry.mcp_server, false);
    PromptComment::Note(NoteComment {
        origin: "mcp-app".to_owned(),
        label: t!("rune.mcpApp.title", server = server.as_str()),
        title: Some(format!("{server} · {}", item.entry.summary)),
        subject: format!("MCP app {server} ({})", item.entry.resource_uri),
        ..Default::default()
    })
}

fn message_note(mcp_server: &str, resource_uri: &str) -> PromptComment {
    let server = strip_bidi(mcp_server, false);
    PromptComment::Note(NoteComment {
        origin: "mcp-app".to_owned(),
        label: t!("rune.mcpApp.title", server = server.as_str()),
        title: Some(t!("rune.mcpApp.message.from", server = server.as_str())),
        subject: format!("MCP app {server} ({resource_uri})"),
        ..Default::default()
    })
}

pub fn remove_context(host: &mut dyn McpAppsHost, key: &ViewKey) {
    if host.try_mcp_app_chat_untracked().is_some_and(|c| c.contexts.contains_key(key)) {
        host.mcp_app_chat_mut().remove_context(key);
    }
}

/// Cancels pending `ui/message` prompts for removed views; keeps pending model contexts so an
/// LRU-evicted view's latest selection still travels with the session's next prompt.
pub(super) fn on_views_removed(host: &mut dyn McpAppsHost, keys: &[ViewKey]) {
    if keys.is_empty() || !host.try_mcp_app_chat_untracked().is_some_and(McpAppChat::is_asking) {
        return;
    }
    let effects = step_consent(&mut host.mcp_app_chat_mut().consent, ConsentEvent::Purge(PurgeScope::Views(keys)));
    run_effects(host, effects, None);
}

pub fn forget_session_on(host: &mut dyn McpAppsHost, server: &ServerKey, sid: &str) {
    let needs = host.try_mcp_app_chat_untracked().is_some_and(|c| {
        c.is_asking()
            || c.contexts.keys().any(|k| k.server == *server && k.session == sid)
            || c.allowed.iter().any(|(s, id, _)| s == server && id == sid)
    });
    if !needs {
        return;
    }
    let effects = {
        let chat = host.mcp_app_chat_mut();
        chat.retain_contexts(|k| !(k.server == *server && k.session == sid));
        chat.allowed.retain(|(s, id, _)| !(s == server && id == sid));
        step_consent(&mut chat.consent, ConsentEvent::Purge(PurgeScope::Session(server, sid)))
    };
    run_effects(host, effects, None);
}

pub fn on_flag_disabled(host: &mut dyn McpAppsHost, server: &ServerKey) {
    let needs = host.try_mcp_app_chat_untracked().is_some_and(|c| {
        c.is_asking()
            || c.contexts.keys().any(|k| k.server == *server)
            || c.allowed.iter().any(|(s, _, _)| s == server)
    });
    if !needs {
        return;
    }
    let effects = {
        let chat = host.mcp_app_chat_mut();
        chat.retain_contexts(|k| k.server != *server);
        chat.allowed.retain(|(s, _, _)| s != server);
        step_consent(&mut chat.consent, ConsentEvent::Purge(PurgeScope::Server(server)))
    };
    run_effects(host, effects, None);
}

pub fn close_all(host: &mut dyn McpAppsHost) {
    let needs = host
        .try_mcp_app_chat_untracked()
        .is_some_and(|c| c.is_asking() || !c.contexts.is_empty() || !c.allowed.is_empty());
    if !needs {
        return;
    }
    let effects = {
        let chat = host.mcp_app_chat_mut();
        chat.contexts.clear();
        chat.context_bytes = 0;
        chat.bump_context_rev();
        chat.allowed.clear();
        step_consent(&mut chat.consent, ConsentEvent::Purge(PurgeScope::All))
    };
    run_effects(host, effects, None);
}

pub fn on_rest(host: &mut dyn McpAppsHost) {
    let shrink = host.try_mcp_app_chat_untracked().is_some_and(|c| {
        c.contexts.capacity() > c.contexts.len().max(8) * 2 || c.allowed.capacity() > c.allowed.len().max(8) * 2
    });
    if !shrink {
        return;
    }
    let chat = host.mcp_app_chat_mut();
    let ct = chat.contexts.len().max(8);
    if chat.contexts.capacity() > ct * 2 {
        chat.contexts.shrink_to(ct);
    }
    let at = chat.allowed.len().max(8);
    if chat.allowed.capacity() > at * 2 {
        chat.allowed.shrink_to(at);
    }
}

pub(super) fn approve(host: &mut dyn McpAppsHost, attempt: u64, allow_session: bool, tx: &mut Tx) {
    tx.animated();
    let effects = step_consent(&mut host.mcp_app_chat_mut().consent, ConsentEvent::Approve { attempt, allow_session });
    run_effects(host, effects, Some(tx));
}

pub(super) fn decline(host: &mut dyn McpAppsHost, attempt: u64, tx: &mut Tx) {
    tx.animated();
    let effects = step_consent(&mut host.mcp_app_chat_mut().consent, ConsentEvent::Decline { attempt });
    run_effects(host, effects, Some(tx));
}

pub fn decline_current(host: &mut dyn McpAppsHost, tx: &mut Tx) {
    if !host.try_mcp_app_chat_untracked().is_some_and(McpAppChat::is_asking) {
        return;
    }
    tx.animated();
    let effects = step_consent(&mut host.mcp_app_chat_mut().consent, ConsentEvent::DeclineCurrent);
    run_effects(host, effects, Some(tx));
}

pub fn handle_key(host: &mut dyn McpAppsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape && host.try_mcp_app_chat_untracked().is_some_and(McpAppChat::is_asking) {
        decline_current(host, tx);
        return true;
    }
    false
}
