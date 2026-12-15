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
use rune::{Latest, Tx, Waker};

use crate::search;
use crate::MentionsHost;

/// The directory list's search state, scoped to the server it searched so rows never bleed
/// across servers.
#[derive(Default)]
pub struct State {
    pub search: search::Search,
    seq: Seq,
    server: Option<ServerKey>,
    fetch: Latest<(ServerKey, Attempt, Option<Vec<String>>)>,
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

    /// Closes the search when `server`'s connection is removed or replaced.
    pub fn forget(&mut self, server: &ServerKey) {
        if self.server.as_ref() == Some(server) {
            search::step(&mut self.seq, &mut self.search, search::Event::Closed);
            self.fetch.cancel();
            self.server = None;
        }
    }
}

/// The rows for `query`: the typed path itself when it names a directory with nothing left to
/// match, then the directories under its parent matched by prefix. `None` when the server
/// couldn't list the folder (the list keeps the last rows meanwhile).
pub fn rows(server: &Server, directory: &str, home: &str, query: &str) -> Option<Vec<String>> {
    let search = completion_search(query, directory, home);
    let listing = server.list_directory(directory, &search.directory)?;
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

/// The open list's search follows its query (`context.changed`), or closes with it
/// (`context.closed`).
pub fn sync(host: &mut dyn MentionsHost, query: Option<&str>, tx: &mut Tx) {
    let now = tx.clock();
    let live = host.is_live();
    let server_key = host.server_key();
    if query.is_none() && matches!(host.mentions().directory.search, search::Search::Closed) {
        return;
    }
    let effects = {
        let d = &mut host.mentions_mut().directory;
        if d.server.as_ref() != Some(&server_key) {
            search::step(&mut d.seq, &mut d.search, search::Event::Closed);
            d.server = Some(server_key);
        }
        match query {
            Some(query) => search::step(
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
            ),
            None => search::step(&mut d.seq, &mut d.search, search::Event::Closed),
        }
    };
    run(host, effects, tx);
}

fn run(host: &mut dyn MentionsHost, effects: impl IntoIterator<Item = search::Effect>, tx: &mut Tx) {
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
    let home = host.directory_home(&directory);
    for effect in effects {
        match effect {
            search::Effect::WakeAt(due) => tx.wake_at(due),
            search::Effect::SearchFiles { attempt, query, .. } => {
                let (server, server_key, directory, home) = (server.clone(), server_key.clone(), directory.clone(), home.clone());
                host.mentions_mut().directory.fetch.request(query, move |query| {
                    (server_key, attempt, rows(&server, &directory, &home, &query))
                });
            }
            // A directory list never searches sessions.
            search::Effect::SearchSessions { .. } => {}
        }
    }
}

/// Takes in what the directory search answered and the timers that came due; whether anything
/// changed. The open list's rows land with this frame, without fading in or sliding.
pub fn poll(host: &mut dyn MentionsHost, tx: &mut Tx) -> bool {
    let now = tx.clock();
    let (fetched, due) = {
        let d = &host.mentions().directory;
        (d.fetch.take(), d.search.next_due().is_some_and(|due| now + 1e-9 >= due))
    };
    if fetched.is_none() && !due {
        return false;
    }
    let (changed, effects) = {
        let d = &mut host.mentions_mut().directory;
        let mut changed = false;
        let mut effects = Effects::none();
        if let Some((srv, attempt, paths)) = fetched
            && d.server.as_ref() == Some(&srv)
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
    host.mentions().directory.search.files().to_vec()
}

/// Whether the listed rows answer an earlier query, so the keys can't highlight or pick them.
pub fn stale(host: &dyn MentionsHost, query: &str) -> bool {
    host.mentions().directory.search.files_stale(query)
}

/// Closes the directory search and its timers.
pub fn close(host: &mut dyn MentionsHost) {
    if matches!(host.mentions().directory.search, search::Search::Closed) {
        return;
    }
    let d = &mut host.mentions_mut().directory;
    search::step(&mut d.seq, &mut d.search, search::Event::Closed);
    d.fetch.cancel();
}
