//! Search sessions across servers (`shell/commands/session-search.tsx`): ⇧⌘F, ⌘O and the Inbox's
//! Archived button search every listed server that isn't down, each its own source, so a slow or
//! failing server never holds back or hides another's sessions. With two servers or more, a
//! session on a server other than the app's own reads "<project> · <server>"
//! (`palette.session.location`), and the rows merge newest first.
//!
//! The server the window works against runs through the palette's own source (`poll.rs`); each
//! other one is a [`Remote`]: the root sessions it had loaded when the search opened, and what its
//! server finds for the query.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;

use opencode_kit::client::Server;
use opencode_kit::model::{self, OptTimestamp, Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_search::query::upsert_latest;
use rune::{Latest, Tx};

use crate::entries::{Action, Entry, Listed, MATCHES, RECENT_SESSIONS, asks_sessions};
use crate::{Reply, SwitcherHost, SwitcherMode, clean_dir, encode, is_automation, project_or_dir, search, title_of};

/// Another server's initial snapshot supplied by the host when opening a cross-server session search.
pub struct RemoteSeed {
    pub server: ServerKey,
    /// What a row calls its server (`servers.tag`): `None` for the app's own.
    pub tag: Option<String>,
    pub conn: Server,
    /// Its root sessions loaded when the search opened.
    pub known: Vec<SessionInfo>,
    /// Clamped recency `(active_ms, idle)` indexed per session id from that server's `recent_page`.
    pub indexed: HashMap<Arc<str>, (i64, i64)>,
    /// Its projects, for each row's name and avatar.
    pub projects: Vec<Project>,
    /// What Quick Open lists of them: this client's used projects, most recently active first,
    /// and the server's others.
    pub used: Vec<Project>,
    pub other: Vec<Project>,
}

/// Another server's source.
pub(crate) struct Remote {
    pub server: ServerKey,
    /// What a row calls its server (`servers.tag`): None for the app's own.
    pub tag: Option<String>,
    conn: Server,
    /// Its root sessions loaded when the search opened, and those its server found since.
    known: Vec<SessionInfo>,
    /// Clamped recency `(active_ms, idle)` indexed per session id (`mergeRootSessionIndex`).
    indexed: HashMap<Arc<str>, (i64, i64)>,
    /// Its projects, for each row's name and avatar.
    pub projects: Vec<Project>,
    /// Its used projects and the others, for Quick Open.
    pub used: Vec<Project>,
    pub other: Vec<Project>,
    /// Which of its sessions its server is asked for.
    asked: Listed,
    source: search::Source<()>,
    fetch: Latest<Reply<SessionInfo>>,
}

impl Remote {
    pub fn project(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    pub fn session(&self, id: &str) -> Option<&SessionInfo> {
        self.known.iter().find(|s| s.id == id)
    }

    pub(crate) fn estimated_bytes(
        &self,
        seen_bytes: &mut std::collections::HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut std::collections::HashSet<usize>) -> usize,
    ) -> usize {
        let mut total = self.tag.as_ref().map_or(0, String::capacity);
        total = total.saturating_add(self.known.capacity().saturating_mul(size_of::<SessionInfo>()));
        for s in &self.known {
            total = total.saturating_add(session_bytes(s, seen_bytes));
        }
        total = total.saturating_add(
            self.indexed
                .capacity()
                .saturating_mul(size_of::<Arc<str>>() + size_of::<(i64, i64)>() + 1),
        );
        for id in self.indexed.keys() {
            if !id.is_empty() && seen_bytes.insert(Arc::as_ptr(id).cast::<()>().addr()) {
                total = total.saturating_add(id.len());
            }
        }
        total
            .saturating_add(crate::bytes::projects_vec_bytes(&self.projects, seen_bytes))
            .saturating_add(crate::bytes::projects_vec_bytes(&self.used, seen_bytes))
            .saturating_add(crate::bytes::projects_vec_bytes(&self.other, seen_bytes))
            .saturating_add(self.source.estimated_bytes(|_| 0))
    }

    /// Its copy of session `id` says `archived` now.
    pub(crate) fn set_archived(&mut self, id: &str, archived: Option<i64>) {
        for s in self.known.iter_mut().filter(|s| s.id == id) {
            s.set_archived(OptTimestamp::from_option(archived));
        }
    }

    pub fn loading(&self, q: &str) -> bool {
        self.source.query() != Some(q) || self.source.loading()
    }

    fn active_ms(&self, s: &SessionInfo) -> i64 {
        match self.indexed.get(s.id.as_str()) {
            Some(&(indexed_updated, indexed_idle)) if s.idle.unwrap_or(0) <= indexed_idle => indexed_updated,
            _ => s.active_ms(),
        }
    }
}

/// The searches take two servers or more to show a server's name.
pub fn tag(host: &dyn SwitcherHost, key: &ServerKey, servers: usize) -> Option<String> {
    let local = key.is_sidecar() && host.live_server().is_none_or(|s| s.is_local());
    (servers >= 2 && !local).then(|| host.server_label(key))
}

/// The servers the search reads besides the window's own: the visible ones that aren't down and
/// that the window has a half of.
pub(crate) fn open(host: &mut dyn SwitcherHost) -> Vec<Remote> {
    let mode = host.switcher().mode;
    if !matches!(mode, SwitcherMode::All | SwitcherMode::Sessions | SwitcherMode::Archived | SwitcherMode::QuickOpen) || host.live_server().is_none() {
        return Vec::new();
    }
    let asked = Listed::asked(mode);
    let waker = host.waker();
    host.remote_server_seeds(mode == SwitcherMode::Archived).into_iter().map(|seed| remote(seed, asked, waker.clone())).collect()
}

fn remote(seed: RemoteSeed, asked: Listed, waker: Option<rune::Waker>) -> Remote {
    Remote {
        server: seed.server,
        tag: seed.tag,
        conn: seed.conn,
        known: seed.known,
        indexed: seed.indexed,
        projects: seed.projects,
        used: seed.used,
        other: seed.other,
        asked,
        source: search::Source::default(),
        fetch: waker.map_or_else(Latest::default, Latest::new),
    }
}

/// Stories: an open search reads `seeds` as its other servers, without asking them anything.
pub fn stage_remotes(host: &mut dyn SwitcherHost, seeds: Vec<RemoteSeed>) {
    let asked = Listed::asked(host.switcher().mode);
    host.switcher_mut().remotes = seeds.into_iter().map(|seed| remote(seed, asked, None)).collect();
}

/// What the window's own server's rows add: its name, once two servers or more are searched.
pub(crate) fn own_tag(host: &dyn SwitcherHost) -> Option<String> {
    let key = host.active_server();
    let count = host.switcher().remotes.len() + 1;
    tag(host, &key, count)
}

/// "<project> · <server>".
pub(crate) fn located(project: &str, tag: Option<&str>) -> String {
    match tag {
        Some(server) => opencode_i18n::t!("palette.session.location", project = project, server = server),
        None => project.to_owned(),
    }
}

/// The other servers' sessions for `q`, as the palette's own rows (`createServerSessionEntries`).
pub(crate) fn remote_matches(host: &dyn SwitcherHost, q: &str, group: &'static str, listed: Listed) -> Vec<Entry> {
    let needle = q.trim().to_lowercase();
    let exact_id = crate::parse_session_id(q);
    let remotes = &host.switcher().remotes;
    let mut out = Vec::new();
    for r in remotes {
        let mut rows: Vec<&SessionInfo> = r
            .known
            .iter()
            .filter(|i| {
                let exact = exact_id == Some(i.id.as_str());
                (listed.has(i.is_archived()) || exact) && !(needle.is_empty() && is_automation(&i.title))
            })
            .collect();
        rows.sort_unstable_by_key(|&a| (Reverse(r.active_ms(a)), a.id.as_str()));
        for ses in rows {
            let (project_id, project) = project_of(r, ses);
            let title = title_of(ses);
            // Match title or session ID (`shell/commands/palette.ts:412-416`, `opencode#67779`).
            let exact = exact_id == Some(ses.id.as_str());
            if !needle.is_empty()
                && !exact
                && !contains_fold(&title, &needle)
                && !contains_fold(ses.id.as_str(), &needle)
            {
                continue;
            }
            out.push(Entry {
                key: format!("session:{}:{}", r.server, ses.id),
                action: Action::RemoteSession { server: r.server.clone(), id: ses.id.to_string() },
                title,
                project: project_id,
                description: located(&project, r.tag.as_deref()),
                hint: None,
                chord: None,
                group,
                updated: Some(r.active_ms(ses)),
                open: host.is_tab_open(Some(&r.server), &ses.id),
                archived: ses.is_archived(),
            });
            if out.len() >= if needle.is_empty() { RECENT_SESSIONS } else { MATCHES } * remotes.len() {
                break;
            }
        }
    }
    out
}

/// The other servers' searches are still out for the typed query.
pub(crate) fn remotes_searching(host: &dyn SwitcherHost, q: &str) -> bool {
    asks_sessions(host, q) && host.switcher().remotes.iter().any(|r| r.loading(q))
}

/// Each poll: their answers land, a due debounce or timeout steps, and a new query goes out.
pub(crate) fn poll_remotes(host: &mut dyn SwitcherHost, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    let q = host.switcher().query().to_owned();
    let ask_base = asks_sessions(host, &q);
    let healthy: Vec<bool> = host.switcher().remotes.iter().map(|r| !host.server_health_failed(&r.server)).collect();
    let sw = host.switcher_mut();
    let mut seq = std::mem::take(&mut sw.seq);
    for (r, ok) in sw.remotes.iter_mut().zip(healthy) {
        let before = r.source.status();
        if let Some(reply) = r.fetch.take() {
            let exact_id = crate::parse_session_id(&q);
            let event = match reply.items {
                Ok(sessions) => {
                    let roots: Vec<SessionInfo> = sessions
                        .into_iter()
                        .filter(|i| i.parent.is_none() || exact_id == Some(i.id.as_str()))
                        .collect();
                    for s in &roots {
                        let next_idle = s.idle.unwrap_or(0);
                        r.indexed
                            .entry(s.id.clone_arc())
                            .and_modify(|(t, idle)| {
                                if next_idle > *idle {
                                    *t = s.active_ms();
                                    *idle = next_idle;
                                }
                            })
                            .or_insert_with(|| (s.active_ms(), next_idle));
                    }
                    upsert_latest(&mut r.known, roots, |a, b| a.id == b.id, |s| s.updated);
                    search::Event::Answered { attempt: reply.attempt, items: Vec::new() }
                }
                Err(()) => search::Event::Failed { attempt: reply.attempt },
            };
            let fx = search::step(&mut seq, &mut r.source, event);
            run(r, fx, tx);
            changed = true;
        }
        let fx = search::step(&mut seq, &mut r.source, search::Event::Tick { now });
        run(r, fx, tx);
        let ask = ask_base && ok;
        if r.source.query() != Some(q.as_str()) || (!ask && r.source.loading()) {
            let wait = !q.is_empty() && crate::parse_session_id(&q).is_none();
            let fx = search::step(&mut seq, &mut r.source, search::Event::Query { query: q.clone(), ask, wait, now });
            run(r, fx, tx);
        }
        changed |= before != r.source.status();
    }
    sw.seq = seq;
    changed
}

fn run(r: &mut Remote, fx: rune::machine::Effects<search::Effect>, tx: &mut Tx) {
    for effect in fx {
        match effect {
            search::Effect::WakeAt(due) => tx.wake_at(due),
            search::Effect::Cancel => r.fetch.cancel(),
            search::Effect::Fetch { attempt, query } => {
                let server = r.conn.clone();
                let asked = r.asked;
                r.fetch.request(query, move |q| Reply { attempt, items: found(&server, &q, asked) });
            }
        }
    }
}

/// What `server` finds for `q` among the sessions `asked` for: its root sessions whose titles
/// match, 50 of them, and the session a pasted id names (`looksLikeSessionID`), which finds its
/// session even when no title matches. Asked for both, the archived ones are a page of their own:
/// archiving moves a session's time, so one list would let sessions archived lately crowd the
/// others out of its 50; and that page failing drops only the archived rows
/// (`session-search.tsx:34-42`). Err when the list failed and no id was found
/// (`palette.ts:344-347`).
pub(crate) fn found(server: &Server, q: &str, asked: Listed) -> Result<Vec<SessionInfo>, ()> {
    let page = |archived: bool| server.get(&format!("/api/session?parentID=null&archived={archived}&limit=50&search={}", encode(q))).map(|v| model::parse_sessions(&v)).map_err(|_| ());
    let exact = || {
        crate::parse_session_id(q)
            .and_then(|id| server.get(&format!("/api/session/{}", encode(id))).ok())
            .map(|v| model::parse_session(v.get("data").unwrap_or(&v)))
    };
    let (listed, exact) = match asked {
        Listed::Active => (page(false), exact()),
        Listed::Archived => (page(true), exact()),
        // A page has no threads: one request after another.
        #[cfg(target_arch = "wasm32")]
        Listed::Both => (page(false).map(|mut active| {
            active.extend(page(true).unwrap_or_default());
            active
        }), exact()),
        // Both pages and the id at once, as official's `Promise.all`.
        #[cfg(not(target_arch = "wasm32"))]
        Listed::Both => std::thread::scope(|scope| {
            let archived = scope.spawn(|| page(true));
            let named = scope.spawn(exact);
            let active = page(false);
            let archived = archived.join().unwrap_or(Err(())).unwrap_or_default();
            (active.map(|mut active| {
                active.extend(archived);
                active
            }), named.join().unwrap_or(None))
        }),
    };
    if listed.is_err() && exact.is_none() {
        return Err(());
    }
    let mut sessions: Vec<SessionInfo> = exact.into_iter().collect();
    sessions.extend(listed.unwrap_or_default());
    Ok(sessions)
}

/// The project a row names: one rooted at the session's folder, else the session's own project,
/// else its folder's name (`projectForSession`).
fn project_of(r: &Remote, ses: &SessionInfo) -> (String, String) {
    let dir = clean_dir(&ses.directory);
    let project = r.projects.iter().find(|p| clean_dir(&p.directory) == dir).or_else(|| r.project(&ses.project).filter(|_| ses.project != "global"));
    (project.map(|p| p.id.clone()).unwrap_or_default(), project_or_dir(project, &ses.directory))
}

fn contains_fold(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle_lower.is_ascii() {
        hay.as_bytes()
            .windows(needle_lower.len())
            .any(|w| w.eq_ignore_ascii_case(needle_lower.as_bytes()))
    } else {
        hay.to_lowercase().contains(needle_lower)
    }
}
