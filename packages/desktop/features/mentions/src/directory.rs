//! The `/cd` directory list's search (`composer/directory-completion.ts`, Desktop's
//! `searchDirectories` in `composer/model.ts`). It is the mention file search over a literal
//! path: an empty query lists the session's folder, a space stays in the path, and each answer
//! is the row paths as typed (`~/code/`, `../`, `/usr/local/`).
//!
//! The paths come from the server's `/api/fs/list`, listed under the session's folder
//! (`listPickerDirectory`, `workspaces/selection/domain.ts:422-437`).

use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::servers::fs::{Kind, completion_exact, completion_matches, completion_search};
#[cfg(target_arch = "wasm32")]
use opencode_kit::servers::fs::{CompletionSearch, completion_exact, completion_matches, list_dir_paths};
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

#[cfg(target_arch = "wasm32")]
fn norm_drive(input: &str) -> String {
    let bytes = input.as_bytes();
    let is_sep = |b: u8| b == b'/' || b == b'\\';
    let mut out = String::with_capacity(input.len() + 1);
    let start = if bytes.len() >= 2 && is_sep(bytes[0]) && is_sep(bytes[1]) && !bytes.get(2).copied().is_some_and(is_sep) {
        out.push_str("//");
        2
    } else {
        0
    };
    let mut prev_sep = false;
    for ch in input[start..].chars() {
        if ch == '/' || ch == '\\' {
            if !prev_sep {
                out.push('/');
                prev_sep = true;
            }
        } else {
            out.push(ch);
            prev_sep = false;
        }
    }
    let ob = out.as_bytes();
    if ob.len() == 2 && ob[0].is_ascii_alphabetic() && ob[1] == b':' {
        out.push('/');
    }
    out
}

#[cfg(target_arch = "wasm32")]
fn root_prefix_len(norm: &str) -> usize {
    if let Some(rest) = norm.strip_prefix("//") {
        let mut parts = rest.split('/');
        return match (parts.next(), parts.next()) {
            (Some(server), Some(share)) if !server.is_empty() && !share.is_empty() => 3 + server.len() + share.len(),
            _ => 2,
        };
    }
    let b = norm.as_bytes();
    if b.first() == Some(&b'/') {
        return 1;
    }
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/' {
        return 3;
    }
    0
}

/// `wasm32`-only equivalent of `opencode_kit::servers::fs::absolute_path` kept local to
/// `mentions_search` so `rune split` does not hoist `fs::{absolute_path, canonical, root}` into
/// eager `shared.wasm` solely for `[mentions_search + remote_picker]`.
#[cfg(target_arch = "wasm32")]
pub(crate) fn picker_absolute_path(input: &str, current: &str) -> String {
    let value = norm_drive(input);
    let combined = if root_prefix_len(&value) > 0 {
        value
    } else {
        let base = norm_drive(current);
        let base_trim = if base.len() == root_prefix_len(&base) { base.as_str() } else { base.trim_end_matches('/') };
        let rel_trim = value.trim_end_matches('/');
        if base_trim.is_empty() {
            rel_trim.to_owned()
        } else if rel_trim.is_empty() {
            base_trim.to_owned()
        } else {
            let mut joined = String::with_capacity(base_trim.len() + 1 + rel_trim.len());
            joined.push_str(base_trim);
            if !base_trim.ends_with('/') {
                joined.push('/');
            }
            joined.push_str(rel_trim);
            joined
        }
    };
    let rlen = root_prefix_len(&combined);
    let mut segs: Vec<&str> = Vec::new();
    for part in combined[rlen..].split('/') {
        match part {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            p => segs.push(p),
        }
    }
    let mut out = String::with_capacity(combined.len());
    out.push_str(&combined[..rlen]);
    for (i, seg) in segs.iter().enumerate() {
        if i > 0 || (!out.is_empty() && !out.ends_with('/')) {
            out.push('/');
        }
        out.push_str(seg);
    }
    if let [only] = segs.as_slice() {
        let sb = only.as_bytes();
        if sb.len() == 2 && sb[0].is_ascii_alphabetic() && sb[1] == b':' {
            out.push('/');
        }
    }
    out
}

#[cfg(target_arch = "wasm32")]
fn picker_completion_scoped(query: &str, root: &str, prefix: &str) -> CompletionSearch {
    let Some(separator) = query.rfind('/') else {
        return CompletionSearch { directory: root.to_owned(), prefix: prefix.to_owned(), query: query.to_owned() };
    };
    let parent = &query[..=separator];
    CompletionSearch { directory: picker_absolute_path(parent, root), prefix: [prefix, parent].concat(), query: query[separator + 1..].to_owned() }
}

#[cfg(target_arch = "wasm32")]
fn picker_completion_search(query: &str, directory: &str, home: &str) -> CompletionSearch {
    if query == "~" {
        return CompletionSearch { directory: home.to_owned(), prefix: "~/".to_owned(), query: String::new() };
    }
    if let Some(rest) = query.strip_prefix("~/") {
        return picker_completion_scoped(rest, home, "~/");
    }
    if query.split('/').all(|s| s == "..") {
        return CompletionSearch { directory: picker_absolute_path(query, directory), prefix: format!("{query}/"), query: String::new() };
    }
    if let Some(rest) = query.strip_prefix('/') {
        let norm = norm_drive(directory);
        let rlen = root_prefix_len(&norm);
        return picker_completion_scoped(rest, if rlen == 0 { "/" } else { &norm[..rlen] }, "/");
    }
    picker_completion_scoped(query, directory, "")
}

/// The rows for `query`: the typed path itself when it names a directory with nothing left to
/// match, then the directories under its parent matched by prefix. `None` when the server
/// couldn't list the folder (the list keeps the last rows meanwhile).
pub async fn rows(server: &Server, directory: &str, home: &str, query: &str) -> Option<Vec<String>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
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
    #[cfg(target_arch = "wasm32")]
    {
        let search = picker_completion_search(query, directory, home);
        let (location, dirs) = list_dir_paths(server, directory, &search.directory).await?;
        let mut rows = Vec::new();
        if let Some(exact) = completion_exact(query, &search) {
            rows.push(exact);
        }
        for path in dirs {
            let absolute = picker_absolute_path(&path, &location);
            let name = opencode_kit::path::basename(&absolute);
            if completion_matches(name, &search.query) {
                rows.push(format!("{}{name}/", search.prefix));
            }
        }
        Some(rows)
    }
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
            let (stepped, next) = search::step_changed(&mut d.seq, &mut d.search, search::Event::Files { attempt, paths });
            effects.extend(next);
            changed |= stepped;
        }
        if d.search.next_due().is_some_and(|due| now + 1e-9 >= due) {
            let (stepped, next) = search::step_changed(&mut d.seq, &mut d.search, search::Event::Due { now });
            effects.extend(next);
            changed |= stepped;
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
