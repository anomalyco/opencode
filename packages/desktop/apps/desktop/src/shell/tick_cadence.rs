//! Explicit per-window poll cadence state machines (`PollCadence`, `Gate`, `IdleGates`,
//! `BgServerCadence`, `PerfPollClock`) and per-system deferral bitmasks for [`crate::tick`].

#![forbid(unsafe_code)]

use rune::{Tracked, Tx, WakeKey};

use crate::App;

/// Maximum interval (seconds) between full background polls during active resize drags.
pub(crate) const DRAG_BG_INTERVAL_SECS: f64 = 0.10;
/// Maximum interval (seconds) between full system polls on quiet animation frames.
pub(crate) const QUIET_FULL_INTERVAL_SECS: f64 = 0.08;
/// Maximum interval (seconds) between parked background server swaps (10 Hz even on `Full` ticks).
pub(crate) const QUIET_BG_SRV_INTERVAL_SECS: f64 = 0.10;
/// Trailing single-shot flush delay (seconds) armed when a same-clock follow-up defers work.
pub(crate) const SAME_FRAME_FLUSH_DELAY_SECS: f64 = 0.016;
/// Maximum interval (seconds) between live `perf::poll` shared-feed / OS-sample passes (`4 Hz`).
pub(crate) const PERF_POLL_CADENCE_SECS: f64 = 0.25;

pub(crate) const CADENCE_WAKE_KEY: WakeKey = WakeKey::new(0x5449_434B_504F_4C4C);
pub(crate) const BG_SRV_WAKE_KEY: WakeKey = WakeKey::new(0x4247_5352_5650_4F4C);
pub(crate) const PERF_POLL_WAKE_KEY: WakeKey = WakeKey::new(0x5045_5246_504F_4C4C);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum PollMode {
    #[default]
    Full,
    Quiet,
    Drag,
    SameFrame,
}

/// Explicit two-state gate for Settings, modal pickers, popups, and optional surfaces:
/// `Open -> Closed` flushes one cleanup pass (held intact while `SKIP_DRAG` suppresses the
/// system), and steady-state `Closed -> Closed` skips even on `PollMode::Full`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Gate {
    #[default]
    Closed,
    Open,
}

#[inline]
const fn step_gate(prev: Gate, active: bool, hold_close: bool) -> (Gate, bool) {
    match (prev, active) {
        (_, true) => (Gate::Open, false),
        (Gate::Open, false) if hold_close => (Gate::Open, false),
        (Gate::Open, false) => (Gate::Closed, false),
        (Gate::Closed, false) => (Gate::Closed, true),
    }
}

/// Bundled per-surface explicit gates carried in [`PollCadence`].
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct IdleGates {
    pub(crate) settings: Gate,
    pub(crate) switcher: Gate,
    pub(crate) home: Gate,
    pub(crate) project_switcher: Gate,
    pub(crate) branch_picker: Gate,
    pub(crate) mentions: Gate,
    pub(crate) find: Gate,
    pub(crate) model_picker: Gate,
    pub(crate) dictation: Gate,
    pub(crate) egg: Gate,
    pub(crate) hover_prefetch: Gate,
}

/// Untracked, zero-allocation live activity snapshot sampled once per tick to step [`IdleGates`].
#[derive(Clone, Copy, Default)]
pub(crate) struct IdleActivity {
    pub(crate) settings: bool,
    pub(crate) switcher: bool,
    pub(crate) home: bool,
    pub(crate) project_switcher: bool,
    pub(crate) branch_picker: bool,
    pub(crate) mentions: bool,
    pub(crate) find: bool,
    pub(crate) model_picker: bool,
    pub(crate) dictation: bool,
    pub(crate) egg: bool,
    pub(crate) hover_prefetch: bool,
}

impl IdleActivity {
    /// Bitmask of gated systems currently active (matching `SKIP_*_IDLE` / `SKIP_SETTINGS_CLOSED`).
    #[inline]
    pub(crate) const fn active_gate_mask(self) -> u16 {
        (if self.settings { SKIP_SETTINGS_CLOSED } else { 0 })
            | (if self.switcher { SKIP_SWITCHER_IDLE } else { 0 })
            | (if self.home { SKIP_HOME_IDLE } else { 0 })
            | (if self.project_switcher { SKIP_PROJECT_SWITCHER_IDLE } else { 0 })
            | (if self.branch_picker { SKIP_BRANCH_PICKER_IDLE } else { 0 })
            | (if self.mentions { SKIP_MENTIONS_IDLE } else { 0 })
            | (if self.find { SKIP_FIND_IDLE } else { 0 })
            | (if self.model_picker { SKIP_MODEL_PICKER_IDLE } else { 0 })
            | (if self.dictation { SKIP_DICTATION_IDLE } else { 0 })
            | (if self.egg { SKIP_EGG_IDLE } else { 0 })
            | (if self.hover_prefetch { SKIP_HOVER_PREFETCH_IDLE } else { 0 })
    }
}

#[inline]
fn advance_gate(gate: &mut Gate, active: bool, hold_close: bool, bit: u16, apply: bool, mask: &mut u16) {
    let (next, skip) = step_gate(*gate, active, hold_close);
    *gate = next;
    if apply && skip {
        *mask |= bit;
    }
}

impl IdleGates {
    fn step(&mut self, a: IdleActivity, throttle: bool, is_drag: bool) -> u16 {
        let mut mask = 0;
        advance_gate(&mut self.settings, a.settings, false, SKIP_SETTINGS_CLOSED, true, &mut mask);
        advance_gate(&mut self.switcher, a.switcher, is_drag, SKIP_SWITCHER_IDLE, throttle, &mut mask);
        advance_gate(&mut self.home, a.home, is_drag, SKIP_HOME_IDLE, throttle, &mut mask);
        advance_gate(&mut self.project_switcher, a.project_switcher, is_drag, SKIP_PROJECT_SWITCHER_IDLE, throttle, &mut mask);
        advance_gate(&mut self.branch_picker, a.branch_picker, is_drag, SKIP_BRANCH_PICKER_IDLE, throttle, &mut mask);
        advance_gate(&mut self.mentions, a.mentions, is_drag, SKIP_MENTIONS_IDLE, throttle, &mut mask);
        advance_gate(&mut self.find, a.find, is_drag, SKIP_FIND_IDLE, throttle, &mut mask);
        advance_gate(&mut self.model_picker, a.model_picker, is_drag, SKIP_MODEL_PICKER_IDLE, throttle, &mut mask);
        advance_gate(&mut self.dictation, a.dictation, is_drag, SKIP_DICTATION_IDLE, throttle, &mut mask);
        advance_gate(&mut self.egg, a.egg, is_drag, SKIP_EGG_IDLE, throttle, &mut mask);
        advance_gate(&mut self.hover_prefetch, a.hover_prefetch, false, SKIP_HOVER_PREFETCH_IDLE, throttle, &mut mask);
        mask
    }
}

#[inline]
fn slot_is<T: 'static>(
    slots: &opencode_kernel::StateSlots,
    slot: &'static opencode_kernel::Slot<T>,
    pred: impl FnOnce(&T) -> bool,
) -> bool {
    slots.try_untracked(slot).is_some_and(pred)
}

/// Samples untracked live activity across modals, pickers, and optional surfaces (zero alloc).
pub(crate) fn capture_idle_activity(s: &App) -> IdleActivity {
    let sl = &s.kernel.slots;
    let route = Tracked::untracked(&s.route);
    let on_home = *route == crate::Route::Home;
    let on_draft = matches!(*route, crate::Route::Draft(_));
    IdleActivity {
        settings: s.settings_open() || slot_is(sl, &crate::settings::SETTINGS_PAGES, |sp| sp.has_background_work()),
        switcher: on_home
            || slot_is(sl, &crate::switcher::SWITCHER, |sw| sw.needs_poll())
            || s.session_search.has_pending_work()
            || slot_is(sl, &crate::fulltext::FULLTEXT, |ft| !ft.is_idle()),
        home: on_home || slot_is(sl, &crate::view::home::list::HOME_HOVER, |hh| hh.is_scrolling()),
        project_switcher: slot_is(sl, &crate::project_switcher::PROJECT_SWITCHER, |ps| ps.is_open()),
        // `workspace_tools.branch_picker` also runs `ensure_draft_worktrees()` on `Route::Draft(_)`.
        branch_picker: on_draft || slot_is(sl, &crate::new_worktree::NEW_WORKTREE, |nw| nw.picker.needs_poll()),
        mentions: slot_is(sl, &crate::suggestions::SUGGEST, |sg| sg.state.context().is_some())
            || slot_is(sl, &crate::mentions::MENTIONS, |m| !m.is_idle()),
        find: slot_is(sl, &crate::find::FIND, |f| f.is_open()),
        model_picker: s.composer_ext.pickers.open() == Some(crate::pickers::Kind::Model),
        dictation: crate::dictation::needs_poll(s),
        egg: slot_is(sl, &crate::egg::EGG, |e| e.live.is_some()) || crate::egg::sound::capturing(),
        hover_prefetch: slot_is(sl, &crate::session::pages::HOVER_PREFETCH, |hp| hp.is_pending()),
    }
}

/// True when `files.poll` has active syntax highlighting, PDF previews, reads, tree work, videos,
/// or decodes that should not defer on `PollMode::Quiet` ticks (never scanned on `Full` ticks).
pub(crate) fn files_has_pending_work(s: &App) -> bool {
    opencode_code_view::any_pending_docs()
        || crate::surfaces::files::pdf::has_pending_work(s)
        || s.kernel
            .slots
            .try_untracked(&crate::files::FILES)
            .is_some_and(crate::files::FilesPane::has_pending_work)
}

/// O(1) untracked structural stamp that escalates `PollMode::Quiet` immediately to `Full` on any
/// navigation, input-mutated surface, popup, focus, or session lifecycle change (excluding pure
/// streaming text deltas and spinner/cursor frames).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct QuietStamp {
    cells: [u64; 12],
    slots: [u64; 11],
    epochs: [u64; 5],
    flags: u8,
}

#[inline]
fn slot_ver<T: 'static>(
    slots: &opencode_kernel::StateSlots,
    slot: &'static opencode_kernel::Slot<T>,
) -> u64 {
    slots.try_tracked(slot).map_or(0, Tracked::version)
}

#[inline]
fn str_hash(s: Option<&str>) -> u64 {
    let Some(s) = s else { return 0 };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    h | 1
}

pub(crate) fn capture_quiet_stamp(s: &App, tx: &Tx) -> QuietStamp {
    let sl = &s.kernel.slots;
    let sess = crate::session_cost::sessions_structural_version(s);
    let side = crate::panels::structural_version(s);
    let flags = u8::from(s.settings_open())
        | (u8::from(s.plugins.window_blurred.get()) << 1)
        | (u8::from(s.narrow()) << 2);
    QuietStamp {
        cells: [
            Tracked::version(&s.route),
            Tracked::version(&s.tabs),
            Tracked::version(&s.popup),
            Tracked::version(&s.composer),
            Tracked::version(&s.settings),
            Tracked::version(&s.layout) ^ str_hash(Some(s.narrow_view())).rotate_left(11),
            Tracked::version(&s.plugins),
            Tracked::version(&s.running),
            Tracked::version(&s.inboxes),
            Tracked::version(&s.pending),
            Tracked::version(&s.requests),
            Tracked::version(&s.gestures.tab_preview)
                ^ crate::view::tab_preview::wake_epoch(s).rotate_left(19),
        ],
        slots: [
            slot_ver(sl, &crate::switcher::SWITCHER),
            slot_ver(sl, &crate::home_search::HOME_SEARCH),
            slot_ver(sl, &crate::new_worktree::NEW_WORKTREE),
            slot_ver(sl, &crate::find::FIND),
            slot_ver(sl, &crate::mentions::MENTIONS),
            slot_ver(sl, &crate::session_menu::MENUS),
            slot_ver(sl, &crate::tab_hints::TAB_HINTS),
            slot_ver(sl, &crate::tabs::sections::SECTIONS),
            slot_ver(sl, &crate::line_comments::LINE_COMMENTS),
            slot_ver(sl, &crate::quote::QUOTE),
            slot_ver(sl, &crate::project_switcher::PROJECT_SWITCHER),
        ],
        epochs: [
            s.checkout.version(),
            sess.0 ^ sess.1.rotate_left(17),
            side.0 ^ side.1.rotate_left(17),
            crate::plugin_host::epoch() ^ crate::plugin_host::contrib::epoch().rotate_left(23),
            str_hash(tx.focused()) ^ Tracked::version(&s.gestures.tab_drag).rotate_left(7),
        ],
        flags,
    }
}

/// Untracked O(1) stamp for `composer_input.commands` (`Slash::poll_commands`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlashPollStamp {
    route: u64,
    tabs: u64,
    default_dir: u64,
    source: (u64, u64),
    checkout: u64,
    sessions: (u64, u64),
    add_menu: u64,
    slash_open: bool,
}

/// Samples untracked inputs read by `composer_input.commands` and whether a fetch is in flight.
pub(crate) fn capture_slash_stamp(s: &App) -> (SlashPollStamp, bool) {
    let sl = &s.kernel.slots;
    let slash_open = sl
        .try_untracked(&crate::suggestions::SUGGEST)
        .is_some_and(|sg| sg.state.commands().is_some());
    let fetch_pending = sl
        .try_untracked(&crate::add_menu::ADD_MENU)
        .is_some_and(|am| am.slash.has_pending_fetch());
    let stamp = SlashPollStamp {
        route: Tracked::version(&s.route),
        tabs: Tracked::version(&s.tabs),
        default_dir: Tracked::version(&s.default_dir),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        checkout: s.checkout.version(),
        sessions: crate::session_cost::sessions_structural_version(s),
        add_menu: slot_ver(sl, &crate::add_menu::ADD_MENU),
        slash_open,
    };
    (stamp, fetch_pending)
}

#[derive(Clone, Copy)]
pub(crate) enum WakeEffect { None, At(f64), Cancel }

/// Tracks whether a cadence machine holds an armed keyed wake at `due` so steady `Quiet` /
/// `Drag` / `SameFrame` frames emit `WakeEffect::None` instead of allocating `Box<TxCold>`.
#[derive(Clone, Copy, Default)]
pub(crate) enum CadenceWake { #[default] Idle, Armed(f64) }

#[inline]
fn want_wake(armed: &mut CadenceWake, want: WakeEffect) -> WakeEffect {
    match want {
        WakeEffect::None => WakeEffect::None,
        WakeEffect::At(due) if matches!(*armed, CadenceWake::Armed(p) if p.to_bits() == due.to_bits()) => WakeEffect::None,
        WakeEffect::At(due) => { *armed = CadenceWake::Armed(due); WakeEffect::At(due) }
        WakeEffect::Cancel => match *armed {
            CadenceWake::Idle => WakeEffect::None,
            CadenceWake::Armed(_) => { *armed = CadenceWake::Idle; WakeEffect::Cancel }
        },
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) enum PollCadence {
    #[default]
    Initial,
    Active { last_full_at: f64, last_poll_at: f64, last_full_stamp: QuietStamp, gates: IdleGates, wake: CadenceWake },
    Dragging { last_full_at: f64, gates: IdleGates, wake: CadenceWake },
}

#[derive(Clone, Copy)]
pub(crate) struct PollCadenceInput {
    pub(crate) now: f64,
    pub(crate) throttle: bool,
    pub(crate) dragging: bool,
    pub(crate) input_active: bool,
    pub(crate) activity: IdleActivity,
    pub(crate) stamp: QuietStamp,
}

#[derive(Clone, Copy)]
pub(crate) enum PollCadenceEvent {
    Begin(PollCadenceInput),
    Finished {
        now: f64,
        mode: PollMode,
        skipped_mask: u16,
        pre_stamp: QuietStamp,
        post_stamp: QuietStamp,
        post_active_mask: u16,
        recheck_now: bool,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct PollCadenceDecision {
    pub(crate) mode: PollMode,
    pub(crate) skip_mask: u16,
    pub(crate) wake: WakeEffect,
}

pub(crate) fn step_poll_cadence(
    state: &mut PollCadence,
    event: PollCadenceEvent,
) -> PollCadenceDecision {
    match event {
        PollCadenceEvent::Finished { now, mode, skipped_mask, pre_stamp, post_stamp, post_active_mask, recheck_now } => {
            let reopened = recheck_now || (skipped_mask & post_active_mask) != 0;
            let want = if reopened
                || (matches!(mode, PollMode::Quiet | PollMode::SameFrame) && post_stamp != pre_stamp)
            {
                WakeEffect::At(now)
            } else {
                WakeEffect::None
            };
            let wake = match state {
                PollCadence::Active { last_full_stamp, wake: armed, .. } => {
                    if mode == PollMode::Full { *last_full_stamp = post_stamp; }
                    want_wake(armed, want)
                }
                PollCadence::Dragging { wake: armed, .. } => want_wake(armed, want),
                PollCadence::Initial => want,
            };
            PollCadenceDecision { mode, skip_mask: 0, wake }
        }
        PollCadenceEvent::Begin(i) => step_poll_begin(state, i),
    }
}

#[inline]
fn within_interval(now: f64, since: f64, interval: f64) -> bool {
    now >= since && (now - since) + 1e-4 < interval
}

impl PollCadence {
    #[inline]
    const fn active_now(i: PollCadenceInput, gates: IdleGates, wake: CadenceWake) -> Self {
        Self::Active { last_full_at: i.now, last_poll_at: i.now, last_full_stamp: i.stamp, gates, wake }
    }

    #[inline]
    const fn with_gates(self, gates: IdleGates, wake: CadenceWake) -> Self {
        match self {
            Self::Initial => Self::Initial,
            Self::Active { last_full_at, last_poll_at, last_full_stamp, .. } => {
                Self::Active { last_full_at, last_poll_at, last_full_stamp, gates, wake }
            }
            Self::Dragging { last_full_at, .. } => Self::Dragging { last_full_at, gates, wake },
        }
    }
}

fn step_poll_begin(state: &mut PollCadence, i: PollCadenceInput) -> PollCadenceDecision {
    let (mut gates, mut armed) = match *state {
        PollCadence::Initial => (IdleGates::default(), CadenceWake::Idle),
        PollCadence::Active { gates, wake, .. } | PollCadence::Dragging { gates, wake, .. } => (gates, wake),
    };
    if !i.throttle {
        let idle_mask = gates.step(i.activity, false, false);
        let wake = want_wake(&mut armed, WakeEffect::Cancel);
        *state = if i.dragging {
            PollCadence::Dragging { last_full_at: i.now, gates, wake: armed }
        } else {
            PollCadence::active_now(i, gates, armed)
        };
        return PollCadenceDecision { mode: PollMode::Full, skip_mask: skip_mask_for(PollMode::Full, idle_mask), wake };
    }
    let (mode, want, next_state) = match (*state, i.dragging) {
        (PollCadence::Dragging { .. }, false) => (PollMode::Full, WakeEffect::Cancel, PollCadence::active_now(i, gates, armed)),
        (PollCadence::Dragging { last_full_at, .. } | PollCadence::Active { last_full_at, .. }, true)
            if within_interval(i.now, last_full_at, DRAG_BG_INTERVAL_SECS) =>
        (
            PollMode::Drag,
            WakeEffect::At(last_full_at + DRAG_BG_INTERVAL_SECS),
            PollCadence::Dragging { last_full_at, gates, wake: armed },
        ),
        (_, true) => (PollMode::Full, WakeEffect::Cancel, PollCadence::Dragging { last_full_at: i.now, gates, wake: armed }),
        (PollCadence::Initial, false) => (PollMode::Full, WakeEffect::None, PollCadence::active_now(i, gates, armed)),
        (PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, .. }, false) => {
            let quiet_state = !i.input_active && i.stamp == last_full_stamp;
            if quiet_state && i.now.to_bits() == last_poll_at.to_bits() {
                let due = (last_full_at + QUIET_FULL_INTERVAL_SECS).max(i.now + SAME_FRAME_FLUSH_DELAY_SECS);
                (PollMode::SameFrame, WakeEffect::At(due), PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, gates, wake: armed })
            } else if quiet_state && within_interval(i.now, last_full_at, QUIET_FULL_INTERVAL_SECS) {
                (
                    PollMode::Quiet,
                    WakeEffect::At(last_full_at + QUIET_FULL_INTERVAL_SECS),
                    PollCadence::Active { last_full_at, last_poll_at: i.now, last_full_stamp, gates, wake: armed },
                )
            } else {
                (PollMode::Full, WakeEffect::Cancel, PollCadence::active_now(i, gates, armed))
            }
        }
    };
    let wake = want_wake(&mut armed, want);
    let idle_mask = gates.step(i.activity, true, mode == PollMode::Drag);
    *state = next_state.with_gates(gates, armed);
    PollCadenceDecision { mode, skip_mask: skip_mask_for(mode, idle_mask), wake }
}

/// Tri-state non-swapping readiness of parked background servers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ParkedReadiness {
    #[default]
    Idle,
    ReadyNow,
    DueAt(rune::time::Instant),
}

impl ParkedReadiness {
    #[inline]
    pub(crate) fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::ReadyNow, _) | (_, Self::ReadyNow) => Self::ReadyNow,
            (Self::DueAt(a), Self::DueAt(b)) => Self::DueAt(if a <= b { a } else { b }),
            (Self::DueAt(t), Self::Idle) | (Self::Idle, Self::DueAt(t)) => Self::DueAt(t),
            (Self::Idle, Self::Idle) => Self::Idle,
        }
    }
    #[inline] pub(crate) const fn is_ready(self) -> bool { matches!(self, Self::ReadyNow) }
    #[inline]
    pub(crate) fn from_clock_due(due_secs: f64, now_secs: f64, now_inst: rune::time::Instant) -> Self {
        let rem = due_secs - now_secs;
        if !rem.is_finite() || rem <= 1e-6 { Self::ReadyNow } else { Self::DueAt(now_inst + std::time::Duration::from_secs_f64(rem)) }
    }
    #[inline]
    pub(crate) fn from_ms_due(due_ms: i64, now_ms: i64, now_inst: rune::time::Instant) -> Self {
        let rem = due_ms.saturating_sub(now_ms);
        if rem <= 0 { Self::ReadyNow } else { Self::DueAt(now_inst + std::time::Duration::from_millis(rem as u64)) }
    }
    #[inline]
    pub(crate) fn from_instant_due(due: rune::time::Instant, now_inst: rune::time::Instant) -> Self {
        if now_inst >= due { Self::ReadyNow } else { Self::DueAt(due) }
    }
}

/// Keyed wake state while [`BgServerCadence::Quiescent`] waits for a future parked deadline.
#[derive(Clone, Copy, Default)]
pub(crate) enum QuiescentWake { #[default] Idle, Armed { at: f64, due: rune::time::Instant } }

#[derive(Clone, Copy, Default)]
pub(crate) enum BgServerCadence {
    #[default]
    Idle,
    Throttled { last_polled_at: f64, wake: CadenceWake },
    Dragging { last_polled_at: f64, wake: CadenceWake },
    /// All parked servers reported `Idle` or `DueAt(due)`: `BG_SRV_WAKE_KEY` is cancelled on
    /// `Idle` or armed once at the earliest future `due`; `last_polled_at` preserves the 10 Hz cap.
    Quiescent { last_polled_at: Option<f64>, wake: QuiescentWake },
}

#[derive(Clone, Copy)]
pub(crate) enum BgServerEvent {
    Precheck { now: f64, throttle: bool, dragging: bool },
    Poll { now: f64, now_inst: rune::time::Instant, throttle: bool, dragging: bool, readiness: ParkedReadiness },
    Empty,
}

impl BgServerCadence {
    #[inline]
    fn armed_wake(self) -> CadenceWake {
        match self {
            Self::Idle | Self::Quiescent { wake: QuiescentWake::Idle, .. } => CadenceWake::Idle,
            Self::Quiescent { wake: QuiescentWake::Armed { at, .. }, .. } => CadenceWake::Armed(at),
            Self::Throttled { wake, .. } | Self::Dragging { wake, .. } => wake,
        }
    }
}

/// Event-driven cadence for parked background server halves: skips probing inside an active
/// `Throttled` / `Dragging` window, cancels `BG_SRV_WAKE_KEY` on `ParkedReadiness::Idle`, arms
/// once at `earliest` on `ParkedReadiness::DueAt(earliest)`, enforces 10 Hz on bursts, and flushes
/// immediately on drag release or after an idle gap.
pub(crate) fn step_bg_server_cadence(state: &mut BgServerCadence, event: BgServerEvent) -> (bool, WakeEffect) {
    let mut armed = state.armed_wake();
    match event {
        BgServerEvent::Empty => {
            *state = BgServerCadence::Idle;
            (false, want_wake(&mut armed, WakeEffect::Cancel))
        }
        BgServerEvent::Precheck { now, throttle, dragging } => {
            if !throttle { return (false, WakeEffect::None); }
            match *state {
                BgServerCadence::Throttled { last_polled_at, mut wake }
                    if !dragging && within_interval(now, last_polled_at, QUIET_BG_SRV_INTERVAL_SECS) =>
                {
                    let fx = want_wake(&mut wake, WakeEffect::At(last_polled_at + QUIET_BG_SRV_INTERVAL_SECS));
                    *state = BgServerCadence::Throttled { last_polled_at, wake };
                    (true, fx)
                }
                BgServerCadence::Dragging { last_polled_at, mut wake }
                    if dragging && within_interval(now, last_polled_at, DRAG_BG_INTERVAL_SECS) =>
                {
                    let fx = want_wake(&mut wake, WakeEffect::At(last_polled_at + DRAG_BG_INTERVAL_SECS));
                    *state = BgServerCadence::Dragging { last_polled_at, wake };
                    (true, fx)
                }
                _ => (false, WakeEffect::None),
            }
        }
        BgServerEvent::Poll { now, now_inst, throttle, dragging, readiness } => {
            if !throttle {
                let wake = want_wake(&mut armed, WakeEffect::Cancel);
                *state = if dragging { BgServerCadence::Dragging { last_polled_at: now, wake: armed } }
                else { BgServerCadence::Throttled { last_polled_at: now, wake: armed } };
                return (true, wake);
            }
            let effective = match readiness {
                ParkedReadiness::DueAt(due) if now_inst >= due => ParkedReadiness::ReadyNow,
                other => other,
            };
            match effective {
                ParkedReadiness::Idle => {
                    let last_polled_at = match *state {
                        BgServerCadence::Idle => None,
                        BgServerCadence::Quiescent { last_polled_at, .. } => last_polled_at,
                        BgServerCadence::Throttled { last_polled_at, .. } | BgServerCadence::Dragging { last_polled_at, .. } => Some(last_polled_at),
                    };
                    let wake = want_wake(&mut armed, WakeEffect::Cancel);
                    *state = BgServerCadence::Quiescent { last_polled_at, wake: QuiescentWake::Idle };
                    return (false, wake);
                }
                ParkedReadiness::DueAt(due) => {
                    let (last_polled_at, prev_q) = match *state {
                        BgServerCadence::Idle => (None, QuiescentWake::Idle),
                        BgServerCadence::Quiescent { last_polled_at, wake } => (last_polled_at, wake),
                        BgServerCadence::Throttled { last_polled_at, .. } | BgServerCadence::Dragging { last_polled_at, .. } => (Some(last_polled_at), QuiescentWake::Idle),
                    };
                    if let QuiescentWake::Armed { at, due: prev_due } = prev_q && prev_due == due && now + 1e-4 < at {
                        return (false, WakeEffect::None);
                    }
                    let target = now + due.saturating_duration_since(now_inst).as_secs_f64().max(0.001);
                    *state = BgServerCadence::Quiescent { last_polled_at, wake: QuiescentWake::Armed { at: target, due } };
                    return (false, WakeEffect::At(target));
                }
                ParkedReadiness::ReadyNow => {}
            }
            let (poll_now, want, next_drag, last_polled_at) = match (*state, dragging) {
                (BgServerCadence::Dragging { .. }, false) => (true, WakeEffect::Cancel, false, now),
                (BgServerCadence::Dragging { last_polled_at, .. } | BgServerCadence::Throttled { last_polled_at, .. } | BgServerCadence::Quiescent { last_polled_at: Some(last_polled_at), .. }, true)
                    if within_interval(now, last_polled_at, DRAG_BG_INTERVAL_SECS) =>
                {
                    (false, WakeEffect::At(last_polled_at + DRAG_BG_INTERVAL_SECS), true, last_polled_at)
                }
                (_, true) => (true, WakeEffect::Cancel, true, now),
                (BgServerCadence::Idle | BgServerCadence::Quiescent { last_polled_at: None, .. }, false) => (true, WakeEffect::Cancel, false, now),
                (BgServerCadence::Throttled { last_polled_at, .. } | BgServerCadence::Quiescent { last_polled_at: Some(last_polled_at), .. }, false) => {
                    if within_interval(now, last_polled_at, QUIET_BG_SRV_INTERVAL_SECS) {
                        (false, WakeEffect::At(last_polled_at + QUIET_BG_SRV_INTERVAL_SECS), false, last_polled_at)
                    } else {
                        (true, WakeEffect::Cancel, false, now)
                    }
                }
            };
            let wake = want_wake(&mut armed, want);
            *state = if next_drag { BgServerCadence::Dragging { last_polled_at, wake: armed } }
            else { BgServerCadence::Throttled { last_polled_at, wake: armed } };
            (poll_now, wake)
        }
    }
}

#[inline]
pub(crate) fn apply_wake(tx: &mut Tx, key: WakeKey, wake: WakeEffect) {
    match wake {
        WakeEffect::None => {}
        WakeEffect::At(due) => tx.wake_at_key(key, due),
        WakeEffect::Cancel => tx.cancel_wake(key),
    }
}

const SKIP_SAME_FRAME: u16 = 1 << 0;
const SKIP_SETTINGS_CLOSED: u16 = 1 << 1;
const SKIP_QUIET: u16 = 1 << 2;
const SKIP_DRAG: u16 = 1 << 3;
const SKIP_SWITCHER_IDLE: u16 = 1 << 4;
const SKIP_HOME_IDLE: u16 = 1 << 5;
const SKIP_PROJECT_SWITCHER_IDLE: u16 = 1 << 6;
const SKIP_BRANCH_PICKER_IDLE: u16 = 1 << 7;
const SKIP_MENTIONS_IDLE: u16 = 1 << 8;
const SKIP_FIND_IDLE: u16 = 1 << 9;
const SKIP_MODEL_PICKER_IDLE: u16 = 1 << 10;
const SKIP_DICTATION_IDLE: u16 = 1 << 11;
const SKIP_EGG_IDLE: u16 = 1 << 12;
const SKIP_HOVER_PREFETCH_IDLE: u16 = 1 << 13;
pub(crate) const SKIP_FILES_QUIET: u16 = 1 << 14;
pub(crate) const SKIP_SLASH_IDLE: u16 = 1 << 15;

#[inline]
const fn skip_mask_for(mode: PollMode, idle_mask: u16) -> u16 {
    match mode {
        PollMode::Full => idle_mask,
        PollMode::SameFrame => SKIP_SAME_FRAME | idle_mask,
        PollMode::Quiet => SKIP_SAME_FRAME | SKIP_QUIET | idle_mask,
        PollMode::Drag => SKIP_SAME_FRAME | SKIP_QUIET | SKIP_DRAG | idle_mask,
    }
}

/// Per-system deferral bitmasks evaluated once per resolved schedule into `SkipPlan`.
/// Interactive pickers, overlays, and optional surfaces stay live (`0 ms`) whenever open or armed
/// and skip cleanly when steady closed; agent RPC/MCP executors, `restore.show_draft`,
/// `timeline_extras.todos`, and `history.message_nav` never skip during `Quiet`.
pub(crate) fn system_skip_flags(name: &'static str) -> u16 {
    match name {
        "windows.persist" | "tab_hibernate.poll" | "annotations.poll_saved"
        | "updater.poll_owed" | "windows.peer.behind" | "reconnect.audit"
        | "free_limit.poll" | "servers.health" | "projects.home" | "launch.trace"
        | "appearance.poll" | "text_rendering.poll" | "language.poll" | "diag_capture.poll"
        | "export_logs.poll"
        | "updater.poll" | "office.poll" | "glitch.poll" | "open_in.poll" | "tips.poll"
        | "automations.poll" | "auto_tab_groups.poll" | "snooze-tabs.poll" => SKIP_SAME_FRAME,
        "settings.search" | "settings.servers_unavailable" | "settings.worktrees"
        | "settings.project" | "settings.about" | "settings.theme_picker"
        | "settings.secrets" | "settings.projects" => SKIP_SETTINGS_CLOSED,
        "restore.persist" | "session_menu.unread" | "session_menu.preferences"
        | "restore.places" | "restore.undo" | "appearance.icons" | "speech.poll"
        | "notifications.poll" | "deep_links.drain" | "flags.poll" | "quote.poll"
        | "line_comments.poll" | "files.reply_links" | "turn_errors.poll" | "go_limit.poll" | "copied.poll"
        | "diagram.poll" | "background.poll" | "location_missing.poll"
        | "session_menu.poll_rename" | "session_menu.poll_delete" | "turn_diffs.poll"
        | "review.poll" | "plugin_host.inspector.poll" | "tab_hints.poll" | "tab_preview.poll"
        | "sidebar-sections.poll" | "new_navigation.poll" | "inbox_model.poll"
        | "session_status.poll" | "tab-groups.poll" | "sidebar-selection.poll" => SKIP_QUIET,
        "switcher.poll" => SKIP_SWITCHER_IDLE | SKIP_DRAG,
        "workspace_tools.home_search" | "home_hover.poll" => SKIP_HOME_IDLE | SKIP_DRAG,
        "project_switcher.poll" => SKIP_PROJECT_SWITCHER_IDLE | SKIP_DRAG,
        "workspace_tools.branch_picker" => SKIP_BRANCH_PICKER_IDLE | SKIP_DRAG,
        "mentions.poll" => SKIP_MENTIONS_IDLE | SKIP_DRAG,
        "find.poll" => SKIP_FIND_IDLE | SKIP_DRAG,
        "model_picker.hover" => SKIP_MODEL_PICKER_IDLE | SKIP_DRAG,
        "dictation.poll" => SKIP_DICTATION_IDLE | SKIP_DRAG,
        "egg.poll" => SKIP_EGG_IDLE | SKIP_DRAG,
        "hover_prefetch.poll" => SKIP_HOVER_PREFETCH_IDLE,
        "files.poll" => SKIP_FILES_QUIET | SKIP_DRAG,
        "composer_input.commands" => SKIP_SLASH_IDLE,
        "browser_rpc.poll" | "history.message_nav" => SKIP_DRAG,
        _ => 0,
    }
}

/// Explicit cadence state machine for [`crate::shell::perf::poll`]: gates shared-feed mutex
/// locks, OS-memory ingest, and `PERF` slot mutations to [`PERF_POLL_CADENCE_SECS`] (`4 Hz`)
/// while leaving `WindowMonitor` frame-end recording, trigger-freeze transitions, ceiling
/// step-ups, and optional 3rd-party live charts immediate.
#[derive(Clone, Copy, Default)]
pub(crate) enum PerfPollClock {
    #[default]
    Unpolled,
    /// Settled on a `4 Hz` (`250 ms`) cadence; no deferral wake armed.
    Polled {
        last_clock: f64,
        last_drawn_seq: u64,
        next_due_clock: f64,
    },
    /// Deferred frame observed new app/draw activity and armed `PERF_POLL_WAKE_KEY` for
    /// `next_due_clock` so a trailing flush still lands if activity stops.
    WakeArmed {
        last_clock: f64,
        next_due_clock: f64,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum PerfPollEvent {
    CheckDefer {
        clock: f64,
        activity_seq: u64,
        frozen: bool,
        app_changed: bool,
        trailing_armed: bool,
    },
    Completed {
        clock: f64,
        activity_seq: u64,
        wake_at: Option<f64>,
    },
    Reset,
}

#[derive(Clone, Copy)]
pub(crate) enum PerfPollEffect {
    Run,
    Defer(WakeEffect),
    Done(WakeEffect),
}

impl PerfPollClock {
    #[inline]
    const fn cancel_if_armed(self) -> WakeEffect {
        match self {
            Self::WakeArmed { .. } => WakeEffect::Cancel,
            Self::Unpolled | Self::Polled { .. } => WakeEffect::None,
        }
    }

    #[inline]
    fn in_window(clock: f64, last_clock: f64, next_due_clock: f64) -> bool {
        clock >= last_clock && clock + 1e-6 < next_due_clock
    }
}

pub(crate) fn step_perf_poll_clock(
    state: &mut PerfPollClock,
    event: PerfPollEvent,
) -> PerfPollEffect {
    match event {
        PerfPollEvent::Reset => {
            let wake = state.cancel_if_armed();
            *state = PerfPollClock::Unpolled;
            PerfPollEffect::Done(wake)
        }
        PerfPollEvent::Completed { clock, activity_seq, wake_at } => {
            let wake = state.cancel_if_armed();
            let base_due = clock + PERF_POLL_CADENCE_SECS;
            let next_due_clock = wake_at.filter(|&w| w > clock + 1e-6 && w < base_due).unwrap_or(base_due);
            *state = PerfPollClock::Polled { last_clock: clock, last_drawn_seq: activity_seq, next_due_clock };
            PerfPollEffect::Done(wake)
        }
        PerfPollEvent::CheckDefer { clock, activity_seq, frozen, app_changed, trailing_armed } => {
            match *state {
                PerfPollClock::Unpolled => PerfPollEffect::Run,
                PerfPollClock::Polled { .. } if frozen => PerfPollEffect::Defer(WakeEffect::None),
                PerfPollClock::WakeArmed { .. } if frozen => {
                    *state = PerfPollClock::Polled { last_clock: clock, last_drawn_seq: activity_seq, next_due_clock: clock };
                    PerfPollEffect::Defer(WakeEffect::Cancel)
                }
                PerfPollClock::Polled { last_clock, last_drawn_seq, next_due_clock } => {
                    if !PerfPollClock::in_window(clock, last_clock, next_due_clock) {
                        return PerfPollEffect::Run;
                    }
                    if !trailing_armed && (app_changed || activity_seq != last_drawn_seq) {
                        *state = PerfPollClock::WakeArmed { last_clock, next_due_clock };
                        PerfPollEffect::Defer(WakeEffect::At(next_due_clock))
                    } else {
                        PerfPollEffect::Defer(WakeEffect::None)
                    }
                }
                PerfPollClock::WakeArmed { last_clock, next_due_clock } => {
                    if !PerfPollClock::in_window(clock, last_clock, next_due_clock) {
                        PerfPollEffect::Run
                    } else {
                        PerfPollEffect::Defer(WakeEffect::None)
                    }
                }
            }
        }
    }
}
