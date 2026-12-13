//! Fades on the active session's last lane: Working's words, a stopped turn's Interrupted, and
//! the finished turn's Copy/Sources.
//!
//! Turn-end handoff choreography (230 ms total, 0.0 pt layout shift):
//! - t = 0..90 ms: `Working` fades `1.0 -> 0.0` (`Easing::EXIT`, <18% by 60 ms, 0% at 90 ms).
//! - t = 90..230 ms: `Copy`, `Sources`, and `Interrupted` fade `0.0 -> 1.0` (`Easing::EASE_OUT`).
//! - Reverse guard: leaving `Copy` uses `0 ms` delay (`90 ms EXIT`), while re-entering `Working`
//!   waits `90 ms` when `Copy` was visible on the same run.

use std::cell::RefCell;

use rune::{Anim, AnimExt as _, Curve, Easing, Live, Tween, WakeKey};

/// How long an exiting status or footer element fades out (`Easing::EXIT`).
pub(super) const FADE_OUT: f32 = 0.09;
/// Delay before `Copy`, `Sources`, or `Interrupted` enters: equals `FADE_OUT` so `Working` is
/// 100% gone before `Copy`'s icon appears at the exact same x = 0 footprint (zero ghost overlap).
pub(super) const HANDOFF_DELAY: f32 = FADE_OUT;
/// How long an entering status or footer element fades in (`Easing::EASE_OUT`).
pub(super) const FADE_IN: f32 = 0.14;
/// Kept for callers asking for the leaving duration.
pub(super) const FADE: f32 = FADE_OUT;

/// Last mounted activity, held through the exit even if the transcript changes.
#[derive(Default, Hash)]
pub(crate) enum Activity {
    #[default]
    Empty,
    Label { words: &'static str, heading: Option<String>, retry: Option<(String, String)> },
}

/// The tray label and the arriving cards share the existing launch and slot clip.
pub(crate) struct Delivery {
    prompt: Box<str>,
    until: f64,
    pub(crate) count: Tween<f32>,
    pub(crate) soften: Tween<f32>,
    pub(crate) card: Tween<f32>,
}

pub struct Fades {
    pub(crate) activity: RefCell<Activity>,
    /// A second launch can start before the first caption finishes.
    deliveries: RefCell<Vec<Delivery>>,
    /// Working's words + heading wrapper (`timeline::tail::status_row`).
    pub working: Fade,
    /// The stopped turn's footer, Interrupted after Copy (`timeline::tail::turn_tail`).
    pub interrupted: Fade,
    /// A finished turn's Copy + Sources chip, which show as the run ends (`timeline::tail::turn_tail`).
    pub footer: Fade,
    /// Flight-synchronized visibility gate for a newly opened turn's `TurnTail` status lane
    /// (`timeline::tail::status_row`): held at `0.0` by `Tx::launch_gated` while the prompt
    /// bubble opening that turn flies into the timeline, then released to `1.0` on landing.
    pub pending_gate: Live<f32>,
    /// The prompt whose bubble `Tx::launch_gated` last flew into the timeline (see [`Self::launch`]).
    launched: RefCell<Launched>,
}

/// The last prompt bubble launched into the timeline, and how many launches there have been.
/// The count keys the status line's match (`timeline::tail::status_row`), so a launch never
/// pairs the last turn's line with the turn it opens and flies it across the rising bubble,
/// while a steer delivered with nothing in flight still glides it down.
#[derive(Debug, Default)]
struct Launched {
    count: u64,
    prompt: String,
}

impl Default for Fades {
    fn default() -> Self {
        Self {
            activity: RefCell::default(),
            deliveries: RefCell::default(),
            working: Fade::default(),
            interrupted: Fade::default(),
            footer: Fade::default(),
            pending_gate: Live::new(1.0),
            launched: RefCell::default(),
        }
    }
}

impl Fades {
    /// Mirror the queue's CardFace timing. Tween starts at first attachment
    /// and keeps its elapsed time across rebuilds, without an app timer.
    pub fn deliver_files(&self, prompt: String, scale: f32, now: f64) {
        if !scale.is_finite() || scale <= 0.0 { return; }
        let duration = |seconds| std::time::Duration::from_secs_f64(seconds / f64::from(scale.max(1e-3)));
        let exit = duration(0.100);
        let enter = duration(0.125);
        let mut deliveries = self.deliveries.borrow_mut();
        deliveries.retain(|d| d.until > now);
        if deliveries.iter().any(|d| d.prompt.as_ref() == prompt.as_str()) { return; }
        // Bound even a burst delivered together while replaying the event stream.
        if deliveries.len() == 16 { deliveries.remove(0); }
        deliveries.push(Delivery {
            prompt: prompt.into(),
            until: now + enter.as_secs_f64(),
            count: Tween::linear(1.0, 0.0, exit),
            soften: Tween::linear(0.0, 1.5, exit),
            card: Tween::linear(0.0, 1.0, enter),
        });
    }

    /// A caption finishes on its own clock, independent of the shared status gate.
    pub(crate) fn file_delivery(&self, id: &str, now: f64) -> Option<std::cell::Ref<'_, Delivery>> {
        std::cell::Ref::filter_map(self.deliveries.borrow(), |entries| {
            entries.iter().find(|d| d.until > now && d.prompt.as_ref() == id)
        }).ok()
    }

    pub(super) fn take_tracks(&mut self) -> Self {
        Self {
            working: std::mem::take(&mut self.working),
            interrupted: std::mem::take(&mut self.interrupted),
            footer: std::mem::take(&mut self.footer),
            activity: std::mem::take(&mut self.activity),
            ..Default::default()
        }
    }

    pub(super) fn activity_bytes(&self) -> usize {
        let activity = match &*self.activity.borrow() {
            Activity::Empty => 0,
            Activity::Label { heading, retry, .. } => heading.as_ref().map_or(0, String::capacity)
                + retry.as_ref().map_or(0, |(m, i)| m.capacity() + i.capacity()),
        };
        let entries = self.deliveries.borrow();
        activity + entries.capacity() * size_of::<Delivery>() + entries.iter().map(|d| d.prompt.len()).sum::<usize>()
    }

    pub fn visible_mask(&self, key: &str) -> [bool; 3] {
        [
            self.working.is_visible_for(key),
            self.interrupted.is_visible_for(key),
            self.footer.is_visible_for(key),
        ]
    }

    pub(super) fn visible_for_turn(&self, session: &str, run: &str) -> bool {
        [&self.working, &self.interrupted, &self.footer].into_iter().any(|fade| {
            let state = fade.state.borrow();
            state.phase != Phase::Out && state.key.split_once('\0') == Some((session, run))
        })
    }

    /// Narrow per-session fade state stamp (`0` when no lane fade belongs to `session`).
    pub(super) fn session_stamp(&self, session: &str) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        let mut any = false;
        for (slot, fade) in [&self.working, &self.interrupted, &self.footer].into_iter().enumerate() {
            let st = fade.state.borrow();
            if st.key.strip_prefix(session).is_some_and(|r| r.starts_with('\u{0}')) {
                any = true;
                (slot as u8, st.key.as_str(), std::mem::discriminant(&st.phase)).hash(&mut h);
            }
        }
        if any { h.finish() } else { 0 }
    }
    /// Whether a fade has finished leaving by `now` and waits for [`Self::settle`].
    pub fn due(&self, now: f64) -> bool {
        self.leaving_until().is_some_and(|u| now >= u)
    }
    /// True when no fade is currently leaving.
    pub fn resting(&self) -> bool {
        self.leaving_until().is_none()
    }
    /// When the first fade still leaving finishes, on the app clock.
    pub fn leaving_until(&self) -> Option<f64> {
        [&self.working, &self.interrupted, &self.footer]
            .into_iter()
            .filter_map(|f| f.leaving_until())
            .reduce(f64::min)
    }
    /// Ends the fades that are out by `now`. True when one did, so the lane builds again.
    pub fn settle(&mut self, now: f64) -> bool {
        let left = self.working.settle(now);
        if left { *self.activity.get_mut() = Activity::Empty; }
        left | self.interrupted.settle(now) | self.footer.settle(now)
    }
    /// Prompt `prompt`'s bubble launches into the timeline: the gate `Tx::launch_gated` holds
    /// at 0 until it lands, noting the prompt so its own turn's lane waits for it ([`Self::launched`]).
    pub fn launch(&self, prompt: &str) -> Live<f32> {
        let mut l = self.launched.borrow_mut();
        l.count += 1;
        l.prompt.clear();
        l.prompt.push_str(prompt);
        self.pending_gate.clone()
    }
    /// Whether `prompt`'s bubble was the last launched: its turn's lane follows the gate, unseen
    /// until it lands.
    pub fn launched(&self, prompt: &str) -> bool {
        self.launched.borrow().prompt == prompt
    }
    /// Takeoff epoch for `prompt` when it is the active launched prompt, pairing composer and
    /// timeline `El::matched` image thumbnails without colliding across consecutive turns.
    pub fn launched_epoch(&self, prompt: &str) -> Option<u64> {
        let l = self.launched.borrow();
        (l.prompt == prompt).then(|| l.count.saturating_sub(1))
    }
    /// Bumps the status-line match epoch without holding [`Self::pending_gate`]: for a
    /// scrolled-up submit that cuts the timeline straight to the bottom while the composer
    /// shrinks smoothly.
    pub fn cut(&self) {
        let mut l = self.launched.borrow_mut();
        l.count += 1;
        l.prompt.clear();
    }
    /// How many bubbles have launched, which keys the status line's match.
    pub fn launches(&self) -> u64 {
        self.launched.borrow().count
    }
    /// Opacity binding for a newly launched turn's `TurnTail` status lane (`tail::status_row`):
    /// stays hidden while the turn's opening prompt bubble flies in, then eases in over `140 ms`.
    pub fn binding_pending(&self) -> rune::live::Binding<f32> {
        self.pending_gate
            .smooth_with(Anim::from(Curve::tween(FADE_IN, Easing::EASE_OUT)))
            .rest_with(Anim::from(Curve::tween(0.07, Easing::EXIT)))
    }
}

static NEXT_FADE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// One element's fade: its unique source identity, opacity track, and where it stands.
pub struct Fade {
    id: std::num::NonZeroU64,
    opacity: Live<f32>,
    state: RefCell<State>,
}

impl Default for Fade {
    fn default() -> Self {
        let raw = NEXT_FADE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = std::num::NonZeroU64::new(raw).unwrap_or(std::num::NonZeroU64::MIN);
        Self { id, opacity: Live::new(0.0), state: RefCell::default() }
    }
}

impl Fade {
    #[inline]
    pub fn id(&self) -> std::num::NonZeroU64 { self.id }
}

/// Where a fade stands, for the lane `key` names (`"{session}\0{run_key}"`).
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
    Seen { key: &'a str, on: bool, now: f64, reduced: bool, fade_fresh_in: bool },
    Tick { now: f64 },
}

#[derive(Default)]
struct Effects {
    publish: Option<(Option<f32>, f32, bool)>,
    changed: bool,
}

fn same_session(a: &str, b: &str) -> bool {
    let sa = a.split('\u{0}').next().unwrap_or("");
    let sb = b.split('\u{0}').next().unwrap_or("");
    !sa.is_empty() && sa == sb
}

fn step(state: &mut State, event: Event) -> Effects {
    match event {
        Event::Seen { key, on, now, reduced, fade_fresh_in } => {
            let fresh = state.key != key;
            let live_transfer = fresh && on && state.phase == Phase::In && same_session(&state.key, key);
            let smooth_fresh = fresh && !live_transfer && fade_fresh_in && on && !reduced && same_session(&state.key, key);
            let next = match (state.phase, on) {
                (_, true) => Phase::In,
                _ if fresh || reduced => Phase::Out,
                (Phase::In, false) => Phase::Leaving { until: now + f64::from(FADE_OUT) },
                (Phase::Leaving { until }, false) if now < until => Phase::Leaving { until },
                _ => Phase::Out,
            };
            let publish = if smooth_fresh {
                Some((Some(0.0), 1.0, false))
            } else if fresh || next.opacity() != state.phase.opacity() {
                Some((None, next.opacity(), fresh || reduced))
            } else {
                None
            };
            if fresh {
                key.clone_into(&mut state.key);
                if state.key.capacity() > 512 && state.key.len() < 128 {
                    state.key.shrink_to(128);
                }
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
    pub fn show(&self, key: &str, on: bool, now: f64, reduced: bool) -> bool {
        self.show_with(key, on, now, reduced, false)
    }

    pub fn show_fresh_in(&self, key: &str, on: bool, now: f64, reduced: bool) -> bool {
        self.show_with(key, on, now, reduced, true)
    }

    fn show_with(&self, key: &str, on: bool, now: f64, reduced: bool, fade_fresh_in: bool) -> bool {
        let mut state = self.state.borrow_mut();
        let fx = step(&mut state, Event::Seen { key, on, now, reduced, fade_fresh_in });
        if let Some((from, to, snap)) = fx.publish {
            if let Some(start) = from {
                let _ = self.opacity.snap(start);
            }
            let _ = if snap { self.opacity.snap(to) } else { self.opacity.set(to) };
        }
        state.phase != Phase::Out
    }

    pub fn is_visible_for(&self, key: &str) -> bool {
        let s = self.state.borrow();
        s.key == key && s.phase != Phase::Out
    }



    pub fn binding(&self) -> rune::live::Binding<f32> {
        self.opacity.smooth_with(Curve::tween(FADE_IN, Easing::EASE_OUT)).rest_with(Curve::tween(FADE_OUT, Easing::EXIT))
    }

    pub fn binding_after_fade(&self) -> rune::live::Binding<f32> {
        self.opacity
            .smooth_with(Anim::from(Curve::tween(FADE_IN, Easing::EASE_OUT)).delay(HANDOFF_DELAY))
            .rest_with(Curve::tween(FADE_OUT, Easing::EXIT))
    }

    pub fn binding_working(&self, delay_in: bool) -> rune::live::Binding<f32> {
        let enter = if delay_in {
            Anim::from(Curve::tween(FADE_IN, Easing::EASE_OUT)).delay(HANDOFF_DELAY)
        } else {
            Anim::from(Curve::tween(FADE_IN, Easing::EASE_OUT))
        };
        self.opacity.smooth_with(enter).rest_with(Curve::tween(FADE_OUT, Easing::EXIT))
    }

    fn leaving_until(&self) -> Option<f64> {
        match self.state.borrow().phase {
            Phase::Leaving { until } => Some(until),
            _ => None,
        }
    }

    fn settle(&mut self, now: f64) -> bool {
        let fx = step(self.state.get_mut(), Event::Tick { now });
        fx.changed
    }
}

/// Domain-prefixed even `WakeKey` allocator (LSB `0`, disjoint from `cold_pack`'s odd keys and
/// static ASCII keys) so multiple `Working` instances in one runtime never collide.
static NEXT_WORKING_WAKE_KEY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0xD200_0000_0000_0002);

fn next_wake_key() -> WakeKey { WakeKey::new(NEXT_WORKING_WAKE_KEY.fetch_add(2, std::sync::atomic::Ordering::Relaxed)) }

/// Explicit timer-arm state on the app clock (replaces stale timers and skips `TxCold`
/// allocations on idle frames when already disarmed). `fade_check` preserves a speculative
/// post-render fade-settlement deadline until `now >= fade_check` across pre-view polls.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum WakeState { #[default] Disarmed, Armed { key: WakeKey, due: f64, fade_check: Option<f64> } }
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WakeEvent { Sync { now: f64, due: Option<f64>, fade_due: Option<f64> } }
#[derive(Clone, Copy, Debug, PartialEq)]
enum WakeEffect { None, WakeAt(WakeKey, f64), Cancel(WakeKey) }

impl WakeState {
    fn step(&mut self, WakeEvent::Sync { now, due, fade_due }: WakeEvent) -> WakeEffect {
        let prev_fade = match *self { Self::Armed { fade_check: Some(u), .. } if now + 1e-6 < u => Some(u), _ => None };
        let fade_check = match (prev_fade, fade_due) { (Some(a), Some(b)) => Some(a.min(b)), (a, b) => a.or(b) };
        let target = [due, fade_check].into_iter().flatten().reduce(f64::min);
        match (*self, target) {
            (Self::Disarmed, None) => WakeEffect::None,
            (Self::Armed { key, .. }, None) => { *self = Self::Disarmed; WakeEffect::Cancel(key) }
            (Self::Armed { key, due: armed, .. }, Some(next)) if armed > now + 1e-6 && (armed - next.max(now)).abs() <= 1e-6 => {
                *self = Self::Armed { key, due: armed, fade_check };
                WakeEffect::None
            }
            (Self::Armed { key, .. }, Some(next)) => {
                let due = next.max(now);
                *self = Self::Armed { key, due, fade_check };
                WakeEffect::WakeAt(key, due)
            }
            (Self::Disarmed, Some(next)) => {
                let (key, due) = (next_wake_key(), next.max(now));
                *self = Self::Armed { key, due, fade_check };
                WakeEffect::WakeAt(key, due)
            }
        }
    }
}

pub(super) fn apply_wake(cell: &std::cell::Cell<WakeState>, event: WakeEvent, tx: &mut rune::Tx) {
    let mut state = cell.get();
    let effect = state.step(event);
    cell.set(state);
    match effect {
        WakeEffect::None => {}
        WakeEffect::WakeAt(key, due) => tx.wake_at_key(key, due),
        WakeEffect::Cancel(key) => tx.cancel_wake(key),
    }
}
