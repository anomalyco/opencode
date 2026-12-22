//! Off-thread older-prompt loading, durable-sequence merging, and option caching for the
//! `"Fork from message"` dialog.
//!
//! Pagination mirrors `message_nav::jump`'s `type=user&limit=200` endpoint (`order=desc`, newest
//! first by server `seq`, with invalid-cursor retry), adding repeated-cursor termination, a
//! 50-page cap, a 32 MiB aggregate JSON estimate cap, between-page cancellation, and partial-result
//! preservation on failure or truncation.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::mention;
use opencode_kit::model::{Message, ProseText, SessionInfo, Transcript, parse_message};
use opencode_kit::servers::ServerKey;
use opencode_search::query::percent_encode;
use rune::LocalTime;
use serde_json::Value;

use crate::message_nav::jump::{TranscriptStamp, transcript_stamp};
use super::{FULL_SESSION_KEY, ForkHost, ForkModal, ForkState, ForkableMessage, set_modal_active};

const PAGE_LIMIT: usize = 200;
const MAX_HISTORY_PAGES: usize = 50;
const MAX_HISTORY_BYTES: usize = 32 * 1024 * 1024;

/// Off-thread request to page through older user prompts for a session on `server`.
#[derive(Clone, Debug)]
pub struct HistoryRequest {
    pub server: ServerKey,
    pub session: String,
    pub request_gen: u64,
    pub cancel: Arc<AtomicBool>,
}

/// Completion status of an off-thread older-prompt fetch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryOutcome {
    Complete,
    Partial { failed: bool },
    Cancelled,
}

/// Raw wire result of [`fetch`], parsed on the UI thread inside [`apply_reply`] only when the
/// dialog is still open for the same `server`, `session`, and `request_gen`.
#[derive(Clone, Debug)]
pub struct HistoryReply {
    pub server: ServerKey,
    pub session: String,
    pub request_gen: u64,
    pub raw: Vec<Value>,
    pub outcome: HistoryOutcome,
}

/// Parsed older user prompt retained only while the `"Fork from message"` dialog stays open.
#[derive(Clone, Debug)]
pub(crate) struct FetchedPrompt {
    pub(crate) id: String,
    pub(crate) text: ProseText,
}

/// One entry in the server's ascending durable-sequence order of fetched user messages.
/// Already-loaded messages keep only their ID anchor so `parse_message` is never re-run on them
/// while preserving exact sequence ordering for splicing and staged-revert truncation.
#[derive(Clone, Debug)]
pub(crate) enum FetchedEntry {
    Parsed(FetchedPrompt),
    Loaded(Box<str>),
}

impl FetchedEntry {
    fn id(&self) -> &str {
        match self {
            Self::Parsed(p) => &p.id,
            Self::Loaded(id) => id,
        }
    }

    fn text(&self) -> Option<&ProseText> {
        match self {
            Self::Parsed(p) => Some(&p.text),
            Self::Loaded(_) => None,
        }
    }
}

/// Weak read-only handle to an open fork dialog's fetched older prompts so sibling-window
/// retention sweeps preserve process-global user-message metadata without borrowing `App`.
#[derive(Clone, Debug)]
pub struct FetchedRef(Weak<[FetchedEntry]>);

impl FetchedRef {
    /// Visits every fetched older user message ID still held by the originating open dialog.
    pub fn visit_user_message_ids(&self, visit: &mut impl FnMut(&str)) {
        let Some(entries) = self.0.upgrade() else { return };
        visit_entries(&entries, visit);
    }
}

fn visit_entries(entries: &[FetchedEntry], visit: &mut impl FnMut(&str)) {
    for entry in entries {
        if let FetchedEntry::Parsed(p) = entry {
            visit(&p.id);
        }
    }
}

/// Flips the shared cancellation flag when dropped so closing, replacing, or dropping an open fork
/// modal stops between-page background fetching. Cloning creates a detached flag so dropping a
/// cloned [`ForkModal`] never cancels the live dialog's in-flight request.
#[derive(Debug, Default)]
struct CancelOnDrop(Arc<AtomicBool>);

impl Clone for CancelOnDrop {
    fn clone(&self) -> Self {
        Self(Arc::new(AtomicBool::new(self.0.load(Ordering::Relaxed))))
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Transient older-prompt loading state carried inside [`ForkModal::Open`].
#[derive(Clone, Debug)]
pub struct ForkHistory {
    server: Option<ServerKey>,
    session: String,
    request_gen: u64,
    loading: bool,
    complete: bool,
    failed: bool,
    allow_full: bool,
    rev: u64,
    cancel: CancelOnDrop,
    fetched: Arc<[FetchedEntry]>,
}

impl Default for ForkHistory {
    fn default() -> Self {
        Self {
            server: None,
            session: String::new(),
            request_gen: 0,
            loading: false,
            complete: true,
            failed: false,
            allow_full: false,
            rev: 0,
            cancel: CancelOnDrop::default(),
            fetched: Arc::default(),
        }
    }
}

impl ForkHistory {
    pub(super) fn new(
        server: Option<ServerKey>,
        session: String,
        request_gen: u64,
        loading: bool,
        allow_full: bool,
    ) -> Self {
        Self {
            server,
            session,
            request_gen,
            loading,
            complete: !loading,
            failed: false,
            allow_full,
            rev: 0,
            cancel: CancelOnDrop::default(),
            fetched: Arc::default(),
        }
    }

    pub(super) fn cancel_token(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel.0)
    }

    pub(super) fn visit_user_message_ids(&self, visit: &mut impl FnMut(&str)) {
        visit_entries(&self.fetched, visit);
    }

    pub(super) fn fetched_ref(&self) -> Option<FetchedRef> {
        (!self.fetched.is_empty()).then(|| FetchedRef(Arc::downgrade(&self.fetched)))
    }

    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = self.session.capacity();
        if let Some(server) = &self.server
            && !server.0.is_empty()
            && seen_bytes.insert(Arc::as_ptr(&server.0).cast::<()>().addr())
        {
            total = total.saturating_add(server.0.len());
        }
        if !self.fetched.is_empty() && seen_bytes.insert(Arc::as_ptr(&self.fetched).cast::<()>().addr()) {
            total = total.saturating_add(self.fetched.len().saturating_mul(size_of::<FetchedEntry>()));
            for entry in self.fetched.iter() {
                match entry {
                    FetchedEntry::Parsed(p) => {
                        total = total.saturating_add(p.id.capacity()).saturating_add(p.text.heap_bytes());
                    }
                    FetchedEntry::Loaded(id) => {
                        total = total.saturating_add(id.len());
                    }
                }
            }
        }
        total
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ForkCacheKey {
    transcript: Option<TranscriptStamp>,
    shown: usize,
    history_gen: u64,
    history_rev: u64,
    history_len: usize,
    complete: bool,
    allow_full: bool,
    locale_tag: &'static str,
    full_label: &'static str,
    sys_locale: usize,
}

pub(super) struct ForkCache {
    key: ForkCacheKey,
    session: Box<str>,
    revert: Option<Box<str>>,
    options: Rc<[ForkableMessage]>,
    query: Box<str>,
    filtered: Rc<[ForkableMessage]>,
}

/// Bounded iterative heap byte estimator for one parsed `serde_json::Value` message tree.
/// Returns `MAX_HISTORY_BYTES.saturating_add(1)` if traversal stops at `MAX_NODES` so unvisited
/// descendants can never bypass the aggregate `MAX_HISTORY_BYTES` budget.
fn value_bytes(root: &Value) -> usize {
    const OVER_BUDGET: usize = MAX_HISTORY_BYTES.saturating_add(1);
    const MAX_NODES: usize = 16_384;
    let mut total = size_of::<Value>();
    if matches!(root, Value::Null | Value::Bool(_) | Value::Number(_)) {
        return total;
    }
    let mut visited = 0usize;
    let mut stack = vec![root];
    while let Some(v) = stack.pop() {
        visited += 1;
        if visited > MAX_NODES {
            return OVER_BUDGET;
        }
        let room = MAX_NODES.saturating_sub(visited.saturating_add(stack.len()));
        match v {
            Value::String(s) => total = total.saturating_add(s.capacity()),
            Value::Array(items) => {
                if items.len() > room {
                    return OVER_BUDGET;
                }
                total = total.saturating_add(items.capacity().saturating_mul(size_of::<Value>()));
                stack.extend(items.iter());
            }
            Value::Object(map) => {
                if map.len() > room {
                    return OVER_BUDGET;
                }
                total = total.saturating_add(map.len().saturating_mul(size_of::<(String, Value)>()));
                for (k, val) in map {
                    total = total.saturating_add(k.capacity());
                    stack.push(val);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
        if total > MAX_HISTORY_BYTES {
            return OVER_BUDGET;
        }
    }
    total
}

/// Executes [`HistoryRequest`] off the UI thread against the live [`Server`].
pub async fn fetch(server: &Server, request: &HistoryRequest) -> HistoryReply {
    let (raw, outcome) = fetch_pages(server, &request.session, &request.cancel).await;
    HistoryReply {
        server: request.server.clone(),
        session: request.session.clone(),
        request_gen: request.request_gen,
        raw,
        outcome,
    }
}

async fn fetch_pages(server: &Server, sid: &str, cancel: &AtomicBool) -> (Vec<Value>, HistoryOutcome) {
    let mut out = Vec::new();
    let mut prior: Option<Vec<Value>> = None;
    let mut cursor: Option<String> = None;
    let mut cursor_retried = false;
    let mut pages = 0usize;
    let mut total_bytes = 0usize;
    while pages < MAX_HISTORY_PAGES {
        if cancel.load(Ordering::Relaxed) {
            return (Vec::new(), HistoryOutcome::Cancelled);
        }
        let after = cursor.as_deref().map(|c| format!("&cursor={}", percent_encode(c))).unwrap_or_default();
        let path = format!("/api/session/{sid}/message?type=user&limit={PAGE_LIMIT}{after}");
        let mut page = match server.read_media_refs_within(&path, Duration::from_secs(30)).await {
            Ok(page) => page,
            Err(_) if cancel.load(Ordering::Relaxed) => return (Vec::new(), HistoryOutcome::Cancelled),
            Err(e) if cursor.is_some() && !cursor_retried && e.is_invalid_cursor_error() => {
                prior = (!out.is_empty()).then(|| std::mem::take(&mut out));
                cursor = None;
                cursor_retried = true;
                pages = 0;
                total_bytes = 0;
                continue;
            }
            Err(_) => return (prior.unwrap_or(out), HistoryOutcome::Partial { failed: true }),
        };
        if cancel.load(Ordering::Relaxed) {
            return (Vec::new(), HistoryOutcome::Cancelled);
        }
        let next_cursor = page["cursor"]["next"].as_str().map(str::to_owned);
        let mut raw_len = 0usize;
        let mut page_users = Vec::new();
        let mut page_bytes = 0usize;
        if let Some(data) = page.get_mut("data").and_then(Value::as_array_mut) {
            raw_len = data.len();
            for m in data.drain(..) {
                if m["type"].as_str() == Some("user") {
                    if page_bytes <= MAX_HISTORY_BYTES {
                        page_bytes = page_bytes.saturating_add(value_bytes(&m));
                    }
                    page_users.push(m);
                }
            }
        }
        if pages == 0 {
            if page_bytes > MAX_HISTORY_BYTES
                && let Some(saved) = prior.take()
            {
                return (saved, HistoryOutcome::Partial { failed: true });
            }
            prior = None;
        }
        let next_total = total_bytes.saturating_add(page_bytes);
        if next_total > MAX_HISTORY_BYTES && !out.is_empty() {
            return (out, HistoryOutcome::Partial { failed: false });
        }
        total_bytes = next_total;
        out.extend(page_users);
        pages += 1;
        if raw_len < PAGE_LIMIT || next_cursor.is_none() {
            return (out, HistoryOutcome::Complete);
        }
        if next_cursor == cursor {
            return (out, HistoryOutcome::Partial { failed: true });
        }
        if total_bytes >= MAX_HISTORY_BYTES {
            return (out, HistoryOutcome::Partial { failed: false });
        }
        cursor = next_cursor;
    }
    (out, HistoryOutcome::Partial { failed: false })
}

pub(super) fn start_load(
    host: &mut dyn ForkHost,
    server: ServerKey,
    session: String,
    request_gen: u64,
    cancel: Arc<AtomicBool>,
) {
    if host.spawn_history_load(HistoryRequest { server, session, request_gen, cancel }) {
        return;
    }
    let f = host.fork_mut();
    if let ForkModal::Open { history, .. } = &mut f.modal
        && history.request_gen == request_gen
    {
        history.loading = false;
        history.complete = false;
        history.failed = true;
        history.rev = history.rev.wrapping_add(1);
    }
    f.clear_cache();
}

/// Applies a completed or partial [`HistoryReply`] on the UI thread, parsing wire messages only
/// after confirming the dialog is still open for the same `server`, `session`, and `request_gen`.
pub fn apply_reply(host: &mut dyn ForkHost, reply: HistoryReply) {
    let (complete, failed) = match reply.outcome {
        HistoryOutcome::Complete => (true, false),
        HistoryOutcome::Partial { failed } => (false, failed),
        HistoryOutcome::Cancelled => return,
    };
    let matches_open = matches!(
        &host.fork().modal,
        ForkModal::Open { history, .. }
            if history.request_gen == reply.request_gen
                && history.session == reply.session
                && history.server.as_ref() == Some(&reply.server)
    );
    if !matches_open || host.active_session_id() != Some(reply.session.as_str()) {
        return;
    }
    let parsed = {
        let transcript = host.transcript(&reply.session);
        let mut seen = HashSet::with_capacity(reply.raw.len());
        let mut out = Vec::with_capacity(reply.raw.len());
        // `GET /api/session/:id/message` defaults to `order=desc` (newest first by durable `seq`).
        // Reversing preserves exact ascending server sequence order without sorting by time or ID.
        for m in reply.raw.iter().rev() {
            let Some(id) = m["id"].as_str().filter(|id| !id.is_empty()) else { continue };
            if !seen.insert(id) {
                continue;
            }
            if transcript.is_some_and(|t| t.contains_id(id)) {
                out.push(FetchedEntry::Loaded(id.into()));
                continue;
            }
            if let Some(Message::User { id, mut text }) = parse_message(m) {
                text.settle();
                out.push(FetchedEntry::Parsed(FetchedPrompt { id, text }));
            }
        }
        Arc::<[FetchedEntry]>::from(out)
    };
    let needs_active = {
        let f = host.fork_mut();
        let ForkModal::Open { active, history, .. } = &mut f.modal else { return };
        if history.request_gen != reply.request_gen {
            return;
        }
        history.loading = false;
        history.complete = complete;
        history.failed = failed;
        history.fetched = parsed;
        history.rev = history.rev.wrapping_add(1);
        let needs_active = active.is_none();
        f.clear_cache();
        needs_active
    };
    if needs_active {
        let first = cached_filtered(host).1.first().map(|m| m.id.clone());
        set_modal_active(host, first);
    }
}

pub(super) fn snapshot_for<'a>(fork: &'a ForkState, session: &str) -> (&'a [FetchedEntry], bool) {
    match &fork.modal {
        ForkModal::Open { history, .. } if history.session == session => (&history.fetched, history.complete),
        ForkModal::Open { .. } | ForkModal::Closed => (&[], true),
    }
}

pub(super) fn allow_full(fork: &ForkState, session: &str) -> bool {
    matches!(&fork.modal, ForkModal::Open { history, .. } if history.session == session && history.allow_full)
}

pub(super) fn section_note(fork: &ForkState, session: &str) -> &'static str {
    match &fork.modal {
        ForkModal::Open { history, .. } if history.session == session => {
            if history.loading {
                opencode_i18n::t!("dialog.jump.loading")
            } else if history.failed || !history.complete {
                opencode_i18n::t!("dialog.jump.failed")
            } else {
                opencode_i18n::t!("dialog.fork.description")
            }
        }
        ForkModal::Open { .. } | ForkModal::Closed => opencode_i18n::t!("dialog.fork.description"),
    }
}

pub(super) fn find_body(fork: &ForkState, session: &str, message_id: &str) -> Option<String> {
    snapshot_for(fork, session).0.iter().find_map(|entry| match entry {
        FetchedEntry::Parsed(p) if p.id == message_id => Some(p.text.as_cow().into_owned()),
        FetchedEntry::Parsed(_) | FetchedEntry::Loaded(_) => None,
    })
}

fn stamp(fork: &ForkState, session: &str) -> (u64, u64, usize, bool, bool) {
    match &fork.modal {
        ForkModal::Open { history, .. } if history.session == session => {
            (history.request_gen, history.rev, history.fetched.len(), history.complete, history.allow_full)
        }
        ForkModal::Open { .. } | ForkModal::Closed => (0, 0, 0, true, false),
    }
}

fn created_opt(id: &str) -> Option<i64> {
    opencode_kit::model::user_created(id)
        .or_else(|| mention::user_created(id))
        .or_else(|| {
            let hex = id.strip_prefix("msg_")?.get(..12)?;
            u64::from_str_radix(hex, 16).ok().map(|v| (v >> 12) as i64).filter(|&v| v > 1_500_000_000_000)
        })
}

/// When a prompt was sent, as `toLocaleTimeString(undefined, { timeStyle: "short" })` reads it:
/// "6:03 AM" in the system's locale rather than the chosen language (`fork-dialog.tsx`).
fn short_time(id: &str, sys_locale: usize) -> String {
    let moment = |ms| session_view::turn_errors::moment(LocalTime::at(ms));
    created_opt(id)
        .map(|ms| opencode_i18n::date::format_in(sys_locale, opencode_i18n::date::Style::Time, moment(ms)))
        .unwrap_or_default()
}

fn format_prompt(id: &str, text: &ProseText, sys_locale: usize) -> Option<ForkableMessage> {
    if text.is_blank() {
        return None;
    }
    let preview: String = text.prefix(800).replace('\n', " ").chars().take(200).collect();
    Some(ForkableMessage { id: id.to_owned(), text: preview, time: short_time(id, sys_locale) })
}

pub(super) fn merged_messages(
    transcript: Option<&Transcript>,
    shown: usize,
    revert: Option<&str>,
    fetched: &[FetchedEntry],
    complete: bool,
    sys_locale: usize,
) -> Vec<ForkableMessage> {
    if fetched.is_empty() {
        let Some(t) = transcript else { return Vec::new() };
        if !complete && revert.is_some_and(|r| !t.contains_id(r)) {
            return Vec::new();
        }
        let mut out: Vec<ForkableMessage> = t.messages[..shown]
            .iter()
            .filter_map(|m| match m {
                Message::User { id, text } => format_prompt(id, text, sys_locale),
                _ => None,
            })
            .collect();
        out.reverse();
        return out;
    }
    let mut fetched_ids: HashSet<&str> = HashSet::with_capacity(fetched.len());
    for entry in fetched {
        fetched_ids.insert(entry.id());
    }
    let t_users: Vec<(&str, &ProseText)> = transcript.map_or_else(Vec::new, |t| {
        t.messages
            .iter()
            .filter_map(|m| match m {
                Message::User { id, text } => Some((id.as_str(), text)),
                _ => None,
            })
            .collect()
    });
    let overlap = t_users.iter().position(|&(id, _)| fetched_ids.contains(id));
    let (t_prefix, t_rest): (&[(&str, &ProseText)], &[(&str, &ProseText)]) = match overlap {
        Some(split_at) => t_users.split_at(split_at),
        None => (&[], &[]),
    };
    let cap = fetched.len().saturating_add(t_prefix.len()).saturating_add(t_rest.len());
    let mut all: Vec<(&str, Option<&ProseText>)> = Vec::with_capacity(cap);
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(cap);
    for &(id, text) in t_prefix {
        if let Entry::Vacant(v) = index.entry(id) {
            v.insert(all.len());
            all.push((id, Some(text)));
        }
    }
    for entry in fetched {
        let id = entry.id();
        if let Entry::Vacant(v) = index.entry(id) {
            v.insert(all.len());
            all.push((id, entry.text()));
        }
    }
    for &(id, text) in t_rest {
        match index.get(id).copied() {
            Some(slot) => all[slot].1 = Some(text),
            None => {
                index.insert(id, all.len());
                all.push((id, Some(text)));
            }
        }
    }
    if let Some(r) = revert {
        if let Some(pos) = all.iter().position(|&(id, _)| id == r) {
            all.truncate(pos);
        } else if overlap.is_some()
            && let Some(t) = transcript
            && t.contains_id(r)
        {
            let vis: HashSet<&str> = t.visible_user_message_ids(Some(r)).into_iter().collect();
            if let Some(pos) = all.iter().position(|&(id, _)| t.contains_id(id) && !vis.contains(id)) {
                all.truncate(pos);
            } else if let Some(last_t) = all.iter().rposition(|&(id, _)| t.contains_id(id)) {
                all.truncate(last_t + 1);
            } else {
                all.clear();
            }
        } else {
            // `r` was not reached, `fetched` shares no user-message anchor with `transcript`,
            // or `r` is an unanchored non-user boundary; fail closed rather than guessing order.
            all.clear();
        }
    }
    all.into_iter().rev().filter_map(|(id, text)| format_prompt(id, text?, sys_locale)).collect()
}

pub(super) fn prepend_full(msgs: Vec<ForkableMessage>, full_label: &str, allow_full: bool) -> Vec<ForkableMessage> {
    if msgs.is_empty() && !allow_full {
        return msgs;
    }
    let mut out = Vec::with_capacity(msgs.len() + 1);
    out.push(ForkableMessage { id: FULL_SESSION_KEY.to_owned(), text: full_label.to_owned(), time: String::new() });
    out.extend(msgs);
    out
}

pub(super) fn cached_filtered(host: &dyn ForkHost) -> (bool, Rc<[ForkableMessage]>) {
    let fork = host.fork();
    let query = fork.search.text.trim();
    let Some(session) = host.active_session_id() else { return (false, Rc::from([])) };
    let revert = host.session(session).and_then(SessionInfo::revert);
    let transcript = host.transcript(session);
    let (history_gen, history_rev, history_len, complete, modal_full) = stamp(fork, session);
    let allow_full = host.more_above(session) || modal_full;
    if transcript.is_none() && history_len == 0 && !allow_full {
        return (false, Rc::from([]));
    }
    let shown = transcript.map_or(0, |t| t.visible_len(revert));
    let (locale_tag, full_label, sys_locale) =
        (opencode_i18n::locale().tag(), opencode_i18n::t!("dialog.fork.full"), opencode_i18n::system_locale());
    let t_stamp = match transcript {
        Some(t) => host.transcript_summary_version(session).map(|sv| Some(transcript_stamp(t, sv))),
        None => Some(None),
    };
    let key = t_stamp.map(|transcript| ForkCacheKey {
        transcript, shown, history_gen, history_rev, history_len, complete, allow_full, locale_tag, full_label, sys_locale,
    });
    let mut reuse_options: Option<Rc<[ForkableMessage]>> = None;
    if let Some(key) = key
        && let Ok(guard) = fork.cache.try_borrow()
        && let Some(c) = guard.as_ref()
        && c.key == key && c.session.as_ref() == session && c.revert.as_deref() == revert
    {
        if c.query.as_ref() == query {
            return (!c.options.is_empty(), Rc::clone(&c.filtered));
        }
        reuse_options = Some(Rc::clone(&c.options));
    }
    let options = reuse_options.unwrap_or_else(|| {
        let (fetched, complete) = snapshot_for(fork, session);
        Rc::from(prepend_full(merged_messages(transcript, shown, revert, fetched, complete, sys_locale), full_label, allow_full))
    });
    let filtered = if query.is_empty() || options.is_empty() {
        Rc::clone(&options)
    } else {
        let fold = rune_kit::search::Fold::for_language(locale_tag);
        Rc::from(options.iter().filter(|m| fold.contains(&m.text, query)).cloned().collect::<Vec<_>>())
    };
    let any = !options.is_empty();
    if let Some(key) = key
        && let Ok(mut guard) = fork.cache.try_borrow_mut()
    {
        *guard = Some(ForkCache {
            key, session: session.into(), revert: revert.map(Into::into),
            options, query: query.into(), filtered: Rc::clone(&filtered),
        });
    }
    (any, filtered)
}
