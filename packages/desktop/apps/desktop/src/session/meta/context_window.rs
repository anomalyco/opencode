//! Which of a session's messages Desktop holds. Desktop reads a session's context figure and its
//! Context tab off the messages its timeline has loaded (`client/src/solid/usage.ts`
//! `lastAssistantWithUsage`, `gui-plugins/src/context/tab.tsx` `data.session.message.list`), so
//! both depend on how far the reader has scrolled back:
//!
//! - opening a session reads its newest 40 messages with the Compact timeline, else 20
//!   (`app/src/runtime/server/runtime.tsx:211`, `client/src/solid/data.ts:92,1820-1856`);
//! - while the first assistant message of that read comes before any prompt, one more page of 20,
//!   three at most (`app/src/session/timeline/sync-machine.ts:6-8,138-173,221-229`);
//! - one page of 20 each time the timeline comes within 200 px of its top
//!   (`timeline/history-machine.ts:2,130,245-251`);
//! - every message created after, and nothing older until the next page;
//! - a disconnect forgets every session's pages: its next opening reads afresh (`data.ts:2150-2153`,
//!   `sync.run` keeps a finished read until then, `data.ts:228-234`).
//!
//! Rune's timeline reads in its own steps (`session_pages`: 12, then 68, then 20 per approach),
//! which paint the first screen sooner. So this keeps Desktop's arithmetic over the server's
//! messages Rune has read (their ids, kinds and times, off each page), and finds the oldest message
//! Desktop holds. The header's step and the Context tab both read from there.

#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;
use std::time::Duration;
use rune::time::Instant;
use rustc_hash::FxHashMap;

pub use opencode_kit::model::MessageStub as Stub;
use opencode_kit::model::{MessageStubKind as Kind, SharedStr};

use crate::App;

/// Oldest server message position `(time.created, id)` in `stubs`, matching server pagination
/// order (`opencode_kit::model::parse_messages`).
pub(crate) fn oldest_position(stubs: &[Stub]) -> Option<(i64, String)> {
    stubs
        .iter()
        .filter(|s| !s.id.is_empty())
        .min_by(|a, b| (a.created, a.id.as_str()).cmp(&(b.created, b.id.as_str())))
        .map(|s| (s.created, s.id.as_str().to_owned()))
}

/// Desktop's window of one session.
#[derive(Debug)]
pub struct Window {
    /// When it opened (ms since the epoch): every message created since is held.
    opened: i64,
    /// The newest page read on opening it.
    first: u32,
    /// Older pages of 20 read since: one per approach of the timeline's top.
    older: u32,
    /// The server's messages Rune has read, oldest first, and each one's place.
    stubs: Vec<Stub>,
    places: FxHashMap<SharedStr, usize>,
    start: Start,
    /// Rune has read back to the session's first message.
    first_read: bool,
    sync: Sync,
}

/// The oldest message Desktop holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Start {
    /// Rune hasn't read far enough back to tell (its first read is still landing).
    Unknown,
    /// `stubs[0]` and everything after it.
    At(usize),
}

/// Whether Desktop would read the session afresh at its next opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sync {
    Current,
    /// The connection dropped since it was read.
    Forgotten,
}

/// What the Context tab and the header read of a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Held<'a> {
    /// Not known yet.
    Unknown,
    /// From this message on.
    From(&'a str),
}

impl Window {
    /// Finds the oldest message Desktop holds.
    fn locate(&mut self) {
        let complete = self.first_read;
        let before: Vec<usize> = (0..self.stubs.len()).filter(|&i| self.stubs[i].created <= self.opened).collect();
        let size = first_read(&self.stubs, &before, self.first as usize) + 20 * self.older as usize;
        let n = before.len();
        self.start = if self.stubs.is_empty() || (size >= n && !complete) {
            // Desktop's read reaches as far back as Rune has read, and there may be more.
            Start::Unknown
        } else if size >= n {
            Start::At(0)
        } else {
            Start::At(before[n - size])
        };
    }

    fn holds(&self, id: &str) -> bool {
        match self.start {
            Start::Unknown => true,
            Start::At(from) => self.places.get(id).is_none_or(|&at| at >= from),
        }
    }

    /// Takes a page's messages (newest first): an older page's go before, a newer one's after.
    fn read(&mut self, page: &[Stub], older: bool) {
        let fresh: Vec<Stub> = page
            .iter()
            .rev()
            .filter(|s| !s.id.is_empty() && !self.places.contains_key(&s.id))
            .cloned()
            .collect();
        if fresh.is_empty() {
            return;
        }
        // Keep `places` (id -> index in `stubs`) in step incrementally instead of rebuilding the
        // whole map on every page: an older page shifts every held index by its length, and only
        // the fresh ids are inserted (cloning `SharedStr` bumps the `Arc` refcount with zero
        // duplicate string allocation). `fresh` holds no id already in `places`, so later
        // duplicates within it still win as in a rebuild.
        let added = fresh.len();
        self.stubs.reserve_exact(added);
        let base = if older {
            self.stubs.splice(0..0, fresh);
            for at in self.places.values_mut() {
                *at += added;
            }
            0
        } else {
            let base = self.stubs.len();
            self.stubs.extend(fresh);
            base
        };
        self.places.reserve(added);
        for (i, s) in self.stubs[base..base + added].iter().enumerate() {
            self.places.insert(s.id.clone(), base + i);
        }
    }
}

/// Desktop's first read of `before` (indices into `stubs`, oldest first): `first` of the newest,
/// then pages of 20, three at most, while the first assistant message it read comes before any
/// prompt (`sync-machine.ts` `resolveLeadingAssistant`, `leadingTurnNeedsParent`).
fn first_read(stubs: &[Stub], before: &[usize], first: usize) -> usize {
    let n = before.len();
    let mut size = first.min(n);
    let Some(assistant) = before[n - size..].iter().copied().find(|&i| stubs[i].kind == Kind::Assistant) else { return size };
    let needs_parent = |size: usize| {
        let read = &before[n - size..];
        let prompt = read.iter().position(|&i| stubs[i].kind == Kind::Prompt);
        read.iter().position(|&i| i == assistant).is_some_and(|at| prompt.is_none_or(|p| at < p))
    };
    for _ in 0..3 {
        if size >= n || !needs_parent(size) {
            break;
        }
        size = (size + 20).min(n);
    }
    size
}

/// Each session's window, by `server -> session`, and where the reader stood at the last poll.
#[derive(Default)]
pub struct Windows {
    map: FxHashMap<String, FxHashMap<String, Window>>,
    reader: Reader,
    /// Last verified `(near_top_cell_id, near_top_ver, route_ver, checkout_ver)` while `reader` is
    /// `Away` or `Near`, so steady `poll_context_window` ticks skip `pages.near_top()` (`RefCell::borrow`).
    last_near_top_ver: std::cell::Cell<Option<(u64, u64, u64, u64)>>,
}

impl Windows {
    pub fn retain(&mut self, server: &str, keep: &dyn Fn(&str) -> bool) {
        if let Some(by_id) = self.map.get_mut(server) {
            by_id.retain(|id, _| keep(id));
            if by_id.is_empty() {
                self.map.remove(server);
            } else if by_id.capacity() > by_id.len().saturating_mul(2).max(16) {
                by_id.shrink_to(by_id.len());
            }
        }
        if self.map.capacity() > self.map.len().saturating_mul(2).max(8) {
            self.map.shrink_to(self.map.len());
        }
    }

    pub fn contains(&self, server: &str, id: &str) -> bool {
        self.map.get(server).is_some_and(|by_id| by_id.contains_key(id))
    }

    /// Session ids that currently hold a context window on `server` (zero allocations).
    pub(crate) fn server_ids(&self, server: &str) -> impl Iterator<Item = &str> {
        self.map
            .get(server)
            .into_iter()
            .flat_map(|by_id| by_id.keys().map(String::as_str))
    }

    pub fn forget(&mut self, server: &str, id: &str) {
        if let Some(by_id) = self.map.get_mut(server) {
            by_id.remove(id);
            if by_id.is_empty() {
                self.map.remove(server);
            } else if by_id.capacity() > by_id.len().saturating_mul(2).max(16) {
                by_id.shrink_to(by_id.len());
            }
        }
        if self.map.capacity() > self.map.len().saturating_mul(2).max(8) {
            self.map.shrink_to(self.map.len());
        }
    }

    /// True when any cached context window or active `Reader` state belongs to `server`.
    pub(crate) fn has_server(&self, server: &opencode_kit::servers::ServerKey) -> bool {
        self.map.keys().any(|k| same_server_str(k, server))
            || matches!(
                &self.reader,
                Reader::Near { server: s, .. } | Reader::Landed { server: s, .. } if same_server_str(s, server)
            )
    }

    /// Drops every cached context window for `server` and resets `reader` when it pointed there.
    pub(crate) fn forget_server(&mut self, server: &opencode_kit::servers::ServerKey) {
        self.map.retain(|k, _| !same_server_str(k, server));
        if self.map.is_empty() && self.map.capacity() > 0 {
            self.map.shrink_to_fit();
        } else if self.map.capacity() > self.map.len().saturating_mul(2).max(8) {
            self.map.shrink_to(self.map.len());
        }
        let (next, _) = self.reader.step(ReaderEvent::ForgetServer(server));
        if next != self.reader {
            self.reader = next;
            self.last_near_top_ver.set(None);
        }
    }

    /// Approximate owned heap bytes retained across per-session Desktop context windows.
    #[cfg(feature = "perf-monitor")]
    pub fn estimated_bytes(&self) -> usize {
        self.estimated_bytes_dedup(&mut HashSet::new())
    }

    /// Like [`Self::estimated_bytes`], deduplicating shared `SharedStr` stub IDs against `seen`.
    #[cfg(feature = "perf-monitor")]
    pub fn estimated_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        let mut total = self
            .map
            .capacity()
            .saturating_mul(std::mem::size_of::<String>() + std::mem::size_of::<FxHashMap<String, Window>>() + 1);
        for (srv, by_id) in &self.map {
            total = total
                .saturating_add(srv.capacity())
                .saturating_add(by_id.capacity().saturating_mul(std::mem::size_of::<String>() + std::mem::size_of::<Window>() + 1));
            for (sid, w) in by_id {
                let stubs = w.stubs.iter().fold(
                    w.stubs.capacity().saturating_mul(std::mem::size_of::<Stub>()),
                    |a, st| a.saturating_add(st.id.heap_bytes(seen)),
                );
                let places = w
                    .places
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(SharedStr, usize)>() + 1)
                    .saturating_add(w.places.keys().fold(0usize, |a, k| a.saturating_add(k.heap_bytes(seen))));
                total = total.saturating_add(sid.capacity()).saturating_add(stubs).saturating_add(places);
            }
        }
        match &self.reader {
            Reader::Away => total,
            Reader::Near { server, id } | Reader::Landed { server, id, .. } => {
                total.saturating_add(server.capacity()).saturating_add(id.capacity())
            }
        }
    }
}

/// Where the open timeline's reader stands, so each approach of its top counts once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Reader {
    /// Away from the top.
    #[default]
    Away,
    /// Within 200 px of session `id`'s top on `server`.
    Near { server: String, id: String },
    /// A page of Rune's own landed above the reader (`session_pages` then asks again where the
    /// reader stands): still near the top in the next moment is the same approach, as Desktop's
    /// own page would have moved the reader down.
    Landed { server: String, id: String, at: Instant },
}

/// How long after Rune's page lands its report of the reader's place may take.
const SETTLE: Duration = Duration::from_millis(300);

enum ReaderEvent<'a> {
    Poll { server: &'a str, near: &'a str, now: Instant },
    Landed { server: &'a str, id: &'a str, at: Instant },
    ForgetServer(&'a opencode_kit::servers::ServerKey),
}

impl Reader {
    /// Explicit transition for [`Reader`]: returns the next state and whether a `Poll` started a
    /// new approach of the timeline's top.
    fn step(&self, event: ReaderEvent<'_>) -> (Reader, bool) {
        match event {
            ReaderEvent::Poll { server, near, now } => match (self, near.is_empty()) {
                (Reader::Landed { server: s, at, .. }, true) if s == server && now.duration_since(*at) < SETTLE => {
                    (self.clone(), false)
                }
                (_, true) => (Reader::Away, false),
                (Reader::Near { server: s, id }, false) if s == server && id == near => (self.clone(), false),
                (Reader::Landed { server: s, id, at }, false)
                    if s == server && id == near && now.duration_since(*at) < SETTLE =>
                {
                    (Reader::Near { server: server.to_owned(), id: near.to_owned() }, false)
                }
                (_, false) => (Reader::Near { server: server.to_owned(), id: near.to_owned() }, true),
            },
            ReaderEvent::Landed { server, id, at } => {
                (Reader::Landed { server: server.to_owned(), id: id.to_owned(), at }, false)
            }
            ReaderEvent::ForgetServer(server) => match self {
                Reader::Near { server: s, .. } | Reader::Landed { server: s, .. } if same_server_str(s, server) => {
                    (Reader::Away, false)
                }
                _ => (self.clone(), false),
            },
        }
    }
}

impl App {
    /// Session `id` opened: its window starts now, unless this window holds it from an earlier
    /// opening on the same connection, as Desktop's store keeps a session's pages.
    pub(crate) fn window_opened(&mut self, id: &str) {
        if rune::Tracked::untracked(&self.context_windows)
            .map
            .get(server_str(self))
            .and_then(|m| m.get(id))
            .is_some_and(|w| w.sync == Sync::Current)
        {
            return;
        }
        let first = if self.settings.timeline_detail.preset() == Some(COMPACT) { 40 } else { 20 };
        let srv = server_str(self).to_owned();
        let opened = *self.now_ms;
        let w = self
            .context_windows
            .map
            .entry(srv)
            .or_default()
            .entry(id.to_owned())
            .or_insert_with(|| Window { opened, first, older: 0, stubs: vec![], places: FxHashMap::default(), start: Start::Unknown, first_read: false, sync: Sync::Current });
        if w.sync == Sync::Forgotten {
            (w.opened, w.first, w.older, w.sync) = (opened, first, 0, Sync::Current);
        }
        w.locate();
    }

    /// A page of session `id`'s messages Rune has read (`stubs`, newest first); `first` when it
    /// reached the session's first message (no cursor past it, or fewer than it asked for: the
    /// server hands out a cursor at the end too).
    pub(crate) fn window_read(&mut self, id: &str, stubs: &[Stub], older: bool, first: bool) {
        let srv = server_str(self).to_owned();
        let Some(w) = self.context_windows.map.get_mut(&srv).and_then(|m| m.get_mut(id)) else { return };
        w.read(stubs, older);
        w.first_read |= first && (older || w.stubs.len() == stubs.len());
        w.locate();
    }

    /// The active server's connection came back: its sessions read afresh at their next opening.
    /// The open one keeps what it holds until then, as Desktop's open timeline does.
    pub(crate) fn windows_forgotten(&mut self) {
        let srv = server_str(self);
        let has_current = rune::Tracked::untracked(&self.context_windows)
            .map
            .get(srv)
            .is_some_and(|by_id| by_id.values().any(|w| w.sync == Sync::Current));
        if !has_current {
            return;
        }
        let srv = srv.to_owned();
        if let Some(by_id) = self.context_windows.map.get_mut(&srv) {
            for w in by_id.values_mut() {
                w.sync = Sync::Forgotten;
            }
        }
    }

    /// Each poll: the open session's timeline coming near its top reads Desktop's next page.
    pub(crate) fn poll_context_window(&mut self) -> bool {
        let (nt_id, nt_ver) = rune::Tracked::untracked(&self.pages).near_top_version();
        let near_key = (nt_id, nt_ver, rune::Tracked::version(&self.route), self.checkout.version());
        let unchanged = {
            let cw = rune::Tracked::untracked(&self.context_windows);
            if !matches!(cw.reader, Reader::Landed { .. }) && cw.last_near_top_ver.get() == Some(near_key) {
                return false;
            }
            let srv = server_str(self);
            let near = rune::Tracked::untracked(&self.pages).near_top();
            match &cw.reader {
                Reader::Away if near.is_empty() => {
                    cw.last_near_top_ver.set(Some(near_key));
                    true
                }
                Reader::Near { server, id } if server.as_str() == srv && id.as_str() == &*near => {
                    cw.last_near_top_ver.set(Some(near_key));
                    true
                }
                Reader::Landed { server, at, .. } => {
                    server.as_str() == srv && near.is_empty() && Instant::now().duration_since(*at) < SETTLE
                }
                _ => false,
            }
        };
        if unchanged {
            return false;
        }
        let near = String::from(&*rune::Tracked::untracked(&self.pages).near_top());
        let (reader, approached) = rune::Tracked::untracked(&self.context_windows)
            .reader
            .step(ReaderEvent::Poll { server: server_str(self), near: &near, now: Instant::now() });
        if reader == rune::Tracked::untracked(&self.context_windows).reader {
            if !matches!(reader, Reader::Landed { .. }) {
                rune::Tracked::untracked(&self.context_windows).last_near_top_ver.set(Some(near_key));
            }
            return false;
        }
        let steady = !matches!(reader, Reader::Landed { .. });
        self.context_windows.reader = reader;
        self.context_windows.last_near_top_ver.set(steady.then_some(near_key));
        let Reader::Near { id, .. } = &self.context_windows.reader else { return false };
        // Rune paints a short latest page before the history behind it; standing at the top of
        // that is no reader's approach.
        let read = self.pages.first_read_done(id);
        let srv = server_str(self).to_owned();
        let id = id.clone();
        match self.context_windows.map.get_mut(&srv).and_then(|m| m.get_mut(&id)) {
            Some(w) if approached && read => {
                w.older += 1;
                w.locate();
                true
            }
            _ => false,
        }
    }

    /// A page of Rune's own landed above session `id`'s reader. Ignored unless the checked-out
    /// `(server, id)` matches the routed `Route::Session`, so parked-server `per_server` history
    /// responses (and non-routed sessions) cannot overwrite the active timeline's shared `Reader`.
    pub(crate) fn context_window_landed(&mut self, id: &str) {
        let server = self.checkout.active_untracked();
        if !matches!(
            rune::Tracked::untracked(&self.route),
            crate::Route::Session { server: rsrv, id: rid } if crate::servers::runtime::same_peer_key(rsrv, server) && rid.as_str() == id
        ) {
            return;
        }
        let (next, _) = self.context_windows.reader.step(ReaderEvent::Landed {
            server: server.as_str(),
            id,
            at: Instant::now(),
        });
        self.context_windows.reader = next;
        self.context_windows.last_near_top_ver.set(None);
    }

    /// What Desktop holds of session `id`: none before this window opened it (all of it counts).
    pub fn held(&self, id: &str) -> Option<Held<'_>> {
        let w = self.context_windows.map.get(server_str(self)).and_then(|m| m.get(id))?;
        Some(match w.start {
            Start::Unknown => Held::Unknown,
            Start::At(from) => Held::From(w.stubs[from].id.as_str()),
        })
    }

    /// Whether Desktop holds message `message` of session `id`. A message Rune hasn't read in a
    /// page (one that arrived since) is held.
    pub fn holds(&self, id: &str, message: &str) -> bool {
        self.context_windows
            .map
            .get(server_str(self))
            .and_then(|m| m.get(id))
            .is_none_or(|w| w.holds(message))
    }
}

fn same_server_str(raw: &str, server: &opencode_kit::servers::ServerKey) -> bool {
    raw == server.as_str()
        || (cfg!(target_arch = "wasm32")
            && crate::servers::runtime::same_peer_key(&opencode_kit::servers::ServerKey::new(raw), server))
}

fn server_str(app: &App) -> &str {
    crate::servers::runtime::active(app).as_str()
}

/// `session_view::detail::PRESETS`' Compact.
const COMPACT: usize = 2;
