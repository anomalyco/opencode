//! Off-thread older-prompt loading, merging, and option caching for the `"Fork from message"`
//! dialog, mirroring [`crate::message_nav::jump`]'s pagination contract.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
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

/// Off-thread request to page through older user prompts for a session on `server`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRequest {
    pub server: ServerKey,
    pub session: String,
    pub request_gen: u64,
}

/// Raw wire result of [`fetch`], parsed on the UI thread inside [`apply_reply`] only when the
/// dialog is still open for the same `server`, `session`, and `request_gen`.
#[derive(Clone, Debug)]
pub struct HistoryReply {
    pub server: ServerKey,
    pub session: String,
    pub request_gen: u64,
    pub result: Result<Vec<Value>, String>,
}

/// Parsed older user prompt retained only while the `"Fork from message"` dialog stays open.
#[derive(Clone, Debug)]
pub(crate) struct FetchedPrompt {
    pub(crate) id: String,
    pub(crate) text: ProseText,
    pub(crate) created: i64,
}

/// Transient older-prompt loading state carried inside [`ForkModal::Open`].
#[derive(Clone, Debug, Default)]
pub struct ForkHistory {
    server: Option<ServerKey>,
    session: String,
    request_gen: u64,
    loading: bool,
    allow_full: bool,
    rev: u64,
    pub(crate) fetched: Vec<FetchedPrompt>,
}

impl ForkHistory {
    pub(super) fn new(
        server: Option<ServerKey>,
        session: String,
        request_gen: u64,
        loading: bool,
        allow_full: bool,
    ) -> Self {
        Self { server, session, request_gen, loading, allow_full, rev: 0, fetched: Vec::new() }
    }

    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = self
            .session
            .capacity()
            .saturating_add(self.fetched.capacity().saturating_mul(size_of::<FetchedPrompt>()));
        if let Some(server) = &self.server
            && !server.0.is_empty()
            && seen_bytes.insert(Arc::as_ptr(&server.0).cast::<()>().addr())
        {
            total = total.saturating_add(server.0.len());
        }
        for p in &self.fetched {
            total = total.saturating_add(p.id.capacity()).saturating_add(p.text.heap_bytes());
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

/// Executes [`HistoryRequest`] off the UI thread against the live [`Server`].
pub async fn fetch(server: &Server, request: &HistoryRequest) -> HistoryReply {
    HistoryReply {
        server: request.server.clone(),
        session: request.session.clone(),
        request_gen: request.request_gen,
        result: fetch_pages(server, &request.session).await,
    }
}

async fn fetch_pages(server: &Server, sid: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    let mut cursor_retried = false;
    let mut pages = 0usize;
    while pages < MAX_HISTORY_PAGES {
        let after = cursor.as_deref().map(|c| format!("&cursor={}", percent_encode(c))).unwrap_or_default();
        let path = format!("/api/session/{sid}/message?type=user&limit={PAGE_LIMIT}{after}");
        let mut page = match server.read_media_refs_within(&path, Duration::from_secs(30)).await {
            Ok(page) => page,
            Err(e) if cursor.is_some() && !cursor_retried && e.is_invalid_cursor_error() => {
                cursor = None;
                cursor_retried = true;
                out.clear();
                pages = 0;
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        let next_cursor = page["cursor"]["next"].as_str().map(str::to_owned);
        let mut raw_len = 0usize;
        if let Some(data) = page.get_mut("data").and_then(Value::as_array_mut) {
            raw_len = data.len();
            for m in data.drain(..) {
                if m["type"].as_str() == Some("user") {
                    out.push(m);
                }
            }
        }
        pages += 1;
        if raw_len < PAGE_LIMIT || next_cursor.is_none() || next_cursor == cursor {
            return Ok(out);
        }
        cursor = next_cursor;
    }
    Ok(out)
}

pub(super) fn start_load(host: &mut dyn ForkHost, server: ServerKey, session: String, request_gen: u64) {
    if host.spawn_history_load(HistoryRequest { server, session, request_gen }) {
        return;
    }
    let f = host.fork_mut();
    if let ForkModal::Open { history, .. } = &mut f.modal
        && history.request_gen == request_gen
    {
        history.loading = false;
        history.rev = history.rev.wrapping_add(1);
    }
    f.clear_cache();
}

/// Applies a completed [`HistoryReply`] on the UI thread, parsing wire messages only after
/// confirming the dialog is still open for the same `server`, `session`, and `request_gen`.
pub fn apply_reply(host: &mut dyn ForkHost, reply: HistoryReply) {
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
    let parsed = match reply.result {
        Ok(raw) => {
            let transcript = host.transcript(&reply.session);
            let mut seen = HashSet::with_capacity(raw.len());
            let mut out = Vec::with_capacity(raw.len());
            for m in &raw {
                let Some(id) = m["id"].as_str().filter(|id| !id.is_empty()) else { continue };
                if !seen.insert(id) || transcript.is_some_and(|t| t.contains_id(id)) {
                    continue;
                }
                let wire_created = m["time"]["created"].as_i64().unwrap_or(0);
                if let Some(Message::User { id, mut text }) = parse_message(m) {
                    text.settle();
                    let created = if wire_created > 0 { wire_created } else { created_ms(&id) };
                    out.push(FetchedPrompt { id, text, created });
                }
            }
            out.sort_by(|a, b| (a.created, a.id.as_str()).cmp(&(b.created, b.id.as_str())));
            out
        }
        Err(_) => Vec::new(),
    };
    let needs_active = {
        let f = host.fork_mut();
        let ForkModal::Open { active, history, .. } = &mut f.modal else { return };
        if history.request_gen != reply.request_gen {
            return;
        }
        history.loading = false;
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

pub(super) fn fetched_for<'a>(fork: &'a ForkState, session: &str) -> &'a [FetchedPrompt] {
    match &fork.modal {
        ForkModal::Open { history, .. } if history.session == session => &history.fetched,
        ForkModal::Open { .. } | ForkModal::Closed => &[],
    }
}

pub(super) fn allow_full(fork: &ForkState, session: &str) -> bool {
    matches!(&fork.modal, ForkModal::Open { history, .. } if history.session == session && history.allow_full)
}

pub(super) fn is_loading(fork: &ForkState, session: &str) -> bool {
    matches!(&fork.modal, ForkModal::Open { history, .. } if history.session == session && history.loading)
}

pub(super) fn find_body(fork: &ForkState, session: &str, message_id: &str) -> Option<String> {
    fetched_for(fork, session).iter().find_map(|p| (p.id == message_id).then(|| p.text.as_cow().into_owned()))
}

fn stamp(fork: &ForkState, session: &str) -> (u64, u64, usize, bool) {
    match &fork.modal {
        ForkModal::Open { history, .. } if history.session == session => {
            (history.request_gen, history.rev, history.fetched.len(), history.allow_full)
        }
        ForkModal::Open { .. } | ForkModal::Closed => (0, 0, 0, false),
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

fn created_ms(id: &str) -> i64 {
    created_opt(id).unwrap_or(0)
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
    fetched: &[FetchedPrompt],
    sys_locale: usize,
) -> Vec<ForkableMessage> {
    if fetched.is_empty() {
        let Some(t) = transcript else { return Vec::new() };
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
    let mut all: Vec<(&str, &ProseText, i64)> = Vec::with_capacity(fetched.len());
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(fetched.len());
    for p in fetched {
        if index.contains_key(p.id.as_str()) {
            continue;
        }
        index.insert(p.id.as_str(), all.len());
        all.push((p.id.as_str(), &p.text, p.created));
    }
    if let Some(t) = transcript {
        for m in &t.messages {
            if let Message::User { id, text } = m {
                let c = created_ms(id);
                match index.get(id.as_str()).copied() {
                    Some(slot) => all[slot] = (id.as_str(), text, if c > 0 { c } else { all[slot].2 }),
                    None => {
                        index.insert(id.as_str(), all.len());
                        all.push((id.as_str(), text, c));
                    }
                }
            }
        }
    }
    all.sort_by(|a, b| (a.2, a.0).cmp(&(b.2, b.0)));
    if let Some(r) = revert {
        if let Some(pos) = all.iter().position(|&(id, _, _)| id == r) {
            all.truncate(pos);
        } else if let Some(t) = transcript
            && t.contains_id(r)
        {
            let vis: HashSet<&str> = t.visible_user_message_ids(Some(r)).into_iter().collect();
            all.retain(|&(id, _, _)| vis.contains(id) || !t.contains_id(id));
        } else {
            all.retain(|&(id, _, _)| id < r);
        }
    }
    all.into_iter().rev().filter_map(|(id, text, _)| format_prompt(id, text, sys_locale)).collect()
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
    let (history_gen, history_rev, history_len, modal_full) = stamp(fork, session);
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
        transcript, shown, history_gen, history_rev, history_len, allow_full, locale_tag, full_label, sys_locale,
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
        Rc::from(prepend_full(merged_messages(transcript, shown, revert, fetched_for(fork, session), sys_locale), full_label, allow_full))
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
