//! How a shut [Update pill](super) asks for a look: a faint ring leaves the circle and fades.
//! Nothing moves the arrow, and nothing plays while the pill is open, busy, or under Reduce Motion.
//!
//! A ready update plays three cycles paced at 30 Hz and then unmounts its loop at rest (0 Hz).
//! If the window regains focus after at least an hour away, it plays three cycles again unless the
//! user has already hovered or pressed the pill for that update. A newer update version arms fresh.

use std::cell::{Cell, RefCell};

use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Beat, Color, Easing, El, Sequence, Tx, el};

use crate::App;

/// Kernel slot holding per-window pill attention lifecycle state (zero fields on `struct App`).
pub(crate) static PILL_ATTENTION: opencode_kernel::Slot<AttentionRuntime> =
    opencode_kernel::Slot::new();

/// Unique even ASCII `WakeKey` (`b"pill_atp"`, LSB `0`) for titlebar pill attention bursts.
const PILL_ATTENTION_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7069_6c6c_5f61_7470);

/// Sample cadence for ambient Update pill loops so they never spin at 120 Hz.
const AMBIENT_FPS: f32 = 30.0;
/// Number of cycles played per burst ("3× then rest").
const BURST_CYCLES: u32 = 3;
/// Minimum unfocused duration before refocusing replays a 3-cycle burst (`1 hour`).
const AWAY_REPLAY_SECS: f64 = 3600.0;
const AWAY_REPLAY_MS: i64 = 3_600_000;

/// Identifies a distinct update offer so dismissing one version stays quiet until a new one arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Identity {
    Version(String),
    Text { label: String, title: Option<String> },
}

/// Explicit window focus state machine tracking how long the window has been unfocused.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum WindowFocus {
    #[default]
    Focused,
    Away { clock: f64, wall_ms: Option<i64> },
}

enum FocusEvent {
    Blurred { clock: f64, wall_ms: Option<i64> },
    Focused { clock: f64, wall_ms: Option<i64> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusEffect {
    None,
    ReplayAfterAway,
}

fn step_focus(state: &mut WindowFocus, event: FocusEvent) -> FocusEffect {
    match (*state, event) {
        (WindowFocus::Focused, FocusEvent::Blurred { clock, wall_ms }) => {
            *state = WindowFocus::Away { clock, wall_ms };
            FocusEffect::None
        }
        (WindowFocus::Away { .. }, FocusEvent::Blurred { .. })
        | (WindowFocus::Focused, FocusEvent::Focused { .. }) => FocusEffect::None,
        (
            WindowFocus::Away { clock: left_clock, wall_ms: left_wall },
            FocusEvent::Focused { clock, wall_ms },
        ) => {
            *state = WindowFocus::Focused;
            let clock_away = clock - left_clock >= AWAY_REPLAY_SECS;
            let wall_away = left_wall
                .zip(wall_ms)
                .is_some_and(|(then, now)| now.saturating_sub(then) >= AWAY_REPLAY_MS);
            if clock_away || wall_away { FocusEffect::ReplayAfterAway } else { FocusEffect::None }
        }
    }
}

/// Explicit attention lifecycle for one titlebar pill ("3× then rest").
#[derive(Clone, Debug, Default, PartialEq)]
enum PillState {
    #[default]
    Unarmed,
    /// Playing a 3-cycle `burst` until monotonic `due_clock` on `tx.clock()`.
    Playing { identity: Identity, burst: u64, due_clock: f64 },
    /// Resting at 0 Hz after 3 cycles finished; refocusing after >= 1h away starts `burst + 1`.
    Resting { identity: Identity, burst: u64 },
    /// Hovered or pressed before any render deposited `Identity`; binds on first observation.
    DismissedPending { burst: u64 },
    /// Hovered or pressed for `identity`: quiet for good until `identity` changes.
    Dismissed { identity: Identity, burst: u64 },
}

impl PillState {
    const fn next_burst(&self) -> u64 {
        match self {
            Self::Unarmed => 0,
            Self::Playing { burst, .. }
            | Self::Resting { burst, .. }
            | Self::DismissedPending { burst }
            | Self::Dismissed { burst, .. } => burst.wrapping_add(1),
        }
    }

    const fn is_playing(&self) -> bool {
        matches!(self, Self::Playing { .. })
    }
}

enum PillEvent {
    Observed { identity: Identity, started_clock: f64, clock: f64, scale: f64 },
    Sync { clock: f64 },
    ReplayAfterAway { clock: f64, scale: f64 },
    Interacted { known_identity: Option<Identity> },
    #[cfg(feature = "stories")]
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PillEffect {
    None,
    Armed { wake_due_clock: f64 },
    Changed { wake_due_clock: Option<f64> },
}

fn arm_or_rest(
    state: &mut PillState,
    identity: Identity,
    burst: u64,
    started_clock: f64,
    now_clock: f64,
    scale: f64,
) -> PillEffect {
    let due_clock = started_clock + RING_PERIOD * f64::from(BURST_CYCLES) / scale;
    if now_clock + 1e-6 >= due_clock {
        *state = PillState::Resting { identity, burst };
        PillEffect::Changed { wake_due_clock: None }
    } else {
        *state = PillState::Playing { identity, burst, due_clock };
        PillEffect::Changed { wake_due_clock: Some(due_clock) }
    }
}

fn step_pill(state: &mut PillState, event: PillEvent) -> PillEffect {
    match event {
        #[cfg(feature = "stories")]
        PillEvent::Reset => {
            if matches!(state, PillState::Unarmed) {
                PillEffect::None
            } else {
                *state = PillState::Unarmed;
                PillEffect::Changed { wake_due_clock: None }
            }
        }
        PillEvent::Interacted { known_identity } => match state {
            PillState::DismissedPending { burst } => {
                if let Some(identity) = known_identity {
                    *state = PillState::Dismissed { identity, burst: *burst };
                }
                PillEffect::None
            }
            PillState::Dismissed { identity, burst } => match known_identity {
                Some(id) if id != *identity => {
                    *state = PillState::Dismissed { identity: id, burst: burst.wrapping_add(1) };
                    PillEffect::Changed { wake_due_clock: None }
                }
                _ => PillEffect::None,
            },
            PillState::Playing { identity, burst, .. } | PillState::Resting { identity, burst } => {
                let id = known_identity.unwrap_or_else(|| identity.clone());
                *state = PillState::Dismissed { identity: id, burst: *burst };
                PillEffect::Changed { wake_due_clock: None }
            }
            PillState::Unarmed => {
                *state = match known_identity {
                    Some(identity) => PillState::Dismissed { identity, burst: 0 },
                    None => PillState::DismissedPending { burst: 0 },
                };
                PillEffect::Changed { wake_due_clock: None }
            }
        },
        PillEvent::Observed { identity, started_clock, clock, scale } => match state {
            PillState::Playing { identity: cur, burst, due_clock } if *cur == identity => {
                if clock + 1e-6 >= *due_clock {
                    *state = PillState::Resting { identity, burst: *burst };
                    PillEffect::Changed { wake_due_clock: None }
                } else {
                    PillEffect::Armed { wake_due_clock: *due_clock }
                }
            }
            PillState::Resting { identity: cur, .. }
            | PillState::Dismissed { identity: cur, .. }
                if *cur == identity =>
            {
                PillEffect::None
            }
            PillState::DismissedPending { burst } => {
                *state = PillState::Dismissed { identity, burst: *burst };
                PillEffect::None
            }
            _ => arm_or_rest(state, identity, state.next_burst(), started_clock, clock, scale),
        },
        PillEvent::ReplayAfterAway { clock, scale } => match state {
            PillState::Unarmed
            | PillState::DismissedPending { .. }
            | PillState::Dismissed { .. } => PillEffect::None,
            PillState::Playing { identity, burst, .. } | PillState::Resting { identity, burst } => {
                let (id, next_b) = (identity.clone(), burst.wrapping_add(1));
                arm_or_rest(state, id, next_b, clock, clock, scale)
            }
        },
        PillEvent::Sync { clock } => {
            if let PillState::Playing { identity, burst, due_clock } = state {
                if clock + 1e-6 >= *due_clock {
                    *state = PillState::Resting { identity: identity.clone(), burst: *burst };
                    PillEffect::Changed { wake_due_clock: None }
                } else {
                    PillEffect::Armed { wake_due_clock: *due_clock }
                }
            } else {
                PillEffect::None
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct AttentionRuntime {
    pills: Vec<(&'static str, PillState)>,
    focus: Cell<WindowFocus>,
    version: u64,
    known: RefCell<Vec<(&'static str, Identity)>>,
    observed: RefCell<Vec<(&'static str, Identity, f64)>>,
    /// Earliest playing-burst deadline currently armed under [`PILL_ATTENTION_WAKE_KEY`].
    armed_wake: Cell<Option<f64>>,
}

fn entry_get<'a, V>(entries: &'a [(&'static str, V)], key: &str) -> Option<&'a V> {
    entries.iter().find_map(|(k, v)| (*k == key).then_some(v))
}

fn entry_set(entries: &mut Vec<(&'static str, Identity)>, key: &'static str, value: Identity) {
    if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| *k == key) {
        *slot = value;
    } else {
        entries.push((key, value));
    }
}

fn pill_or_default<'a>(
    pills: &'a mut Vec<(&'static str, PillState)>,
    key: &'static str,
) -> &'a mut PillState {
    if let Some(pos) = pills.iter().position(|(k, _)| *k == key) {
        return &mut pills[pos].1;
    }
    let pos = pills.len();
    pills.push((key, PillState::default()));
    &mut pills[pos].1
}

fn sync_wake(armed: &Cell<Option<f64>>, due: Option<f64>, tx: &mut Tx) {
    if let Some(at) = due.filter(|d| d.is_finite()) {
        let clock = tx.clock();
        if armed.get().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) {
            return;
        }
        armed.set(Some(at));
        tx.wake_at_key(PILL_ATTENTION_WAKE_KEY, at);
        return;
    }
    if armed.take().is_some() {
        tx.cancel_wake(PILL_ATTENTION_WAKE_KEY);
    }
}

fn time_scale(app: &App) -> f64 {
    f64::from(crate::knobs::time_scale(app)).max(1e-3)
}

fn collect_effect(fx: PillEffect, changed: &mut bool, earliest_due: &mut Option<f64>) {
    match fx {
        PillEffect::Changed { wake_due_clock } => {
            *changed = true;
            if let Some(due) = wake_due_clock {
                *earliest_due = Some(earliest_due.map_or(due, |cur| cur.min(due)));
            }
        }
        PillEffect::Armed { wake_due_clock } => {
            *earliest_due = Some(earliest_due.map_or(wake_due_clock, |cur| cur.min(wake_due_clock)));
        }
        PillEffect::None => {}
    }
}

/// Untracked stamp hashed into titlebar and sidebar surface region inputs.
pub(crate) fn attention_version(app: &App) -> u64 {
    app.kernel.slots.untracked(&PILL_ATTENTION).version
}

/// Steps window focus transitions so returning after >= 1 hour away replays an unseen 3× cue.
/// Returns `true` when tracked pill attention state mutated; callers without other tracked writes
/// mark `tx.live_only()` on no-op transitions.
pub fn on_window_focus(app: &mut App, focused: bool, tx: &mut Tx) -> bool {
    let wall_ms = app.live().then(crate::wall_ms);
    let clock = tx.clock();
    let effect = {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        let mut focus = rt.focus.get();
        let ev = if focused {
            FocusEvent::Focused { clock, wall_ms }
        } else {
            FocusEvent::Blurred { clock, wall_ms }
        };
        let fx = step_focus(&mut focus, ev);
        rt.focus.set(focus);
        if fx == FocusEffect::ReplayAfterAway
            && rt.pills.is_empty()
            && rt.observed.borrow().is_empty()
        {
            sync_wake(&rt.armed_wake, None, tx);
            return false;
        }
        fx
    };
    if effect != FocusEffect::ReplayAfterAway {
        return false;
    }
    let scale = time_scale(app);
    let pending = {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        let has_obs = !rt.observed.borrow().is_empty();
        if has_obs { std::mem::take(&mut *rt.observed.borrow_mut()) } else { Vec::new() }
    };
    let mut changed = false;
    if !pending.is_empty() {
        let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
        let mut obs_due = None;
        for (key, identity, started_clock) in pending {
            let state = pill_or_default(&mut rt.pills, key);
            let fx = step_pill(
                state,
                PillEvent::Observed { identity, started_clock, clock, scale },
            );
            collect_effect(fx, &mut changed, &mut obs_due);
        }
    }
    let can_replay = app
        .kernel
        .slots
        .untracked(&PILL_ATTENTION)
        .pills
        .iter()
        .any(|(_, st)| matches!(st, PillState::Playing { .. } | PillState::Resting { .. }));
    let mut earliest_due = None;
    if can_replay {
        let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
        for (_, state) in &mut rt.pills {
            let fx = step_pill(state, PillEvent::ReplayAfterAway { clock, scale });
            collect_effect(fx, &mut changed, &mut earliest_due);
        }
    }
    if changed {
        let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
        rt.version = rt.version.wrapping_add(1);
    }
    sync_wake(&app.kernel.slots.untracked(&PILL_ATTENTION).armed_wake, earliest_due, tx);
    changed
}

/// Marks `key` as hovered or pressed for its current update so it never pulses again for it.
pub(crate) fn interact(app: &mut App, key: &'static str) -> bool {
    let known_identity = {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        let known = rt.known.borrow();
        let cur_known = entry_get(&known, key);
        let already_dismissed = match entry_get(&rt.pills, key) {
            Some(PillState::DismissedPending { .. }) => cur_known.is_none(),
            Some(PillState::Dismissed { identity, .. }) => cur_known.is_none_or(|id| id == identity),
            _ => false,
        };
        if already_dismissed {
            return false;
        }
        cur_known.cloned()
    };
    let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
    let state = pill_or_default(&mut rt.pills, key);
    let changed = matches!(
        step_pill(state, PillEvent::Interacted { known_identity }),
        PillEffect::Changed { .. }
    );
    if changed {
        rt.version = rt.version.wrapping_add(1);
    }
    changed
}

/// Resets attention state for storybook `Replay` (`R`).
#[cfg(feature = "stories")]
pub fn reset(app: &mut App) {
    let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
    rt.known.borrow_mut().clear();
    rt.observed.borrow_mut().clear();
    for (_, state) in &mut rt.pills {
        let _ = step_pill(state, PillEvent::Reset);
    }
    rt.pills.clear();
    rt.version = rt.version.wrapping_add(1);
}

/// Drops attention entries owned by `plugin` on plugin stop or reload.
pub(crate) fn clear_plugin(app: &mut App, plugin: &str) {
    let has_any = {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        rt.known.borrow_mut().retain(|(k, _)| !super::key_owned_by(k, plugin));
        rt.observed.borrow_mut().retain(|(k, _, _)| !super::key_owned_by(k, plugin));
        rt.pills.iter().any(|(k, _)| super::key_owned_by(k, plugin))
    };
    if has_any {
        let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
        rt.pills.retain(|(k, _)| !super::key_owned_by(k, plugin));
        rt.version = rt.version.wrapping_add(1);
    }
}

/// Steps active 3-cycle attention bursts and drains new update observations.
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let clock = tx.clock();
    let pending = {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        let has_obs = !rt.observed.borrow().is_empty();
        let has_playing = rt.pills.iter().any(|(_, st)| st.is_playing());
        if !has_obs && !has_playing {
            sync_wake(&rt.armed_wake, None, tx);
            return false;
        }
        if has_obs { std::mem::take(&mut *rt.observed.borrow_mut()) } else { Vec::new() }
    };
    if pending.is_empty() {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        let expired = rt
            .pills
            .iter()
            .any(|(_, st)| matches!(st, PillState::Playing { due_clock, .. } if clock + 1e-6 >= *due_clock));
        if !expired {
            let earliest = rt
                .pills
                .iter()
                .filter_map(|(_, st)| match st {
                    PillState::Playing { due_clock, .. } => Some(*due_clock),
                    _ => None,
                })
                .reduce(f64::min);
            sync_wake(&rt.armed_wake, earliest, tx);
            return false;
        }
    }

    let scale = time_scale(app);
    let (mut changed, mut earliest_due) = (false, None);
    {
        let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
        let mut stepped_keys: Vec<&'static str> = Vec::with_capacity(pending.len());
        for (key, identity, started_clock) in pending {
            stepped_keys.push(key);
            let state = pill_or_default(&mut rt.pills, key);
            let fx = step_pill(
                state,
                PillEvent::Observed { identity, started_clock, clock, scale },
            );
            collect_effect(fx, &mut changed, &mut earliest_due);
        }
        for (key, state) in &mut rt.pills {
            if !stepped_keys.contains(key) {
                let fx = step_pill(state, PillEvent::Sync { clock });
                collect_effect(fx, &mut changed, &mut earliest_due);
            }
        }
        if changed {
            rt.version = rt.version.wrapping_add(1);
        }
    }
    sync_wake(&app.kernel.slots.untracked(&PILL_ATTENTION).armed_wake, earliest_due, tx);
    changed
}

/// The ring: starts under the pill, hidden, and only shows as it grows out past the circle to
/// 1.4×, fading as it goes; then a rest, 2.4 s a round (7.2 s for three cycles).
const RING_PERIOD: f64 = 2.4;
const RING_3X: &[Beat] = &[
    Beat::new(0.0).opacity(0.6).scale(1.0),
    Beat::new(1.5).opacity(0.0).scale(1.4).easing(Easing::EASE_OUT),
    Beat::new(2.399).opacity(0.0).scale(1.0),
    Beat::new(2.4).opacity(0.6).scale(1.0),
    Beat::new(3.9).opacity(0.0).scale(1.4).easing(Easing::EASE_OUT),
    Beat::new(4.799).opacity(0.0).scale(1.0),
    Beat::new(4.8).opacity(0.6).scale(1.0),
    Beat::new(6.3).opacity(0.0).scale(1.4).easing(Easing::EASE_OUT),
    Beat::new(7.2).opacity(0.0).scale(1.4),
];

/// What one pill plays now: nothing (`None`) while open, busy, rested, dismissed, or under Reduce
/// Motion; otherwise its active 3× ring burst index.
#[derive(Clone, Copy)]
pub struct Cue(Option<u64>);

impl Cue {
    pub fn for_pill(app: &App, key: &'static str, identity: Identity, open: bool, busy: bool) -> Self {
        let rt = app.kernel.slots.get(&PILL_ATTENTION);
        let mut wake = false;
        if !busy {
            entry_set(&mut rt.known.borrow_mut(), key, identity.clone());
            let settled = matches!(
                entry_get(&rt.pills, key),
                Some(
                    PillState::Playing { identity: cur, .. }
                    | PillState::Resting { identity: cur, .. }
                    | PillState::Dismissed { identity: cur, .. }
                ) if *cur == identity
            );
            if !settled {
                let started_clock = *app.clock;
                let mut obs = rt.observed.borrow_mut();
                if let Some(slot) = obs.iter_mut().find(|(k, _, _)| *k == key) {
                    if slot.1 != identity {
                        slot.1 = identity.clone();
                        slot.2 = started_clock;
                        wake = true;
                    }
                } else {
                    obs.push((key, identity.clone(), started_clock));
                    wake = true;
                }
            }
        }
        if wake && let Some(w) = rune::Tracked::untracked(&app.waker).as_ref() {
            w();
        }
        if open || busy || *app.appearance_state.reduced_motion {
            return Self(None);
        }
        let active_burst = match entry_get(&rt.pills, key) {
            None | Some(PillState::Unarmed) => Some(0),
            Some(PillState::Playing { identity: cur, burst, .. }) if *cur == identity => Some(*burst),
            Some(PillState::Resting { identity: cur, .. } | PillState::Dismissed { identity: cur, .. })
                if *cur == identity =>
            {
                None
            }
            Some(PillState::DismissedPending { .. }) => None,
            Some(prev) => Some(prev.next_burst()),
        };
        Self(active_burst)
    }

    /// The ring, painted under the pill (an absolute sibling otherwise paints over it), so it only
    /// shows once it grows past the circle.
    pub fn ring(self, side: f32, ink: Color) -> Option<El> {
        let burst = self.0?;
        let seq = Sequence::new(RING_3X).fps(AMBIENT_FPS);
        let mut key_buf = [0u8; 20];
        let mut key_at = key_buf.len();
        let mut n = burst;
        loop {
            key_at -= 1;
            key_buf[key_at] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        let burst_digits = std::str::from_utf8(&key_buf[key_at..]).unwrap_or("0");
        Some(
            with_prefixed_key("attention-ring-", burst_digits, |k| el().key(k))
                .absolute(0.0, 0.0)
                .size(side, side)
                .radius(side / 2.0)
                .border(1.5, ink)
                .sequence(seq)
                .paint_order(-1)
                .inert()
                .a11y_hidden(),
        )
    }
}

/// `group` with `ring` behind it, anchored to the glyph's end (`start` in the sidebar, `end` in
/// the titlebar; `Flow::Rtl` mirrors both) so a fading ring stays centred on the arrow while the
/// pill widens. The wrapper stays mounted with or without a ring, using a non-colliding key prefix
/// (`titlebar-pill-halo-`, never `plugin-titlebar-`), so unmounting a finished burst never remounts
/// the pill.
pub fn halo(key: &str, side: f32, vertical: bool, ring: Option<El>, group: El) -> El {
    let slot = with_prefixed_key("titlebar-pill-ring-", key, |k| el().key(k)).size(side, side).children(ring);
    let track = with_prefixed_key("titlebar-pill-ring-track-", key, |k| rune::row().key(k))
        .absolute(0.0, 0.0)
        .w_full()
        .h(side)
        .paint_order(-1)
        .inert()
        .a11y_hidden();
    let track = if vertical { track } else { track.justify_end() }.child(slot);
    with_prefixed_key("titlebar-pill-halo-", key, |k| el().key(k)).h(side).min_w(side).child(track).child(group)
}
