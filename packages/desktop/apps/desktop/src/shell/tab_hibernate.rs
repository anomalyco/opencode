//! Idle completed-subagent and (`wasm32`-only) background-tab hibernation.
//!
//! Evicts **only** reloadable heavy payloads (`pages`, `transcripts`, `context_windows`, cached
//! `review` diff blobs, `turn_diffs`):
//! - **Native desktop (`not(target_arch = "wasm32")`):** evicts ONLY completed, non-routed,
//!   non-open-tab child subagents (including nested completed grandchildren) after
//!   `SUBAGENT_IDLE_SECS` (30 s). Every open non-draft session tab in `App::tabs` across ALL
//!   servers (both active and `ServerHalf::Parked`, across every group/section/pin mode)
//!   permanently keeps its `Transcript`, `Pages` state, and `ContextWindows` resident so rapidly
//!   switching open tabs stays instant with zero loading flash, while `session::pages::cold_pack`
//!   compresses completed off-screen turns off-UI (retaining the `BG_KEEP_TAIL = 24` hot tail,
//!   saved scroll anchors, and unfinished work).
//! - **`wasm32`:** preserves `SweepPolicy::Timed` background-tab hibernation
//!   (`WARM_BACKGROUND_TABS = 1`, `TAB_IDLE_SECS = 30.0`) and `SweepPolicy::ImmediateHidden`
//!   (`0` warm tabs, `0 s` grace) for grow-only Wasm linear memory and mobile Safari Jetsam safety.
//!
//! Parent timeline rows (`session_view::activity::event_row::subagent`) render purely from the
//! parent's tool part and `SessionInfo` (`TimelineHost::subagent_run` has no live UI callers),
//! so completed child `Transcript`s need not stay pinned behind ancestor holds; clicking into a
//! finished child reloads it on demand via `open_page`. Running subagents, completed subagents
//! with a running descendant, routed/opening subagents, and subagents shown in another window
//! stay warm via `collect_protected`'s upward ancestor chains. Before dropping a child's
//! `Transcript`, an empty `SessionInfo::model` is backfilled from its last assistant step so the
//! activity panel keeps showing the provider icon and model tooltip (`timeline/subagents.rs:131`).
//! Open tabs' `App::tabs`, `App::sessions` (titles/badges/unread dots), `SessionReview` UI state
//! (including subagents whose ancestor root tab is still open), scroll places
//! (`restore::RESTORE` / `KEPT_PLACES`, `timeline_fx.ends`), composer drafts, and in-app browser
//! panes (`workspace_panes.browser`) stay untouched. Global `retain_user_messages` is left
//! strictly to `memory_reclaim` rest sweeps so active sweeps never race peer page workers.

#![forbid(unsafe_code)]

pub(crate) mod sweep;

use std::collections::HashSet;

use opencode_kit::servers::ServerKey;
use opencode_runtime::machines::tab_hibernate::{
    PhaseEffect, PhaseEvent, SessionKey, SweepPhase, SweepPolicy, TabWarmth, step_phase,
};
use rune::Tracked;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{App, Route, Source, windows};
use sweep::{run_all_servers, scan_active_only};

/// Untracked snapshot skipping steady-state frames without allocating or bumping `Tracked` cells.
/// Omits `transcripts` version so streaming token deltas never trigger scans (only map size does).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fingerprint {
    route_ver: u64,
    tabs_ver: u64,
    pins_ver: Option<u64>,
    running_ver: u64,
    stops_ver: u64,
    pending_ver: u64,
    requests_ver: u64,
    inboxes_ver: u64,
    unsent_ver: u64,
    starts_ver: u64,
    checkout_ver: u64,
    parked_stamp: u64,
    transcripts_len: usize,
    sessions_len: usize,
    has_pool: bool,
    opening_present: bool,
    other_unreported: bool,
    live: bool,
    online: bool,
}

impl Fingerprint {
    fn capture(s: &App) -> Self {
        let live = matches!(*Tracked::untracked(&s.source), Source::Live { .. });
        Self {
            route_ver: Tracked::version(&s.route),
            tabs_ver: Tracked::version(&s.tabs),
            pins_ver: active_pins(s).map(Tracked::version),
            running_ver: Tracked::version(&s.running),
            stops_ver: Tracked::version(&s.stops),
            pending_ver: Tracked::version(&s.pending),
            requests_ver: Tracked::version(&s.requests),
            inboxes_ver: Tracked::version(&s.inboxes),
            unsent_ver: Tracked::version(&s.unsent),
            starts_ver: Tracked::version(&s.queue.starts),
            checkout_ver: s.checkout.version(),
            parked_stamp: s.checkout.parked_hibernate_stamp(),
            transcripts_len: Tracked::untracked(&s.transcripts).len(),
            sessions_len: Tracked::untracked(&s.sessions).len(),
            has_pool: Tracked::untracked(&s.pages).has_pool(),
            opening_present: Tracked::untracked(&s.opening).is_some(),
            other_unreported: windows::any_other_window_unreported(
                &Tracked::untracked(&s.window).id,
            ),
            live,
            online: live && !crate::reconnect::down(s),
        }
    }

    fn full_scan(prev: Option<Self>, next: Self) -> bool {
        prev.is_none_or(|p| {
            p.route_ver != next.route_ver
                || p.tabs_ver != next.tabs_ver
                || p.checkout_ver != next.checkout_ver
                || p.pins_ver != next.pins_ver
                || p.parked_stamp != next.parked_stamp
                || p.other_unreported != next.other_unreported
        })
    }
}

fn active_pins(s: &App) -> Option<&Tracked<crate::tabs::pins::PinsState>> {
    s.kernel.slots.try_tracked(&crate::tabs::pins::PINS)
}

#[derive(Default)]
struct TabHibernateInner {
    phase: SweepPhase,
    /// Sweep deadline currently armed under [`TAB_HIBERNATE_WAKE_KEY`].
    armed_wake: Option<f64>,
    observed: Option<Fingerprint>,
    navigation: Option<(u64, u64)>,
    /// Latest visit per routed session since maintenance last resolved child-to-root ownership.
    visits: FxHashMap<SessionKey, u64>,
    sequence: u64,
    /// Root tab owning the active route so viewing a subagent never consumes an MRU slot.
    active_tab: Option<SessionKey>,
    /// Open non-draft session tabs in most-recently-visited order (index 0 = newest).
    recent_tabs: Vec<SessionKey>,
    /// Warmth strictly for currently resident tracked sessions.
    warmth: FxHashMap<SessionKey, TabWarmth>,
}

/// Per-window untracked hibernation state stored in [`HIBERNATE`] (interior-mutable so sweeps
/// never bump `Tracked` mutation epochs).
#[derive(Default)]
pub(crate) struct TabHibernate(std::cell::RefCell<TabHibernateInner>);

pub(crate) static HIBERNATE: opencode_kernel::Slot<TabHibernate> = opencode_kernel::Slot::new();

/// Unique even ASCII `WakeKey` (`b"tab_hibp"`, LSB `0`) for tab and subagent hibernation sweeps.
const TAB_HIBERNATE_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7461_625f_6869_6270);

fn apply_wake(armed: &mut Option<f64>, due: Option<f64>, tx: &mut rune::Tx) {
    if let Some(at) = due.filter(|d| d.is_finite()) {
        let clock = tx.clock();
        if armed.is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) {
            return;
        }
        *armed = Some(at);
        tx.wake_at_key(TAB_HIBERNATE_WAKE_KEY, at);
        return;
    }
    if armed.take().is_some() {
        tx.cancel_wake(TAB_HIBERNATE_WAKE_KEY);
    }
}

/// Scheduled hook (`stage::PERSIST_FLUSH`): zero allocations, zero `DerefMut` bumps, and zero
/// wakeups on steady-state frames. Always returns `false` (offscreen eviction alters no pixels).
pub(crate) fn poll(s: &mut App, now: f64, tx: &mut rune::Tx) -> bool {
    if !now.is_finite() || Tracked::untracked(&s.fixture_run.stage).is_some() {
        return false;
    }
    let nav = (Tracked::version(&s.route), Tracked::version(&s.tabs));
    let (navigated, phase, prev_fp, has_armed_wake) = match s.kernel.slots.try_untracked(&HIBERNATE) {
        Some(slot) => {
            let h = slot.0.borrow();
            (h.navigation != Some(nav), h.phase, h.observed, h.armed_wake.is_some())
        }
        None => (true, SweepPhase::Idle, None, false),
    };
    let mut next_phase = phase;
    let effect = if navigated {
        step_phase(&mut next_phase, PhaseEvent::Navigated { now })
    } else {
        step_phase(&mut next_phase, PhaseEvent::Tick { now })
    };

    if navigated || matches!(effect, PhaseEffect::WakeAt(_)) {
        let mut state = s.kernel.slots.get_or_default_untracked(&HIBERNATE).0.borrow_mut();
        state.phase = next_phase;
        if navigated {
            state.navigation = Some(nav);
            state.record_visit(Tracked::untracked(&s.route));
        }
        if let PhaseEffect::WakeAt(at) = effect {
            apply_wake(&mut state.armed_wake, Some(at), tx);
            return false;
        }
    }
    if matches!(effect, PhaseEffect::None)
        && (navigated || matches!(phase, SweepPhase::ScanDue { .. }))
    {
        return false;
    }
    if matches!(next_phase, SweepPhase::Idle)
        && has_armed_wake
        && let Some(slot) = s.kernel.slots.try_untracked(&HIBERNATE)
    {
        apply_wake(&mut slot.0.borrow_mut().armed_wake, None, tx);
    }

    let due = matches!(effect, PhaseEffect::RunSweep);
    // Defer steady non-due maintenance observations off active scroll/animation frames on native
    // desktop so parked-server and peer-window probes never run mid-scroll.
    #[cfg(not(target_arch = "wasm32"))]
    if !due && prev_fp.is_some() && crate::tick::is_scroll_or_anim_active() {
        return false;
    }
    // Only maintenance reads parked server and peer state. A click just records its route.
    let fp = Fingerprint::capture(s);
    if !due && prev_fp == Some(fp) {
        return false;
    }
    let mut state = std::mem::take(&mut *s.kernel.slots.get_or_default_untracked(&HIBERNATE).0.borrow_mut());
    if !state.visits.is_empty()
        || prev_fp.is_none_or(|p| {
            p.tabs_ver != fp.tabs_ver
                || p.sessions_len != fp.sessions_len
                || p.route_ver != fp.route_ver
        })
    {
        state.record_visit(Tracked::untracked(&s.route));
        state.resolve_visits(s);
    }
    let active_tab = state.active_tab.as_ref();
    let final_effect = if due {
        let next_due = run_all_servers(
            s,
            active_tab,
            &state.recent_tabs,
            &mut state.warmth,
            now,
            SweepPolicy::Timed { apply_evict: true },
        );
        step_phase(&mut state.phase, PhaseEvent::Swept { next_due })
    } else {
        let next_due = if Fingerprint::full_scan(prev_fp, fp) {
            run_all_servers(
                s,
                active_tab,
                &state.recent_tabs,
                &mut state.warmth,
                now,
                SweepPolicy::Timed { apply_evict: false },
            )
        } else {
            scan_active_only(s, active_tab, &state.recent_tabs, &mut state.warmth, now)
        };
        step_phase(&mut state.phase, PhaseEvent::Observed { now, next_due })
    };
    match final_effect {
        PhaseEffect::WakeAt(due) => apply_wake(&mut state.armed_wake, Some(due), tx),
        PhaseEffect::None if matches!(state.phase, SweepPhase::Idle) => {
            apply_wake(&mut state.armed_wake, None, tx);
        }
        PhaseEffect::None | PhaseEffect::RunSweep => {}
    }
    state.observed = Some(Fingerprint::capture(s));
    *s.kernel.slots.get_or_default_untracked(&HIBERNATE).0.borrow_mut() = state;
    false
}

/// Immediately hibernates all non-routed, non-busy background tabs (`0` warm MRU slots) and
/// completed non-routed subagents when a `wasm32` browser tab hides/locks, before iOS Safari
/// freezes JS timers and Jetsam inspects resident memory.
///
/// Preserves `App::tabs`, `App::sessions` metadata (backfilling missing subagent models), scroll
/// positions, drafts, the active routed session, and any running/busy session.
#[cfg(target_arch = "wasm32")]
pub fn hibernate_hidden(s: &mut App) {
    let now = *s.clock;
    if !now.is_finite() || Tracked::untracked(&s.fixture_run.stage).is_some() {
        return;
    }
    let mut state = std::mem::take(&mut *s.kernel.slots.get_or_default_untracked(&HIBERNATE).0.borrow_mut());
    state.record_visit(Tracked::untracked(&s.route));
    state.resolve_visits(s);
    let active_tab = state.active_tab.as_ref();
    let next_due = run_all_servers(
        s,
        active_tab,
        &state.recent_tabs,
        &mut state.warmth,
        now,
        SweepPolicy::ImmediateHidden,
    );
    // Do not arm a background timer while hidden; if a busy aux-recheck session remains
    // (`next_due.is_some()`), clear `observed` so the first visible `poll` re-observes and arms
    // `tx.wake_at_key(TAB_HIBERNATE_WAKE_KEY, due)`.
    state.phase = SweepPhase::Idle;
    state.observed = next_due.is_none().then(|| Fingerprint::capture(s));
    state.navigation = Some((Tracked::version(&s.route), Tracked::version(&s.tabs)));
    *s.kernel.slots.get_or_default_untracked(&HIBERNATE).0.borrow_mut() = state;
}

impl TabHibernateInner {
    fn record_visit(&mut self, route: &Route) {
        if let Route::Session { server, id } = route {
            self.sequence += 1;
            self.visits
                .insert((server.clone(), id.clone()), self.sequence);
        }
    }

    fn newest_visits(&self) -> Vec<&SessionKey> {
        let mut visits: Vec<_> = self.visits.iter().collect();
        visits.sort_unstable_by_key(|(_, rank)| std::cmp::Reverse(**rank));
        visits.into_iter().map(|(key, _)| key).collect()
    }

    fn resolve_visits(&mut self, s: &mut App) {
        let open: FxHashSet<_> = Tracked::untracked(&s.tabs)
            .iter()
            .filter(|t| !t.is_draft())
            .map(|t| (t.server.clone(), t.id.clone()))
            .collect();
        let mut ranked: Vec<_> = self.visits.drain().collect();
        ranked.sort_unstable_by_key(|(_, rank)| std::cmp::Reverse(*rank));
        let mut seen = FxHashSet::default();
        let mut recent = Vec::new();
        self.active_tab = None;
        for ((server, id), _) in ranked {
            let root = crate::servers::runtime::with_server_no_snap(s, &server, |s| {
                s.root_of(&id).to_owned()
            });
            let routed = matches!(Tracked::untracked(&s.route), Route::Session { server: srv, id: sid } if srv == &server && sid == &id);
            let session = (server.clone(), id);
            if let Some(w) = self.warmth.get_mut(&session) {
                *w = TabWarmth::Active;
            }
            let key = root.map_or(session, |root| (server, root));
            if !open.contains(&key) {
                continue;
            }
            if let Some(w) = self.warmth.get_mut(&key) {
                *w = TabWarmth::Active;
            }
            if routed {
                self.active_tab = Some(key.clone());
            }
            if seen.insert(key.clone()) {
                recent.push(key);
            }
        }
        recent.extend(
            self.recent_tabs
                .drain(..)
                .filter(|k| open.contains(k) && !seen.contains(k)),
        );
        self.recent_tabs = recent;
        self.visits.shrink_to(8);
    }
}

/// Open non-draft session tab IDs on `server` ordered by reconnect priority:
/// active routed tab, sessions visible in split / peer windows, recently visited (MRU), then the rest.
pub(crate) fn ordered_tabs(s: &App, server: &ServerKey) -> Vec<String> {
    let tabs = Tracked::untracked(&s.tabs);
    let mut remaining: Option<HashSet<&str>> = (tabs.len() > 16).then(|| {
        tabs.iter()
            .filter(|t| !t.is_draft() && t.server == *server)
            .map(|t| t.id.as_str())
            .collect()
    });
    let mut out = Vec::with_capacity(tabs.len());
    let active_srv = crate::servers::runtime::active(s);
    let mut push = |id: &str| {
        let root = if server == active_srv {
            s.root_of(id)
        } else {
            id
        };
        let should_push = match &mut remaining {
            Some(set) => set.remove(root),
            None => {
                tabs.iter().any(|t| !t.is_draft() && t.server == *server && t.id == root)
                    && !out.iter().any(|x| x == root)
            }
        };
        if should_push {
            out.push(root.to_owned());
        }
    };
    if let Route::Session { server: srv, id } = Tracked::untracked(&s.route)
        && srv == server
    {
        push(id);
    }
    if let Some(o) = Tracked::untracked(&s.opening) {
        push(&o.id);
    }
    for id in windows::other_windows_shown(&Tracked::untracked(&s.window).id, server) {
        push(&id);
    }
    if let Some(slot) = s.kernel.slots.try_untracked(&HIBERNATE) {
        let h = slot.0.borrow();
        for (srv, id) in h.newest_visits().into_iter().chain(&h.recent_tabs) {
            if srv == server {
                push(id);
            }
        }
    }
    for t in tabs.iter().filter(|t| !t.is_draft() && t.server == *server) {
        let should_push = match &mut remaining {
            Some(set) => set.remove(t.id.as_str()),
            None => !out.iter().any(|x| x == &t.id),
        };
        if should_push {
            out.push(t.id.clone());
        }
    }
    out
}
