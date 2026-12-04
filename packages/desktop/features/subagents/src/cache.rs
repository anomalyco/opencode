//! Incremental per-session cache of `task` / `subagent` tool calls and active [`Running`] slices
//! so the floating subagent capsule never rescans full 2,000+ message transcripts per frame.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use opencode_kit::model::{self, Message, Part};

use crate::{Running, SubagentsHost, ancestors, descends, jobs};

const CALL_CACHE_KEPT: usize = 8;

#[derive(Clone)]
struct CachedSubagentCall {
    mi: usize,
    child: String,
    title: String,
    agent: String,
    ran: Option<i64>,
}

struct SubagentCallSession {
    version: u64,
    first_id: Option<String>,
    len: usize,
    calls: Vec<CachedSubagentCall>,
    last_used: u64,
}

#[derive(Clone)]
struct RunningCacheEntry {
    key: (u64, u64, u64, u64),
    items: Vec<(Running, Option<i64>)>,
    last_used: u64,
}

type SubagentScopeKey = ((u32, u32, u32), String, String);

thread_local! {
    static SUBAGENT_CALLS: RefCell<HashMap<SubagentScopeKey, SubagentCallSession>> = RefCell::new(HashMap::new());
    static RUNNING_CACHE: RefCell<HashMap<SubagentScopeKey, RunningCacheEntry>> = RefCell::new(HashMap::new());
    static SUBAGENT_LRU_TICK: Cell<u64> = const { Cell::new(0) };
}

fn scan_subagent_calls(messages: &[Message], from: usize, out: &mut Vec<CachedSubagentCall>) {
    for (offset, m) in messages[from..].iter().enumerate() {
        let Message::Assistant(a) = m else { continue };
        let mi = from + offset;
        for p in &a.parts {
            if let Part::Tool { name, title, input, metadata, .. } = p
                && matches!(name.as_str(), "task" | "subagent")
                && let Some(child) = model::subagent_session(input, metadata)
            {
                let agent = input["agent"].as_str().or(input["subagent_type"].as_str()).unwrap_or("");
                out.push(CachedSubagentCall {
                    mi,
                    child: child.to_owned(),
                    title: title.clone(),
                    agent: agent.to_owned(),
                    ran: model::tool_ran(metadata),
                });
            }
        }
    }
}

fn subagent_calls_for(host: &dyn SubagentsHost, id: &str, tick: u64) -> Vec<CachedSubagentCall> {
    let Some(t) = host.transcript(id) else { return Vec::new() };
    let Some(version) = host.transcript_version(id) else {
        let mut out = Vec::new();
        scan_subagent_calls(&t.messages, 0, &mut out);
        return out;
    };
    let scope_key = (host.host_cache_id(), host.server_scope().to_owned(), id.to_owned());
    SUBAGENT_CALLS.with_borrow_mut(|map| {
        if !map.contains_key(&scope_key)
            && map.len() >= CALL_CACHE_KEPT
            && let Some(oldest) = map.iter().min_by_key(|(_, v)| v.last_used).map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
        let first_id = t.messages.first().map(Message::id);
        if let Some(entry) = map.get_mut(&scope_key) {
            entry.last_used = tick;
            if entry.version == version && entry.len == t.messages.len() && entry.first_id.as_deref() == first_id {
                return entry.calls.clone();
            }
            match host.transcript_changed_from(id, entry.version) {
                Some(usize::MAX) if entry.len == t.messages.len() && entry.first_id.as_deref() == first_id => {
                    entry.version = version;
                    return entry.calls.clone();
                }
                Some(from) if from > 0 && from <= t.messages.len() && entry.first_id.as_deref() == first_id => {
                    entry.calls.retain(|c| c.mi < from);
                    scan_subagent_calls(&t.messages, from, &mut entry.calls);
                    entry.version = version;
                    entry.len = t.messages.len();
                    return entry.calls.clone();
                }
                _ => {}
            }
        }
        let mut calls = Vec::new();
        scan_subagent_calls(&t.messages, 0, &mut calls);
        map.insert(
            scope_key,
            SubagentCallSession {
                version,
                first_id: first_id.map(str::to_owned),
                len: t.messages.len(),
                calls: calls.clone(),
                last_used: tick,
            },
        );
        calls
    })
}

/// The sessions running below `id`, and idle descendants whose tree still runs a background job,
/// oldest first, named and dated by their latest call in `id`'s transcript when there is one
/// (`requests/background.ts`'s `subagents`, anomalyco/opencode#64790, #64951).
pub fn running_subagents(host: &dyn SubagentsHost, id: &str) -> Vec<Running> {
    let running_set = host.running_sessions();
    let _ = host.shells();
    let _ = host.sessions();
    if running_set.is_empty() && jobs::running(host).next().is_none() {
        return Vec::new();
    }
    let tick = SUBAGENT_LRU_TICK.get().wrapping_add(1);
    SUBAGENT_LRU_TICK.set(tick);
    let scope_key = (host.host_cache_id(), host.server_scope().to_owned(), id.to_owned());
    let cache_key = host
        .transcript_version(id)
        .zip(host.running_sessions_version())
        .zip(host.session_infos_version())
        .zip(host.shells_version())
        .map(|(((tv, rv), sv), jv)| (tv, rv, sv, jv));
    if let Some(key) = cache_key {
        let hit = RUNNING_CACHE.with_borrow_mut(|map| {
            let entry = map.get_mut(&scope_key)?;
            if entry.key != key {
                return None;
            }
            for (r, call_ran) in &entry.items {
                let info = host.session_info(&r.session);
                let now_started = if info.is_some_and(|i| i.created > 0) {
                    host.run_started(&r.session, *call_ran)
                } else {
                    0
                };
                if now_started != r.started {
                    return None;
                }
            }
            entry.last_used = tick;
            Some(entry.items.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>())
        });
        if let Some(items) = hit {
            return items;
        }
    }
    let mut below: Vec<&str> = running_set.iter().map(String::as_str).collect();
    below.extend(jobs::running(host).flat_map(|j| ancestors(host, j.owner()).take(32)));
    below.sort_unstable();
    below.dedup();
    below.retain(|r| *r != id && descends(host, r, id));
    if below.is_empty() {
        if let Some(key) = cache_key {
            RUNNING_CACHE.with_borrow_mut(|map| {
                if !map.contains_key(&scope_key)
                    && map.len() >= CALL_CACHE_KEPT
                    && let Some(oldest) = map.iter().min_by_key(|(_, v)| v.last_used).map(|(k, _)| k.clone())
                {
                    map.remove(&oldest);
                }
                map.insert(scope_key, RunningCacheEntry { key, items: Vec::new(), last_used: tick });
            });
        }
        return Vec::new();
    }
    let calls = subagent_calls_for(host, id, tick);
    let mut pairs: Vec<(Running, Option<i64>)> = below
        .into_iter()
        .map(|r| {
            let info = host.session_info(r);
            let call = calls.iter().rev().find(|c| c.child == r);
            let agent = call
                .map(|c| c.agent.as_str())
                .filter(|a| !a.is_empty())
                .or(info.map(|i| i.agent.as_str()))
                .unwrap_or("");
            let label = call
                .map(|c| c.title.clone())
                .filter(|l| !l.is_empty())
                .or(info.map(|i| i.title.clone()))
                .unwrap_or_else(|| r.to_owned());
            let call_ran = call.and_then(|c| c.ran);
            let started = if info.is_some_and(|i| i.created > 0) { host.run_started(r, call_ran) } else { 0 };
            (Running { session: r.to_owned(), agent: agent.to_owned(), label, started }, call_ran)
        })
        .collect();
    pairs.sort_by(|(a, _), (b, _)| (a.started, &a.session).cmp(&(b.started, &b.session)));
    let out: Vec<Running> = pairs.iter().map(|(r, _)| r.clone()).collect();
    if let Some(key) = cache_key {
        RUNNING_CACHE.with_borrow_mut(|map| {
            if !map.contains_key(&scope_key)
                && map.len() >= CALL_CACHE_KEPT
                && let Some(oldest) = map.iter().min_by_key(|(_, v)| v.last_used).map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
            map.insert(scope_key, RunningCacheEntry { key, items: pairs, last_used: tick });
        });
    }
    out
}
