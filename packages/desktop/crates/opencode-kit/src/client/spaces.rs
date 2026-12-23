//! Follows one space of a server (`/api/experimental/space`): a map of string keys to string
//! values the server keeps and sends to every client that follows it.
//!
//! A [`Space`] reads it page by page, then has the server's event stream (its [`EventHub`]) carry
//! the changes since. After a reconnect it reads what changed from the cursor it kept. A read that
//! fails, as on a server without spaces, waits for the next stream.
//!
//! It sends one write at a time and says how each went. It never repeats one: by then the values
//! may have changed, so what to send again is the caller's to work out.
//!
//! After Sebastian Herrlinger's follower in anomalyco/opencode-rune#1342.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use rune_core::Waker;
use rune_core::machine::{Attempt, Effects, Seq};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{EventHub, EventReceiver, Incoming, Server};
use crate::async_task::{sleep_async, spawn_async};

/// How long a write that failed holds back the next one.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// What a space held when it was last read to the end, with the stream's changes since.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceCopy {
    pub entries: BTreeMap<String, String>,
    /// Where the next read starts.
    pub cursor: String,
    /// The newest change heard since the last read.
    #[serde(skip)]
    pub revision: u64,
}

/// A key's new value, or `None` to delete it.
pub type SpaceWrite = (String, Option<String>);

/// How a write went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpaceWritten {
    Done,
    /// The server won't take it, now or later.
    Refused,
    /// It may not have arrived.
    Lost,
}

/// One page of a read (`Space.Page`).
#[derive(Debug)]
struct Page {
    snapshot: bool,
    entries: Vec<(String, String)>,
    deleted: Vec<String>,
    cursor: String,
    revision: u64,
    next: Option<String>,
}

#[derive(Debug)]
enum State {
    /// Waiting for a stream to open.
    Waiting { copy: Option<SpaceCopy> },
    /// Reading pages into `next`. `copy` is what the last whole read left.
    Reading { attempt: Attempt, stream: String, copy: Option<SpaceCopy>, next: SpaceCopy, first: bool },
    /// Read to the end; asking the stream for the changes since. They can come before the answer.
    Subscribing { attempt: Attempt, stream: String, copy: SpaceCopy },
    Live { stream: String, copy: SpaceCopy },
}

#[derive(Debug)]
enum Event {
    /// `server.connected`: a stream opened, with its ID.
    Connected { stream: String },
    /// `experimental.space.resync`: the stream stopped carrying the changes.
    Resync,
    /// `experimental.space.updated`, or `deleted` with no value.
    Changed { key: String, value: Option<String>, revision: u64 },
    /// A page came, or the read failed.
    Paged { attempt: Attempt, page: Option<Page> },
    Subscribed { attempt: Attempt, ok: bool },
    /// The server took a write, which made `revision`.
    Wrote { changes: Vec<SpaceWrite>, revision: u64 },
}

#[derive(Debug)]
enum Effect {
    Read { attempt: Attempt, cursor: Option<String> },
    Subscribe { attempt: Attempt, stream: String, cursor: String },
}

impl State {
    fn copy(&self) -> Option<&SpaceCopy> {
        match self {
            State::Waiting { copy } | State::Reading { copy, .. } => copy.as_ref(),
            State::Subscribing { copy, .. } | State::Live { copy, .. } => Some(copy),
        }
    }

    fn into_copy(self) -> Option<SpaceCopy> {
        match self {
            State::Waiting { copy } | State::Reading { copy, .. } => copy,
            State::Subscribing { copy, .. } | State::Live { copy, .. } => Some(copy),
        }
    }
}

fn put(entries: &mut BTreeMap<String, String>, key: String, value: Option<String>) {
    match value {
        Some(value) => entries.insert(key, value),
        None => entries.remove(&key),
    };
}

/// Puts a taken write into `copy`, unless the stream is already past it, maybe with newer values.
fn wrote(copy: &mut SpaceCopy, changes: &[SpaceWrite], revision: u64) {
    if copy.revision < revision {
        for (key, value) in changes {
            put(&mut copy.entries, key.clone(), value.clone());
        }
    }
}

fn read(seq: &mut Seq, state: &mut State, stream: String, copy: Option<SpaceCopy>) -> Effects<Effect> {
    let attempt = seq.next();
    let cursor = copy.as_ref().map(|c| c.cursor.clone());
    let next = copy.clone().unwrap_or_default();
    *state = State::Reading { attempt, stream, copy, next, first: true };
    Effects::one(Effect::Read { attempt, cursor })
}

fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
    match (std::mem::replace(state, State::Waiting { copy: None }), event) {
        (prev, Event::Connected { stream }) => read(seq, state, stream, prev.into_copy()),
        (State::Subscribing { stream, copy, .. } | State::Live { stream, copy }, Event::Resync) => read(seq, state, stream, Some(copy)),
        (State::Reading { attempt, stream, copy, mut next, first }, Event::Paged { attempt: a, page: Some(page) }) if a == attempt => {
            if first && page.snapshot {
                next.entries.clear();
            }
            next.entries.extend(page.entries);
            for key in &page.deleted {
                next.entries.remove(key);
            }
            next.cursor = page.cursor;
            next.revision = page.revision;
            if let Some(cursor) = page.next {
                *state = State::Reading { attempt, stream, copy, next, first: false };
                return Effects::one(Effect::Read { attempt, cursor: Some(cursor) });
            }
            let attempt = seq.next();
            let cursor = next.cursor.clone();
            *state = State::Subscribing { attempt, stream: stream.clone(), copy: next };
            Effects::one(Effect::Subscribe { attempt, stream, cursor })
        }
        (State::Reading { attempt, copy, .. }, Event::Paged { attempt: a, page: None }) if a == attempt => {
            *state = State::Waiting { copy };
            Effects::none()
        }
        (State::Subscribing { attempt, stream, copy }, Event::Subscribed { attempt: a, ok }) if a == attempt => {
            *state = if ok { State::Live { stream, copy } } else { State::Waiting { copy: Some(copy) } };
            Effects::none()
        }
        (mut prev, Event::Changed { key, value, revision }) => {
            if let State::Subscribing { copy, .. } | State::Live { copy, .. } = &mut prev {
                put(&mut copy.entries, key, value);
                copy.revision = copy.revision.max(revision);
            }
            *state = prev;
            Effects::none()
        }
        (mut prev, Event::Wrote { changes, revision }) => {
            match &mut prev {
                State::Waiting { copy } => copy.iter_mut().for_each(|c| wrote(c, &changes, revision)),
                State::Reading { copy, next, .. } => copy.iter_mut().chain([next]).for_each(|c| wrote(c, &changes, revision)),
                State::Subscribing { copy, .. } | State::Live { copy, .. } => wrote(copy, &changes, revision),
            }
            *state = prev;
            Effects::none()
        }
        // An answer to an earlier read or subscribe, or a resync while reading.
        (prev, Event::Paged { .. } | Event::Subscribed { .. } | Event::Resync) => {
            *state = prev;
            Effects::none()
        }
    }
}

/// What a request brought.
enum Landed {
    Step(Event),
    /// How a write went, with what it changed if the server took it.
    Written(SpaceWritten, Option<Event>),
}

/// One space of one server, followed over that server's event stream.
pub struct Space {
    server: Server,
    name: &'static str,
    events: EventReceiver,
    answers: Sender<Landed>,
    landed: Receiver<Landed>,
    wake: Waker,
    seq: Seq,
    state: State,
}

impl Space {
    /// Follows space `name` of `server` over `hub`, its stream, from `copy` if an earlier run kept
    /// one. `wake` is called when something came in for [`Space::poll`].
    pub fn open(server: Server, name: &'static str, copy: Option<SpaceCopy>, hub: &EventHub, wake: Waker) -> Space {
        let (answers, landed) = channel();
        Space { server, name, events: hub.subscribe_spaces(wake.clone()), answers, landed, wake, seq: Seq::new(), state: State::Waiting { copy } }
    }

    /// What the space holds, once it was read to the end.
    pub fn copy(&self) -> Option<&SpaceCopy> {
        self.state.copy()
    }

    /// Whether the copy is caught up and hears every change.
    pub fn live(&self) -> bool {
        matches!(self.state, State::Live { .. })
    }

    /// Sends `changes` in one request. How it went comes back from [`Space::poll`], which the next
    /// write waits for.
    pub fn write(&self, changes: Vec<SpaceWrite>) {
        let body = json!({ "changes": changes.iter().map(|(key, value)| json!({ "space": self.name, "key": key, "value": value })).collect::<Vec<_>>() });
        let (server, answers, wake) = (self.server.clone(), self.answers.clone(), self.wake.clone());
        let started = spawn_async("opencode-space", async move {
            let landed = match server.write("POST", "/api/experimental/space/write", Some(body)).await {
                Ok(v) => {
                    let revision = v["spaces"][0]["revision"].as_u64().unwrap_or(0);
                    Landed::Written(SpaceWritten::Done, Some(Event::Wrote { changes, revision }))
                }
                Err(e) if matches!(e.status(), Some(400 | 413 | 422)) => Landed::Written(SpaceWritten::Refused, None),
                Err(_) => {
                    sleep_async(RETRY_AFTER).await;
                    Landed::Written(SpaceWritten::Lost, None)
                }
            };
            if answers.send(landed).is_ok() {
                wake();
            }
        });
        if started.is_err() {
            self.answers.send(Landed::Written(SpaceWritten::Lost, None)).ok();
        }
    }

    /// Takes what the stream and the requests brought: whether anything did, and how the write
    /// went if it ended.
    pub fn poll(&mut self) -> (bool, Option<SpaceWritten>) {
        let mut heard = false;
        let mut written = None;
        while let Ok(m) = self.events.try_recv() {
            heard = true;
            if let Some(event) = self.event(&m) {
                self.step(event);
            }
        }
        while let Ok(landed) = self.landed.try_recv() {
            heard = true;
            match landed {
                Landed::Step(event) => self.step(event),
                Landed::Written(how, event) => {
                    if let Some(event) = event {
                        self.step(event);
                    }
                    written = Some(how);
                }
            }
        }
        (heard, written)
    }

    /// Stops following: the stream stops carrying the space's changes.
    pub fn close(self) {
        let (State::Subscribing { stream, .. } | State::Live { stream, .. }) = self.state else { return };
        let body = json!({ "stream": stream, "spaces": [self.name] });
        let server = self.server;
        spawn_async("opencode-space", async move {
            server.write("POST", "/api/experimental/space/unsubscribe", Some(body)).await.ok();
        })
        .ok();
    }

    fn event(&self, m: &Incoming) -> Option<Event> {
        let Incoming::Event { ty, data } = m else { return None };
        let text = |name: &str| data[name].as_str().map(str::to_owned);
        if ty == "server.connected" {
            return Some(Event::Connected { stream: text("stream")? });
        }
        if data["space"].as_str() != Some(self.name) {
            return None;
        }
        match ty.as_str() {
            "experimental.space.updated" => Some(Event::Changed { key: text("key")?, value: Some(text("value")?), revision: data["revision"].as_u64()? }),
            "experimental.space.deleted" => Some(Event::Changed { key: text("key")?, value: None, revision: data["revision"].as_u64()? }),
            "experimental.space.resync" => Some(Event::Resync),
            _ => None,
        }
    }

    fn step(&mut self, event: Event) {
        for effect in step(&mut self.seq, &mut self.state, event) {
            self.run(effect);
        }
    }

    /// Makes `effect`'s request off the app's thread; its answer comes back to `poll`.
    fn run(&self, effect: Effect) {
        let (server, answers, wake) = (self.server.clone(), self.answers.clone(), self.wake.clone());
        let name = self.name;
        let failed = match &effect {
            Effect::Read { attempt, .. } => Event::Paged { attempt: *attempt, page: None },
            Effect::Subscribe { attempt, .. } => Event::Subscribed { attempt: *attempt, ok: false },
        };
        let started = spawn_async("opencode-space", async move {
            let event = match effect {
                Effect::Read { attempt, cursor } => {
                    let mut space = json!({ "space": name });
                    if let Some(cursor) = cursor {
                        space["cursor"] = cursor.into();
                    }
                    let answer = server.write("POST", "/api/experimental/space/sync", Some(json!({ "spaces": [space] }))).await;
                    Event::Paged { attempt, page: answer.ok().and_then(|v| page(&v["pages"][0])) }
                }
                Effect::Subscribe { attempt, stream, cursor } => {
                    let body = json!({ "stream": stream, "spaces": [{ "space": name, "cursor": cursor }] });
                    Event::Subscribed { attempt, ok: server.write("POST", "/api/experimental/space/subscribe", Some(body)).await.is_ok() }
                }
            };
            if answers.send(Landed::Step(event)).is_ok() {
                wake();
            }
        });
        if started.is_err() {
            self.answers.send(Landed::Step(failed)).ok();
        }
    }
}

fn page(v: &Value) -> Option<Page> {
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let snapshot = match v["type"].as_str()? {
        "snapshot" => true,
        "delta" => false,
        _ => return None,
    };
    let mut entries = Vec::new();
    for entry in v["entries"].as_array()? {
        entries.push((text(&entry["key"])?, text(&entry["value"])?));
    }
    let deleted = v["deleted"].as_array().into_iter().flatten().filter_map(text).collect();
    Some(Page { snapshot, entries, deleted, cursor: text(&v["cursor"])?, revision: v["revision"].as_u64()?, next: text(&v["next"]) })
}
