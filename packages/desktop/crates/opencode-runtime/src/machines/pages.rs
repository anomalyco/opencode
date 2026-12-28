//! The session page's machines: opening a session (the page it leaves holds until the new one
//! can paint), each session's history above its first page, and the "still trying" toast.
//!
//! - **Opening** follows OpenCode Desktop's first sync (`packages/app/src/session/timeline/
//!   sync-machine.ts`: `syncing → ready | failed`) with Rune's hold, so a fast page never shows a
//!   loading frame.
//! - **History** follows `packages/app/src/session/timeline/history-machine.ts`: `idle → loading →
//!   idle | failed (2 s cooldown) | exhausted`, a page that never settles failing after 30 s, and
//!   a page that adds nothing stopping the paging instead of looping. Each session has its own,
//!   keyed by (server, session).

use std::sync::Arc;
use std::time::Duration;

use opencode_kit::servers::Route;
use rune::machine::{Attempt, Effects, Seq};
use rune::time::Instant;
use rustc_hash::FxHashMap;

/// The latest page size fetched on session open.
pub const LATEST: usize = 12;
/// Older pages as you scroll up: Desktop's `messagePageLimit`.
pub const OLDER: usize = 20;

/// Server identifier keying per-server session histories (server base URL or empty for fixtures).
pub type ServerId = String;

/// Cache key identifying a session snapshot at a given `updated` timestamp.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub id: String,
    pub updated: i64,
}

/// How long the page a click leaves holds before the new one shows loading.
pub const HOLD: Duration = Duration::from_millis(150);

/// Opening session `id` from the page `from`.
pub struct Opening<R = Route> {
    pub id: String,
    pub from: R,
    pub phase: OpenPhase,
}

#[derive(Clone, Debug, PartialEq)]
pub enum OpenPhase {
    /// `from` stays on screen until the target can paint or the hold passes. `started` is the
    /// wall clock (a live window), `clock` the app's (a story's); `received`: its page landed.
    Held { started: Instant, clock: f64, received: bool },
    /// The hold passed: the target shows, loading.
    Loading { received: bool },
    /// Its read failed: the target shows the error.
    Failed { error: String },
    Partial { error: String, head: Arc<str> },
}

pub enum OpenEvent {
    /// Its latest page landed.
    Received,
    /// The hold passed.
    Expired,
    Failed(String),
    Partial(String, Arc<str>),
}

impl<R> Opening<R> {
    pub fn new(id: &str, from: R, received: bool, clock: f64) -> Opening<R> {
        Opening { id: id.to_owned(), from, phase: OpenPhase::Held { started: Instant::now(), clock, received } }
    }

    /// True when what shows changed.
    pub fn step(&mut self, event: OpenEvent) -> bool {
        let next = match (&self.phase, event) {
            (OpenPhase::Held { started, clock, .. }, OpenEvent::Received) => OpenPhase::Held { started: *started, clock: *clock, received: true },
            (OpenPhase::Loading { .. }, OpenEvent::Received) => OpenPhase::Loading { received: true },
            (OpenPhase::Held { received, .. }, OpenEvent::Expired) => OpenPhase::Loading { received: *received },
            (OpenPhase::Held { .. } | OpenPhase::Loading { .. }, OpenEvent::Failed(error)) => OpenPhase::Failed { error },
            (_, OpenEvent::Partial(error, head)) => OpenPhase::Partial { error, head },
            _ => return false,
        };
        let changed = matches!((&self.phase, &next), (OpenPhase::Held { .. }, OpenPhase::Loading { .. } | OpenPhase::Failed { .. }))
            || matches!(next, OpenPhase::Partial { .. });
        self.phase = next;
        changed
    }

    /// Its latest page landed.
    pub fn received(&self) -> bool {
        matches!(self.phase, OpenPhase::Held { received: true, .. } | OpenPhase::Loading { received: true })
    }

    /// The target shows (loading, or its error), not the page it left.
    pub fn loading(&self) -> bool {
        !matches!(self.phase, OpenPhase::Held { .. })
    }

    pub fn error(&self) -> Option<&str> {
        match &self.phase {
            OpenPhase::Failed { error } | OpenPhase::Partial { error, .. } => Some(error),
            _ => None,
        }
    }

    pub fn partial(&self) -> Option<&str> {
        match &self.phase {
            OpenPhase::Partial { head, .. } => Some(head),
            _ => None,
        }
    }

    /// The hold has passed: on the wall clock for a live window, whose last poll may have been
    /// minutes before the click; on the app's clock for a story's.
    pub fn expired(&self, live: bool, clock: f64) -> bool {
        match &self.phase {
            OpenPhase::Held { started, clock: at, .. } => if live { started.elapsed() >= HOLD } else { clock >= at + HOLD.as_secs_f64() },
            _ => false,
        }
    }
}

/// A page that never settles fails, so paging can't stay loading forever.
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// After a failed page, the reader's scroll waits this long before it retries.
pub const COOLDOWN: Duration = Duration::from_secs(2);
/// The latest page gets its first frame before the history behind it is read.
pub const EXPAND_AFTER: Duration = Duration::from_millis(50);

/// Oldest raw server message position `(time.created, id)` seen so far, matching server
/// pagination order (`opencode_kit::model::parse_messages`).
pub type Oldest = (i64, String);

/// One session's history above its latest page.
#[derive(Clone, Debug, PartialEq)]
pub enum History {
    /// The latest page painted; the first history page (`key`, before `cursor`) is read at `due`.
    Expanding { due: Instant, key: Key, cursor: String, oldest: Option<Oldest> },
    /// That first page before `cursor` is on its way: its landing pins the timeline to its end,
    /// and a failure or timeout falls back to `Failed` so scrolling up retries instead of
    /// permanently exhausting history.
    Filling { cursor: String, oldest: Option<Oldest>, attempt: Attempt, at: Instant },
    /// More waits above `cursor`.
    Idle { cursor: String, oldest: Option<Oldest> },
    /// An older page is on its way; `slow` once it outlasts the hold (its row shows).
    Loading { cursor: String, oldest: Option<Oldest>, attempt: Attempt, at: Instant, slow: bool },
    /// The last page failed; the reader's scroll retries after `until`.
    Failed { cursor: String, oldest: Option<Oldest>, until: Instant },
    /// Nothing more above: the server's cursor ran out, or a page made no backward progress.
    Exhausted,
}

pub enum HistoryEvent<'a> {
    /// An authoritative latest page painted, leaving `cursor` above it (`None`: already at the session start).
    Latest { key: Key, cursor: Option<&'a str>, oldest: Option<Oldest>, now: Instant },
    /// The reader stands near the top.
    NearTop { now: Instant },
    /// The window polls.
    Tick { now: Instant },
    /// The history page asked for with `sent` landed with `cursor` above it (`None`: the start),
    /// raw server oldest position `oldest`, `added` newly-inserted UI messages, and whether a
    /// boot-preview gap island under the preview is still open (`gap_open`).
    Landed { sent: &'a str, cursor: Option<String>, oldest: Option<Oldest>, added: usize, gap_open: bool, now: Instant },
    /// The history read for `sent` failed.
    Failed { sent: &'a str, now: Instant },
    /// The history read for `sent` was rejected with `400 InvalidCursorError`. When `exhaust` is
    /// false, the stale cursor is cleared so a cursor-less newest-page reload can re-seed history;
    /// when `exhaust` is true, paging stops (`Exhausted`) so retries never loop.
    InvalidCursor { sent: &'a str, exhaust: bool },
    /// An in-flight history read for `sent` belonged to an older connection epoch and was discarded.
    Discarded { sent: &'a str, now: Instant },
    /// The transcript was replaced by a newer read that does not adjoin what was loaded, leaving
    /// `cursor` above it (`None`: the start): older pages continue from there.
    Replaced { cursor: Option<String> },
    /// The transcript was replaced after a reconnect bridge step failed before `cursor`: arm the
    /// cooldown (`History::Failed`) directly so scrolling up retries after `COOLDOWN`.
    ReplacedFailed { cursor: String, now: Instant },
}

#[derive(Debug, PartialEq)]
pub enum HistoryEffect {
    /// Read `limit` messages before `cursor`.
    Read { key: Option<Key>, cursor: String, limit: usize },
    WakeAfter(Duration),
    /// Pin the timeline to its end (the first page above the latest).
    Settle,
    /// What shows changed (the loading row).
    Repaint,
}

/// The first history page's size: the latest page and it make Desktop's first 80.
const FIRST: usize = 80 - LATEST;

/// Result of stepping one session's [`History`], leaving unchanged entries untouched without cloning.
enum Transition {
    Keep,
    Replace(History),
    Remove,
}

impl History {
    /// The pagination cursor currently held by this history state, if any.
    pub fn cursor(&self) -> Option<&str> {
        match self {
            Self::Expanding { cursor, .. }
            | Self::Filling { cursor, .. }
            | Self::Idle { cursor, .. }
            | Self::Loading { cursor, .. }
            | Self::Failed { cursor, .. } => Some(cursor),
            Self::Exhausted => None,
        }
    }

    pub fn step(state: Option<&History>, seq: &mut Seq, event: HistoryEvent<'_>) -> (Option<History>, Effects<HistoryEffect>) {
        let (transition, effects) = Self::step_transition(state, seq, event);
        let next = match transition {
            Transition::Keep => state.cloned(),
            Transition::Replace(next) => Some(next),
            Transition::Remove => None,
        };
        (next, effects)
    }

    fn step_transition(state: Option<&History>, seq: &mut Seq, event: HistoryEvent<'_>) -> (Transition, Effects<HistoryEffect>) {
        use HistoryEffect::*;
        use Transition::{Keep, Remove, Replace};
        match (state, event) {
            (_, HistoryEvent::Replaced { cursor }) => (Replace(cursor.map_or(History::Exhausted, |cursor| History::Idle { cursor, oldest: None })), Effects::none()),
            (_, HistoryEvent::ReplacedFailed { cursor, now }) => (
                Replace(History::Failed { cursor, oldest: None, until: now + COOLDOWN }),
                Effects::two(Repaint, WakeAfter(COOLDOWN)),
            ),
            (Some(current), HistoryEvent::InvalidCursor { sent, exhaust }) if current.cursor() == Some(sent) => (
                if exhaust { Replace(History::Exhausted) } else { Remove },
                Effects::one(Repaint),
            ),
            (None, HistoryEvent::Latest { key, cursor: Some(cursor), oldest, now }) => (
                Replace(History::Expanding { due: now + EXPAND_AFTER, key, cursor: cursor.to_owned(), oldest }),
                Effects::one(WakeAfter(EXPAND_AFTER)),
            ),
            (None, HistoryEvent::Latest { cursor: None, .. }) => (Replace(History::Exhausted), Effects::none()),
            (Some(History::Expanding { due, key, cursor, oldest }), HistoryEvent::Tick { now }) => {
                if *due <= now {
                    (
                        Replace(History::Filling { cursor: cursor.clone(), oldest: oldest.clone(), attempt: seq.next(), at: now }),
                        Effects::two(Read { key: Some(key.clone()), cursor: cursor.clone(), limit: FIRST }, WakeAfter(LOAD_TIMEOUT)),
                    )
                } else {
                    (Keep, Effects::one(WakeAfter(due.saturating_duration_since(now))))
                }
            }
            (Some(History::Filling { cursor: expected, oldest: prev, .. }), HistoryEvent::Landed { sent, cursor, oldest, added, gap_open, now }) if sent == expected => {
                let next_state = above(expected, prev.as_ref(), cursor, oldest, added);
                if gap_open && let History::Idle { cursor: next_cursor, oldest: next_oldest } = next_state {
                    let mut effects = Effects::two(
                        Read { key: None, cursor: next_cursor.clone(), limit: FIRST },
                        WakeAfter(LOAD_TIMEOUT),
                    );
                    effects.push(Settle);
                    (
                        Replace(History::Filling { cursor: next_cursor, oldest: next_oldest, attempt: seq.next(), at: now }),
                        effects,
                    )
                } else {
                    (Replace(next_state), Effects::one(Settle))
                }
            }
            (Some(History::Filling { cursor: expected, oldest, .. }), HistoryEvent::Failed { sent, now }) if sent == expected => (
                Replace(History::Failed { cursor: expected.clone(), oldest: oldest.clone(), until: now + COOLDOWN }),
                Effects::two(Repaint, WakeAfter(COOLDOWN)),
            ),
            (Some(History::Filling { cursor: expected, oldest, .. }), HistoryEvent::Discarded { sent, now }) if sent == expected => (
                Replace(History::Filling { cursor: expected.clone(), oldest: oldest.clone(), attempt: seq.next(), at: now }),
                Effects::two(Read { key: None, cursor: expected.clone(), limit: FIRST }, WakeAfter(LOAD_TIMEOUT)),
            ),
            (Some(History::Filling { cursor, oldest, at, .. }), HistoryEvent::Tick { now }) => {
                let waited = now.saturating_duration_since(*at);
                if waited >= LOAD_TIMEOUT {
                    (
                        Replace(History::Failed { cursor: cursor.clone(), oldest: oldest.clone(), until: now + COOLDOWN }),
                        Effects::two(Repaint, WakeAfter(COOLDOWN)),
                    )
                } else {
                    (Keep, Effects::one(WakeAfter(LOAD_TIMEOUT - waited)))
                }
            }
            (Some(History::Idle { cursor, oldest }), HistoryEvent::NearTop { now }) => (
                Replace(History::Loading { cursor: cursor.clone(), oldest: oldest.clone(), attempt: seq.next(), at: now, slow: false }),
                Effects::two(Read { key: None, cursor: cursor.clone(), limit: OLDER }, WakeAfter(HOLD)),
            ),
            (Some(History::Failed { cursor, oldest, until }), HistoryEvent::NearTop { now }) => {
                if *until <= now {
                    (
                        Replace(History::Loading { cursor: cursor.clone(), oldest: oldest.clone(), attempt: seq.next(), at: now, slow: false }),
                        Effects::two(Read { key: None, cursor: cursor.clone(), limit: OLDER }, WakeAfter(HOLD)),
                    )
                } else {
                    (Keep, Effects::one(WakeAfter(until.saturating_duration_since(now))))
                }
            }
            (Some(History::Loading { cursor: expected, oldest: prev, .. }), HistoryEvent::Landed { sent, cursor, oldest, added, .. }) if sent == expected => {
                (Replace(above(expected, prev.as_ref(), cursor, oldest, added)), Effects::one(Repaint))
            }
            (Some(History::Loading { cursor: expected, oldest, .. }), HistoryEvent::Failed { sent, now }) if sent == expected => (
                Replace(History::Failed { cursor: expected.clone(), oldest: oldest.clone(), until: now + COOLDOWN }),
                Effects::two(Repaint, WakeAfter(COOLDOWN)),
            ),
            (Some(History::Loading { cursor: expected, oldest, .. }), HistoryEvent::Discarded { sent, .. }) if sent == expected => (
                Replace(History::Idle { cursor: expected.clone(), oldest: oldest.clone() }),
                Effects::one(Repaint),
            ),
            (Some(History::Loading { cursor, oldest, attempt, at, slow }), HistoryEvent::Tick { now }) => {
                let waited = now.saturating_duration_since(*at);
                if waited >= LOAD_TIMEOUT {
                    return (
                        Replace(History::Failed { cursor: cursor.clone(), oldest: oldest.clone(), until: now + COOLDOWN }),
                        Effects::two(Repaint, WakeAfter(COOLDOWN)),
                    );
                }
                if !slow && waited >= HOLD {
                    return (
                        Replace(History::Loading { cursor: cursor.clone(), oldest: oldest.clone(), attempt: *attempt, at: *at, slow: true }),
                        Effects::two(Repaint, WakeAfter(LOAD_TIMEOUT - waited)),
                    );
                }
                let rem = if *slow { LOAD_TIMEOUT - waited } else { HOLD - waited };
                (Keep, Effects::one(WakeAfter(rem)))
            }
            _ => (Keep, Effects::none()),
        }
    }
}

/// What a landed page leaves: its next cursor when the server made strict backward progress (the
/// page's oldest raw message position moved strictly earlier than `prev`, or a fixture page with
/// no raw stubs added UI messages) and advanced past `sent`, else `Exhausted` so a server
/// cycling cursors or repeating messages can't loop (`history-machine.ts` `stalled`).
fn above(sent: &str, prev: Option<&Oldest>, cursor: Option<String>, oldest: Option<Oldest>, added: usize) -> History {
    let progressed = match (&oldest, prev) {
        (Some((c, id)), Some((pc, pid))) => (*c, id.as_str()) < (*pc, pid.as_str()),
        (Some(_), None) => true,
        (None, _) => added > 0,
    };
    let next_oldest = oldest.or_else(|| prev.cloned());
    match cursor.filter(|next| progressed && next != sent) {
        Some(cursor) => History::Idle { cursor, oldest: next_oldest },
        None => History::Exhausted,
    }
}

/// Sizes of the older pages a new read of the newest page may read to reach the loaded messages
/// (`packages/client/src/solid/data.ts` `bridgePageLimits`). They grow: a short gap costs one
/// small page, and the longest gap that is closed costs three requests.
pub const BRIDGE: [usize; 3] = [20, 40, 140];

/// A newest page read again (every reconnect of the event stream) that does not reach the
/// loaded messages: more than a page arrived while its events were missed. Older pages are read
/// until they meet what is loaded; after a longer absence only the newest messages stay, as on
/// a first read. A transcript never skips messages (`data.ts` `session.message.sync`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bridge {
    /// The older page number `step`, before `cursor`, is on its way.
    Reading { step: usize, cursor: String },
}

pub enum BridgeEvent {
    /// The newest page landed apart from the loaded messages, leaving `cursor` above it.
    Apart { cursor: Option<String> },
    /// An older page landed, leaving `cursor` above it: `meets` when the pages read so far
    /// reach the loaded messages.
    Landed { meets: bool, cursor: Option<String> },
}

#[derive(Debug, PartialEq, Eq)]
pub enum BridgeEffect {
    /// Read `limit` messages before `cursor`.
    Read { cursor: String, limit: usize },
    /// The pages read reach the loaded messages: join them.
    Join,
    /// They do not: keep the pages read only.
    Replace,
}

impl Bridge {
    pub fn step(state: Option<&Bridge>, event: BridgeEvent) -> (Option<Bridge>, Effects<BridgeEffect>) {
        use BridgeEffect::*;
        let read = |step: usize, cursor: String| (Some(Bridge::Reading { step, cursor: cursor.clone() }), Effects::one(Read { cursor, limit: BRIDGE[step] }));
        match (state, event) {
            (_, BridgeEvent::Apart { cursor: Some(cursor) }) => read(0, cursor),
            // Nothing older on the server, and still apart: what was loaded is no longer there.
            (_, BridgeEvent::Apart { cursor: None }) => (None, Effects::one(Replace)),
            (Some(Bridge::Reading { .. }), BridgeEvent::Landed { meets: true, .. }) => (None, Effects::one(Join)),
            (Some(Bridge::Reading { step, .. }), BridgeEvent::Landed { meets: false, cursor: Some(cursor) }) if step + 1 < BRIDGE.len() => read(step + 1, cursor),
            (Some(Bridge::Reading { .. }), BridgeEvent::Landed { meets: false, .. }) => (None, Effects::one(Replace)),
            (None, BridgeEvent::Landed { .. }) => (None, Effects::none()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Joined,
    CheckTail,
    Apart,
}

impl Reach {
    pub fn needs_bridge(self, has_cursor: bool) -> bool {
        self == Self::Apart || (self == Self::CheckTail && has_cursor)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    Cold(usize), // chunk index; two IDs in a chunk are not necessarily in that order
    Hot(usize),
}

/// Keep the existing disjoint/stream-gap decision authoritative. Refine only an
/// apparent join: an event received after the last page is not a continuity proof.
pub fn page_reach<'a>(
    tail: Option<&str>,
    fetched: impl Iterator<Item = &'a str>,
    place: impl Fn(&str) -> Option<Place>,
) -> Reach {
    let Some(tail) = tail else { return Reach::Joined };
    let Some(bound) = place(tail) else { return Reach::Joined };
    let mut overlap = false;
    for mid in fetched {
        if mid == tail {
            return Reach::Joined;
        }
        if let Some(at) = place(mid) {
            if at < bound {
                return Reach::Joined;
            }
            overlap = true;
        }
    }
    if overlap { Reach::CheckTail } else { Reach::Joined }
}

/// Every session's history, by server, then session. Nested so a lookup borrows both ids (the
/// per-frame `get`/`awaits`/`has_cursor` reads allocate nothing); both keys are ids the app
/// itself holds, so `FxHashMap` is safe here.
#[derive(Default)]
pub struct Histories {
    map: FxHashMap<ServerId, FxHashMap<String, History>>,
    seq: Seq,
}

impl Histories {
    pub fn get(&self, server: &str, id: &str) -> Option<&History> {
        self.map.get(server)?.get(id)
    }

    /// Whether session `id` on `server` is actively awaiting a history read for `cursor`.
    pub fn awaits(&self, server: &str, id: &str, cursor: &str) -> bool {
        matches!(self.get(server, id), Some(History::Filling { cursor: c, .. } | History::Loading { cursor: c, .. }) if c == cursor)
    }

    /// Whether session `id` on `server` currently holds `cursor` in any non-exhausted state.
    pub fn has_cursor(&self, server: &str, id: &str, cursor: &str) -> bool {
        self.get(server, id).and_then(History::cursor) == Some(cursor)
    }

    /// Steps session `id`'s history; only a history that starts allocates its keys.
    pub fn step(&mut self, server: &str, id: &str, event: HistoryEvent<'_>) -> Effects<HistoryEffect> {
        if let Some(sessions) = self.map.get_mut(server)
            && let Some(cur) = sessions.get_mut(id)
        {
            let (next, effects) = History::step_transition(Some(&*cur), &mut self.seq, event);
            match next {
                Transition::Keep => {}
                Transition::Replace(next) => *cur = next,
                Transition::Remove => {
                    sessions.remove(id);
                    if sessions.is_empty() {
                        self.map.remove(server);
                    }
                }
            }
            return effects;
        }
        let (next, effects) = History::step_transition(None, &mut self.seq, event);
        if let Transition::Replace(next) = next {
            match self.map.get_mut(server) {
                Some(sessions) => {
                    sessions.insert(id.to_owned(), next);
                }
                None => {
                    let mut sessions = FxHashMap::default();
                    sessions.insert(id.to_owned(), next);
                    self.map.insert(server.to_owned(), sessions);
                }
            }
        }
        effects
    }

    /// Earliest pending history deadline on `server` (including `History::Expanding` when
    /// `routed_session` matches a session tab whose server is parked behind Settings).
    pub fn parked_next_due(&self, server: &str, routed_session: Option<&str>) -> Option<Instant> {
        let sessions = self.map.get(server)?;
        let mut earliest: Option<Instant> = None;
        for (id, h) in sessions {
            let due = match *h {
                History::Expanding { due, .. } if routed_session == Some(id.as_str()) => due,
                History::Filling { at, .. } => at + LOAD_TIMEOUT,
                History::Loading { at, slow, .. } => at + if slow { LOAD_TIMEOUT } else { HOLD },
                _ => continue,
            };
            earliest = Some(earliest.map_or(due, |prev| if due < prev { due } else { prev }));
        }
        earliest
    }

    /// The sessions whose history waits on a timer, on `server`.
    pub fn timed(&self, server: &str) -> Vec<String> {
        self.map
            .get(server)
            .into_iter()
            .flatten()
            .filter(|(_, h)| matches!(h, History::Expanding { .. } | History::Filling { .. } | History::Loading { .. }))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Retains histories on `server` only for sessions `keep` names (leaves other servers intact).
    pub fn retain(&mut self, server: &str, keep: &dyn Fn(&str) -> bool) {
        if let Some(sessions) = self.map.get_mut(server) {
            sessions.retain(|id, _| keep(id));
            if sessions.is_empty() {
                self.map.remove(server);
            }
        }
    }

    pub fn forget(&mut self, server: &str, id: &str) {
        if let Some(sessions) = self.map.get_mut(server)
            && sessions.remove(id).is_some()
            && sessions.is_empty()
        {
            self.map.remove(server);
        }
    }

    /// A new pool reads every history again.
    pub fn clear(&mut self) {
        self.map.clear();
    }
}

/// The calm "still trying" toast after a silence that lasts. It says so once per silence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stall {
    /// The server answers, or its silence hasn't lasted long enough to mention.
    #[default]
    Quiet,
    /// Toast `toast` says so, until the server answers.
    Told { toast: u64 },
}
