//! Tab shortcut numbers (`1`..`9`) shown on tab avatars while holding the platform Mod key
//! (`packages/app/src/shell/titlebar/tab-hints-machine.ts`, #63089).

use std::cell::Cell;
use std::time::Duration;

use opencode_kernel::Slot;
use rune::time::Instant;
use rune::{Key, KeyEvent, Mods, PhysicalKeyCode, Tx};

use crate::App;
use crate::pickers::{Kind, PickerHost};

/// `TAB_HINTS_DELAY_MS` (`tab-hints-machine.ts:1`): hold Mod alone for 400 ms before showing.
pub const DELAY_SECS: f64 = 0.4;
/// Unique even ASCII `WakeKey` (`b"tab_hntp"`, LSB `0`) for the Mod-hold tab-hints delay.
const TAB_HINTS_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7461_625f_686e_7470);

/// `TabHintsState` (`tab-hints-machine.ts:4-7`), plus `Picked`: a ⌘-click picked a side tab
/// during this hold, so Mod reads as multi-select and the numbers stay away until it's released.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Idle { attempt: u64 },
    Pending { attempt: u64, due: f64 },
    Shown { attempt: u64 },
    Picked { attempt: u64 },
    /// The open model menu owns Mod+1..9 immediately, before the tab delay.
    Picker { attempt: u64 },
}

impl Default for Phase {
    fn default() -> Self {
        Self::Idle { attempt: 0 }
    }
}

impl Phase {
    pub fn is_shown(self) -> bool {
        matches!(self, Self::Shown { .. })
    }

    pub fn is_idle(self) -> bool {
        matches!(self, Self::Idle { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Mod,
    Digit,
    Other,
}

/// `TabHintsEvent` (`tab-hints-machine.ts:13-23`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    KeyDown { key: KeyKind, mod_held: bool, extra: bool },
    Modifiers { mod_held: bool, extra: bool },
    Tick { now: f64 },
    WindowLeft,
    Picker,
    /// A Mod-click toggled a side tab in the selection.
    Picked,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    None,
    WakeAfter(Duration),
    Redraw,
}

/// Explicit state machine matching `transitionTabHints` (`tab-hints-machine.ts:40-65`).
pub fn step(phase: &mut Phase, event: Event, now: f64) -> Effect {
    match event {
        Event::Picker => match *phase {
            Phase::Picker { .. } => Effect::None,
            Phase::Idle { attempt } | Phase::Pending { attempt, .. }
            | Phase::Shown { attempt } | Phase::Picked { attempt } => {
                *phase = Phase::Picker { attempt };
                Effect::Redraw
            }
        },
        Event::Tick { now } => match *phase {
            Phase::Pending { attempt, due } if now >= due => {
                *phase = Phase::Shown { attempt };
                Effect::Redraw
            }
            Phase::Pending { due, .. } => Effect::WakeAfter(Duration::from_secs_f64((due - now).max(0.001))),
            Phase::Idle { .. } | Phase::Shown { .. } | Phase::Picked { .. } | Phase::Picker { .. } => Effect::None,
        },
        Event::WindowLeft => reset(phase),
        Event::Picked => match *phase {
            Phase::Shown { attempt } => {
                *phase = Phase::Picked { attempt };
                Effect::Redraw
            }
            Phase::Idle { attempt } | Phase::Pending { attempt, .. } => {
                *phase = Phase::Picked { attempt };
                Effect::None
            }
            Phase::Picked { .. } | Phase::Picker { .. } => Effect::None,
        },
        Event::Modifiers { mod_held, extra } => {
            if !mod_held || extra {
                return reset(phase);
            }
            Effect::None
        }
        Event::KeyDown { key, mod_held, extra } => {
            if !mod_held || extra {
                return reset(phase);
            }
            match key {
                KeyKind::Mod => match *phase {
                    Phase::Idle { attempt } => {
                        *phase = Phase::Pending { attempt: attempt + 1, due: now + DELAY_SECS };
                        Effect::WakeAfter(Duration::from_secs_f64(DELAY_SECS))
                    }
                    Phase::Pending { .. } | Phase::Shown { .. } | Phase::Picked { .. } | Phase::Picker { .. } => Effect::None,
                },
                // Once shown, the numbers stay while digits pick tabs; any other shortcut, or a
                // digit pressed before the delay elapses, cancels them.
                KeyKind::Digit if matches!(*phase, Phase::Shown { .. }) => Effect::None,
                KeyKind::Digit | KeyKind::Other => reset(phase),
            }
        }
    }
}

fn reset(phase: &mut Phase) -> Effect {
    match *phase {
        Phase::Idle { .. } => Effect::None,
        Phase::Pending { attempt, .. } | Phase::Picked { attempt } => {
            *phase = Phase::Idle { attempt };
            Effect::None
        }
        Phase::Shown { attempt } | Phase::Picker { attempt } => {
            *phase = Phase::Idle { attempt };
            Effect::Redraw
        }
    }
}

/// Per-window slot holding the tab-hints state machine and last Mod state.
///
/// Uses interior `Cell`s so non-visual transitions (`Idle <-> Pending`) never dirty tracked
/// view readers; `slots.touch(&TAB_HINTS)` fires only when the visible shortcuts change.
#[derive(Default)]
pub struct TabHints {
    phase: Cell<Phase>,
    last_mod: Cell<bool>,
    /// Monotonic origin so the hold delay is measured from the live event time rather than the
    /// last drawn frame's clock after the window has been idle.
    origin: Cell<Option<Instant>>,
    /// Currently armed keyed wake `(target_due, due_clock)` (`NaN` when armed via relative fallback).
    armed_due: Cell<Option<(f64, f64)>>,
}

fn monotonic_now(hints: &TabHints) -> f64 {
    let now = Instant::now();
    let origin = match hints.origin.get() {
        Some(origin) => origin,
        None => {
            hints.origin.set(Some(now));
            now
        }
    };
    now.saturating_duration_since(origin).as_secs_f64()
}

pub(crate) static TAB_HINTS: Slot<TabHints> = Slot::new();

fn held(mods: Mods) -> (bool, bool) {
    let extra = if cfg!(target_os = "macos") {
        mods.shift || mods.alt || mods.ctrl
    } else if cfg!(target_arch = "wasm32") {
        mods.shift || mods.alt || (mods.ctrl && mods.logo)
    } else {
        mods.shift || mods.alt || mods.logo
    };
    (mods.cmd, extra)
}

fn classify_key(ev: &KeyEvent, tx: &Tx) -> KeyKind {
    if matches!(ev.key, Key::Modifier { .. }) {
        return KeyKind::Other;
    }
    let digit_phys = matches!(
        tx.physical_key(),
        Some(
            PhysicalKeyCode::Digit1
                | PhysicalKeyCode::Digit2
                | PhysicalKeyCode::Digit3
                | PhysicalKeyCode::Digit4
                | PhysicalKeyCode::Digit5
                | PhysicalKeyCode::Digit6
                | PhysicalKeyCode::Digit7
                | PhysicalKeyCode::Digit8
                | PhysicalKeyCode::Digit9
        )
    );
    let digit_key = matches!(&ev.key, Key::Command('1'..='9'))
        || matches!(&ev.key, Key::Text(t) if t.len() == 1 && matches!(t.as_bytes()[0], b'1'..=b'9'));
    if digit_phys || digit_key { KeyKind::Digit } else { KeyKind::Other }
}

fn pending_remaining(due: f64, now: f64) -> Duration {
    Duration::try_from_secs_f64((due - now).max(0.001))
        .unwrap_or_else(|_| Duration::from_secs_f64(DELAY_SECS))
}

fn sync_wake(hints: &TabHints, target: Option<(f64, Duration)>, tx: &mut Tx) {
    if let Some((due, remaining)) = target.filter(|(due, _)| due.is_finite()) {
        let clock = tx.clock();
        let due_clock = clock + remaining.as_secs_f64();
        if clock.is_finite() && due_clock.is_finite() {
            if hints.armed_due.get().is_some_and(|(armed_target, armed_clock)| {
                armed_target.to_bits() == due.to_bits() && armed_clock > clock
            }) {
                return;
            }
            hints.armed_due.set(Some((due, due_clock)));
            tx.wake_at_key(TAB_HINTS_WAKE_KEY, due_clock);
        } else {
            hints.armed_due.set(Some((due, f64::NAN)));
            tx.wake_after_key(TAB_HINTS_WAKE_KEY, remaining);
        }
        return;
    }
    if hints.armed_due.take().is_some() {
        tx.cancel_wake(TAB_HINTS_WAKE_KEY);
    }
}

/// Syncs `TAB_HINTS_WAKE_KEY` for `phase` and runs `effect`, returning `true` when it asks for a
/// commit. Holding or releasing Mod, or leaving the window, snaps the shortcut keycaps at once
/// (`Tx::instant`); a key or paste that hides them leaves its own commit's motion alone.
fn apply_effect(
    hints: &TabHints,
    phase: Phase,
    effect: Effect,
    now: f64,
    tx: &mut Tx,
    redraw: impl FnOnce(&mut Tx),
) -> bool {
    let target = match phase {
        Phase::Pending { due, .. } => {
            let remaining = match effect {
                Effect::WakeAfter(after) => after,
                Effect::None | Effect::Redraw => pending_remaining(due, now),
            };
            Some((due, remaining))
        }
        Phase::Idle { .. } | Phase::Shown { .. } | Phase::Picked { .. } | Phase::Picker { .. } => None,
    };
    sync_wake(hints, target, tx);
    if effect == Effect::Redraw {
        redraw(tx);
        true
    } else {
        false
    }
}

pub(crate) fn picker_numbers(s: &App) -> bool {
    matches!(s.kernel.slots.get(&TAB_HINTS).phase.get(), Phase::Picker { .. })
}

/// Whether the tab strip should currently display `1`..`9` shortcut overlays (`tab-strip.tsx:697`).
/// Suppressed when focus is inside a non-terminal side panel because `Mod+1..9` picks side tabs
/// there, and while two or more side tabs are selected, when Mod is the multi-select key.
pub(crate) fn shown(s: &App) -> bool {
    if !s.kernel.slots.get(&TAB_HINTS).phase.get().is_shown()
        || crate::tabs::sections::state(s).selection.len() >= 2
    {
        return false;
    }
    let side = s.kernel.slots.get(&crate::panels::SIDE);
    !(side.focus.is_focused()
        && !s
            .pane_shown_tab(side.active_pane_focus)
            .is_some_and(|k| k.starts_with("terminal:")))
}

/// A Mod-click picked a side tab: the numbers hide for the rest of this hold.
pub(crate) fn picked(s: &mut App, tx: &mut Tx) {
    let slot = s.kernel.slots.untracked(&TAB_HINTS);
    let mut phase = slot.phase.get();
    let now = monotonic_now(slot);
    let effect = step(&mut phase, Event::Picked, now);
    slot.phase.set(phase);
    if effect == Effect::Redraw {
        s.kernel.slots.touch(&TAB_HINTS);
    }
    apply_effect(slot, phase, effect, now, tx, Tx::instant);
}

/// Shows or hides the numbers at once, as holding Mod does (`Sidebar/Project icons`).
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) fn force(s: &mut App, shown: bool) {
    let phase = if shown { Phase::Shown { attempt: 0 } } else { Phase::Idle { attempt: 0 } };
    s.kernel.slots.untracked(&TAB_HINTS).phase.set(phase);
    s.kernel.slots.touch(&TAB_HINTS);
}

/// Called from `App::on_modifiers`. Returns `true` only when visual hint visibility changed,
/// preserving `tx.live_only()` on quick Mod taps and unrelated modifier changes.
pub(crate) fn modifiers(s: &mut App, mods: Mods, tx: &mut Tx) -> bool {
    let (mod_held, extra) = held(mods);
    let slot = s.kernel.slots.untracked(&TAB_HINTS);
    let was_mod = slot.last_mod.replace(mod_held);
    let event = if mod_held && !extra && s.pickers().open() == Some(Kind::Model) && s.picker_uses_presets() {
        Event::Picker
    } else if !was_mod && mod_held && !extra {
        Event::KeyDown { key: KeyKind::Mod, mod_held, extra }
    } else {
        Event::Modifiers { mod_held, extra }
    };
    let mut phase = slot.phase.get();
    let now = monotonic_now(slot);
    let effect = step(&mut phase, event, now);
    slot.phase.set(phase);
    if effect == Effect::Redraw {
        s.kernel.slots.touch(&TAB_HINTS);
    }
    apply_effect(slot, phase, effect, now, tx, Tx::instant)
}

/// Called on key-down in shell, composer, and Home search. Zero cost while `Idle`.
pub(crate) fn key_down(s: &mut App, ev: &KeyEvent, tx: &mut Tx) {
    let slot = s.kernel.slots.untracked(&TAB_HINTS);
    let mut phase = slot.phase.get();
    if phase.is_idle() {
        return;
    }
    let (mod_held, extra) = held(ev.mods);
    let event = Event::KeyDown { key: classify_key(ev, tx), mod_held, extra };
    let now = monotonic_now(slot);
    let effect = step(&mut phase, event, now);
    slot.phase.set(phase);
    if effect == Effect::Redraw {
        s.kernel.slots.touch(&TAB_HINTS);
    }
    apply_effect(slot, phase, effect, now, tx, |_| {});
}

/// Cancels pending or shown hints (e.g. on paste or non-key shortcut activity). Zero cost while `Idle`.
pub(crate) fn cancel(s: &mut App, tx: &mut Tx) {
    let slot = s.kernel.slots.untracked(&TAB_HINTS);
    let mut phase = slot.phase.get();
    if phase.is_idle() {
        return;
    }
    let now = monotonic_now(slot);
    let effect = step(&mut phase, Event::WindowLeft, now);
    slot.phase.set(phase);
    if effect == Effect::Redraw {
        s.kernel.slots.touch(&TAB_HINTS);
    }
    apply_effect(slot, phase, effect, now, tx, |_| {});
}

/// Window blur or hide (`window.left` in `tab-hints-machine.ts`).
pub(crate) fn window_left(s: &mut App, tx: &mut Tx) {
    let slot = s.kernel.slots.untracked(&TAB_HINTS);
    slot.last_mod.set(false);
    let mut phase = slot.phase.get();
    if phase.is_idle() {
        return;
    }
    let now = monotonic_now(slot);
    let effect = step(&mut phase, Event::WindowLeft, now);
    slot.phase.set(phase);
    if effect == Effect::Redraw {
        s.kernel.slots.touch(&TAB_HINTS);
    }
    apply_effect(slot, phase, effect, now, tx, Tx::instant);
}

/// Per-frame poll (`stage::REACT_SHELL`). Zero cost unless `Pending`.
pub(crate) fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    let slot = s.kernel.slots.untracked(&TAB_HINTS);
    let mut phase = slot.phase.get();
    let Phase::Pending { due, .. } = phase else {
        sync_wake(slot, None, tx);
        return false;
    };
    let now = monotonic_now(slot);
    if now < due {
        sync_wake(slot, Some((due, pending_remaining(due, now))), tx);
        return false;
    }
    let effect = step(&mut phase, Event::Tick { now }, now);
    slot.phase.set(phase);
    if phase.is_shown() {
        s.kernel.slots.touch(&TAB_HINTS);
    }
    apply_effect(slot, phase, effect, now, tx, Tx::instant)
}
