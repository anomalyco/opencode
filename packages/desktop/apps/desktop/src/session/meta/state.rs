//! Whether an open session tab can show: its session is known, still resolving, gone from its
//! server, or its server isn't answering. One state per (server, session), as OpenCode Desktop's
//! `packages/app/src/session/resolution-machine.ts` (`resolving | unreachable | ready |
//! not-found`, 30 s `SESSION_RESOLUTION_TIMEOUT_MS`), combined with the server's health into what
//! the tab shows (`sessionRouteView`): a session it holds shows even while its server is away; one
//! it doesn't shows "Can't reach this server" (`session/server-unavailable-panel.tsx`), and one its
//! server deleted "This session cannot be found" (`session/route-error.tsx`). Beyond Desktop, a
//! session whose messages are on screen is never replaced by a panel: offline, signed out or on
//! an unsupported server it stays readable, and the header says which ([`status`]).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kit::servers::ServerKey;

use rune::machine::Effects;
use rune::{El, Tx, WakeKey};

use crate::palette::Pal;
use crate::reconnect::ServerId;
use crate::view::server_unavailable::{self, Cover, Dismiss};
use crate::{App, Route};

/// How long a session nothing knows yet may wait for its server before the tab says it can't
/// reach it (`SESSION_RESOLUTION_TIMEOUT_MS`).
pub const TIMEOUT: f64 = 30.0;
const INDEX_THRESHOLD: usize = 8;
/// Per-`App` even `WakeKey` allocator (`0x0400_META_...`, step `+2`) for Storybook shared runtimes.
static NEXT_META_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0400_4D45_5441_0000);
static ARMED_WAKE: opencode_kernel::Slot<MetaWake> = opencode_kernel::Slot::new_untracked_mut();
struct MetaWake { key: WakeKey, armed: Option<f64> }
impl Default for MetaWake {
    fn default() -> Self { Self { key: WakeKey::new(NEXT_META_WAKE_KEY.fetch_add(2, Ordering::Relaxed)), armed: None } }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Resolution {
    /// Asked for at `since`; nothing knows it yet.
    Resolving { since: f64 },
    /// Its server knows it.
    Ready,
    /// Nothing answered within [`TIMEOUT`]; a late answer still decides.
    Unreachable,
    /// Its server doesn't have it (a 404, or deleted while open).
    NotFound,
}

#[derive(Clone, Copy, Debug)]
pub enum ResolutionEvent {
    /// The tab opened at `now`; `known`: its session's info is here.
    Opened { known: bool, now: f64 },
    /// Its info or a page landed.
    Known,
    /// Its server answered that it doesn't have it.
    Missing,
    /// The server is back: a target that didn't resolve tries again.
    Reconnected { now: f64 },
    Tick { now: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ResolutionEffect {
    WakeAt(f64),
    Repaint,
}

impl Resolution {
    /// The state after `event` (`None` before the tab opened), and what to do.
    pub fn step(state: Option<Resolution>, event: ResolutionEvent) -> (Option<Resolution>, Effects<ResolutionEffect>) {
        use ResolutionEffect::*;
        match (state, event) {
            (Some(state), ResolutionEvent::Opened { .. }) => (Some(state), Effects::none()),
            (None, ResolutionEvent::Opened { known: true, .. }) => (Some(Resolution::Ready), Effects::none()),
            (None, ResolutionEvent::Opened { known: false, now }) => (Some(Resolution::Resolving { since: now }), Effects::one(WakeAt(now + TIMEOUT))),
            (Some(Resolution::Resolving { .. } | Resolution::Unreachable | Resolution::NotFound), ResolutionEvent::Known) => (Some(Resolution::Ready), Effects::one(Repaint)),
            (_, ResolutionEvent::Missing) => (Some(Resolution::NotFound), Effects::one(Repaint)),
            (Some(Resolution::Resolving { .. } | Resolution::Unreachable), ResolutionEvent::Reconnected { now }) => (Some(Resolution::Resolving { since: now }), Effects::two(Repaint, WakeAt(now + TIMEOUT))),
            (Some(Resolution::Resolving { since }), ResolutionEvent::Tick { now }) if now - since >= TIMEOUT => (Some(Resolution::Unreachable), Effects::one(Repaint)),
            (state, _) => (state, Effects::none()),
        }
    }
}

/// What an open session tab shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// The session (or, while it resolves, what this window holds of it).
    Session,
    /// Its server refused our credentials (`ServerSignedOutPanel`).
    SignedOut,
    /// Its server runs a version this app can't use.
    Incompatible,
    Unreachable,
    NotFound,
}

#[derive(Clone, Debug)]
struct Entry {
    resolution: Resolution,
    /// Known parent session ID on `server`, preserved across 404 stub pruning and
    /// `session.deleted` so a missing child route still resolves to its parent tab and offers
    /// `Main session` recovery instead of closing the parent tab.
    parent: Option<Box<str>>,
}

/// Every open session's resolution, by server then session. Nested so `get` and `forget` look
/// up by borrowed `&str` without allocating; SipHash guards server-supplied session keys.
#[derive(Default)]
pub struct States(HashMap<ServerId, HashMap<String, Entry>>);

impl States {
    pub fn get(&self, server: &str, id: &str) -> Option<Resolution> {
        self.0.get(server)?.get(id).map(|e| e.resolution)
    }

    pub fn parent(&self, server: &str, id: &str) -> Option<&str> {
        self.0.get(server)?.get(id)?.parent.as_deref()
    }

    pub fn ids(&self, server: &str) -> impl Iterator<Item = &String> {
        self.0.get(server).into_iter().flatten().map(|(id, _)| id)
    }

    pub fn has_or_is_parent(&self, server: &str, id: &str) -> bool {
        self.0.get(server).is_some_and(|ids| {
            ids.contains_key(id) || ids.values().any(|e| e.parent.as_deref() == Some(id))
        })
    }

    /// Counts how many entries on `server` record each ID in `ids` as their direct parent.
    /// Returns `None` for small batches so callers avoid allocating a lookup table.
    pub(crate) fn parent_counts_in<'a>(
        &self,
        server: &str,
        ids: &'a [String],
        id_set: Option<&HashSet<&'a str>>,
    ) -> Option<HashMap<&'a str, usize>> {
        if ids.len() <= 2 {
            return None;
        }
        let entries = self.0.get(server);
        if entries.is_none_or(|m| m.len() <= INDEX_THRESHOLD) && ids.len() <= INDEX_THRESHOLD {
            return None;
        }
        let local_set: Option<HashSet<&'a str>> = (id_set.is_none()
            && ids.len() > INDEX_THRESHOLD
            && entries.is_some_and(|m| m.len() > INDEX_THRESHOLD))
        .then(|| ids.iter().map(String::as_str).collect());
        let active_set = id_set.or(local_set.as_ref());
        let mut counts = HashMap::new();
        if let Some(entries) = entries {
            for entry in entries.values() {
                if let Some(parent) = entry.parent.as_deref()
                    && let Some(key) = match active_set {
                        Some(set) => set.get(parent).copied(),
                        None => ids.iter().find(|d| d.as_str() == parent).map(String::as_str),
                    }
                {
                    *counts.entry(key).or_insert(0) += 1;
                }
            }
        }
        Some(counts)
    }

    /// Approximate heap bytes retained by per-server session resolution and parent-lineage maps.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        fn map_bytes<K, V>(cap: usize) -> usize {
            if cap == 0 {
                return 0;
            }
            let raw = cap.saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
            raw.checked_next_power_of_two()
                .unwrap_or(raw)
                .saturating_mul(size_of::<(K, V)>().saturating_add(1))
                .saturating_add(16)
        }
        let mut total = map_bytes::<ServerId, HashMap<String, Entry>>(self.0.capacity());
        for (srv, inner) in &self.0 {
            total = total
                .saturating_add(srv.capacity())
                .saturating_add(map_bytes::<String, Entry>(inner.capacity()));
            for (sid, entry) in inner {
                total = total
                    .saturating_add(sid.capacity())
                    .saturating_add(entry.parent.as_deref().map_or(0, str::len));
            }
        }
        total
    }

    pub(crate) fn extend_descendants(&self, server: &str, ids: &mut Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let Some(entries) = self.0.get(server) else { return };
        if entries.len() <= INDEX_THRESHOLD && ids.len() <= INDEX_THRESHOLD {
            loop {
                let before = ids.len();
                for (id, entry) in entries {
                    if let Some(parent) = entry.parent.as_deref()
                        && ids.iter().any(|d| d == parent)
                        && !ids.contains(id)
                    {
                        ids.push(id.clone());
                    }
                }
                if ids.len() == before {
                    break;
                }
            }
            return;
        }
        if ids.len() <= INDEX_THRESHOLD
            && !entries
                .values()
                .any(|entry| entry.parent.as_deref().is_some_and(|p| ids.iter().any(|d| d == p)))
        {
            return;
        }
        let added: Vec<&str> = {
            let mut visited: HashSet<&str> = HashSet::with_capacity(ids.len());
            let mut queue: Vec<&str> = Vec::with_capacity(ids.len());
            for id in &*ids {
                if visited.insert(id.as_str()) {
                    queue.push(id.as_str());
                }
            }
            let mut by_parent: HashMap<&str, Vec<&str>> = HashMap::new();
            for (id, entry) in entries {
                if let Some(parent) = entry.parent.as_deref() {
                    by_parent.entry(parent).or_default().push(id.as_str());
                }
            }
            let mut out: Vec<&str> = Vec::new();
            let mut at = 0;
            while at < queue.len() {
                if let Some(children) = by_parent.get(queue[at]) {
                    for &child in children {
                        if visited.insert(child) {
                            queue.push(child);
                            out.push(child);
                        }
                    }
                }
                at += 1;
            }
            out
        };
        if !added.is_empty() {
            ids.extend(added.into_iter().map(str::to_owned));
        }
    }

    fn apply(&mut self, server: &str, id: &str, parent: Option<&str>, event: ResolutionEvent) -> Effects<ResolutionEffect> {
        let (next, effects) = Resolution::step(self.get(server, id), event);
        match next {
            Some(next) => self.set(server, id, next, parent.filter(|p| *p != id)),
            None => self.forget(server, id),
        }
        effects
    }

    /// Stores `next`, allocating owned keys only for a server or session seen the first time.
    fn set(&mut self, server: &str, id: &str, next: Resolution, parent: Option<&str>) {
        let Some(ids) = self.0.get_mut(server) else {
            self.0.entry(server.to_owned()).or_default().insert(
                id.to_owned(),
                Entry { resolution: next, parent: parent.map(Box::from) },
            );
            return;
        };
        if let Some(entry) = ids.get_mut(id) {
            entry.resolution = next;
            if let Some(p) = parent
                && entry.parent.as_deref() != Some(p)
            {
                entry.parent = Some(Box::from(p));
            }
        } else {
            ids.insert(id.to_owned(), Entry { resolution: next, parent: parent.map(Box::from) });
        }
    }

    fn set_parent_if_present(&mut self, server: &str, id: &str, parent: &str) {
        if parent != id
            && let Some(entry) = self.0.get_mut(server).and_then(|ids| ids.get_mut(id))
            && entry.parent.as_deref() != Some(parent)
        {
            entry.parent = Some(Box::from(parent));
        }
    }

    /// A tab that closes forgets its session's resolution.
    pub fn forget(&mut self, server: &str, id: &str) {
        let Some(ids) = self.0.get_mut(server) else { return };
        ids.remove(id);
        if ids.is_empty() {
            self.0.remove(server);
        }
    }

    /// Ids of `server`'s sessions still resolving or unreachable.
    fn retrying(&self, server: &str) -> impl Iterator<Item = &String> {
        self.0
            .get(server)
            .into_iter()
            .flatten()
            .filter(|(_, e)| matches!(e.resolution, Resolution::Resolving { .. } | Resolution::Unreachable))
            .map(|(id, _)| id)
    }

    /// Retrying sessions on `server` whose resolution would transition at `now`:
    /// `(id, true)` for `ResolutionEvent::Known`, `(id, false)` for `ResolutionEvent::Tick`.
    fn due_transitions(
        &self,
        server: &str,
        now: f64,
        mut is_known: impl FnMut(&str) -> bool,
    ) -> Vec<(String, bool)> {
        let mut due = Vec::new();
        for (id, entry) in self.0.get(server).into_iter().flatten() {
            let known = match entry.resolution {
                Resolution::Resolving { .. } | Resolution::Unreachable if is_known(id) => true,
                Resolution::Resolving { since } if now - since >= TIMEOUT => false,
                _ => continue,
            };
            due.push((id.clone(), known));
        }
        due
    }

    /// Non-swapping O(1) tri-state readiness probe for parked servers (`session_state::poll`).
    pub(crate) fn parked_readiness(
        &self,
        server: &str,
        now: f64,
        now_inst: rune::time::Instant,
        has_session: impl Fn(&str) -> bool,
    ) -> crate::tick::ParkedReadiness {
        use crate::tick::ParkedReadiness;
        let mut out = ParkedReadiness::Idle;
        for (id, entry) in self.0.get(server).into_iter().flatten() {
            let next = match entry.resolution {
                Resolution::Resolving { since } => {
                    if has_session(id) { return ParkedReadiness::ReadyNow; }
                    ParkedReadiness::from_clock_due(since + TIMEOUT, now, now_inst)
                }
                Resolution::Unreachable if has_session(id) => return ParkedReadiness::ReadyNow,
                _ => ParkedReadiness::Idle,
            };
            out = out.merge(next);
            if out.is_ready() { return out; }
        }
        out
    }
}

fn server(s: &App) -> ServerId { crate::launch::window_server(s).unwrap_or_default() }

/// True when `id` in `s.sessions` is a live client-inserted placeholder (`open_subagent_session`
/// or `open_mentioned`) that the server has never confirmed (`created == 0 && updated == 0`)
/// and that holds no loaded messages or pending start.
fn is_unconfirmed_stub(s: &App, id: &str) -> bool {
    matches!(rune::Tracked::untracked(&s.source), crate::Source::Live { .. })
        && !rune::Tracked::untracked(&s.queue.starts).has(id)
        && rune::Tracked::untracked(&s.transcripts).get(id).is_none_or(|t| t.messages.is_empty())
        && s.session_untracked(id).is_some_and(|i| i.created == 0 && i.updated == 0)
}

/// Removes an unconfirmed placeholder `SessionInfo` for `id` so a 404 or dismissed dead child
/// never lingers in `s.sessions`, the sidebar, or session search.
pub fn prune_stub(s: &mut App, id: &str) -> bool {
    if !is_unconfirmed_stub(s, id) {
        return false;
    }
    let before = rune::Tracked::untracked(&s.sessions).len();
    s.sessions.retain(|x| x.id != id);
    let removed = rune::Tracked::untracked(&s.sessions).len() != before;
    if removed {
        s.session_search.invalidate();
        if rune::Tracked::untracked(&s.running).contains(id) {
            s.running.remove(id);
        }
    }
    removed
}

pub fn is_missing(s: &App, id: &str) -> bool {
    let srv = s.checkout.active_untracked().as_str();
    rune::Tracked::untracked(&s.services.session_states).get(srv, id) == Some(Resolution::NotFound)
}

pub fn known_parent_here<'a>(s: &'a App, id: &str) -> Option<&'a str> {
    let srv = s.checkout.active_untracked().as_str();
    rune::Tracked::untracked(&s.services.session_states).parent(srv, id)
}

pub(crate) fn ancestors_here<'a>(s: &'a App, id: &'a str) -> impl Iterator<Item = &'a str> {
    let mut seen = [""; 33];
    let mut len = 0usize;
    let mut next = Some(id);
    std::iter::from_fn(move || {
        let cur = next.take()?;
        seen[len] = cur;
        len += 1;
        if len < seen.len() {
            let parent = match s.session_untracked(cur) {
                Some(info) => info.parent.as_deref(),
                None => known_parent_here(s, cur),
            };
            next = parent.filter(|p| !p.is_empty() && !seen[..len].contains(p));
        }
        Some(cur)
    })
}

fn off_checkout_ancestors(s: &App, srv: &ServerKey, id: &str) -> Vec<String> {
    let states = rune::Tracked::untracked(&s.services.session_states);
    let walk = |sessions: &[opencode_kit::model::SessionInfo]| {
        let mut chain = Vec::with_capacity(4);
        let mut cur = id;
        chain.push(cur.to_owned());
        while chain.len() < 33 {
            let parent = match sessions.iter().find(|x| x.id == cur) {
                Some(info) => info.parent.as_deref(),
                None => states.parent(srv.as_str(), cur),
            };
            let Some(p) = parent.filter(|p| !p.is_empty() && !chain.iter().any(|seen| seen == p)) else {
                break;
            };
            chain.push(p.to_owned());
            cur = p;
        }
        chain
    };
    let via_peer = crate::servers::runtime::peer(srv)
        .and_then(|peer| peer.with_data(|sessions, _, _| walk(sessions)));
    #[cfg(not(target_arch = "wasm32"))]
    let via_peer = via_peer.or_else(|| {
        crate::servers::runtime::with_parked_session_data(s, srv, |sessions, _| walk(sessions))
    });
    via_peer.unwrap_or_else(|| walk(&[]))
}

/// Whether `id` or any of its ancestors on `srv` satisfies `pred` without swapping checkouts.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn ancestors_any_on(s: &App, srv: &ServerKey, id: &str, pred: impl FnMut(&str) -> bool) -> bool {
    if srv == crate::servers::runtime::active(s) {
        ancestors_here(s, id).any(pred)
    } else {
        let mut pred = pred;
        off_checkout_ancestors(s, srv, id).iter().any(|a| pred(a.as_str()))
    }
}

pub fn note_parent(s: &mut App, id: &str, parent: &str) {
    let srv = server(s);
    if rune::Tracked::untracked(&s.services.session_states).parent(&srv, id) != Some(parent) {
        s.services.session_states.set_parent_if_present(&srv, id, parent);
    }
}

pub fn tab_root_of<'a>(s: &'a App, srv: &ServerKey, id: &'a str) -> std::borrow::Cow<'a, str> {
    if srv == crate::servers::runtime::active(s) {
        return std::borrow::Cow::Borrowed(crate::launch::saved::page_tab::root_of(s, id));
    }
    match off_checkout_ancestors(s, srv, id).pop() {
        Some(root) if root != id => std::borrow::Cow::Owned(root),
        _ => std::borrow::Cow::Borrowed(id),
    }
}

fn direct_parent(s: &App, srv: &str, id: &str) -> Option<String> {
    s.session_untracked(id)
        .and_then(|i| i.parent.as_deref())
        .or_else(|| rune::Tracked::untracked(&s.services.session_states).parent(srv, id))
        .or_else(|| {
            let root = crate::launch::saved::page_tab::root_of(s, id);
            (root != id).then_some(root)
        })
        .filter(|p| *p != id)
        .map(str::to_owned)
}

fn direct_parent_on(s: &App, srv: &ServerKey, id: &str) -> Option<String> {
    if srv == s.checkout.active_untracked() {
        return direct_parent(s, srv.as_str(), id);
    }
    off_checkout_ancestors(s, srv, id).into_iter().nth(1)
}

fn wake_armed(s: &App) -> bool { s.kernel.slots.try_untracked(&ARMED_WAKE).is_some_and(|w| w.armed.is_some()) }
fn run_effects(effects: Effects<ResolutionEffect>, mut tx: Option<&mut Tx>) -> (bool, bool) {
    effects.into_iter().fold((false, false), |(changed, wake), effect| match effect {
        ResolutionEffect::WakeAt(_) => (changed, true),
        ResolutionEffect::Repaint => { if let Some(tx) = tx.as_deref_mut() { tx.instant(); } (true, wake) }
    })
}
fn sync_wake(s: &mut App, tx: &mut Tx) {
    let (now, clock) = (*s.clock, tx.clock());
    let due = (now.is_finite() && clock.is_finite()).then(|| {
        let (states, active) = (rune::Tracked::untracked(&s.services.session_states), s.checkout.active_untracked());
        s.checkout.keys_untracked_ref().filter_map(|k| states.0.get(k.as_str())?.values().filter_map(|e| match e.resolution {
            Resolution::Resolving { since } => Some(since + TIMEOUT).filter(|&d| d.is_finite() && (k == active || d > now)),
            _ => None,
        }).reduce(f64::min)).reduce(f64::min)
    }).flatten();
    if let Some(at) = due {
        if s.kernel.slots.try_untracked(&ARMED_WAKE).and_then(|w| w.armed).is_some_and(|p| p > clock && p > now && p.to_bits() == at.to_bits()) { return; }
        let slot = s.kernel.slots.get_or_default_mut_untracked(&ARMED_WAKE);
        slot.armed = Some(at);
        tx.wake_at_key(slot.key, at);
    } else if let Some(slot) = s.kernel.slots.try_get_mut_untracked(&ARMED_WAKE) && slot.armed.take().is_some() { tx.cancel_wake(slot.key); }
}
fn run_opt(s: &mut App, effects: Effects<ResolutionEffect>, mut tx: Option<&mut Tx>) -> bool {
    let (changed, wake) = run_effects(effects, tx.as_deref_mut());
    if let Some(tx) = tx && (wake || (changed && wake_armed(s))) { sync_wake(s, tx); }
    changed
}
fn run(s: &mut App, effects: Effects<ResolutionEffect>, tx: &mut Tx) -> bool { run_opt(s, effects, Some(tx)) }

/// The tab of `id` opened.
pub fn opened(s: &mut App, id: &str, tx: &mut Tx) {
    let (existing, parent) = {
        let srv = crate::servers::runtime::active(s).as_str();
        let parent = direct_parent(s, srv, id);
        let states = rune::Tracked::untracked(&s.services.session_states);
        let unchanged = states.get(srv, id).filter(|_| {
            parent
                .as_deref()
                .is_none_or(|p| states.parent(srv, id) == Some(p))
        });
        (unchanged, parent)
    };
    if let Some(current) = existing {
        if current == Resolution::NotFound {
            prune_stub(s, id);
        }
        return;
    }
    let srv = server(s);
    let known = s.session(id).is_some() && !is_unconfirmed_stub(s, id);
    let now = *s.clock;
    let effects = s.services.session_states.apply(&srv, id, parent.as_deref(), ResolutionEvent::Opened { known, now });
    if rune::Tracked::untracked(&s.services.session_states).get(&srv, id) == Some(Resolution::NotFound) {
        prune_stub(s, id);
    }
    run(s, effects, tx);
}

/// `id`'s server proved it exists (a pending start promoted, or a page landed): a tab waiting on
/// it — or previously marked not-found by a race — recovers to ready.
pub fn known(s: &mut App, id: &str, tx: &mut Tx) -> bool {
    let srv = server(s);
    let parent = direct_parent(s, &srv, id);
    let effects = s.services.session_states.apply(&srv, id, parent.as_deref(), ResolutionEvent::Known);
    run(s, effects, tx)
}

/// `id`'s server said it doesn't have it: a read answered 404, or it was deleted while open.
/// A session still in `queue.starts` has not been created on the server yet, so a 404 does not
/// mark its tab missing.
pub fn missing(s: &mut App, id: &str, tx: &mut Tx) -> bool {
    missing_with_parent(s, id, None, tx)
}

pub fn missing_with_parent(s: &mut App, id: &str, hint_parent: Option<&str>, tx: &mut Tx) -> bool {
    let srv = s.checkout.active_untracked().clone();
    missing_on_server(s, &srv, id, hint_parent, Some(tx))
}

pub fn missing_on_server(
    s: &mut App,
    srv: &ServerKey,
    id: &str,
    hint_parent: Option<&str>,
    tx: Option<&mut Tx>,
) -> bool {
    if rune::Tracked::untracked(&s.queue.starts).has_rollback(id) {
        return false;
    }
    let parent = hint_parent
        .filter(|p| *p != id)
        .map(str::to_owned)
        .or_else(|| direct_parent_on(s, srv, id));
    let on_active = srv == s.checkout.active_untracked();
    let pruned = if on_active {
        prune_stub(s, id)
    } else {
        crate::servers::runtime::with_server_no_snap(s, srv, |s| prune_stub(s, id)).unwrap_or(false)
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::restore::copies::meta::forget_copies(s, srv, &[id.to_owned()]);
    let effects = s
        .services
        .session_states
        .apply(srv.as_str(), id, parent.as_deref(), ResolutionEvent::Missing);
    let is_routed = matches!(
        rune::Tracked::untracked(&s.route),
        Route::Session { id: open, server } if server == srv && open == id
    );
    let has_tab = rune::Tracked::untracked(&s.tabs)
        .iter()
        .any(|t| !t.is_draft() && t.server == *srv && t.id == id);
    if !is_routed && !has_tab {
        if on_active {
            s.forget_history(|_, hid| hid == id);
        } else {
            crate::servers::runtime::with_server_no_snap(s, srv, |s| {
                s.forget_history(|_, hid| hid == id);
            });
        }
    }
    run_opt(s, effects, tx) || pruned
}

/// The server came back: what didn't resolve tries again.
pub fn reconnected(s: &mut App, tx: &mut Tx) {
    let (srv, now, mut sync) = (server(s), *s.clock, false);
    let ids: Vec<String> = s.services.session_states.retrying(&srv).cloned().collect();
    for id in ids {
        let (changed, wake) = run_effects(s.services.session_states.apply(&srv, &id, None, ResolutionEvent::Reconnected { now }), Some(&mut *tx));
        sync |= changed || wake;
        s.reload_session(&id);
    }
    if sync { sync_wake(s, tx); }
}

/// `poll`: a resolving session its info or page reached is ready; one that waited too long can't
/// be reached.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let (key, now) = (s.checkout.active_untracked().as_str(), *s.clock);
    let due = rune::Tracked::untracked(&s.services.session_states)
        .due_transitions(key, now, |id| s.session_untracked(id).is_some() && !is_unconfirmed_stub(s, id));
    if due.is_empty() { if wake_armed(s) { sync_wake(s, tx); } return false; }
    let (srv, mut changed, mut sync) = (server(s), false, false);
    for (id, known) in due {
        let parent = known.then(|| direct_parent(s, &srv, &id)).flatten();
        let event = if known { ResolutionEvent::Known } else { ResolutionEvent::Tick { now } };
        let (c, w) = run_effects(s.services.session_states.apply(&srv, &id, parent.as_deref(), event), Some(&mut *tx));
        changed |= c; sync |= w;
    }
    if sync || wake_armed(s) { sync_wake(s, tx); }
    changed
}

/// What the tab of `id` shows: its resolution with its server's health, as `sessionRouteView`
/// (`resolution-machine.ts:151-179`), with one difference: a session whose messages are loaded
/// (from its server, or the boot record's preview at launch) stays readable whatever its server
/// says, and the header says why it isn't live ([`status`]). Desktop covers it with the signed
/// out or incompatible panel, and an unreachable one whose info it hadn't listed.
pub fn view(s: &App, id: &str) -> View {
    let key = crate::servers::runtime::active(s);
    let resolution = s.services.session_states.get(key.as_str(), id);
    if resolution == Some(Resolution::NotFound) {
        return View::NotFound;
    }
    if s.transcripts.get(id).is_some_and(|t| !t.messages.is_empty()) {
        return View::Session;
    }
    match server_unavailable::cover(key) {
        Some(Cover::SignedOut) => return View::SignedOut,
        Some(Cover::Incompatible) => return View::Incompatible,
        None => {}
    }
    let known = s.session_untracked(id).is_some() && !is_unconfirmed_stub(s, id);
    match resolution {
        Some(Resolution::Ready) => View::Session,
        _ if known && !offline(s) => View::Session,
        Some(Resolution::Unreachable) => View::Unreachable,
        // Nothing known of it and its server isn't answering (never reached, its stream is down,
        // or its health check failed): say so rather than wait blank, as Desktop's
        // `unreachable | stopped` health does.
        _ if offline(s) || crate::reconnect::link_of(s, key.as_str()).dropped() => View::Unreachable,
        _ => View::Session,
    }
}

/// The window's server didn't answer its launch, or its health says nothing answers it.
fn offline(s: &App) -> bool {
    crate::launch::offline(s) || server_unavailable::unreachable(crate::servers::runtime::active(s))
}

/// What the session header says beside a session that shows while its server can't serve it
/// live: signed out (with Sign in again), an unsupported version, offline, or the stream
/// reconnecting. Nothing while it's live.
pub fn status(s: &App, p: &Pal) -> Option<El> {
    use crate::servers::runtime::LinkStatusKind;
    let kind = crate::servers::runtime::active_link_status_kind(s)?;
    let key = s.checkout.active_untracked();
    let small = |words: &str| rune::text(words.to_owned()).key("connection-status").font(crate::view::UI_SMALL).color(p.faint);
    // One machine says it (`opencode_kit::servers::link`), stepped by the stream, the other
    // calls, the launch, the health probe and the OS (`reconnect`).
    Some(match kind {
        LinkStatusKind::SignedOut => server_unavailable::signed_out_status(p, key),
        LinkStatusKind::Incompatible => small(opencode_i18n::t!("session.error.incompatible")),
        // Something on the network answers in the server's place (a sign-in page).
        LinkStatusKind::Intercepted => small(opencode_i18n::t!("rune.session.interceptedCopy")),
        LinkStatusKind::Offline => small(opencode_i18n::t!("rune.session.offlineCopy")),
        // It took the launch's connection and hasn't answered since (`launch::FIRST_PATIENCE`).
        LinkStatusKind::Slow => small(opencode_i18n::t!("rune.session.slowCopy")),
        LinkStatusKind::Reconnecting => small(opencode_i18n::t!("rune.session.reconnecting")),
    })
}

/// When `id` on `srv` is a child session inside a parent session or parent tab (rather than a
/// tab's own root session), returns the surviving ancestor or tab session ID to navigate back to.
pub fn return_target(s: &App, srv: &ServerKey, id: &str) -> Option<String> {
    if s.tabs.iter().any(|t| !t.is_draft() && t.server == *srv && t.id == id) {
        return None;
    }
    let states = rune::Tracked::untracked(&s.services.session_states);
    let is_gone = |cand: &str| states.get(srv.as_str(), cand) == Some(Resolution::NotFound);
    if srv == crate::servers::runtime::active(s) {
        for anc in s.ancestors(id).skip(1) {
            if !is_gone(anc) {
                return Some(anc.to_owned());
            }
        }
    } else {
        for anc in off_checkout_ancestors(s, srv, id).into_iter().skip(1) {
            if !is_gone(&anc) {
                return Some(anc);
            }
        }
    }
    s.current_tab()
        .and_then(|uid| s.tab(&uid))
        .filter(|t| !t.is_draft() && t.server == *srv && t.id != id && !is_gone(&t.id))
        .map(|t| t.id.clone())
}

pub fn can_return_to_parent(s: &App) -> bool {
    let Route::Session { id, server } = &*s.route else { return false };
    view(s, id) != View::Session && return_target(s, server, id).is_some()
}

pub fn try_return_to_parent(s: &mut App, tx: &mut Tx) -> bool {
    let Route::Session { id, server } = (*s.route).clone() else { return false };
    if view(s, &id) == View::Session {
        return false;
    }
    let Some(parent) = return_target(s, &server, &id) else { return false };
    return_to_parent(s, &id, &parent, tx);
    true
}

/// Dismisses an unavailable or missing child session view by cleaning up any unconfirmed stub and
/// navigation history for `child` (preserving `Resolution::NotFound` in `session_states` until tab
/// close so dead child links stay suppressed), then navigating back to `parent`.
pub fn return_to_parent(s: &mut App, child: &str, parent: &str, tx: &mut Tx) {
    tx.instant();
    let srv = match (*s.route).clone() {
        Route::Session { server, .. } => {
            crate::servers::runtime::switch(s, &server);
            server.as_str().to_owned()
        }
        _ => server(s),
    };
    let not_found = rune::Tracked::untracked(&s.services.session_states).get(&srv, child) == Some(Resolution::NotFound);
    let pruned = prune_stub(s, child);
    if pruned && !not_found {
        s.services.session_states.forget(&srv, child);
    }
    if not_found || pruned {
        s.forget_history(|_, hid| hid == child);
    }
    s.open(parent, tx);
}

/// The open session's panel, when it can't show.
pub fn panel(s: &App, p: &Pal, id: &str) -> Option<El> {
    let Route::Session { id: open, server } = &*s.route else { return None };
    if open != id {
        return None;
    }
    let v = view(s, id);
    if v == View::Session {
        return None;
    }
    let parent = return_target(s, server, id);
    let tab = s.current_tab();
    let dismiss = match parent.as_deref() {
        Some(parent) => Dismiss::BackToParent { child: id, parent },
        None => Dismiss::CloseTab(tab.as_deref().unwrap_or(id)),
    };
    match v {
        View::Session => None,
        View::SignedOut => Some(server_unavailable::signed_out(p, server)),
        View::Incompatible => Some(server_unavailable::unavailable(p, server_unavailable::Reason::Incompatible, server, Some(dismiss))),
        View::Unreachable => Some(server_unavailable::unavailable(p, server_unavailable::Reason::Unreachable, server, Some(dismiss))),
        View::NotFound => Some(server_unavailable::not_found(p, server, id, dismiss)),
    }
}
