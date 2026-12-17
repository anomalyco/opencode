//! Cross-web-tab open-session protection for auto-archive.
//!
//! Each tab publishes its non-draft session tabs and current session route (including while
//! Settings is open) to a per-tab same-origin `localStorage` entry owned by its live-tab instance.
//! [`other_open`] blocks while any live tab report is pending or from a reloaded document, then
//! returns other tabs' rows only on the elected eligible Sidebar tab. `None` means wait. Protection
//! applies regardless of the New navigation experiment or Auto-archive setting.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use opencode_feature_settings::new_navigation::{AutoArchive, NavMode};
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

/// `Published` is readable by `other_open`; `Blocked` fails closed and retries after `RETRY_MS`;
/// `Idle` publishes on the next `sync`.
#[derive(Default)]
enum State {
    #[default]
    Idle,
    Published(Published),
    Blocked(Blocked),
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State::Idle) };
    static HIDDEN: Cell<bool> = const { Cell::new(false) };
    static DENIED_UNTIL: Cell<i64> = const { Cell::new(0) };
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

fn base_eligible(s: &App) -> bool {
    let settings = &s.settings.new_navigation;
    if settings.auto_archive == AutoArchive::Never || settings.mode != NavMode::Sessions || !s.persists() {
        return false;
    }
    let active = crate::servers::runtime::active(s);
    matches!(rune::Tracked::untracked(&s.launch).phase(active.as_str()), Some(crate::launch::Phase::Connected))
        && matches!(
            rune::Tracked::untracked(&s.source),
            crate::Source::Live { requests: Some(_), writes: Some(_), .. }
        )
        && crate::storage::is_ready()
        && !crate::storage::seed_deferred()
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

fn block(window: &str, now: i64) {
    STATE.with(|cell| *cell.borrow_mut() = State::Blocked(Blocked { window: window.to_owned(), attempted_at: now }));
}

fn defer(now: i64, delay: i64) {
    DENIED_UNTIL.with(|cell| cell.set(now.saturating_add(delay)));
}

/// Called from the auto-archive poll every frame (even with Auto-archive set to Never). Steady
/// frames do only Rust checks: no JS or allocation until an eligible change or refresh is due.
pub(crate) fn sync(s: &App) {
    let window = s.window.id.as_str();
    let now = *s.now_ms;
    if window.is_empty() || now <= 0 {
        return;
    }
    let base = base_eligible(s);
    let eligible = base && !HIDDEN.with(|cell| cell.get());
    let stamp = stamp(s, base);
    enum Plan {
        Skip,
        Rebuild { refresh: bool },
        Heartbeat { rows: Rows },
    }
    let plan = STATE.with(|cell| match &*cell.borrow() {
        State::Blocked(blocked) if blocked.window == window && now < blocked.attempted_at.saturating_add(RETRY_MS) => {
            Plan::Skip
        }
        State::Idle | State::Blocked(_) => Plan::Rebuild { refresh: false },
        State::Published(published) if published.window == window => {
            let changed = published.stamp != stamp;
            let refresh = now >= published.at.saturating_add(REFRESH_MS);
            if !changed && !refresh {
                Plan::Skip
            } else if changed {
                Plan::Rebuild { refresh }
            } else {
                Plan::Heartbeat { rows: published.rows.clone() }
            }
        }
        State::Published(_) => Plan::Rebuild { refresh: false },
    });
    let rows = match plan {
        Plan::Skip => return,
        Plan::Heartbeat { rows } => rows,
        Plan::Rebuild { refresh } => {
            let fresh = collect_rows(s);
            if !refresh {
                let unchanged = STATE.with(|cell| {
                    if let State::Published(published) = &mut *cell.borrow_mut()
                        && published.window == window
                        && published.rows == fresh
                        && published.eligible == eligible
                    {
                        published.stamp = stamp;
                        return true;
                    }
                    false
                });
                if unchanged {
                    return;
                }
            }
            fresh
        }
    };
    let Some(owner) = super::store::web_tab_owner() else {
        block(window, now);
        return;
    };
    let Some(storage) = storage() else {
        block(window, now);
        return;
    };
    if !write_entry(&storage, window, &owner, eligible, &rows, now) {
        block(window, now);
        return;
    }
    STATE.with(|cell| {
        *cell.borrow_mut() = State::Published(Published { window: window.to_owned(), stamp, rows, at: now, eligible });
    });
}

/// Rows open in other live tabs of this origin, or `None` until all live tabs have current reports
/// and this tab is the elected eligible Sidebar sweeper. Callers must skip the sweep on `None`.
pub(crate) fn other_open(s: &App) -> Option<Vec<(ServerKey, String)>> {
    let window = s.window.id.as_str();
    let now = *s.now_ms;
    if window.is_empty() || now <= 0 || now < DENIED_UNTIL.with(|cell| cell.get()) {
        return None;
    }
    let own_rows = STATE.with(|cell| match &*cell.borrow() {
        State::Published(published) if published.window == window && published.eligible => Some(published.rows.clone()),
        _ => None,
    })?;
    let Some(owner) = super::store::web_tab_owner() else {
        defer(now, RETRY_MS);
        return None;
    };
    let Some(storage) = storage() else {
        defer(now, RETRY_MS);
        return None;
    };
    let Some(live) = super::store::live_web_tabs(&storage, now) else {
        defer(now, RETRY_MS);
        return None;
    };
    let live: HashMap<String, String> = live.into_iter().collect();
    let Some(keys) = storage_keys(&storage) else {
        defer(now, RETRY_MS);
        return None;
    };
    let own_key = scoped_key(window);
    let mut rows = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut reports: HashMap<String, (String, bool)> = HashMap::new();
    let mut own_fresh = false;
    for key in keys {
        let Some(other_window) = key.strip_prefix(PREFIX) else { continue };
        if other_window.is_empty() {
            continue;
        }
        let entry = match read_entry(&storage, &key) {
            Ok(Some(entry)) => entry,
            Ok(None) => continue,
            Err(()) => {
                defer(now, PENDING_RETRY_MS);
                return None;
            }
        };
        reports.insert(other_window.to_owned(), (entry.owner.clone(), entry.eligible));
        if key == own_key {
            own_fresh = entry.owner == owner && entry.eligible && now < entry.at.saturating_add(REFRESH_MS);
            continue;
        }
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
        STATE.with(|cell| {
            if let State::Published(published) = &mut *cell.borrow_mut()
                && published.window == window
            {
                published.at = now;
            }
        });
    }
    let own_candidate = (window, owner.as_str());
    let mut elected: Option<(&str, &str)> = None;
    for (window_id, expected) in &live {
        let Some((entry_owner, eligible)) = reports.get(window_id) else {
            defer(now, PENDING_RETRY_MS);
            return None;
        };
        if entry_owner != expected {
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
    DENIED_UNTIL.with(|cell| cell.set(0));
    Some(rows)
}

/// Store heartbeat hook: refreshes this tab's entry while hidden tabs keep timers running, and
/// marks hidden tabs ineligible to sweep. Stale entries from crashed tabs stay fail-safe.
pub(super) fn heartbeat(now: i64, hidden: bool) {
    HIDDEN.with(|cell| cell.set(hidden));
    if now <= 0 {
        return;
    }
    let published = STATE.with(|cell| match &*cell.borrow() {
        State::Published(published) => {
            Some((published.window.clone(), published.stamp.base_eligible, published.eligible, published.at))
        }
        _ => None,
    });
    let Some((window, base, eligible, at)) = published else { return };
    let next = base && !hidden;
    let refresh = now >= at.saturating_add(REFRESH_MS);
    if !refresh && next == eligible {
        return;
    }
    let rows = STATE.with(|cell| match &*cell.borrow() {
        State::Published(published) if published.window == window => Some(published.rows.clone()),
        _ => None,
    });
    let Some(rows) = rows else { return };
    let Some(owner) = super::store::web_tab_owner() else {
        block(&window, now);
        return;
    };
    let Some(storage) = storage() else {
        block(&window, now);
        return;
    };
    if !write_entry(&storage, &window, &owner, next, &rows, now) {
        block(&window, now);
        return;
    }
    STATE.with(|cell| {
        if let State::Published(published) = &mut *cell.borrow_mut()
            && published.window == window
        {
            published.at = now;
            published.eligible = next;
        }
    });
}

/// Store `pagehide` hook (non-bfcache): drop this tab's entry right away.
pub(super) fn page_hidden() {
    let removed = STATE.with(|cell| {
        let mut state = cell.borrow_mut();
        let window = match &*state {
            State::Published(published) => Some(published.window.clone()),
            State::Blocked(blocked) => Some(blocked.window.clone()),
            State::Idle => None,
        };
        *state = State::Idle;
        window
    });
    if let Some(window) = removed
        && let Some(storage) = storage()
    {
        let _ = storage.remove_item(&scoped_key(&window));
    }
}

/// Store `pageshow` hook after bfcache restore: republish on the next poll.
pub(super) fn page_shown() {
    STATE.with(|cell| *cell.borrow_mut() = State::Idle);
    HIDDEN.with(|cell| cell.set(false));
    DENIED_UNTIL.with(|cell| cell.set(0));
}
