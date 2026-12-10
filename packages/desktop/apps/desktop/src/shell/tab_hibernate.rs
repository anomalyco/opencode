//! Idle background tab and completed subagent hibernation.
//!
//! Evicts **only** reloadable heavy payloads (`pages`, `transcripts`, `context_windows`, cached
//! `review` diff blobs, `turn_diffs`) for:
//! - completed, non-routed, non-open-tab subagents (including nested completed grandchildren)
//!   after [`SUBAGENT_IDLE_SECS`] (30 s), and
//! - untouched background tabs outside the [`WARM_BACKGROUND_TABS`] (2) MRU buffer after
//!   [`TAB_IDLE_SECS`] (90 s).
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

use std::collections::HashSet;
use std::collections::hash_map::Entry;

use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{App, Route, Source, windows};

const SUBAGENT_IDLE_SECS: f64 = 30.0;
const TAB_IDLE_SECS: f64 = 90.0;
/// Bounded re-check cadence only for rare transient auxiliary holds outside `Fingerprint`
/// (`submit::Held`, `echoes`, `QUEUE_OPS`, `REWIND`, `FORK`, `SHELLS`, unsettled transcript).
const BUSY_RECHECK_SECS: f64 = 60.0;
/// Short grace when an observation finds an already-overdue session (e.g. pushed out of the
/// 2-tab MRU buffer) so tab-switch click frames never double-scan or evict synchronously.
const CLICK_EVICT_DEFER_SECS: f64 = 1.0;
const WARM_BACKGROUND_TABS: usize = 2;
const CLOCK_EPS: f64 = 1e-6;

type SessionKey = (ServerKey, String);

/// Idle session category determining its hibernation grace window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoolKind { Subagent, BackgroundTab }

impl CoolKind {
    fn grace_secs(self) -> f64 {
        match self { Self::Subagent => SUBAGENT_IDLE_SECS, Self::BackgroundTab => TAB_IDLE_SECS }
    }
}

/// Explicit warmth state machine for one resident session tracked by this window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TabWarmth {
    Active,
    Busy { recheck: bool },
    WarmMru { left_at: f64 },
    Cooling { idle_since: f64, kind: CoolKind },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WarmthInput { Active, Busy { recheck: bool }, WarmMru, Idle(CoolKind) }

#[derive(Clone, Copy, Debug, PartialEq)]
enum WarmthOutcome { Keep { state: TabWarmth, due: Option<f64> }, Evict { idle_since: f64, kind: CoolKind } }

fn step_warmth(prev: Option<TabWarmth>, input: WarmthInput, now: f64) -> WarmthOutcome {
    let since = match prev {
        Some(TabWarmth::Cooling { idle_since, .. }) => idle_since,
        Some(TabWarmth::WarmMru { left_at }) => left_at,
        Some(TabWarmth::Active | TabWarmth::Busy { .. }) | None => now,
    };
    match input {
        WarmthInput::Active => WarmthOutcome::Keep { state: TabWarmth::Active, due: None },
        WarmthInput::Busy { recheck } => WarmthOutcome::Keep {
            state: TabWarmth::Busy { recheck },
            due: recheck.then_some(now + BUSY_RECHECK_SECS),
        },
        WarmthInput::WarmMru => WarmthOutcome::Keep { state: TabWarmth::WarmMru { left_at: since }, due: None },
        WarmthInput::Idle(kind) => {
            let due = since + kind.grace_secs();
            if now + CLOCK_EPS >= due {
                WarmthOutcome::Evict { idle_since: since, kind }
            } else {
                WarmthOutcome::Keep { state: TabWarmth::Cooling { idle_since: since, kind }, due: Some(due) }
            }
        }
    }
}

/// Explicit wake-timer state machine for tab and subagent hibernation sweeps.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum SweepPhase { #[default] Idle, Armed { due: f64 } }

enum PhaseEvent { Observed { now: f64, next_due: Option<f64> }, Tick { now: f64 }, Swept { next_due: Option<f64> } }

enum PhaseEffect { None, WakeAt(f64), RunSweep }

fn step_phase(phase: &mut SweepPhase, event: PhaseEvent) -> PhaseEffect {
    match (*phase, event) {
        (_, PhaseEvent::Observed { next_due: None, .. })
        | (_, PhaseEvent::Swept { next_due: None }) => {
            *phase = SweepPhase::Idle;
            PhaseEffect::None
        }
        (SweepPhase::Idle, PhaseEvent::Observed { next_due: Some(d), .. })
        | (_, PhaseEvent::Swept { next_due: Some(d) }) => {
            *phase = SweepPhase::Armed { due: d };
            PhaseEffect::WakeAt(d)
        }
        // Re-arm whenever a tighter deadline arrives OR the previously armed deadline was already spent.
        (SweepPhase::Armed { due }, PhaseEvent::Observed { now, next_due: Some(d) })
            if d + CLOCK_EPS < due || due <= now + CLOCK_EPS =>
        {
            *phase = SweepPhase::Armed { due: d };
            PhaseEffect::WakeAt(d)
        }
        (SweepPhase::Armed { due }, PhaseEvent::Tick { now }) if now + CLOCK_EPS >= due => PhaseEffect::RunSweep,
        _ => PhaseEffect::None,
    }
}

/// Untracked snapshot skipping steady-state frames without allocating or bumping `Tracked` cells.
/// Omits `transcripts` version so streaming token deltas never trigger scans (only map size does).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fingerprint {
    route_ver: u64, tabs_ver: u64, running_ver: u64, stops_ver: u64,
    pending_ver: u64, requests_ver: u64, inboxes_ver: u64, unsent_ver: u64,
    starts_ver: u64, checkout_ver: u64, parked_stamp: u64,
    transcripts_len: usize, sessions_len: usize, has_pool: bool,
    opening_present: bool, other_unreported: bool, live: bool, online: bool,
}

impl Fingerprint {
    fn capture(s: &App) -> Self {
        let live = matches!(*Tracked::untracked(&s.source), Source::Live { .. });
        Self {
            route_ver: Tracked::version(&s.route),
            tabs_ver: Tracked::version(&s.tabs),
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
            other_unreported: windows::any_other_window_unreported(&Tracked::untracked(&s.window).id),
            live,
            online: live && !crate::reconnect::down(s),
        }
    }

    fn full_scan(prev: Option<Self>, next: Self) -> bool {
        prev.is_none_or(|p| {
            p.route_ver != next.route_ver
                || p.tabs_ver != next.tabs_ver
                || p.checkout_ver != next.checkout_ver
                || p.parked_stamp != next.parked_stamp
                || p.other_unreported != next.other_unreported
        })
    }
}

/// Per-window hibernation state stored in [`HIBERNATE`].
#[derive(Default)]
pub(crate) struct TabHibernate {
    phase: SweepPhase,
    observed: Option<Fingerprint>,
    /// Root tab owning the active route so viewing a subagent never consumes an MRU slot.
    active_tab: Option<SessionKey>,
    /// Open non-draft session tabs in most-recently-visited order (index 0 = newest).
    recent_tabs: Vec<SessionKey>,
    /// Warmth strictly for currently resident tracked sessions.
    warmth: FxHashMap<SessionKey, TabWarmth>,
}

pub(crate) static HIBERNATE: opencode_kernel::Slot<TabHibernate> = opencode_kernel::Slot::new();

/// Scheduled hook (`stage::PERSIST_FLUSH`): zero allocations, zero `DerefMut` bumps, and zero
/// wakeups on steady-state frames. Always returns `false` (offscreen eviction alters no pixels).
pub(crate) fn poll(s: &mut App, now: f64, tx: &mut rune::Tx) -> bool {
    if !now.is_finite() || Tracked::untracked(&s.fixture_run.stage).is_some() {
        return false;
    }
    let fp = Fingerprint::capture(s);
    let (prev_fp, prev_phase) = s.kernel.slots.try_untracked(&HIBERNATE)
        .map_or((None, SweepPhase::Idle), |h| (h.observed, h.phase));
    let changed = prev_fp != Some(fp);
    let mut probe = prev_phase;
    let tick_due = matches!(step_phase(&mut probe, PhaseEvent::Tick { now }), PhaseEffect::RunSweep);
    if !changed && !tick_due {
        return false;
    }

    let mut state = std::mem::take(s.kernel.slots.get_or_default(&HIBERNATE));
    let route_or_tabs = prev_fp.is_none_or(|p| p.route_ver != fp.route_ver || p.tabs_ver != fp.tabs_ver);
    let sessions_changed = prev_fp.is_none_or(|p| p.sessions_len != fp.sessions_len);
    let on_session = matches!(Tracked::untracked(&s.route), Route::Session { .. });
    if route_or_tabs || (on_session && (state.active_tab.is_none() || sessions_changed)) {
        state.active_tab = update_recent_tabs(s, &mut state.recent_tabs);
    }
    let active_tab = state.active_tab.as_ref();
    // Run an already-due sweep even when non-navigation fingerprint fields change so frequent
    // background activity (`running`, `inboxes`, `parked_stamp`) cannot starve overdue eviction.
    // Defer synchronous eviction when `route_or_tabs` changes (tab/route click frames, and
    // background tab title/dir refreshes that bump `tabs_ver`).
    let effect = if !changed || (tick_due && !route_or_tabs) {
        step_phase(&mut state.phase, PhaseEvent::Tick { now })
    } else {
        let next_due = if Fingerprint::full_scan(prev_fp, fp) {
            run_all_servers(s, active_tab, &state.recent_tabs, &mut state.warmth, now, false)
        } else {
            scan_active_only(s, active_tab, &state.recent_tabs, &mut state.warmth, now)
        };
        step_phase(&mut state.phase, PhaseEvent::Observed { now, next_due })
    };
    let final_effect = match effect {
        PhaseEffect::RunSweep => {
            let next_due = run_all_servers(s, active_tab, &state.recent_tabs, &mut state.warmth, now, true);
            step_phase(&mut state.phase, PhaseEvent::Swept { next_due })
        }
        other => other,
    };
    state.observed = Some(Fingerprint::capture(s));
    *s.kernel.slots.get_or_default(&HIBERNATE) = state;
    if let PhaseEffect::WakeAt(due) = final_effect {
        tx.wake_at(due);
    }
    false
}

fn update_recent_tabs(s: &mut App, recent: &mut Vec<SessionKey>) -> Option<SessionKey> {
    let open: FxHashSet<SessionKey> = Tracked::untracked(&s.tabs)
        .iter()
        .filter(|t| !t.is_draft())
        .map(|t| (t.server.clone(), t.id.clone()))
        .collect();
    recent.retain(|k| open.contains(k));
    let Route::Session { server, id } = Tracked::untracked(&s.route) else { return None };
    let (server, id) = (server.clone(), id.clone());
    let root = crate::servers::runtime::with_server_no_snap(s, &server, |s| s.root_of(&id).to_owned()).unwrap_or(id);
    let key = (server, root);
    if !open.contains(&key) { return None; }
    match recent.iter().position(|k| *k == key) {
        // Already listed: move it first in place (one shift of its prefix, no `key` clone).
        Some(pos) => recent[..=pos].rotate_right(1),
        None => recent.insert(0, key.clone()),
    }
    Some(key)
}

/// Open non-draft session tab IDs on `server` ordered by reconnect priority:
/// active routed tab, sessions visible in split / peer windows, recently visited (MRU), then the rest.
pub(crate) fn ordered_tabs(s: &App, server: &ServerKey) -> Vec<String> {
    let tabs = Tracked::untracked(&s.tabs);
    let is_open = |id: &str| tabs.iter().any(|t| !t.is_draft() && t.server == *server && t.id == id);
    let mut out = Vec::with_capacity(tabs.len());
    let active_srv = crate::servers::runtime::active(s);
    let mut push = |id: &str| {
        let root = if server == active_srv { s.root_of(id).to_owned() } else { id.to_owned() };
        if is_open(&root) && !out.iter().any(|x| x == &root) {
            out.push(root);
        }
    };
    if let Route::Session { server: srv, id } = Tracked::untracked(&s.route) && srv == server {
        push(id);
    }
    if let Some(o) = Tracked::untracked(&s.opening) {
        push(&o.id);
    }
    for id in windows::other_windows_shown(&Tracked::untracked(&s.window).id, server) {
        push(&id);
    }
    if let Some(h) = s.kernel.slots.try_untracked(&HIBERNATE) {
        for (srv, id) in &h.recent_tabs {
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

fn warm_mru_tabs(s: &App, active_tab: Option<&SessionKey>, recent: &[SessionKey]) -> FxHashSet<SessionKey> {
    let tabs = Tracked::untracked(&s.tabs);
    recent.iter()
        .filter(|k| active_tab != Some(*k) && tabs.iter().any(|t| !t.is_draft() && t.server == k.0 && t.id == k.1))
        .take(WARM_BACKGROUND_TABS)
        .cloned()
        .collect()
}

fn active_opening_from(s: &App) -> Option<SessionKey> {
    match &Tracked::untracked(&s.opening).as_ref()?.from {
        Route::Session { server, id } => Some((server.clone(), id.clone())),
        Route::Draft(_) | Route::Home | Route::Automations => None,
    }
}

fn scan_active_only(s: &mut App, active_tab: Option<&SessionKey>, recent: &[SessionKey], warmth: &mut FxHashMap<SessionKey, TabWarmth>, now: f64) -> Option<f64> {
    let warm_mru = warm_mru_tabs(s, active_tab, recent);
    let active_key = crate::servers::runtime::active(s).clone();
    let other_unreported = windows::any_other_window_unreported(&Tracked::untracked(&s.window).id);
    let opening_from = active_opening_from(s);
    let r = eval_current_server(s, &active_key, opening_from.as_ref(), other_unreported, &warm_mru, warmth, now, false);
    let mut earliest = if r.evict.is_empty() { r.earliest_due } else { min_due(r.earliest_due, Some(now + CLICK_EVICT_DEFER_SECS)) };
    for (_, w) in warmth.iter().filter(|((srv, _), _)| *srv != active_key) {
        let d = match *w {
            TabWarmth::Cooling { idle_since, kind } => {
                let due = idle_since + kind.grace_secs();
                Some(if now + CLOCK_EPS >= due { now + CLICK_EVICT_DEFER_SECS } else { due })
            }
            TabWarmth::Busy { recheck: true } => Some(now + BUSY_RECHECK_SECS),
            TabWarmth::Active | TabWarmth::Busy { recheck: false } | TabWarmth::WarmMru { .. } => None,
        };
        earliest = min_due(earliest, d);
    }
    earliest
}

fn run_all_servers(s: &mut App, active_tab: Option<&SessionKey>, recent: &[SessionKey], warmth: &mut FxHashMap<SessionKey, TabWarmth>, now: f64, apply_evict: bool) -> Option<f64> {
    let keys = s.checkout.keys();
    let key_set: FxHashSet<&ServerKey> = keys.iter().collect();
    warmth.retain(|(srv, _), _| key_set.contains(srv));
    let warm_mru = warm_mru_tabs(s, active_tab, recent);
    let other_unreported = windows::any_other_window_unreported(&Tracked::untracked(&s.window).id);
    // Capture before swapping halves: a cross-server tab open holds `opening.from` on the active half.
    let opening_from = active_opening_from(s);
    let (mut earliest, mut evicted, mut keep_review, mut warm, mut dirs) =
        (None, FxHashSet::default(), FxHashSet::default(), FxHashSet::default(), HashSet::new());
    let mut evicted_by_server: Vec<(ServerKey, Vec<String>)> = Vec::new();

    for key in &keys {
        let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
            let r = eval_current_server(s, key, opening_from.as_ref(), other_unreported, &warm_mru, warmth, now, apply_evict);
            let due = if !apply_evict && !r.evict.is_empty() {
                min_due(r.earliest_due, Some(now + CLICK_EVICT_DEFER_SECS))
            } else {
                r.earliest_due
            };
            earliest = min_due(earliest, due);
            if apply_evict {
                if !r.evict.is_empty() {
                    evicted.extend(r.evict.iter().cloned());
                    evicted_by_server.push((key.clone(), r.evict));
                }
                keep_review.extend(r.keep_review_ids);
                warm.extend(r.warm_ids);
                dirs.extend(r.warm_dirs);
            }
        });
    }
    if !apply_evict || evicted.is_empty() { return earliest; }

    let drop_global: FxHashSet<String> = evicted.into_iter().filter(|id| !warm.contains(id)).collect();
    if !drop_global.is_empty() {
        let open_tab_ids: FxHashSet<String> = Tracked::untracked(&s.tabs).iter()
            .filter(|t| !t.is_draft()).map(|t| t.id.clone()).collect();
        // Preserve `SessionReview` lightweight UI state on still-open tabs and on evicted
        // subagents whose ancestor root tab is still open (matching `memory_reclaim`); only drop
        // sessions for closed trees (while still pruning cached diff blobs via `prune_cache`).
        let drop_non_tab: Vec<&String> = drop_global
            .iter()
            .filter(|id| !open_tab_ids.contains(*id) && !keep_review.contains(*id))
            .collect();
        let keep_refs: HashSet<&str> = warm.iter().map(String::as_str).collect();
        let touch_review = s.kernel.slots.try_untracked(&crate::review::REVIEW).is_some_and(|r| {
            drop_non_tab.iter().any(|id| r.sessions.contains_key(*id)) || r.has_prunable_cache(&keep_refs, &dirs)
        });
        if touch_review {
            let review = s.kernel.slots.get_mut(&crate::review::REVIEW);
            for id in &drop_non_tab { review.remove_session(*id); }
            review.prune_cache(&keep_refs, &dirs);
        }
        if Tracked::untracked(&s.turn_diffs).has_any(&|id| drop_global.contains(id)) {
            s.turn_diffs.retain(&|id| !drop_global.contains(id));
        }
        if s.kernel.slots.try_untracked(&crate::events::STREAM_GAPS).is_some_and(|g| drop_global.iter().any(|id| g.0.contains_key(id))) {
            let gaps = &mut s.kernel.slots.get_mut(&crate::events::STREAM_GAPS).0;
            for id in &drop_global { gaps.remove(id); }
        }
        if Tracked::untracked(&s.launch).cold_transcripts.keys().any(|id| drop_global.contains(id)) {
            s.launch.cold_transcripts.retain(|id, _| !drop_global.contains(id));
        }
        if s.kernel
            .slots
            .try_untracked(&crate::files::FILES)
            .is_some_and(|f| !f.sessions.is_empty())
        {
            for (srv_key, srv_evicted) in &evicted_by_server {
                let sids: Vec<&str> = srv_evicted
                    .iter()
                    .filter(|id| drop_global.contains(id.as_str()))
                    .map(String::as_str)
                    .collect();
                if sids.is_empty() {
                    continue;
                }
                let _ = crate::servers::runtime::with_server_no_snap(s, srv_key, |s| {
                    let is_live = matches!(*Tracked::untracked(&s.source), Source::Live { .. });
                    let targets: Vec<&str> = s
                        .kernel
                        .slots
                        .try_untracked(&crate::files::FILES)
                        .map(|f| {
                            sids.iter()
                                .copied()
                                .filter(|sid| f.has_hibernatable_payloads(sid, is_live))
                                .collect()
                        })
                        .unwrap_or_default();
                    if !targets.is_empty() {
                        let _ = crate::files::hibernate_sessions(s, &targets);
                    }
                });
            }
        }
        if !other_unreported {
            let other_all_shown = windows::other_windows_all_shown(&Tracked::untracked(&s.window).id);
            let forget_tls: Vec<String> = drop_global
                .iter()
                .filter(|id| !other_all_shown.iter().any(|shown| shown == *id))
                .cloned()
                .collect();
            if !forget_tls.is_empty() {
                session_view::forget_sessions(&forget_tls);
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    crate::purge_free_pages_soft();
    earliest
}

struct ServerReport {
    earliest_due: Option<f64>,
    evict: Vec<String>,
    keep_review_ids: FxHashSet<String>,
    warm_ids: FxHashSet<String>,
    warm_dirs: HashSet<String>,
}

#[allow(clippy::too_many_arguments)]
fn eval_current_server(
    s: &mut App, server: &ServerKey, opening_from: Option<&SessionKey>, other_unreported: bool,
    warm_mru: &FxHashSet<SessionKey>, warmth: &mut FxHashMap<SessionKey, TabWarmth>, now: f64, apply_evict: bool,
) -> ServerReport {
    let resident: Vec<String> = Tracked::untracked(&s.transcripts).keys().cloned().collect();
    let resident_set: FxHashSet<&str> = resident.iter().map(String::as_str).collect();
    warmth.retain(|(srv, sid), _| srv != server || resident_set.contains(sid.as_str()));

    let reloadable = !other_unreported
        && matches!(*Tracked::untracked(&s.source), Source::Live { .. })
        && Tracked::untracked(&s.pages).has_pool()
        && !crate::reconnect::down(s);
    let (active_ids, busy_ids, aux_busy) = collect_protected(s, server, opening_from, &resident);
    let open_tabs: FxHashSet<String> = Tracked::untracked(&s.tabs).iter()
        .filter(|t| !t.is_draft() && t.server == *server).map(|t| t.id.clone()).collect();
    let mru_here: FxHashSet<&str> = warm_mru.iter().filter(|(srv, _)| srv == server).map(|(_, id)| id.as_str()).collect();

    let (mut earliest_due, mut evict, mut evict_subagents, mut keep_review_ids, mut warm_ids) =
        (None, Vec::new(), Vec::new(), FxHashSet::default(), FxHashSet::default());
    for sid in &resident {
        let key = (server.clone(), sid.clone());
        let is_tab = open_tabs.contains(sid);
        let is_subagent = !is_tab && s.session(sid).is_some_and(|info| info.parent.is_some());
        if !is_tab && !is_subagent {
            warmth.remove(&key);
            warm_ids.insert(sid.clone());
            continue;
        }
        if !reloadable {
            warm_ids.insert(sid.clone());
            warmth.insert(key, TabWarmth::Active);
            continue;
        }
        // Completed non-routed, non-open-tab subagents (including nested completed grandchildren)
        // do not inherit ancestor active/busy/MRU holds: `event_row::subagent` renders purely from
        // the parent's tool part and `SessionInfo`. Any active/opening/other-window-routed or
        // busy/running descendant chains upward into `active_ids`/`busy_ids` in `collect_protected`.
        let input = if is_subagent {
            if active_ids.contains(sid) {
                WarmthInput::Active
            } else if busy_ids.contains(sid) {
                WarmthInput::Busy { recheck: aux_busy.contains(sid) }
            } else {
                WarmthInput::Idle(CoolKind::Subagent)
            }
        } else if s.ancestors(sid).any(|a| active_ids.contains(a)) {
            WarmthInput::Active
        } else if s.ancestors(sid).any(|a| busy_ids.contains(a)) {
            WarmthInput::Busy { recheck: s.ancestors(sid).any(|a| aux_busy.contains(a)) }
        } else if mru_here.contains(sid.as_str()) {
            WarmthInput::WarmMru
        } else {
            WarmthInput::Idle(CoolKind::BackgroundTab)
        };
        let entry = warmth.entry(key);
        let prev = match &entry {
            Entry::Occupied(e) => Some(*e.get()),
            Entry::Vacant(_) => None,
        };
        match step_warmth(prev, input, now) {
            WarmthOutcome::Keep { state, due } => {
                match entry {
                    Entry::Occupied(mut e) => {
                        e.insert(state);
                    }
                    Entry::Vacant(v) => {
                        v.insert(state);
                    }
                }
                warm_ids.insert(sid.clone());
                earliest_due = min_due(earliest_due, due);
            }
            WarmthOutcome::Evict { idle_since, kind } => {
                evict.push(sid.clone());
                if apply_evict {
                    if is_subagent {
                        evict_subagents.push(sid.clone());
                        if s.ancestors(sid).any(|a| open_tabs.contains(a)) {
                            keep_review_ids.insert(sid.clone());
                        }
                    }
                    if let Entry::Occupied(e) = entry {
                        e.remove();
                    }
                } else {
                    let next = TabWarmth::Cooling { idle_since, kind };
                    match entry {
                        Entry::Occupied(mut e) => {
                            e.insert(next);
                        }
                        Entry::Vacant(v) => {
                            v.insert(next);
                        }
                    }
                }
            }
        }
    }
    if apply_evict {
        for sid in &evict_subagents {
            backfill_subagent_model(s, sid);
        }
        let mut dropped_transcripts = Vec::new();
        for sid in &evict {
            s.pages.forget(sid);
            if let Some(t) = s.transcript_edits.remove(&mut s.transcripts, sid) {
                dropped_transcripts.push(t);
            }
            if Tracked::untracked(&s.context_windows).contains(server.as_str(), sid) {
                s.context_windows.forget(server.as_str(), sid);
            }
        }
        crate::shell::memory_reclaim::drop_transcripts_off_ui(dropped_transcripts);
    }
    warm_ids.extend(active_ids);
    warm_ids.extend(busy_ids);
    warm_ids.extend(mru_here.into_iter().map(str::to_owned));
    let warm_dirs = if apply_evict {
        let mut seen_raw: FxHashSet<&str> = FxHashSet::default();
        Tracked::untracked(&s.sessions).iter()
            .filter(|sess| warm_ids.contains(sess.id.as_str()) && seen_raw.insert(sess.directory.as_str()))
            .map(|sess| crate::review::dir_key(&sess.directory))
            .filter(|d| !d.is_empty()).collect()
    } else { HashSet::new() };
    ServerReport { earliest_due, evict, keep_review_ids, warm_ids, warm_dirs }
}

/// Collects `(active, busy, aux_busy)` with full ancestor chains. Entries in `active`/`busy` alone
/// are tracked directly by `Fingerprint`; entries added via `mark_aux` arm a bounded 60 s re-check.
fn collect_protected(s: &App, server: &ServerKey, opening_from: Option<&SessionKey>, resident: &[String]) -> (FxHashSet<String>, FxHashSet<String>, FxHashSet<String>) {
    let (mut active, mut busy, mut aux) = (FxHashSet::default(), FxHashSet::default(), FxHashSet::default());
    let chain = |set: &mut FxHashSet<String>, id: &str| set.extend(s.ancestors(id).map(str::to_owned));

    if let Route::Session { server: srv, id } = Tracked::untracked(&s.route) && srv == server { chain(&mut active, id); }
    if let Some((srv, id)) = opening_from && srv == server { chain(&mut active, id); }
    // `App::opening` is swapped per-server in `Half::swap`, so inspect each half's own hold.
    if let Some(o) = Tracked::untracked(&s.opening) {
        chain(&mut active, &o.id);
        if let Route::Session { server: srv, id } = &o.from && srv == server { chain(&mut active, id); }
    }
    for id in windows::other_windows_shown(&Tracked::untracked(&s.window).id, server) { chain(&mut active, &id); }

    for id in Tracked::untracked(&s.running) { chain(&mut busy, id); }
    for (id, inbox) in Tracked::untracked(&s.inboxes) {
        if !inbox.items.is_empty() || inbox.compaction.is_some() { chain(&mut busy, id); }
    }
    let mut global_form_dirs: Vec<&str> = Vec::new();
    for p in Tracked::untracked(&s.pending) {
        if p.session() == "global" {
            if let Some(dir) = p.directory().filter(|d| !d.is_empty()) { global_form_dirs.push(opencode_kit::path::trim(dir)); }
        } else if !p.session().is_empty() {
            chain(&mut busy, p.session());
        }
    }
    for (sid, _) in Tracked::untracked(&s.requests) {
        if !sid.is_empty() && sid != "global" { chain(&mut busy, sid); }
    }
    let (starts, stops, unsent) = (Tracked::untracked(&s.queue.starts), Tracked::untracked(&s.stops), Tracked::untracked(&s.unsent));
    for sid in resident {
        if starts.has(sid) || stops.has(sid) || unsent.has_unresolved_for_session(sid) {
            chain(&mut busy, sid);
        } else if !global_form_dirs.is_empty()
            && let Some(sdir) = s.session(sid).map(|i| opencode_kit::path::trim(&i.directory)).filter(|d| !d.is_empty())
            && global_form_dirs.iter().any(|fdir| opencode_kit::path::same(fdir, sdir))
        {
            chain(&mut busy, sid);
        }
    }

    let rewind = s.kernel.slots.try_untracked(&crate::rewind::REWIND);
    let mut aux_ids: Vec<&str> = Vec::new();
    if let crate::submit::State::Held { route: Route::Session { server: srv, id }, .. } = &Tracked::untracked(&s.queue.submit).state
        && srv == server { aux_ids.push(id); }
    for sid in resident {
        if rewind.is_some_and(|r| r.busy(sid) || r.taking_back(sid)) || (!busy.contains(sid) && s.session_busy(sid)) {
            aux_ids.push(sid);
        }
    }
    for (sid, _, _) in &s.composer_ext.attach.echoes { aux_ids.push(sid); }
    if let Some(ops) = s.kernel.slots.try_untracked(&crate::queue::QUEUE_OPS) {
        for (sid, q) in ops { if q.busy() || q.editing().is_some() || q.undoing() || q.doubted().is_some() { aux_ids.push(sid); } }
    }
    // `ForkModal` closes/cancels on route leave; protect only an in-flight fork's session.
    if let Some(sid) = s.kernel.slots.try_untracked(&crate::fork::FORK).and_then(|f| f.forking_session()) { aux_ids.push(sid); }
    if let Some(shells) = s.kernel.slots.try_untracked(&crate::subagents::SHELLS) {
        for sh in shells.running() { aux_ids.push(&sh.session); }
        match &shells.activity.panel {
            crate::subagents::activity::Panel::Shell { shell, .. } => chain(&mut active, &shell.session),
            crate::subagents::activity::Panel::Script { script, .. } => chain(&mut active, &script.session),
            _ => {}
        }
        for key in shells.activity.stopping.keys() { aux_ids.push(key); }
        if let Some(tracker) = shells.jobs.get(server.as_str()) {
            for job in tracker.running() { aux_ids.push(job.owner()); }
        }
    }
    for id in aux_ids { chain(&mut busy, id); chain(&mut aux, id); }
    (active, busy, aux)
}

/// Preserves `subagent_model`'s last-assistant fallback (`timeline/subagents.rs:131`) when a
/// server left `SessionInfo::model` empty so the activity panel keeps showing the provider icon
/// and model tooltip if the evicted child is later resumed without its transcript resident.
fn backfill_subagent_model(s: &mut App, sid: &str) {
    let Some(idx) = s.session_index(sid) else { return };
    if Tracked::untracked(&s.sessions)[idx].model.as_deref().is_some_and(|m| !m.id.is_empty()) {
        return;
    }
    let Some(model) = Tracked::untracked(&s.transcripts).get(sid).and_then(|t| {
        t.messages.iter().rev().find_map(|msg| match msg {
            opencode_kit::model::Message::Assistant(a) => {
                a.model.as_ref().filter(|m| !m.id.is_empty()).cloned()
            }
            _ => None,
        })
    }) else {
        return;
    };
    s.write_session_meta_at(idx, |i| i.model = Some(model));
}

fn min_due(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) { (Some(x), Some(y)) => Some(x.min(y)), (x, None) => x, (None, y) => y }
}
