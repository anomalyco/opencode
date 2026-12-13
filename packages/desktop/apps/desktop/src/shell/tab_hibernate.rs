//! Idle completed-subagent and (`wasm32`-only) background-tab hibernation.
//!
//! Evicts **only** reloadable heavy payloads (`pages`, `transcripts`, `context_windows`, cached
//! `review` diff blobs, `turn_diffs`):
//! - **Native desktop (`not(target_arch = "wasm32")`):** evicts ONLY completed, non-routed,
//!   non-open-tab child subagents (including nested completed grandchildren) after
//!   [`SUBAGENT_IDLE_SECS`] (30 s). Every open non-draft session tab in `App::tabs` across ALL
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

mod sweep;

use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{App, Route, Source, windows};
use sweep::{run_all_servers, scan_active_only};

const SUBAGENT_IDLE_SECS: f64 = 30.0;
#[cfg(target_arch = "wasm32")]
const TAB_IDLE_SECS: f64 = 30.0;
/// Bounded re-check cadence only for rare transient auxiliary holds outside `Fingerprint`
/// (`submit::Held`, `echoes`, `QUEUE_OPS`, `REWIND`, `FORK`, `SHELLS`, unsettled transcript).
const BUSY_RECHECK_SECS: f64 = 60.0;
/// Short grace when an observation finds an already-overdue session (e.g. a newly completed
/// subagent or, on `wasm32`, a tab pushed out of the MRU buffer) so tab-switch click frames
/// never double-scan or evict synchronously.
const CLICK_EVICT_DEFER_SECS: f64 = 1.0;
#[cfg(target_arch = "wasm32")]
const WARM_BACKGROUND_TABS: usize = 1;
const CLOCK_EPS: f64 = 1e-6;
const NAV_DELAY: f64 = 0.25;
const NAV_MAX_WAIT: f64 = 1.0;

type SessionKey = (ServerKey, String);

/// Eviction policy for a hibernation sweep (mutually exclusive modes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SweepPolicy {
    /// Normal foreground sweep: on native desktop, evicts only completed non-open-tab subagents
    /// after [`SUBAGENT_IDLE_SECS`]; on `wasm32`, also preserves `WARM_BACKGROUND_TABS` MRU
    /// background tabs and respects `TAB_IDLE_SECS` cooling grace.
    Timed { apply_evict: bool },
    /// Immediate `wasm32` hidden-tab reclaim: `0` warm background tabs and `0 s` idle grace,
    /// dropping evicted transcripts synchronously before iOS Safari suspends timers.
    #[cfg(target_arch = "wasm32")]
    ImmediateHidden,
}

impl SweepPolicy {
    pub(super) fn apply_evict(self) -> bool {
        #[cfg(target_arch = "wasm32")]
        match self {
            Self::Timed { apply_evict } => apply_evict,
            Self::ImmediateHidden => true,
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Self::Timed { apply_evict } = self;
            apply_evict
        }
    }

    /// Whether this sweep may hibernate open background session tabs.
    /// Always `false` on native desktop (open-tab residency invariant); `true` on `wasm32`.
    pub(super) fn evicts_open_tabs(self) -> bool {
        let _ = self;
        cfg!(target_arch = "wasm32")
    }

    pub(super) fn warm_budget(self) -> usize {
        #[cfg(target_arch = "wasm32")]
        {
            if self == Self::ImmediateHidden {
                0
            } else {
                WARM_BACKGROUND_TABS
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = self;
            0
        }
    }

    pub(super) fn immediate_idle(self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            self == Self::ImmediateHidden
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = self;
            false
        }
    }
}

/// Idle session category determining its hibernation grace window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoolKind {
    Subagent,
    #[cfg(target_arch = "wasm32")]
    BackgroundTab,
}

impl CoolKind {
    fn grace_secs(self) -> f64 {
        match self {
            Self::Subagent => SUBAGENT_IDLE_SECS,
            #[cfg(target_arch = "wasm32")]
            Self::BackgroundTab => TAB_IDLE_SECS,
        }
    }
}

/// Explicit warmth state machine for one resident session tracked by this window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TabWarmth {
    Active,
    Busy { recheck: bool },
    #[cfg(target_arch = "wasm32")]
    WarmMru { left_at: f64 },
    Cooling { idle_since: f64, kind: CoolKind },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WarmthInput {
    Active,
    Busy { recheck: bool },
    #[cfg(target_arch = "wasm32")]
    WarmMru,
    Idle(CoolKind),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WarmthOutcome {
    Keep { state: TabWarmth, due: Option<f64> },
    Evict { idle_since: f64, kind: CoolKind },
}

fn step_warmth(
    prev: Option<TabWarmth>,
    input: WarmthInput,
    now: f64,
    immediate_idle: bool,
) -> WarmthOutcome {
    let since = match prev {
        Some(TabWarmth::Cooling { idle_since, .. }) => idle_since,
        #[cfg(target_arch = "wasm32")]
        Some(TabWarmth::WarmMru { left_at }) => left_at,
        Some(TabWarmth::Active | TabWarmth::Busy { .. }) | None => now,
    };
    match input {
        WarmthInput::Active => WarmthOutcome::Keep {
            state: TabWarmth::Active,
            due: None,
        },
        WarmthInput::Busy { recheck } => WarmthOutcome::Keep {
            state: TabWarmth::Busy { recheck },
            due: recheck.then_some(now + BUSY_RECHECK_SECS),
        },
        #[cfg(target_arch = "wasm32")]
        WarmthInput::WarmMru => WarmthOutcome::Keep {
            state: TabWarmth::WarmMru { left_at: since },
            due: None,
        },
        WarmthInput::Idle(kind) => {
            if immediate_idle {
                return WarmthOutcome::Evict {
                    idle_since: since,
                    kind,
                };
            }
            let due = since + kind.grace_secs();
            if now + CLOCK_EPS >= due {
                WarmthOutcome::Evict {
                    idle_since: since,
                    kind,
                }
            } else {
                WarmthOutcome::Keep {
                    state: TabWarmth::Cooling {
                        idle_since: since,
                        kind,
                    },
                    due: Some(due),
                }
            }
        }
    }
}

/// Explicit wake-timer state machine for tab and subagent hibernation sweeps.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum SweepPhase {
    #[default]
    Idle,
    Armed {
        due: f64,
    },
    ScanDue {
        due: f64,
        deadline: f64,
        /// One outstanding wake can serve an extended trailing deadline.
        armed: f64,
    },
}

enum PhaseEvent {
    Navigated { now: f64 },
    Observed { now: f64, next_due: Option<f64> },
    Tick { now: f64 },
    Swept { next_due: Option<f64> },
}

enum PhaseEffect {
    None,
    WakeAt(f64),
    RunSweep,
}

fn step_phase(phase: &mut SweepPhase, event: PhaseEvent) -> PhaseEffect {
    match (*phase, event) {
        (SweepPhase::ScanDue { deadline, .. }, PhaseEvent::Navigated { now })
            if now + CLOCK_EPS >= deadline =>
        {
            PhaseEffect::RunSweep
        }
        (previous, PhaseEvent::Navigated { now }) => {
            let (deadline, armed) = match previous {
                SweepPhase::ScanDue {
                    deadline, armed, ..
                } => (deadline, armed),
                _ => (now + NAV_MAX_WAIT, now),
            };
            let due = (now + NAV_DELAY).min(deadline);
            if armed > now + CLOCK_EPS && armed <= due {
                *phase = SweepPhase::ScanDue {
                    due,
                    deadline,
                    armed,
                };
                PhaseEffect::None
            } else {
                *phase = SweepPhase::ScanDue {
                    due,
                    deadline,
                    armed: due,
                };
                PhaseEffect::WakeAt(due)
            }
        }
        // While navigation is settling, the pending full scan owns the deadline. It
        // samples all servers, so a narrower observation cannot disarm or replace it.
        (
            SweepPhase::ScanDue {
                due,
                deadline,
                armed,
            },
            PhaseEvent::Tick { now } | PhaseEvent::Observed { now, .. },
        ) => {
            if now + CLOCK_EPS >= due {
                PhaseEffect::RunSweep
            } else if now + CLOCK_EPS >= armed {
                *phase = SweepPhase::ScanDue {
                    due,
                    deadline,
                    armed: due,
                };
                PhaseEffect::WakeAt(due)
            } else {
                PhaseEffect::None
            }
        }
        (_, PhaseEvent::Observed { next_due: None, .. })
        | (_, PhaseEvent::Swept { next_due: None }) => {
            *phase = SweepPhase::Idle;
            PhaseEffect::None
        }
        (
            SweepPhase::Idle,
            PhaseEvent::Observed {
                next_due: Some(d), ..
            },
        )
        | (_, PhaseEvent::Swept { next_due: Some(d) }) => {
            *phase = SweepPhase::Armed { due: d };
            PhaseEffect::WakeAt(d)
        }
        // Re-arm whenever a tighter deadline arrives OR the previously armed deadline was already spent.
        (
            SweepPhase::Armed { due },
            PhaseEvent::Observed {
                now,
                next_due: Some(d),
            },
        ) if d + CLOCK_EPS < due || due <= now + CLOCK_EPS => {
            *phase = SweepPhase::Armed { due: d };
            PhaseEffect::WakeAt(d)
        }
        (SweepPhase::Armed { due }, PhaseEvent::Tick { now }) if now + CLOCK_EPS >= due => {
            PhaseEffect::RunSweep
        }
        _ => PhaseEffect::None,
    }
}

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
    let settings = Tracked::untracked(&s.settings);
    if settings.navigation_prototype() || settings.new_navigation_enabled() {
        s.kernel.slots.try_tracked(&crate::tabs::pins::PINS)
    } else {
        None
    }
}

#[derive(Default)]
struct TabHibernateInner {
    phase: SweepPhase,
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

/// Scheduled hook (`stage::PERSIST_FLUSH`): zero allocations, zero `DerefMut` bumps, and zero
/// wakeups on steady-state frames. Always returns `false` (offscreen eviction alters no pixels).
pub(crate) fn poll(s: &mut App, now: f64, tx: &mut rune::Tx) -> bool {
    if !now.is_finite() || Tracked::untracked(&s.fixture_run.stage).is_some() {
        return false;
    }
    let nav = (Tracked::version(&s.route), Tracked::version(&s.tabs));
    let (navigated, phase, prev_fp) = match s.kernel.slots.try_untracked(&HIBERNATE) {
        Some(slot) => {
            let h = slot.0.borrow();
            (h.navigation != Some(nav), h.phase, h.observed)
        }
        None => (true, SweepPhase::Idle, None),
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
    }
    match effect {
        PhaseEffect::WakeAt(at) => {
            tx.wake_at(at);
            return false;
        }
        PhaseEffect::None if navigated || matches!(phase, SweepPhase::ScanDue { .. }) => {
            return false;
        }
        PhaseEffect::None | PhaseEffect::RunSweep => {}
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
    state.observed = Some(Fingerprint::capture(s));
    *s.kernel.slots.get_or_default_untracked(&HIBERNATE).0.borrow_mut() = state;
    if let PhaseEffect::WakeAt(due) = final_effect {
        tx.wake_at(due);
    }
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
    // `tx.wake_at(due)`.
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
    let is_open = |id: &str| {
        tabs.iter()
            .any(|t| !t.is_draft() && t.server == *server && t.id == id)
    };
    let mut out = Vec::with_capacity(tabs.len());
    let active_srv = crate::servers::runtime::active(s);
    let mut push = |id: &str| {
        let root = if server == active_srv {
            s.root_of(id).to_owned()
        } else {
            id.to_owned()
        };
        if is_open(&root) && !out.iter().any(|x| x == &root) {
            out.push(root);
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
        if !out.iter().any(|x| x == &t.id) {
            out.push(t.id.clone());
        }
    }
    out
}
