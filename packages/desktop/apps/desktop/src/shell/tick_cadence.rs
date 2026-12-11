//! Explicit per-window poll cadence state machines (`PollCadence`, `Gate`, `IdleGates`,
//! `BgServerCadence`, `PerfPollClock`) and per-system deferral bitmasks for [`crate::tick`].

#![forbid(unsafe_code)]

mod background;
mod inputs;
mod perf;

pub(crate) use background::*;
pub(crate) use inputs::{
    QuietStamp, SlashPollStamp, capture_idle_activity, capture_quiet_stamp, capture_slash_stamp,
    files_has_pending_work,
};
pub(crate) use perf::{PerfPollClock, PerfPollEffect, PerfPollEvent, step_perf_poll_clock};

use rune::{Tx, WakeKey};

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
        | "export_logs.poll" | "install_cli.poll"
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
