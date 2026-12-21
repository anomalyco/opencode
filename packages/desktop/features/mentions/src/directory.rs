//! The `/cd` directory list's search (`composer/directory-completion.ts`, Desktop's
//! `searchDirectories` in `composer/model.ts`). It is the mention file search over a literal
//! path: an empty query lists the session's folder, a space stays in the path, and each answer
//! is the row paths as typed (`~/code/`, `../`, `/usr/local/`).
//!
//! The paths come from the server's `/api/fs/list`, listed under the session's folder
//! (`listPickerDirectory`, `workspaces/selection/domain.ts:422-437`).

use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use opencode_kit::servers::fs::{Kind, completion_exact, completion_matches, completion_search};
use rune::machine::{Attempt, Effects, Seq};
use rune::{Tx, WakeKey, Waker};

use crate::MentionsHost;
use crate::search;
use crate::search_runtime::FetchSlot;

/// Unique even ASCII `WakeKey` (`b"mntn_dir"`, LSB `0`) for `/cd` directory search debounce and timeout wakes.
const MENTIONS_DIR_WAKE_KEY: WakeKey = WakeKey::new(0x6d6e_746e_5f64_6972);

type DirectoryReply = (ServerKey, String, Attempt, Option<Vec<String>>);

/// The directory list's search state, scoped to the server and directory it searched so rows never
/// bleed across servers or folders.
#[derive(Default)]
pub struct State {
    pub search: search::Search,
    seq: Seq,
    server: Option<ServerKey>,
    directory: Option<String>,
    fetch: FetchSlot<DirectoryReply>,
}

impl State {
    /// Connects the waker to the listing fetch.
    pub fn set_waker(&mut self, waker: Waker) {
        self.fetch.set_waker(waker);
    }

    /// True when a `/cd` directory listing fetch is still running or awaiting debounce.
    pub fn is_pending(&self) -> bool {
        self.fetch.is_pending()
    }

    pub(crate) fn server(&self) -> Option<&ServerKey> {
        self.server.as_ref()
    }

    pub(crate) fn directory_capacity(&self) -> usize {
        self.directory.as_ref().map_or(0, String::capacity)
    }

    pub(crate) fn has_server(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
        self.server.as_ref().is_some_and(|s| same_peer(s, server))
    }

    fn reset(&mut self) {
        search::step(&mut self.seq, &mut self.search, search::Event::Closed);
        self.fetch.cancel();
        self.server = None;
        self.directory = None;
    }

    /// Closes the search when `server`'s connection (or an alias matching `same_peer`) is removed
    /// or replaced.
    pub fn forget(&mut self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) {
        if self.has_server(server, same_peer) {
            self.reset();
        }
    }
}

/// The rows for `query`: the typed path itself when it names a directory with nothing left to
/// match, then the directories under its parent matched by prefix. `None` when the server
/// couldn't list the folder (the list keeps the last rows meanwhile).
pub async fn rows(server: &Server, directory: &str, home: &str, query: &str) -> Option<Vec<String>> {
    let search = completion_search(query, directory, home);
    let listing = server.list_directory(directory, &search.directory).await?;
    let mut rows = Vec::new();
    if let Some(exact) = completion_exact(query, &search) {
        rows.push(exact);
    }
    rows.extend(
        listing
            .entries
            .into_iter()
            .filter(|entry| entry.kind == Kind::Directory && completion_matches(&entry.name, &search.query))
            .map(|entry| format!("{}{}/", search.prefix, entry.name)),
    );
    Some(rows)
}

fn matches_host(host: &dyn MentionsHost) -> bool {
    let d = &host.mentions().directory;
    let server = host.server_key();
    let directory = host.active_directory();
    d.server.as_ref().is_some_and(|s| host.same_peer_key(s, &server))
        && d.directory.as_deref() == Some(directory.as_str())
}

/// The open list's search follows its query (`context.changed`), or closes with it
/// (`context.closed`).
pub fn sync(host: &mut dyn MentionsHost, query: Option<&str>, tx: &mut Tx) {
    let Some(query) = query else {
        close(host);
        host.mentions().directory.fetch.disarm_wake(MENTIONS_DIR_WAKE_KEY, tx);
        return;
    };
    let now = tx.clock();
    let live = host.is_live();
    let server_key = host.server_key();
    let directory = host.active_directory();
    let same_scope = {
        let d = &host.mentions().directory;
        d.server.as_ref().is_some_and(|s| host.same_peer_key(s, &server_key))
            && d.directory.as_deref() == Some(directory.as_str())
    };
    let effects = {
        let d = &mut host.mentions_mut().directory;
        if !same_scope {
            d.reset();
            d.server = Some(server_key);
            d.directory = Some(directory);
        }
        search::step(
            &mut d.seq,
            &mut d.search,
            search::Event::Changed {
                query,
                root: search::FileRoot::Workspace,
                files: live,
                sessions: false,
                literal: true,
                now,
            },
        )
    };
    run(host, effects, tx);
}

fn run(host: &mut dyn MentionsHost, effects: impl IntoIterator<Item = search::Effect>, tx: &mut Tx) {
    let Some(server) = host.live_server() else {
        let mut cancelled_files = false;
        for effect in effects {
            match effect {
                search::Effect::WakeAt(_) | search::Effect::SearchSessions { .. } => {}
                search::Effect::SearchFiles { .. } => cancelled_files = true,
            }
        }
        if cancelled_files {
            let d = &mut host.mentions_mut().directory;
            d.fetch.cancel();
            search::step(&mut d.seq, &mut d.search, search::Event::Cancelled { files: true, sessions: false });
            d.fetch.sync_wake(MENTIONS_DIR_WAKE_KEY, d.search.next_due(), tx);
        } else {
            let d = &host.mentions().directory;
            d.fetch.sync_wake(MENTIONS_DIR_WAKE_KEY, d.search.next_due(), tx);
        }
        return;
    };
    let server_key = host.server_key();
    let directory = host.active_directory();
    let home = host.directory_home(&directory);
    for effect in effects {
        match effect {
            search::Effect::WakeAt(_) | search::Effect::SearchSessions { .. } => {}
            search::Effect::SearchFiles { attempt, query, .. } => {
                let (server, server_key, directory, home) = (server.clone(), server_key.clone(), directory.clone(), home.clone());
                host.mentions_mut().directory.fetch.request(query, move |query| async move {
                    let found = rows(&server, &directory, &home, &query).await;
                    (server_key, directory, attempt, found)
                });
            }
        }
    }
    let d = &host.mentions().directory;
    d.fetch.sync_wake(MENTIONS_DIR_WAKE_KEY, d.search.next_due(), tx);
}

/// Takes in what the directory search answered and the timers that came due; whether anything
/// changed. The open list's rows land with this frame, without fading in or sliding.
pub fn poll(host: &mut dyn MentionsHost, tx: &mut Tx) -> bool {
    let (fetched, due, open, now) = {
        let d = &host.mentions().directory;
        let open = !matches!(d.search, search::Search::Closed);
        if !open && !d.fetch.is_armed() {
            d.fetch.disarm_wake(MENTIONS_DIR_WAKE_KEY, tx);
            return false;
        }
        let now = tx.clock();
        (
            d.fetch.take(),
            open && d.search.next_due().is_some_and(|due| now + 1e-9 >= due),
            open,
            now,
        )
    };
    if fetched.is_none() && !due {
        if open && !matches_host(host) {
            let d = &mut host.mentions_mut().directory;
            d.reset();
            d.fetch.disarm_wake(MENTIONS_DIR_WAKE_KEY, tx);
            tx.instant();
            host.refresh_suggestions(tx);
            return true;
        }
        let d = &host.mentions().directory;
        d.fetch.sync_wake(MENTIONS_DIR_WAKE_KEY, d.search.next_due(), tx);
        return false;
    }
    let active_server = host.server_key();
    let active_dir = host.active_directory();
    let (scope_matches, reply_matches) = {
        let d = &host.mentions().directory;
        let scope_matches = d.server.as_ref().is_some_and(|cur| host.same_peer_key(cur, &active_server))
            && d.directory.as_deref() == Some(active_dir.as_str());
        let reply_matches = scope_matches
            && fetched.as_ref().is_some_and(|(srv, dir, ..)| {
                d.server.as_ref().is_some_and(|cur| host.same_peer_key(cur, srv))
                    && host.same_peer_key(&active_server, srv)
                    && dir == &active_dir
            });
        (scope_matches, reply_matches)
    };
    if !scope_matches {
        if open {
            let d = &mut host.mentions_mut().directory;
            d.reset();
            d.fetch.disarm_wake(MENTIONS_DIR_WAKE_KEY, tx);
            tx.instant();
            host.refresh_suggestions(tx);
            return true;
        }
        host.mentions().directory.fetch.disarm_wake(MENTIONS_DIR_WAKE_KEY, tx);
        return false;
    }
    if !reply_matches && !due {
        let d = &host.mentions().directory;
        d.fetch.sync_wake(MENTIONS_DIR_WAKE_KEY, d.search.next_due(), tx);
        return false;
    }
    let (changed, effects) = {
        let d = &mut host.mentions_mut().directory;
        let mut changed = false;
        let mut effects = Effects::none();
        if reply_matches
            && let Some((_, _, attempt, paths)) = fetched
        {
            let before = d.search.clone();
            effects.extend(search::step(&mut d.seq, &mut d.search, search::Event::Files { attempt, paths }));
            changed |= d.search != before;
        }
        if d.search.next_due().is_some_and(|due| now + 1e-9 >= due) {
            let before = d.search.clone();
            effects.extend(search::step(&mut d.seq, &mut d.search, search::Event::Due { now }));
            changed |= d.search != before;
        }
        (changed, effects)
    };
    run(host, effects, tx);
    if changed {
        tx.instant();
        host.refresh_suggestions(tx);
    }
    changed
}

/// The rows to list: this query's, or the last one's while the next search runs.
pub fn paths(host: &dyn MentionsHost) -> Vec<String> {
    if !matches_host(host) {
        return Vec::new();
    }
    host.mentions().directory.search.files().to_vec()
}

/// Whether the listed rows answer an earlier query, so the keys can't highlight or pick them.
pub fn stale(host: &dyn MentionsHost, query: &str) -> bool {
    !matches_host(host) || host.mentions().directory.search.files_stale(query)
}

/// Closes the directory search and its timers.
pub fn close(host: &mut dyn MentionsHost) {
    let d = &host.mentions().directory;
    if matches!(d.search, search::Search::Closed)
        && !d.fetch.is_pending()
        && d.server.is_none()
        && d.directory.is_none()
    {
        return;
    }
    host.mentions_mut().directory.reset();
}
