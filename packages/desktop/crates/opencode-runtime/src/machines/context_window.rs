//! Pure Desktop context-window arithmetic and reader top-approach state machine.
//!
//! Tracks which of a session's messages Desktop holds (`client/src/solid/usage.ts`
//! `lastAssistantWithUsage`, `gui-plugins/src/context/tab.tsx` `data.session.message.list`) over
//! the server's messages Rune has read (their ids, kinds, and times, off each page):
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

use std::cell::Cell;
use std::collections::HashSet;
use std::time::Duration;

pub use opencode_kit::model::MessageStub as Stub;
use opencode_kit::model::{MessageStubKind as Kind, SharedStr};
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rustc_hash::FxHashMap;

/// Oldest server message position `(time.created, id)` in `stubs`, matching server pagination
/// order (`opencode_kit::model::parse_messages`).
pub fn oldest_position(stubs: &[Stub]) -> Option<(i64, String)> {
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
    last_near_top_ver: Cell<Option<(u64, u64, u64, u64)>>,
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
    pub fn server_ids(&self, server: &str) -> impl Iterator<Item = &str> {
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
    pub fn has_server(&self, server: &ServerKey, same_server: impl Fn(&str, &ServerKey) -> bool) -> bool {
        self.map.keys().any(|k| same_server(k, server))
            || matches!(
                &self.reader,
                Reader::Near { server: s, .. } | Reader::Landed { server: s, .. } if same_server(s, server)
            )
    }

    /// Drops every cached context window for `server` and resets `reader` when it pointed there.
    pub fn forget_server(&mut self, server: &ServerKey, same_server: impl Fn(&str, &ServerKey) -> bool) {
        self.map.retain(|k, _| !same_server(k, server));
        if self.map.is_empty() && self.map.capacity() > 0 {
            self.map.shrink_to_fit();
        } else if self.map.capacity() > self.map.len().saturating_mul(2).max(8) {
            self.map.shrink_to(self.map.len());
        }
        let matches_server = |s: &str| same_server(s, server);
        let (next, _) = self.reader.step(ReaderEvent::ForgetServer(&matches_server));
        if next != self.reader {
            self.reader = next;
            self.last_near_top_ver.set(None);
        }
    }

    pub fn is_current(&self, server: &str, id: &str) -> bool {
        self.map.get(server).and_then(|m| m.get(id)).is_some_and(|w| w.sync == Sync::Current)
    }

    pub fn open(&mut self, server: String, id: String, opened: i64, first: u32) {
        let w = self
            .map
            .entry(server)
            .or_default()
            .entry(id)
            .or_insert_with(|| Window { opened, first, older: 0, stubs: vec![], places: FxHashMap::default(), start: Start::Unknown, first_read: false, sync: Sync::Current });
        if w.sync == Sync::Forgotten {
            (w.opened, w.first, w.older, w.sync) = (opened, first, 0, Sync::Current);
        }
        w.locate();
    }

    pub fn record_read(&mut self, server: &str, id: &str, stubs: &[Stub], older: bool, first: bool) {
        let Some(w) = self.map.get_mut(server).and_then(|m| m.get_mut(id)) else { return };
        w.read(stubs, older);
        w.first_read |= first && (older || w.stubs.len() == stubs.len());
        w.locate();
    }

    pub fn has_current(&self, server: &str) -> bool {
        self.map.get(server).is_some_and(|by_id| by_id.values().any(|w| w.sync == Sync::Current))
    }

    pub fn mark_forgotten(&mut self, server: &str) {
        if let Some(by_id) = self.map.get_mut(server) {
            for w in by_id.values_mut() {
                w.sync = Sync::Forgotten;
            }
        }
    }

    pub fn near_top_cached(&self, near_key: (u64, u64, u64, u64)) -> bool {
        !matches!(self.reader, Reader::Landed { .. }) && self.last_near_top_ver.get() == Some(near_key)
    }

    pub fn is_poll_unchanged(
        &self,
        server: &str,
        near: &str,
        near_key: (u64, u64, u64, u64),
        now: impl FnOnce() -> Instant,
    ) -> bool {
        match &self.reader {
            Reader::Away if near.is_empty() => {
                self.last_near_top_ver.set(Some(near_key));
                true
            }
            Reader::Near { server: s, id } if s.as_str() == server && id.as_str() == near => {
                self.last_near_top_ver.set(Some(near_key));
                true
            }
            Reader::Landed { server: s, at, .. } => {
                s.as_str() == server && near.is_empty() && now().duration_since(*at) < SETTLE
            }
            _ => false,
        }
    }

    /// Evaluates a poll transition without mutating `self`; returns `None` (updating the untracked
    /// cache when steady) if the reader state did not change.
    pub fn plan_poll(
        &self,
        server: &str,
        near: &str,
        near_key: (u64, u64, u64, u64),
        now: Instant,
    ) -> Option<(Reader, bool)> {
        let (reader, approached) = self.reader.step(ReaderEvent::Poll { server, near, now });
        if reader == self.reader {
            if !matches!(reader, Reader::Landed { .. }) {
                self.last_near_top_ver.set(Some(near_key));
            }
            return None;
        }
        Some((reader, approached))
    }

    /// Commits a changed `Reader` state returned by [`Self::plan_poll`], returning the session id
    /// when the new state is `Reader::Near`.
    pub fn apply_reader(&mut self, reader: Reader, near_key: (u64, u64, u64, u64)) -> Option<&str> {
        let steady = !matches!(reader, Reader::Landed { .. });
        self.reader = reader;
        self.last_near_top_ver.set(steady.then_some(near_key));
        match &self.reader {
            Reader::Near { id, .. } => Some(id.as_str()),
            _ => None,
        }
    }

    /// Counts one additional older page on `(server, id)` when it is currently tracked.
    pub fn record_approach(&mut self, server: &str, id: &str) -> bool {
        let Some(w) = self.map.get_mut(server).and_then(|m| m.get_mut(id)) else { return false };
        w.older += 1;
        w.locate();
        true
    }

    pub fn landed(&mut self, server: &str, id: &str, at: Instant) {
        let (next, _) = self.reader.step(ReaderEvent::Landed { server, id, at });
        self.reader = next;
        self.last_near_top_ver.set(None);
    }

    /// What Desktop holds of `(server, id)`: none before this window opened it.
    pub fn held(&self, server: &str, id: &str) -> Option<Held<'_>> {
        let w = self.map.get(server).and_then(|m| m.get(id))?;
        Some(match w.start {
            Start::Unknown => Held::Unknown,
            Start::At(from) => Held::From(w.stubs[from].id.as_str()),
        })
    }

    /// Whether Desktop holds message `message` of `(server, id)`. A message Rune hasn't read in a
    /// page (one that arrived since) is held.
    pub fn holds(&self, server: &str, id: &str, message: &str) -> bool {
        self.map.get(server).and_then(|m| m.get(id)).is_none_or(|w| w.holds(message))
    }

    /// Approximate owned heap bytes retained across per-session Desktop context windows.
    pub fn estimated_bytes(&self) -> usize {
        self.estimated_bytes_dedup(&mut HashSet::new())
    }

    /// Like [`Self::estimated_bytes`], deduplicating shared `SharedStr` stub IDs against `seen`.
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
pub enum Reader {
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
    ForgetServer(&'a dyn Fn(&str) -> bool),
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
            ReaderEvent::ForgetServer(matches_server) => match self {
                Reader::Near { server: s, .. } | Reader::Landed { server: s, .. } if matches_server(s) => {
                    (Reader::Away, false)
                }
                _ => (self.clone(), false),
            },
        }
    }
}
