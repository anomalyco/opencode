//! Drive mention searches and apply the replies from the active server.

use opencode_kit::model;
use opencode_search::query::percent_encode;
use rune::Tx;

use crate::list::upsert_sessions;
use crate::{Mentions, MentionsHost, found_paths, references, search, skills, subagents};

/// The open list's searches follow its query (`context.changed`, `context.closed`), and the
/// directory's catalog is read once it opens.
pub fn sync_search(host: &mut dyn MentionsHost, tx: &mut Tx) {
    let now = tx.clock();
    let server = host.is_live();
    let server_key = host.server_key();
    let query = host.mention_query().map(str::to_owned);
    if query.is_none() && matches!(host.mentions().search, search::Search::Closed) {
        return;
    }
    let just_opened = matches!(host.mentions().search, search::Search::Closed)
        || host.mentions().search_server.as_ref() != Some(&server_key);
    let effects = {
        let m = host.mentions_mut();
        if m.search_server.as_ref() != Some(&server_key) {
            search::step(&mut m.seq, &mut m.search, search::Event::Closed);
            m.search_server = Some(server_key.clone());
        }
        match query.as_deref() {
            Some(q) => search::step(&mut m.seq, &mut m.search, search::Event::Changed { query: q, files: server, sessions: server, literal: false, now }),
            None => search::step(&mut m.seq, &mut m.search, search::Event::Closed),
        }
    };
    run_search(host, effects, tx);
    let Some(server) = host.live_server() else { return };
    if query.is_none() {
        return;
    }
    let directory = host.active_directory();
    // Only retry a `Catalog::Failed` read for the same directory when the `@` popover just opened,
    // never on every keystroke while it stays open.
    match host.mentions().by_server.get(&server_key).map(|s| &s.catalog) {
        Some(search::Catalog::Reading { directory: d, .. } | search::Catalog::Read { directory: d }) if d == &directory => return,
        Some(search::Catalog::Failed { directory: d }) if d == &directory && !just_opened => return,
        _ => {}
    }
    let m = host.mentions_mut();
    for (k, entry) in &mut m.by_server {
        if *k != server_key && matches!(entry.catalog, search::Catalog::Reading { .. }) {
            entry.catalog = search::Catalog::Unread;
        }
    }
    let entry = m.by_server.entry(server_key.clone()).or_default();
    let Some((attempt, directory)) = search::step_catalog(&mut m.seq, &mut entry.catalog, search::CatalogEvent::Wanted { directory: &directory, opened: just_opened }) else {
        return;
    };
    // `/api/skill` answers 503 until the server's plugins load, which `get_ready` waits out.
    // Older servers lack `/api/reference` (HTTP 404); treat 404 as an empty list instead of a
    // failed catalog load.
    m.catalog_fetch.request(directory, move |directory| {
        let at = format!("location%5Bdirectory%5D={}", percent_encode(&directory));
        let agents = server.get(&format!("/api/agent?{at}")).ok().map(|v| subagents(&v));
        let skills = server.get_ready(&format!("/api/skill?{at}")).ok().map(|v| skills(&v));
        let references = match server.get(&format!("/api/reference?{at}")) {
            Ok(v) => Some(references(&v)),
            Err(e) if e.status() == Some(404) => Some(Vec::new()),
            Err(_) => None,
        };
        (server_key, attempt, agents, skills, references)
    });
}

/// Parses a direct session-ID query word (`ses_...`, `session:ses_...`, or `@session:ses_...`),
/// matching `packages/util/src/session-mention.ts::parseSessionID` (including `session:` after
/// `trigger()` strips the leading `@`) and rejecting whitespace/path chars.
pub(crate) fn parse_session_id_word(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("@session:").or_else(|| trimmed.strip_prefix("session:")) {
        return rest
            .strip_prefix("ses_")
            .filter(|s| s.len() == 26 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map(|_| rest);
    }
    if trimmed.len() > 20
        && trimmed.starts_with("ses_")
        && !trimmed.chars().any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
    {
        return Some(trimmed);
    }
    None
}

fn run_search(host: &mut dyn MentionsHost, effects: impl IntoIterator<Item = search::Effect>, tx: &mut Tx) {
    let Some(server) = host.live_server() else {
        for effect in effects {
            if let search::Effect::WakeAt(due) = effect {
                tx.wake_at(due);
            }
        }
        return;
    };
    let server_key = host.server_key();
    let directory = host.active_directory();
    for effect in effects {
        match effect {
            search::Effect::WakeAt(due) => tx.wake_at(due),
            search::Effect::SearchFiles { attempt, query } => {
                let (server, server_key, directory) = (server.clone(), server_key.clone(), directory.clone());
                host.mentions_mut().files_fetch.request(query, move |query| {
                    let path = format!("/api/fs/find?location%5Bdirectory%5D={}&query={}", percent_encode(&directory), percent_encode(&query));
                    (server_key, attempt, server.get(&path).ok().map(|v| found_paths(&v)))
                });
            }
            search::Effect::SearchSessions { attempt, word } => {
                let (server, server_key) = (server.clone(), server_key.clone());
                // Preserve original case from the active query because generated session IDs use
                // base62 suffixes (`packages/schema/src/identifier.ts`), while `search::word`
                // lowercases the search term (`mentionSearchWord`).
                let exact_id = host
                    .mention_query()
                    .and_then(|q| q.split(' ').next())
                    .and_then(parse_session_id_word)
                    .or_else(|| parse_session_id_word(&word))
                    .map(str::to_owned);
                host.mentions_mut().sessions_fetch.request(word, move |word| {
                    let path = format!("/api/session?parentID=null&archived=false&limit=50&search={}", percent_encode(&word));
                    let mut listed = server.get(&path).ok().map(|v| model::parse_sessions(&v));
                    // Match `createServerSessionEntries` exact-ID lookup (`packages/app/src/composer/model.ts:212-233`).
                    let exact = exact_id
                        .as_deref()
                        .and_then(|id| server.get(&format!("/api/session/{}", percent_encode(id))).ok())
                        .map(|v| model::parse_session(v.get("data").unwrap_or(&v)))
                        .filter(|s| !s.id.is_empty() && !s.is_archived());
                    if let Some(session) = exact {
                        listed.get_or_insert_with(Vec::new).push(session);
                    }
                    (server_key, attempt, listed)
                });
            }
        }
    }
}

/// Takes in what the searches answered and the timers that came due; the open list's rows
/// land with this frame, without fading in or sliding.
pub fn poll(host: &mut dyn MentionsHost, tx: &mut Tx) -> bool {
    let now = tx.clock();
    let active_server = host.server_key();
    // Every poll comes here: what arrived is taken without writing, and the mentions are
    // written only when something did or the search came due.
    let (catalog, files, sessions, due, indexed) = {
        let m = host.mentions();
        (
            m.catalog_fetch.take(),
            m.files_fetch.take(),
            m.sessions_fetch.take(),
            m.search.next_due().is_some_and(|due| now + 1e-9 >= due),
            m.fixture_paths.borrow_mut().poll(),
        )
    };
    if catalog.is_none() && files.is_none() && sessions.is_none() && !due {
        if indexed {
            host.mentions_mut().invalidate_cache();
        }
        if host.is_live() && host.mention_query().is_some() && host.mentions().catalog_unread(&active_server) {
            sync_search(host, tx);
            return true;
        }
        return indexed;
    }
    let (changed, effects) = {
        let m = host.mentions_mut();
        let mut changed = indexed;
        let mut effects = Vec::new();
        if let Some((srv, attempt, agents, skills, references)) = catalog {
            // A failed read keeps what was there, as Desktop's location data does, rather than
            // settling on an empty list.
            let failed = agents.is_none() || skills.is_none() || references.is_none();
            if let Some(entry) = m.by_server.get_mut(&srv) {
                if matches!(&entry.catalog, search::Catalog::Reading { attempt: a, .. } if *a == attempt) {
                    if let Some(a) = agents { entry.agents = a; }
                    if let Some(s) = skills { entry.skills = s; }
                    if let Some(r) = references { entry.references = r; }
                    *m.cache.get_mut() = Default::default();
                    changed |= srv == active_server;
                }
                search::step_catalog(&mut m.seq, &mut entry.catalog, search::CatalogEvent::Answered { attempt, failed });
            }
        }
        if let Some((srv, attempt, paths)) = files && m.search_server.as_ref() == Some(&srv) {
            changed |= step_mention_reply(m, search::Event::Files { attempt, paths }, &mut effects);
        }
        if let Some((srv, attempt, list)) = sessions && m.search_server.as_ref() == Some(&srv) {
            if let Some(list) = list
                && matches!(&m.search, search::Search::Active { sessions: search::Sessions::Loading { attempt: current, .. }, .. } if *current == attempt)
            {
                let fresh_ids: std::collections::HashSet<String> =
                    list.iter().map(|s| s.id.to_string()).collect();
                let found = &mut m.by_server.entry(srv).or_default().found;
                upsert_sessions(found, list);
                crate::cap_found(found, crate::MAX_FOUND_PER_SERVER, &|id| fresh_ids.contains(id));
                *m.cache.get_mut() = Default::default();
                changed = true;
            }
            effects.extend(search::step(&mut m.seq, &mut m.search, search::Event::Sessions { attempt }));
        }
        if m.search.next_due().is_some_and(|due| now + 1e-9 >= due) {
            changed |= step_mention_reply(m, search::Event::Due { now }, &mut effects);
        }
        (changed, effects)
    };
    run_search(host, effects, tx);
    if changed && host.mention_query().is_some() {
        host.refresh_suggestions(tx);
        // Async results are not the keystroke that started the search.
        // This also covers a refresh that closes an empty whitespace query.
        tx.animated();
    }
    changed
}

fn step_mention_reply(m: &mut Mentions, ev: search::Event<'_>, effects: &mut Vec<search::Effect>) -> bool {
    let before = m.search.clone();
    effects.extend(search::step(&mut m.seq, &mut m.search, ev));
    m.search != before
}
