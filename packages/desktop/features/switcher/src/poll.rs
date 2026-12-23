//! The palette's remote sources as it runs them: each source's machine ([`crate::search`]) gets the
//! query, its timers and its answers, and its effects go to the server here; then what the list
//! shows meanwhile ([`crate::shown`]) steps.

use std::collections::{BTreeSet, HashSet};

use opencode_kit::client::Server;

use opencode_search::file_rank::{normalize_path, parse_path_and_line, rank_file_query_with};
use opencode_search::query::{HighlightEvent, upsert_latest};
use rune::Tx;

use crate::entries::{Listed, MATCHES, active, asks_sessions, cached_matches_for, files_session, searching};
use crate::shown::{Event, LOADING_AFTER, Shown};
use crate::{Reply, Restore, Switcher, SwitcherHost, restore_replied_on, search, servers};

/// Searches workspace files via `/api/fs/find`, at most `limit` of them.
pub async fn fetch_live_find(server: &Server, directory: &str, query: &str, limit: usize) -> Vec<String> {
    let Ok(raw) = opencode_kit::servers::fs::find_paths(server, directory, query, true, Some(limit)).await else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for path in raw {
        let norm = normalize_path(&path);
        if !norm.is_empty() && seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    out
}

/// Takes in the sources' answers and their timers, and gives each a changed query.
pub fn poll(host: &mut dyn SwitcherHost, tx: &mut Tx, local_answers: bool) -> bool {
    let now = tx.clock();
    // The list scrolled past the rows built: build the ones it shows now.
    let band_moved = host.switcher().band.moved();
    let mut changed = local_answers;
    // Read-only take via `Latest::take(&self)` so idle polls never bump `Tracked::version(&SWITCHER)`.
    if let Some(reply) = host.switcher().fetch.take() {
        let current = host.switcher().sessions.loading_attempt() == Some(reply.attempt);
        let event = match reply.items {
            Ok(sessions) => {
                if current && !sessions.is_empty() {
                    let sw = host.switcher_mut();
                    upsert_latest(&mut sw.loaded, sessions, |s| s.id.clone(), |s| s.updated);
                    sw.loaded_rev = sw.loaded_rev.wrapping_add(1);
                }
                search::Event::Answered { attempt: reply.attempt, items: Vec::new() }
            }
            Err(()) => search::Event::Failed { attempt: reply.attempt },
        };
        sessions_step(host, event);
        changed |= current;
    }
    let fixture = if host.switcher().fixture_find.as_ref().is_some_and(|(at, _)| now + 1e-9 >= *at) {
        host.switcher_mut().fixture_find.take().map(|(_, reply)| reply)
    } else {
        None
    };
    if let Some(reply) = host.switcher().files_fetch.take().or(fixture) {
        let current = host.switcher().files.loading_attempt() == Some(reply.attempt);
        let event = match reply.items {
            Ok(items) => search::Event::Answered { attempt: reply.attempt, items },
            Err(()) => search::Event::Failed { attempt: reply.attempt },
        };
        files_step(host, event, now);
        changed |= current;
    }
    if !host.switcher().is_open() {
        let sw = host.switcher();
        sw.set_poll_wake(sw.fixture_find.as_ref().map(|(at, _)| *at), tx);
        return changed || band_moved;
    }
    let restoring = match &host.switcher().restore {
        Restore::Restoring { server, session, due, .. } if now + 1e-9 >= *due => Some((server.clone(), session.clone())),
        Restore::Idle | Restore::Restoring { .. } | Restore::Detached { .. } => None,
    };
    if let Some((server, session)) = restoring {
        restore_replied_on(host, &server, session, false, "", tx);
        changed = true;
    }
    // The other servers' sessions (`servers.rs`), each source on its own.
    changed |= servers::poll_remotes(host, now, tx);
    let (sessions_were, files_were, sessions_due, files_due) = {
        let sw = host.switcher();
        (sw.sessions.status(), sw.files.status(), sw.sessions.next_due(), sw.files.next_due())
    };
    let mut ticked = false;
    if sessions_due.is_some_and(|due| now + 1e-9 >= due) {
        sessions_step(host, search::Event::Tick { now });
        ticked = true;
    }
    if files_due.is_some_and(|due| now + 1e-9 >= due) {
        files_step(host, search::Event::Tick { now }, now);
        ticked = true;
    }
    if ticked {
        let sw = host.switcher();
        changed |= sessions_were != sw.sessions.status() || files_were != sw.files.status();
    }
    let landed = changed;
    changed |= query_step(host, now, tx);
    let mut has_rows = None;
    // Results land at once: no row fades in or slides to its place.
    if landed {
        tx.instant();
        let q = host.switcher().query().to_owned();
        let entries = cached_matches_for(host, &q);
        has_rows = Some(!entries.is_empty());
        {
            let keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
            host.switcher_mut().active.step(HighlightEvent::Rows(&keys));
        }
        let lit = active(host, &entries);
        // They bring a row the keys chose back into view (`SearchList`), but leave the list
        // where the wheel put it while the first row is the highlight or the pointer took it.
        if let Some(key) = lit.filter(|k| entries.first().is_some_and(|e| &e.key != k) && !host.switcher().active.pointed(k)) {
            tx.scroll_into_view_in("switcher-scroll", format!("sw-{key}"));
        }
    }
    changed |= step_shown(host, has_rows, tx);
    let sw = host.switcher();
    sw.set_poll_wake(earliest_poll_due(sw), tx);
    if !changed && band_moved {
        let mut invalidated = false;
        for region in &sw.section_regions {
            if region.is_mounted() {
                tx.invalidate_region(region.token());
                invalidated = true;
            }
        }
        return !invalidated;
    }
    changed
}

/// Gives the sources a query they haven't heard. Typed session searches wait for a pause,
/// and a newer keystroke cancels the last.
fn query_step(host: &mut dyn SwitcherHost, now: f64, tx: &mut Tx) -> bool {
    if crate::scope::picking(host) || host.switcher().is_command_mode(host.unified_search()) {
        return false;
    }
    let q = host.switcher().query().to_owned();
    if host.switcher().sessions.query() == Some(q.as_str()) {
        return false;
    }
    // A new query starts from the top.
    tx.scroll_to_y("switcher-scroll", 0.0);
    // A search narrowed to another server's project asks that server alone (`servers.rs`).
    let ask = asks_sessions(host, &q) && crate::scope::active(host).is_none_or(|f| f.server == host.active_server());
    // Typed searches wait for a pause; empty queries and exact session IDs resolve right away (`palette.ts:374-378`).
    let wait = !q.is_empty() && crate::parse_session_id(&q).is_none();
    sessions_step(host, search::Event::Query { query: q.clone(), ask, wait, now });
    let files = files_session(host).is_some().then(|| parse_path_and_line(&q).0).filter(|c| !c.is_empty());
    let file_query = files.clone().unwrap_or_default();
    files_step(host, search::Event::Query { query: file_query, ask: files.is_some(), wait: false, now }, now);
    true
}

fn sessions_step(host: &mut dyn SwitcherHost, event: search::Event<()>) {
    let effects = {
        let sw = host.switcher_mut();
        search::step(&mut sw.seq, &mut sw.sessions, event)
    };
    for effect in effects {
        match effect {
            search::Effect::WakeAt(_) => {}
            search::Effect::Cancel => host.switcher_mut().fetch.cancel(),
            search::Effect::Fetch { attempt, query } => {
                let Some(server) = host.live_server() else { continue };
                let asked = Listed::asked(host.switcher().mode);
                let project = crate::scope::active(host).map(|f| f.id.clone());
                host.switcher_mut().fetch.request(query, move |q| async move { Reply { attempt, items: servers::found(&server, &q, asked, project.as_deref()).await } });
            }
        }
    }
}

/// The files matching the query, in the session's folder (a typed `:line` left out).
fn files_step(host: &mut dyn SwitcherHost, event: search::Event<String>, now: f64) {
    let direct_settle = matches!(event, search::Event::Answered { .. } | search::Event::Failed { .. });
    let effects = {
        let sw = host.switcher_mut();
        let was_loading = sw.files.loading();
        let fx = search::step(&mut sw.seq, &mut sw.files, event);
        // Bump on direct answers/failures and on `Event::Tick` timeout transitions (`Loading -> Failed`)
        // which also replace `settled` in `search::step`.
        if direct_settle || (was_loading && sw.files.failed()) {
            sw.files_settled_rev = sw.files_settled_rev.wrapping_add(1);
        }
        fx
    };
    for effect in effects {
        match effect {
            search::Effect::WakeAt(_) => {}
            search::Effect::Cancel => {
                let sw = host.switcher_mut();
                sw.files_fetch.cancel();
                sw.fixture_find = None;
            }
            search::Effect::Fetch { attempt, query } => {
                let Some(sid) = files_session(host).map(str::to_owned) else { continue };
                let Some(server) = host.live_server() else {
                    // The fixture's folder and `find_files` (files only its server has seen)
                    // are the answer, `find_ms` later as a server's would be (at once without it).
                    let mut items = host.local_workspace_files(&sid, &query, MATCHES);
                    let (extra, find_ms) = host.fixture_find().unwrap_or_default();
                    if !extra.is_empty() {
                        let ranked = rank_file_query_with(&extra, &query, rune::text::compare_names);
                        if ranked.len() > 1 && items.len().saturating_add(ranked.len()) > 16 {
                            let mut seen: HashSet<&str> = HashSet::with_capacity(items.len().saturating_add(ranked.len()));
                            seen.extend(items.iter().map(String::as_str));
                            let keep: Vec<bool> = ranked.iter().map(|path| seen.insert(path.as_str())).collect();
                            drop(seen);
                            items.extend(ranked.into_iter().zip(keep).filter_map(|(path, include)| include.then_some(path)));
                        } else {
                            for path in ranked {
                                if !items.contains(&path) {
                                    items.push(path);
                                }
                            }
                        }
                    }
                    match find_ms {
                        Some(ms) if ms > 0.0 => {
                            let at = now + ms / 1000.0;
                            host.switcher_mut().fixture_find = Some((at, Reply { attempt, items: Ok(items) }));
                        }
                        _ => {
                            let sw = host.switcher_mut();
                            sw.files_settled_rev = sw.files_settled_rev.wrapping_add(1);
                            search::step(&mut sw.seq, &mut sw.files, search::Event::Answered { attempt, items });
                        }
                    }
                    continue;
                };
                let dir = host.session(&sid).map(|s| s.directory.clone()).unwrap_or_default();
                host.switcher_mut().files_fetch.request(query, move |q| async move { Reply { attempt, items: Ok(fetch_live_find(&server, &dir, &q, 100).await) } });
            }
        }
    }
}

/// Steps what the list shows (`shown.rs`) when the query changed, answers landed, or it waits.
fn step_shown(host: &mut dyn SwitcherHost, mut rows: Option<bool>, tx: &mut Tx) -> bool {
    let now = tx.clock();
    let (same_query, waiting_due) = {
        let sw = host.switcher();
        let due = match &sw.shown {
            Shown::Waiting { since, .. } => Some(*since + LOADING_AFTER),
            _ => None,
        };
        (sw.shown.query() == sw.query(), due)
    };
    if waiting_due.is_none() && rows.is_none() && same_query {
        return false;
    }
    if let Some(due) = waiting_due
        && same_query
        && now < due
        && searching(host)
    {
        let h: &dyn SwitcherHost = host;
        let has_rows = *rows.get_or_insert_with(|| !cached_matches_for(h, h.switcher().query()).is_empty());
        if !has_rows {
            return false;
        }
    }
    let q = host.switcher().query().to_owned();
    let mut next = host.switcher().shown.clone();
    next.step(Event::Tick { now });
    if rows.is_some() || next.query() != q || matches!(next, Shown::Waiting { .. }) {
        let has_rows = rows.unwrap_or_else(|| !cached_matches_for(host, &q).is_empty());
        let is_searching = searching(host);
        let failed = host.switcher().failed_now();
        next.step(Event::Seen {
            query: &q,
            rows: has_rows,
            searching: is_searching,
            failed,
            now,
        });
    }
    // "Loading" and "No results" appear in place, as rows do.
    let changed = next != host.switcher().shown;
    if changed {
        host.switcher_mut().shown = next;
        tx.instant();
    }
    changed
}

fn earliest_poll_due(sw: &Switcher) -> Option<f64> {
    let mut earliest = sw.fixture_find.as_ref().map(|(at, _)| *at).filter(|d| d.is_finite());
    if !sw.is_open() {
        return earliest;
    }
    let candidates = [
        match &sw.restore {
            Restore::Restoring { due, .. } => Some(*due),
            Restore::Idle | Restore::Detached { .. } => None,
        },
        sw.sessions.next_due(),
        sw.files.next_due(),
        match &sw.shown {
            Shown::Waiting { since, .. } => Some(*since + LOADING_AFTER),
            _ => None,
        },
    ];
    for due in candidates.into_iter().flatten() {
        if due.is_finite() {
            earliest = Some(earliest.map_or(due, |cur| cur.min(due)));
        }
    }
    earliest
}
