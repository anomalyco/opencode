//! How a shut [Update pill](super) asks for a look (`Update pill › Attention` and `Repeat` in ⌘⇧K):
//! a faint ring that leaves the circle and fades (the default), a slow breath of its fill, a light
//! sweeping across it, or nothing. None of them moves the arrow, and nothing plays while the pill
//! is open, busy, or under Reduce Motion.
//!
//! By default (`Repeat = 3× then rest`), a ready update plays three cycles paced at 30 Hz and then
//! unmounts its loop at rest (0 Hz). If the window regains focus after at least an hour away, it
//! plays three cycles again unless the user has already hovered or pressed the pill for that
//! update. A newer update version arms fresh.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use rune::{Beat, Color, Easing, El, LoopSpec, Sequence, Tx, el};
use rune_knobs::Knob;

use crate::App;
use crate::palette::Pal;

pub const ATTENTION: Knob = Knob::choice(
    "Update pill attention",
    &["Soft ring pulse", "Breathing glow", "Single shimmer", "Static"],
    0,
)
.label("Attention")
.about("How the shut pill asks for a look")
.hints(&[
    "A faint ring leaves the circle every 2.4 s",
    "The fill brightens and dims slowly",
    "A light sweeps across every few seconds",
    "No motion",
]);

pub const REPEAT: Knob = Knob::choice("Update pill repeat", &["3× then rest", "Forever"], 0)
    .label("Repeat")
    .about("How long the attention cue plays")
    .hints(&[
        "Play three cycles, then rest; replay after 1h away",
        "Keep playing while the pill is shut",
    ]);

/// Kernel slot holding per-window pill attention lifecycle state (zero fields on `struct App`).
pub(crate) static PILL_ATTENTION: opencode_kernel::Slot<AttentionRuntime> =
    opencode_kernel::Slot::new();

/// Sample cadence for ambient Update pill loops so they never spin at 120 Hz.
const AMBIENT_FPS: f32 = 30.0;
/// Number of cycles played per burst under `Repeat = 3× then rest`.
const BURST_CYCLES: u32 = 3;
/// Minimum unfocused duration before refocusing replays a 3-cycle burst (`1 hour`).
const AWAY_REPLAY_SECS: f64 = 3600.0;
const AWAY_REPLAY_MS: i64 = 3_600_000;

/// The [`ATTENTION`] choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Ring,
    Glow,
    Shimmer,
    Static,
}

impl Style {
    pub fn of(knob: f32) -> Self {
        match knob.round() as i32 {
            1 => Self::Glow,
            2 => Self::Shimmer,
            3 => Self::Static,
            _ => Self::Ring,
        }
    }

    const fn period(self) -> Option<f64> {
        match self {
            Self::Ring => Some(RING_PERIOD),
            Self::Glow => Some(BREATH),
            Self::Shimmer => Some(SWEEP),
            Self::Static => None,
        }
    }
}

/// The [`REPEAT`] choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    ThreeTimes,
    Forever,
}

impl Repeat {
    pub fn of(knob: f32) -> Self {
        if knob.round() as i32 == 1 { Self::Forever } else { Self::ThreeTimes }
    }
}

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

/// Explicit attention lifecycle for one titlebar pill (`Repeat::ThreeTimes`).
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
    Observed { identity: Identity, period: Option<f64>, repeat: Repeat, started_clock: f64, clock: f64, scale: f64 },
    Sync { period: Option<f64>, repeat: Repeat, knob_rearm: bool, in_story: bool, clock: f64, scale: f64 },
    ReplayAfterAway { period: Option<f64>, repeat: Repeat, clock: f64, scale: f64 },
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

#[allow(clippy::too_many_arguments)]
fn arm_or_rest(
    state: &mut PillState,
    identity: Identity,
    burst: u64,
    repeat: Repeat,
    period: Option<f64>,
    started_clock: f64,
    now_clock: f64,
    scale: f64,
) -> PillEffect {
    match (repeat, period) {
        (Repeat::ThreeTimes, Some(p)) => {
            let due_clock = started_clock + p * f64::from(BURST_CYCLES) / scale;
            if now_clock + 1e-6 >= due_clock {
                *state = PillState::Resting { identity, burst };
                PillEffect::Changed { wake_due_clock: None }
            } else {
                *state = PillState::Playing { identity, burst, due_clock };
                PillEffect::Changed { wake_due_clock: Some(due_clock) }
            }
        }
        _ => {
            *state = PillState::Resting { identity, burst };
            PillEffect::Changed { wake_due_clock: None }
        }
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
        PillEvent::Observed { identity, period, repeat, started_clock, clock, scale } => match state {
            PillState::Playing { identity: cur, burst, due_clock } if *cur == identity => {
                if repeat != Repeat::ThreeTimes || period.is_none() || clock + 1e-6 >= *due_clock {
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
            _ => arm_or_rest(state, identity, state.next_burst(), repeat, period, started_clock, clock, scale),
        },
        PillEvent::ReplayAfterAway { period, repeat, clock, scale } => match state {
            PillState::Unarmed
            | PillState::DismissedPending { .. }
            | PillState::Dismissed { .. } => PillEffect::None,
            PillState::Playing { identity, burst, .. } | PillState::Resting { identity, burst } => {
                if repeat == Repeat::ThreeTimes && period.is_some() {
                    let (id, next_b) = (identity.clone(), burst.wrapping_add(1));
                    arm_or_rest(state, id, next_b, repeat, period, clock, clock, scale)
                } else {
                    PillEffect::None
                }
            }
        },
        PillEvent::Sync { period, repeat, knob_rearm, in_story, clock, scale } => {
            if knob_rearm {
                let was_playing = state.is_playing();
                match state {
                    PillState::Unarmed | PillState::DismissedPending { .. } => PillEffect::None,
                    PillState::Dismissed { .. } if !in_story => PillEffect::None,
                    PillState::Dismissed { identity, burst }
                    | PillState::Playing { identity, burst, .. }
                    | PillState::Resting { identity, burst } => {
                        let (id, b) = (identity.clone(), *burst);
                        if repeat == Repeat::ThreeTimes && period.is_some() {
                            arm_or_rest(state, id, b.wrapping_add(1), repeat, period, clock, clock, scale)
                        } else {
                            *state = PillState::Resting { identity: id, burst: b };
                            if was_playing { PillEffect::Changed { wake_due_clock: None } } else { PillEffect::None }
                        }
                    }
                }
            } else if let PillState::Playing { identity, burst, due_clock } = state {
                if repeat != Repeat::ThreeTimes || period.is_none() || clock + 1e-6 >= *due_clock {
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
    pills: BTreeMap<&'static str, PillState>,
    focus: Cell<WindowFocus>,
    last_knobs: Option<(Style, Repeat)>,
    version: u64,
    known: RefCell<BTreeMap<&'static str, Identity>>,
    observed: RefCell<Vec<(&'static str, Identity, f64)>>,
}

fn current_knobs(app: &App) -> (Style, Repeat) {
    let k = rune::Tracked::untracked(&app.diag.knobs);
    (Style::of(k.get(&ATTENTION)), Repeat::of(k.get(&REPEAT)))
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
pub fn on_window_focus(app: &mut App, focused: bool, tx: &mut Tx) {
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
            return;
        }
        fx
    };
    if effect != FocusEffect::ReplayAfterAway {
        return;
    }
    let (style, repeat) = current_knobs(app);
    let period = style.period();
    let scale = time_scale(app);
    let pending = {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        let has_obs = !rt.observed.borrow().is_empty();
        if has_obs { std::mem::take(&mut *rt.observed.borrow_mut()) } else { Vec::new() }
    };
    let mut changed = false;
    if !pending.is_empty() {
        let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
        if rt.last_knobs.is_none() {
            rt.last_knobs = Some((style, repeat));
        }
        let mut obs_due = None;
        for (key, identity, started_clock) in pending {
            let state = rt.pills.entry(key).or_default();
            let fx = step_pill(
                state,
                PillEvent::Observed { identity, period, repeat, started_clock, clock, scale },
            );
            collect_effect(fx, &mut changed, &mut obs_due);
        }
    }
    let can_replay = repeat == Repeat::ThreeTimes
        && period.is_some()
        && app
            .kernel
            .slots
            .untracked(&PILL_ATTENTION)
            .pills
            .values()
            .any(|st| matches!(st, PillState::Playing { .. } | PillState::Resting { .. }));
    let mut earliest_due = None;
    if can_replay {
        let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
        for state in rt.pills.values_mut() {
            let fx = step_pill(state, PillEvent::ReplayAfterAway { period, repeat, clock, scale });
            collect_effect(fx, &mut changed, &mut earliest_due);
        }
    }
    if changed {
        let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
        rt.version = rt.version.wrapping_add(1);
    }
    if let Some(due_clock) = earliest_due {
        tx.wake_at(due_clock);
    }
}

/// Marks `key` as hovered or pressed for its current update so it never pulses again for it.
pub(crate) fn interact(app: &mut App, key: &'static str) -> bool {
    let known_identity = {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        let known = rt.known.borrow();
        let cur_known = known.get(key);
        let already_dismissed = match rt.pills.get(key) {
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
    let state = rt.pills.entry(key).or_default();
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
    rt.last_knobs = None;
    for state in rt.pills.values_mut() {
        let _ = step_pill(state, PillEvent::Reset);
    }
    rt.pills.clear();
    rt.version = rt.version.wrapping_add(1);
}

/// Drops attention entries owned by `plugin` on plugin stop or reload.
pub(crate) fn clear_plugin(app: &mut App, plugin: &str) {
    let has_any = {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        rt.known.borrow_mut().retain(|k, _| !super::key_owned_by(k, plugin));
        rt.observed.borrow_mut().retain(|(k, _, _)| !super::key_owned_by(k, plugin));
        rt.pills.keys().any(|k| super::key_owned_by(k, plugin))
    };
    if has_any {
        let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
        rt.pills.retain(|k, _| !super::key_owned_by(k, plugin));
        rt.version = rt.version.wrapping_add(1);
    }
}

/// Steps active 3-cycle attention bursts and drains new update observations.
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let (style, repeat) = current_knobs(app);
    let clock = tx.clock();
    let (pending, knob_changed, has_playing) = {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        let has_obs = !rt.observed.borrow().is_empty();
        let kc = !rt.pills.is_empty() && rt.last_knobs != Some((style, repeat));
        let hp = rt.pills.values().any(PillState::is_playing);
        if !has_obs && !kc && !hp {
            return false;
        }
        let obs = if has_obs { std::mem::take(&mut *rt.observed.borrow_mut()) } else { Vec::new() };
        (obs, kc, hp)
    };
    let period = style.period();
    let in_story = app.fixture_run.stage.is_some();
    let prev_knobs = app.kernel.slots.untracked(&PILL_ATTENTION).last_knobs;
    let knob_rearm = prev_knobs
        .is_some_and(|(s, r)| s != style || (r != repeat && repeat == Repeat::ThreeTimes));
    if pending.is_empty() && !knob_rearm && !has_playing {
        if knob_changed {
            app.kernel.slots.get_mut(&PILL_ATTENTION).last_knobs = Some((style, repeat));
        }
        return false;
    }
    if pending.is_empty() && !knob_changed {
        let rt = app.kernel.slots.untracked(&PILL_ATTENTION);
        let expired = rt.pills.values().any(|st| {
            matches!(
                st,
                PillState::Playing { due_clock, .. }
                    if repeat != Repeat::ThreeTimes || period.is_none() || clock + 1e-6 >= *due_clock
            )
        });
        if !expired {
            let earliest = rt
                .pills
                .values()
                .filter_map(|st| match st {
                    PillState::Playing { due_clock, .. } => Some(*due_clock),
                    _ => None,
                })
                .reduce(f64::min);
            if let Some(due_clock) = earliest {
                tx.wake_at(due_clock);
            }
            return false;
        }
    }

    let scale = time_scale(app);
    let (mut changed, mut earliest_due) = (false, None);
    {
        let rt = app.kernel.slots.get_mut(&PILL_ATTENTION);
        rt.last_knobs = Some((style, repeat));
        let mut stepped_keys: Vec<&'static str> = Vec::with_capacity(pending.len());
        for (key, identity, started_clock) in pending {
            stepped_keys.push(key);
            let state = rt.pills.entry(key).or_default();
            let fx = step_pill(
                state,
                PillEvent::Observed { identity, period, repeat, started_clock, clock, scale },
            );
            collect_effect(fx, &mut changed, &mut earliest_due);
        }
        for (&key, state) in rt.pills.iter_mut() {
            if !stepped_keys.contains(&key) {
                let fx = step_pill(
                    state,
                    PillEvent::Sync { period, repeat, knob_rearm, in_story, clock, scale },
                );
                collect_effect(fx, &mut changed, &mut earliest_due);
            }
        }
        if changed {
            rt.version = rt.version.wrapping_add(1);
        }
    }
    if let Some(due_clock) = earliest_due {
        tx.wake_at(due_clock);
    }
    changed
}

/// The ring: starts under the pill, hidden, and only shows as it grows out past the circle to
/// 1.4×, fading as it goes; then a rest, 2.4 s a round.
const RING_PERIOD: f64 = 2.4;
const RING: &[Beat] = &[
    Beat::new(0.0).opacity(0.6).scale(1.0),
    Beat::new(1.5).opacity(0.0).scale(1.4).easing(Easing::EASE_OUT),
    Beat::new(2.4).opacity(0.0).scale(1.4),
];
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

/// One breath of the fill, in seconds (3.2 s a round, 9.6 s for three cycles).
const BREATH: f64 = 3.2;
const GLOW: &[Beat] = &[
    Beat::new(0.0).opacity(0.0),
    Beat::new(1.6).opacity(1.0).easing(Easing::EASE_IN_OUT),
    Beat::new(3.2).opacity(0.0).easing(Easing::EASE_IN_OUT),
];
const GLOW_3X: &[Beat] = &[
    Beat::new(0.0).opacity(0.0),
    Beat::new(1.6).opacity(1.0).easing(Easing::EASE_IN_OUT),
    Beat::new(3.2).opacity(0.0).easing(Easing::EASE_IN_OUT),
    Beat::new(4.8).opacity(1.0).easing(Easing::EASE_IN_OUT),
    Beat::new(6.4).opacity(0.0).easing(Easing::EASE_IN_OUT),
    Beat::new(8.0).opacity(1.0).easing(Easing::EASE_IN_OUT),
    Beat::new(9.6).opacity(0.0).easing(Easing::EASE_IN_OUT),
];

/// The sweep: a smoothstep across the pill in the first quarter of [`SWEEP`], then out of sight.
const TRAVEL: &[[f32; 2]] = &[
    [0.0, 0.0], [0.03125, 0.043], [0.0625, 0.156], [0.09375, 0.316], [0.125, 0.5],
    [0.15625, 0.684], [0.1875, 0.844], [0.21875, 0.957], [0.25, 1.0], [1.0, 1.0],
];
const SWEEP: f64 = 3.6;
/// The sweep's light: soft all the way to its middle, so it reads as a sheen, not a stripe.
const BAND: f32 = 18.0;
const SOFT: f32 = 9.0;

#[derive(Clone, Copy)]
enum Mode {
    Burst { burst: u64 },
    Forever,
}

/// What one pill plays now: nothing (`None`) while open, busy, rested, dismissed, static, or under
/// Reduce Motion; otherwise its [`Style`] in a finite 3× burst or repeating loop.
#[derive(Clone, Copy)]
pub struct Cue(Option<(Style, Mode)>);

impl Cue {
    pub fn for_pill(app: &App, key: &'static str, identity: Identity, open: bool, busy: bool) -> Self {
        let style = Style::of(app.diag.knobs.get(&ATTENTION));
        let repeat = Repeat::of(app.diag.knobs.get(&REPEAT));
        let rt = app.kernel.slots.get(&PILL_ATTENTION);
        let mut wake = !rt.pills.is_empty() && rt.last_knobs.is_some_and(|last| last != (style, repeat));
        if !busy {
            rt.known.borrow_mut().insert(key, identity.clone());
            let settled = matches!(
                rt.pills.get(key),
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
        if open || busy || *app.appearance_state.reduced_motion || style == Style::Static {
            return Self(None);
        }
        if repeat == Repeat::Forever {
            return Self(Some((style, Mode::Forever)));
        }
        let knob_rearm = rt
            .last_knobs
            .is_some_and(|(s, r)| s != style || (r != repeat && repeat == Repeat::ThreeTimes));
        let in_story = app.fixture_run.stage.is_some();
        let active_burst = match rt.pills.get(key) {
            None | Some(PillState::Unarmed) => Some(0),
            Some(PillState::Playing { identity: cur, burst, .. }) if *cur == identity => {
                Some(if knob_rearm { burst.wrapping_add(1) } else { *burst })
            }
            Some(PillState::Resting { identity: cur, burst }) if *cur == identity => {
                knob_rearm.then(|| burst.wrapping_add(1))
            }
            Some(PillState::Dismissed { identity: cur, burst }) if *cur == identity => {
                (in_story && knob_rearm).then(|| burst.wrapping_add(1))
            }
            Some(PillState::DismissedPending { .. }) => None,
            Some(prev) => Some(prev.next_burst()),
        };
        Self(active_burst.map(|burst| (style, Mode::Burst { burst })))
    }

    /// A layer under the glyph, clipped by the pill: the breathing fill, or the sweeping light.
    /// When `ride_trailing` is true (LTR horizontal titlebar), `Style::Glow` rides the button's
    /// physical right edge so an exiting glow circle stays centred on the arrow while expanding.
    pub fn inside(self, p: &Pal, side: f32, tint: Color, ink: Color, ride_trailing: bool) -> Option<El> {
        let (style, mode) = self.0?;
        match style {
            Style::Glow => {
                let peak = super::mix_srgb(tint, p.bg_deep, if p.dark { 0.34 } else { 0.19 });
                let (key, seq) = match mode {
                    Mode::Burst { burst } => (format!("attention-glow-{burst}"), Sequence::new(GLOW_3X).fps(AMBIENT_FPS)),
                    Mode::Forever => ("attention-glow".to_owned(), Sequence::new(GLOW).repeating().fps(AMBIENT_FPS)),
                };
                let glow = el().key(key).absolute(0.0, 0.0).size(side, side).radius(side / 2.0).fill(peak)
                    .sequence(seq).inert().a11y_hidden();
                Some(if ride_trailing { glow.ride_trailing() } else { glow })
            }
            Style::Shimmer => {
                // Dark: the accent ink, faint. Light: white, as the tinted fill is already light.
                let light = if p.dark { ink.alpha(0.2) } else { Color::WHITE.alpha(0.75) };
                let spec = LoopSpec::slide(SWEEP, [-1.0, 0.0], [side / BAND, 0.0])
                    .easing(Easing::Piecewise(TRAVEL))
                    .fps(AMBIENT_FPS);
                let key = match mode {
                    Mode::Burst { burst } => format!("attention-sheen-{burst}"),
                    Mode::Forever => "attention-sheen".to_owned(),
                };
                let mut sheen = el()
                    .key(key).absolute(0.0, 0.0).w(BAND).h(side).clip_fade(SOFT, 0.0, SOFT, 0.0)
                    .unmirrored().inert().a11y_hidden().looping(spec)
                    .child(el().w_full().h_full().fill(light));
                if matches!(mode, Mode::Burst { .. }) {
                    sheen = sheen.loop_times(BURST_CYCLES);
                }
                Some(sheen)
            }
            Style::Ring | Style::Static => None,
        }
    }

    /// The ring, painted under the pill (an absolute sibling otherwise paints over it), so it only
    /// shows once it grows past the circle.
    pub fn ring(self, side: f32, ink: Color) -> Option<El> {
        let (Style::Ring, mode) = self.0? else { return None };
        let (key, seq) = match mode {
            Mode::Burst { burst } => (format!("attention-ring-{burst}"), Sequence::new(RING_3X).fps(AMBIENT_FPS)),
            Mode::Forever => ("attention-ring".to_owned(), Sequence::new(RING).repeating().fps(AMBIENT_FPS)),
        };
        Some(
            el().key(key).absolute(0.0, 0.0).size(side, side).radius(side / 2.0).border(1.5, ink)
                .sequence(seq).paint_order(-1).inert().a11y_hidden(),
        )
    }
}

/// `group` with `ring` behind it, anchored to the glyph's end (`start` in the sidebar, `end` in
/// the titlebar; `Flow::Rtl` mirrors both) so a fading ring stays centred on the arrow while the
/// pill widens. The wrapper stays mounted with or without a ring, using a non-colliding key prefix
/// (`titlebar-pill-halo-`, never `plugin-titlebar-`), so switching styles or unmounting a finished
/// burst never remounts the pill.
pub fn halo(key: &str, side: f32, vertical: bool, ring: Option<El>, group: El) -> El {
    let slot = el().key(format!("titlebar-pill-ring-{key}")).size(side, side).children(ring);
    let track = rune::row()
        .key(format!("titlebar-pill-ring-track-{key}"))
        .absolute(0.0, 0.0)
        .w_full()
        .h(side)
        .paint_order(-1)
        .inert()
        .a11y_hidden();
    let track = if vertical { track } else { track.justify_end() }.child(slot);
    el().key(format!("titlebar-pill-halo-{key}")).h(side).min_w(side).child(track).child(group)
}