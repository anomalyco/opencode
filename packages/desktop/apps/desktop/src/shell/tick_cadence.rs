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

impl IdleGates {
    fn step(&mut self, a: IdleActivity, throttle: bool, is_drag: bool) -> u16 {
        let (settings, skip_settings) = step_gate(self.settings, a.settings, false);
        self.settings = settings;
        let (switcher, skip_switcher) = step_gate(self.switcher, a.switcher, is_drag);
        self.switcher = switcher;
        let (home, skip_home) = step_gate(self.home, a.home, is_drag);
        self.home = home;
        let (project_switcher, skip_project_switcher) =
            step_gate(self.project_switcher, a.project_switcher, is_drag);
        self.project_switcher = project_switcher;
        let (branch_picker, skip_branch_picker) =
            step_gate(self.branch_picker, a.branch_picker, is_drag);
        self.branch_picker = branch_picker;
        let (mentions, skip_mentions) = step_gate(self.mentions, a.mentions, is_drag);
        self.mentions = mentions;
        let (find, skip_find) = step_gate(self.find, a.find, is_drag);
        self.find = find;
        let (model_picker, skip_model_picker) =
            step_gate(self.model_picker, a.model_picker, is_drag);
        self.model_picker = model_picker;
        let (dictation, skip_dictation) = step_gate(self.dictation, a.dictation, is_drag);
        self.dictation = dictation;
        let (egg, skip_egg) = step_gate(self.egg, a.egg, is_drag);
        self.egg = egg;
        let (hover_prefetch, skip_hover_prefetch) =
            step_gate(self.hover_prefetch, a.hover_prefetch, false);
        self.hover_prefetch = hover_prefetch;

        let mut mask = if skip_settings { SKIP_SETTINGS_CLOSED } else { 0 };
        if !throttle {
            return mask;
        }
        if skip_switcher { mask |= SKIP_SWITCHER_IDLE; }
        if skip_home { mask |= SKIP_HOME_IDLE; }
        if skip_project_switcher { mask |= SKIP_PROJECT_SWITCHER_IDLE; }
        if skip_branch_picker { mask |= SKIP_BRANCH_PICKER_IDLE; }
        if skip_mentions { mask |= SKIP_MENTIONS_IDLE; }
        if skip_find { mask |= SKIP_FIND_IDLE; }
        if skip_model_picker { mask |= SKIP_MODEL_PICKER_IDLE; }
        if skip_dictation { mask |= SKIP_DICTATION_IDLE; }
        if skip_egg { mask |= SKIP_EGG_IDLE; }
        if skip_hover_prefetch { mask |= SKIP_HOVER_PREFETCH_IDLE; }
        mask
    }
}

/// Samples untracked live activity across modals, pickers, and optional surfaces (zero alloc).
pub(crate) fn capture_idle_activity(s: &App) -> IdleActivity {
    let sl = &s.kernel.slots;
    let settings_busy = sl
        .try_untracked(&crate::settings::SETTINGS_PAGES)
        .is_some_and(|sp| sp.has_background_work());
    let route = Tracked::untracked(&s.route);
    let on_home = *route == crate::Route::Home;
    let on_draft = matches!(*route, crate::Route::Draft(_));
    let switcher = on_home
        || sl.try_untracked(&crate::switcher::SWITCHER).is_some_and(|sw| sw.needs_poll())
        || !s.session_search.is_empty()
        || sl.try_untracked(&crate::fulltext::FULLTEXT).is_some_and(|ft| !ft.is_idle());
    let home = on_home
        || sl
            .try_untracked(&crate::view::home::list::HOME_HOVER)
            .is_some_and(|hh| hh.is_scrolling());
    let project_switcher = sl
        .try_untracked(&crate::project_switcher::PROJECT_SWITCHER)
        .is_some_and(|ps| ps.is_open());
    // `workspace_tools.branch_picker` also runs `ensure_draft_worktrees()` on `Route::Draft(_)`.
    let branch_picker = on_draft
        || sl
            .try_untracked(&crate::new_worktree::NEW_WORKTREE)
            .is_some_and(|nw| nw.picker.needs_poll());
    let mentions = sl
        .try_untracked(&crate::suggestions::SUGGEST)
        .is_some_and(|sg| sg.state.context().is_some())
        || sl.try_untracked(&crate::mentions::MENTIONS).is_some_and(|m| !m.is_idle());
    let find = sl.try_untracked(&crate::find::FIND).is_some_and(|f| f.is_open());
    let model_picker = s.composer_ext.pickers.open() == Some(crate::pickers::Kind::Model);
    let dictation = crate::dictation::needs_poll(s);
    let egg = sl.try_untracked(&crate::egg::EGG).is_some_and(|e| e.live.is_some())
        || crate::egg::sound::capturing();
    let hover_prefetch = sl
        .try_untracked(&crate::session::pages::HOVER_PREFETCH)
        .is_some_and(|hp| hp.is_pending());
    IdleActivity {
        settings: s.settings_open() || settings_busy,
        switcher,
        home,
        project_switcher,
        branch_picker,
        mentions,
        find,
        model_picker,
        dictation,
        egg,
        hover_prefetch,
    }
}

/// True when `files.poll` has active syntax highlighting, PDF previews, reads, tree work, videos,
/// or decodes that should not defer on `PollMode::Quiet` ticks (never scanned on `Full` ticks).
pub(crate) fn files_has_pending_work(s: &App) -> bool {
    opencode_code_view::any_pending_docs()
        || !crate::surfaces::files::pdf::is_empty(s)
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

#[derive(Clone, Copy)]
pub(crate) enum WakeEffect {
    None,
    At(f64),
    Cancel,
}

#[derive(Clone, Copy, Default)]
pub(crate) enum PollCadence {
    #[default]
    Initial,
    Active {
        last_full_at: f64,
        last_poll_at: f64,
        last_full_stamp: QuietStamp,
        gates: IdleGates,
    },
    Dragging {
        last_full_at: f64,
        gates: IdleGates,
    },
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
        PollCadenceEvent::Finished {
            now,
            mode,
            skipped_mask,
            pre_stamp,
            post_stamp,
            post_active_mask,
        } => {
            let reopened = (skipped_mask & post_active_mask) != 0;
            if mode == PollMode::Full {
                if let PollCadence::Active { last_full_at, last_poll_at, gates, .. } = *state {
                    *state = PollCadence::Active {
                        last_full_at,
                        last_poll_at,
                        last_full_stamp: post_stamp,
                        gates,
                    };
                }
                let wake = if reopened { WakeEffect::At(now) } else { WakeEffect::None };
                return PollCadenceDecision { mode, skip_mask: 0, wake };
            }
            let wake = if reopened
                || (matches!(mode, PollMode::Quiet | PollMode::SameFrame)
                    && post_stamp != pre_stamp)
            {
                WakeEffect::At(now)
            } else {
                WakeEffect::None
            };
            PollCadenceDecision { mode, skip_mask: 0, wake }
        }
        PollCadenceEvent::Begin(i) => step_poll_begin(state, i),
    }
}

fn step_poll_begin(state: &mut PollCadence, i: PollCadenceInput) -> PollCadenceDecision {
    let mut gates = match *state {
        PollCadence::Initial => IdleGates::default(),
        PollCadence::Active { gates, .. } | PollCadence::Dragging { gates, .. } => gates,
    };
    if !i.throttle {
        let idle_mask = gates.step(i.activity, false, false);
        *state = if i.dragging {
            PollCadence::Dragging { last_full_at: i.now, gates }
        } else {
            PollCadence::Active {
                last_full_at: i.now,
                last_poll_at: i.now,
                last_full_stamp: i.stamp,
                gates,
            }
        };
        return PollCadenceDecision {
            mode: PollMode::Full,
            skip_mask: skip_mask_for(PollMode::Full, idle_mask),
            wake: WakeEffect::Cancel,
        };
    }
    let (mode, wake, next_state) = match (*state, i.dragging) {
        (PollCadence::Dragging { .. }, false) => (
            PollMode::Full,
            WakeEffect::Cancel,
            PollCadence::Active {
                last_full_at: i.now,
                last_poll_at: i.now,
                last_full_stamp: i.stamp,
                gates,
            },
        ),
        (
            PollCadence::Dragging { last_full_at, .. } | PollCadence::Active { last_full_at, .. },
            true,
        ) if i.now >= last_full_at && (i.now - last_full_at) + 1e-4 < DRAG_BG_INTERVAL_SECS => (
            PollMode::Drag,
            WakeEffect::At(last_full_at + DRAG_BG_INTERVAL_SECS),
            PollCadence::Dragging { last_full_at, gates },
        ),
        (_, true) => (
            PollMode::Full,
            WakeEffect::Cancel,
            PollCadence::Dragging { last_full_at: i.now, gates },
        ),
        (PollCadence::Initial, false) => (
            PollMode::Full,
            WakeEffect::None,
            PollCadence::Active {
                last_full_at: i.now,
                last_poll_at: i.now,
                last_full_stamp: i.stamp,
                gates,
            },
        ),
        (PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, .. }, false) => {
            let quiet_state = !i.input_active && i.stamp == last_full_stamp;
            if quiet_state && i.now.to_bits() == last_poll_at.to_bits() {
                let due = (last_full_at + QUIET_FULL_INTERVAL_SECS)
                    .max(i.now + SAME_FRAME_FLUSH_DELAY_SECS);
                (
                    PollMode::SameFrame,
                    WakeEffect::At(due),
                    PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, gates },
                )
            } else if quiet_state
                && i.now >= last_full_at
                && (i.now - last_full_at) + 1e-4 < QUIET_FULL_INTERVAL_SECS
            {
                (
                    PollMode::Quiet,
                    WakeEffect::At(last_full_at + QUIET_FULL_INTERVAL_SECS),
                    PollCadence::Active {
                        last_full_at,
                        last_poll_at: i.now,
                        last_full_stamp,
                        gates,
                    },
                )
            } else {
                (
                    PollMode::Full,
                    WakeEffect::Cancel,
                    PollCadence::Active {
                        last_full_at: i.now,
                        last_poll_at: i.now,
                        last_full_stamp: i.stamp,
                        gates,
                    },
                )
            }
        }
    };
    let idle_mask = gates.step(i.activity, true, mode == PollMode::Drag);
    *state = match next_state {
        PollCadence::Initial => PollCadence::Initial,
        PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, .. } => {
            PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, gates }
        }
        PollCadence::Dragging { last_full_at, .. } => PollCadence::Dragging { last_full_at, gates },
    };
    PollCadenceDecision { mode, skip_mask: skip_mask_for(mode, idle_mask), wake }
}

#[derive(Clone, Copy, Default)]
pub(crate) enum BgServerCadence {
    #[default]
    Initial,
    Active { last_polled_at: f64 },
    Dragging { last_polled_at: f64 },
}

#[derive(Clone, Copy)]
pub(crate) enum BgServerEvent {
    Poll { now: f64, throttle: bool, dragging: bool },
    Empty,
}

/// Decoupled cadence for parked background server halves: enforces `QUIET_BG_SRV_INTERVAL_SECS`
/// (`100 ms` / 10 Hz) even on `PollMode::Full` frames so foreground streaming/scrolling never polls
/// parked servers at display refresh rate, while flushing immediately on drag release or after an
/// idle gap (`>= 100 ms`) and cancelling `BG_SRV_WAKE_KEY` when zero parked servers remain.
pub(crate) fn step_bg_server_cadence(
    state: &mut BgServerCadence,
    event: BgServerEvent,
) -> (bool, WakeEffect) {
    let BgServerEvent::Poll { now, throttle, dragging } = event else {
        let wake = if matches!(*state, BgServerCadence::Initial) {
            WakeEffect::None
        } else {
            *state = BgServerCadence::Initial;
            WakeEffect::Cancel
        };
        return (false, wake);
    };
    if !throttle {
        *state = if dragging {
            BgServerCadence::Dragging { last_polled_at: now }
        } else {
            BgServerCadence::Active { last_polled_at: now }
        };
        return (true, WakeEffect::Cancel);
    }
    match (*state, dragging) {
        (BgServerCadence::Dragging { .. }, false) => {
            *state = BgServerCadence::Active { last_polled_at: now };
            (true, WakeEffect::Cancel)
        }
        (BgServerCadence::Dragging { last_polled_at } | BgServerCadence::Active { last_polled_at }, true)
            if now >= last_polled_at && (now - last_polled_at) + 1e-4 < DRAG_BG_INTERVAL_SECS =>
        {
            *state = BgServerCadence::Dragging { last_polled_at };
            (false, WakeEffect::At(last_polled_at + DRAG_BG_INTERVAL_SECS))
        }
        (_, true) => {
            *state = BgServerCadence::Dragging { last_polled_at: now };
            (true, WakeEffect::Cancel)
        }
        (BgServerCadence::Initial, false) => {
            *state = BgServerCadence::Active { last_polled_at: now };
            (true, WakeEffect::None)
        }
        (BgServerCadence::Active { last_polled_at }, false) => {
            if now >= last_polled_at && (now - last_polled_at) + 1e-4 < QUIET_BG_SRV_INTERVAL_SECS {
                (false, WakeEffect::At(last_polled_at + QUIET_BG_SRV_INTERVAL_SECS))
            } else {
                *state = BgServerCadence::Active { last_polled_at: now };
                (true, WakeEffect::Cancel)
            }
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
        | "line_comments.poll" | "files.reply_links" | "turn_errors.poll" | "copied.poll"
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

pub(crate) fn step_perf_poll_clock(
    state: &mut PerfPollClock,
    event: PerfPollEvent,
) -> PerfPollEffect {
    match event {
        PerfPollEvent::Reset => {
            let wake = match *state {
                PerfPollClock::WakeArmed { .. } => WakeEffect::Cancel,
                PerfPollClock::Unpolled | PerfPollClock::Polled { .. } => WakeEffect::None,
            };
            *state = PerfPollClock::Unpolled;
            PerfPollEffect::Done(wake)
        }
        PerfPollEvent::Completed { clock, activity_seq, wake_at } => {
            let wake = match *state {
                PerfPollClock::WakeArmed { .. } => WakeEffect::Cancel,
                PerfPollClock::Unpolled | PerfPollClock::Polled { .. } => WakeEffect::None,
            };
            let base_due = clock + PERF_POLL_CADENCE_SECS;
            let next_due_clock = match wake_at {
                Some(w) if w > clock + 1e-6 && w < base_due => w,
                _ => base_due,
            };
            *state = PerfPollClock::Polled {
                last_clock: clock,
                last_drawn_seq: activity_seq,
                next_due_clock,
            };
            PerfPollEffect::Done(wake)
        }
        PerfPollEvent::CheckDefer { clock, activity_seq, frozen, app_changed, trailing_armed } => {
            match *state {
                PerfPollClock::Unpolled => PerfPollEffect::Run,
                PerfPollClock::Polled { .. } if frozen => PerfPollEffect::Defer(WakeEffect::None),
                PerfPollClock::WakeArmed { .. } if frozen => {
                    *state = PerfPollClock::Polled {
                        last_clock: clock,
                        last_drawn_seq: activity_seq,
                        next_due_clock: clock,
                    };
                    PerfPollEffect::Defer(WakeEffect::Cancel)
                }
                PerfPollClock::Polled { last_clock, last_drawn_seq, next_due_clock } => {
                    if !(clock >= last_clock && clock + 1e-6 < next_due_clock) {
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
                    if !(clock >= last_clock && clock + 1e-6 < next_due_clock) {
                        PerfPollEffect::Run
                    } else {
                        PerfPollEffect::Defer(WakeEffect::None)
                    }
                }
            }
        }
    }
}
