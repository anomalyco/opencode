//! Cross-web-tab open-session protection for auto-archive.
//!
//! Each tab publishes its non-draft session tabs and current session route (including while
//! Settings is open) to a per-tab same-origin `localStorage` entry owned by its live-tab instance.
//! [`other_open`] blocks while any live tab report is pending, unreadable, or from an older
//! document, then returns other tabs' rows only on the elected eligible Sidebar tab. `None` means
//! wait. Publication happens in every mode/setting; `archive::poll` passes the shared sweep
//! eligibility, and only an eligible tab can be elected.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use opencode_kit::servers::ServerKey;
use serde::{Deserialize, Serialize};

use crate::{App, Route};

const PREFIX: &str = "opencode.navigation.open-sessions.";
const REFRESH_MS: i64 = 15 * 60 * 1000 / 2;
const RETRY_MS: i64 = 5_000;
const PENDING_RETRY_MS: i64 = 1_000;
const ELECTION_RETRY_MS: i64 = 30_000;

type Rows = Vec<(String, String)>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    tabs: (u64, u64),
    route: (u64, u64),
    base_eligible: bool,
}

#[derive(Serialize)]
struct EntryRef<'a> {
    owner: &'a str,
    eligible: bool,
    at: i64,
    keys: &'a [(String, String)],
}

#[derive(Deserialize)]
struct Entry {
    #[serde(default)]
    owner: String,
    #[serde(default)]
    eligible: bool,
    at: i64,
    keys: Vec<(String, String)>,
}

/// Shared presence data carried by every state variant: visibility (from the store heartbeat) and
/// the retry gate for `other_open` deferrals.
#[derive(Clone, Copy)]
struct Gate {
    hidden: bool,
    denied_until: i64,
}

struct Published {
    window: String,
    stamp: Stamp,
    rows: Rows,
    at: i64,
    eligible: bool,
}

struct Blocked {
    window: String,
    attempted_at: i64,
}

/// Explicit state machine for this tab's open-session report.
enum State {
    /// No report is currently published; the next `sync` rebuilds it.
    Idle { gate: Gate },
    /// Report is written and readable by `other_open`.
    Published { gate: Gate, published: Published },
    /// A storage write failed; `other_open` fails closed and `sync` retries after `RETRY_MS`.
    Blocked { gate: Gate, blocked: Blocked },
}

impl State {
    fn gate(&self) -> Gate {
        match self {
            State::Idle { gate } | State::Published { gate, .. } | State::Blocked { gate, .. } => *gate,
        }
    }

    fn gate_mut(&mut self) -> &mut Gate {
        match self {
            State::Idle { gate } | State::Published { gate, .. } | State::Blocked { gate, .. } => gate,
        }
    }
}

enum Event<'a> {
    Sync { window: &'a str, now: i64, stamp: Stamp },
    Rows { window: &'a str, now: i64, stamp: Stamp, refresh: bool, rows: Rows },
    Stored { window: &'a str, stamp: Stamp, rows: Rows, eligible: bool, at: i64 },
    StoreFailed { window: &'a str, now: i64 },
    Heartbeat { now: i64, hidden: bool },
    PageHidden,
    PageShown,
    Defer { now: i64, delay: i64 },
    ClearDefer,
    Touched { window: &'a str, now: i64 },
}

enum Effect {
    CollectRows { refresh: bool },
    WriteEntry { window: String, stamp: Stamp, rows: Rows, eligible: bool, at: i64 },
    RemoveEntry { window: String },
}

type Effects = Vec<Effect>;

thread_local! {
    static STATE: RefCell<State> = const {
        RefCell::new(State::Idle { gate: Gate { hidden: false, denied_until: 0 } })
    };
}

/// The single transition for the report state machine.
fn step(state: &mut State, event: Event<'_>) -> Effects {
    match event {
        Event::Sync { window, now, stamp } => {
            let gate = state.gate();
            match &*state {
                State::Blocked { blocked, .. }
                    if blocked.window.as_str() == window && now < blocked.attempted_at.saturating_add(RETRY_MS) =>
                {
                    Effects::new()
                }
                State::Idle { .. } | State::Blocked { .. } => vec![Effect::CollectRows { refresh: false }],
                State::Published { published, .. } if published.window.as_str() == window => {
                    let changed = published.stamp != stamp;
                    let refresh = now >= published.at.saturating_add(REFRESH_MS);
                    if !changed && !refresh {
                        Effects::new()
                    } else if changed {
                        vec![Effect::CollectRows { refresh }]
                    } else {
                        vec![Effect::WriteEntry {
                            window: published.window.clone(),
                            stamp: published.stamp,
                            rows: published.rows.clone(),
                            eligible: stamp.base_eligible && !gate.hidden,
                            at: now,
                        }]
                    }
                }
                State::Published { .. } => vec![Effect::CollectRows { refresh: false }],
            }
        }
        Event::Rows { window, now, stamp, refresh, rows } => {
            let gate = state.gate();
            let eligible = stamp.base_eligible && !gate.hidden;
            if !refresh
                && let State::Published { published, .. } = &mut *state
                && published.window.as_str() == window
                && published.rows == rows
                && published.eligible == eligible
            {
                published.stamp = stamp;
                return Effects::new();
            }
            vec![Effect::WriteEntry { window: window.to_owned(), stamp, rows, eligible, at: now }]
        }
        Event::Stored { window, stamp, rows, eligible, at } => {
            let gate = state.gate();
            *state = State::Published {
                gate,
                published: Published { window: window.to_owned(), stamp, rows, at, eligible },
            };
            Effects::new()
        }
        Event::StoreFailed { window, now } => {
            let gate = state.gate();
            *state = State::Blocked { gate, blocked: Blocked { window: window.to_owned(), attempted_at: now } };
            Effects::new()
        }
        Event::Heartbeat { now, hidden } => {
            state.gate_mut().hidden = hidden;
            let write = match &*state {
                State::Published { published, .. } if now > 0 => {
                    let next = published.stamp.base_eligible && !hidden;
                    let refresh = now >= published.at.saturating_add(REFRESH_MS);
                    (refresh || next != published.eligible).then(|| (published.window.clone(), published.stamp, next))
                }
                _ => None,
            };
            let Some((window, stamp, eligible)) = write else { return Effects::new() };
            let rows = match &*state {
                State::Published { published, .. } if published.window.as_str() == window.as_str() => {
                    published.rows.clone()
                }
                _ => return Effects::new(),
            };
            vec![Effect::WriteEntry { window, stamp, rows, eligible, at: now }]
        }
        Event::PageHidden => {
            let gate = state.gate();
            let window = match &*state {
                State::Published { published, .. } => Some(published.window.clone()),
                State::Blocked { blocked, .. } => Some(blocked.window.clone()),
                State::Idle { .. } => None,
            };
            *state = State::Idle { gate };
            window.map(|window| Effect::RemoveEntry { window }).into_iter().collect()
        }
        Event::PageShown => {
            *state = State::Idle { gate: Gate { hidden: false, denied_until: 0 } };
            Effects::new()
        }
        Event::Defer { now, delay } => {
            state.gate_mut().denied_until = now.saturating_add(delay);
            Effects::new()
        }
        Event::ClearDefer => {
            state.gate_mut().denied_until = 0;
            Effects::new()
        }
        Event::Touched { window, now } => {
            if let State::Published { published, .. } = &mut *state
                && published.window.as_str() == window
            {
                published.at = now;
            }
            Effects::new()
        }
    }
}

fn dispatch(event: Event<'_>) -> Effects {
    STATE.with(|cell| step(&mut *cell.borrow_mut(), event))
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn scoped_key(window: &str) -> String {
    let mut key = String::with_capacity(PREFIX.len() + window.len());
    key.push_str(PREFIX);
    key.push_str(window);
    key
}

fn storage_keys(storage: &web_sys::Storage) -> Option<Vec<String>> {
    let length = storage.length().ok()?;
    let mut keys = Vec::with_capacity(length as usize);
    for index in 0..length {
        if let Some(key) = storage.key(index).ok()? {
            keys.push(key);
        }
    }
    Some(keys)
}

fn read_entry(storage: &web_sys::Storage, key: &str) -> Result<Option<Entry>, ()> {
    match storage.get_item(key) {
        Ok(Some(raw)) => serde_json::from_str(&raw).map(Some).map_err(|_| ()),
        Ok(None) => Ok(None),
        Err(_) => Err(()),
    }
}

fn write_entry(
    storage: &web_sys::Storage,
    window: &str,
    owner: &str,
    eligible: bool,
    rows: &[(String, String)],
    at: i64,
) -> bool {
    let Ok(raw) = serde_json::to_string(&EntryRef { owner, eligible, at, keys: rows }) else { return false };
    storage.set_item(&scoped_key(window), &raw).is_ok()
}

fn finish_write(window: &str, stamp: Stamp, rows: Rows, eligible: bool, at: i64) {
    let ok = storage().is_some_and(|store| {
        super::store::web_tab_owner().is_some_and(|owner| write_entry(&store, window, &owner, eligible, &rows, at))
    });
    let _ = if ok {
        dispatch(Event::Stored { window, stamp, rows, eligible, at })
    } else {
        dispatch(Event::StoreFailed { window, now: at })
    };
}

fn remove_entry(window: &str) {
    if let Some(storage) = storage() {
        let _ = storage.remove_item(&scoped_key(window));
    }
}

fn stamp(s: &App, base_eligible: bool) -> Stamp {
    Stamp {
        tabs: (rune::Tracked::id(&s.tabs), rune::Tracked::version(&s.tabs)),
        route: (rune::Tracked::id(&s.route), rune::Tracked::version(&s.route)),
        base_eligible,
    }
}

fn collect_rows(s: &App) -> Rows {
    let mut rows = Rows::new();
    for tab in rune::Tracked::untracked(&s.tabs) {
        if !tab.is_draft() {
            push_row(&mut rows, tab.server.as_str(), tab.id.as_str());
        }
    }
    // The current route stays protected even while Settings covers it.
    if let Route::Session { server, id } = rune::Tracked::untracked(&s.route) {
        push_row(&mut rows, server.as_str(), id.as_str());
    }
    rows.sort_unstable();
    rows
}

fn push_row(rows: &mut Rows, server: &str, id: &str) {
    if !rows.iter().any(|(s, i)| s == server && i == id) {
        rows.push((server.to_owned(), id.to_owned()));
    }
}

fn defer(now: i64, delay: i64) {
    let _ = dispatch(Event::Defer { now, delay });
}

/// Called from the auto-archive poll every frame (even with Auto-archive set to Never). Steady
/// frames do only Rust checks: no JS or allocation until an eligible change or refresh is due.
pub(crate) fn sync(s: &App, eligible: bool) {
    let window = s.window.id.as_str();
    let now = *s.now_ms;
    if window.is_empty() || now <= 0 {
        return;
    }
    let stamp = stamp(s, eligible);
    let mut effects = dispatch(Event::Sync { window, now, stamp });
    while let Some(effect) = effects.pop() {
        match effect {
            Effect::CollectRows { refresh } => {
                let rows = collect_rows(s);
                effects.extend(dispatch(Event::Rows { window, now, stamp, refresh, rows }));
            }
            Effect::WriteEntry { window, stamp, rows, eligible, at } => finish_write(&window, stamp, rows, eligible, at),
            Effect::RemoveEntry { window } => remove_entry(&window),
        }
    }
}

/// Rows open in other live tabs of this origin, or `None` until all live tabs have current reports
/// and this tab is the elected eligible Sidebar sweeper. Callers must skip the sweep on `None`.
pub(crate) fn other_open(s: &App) -> Option<Vec<(ServerKey, String)>> {
    let window = s.window.id.as_str();
    let now = *s.now_ms;
    if window.is_empty() || now <= 0 || now < STATE.with(|cell| cell.borrow().gate().denied_until) {
        return None;
    }
    let own_rows = STATE.with(|cell| match &*cell.borrow() {
        State::Published { published, .. } if published.window.as_str() == window && published.eligible => {
            Some(published.rows.clone())
        }
        _ => None,
    })?;
    let Some(owner) = super::store::web_tab_owner() else {
        defer(now, RETRY_MS);
        return None;
    };
    let Some(storage) = storage() else {
        rune::marks::mark("auto_archive.postponed.storage_unavailable");
        defer(now, RETRY_MS);
        return None;
    };
    let Some(live) = super::store::live_web_tabs(&storage, now) else {
        rune::marks::mark("auto_archive.postponed.storage_unavailable");
        defer(now, RETRY_MS);
        return None;
    };
    let live: HashMap<String, String> = live.into_iter().collect();
    let Some(keys) = storage_keys(&storage) else {
        rune::marks::mark("auto_archive.postponed.storage_unavailable");
        defer(now, RETRY_MS);
        return None;
    };
    let own_key = scoped_key(window);
    let mut rows = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut reports: HashMap<String, (String, bool)> = HashMap::new();
    let mut own_fresh = false;
    let mut stale_report = false;
    for key in keys {
        let Some(other_window) = key.strip_prefix(PREFIX) else { continue };
        if other_window.is_empty() {
            continue;
        }
        let entry = match read_entry(&storage, &key) {
            Ok(Some(entry)) => entry,
            Ok(None) => continue,
            Err(()) => {
                rune::marks::mark("auto_archive.postponed.live_report_invalid");
                defer(now, PENDING_RETRY_MS);
                return None;
            }
        };
        reports.insert(other_window.to_owned(), (entry.owner.clone(), entry.eligible));
        if key == own_key {
            own_fresh = entry.owner == owner && entry.eligible && now < entry.at.saturating_add(REFRESH_MS);
            continue;
        }
        // A suspended tab can look like a crashed one. Keep protecting its rows in either case.
        stale_report |= !entry.keys.is_empty()
            && !live.contains_key(other_window)
            && now >= entry.at.saturating_add(REFRESH_MS);
        for (server, id) in entry.keys {
            if !server.is_empty() && !id.is_empty() && seen.insert((server.clone(), id.clone())) {
                rows.push((ServerKey::new(server), id));
            }
        }
    }
    if !own_fresh {
        if !write_entry(&storage, window, &owner, true, &own_rows, now) {
            defer(now, RETRY_MS);
            return None;
        }
        reports.insert(window.to_owned(), (owner.clone(), true));
        let _ = dispatch(Event::Touched { window, now });
    }
    let own_candidate = (window, owner.as_str());
    let mut elected: Option<(&str, &str)> = None;
    for (window_id, expected) in &live {
        let Some((entry_owner, eligible)) = reports.get(window_id) else {
            rune::marks::mark("auto_archive.postponed.live_report_missing");
            defer(now, PENDING_RETRY_MS);
            return None;
        };
        if entry_owner != expected {
            rune::marks::mark("auto_archive.postponed.live_report_owner_mismatch");
            defer(now, PENDING_RETRY_MS);
            return None;
        }
        if *eligible {
            let candidate = (window_id.as_str(), expected.as_str());
            if elected.is_none_or(|current| candidate < current) {
                elected = Some(candidate);
            }
        }
    }
    if !reports.get(window).is_some_and(|(entry_owner, eligible)| entry_owner == &owner && *eligible) {
        rune::marks::mark("auto_archive.postponed.live_report_missing");
        defer(now, PENDING_RETRY_MS);
        return None;
    }
    if elected.is_none_or(|current| own_candidate < current) {
        elected = Some(own_candidate);
    }
    if elected != Some(own_candidate) {
        defer(now, ELECTION_RETRY_MS);
        return None;
    }
    if stale_report {
        rune::marks::mark("auto_archive.protected.stale_report");
    }
    let _ = dispatch(Event::ClearDefer);
    Some(rows)
}

/// Store heartbeat hook: refreshes this tab's entry while hidden tabs keep timers running, and
/// marks hidden tabs ineligible to sweep. Stale entries from crashed tabs stay fail-safe.
pub(super) fn heartbeat(now: i64, hidden: bool) {
    let mut effects = dispatch(Event::Heartbeat { now, hidden });
    while let Some(effect) = effects.pop() {
        match effect {
            Effect::WriteEntry { window, stamp, rows, eligible, at } => finish_write(&window, stamp, rows, eligible, at),
            Effect::RemoveEntry { window } => remove_entry(&window),
            Effect::CollectRows { .. } => {}
        }
    }
}

/// Store `pagehide` hook (non-bfcache): drop this tab's entry right away.
pub(super) fn page_hidden() {
    let mut effects = dispatch(Event::PageHidden);
    while let Some(effect) = effects.pop() {
        match effect {
            Effect::RemoveEntry { window } => remove_entry(&window),
            Effect::WriteEntry { .. } | Effect::CollectRows { .. } => {}
        }
    }
}

/// Store `pageshow` hook after bfcache restore: republish on the next poll.
pub(super) fn page_shown() {
    let _ = dispatch(Event::PageShown);
}
