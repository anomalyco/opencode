//! Explicit per-window poll cadence state machines (`PollCadence`, `SettingsGate`,
//! `BgServerCadence`) and per-system deferral bitmasks for [`crate::tick`].

#![forbid(unsafe_code)]

use rune::{Tracked, Tx, WakeKey};

use crate::App;

/// Maximum interval (seconds) between full background polls during active resize drags.
pub(crate) const DRAG_BG_INTERVAL_SECS: f64 = 0.10;
/// Maximum interval (seconds) between full system polls on quiet animation frames.
pub(crate) const QUIET_FULL_INTERVAL_SECS: f64 = 0.08;
/// Maximum interval (seconds) between parked background server swaps on quiet animation frames.
pub(crate) const QUIET_BG_SRV_INTERVAL_SECS: f64 = 0.10;
/// Trailing single-shot flush delay (seconds) armed when a same-clock follow-up defers work.
pub(crate) const SAME_FRAME_FLUSH_DELAY_SECS: f64 = 0.016;

pub(crate) const CADENCE_WAKE_KEY: WakeKey = WakeKey::new(0x5449_434B_504F_4C4C);
pub(crate) const BG_SRV_WAKE_KEY: WakeKey = WakeKey::new(0x4247_5352_5650_4F4C);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum PollMode {
    #[default]
    Full,
    Quiet,
    Drag,
    SameFrame,
}

/// Explicit gate tracking Settings open/close and in-flight Settings background work so
/// `Open -> Closed` flushes one cleanup pass, in-flight worktree deletes / server retries keep
/// polling, and steady-state idle closed ticks skip all `settings.*` systems even in `Full`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum SettingsGate {
    #[default]
    Closed,
    Open,
}

#[inline]
const fn step_settings_gate(prev: SettingsGate, active: bool) -> (SettingsGate, bool) {
    match (prev, active) {
        (_, true) => (SettingsGate::Open, false),
        (SettingsGate::Open, false) => (SettingsGate::Closed, false),
        (SettingsGate::Closed, false) => (SettingsGate::Closed, true),
    }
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
            Tracked::version(&s.gestures.tab_preview),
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
        settings: SettingsGate,
    },
    Dragging {
        last_full_at: f64,
        settings: SettingsGate,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct PollCadenceInput {
    pub(crate) now: f64,
    pub(crate) throttle: bool,
    pub(crate) dragging: bool,
    pub(crate) input_active: bool,
    pub(crate) settings_active: bool,
    pub(crate) stamp: QuietStamp,
}

#[derive(Clone, Copy)]
pub(crate) enum PollCadenceEvent {
    Begin(PollCadenceInput),
    Finished { now: f64, mode: PollMode, pre_stamp: QuietStamp, post_stamp: QuietStamp },
}

#[derive(Clone, Copy)]
pub(crate) struct PollCadenceDecision {
    pub(crate) mode: PollMode,
    pub(crate) skip_settings: bool,
    pub(crate) wake: WakeEffect,
}

pub(crate) fn step_poll_cadence(
    state: &mut PollCadence,
    event: PollCadenceEvent,
) -> PollCadenceDecision {
    match event {
        PollCadenceEvent::Finished { now, mode, pre_stamp, post_stamp } => {
            if mode == PollMode::Full {
                if let PollCadence::Active { last_full_at, last_poll_at, settings, .. } = *state {
                    *state = PollCadence::Active {
                        last_full_at,
                        last_poll_at,
                        last_full_stamp: post_stamp,
                        settings,
                    };
                }
                return PollCadenceDecision {
                    mode,
                    skip_settings: false,
                    wake: WakeEffect::None,
                };
            }
            let wake = if matches!(mode, PollMode::Quiet | PollMode::SameFrame)
                && post_stamp != pre_stamp
            {
                WakeEffect::At(now)
            } else {
                WakeEffect::None
            };
            PollCadenceDecision { mode, skip_settings: false, wake }
        }
        PollCadenceEvent::Begin(i) => step_poll_begin(state, i),
    }
}

fn step_poll_begin(state: &mut PollCadence, i: PollCadenceInput) -> PollCadenceDecision {
    let prev_settings = match *state {
        PollCadence::Initial => SettingsGate::Closed,
        PollCadence::Active { settings, .. } | PollCadence::Dragging { settings, .. } => settings,
    };
    let (settings, skip_settings) = step_settings_gate(prev_settings, i.settings_active);
    if !i.throttle {
        *state = if i.dragging {
            PollCadence::Dragging { last_full_at: i.now, settings }
        } else {
            PollCadence::Active {
                last_full_at: i.now,
                last_poll_at: i.now,
                last_full_stamp: i.stamp,
                settings,
            }
        };
        return PollCadenceDecision {
            mode: PollMode::Full,
            skip_settings,
            wake: WakeEffect::Cancel,
        };
    }
    match (*state, i.dragging) {
        (PollCadence::Dragging { .. }, false) => {
            *state = PollCadence::Active {
                last_full_at: i.now,
                last_poll_at: i.now,
                last_full_stamp: i.stamp,
                settings,
            };
            PollCadenceDecision { mode: PollMode::Full, skip_settings, wake: WakeEffect::Cancel }
        }
        (
            PollCadence::Dragging { last_full_at, .. } | PollCadence::Active { last_full_at, .. },
            true,
        ) if i.now >= last_full_at && (i.now - last_full_at) + 1e-4 < DRAG_BG_INTERVAL_SECS => {
            *state = PollCadence::Dragging { last_full_at, settings };
            PollCadenceDecision {
                mode: PollMode::Drag,
                skip_settings,
                wake: WakeEffect::At(last_full_at + DRAG_BG_INTERVAL_SECS),
            }
        }
        (_, true) => {
            *state = PollCadence::Dragging { last_full_at: i.now, settings };
            PollCadenceDecision { mode: PollMode::Full, skip_settings, wake: WakeEffect::Cancel }
        }
        (PollCadence::Initial, false) => {
            *state = PollCadence::Active {
                last_full_at: i.now,
                last_poll_at: i.now,
                last_full_stamp: i.stamp,
                settings,
            };
            PollCadenceDecision { mode: PollMode::Full, skip_settings, wake: WakeEffect::None }
        }
        (PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, .. }, false) => {
            let quiet_state = !i.input_active && i.stamp == last_full_stamp;
            if quiet_state && i.now.to_bits() == last_poll_at.to_bits() {
                *state =
                    PollCadence::Active { last_full_at, last_poll_at, last_full_stamp, settings };
                let due =
                    (last_full_at + QUIET_FULL_INTERVAL_SECS).max(i.now + SAME_FRAME_FLUSH_DELAY_SECS);
                PollCadenceDecision {
                    mode: PollMode::SameFrame,
                    skip_settings,
                    wake: WakeEffect::At(due),
                }
            } else if quiet_state
                && i.now >= last_full_at
                && (i.now - last_full_at) + 1e-4 < QUIET_FULL_INTERVAL_SECS
            {
                *state = PollCadence::Active {
                    last_full_at,
                    last_poll_at: i.now,
                    last_full_stamp,
                    settings,
                };
                PollCadenceDecision {
                    mode: PollMode::Quiet,
                    skip_settings,
                    wake: WakeEffect::At(last_full_at + QUIET_FULL_INTERVAL_SECS),
                }
            } else {
                *state = PollCadence::Active {
                    last_full_at: i.now,
                    last_poll_at: i.now,
                    last_full_stamp: i.stamp,
                    settings,
                };
                PollCadenceDecision {
                    mode: PollMode::Full,
                    skip_settings,
                    wake: WakeEffect::Cancel,
                }
            }
        }
    }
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
    Poll { now: f64, throttle: bool, dragging: bool, mode: PollMode },
    Empty,
}

pub(crate) fn step_bg_server_cadence(
    state: &mut BgServerCadence,
    event: BgServerEvent,
) -> (bool, WakeEffect) {
    let BgServerEvent::Poll { now, throttle, dragging, mode } = event else {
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
            if now.to_bits() == last_polled_at.to_bits() && mode != PollMode::Full {
                (false, WakeEffect::At(now + SAME_FRAME_FLUSH_DELAY_SECS))
            } else if mode == PollMode::Quiet
                && now >= last_polled_at
                && (now - last_polled_at) + 1e-4 < QUIET_BG_SRV_INTERVAL_SECS
            {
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

const SKIP_SAME_FRAME: u8 = 1 << 0;
const SKIP_SETTINGS_CLOSED: u8 = 1 << 1;
const SKIP_QUIET: u8 = 1 << 2;
const SKIP_DRAG: u8 = 1 << 3;

#[inline]
pub(crate) const fn skip_mask_for(mode: PollMode, skip_settings: bool) -> u8 {
    let settings = if skip_settings { SKIP_SETTINGS_CLOSED } else { 0 };
    match mode {
        PollMode::Full => settings,
        PollMode::SameFrame => SKIP_SAME_FRAME | settings,
        PollMode::Quiet => SKIP_SAME_FRAME | SKIP_QUIET | settings,
        PollMode::Drag => SKIP_SAME_FRAME | SKIP_QUIET | SKIP_DRAG | settings,
    }
}

/// Per-system deferral bitmasks evaluated once per resolved schedule into `SkipPlan`.
/// Interactive typeahead pickers, agent RPC/MCP executors, and frame-stepped animations stay live
/// during `Quiet` (each has an O(1) idle fast path), while purely periodic/background systems
/// defer cleanly to the 80 ms `Full` cadence.
pub(crate) fn system_skip_flags(name: &'static str) -> u8 {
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
        | "settings.projects" => SKIP_SETTINGS_CLOSED,
        "restore.persist" | "session_menu.unread" | "session_menu.preferences"
        | "restore.places" | "restore.undo" | "appearance.icons" | "speech.poll"
        | "notifications.poll" | "deep_links.drain" | "flags.poll" | "quote.poll"
        | "line_comments.poll" | "files.reply_links" | "turn_errors.poll" | "copied.poll"
        | "diagram.poll" | "background.poll" | "location_missing.poll"
        | "session_menu.poll_rename" | "session_menu.poll_delete" | "turn_diffs.poll"
        | "review.poll" | "plugin_host.inspector.poll" | "tab_hints.poll" | "tab_preview.poll"
        | "sidebar-sections.poll" | "new_navigation.poll" | "inbox_model.poll"
        | "session_status.poll" => SKIP_QUIET,
        "dictation.poll" | "files.poll" | "switcher.poll" | "mentions.poll"
        | "workspace_tools.home_search" | "workspace_tools.branch_picker" | "find.poll"
        | "project_switcher.poll" | "browser_rpc.poll" | "egg.poll" | "history.message_nav"
        | "model_picker.hover" => SKIP_DRAG,
        _ => 0,
    }
}

/// Explicit same-clock short-circuit state for [`crate::shell::perf::poll`].
#[derive(Clone, Copy, Default)]
pub(crate) enum PerfPollClock {
    #[default]
    Unpolled,
    Polled { last_clock_bits: u64, last_drawn_seq: u64 },
}

impl PerfPollClock {
    #[inline]
    pub(crate) fn matches_same_clock(self, clock: f64, drawn_seq: u64) -> bool {
        matches!(
            self,
            Self::Polled { last_clock_bits, last_drawn_seq }
                if last_clock_bits == clock.to_bits() && last_drawn_seq == drawn_seq
        )
    }
}
