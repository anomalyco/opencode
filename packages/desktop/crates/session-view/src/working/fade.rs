//! Fades on the active session's last lane: Working's words, a stopped turn's Interrupted, and
//! the finished turn's Copy, plus the words' rollover slot (one slot: outgoing eases out while
//! the new words rise in).
//!
//! The lane decides what shows as it builds, so it publishes to each fade's `Live` track there
//! (`Fade::show`); the track's own tween carries it, in commits no input caused too, where an
//! element's entrance and exit land at once. A new lane (another session, another turn) lands
//! at once, so switching tabs never fades stale state in or out.

use std::cell::RefCell;

use std::time::Duration;

use rune::{Anim, Curve, Easing, Live, Spring};

/// How long a fade takes, either way (official's `timeline-status-lane` fade).
pub(super) const FADE: f32 = 0.16;

/// The lane's fades.
#[derive(Default)]
pub struct Fades {
    /// Working's words (`timeline::tail::status_row`).
    pub working: Fade,
    /// The stopped turn's footer, Interrupted after Copy (`timeline::tail::turn_tail`).
    pub interrupted: Fade,
    /// A finished turn's Copy, which shows as the run ends (`timeline::tail::turn_tail`).
    pub footer: Fade,
    /// Working's words as they change ("Working" to "Waiting for shell").
    pub words: WordMorph,
    /// Streaming thought-summary headings beside "Thinking".
    pub heading: super::heading::HeadingReveal,
}

impl Fades {
    /// Whether a fade has finished leaving by `now` and waits for [`Self::settle`].
    pub fn due(&self, now: f64) -> bool {
        self.leaving_until().is_some_and(|u| now >= u)
    }
    /// When the first fade still leaving finishes, on the app clock.
    pub fn leaving_until(&self) -> Option<f64> {
        [&self.working, &self.interrupted, &self.footer]
            .into_iter()
            .filter_map(|f| f.leaving_until())
            .chain(self.words.leaving_until())
            .chain(self.heading.leaving_until())
            .reduce(f64::min)
    }
    /// Ends the fades that are out by `now`, and clears finished rollover layers. True
    /// when one did, so the lane builds again.
    pub fn settle(&mut self, now: f64) -> bool {
        self.working.settle(now) | self.interrupted.settle(now) | self.footer.settle(now) | self.words.settle(now) | self.heading.settle(now)
    }
}

/// Vertical slot rollover for Working's status words ("Thinking" -> "Waiting for shell"):
/// the outgoing label eases out in 100 ms (`ease_in_out`, so frame 1 stays at ~0.94 with no
/// blink) while the incoming label rises hidden for 80 ms before fading in over 180 ms —
/// the old word is gone before the new word can be read, and the slot stays as wide as both.
const WORD_OUT: f32 = 0.10;
const WORD_IN: f32 = 0.18;
const WORD_IN_HOLD: Duration = Duration::from_millis(80);
const ROLL_SETTLE: f64 = 0.28;
const ROLL_SHIFT: f32 = 10.0;
pub(super) const ROLL_SPRING: Spring = Spring::new(0.24, 0.0);

/// Two-layer vertical rollover slot for Working's words, driven by `Live` tracks so every
/// server-driven status transition animates smoothly even on `Commit::Unprompted`.
pub struct WordMorph {
    in_opacity: Live<f32>,
    in_offset: Live<[f32; 2]>,
    out_opacity: Live<f32>,
    out_offset: Live<[f32; 2]>,
    state: RefCell<Morph>,
}

#[derive(Clone, Debug, PartialEq)]
struct Morph {
    /// The lane the words belong to: a new lane lands at once.
    key: String,
    current: &'static str,
    outgoing: Option<&'static str>,
    started: Option<f64>,
}

impl Default for WordMorph {
    fn default() -> Self {
        Self {
            in_opacity: Live::new(1.0),
            in_offset: Live::new([0.0, 0.0]),
            out_opacity: Live::new(0.0),
            out_offset: Live::new([0.0, 0.0]),
            state: RefCell::new(Morph { key: String::new(), current: "", outgoing: None, started: None }),
        }
    }
}

impl WordMorph {
    /// The lane `key` wants `words` shown at `now`: returns `(current, outgoing)`.
    pub fn show(&self, key: &str, words: &'static str, active: bool, now: f64, reduced: bool) -> (&'static str, Option<&'static str>) {
        let mut state = self.state.borrow_mut();
        let fresh = state.key != key;
        if !active && !fresh && !state.current.is_empty() {
            return (state.current, state.outgoing);
        }
        if fresh || reduced || state.current.is_empty() {
            state.key = key.to_owned();
            state.current = words;
            state.outgoing = None;
            state.started = None;
            let _ = self.in_opacity.snap(1.0);
            let _ = self.in_offset.snap([0.0, 0.0]);
            let _ = self.out_opacity.snap(0.0);
            let _ = self.out_offset.snap([0.0, 0.0]);
            return (state.current, None);
        }
        if state.current != words {
            if state.outgoing.is_some() && state.started.is_some_and(|t0| now - t0 < WORD_IN_HOLD.as_secs_f64()) {
                state.current = words;
                return (state.current, state.outgoing);
            }
            let (alpha, y0) = match state.outgoing.and(state.started) {
                Some(t0) => {
                    let dt = (now - t0).max(0.0) as f32;
                    let t = ((dt - WORD_IN_HOLD.as_secs_f32()) / WORD_IN).clamp(0.0, 1.0);
                    (Easing::EASE_OUT.eval(t), ROLL_SPRING.sample(ROLL_SHIFT, 0.0, 0.0, dt).0)
                }
                None => (1.0, 0.0),
            };
            state.outgoing = Some(state.current);
            state.current = words;
            state.started = Some(now);
            let _ = self.in_opacity.pulse(0.0, 1.0, WORD_IN_HOLD);
            let _ = self.in_offset.pulse([0.0, ROLL_SHIFT], [0.0, 0.0], Duration::ZERO);
            let _ = self.out_opacity.pulse(alpha, 0.0, Duration::ZERO);
            let _ = self.out_offset.pulse([0.0, y0], [0.0, -ROLL_SHIFT], Duration::ZERO);
        }
        (state.current, state.outgoing)
    }
    pub fn in_opacity(&self) -> rune::live::Binding<f32> {
        self.in_opacity.smooth_with(Anim::INSTANT).rest_with(Curve::tween(WORD_IN, Easing::EASE_OUT))
    }
    pub fn in_offset(&self) -> rune::live::Binding<[f32; 2]> {
        self.in_offset.smooth_with(Anim::INSTANT).rest_with(ROLL_SPRING)
    }
    pub fn out_opacity(&self) -> rune::live::Binding<f32> {
        self.out_opacity.smooth_with(Anim::INSTANT).rest_with(Curve::ease_in_out(WORD_OUT))
    }
    pub fn out_offset(&self) -> rune::live::Binding<[f32; 2]> {
        self.out_offset.smooth_with(Anim::INSTANT).rest_with(ROLL_SPRING)
    }
    fn leaving_until(&self) -> Option<f64> {
        let s = self.state.borrow();
        s.outgoing.and(s.started).map(|t0| t0 + ROLL_SETTLE)
    }
    fn settle(&mut self, now: f64) -> bool {
        let s = self.state.get_mut();
        if s.outgoing.is_some() && s.started.is_some_and(|t0| now >= t0 + ROLL_SETTLE) {
            s.outgoing = None;
            s.started = None;
            true
        } else {
            false
        }
    }
}

/// One element's fade: its opacity track and where it stands.
pub struct Fade {
    opacity: Live<f32>,
    state: RefCell<State>,
}

impl Default for Fade {
    fn default() -> Self {
        Self { opacity: Live::new(0.0), state: RefCell::default() }
    }
}

/// Where a fade stands, for the lane `key` names.
#[derive(Clone, Debug, Default, PartialEq)]
struct State {
    key: String,
    phase: Phase,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    #[default]
    Out,
    In,
    /// Fading out until `until` on the app clock: it still draws.
    Leaving { until: f64 },
}

impl Phase {
    fn opacity(self) -> f32 {
        if self == Phase::In { 1.0 } else { 0.0 }
    }
}

enum Event<'a> {
    /// The lane `key` built, wanting the element shown or not, at `now`.
    Seen { key: &'a str, on: bool, now: f64, reduced: bool },
    /// A poll at `now`.
    Tick { now: f64 },
}

#[derive(Default)]
struct Effects {
    /// The opacity to publish, and whether it lands at once.
    publish: Option<(f32, bool)>,
    changed: bool,
}

fn step(state: &mut State, event: Event) -> Effects {
    match event {
        Event::Seen { key, on, now, reduced } => {
            let fresh = state.key != key;
            let next = match (state.phase, on) {
                (_, true) => Phase::In,
                _ if fresh || reduced => Phase::Out,
                (Phase::In, false) => Phase::Leaving { until: now + f64::from(FADE) },
                (Phase::Leaving { until }, false) if now < until => Phase::Leaving { until },
                _ => Phase::Out,
            };
            let publish = (fresh || next.opacity() != state.phase.opacity()).then_some((next.opacity(), fresh || reduced));
            if fresh {
                state.key = key.to_owned();
            }
            let changed = next != state.phase;
            state.phase = next;
            Effects { publish, changed }
        }
        Event::Tick { now } => match state.phase {
            Phase::Leaving { until } if now >= until => {
                state.phase = Phase::Out;
                Effects { publish: None, changed: true }
            }
            _ => Effects::default(),
        },
    }
}

impl Fade {
    /// The lane `key` wants the element shown (`on`) or not, at `now` on the app clock. True
    /// while it draws: shown, or still fading out.
    pub fn show(&self, key: &str, on: bool, now: f64, reduced: bool) -> bool {
        let mut state = self.state.borrow_mut();
        let fx = step(&mut state, Event::Seen { key, on, now, reduced });
        if let Some((to, snap)) = fx.publish {
            let _ = if snap { self.opacity.snap(to) } else { self.opacity.set(to) };
        }
        state.phase != Phase::Out
    }
    /// The element's opacity, eased.
    pub fn binding(&self) -> rune::live::Binding<f32> {
        self.opacity.smooth_with(Curve::tween(FADE, Easing::EASE_OUT)).rest_with(Curve::ease_in_out(FADE))
    }
    /// [`Self::binding`], fading in as another fade is nearly out: a finished turn's Copy, which
    /// shares its place with Working's first letter. It starts three quarters into Working's
    /// [`FADE`] (Working's ease-in-out is under a sixth by then) and takes 100 ms, so the lane is
    /// never empty and done by 220 ms.
    pub fn binding_after_fade(&self) -> rune::live::Binding<f32> {
        use rune::AnimExt as _;
        let tween = Curve::tween(FADE * 0.625, Easing::EASE_OUT);
        self.opacity.smooth_with(tween.delay(FADE * 0.75)).rest_with(tween)
    }
    fn leaving_until(&self) -> Option<f64> {
        match self.state.borrow().phase {
            Phase::Leaving { until } => Some(until),
            _ => None,
        }
    }
    fn settle(&mut self, now: f64) -> bool {
        step(self.state.get_mut(), Event::Tick { now }).changed
    }
}
