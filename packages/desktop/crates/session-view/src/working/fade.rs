//! Fades on the active session's last lane: Working's words, a stopped turn's Interrupted, and
//! the finished turn's Copy/Sources.
//!
//! Normal turn-end handoff (230 ms total). If stopped while yielding to a growing thought,
//! the footer waits out the rest of that longer exit.
//! - t = 0..90 ms: `Working` fades `1.0 -> 0.0` (`Easing::EXIT`, <18% by 60 ms, 0% at 90 ms).
//! - t = 90..230 ms: `Copy`, `Sources`, and `Interrupted` fade `0.0 -> 1.0` (`Easing::EASE_OUT`).
//! - Reverse guard: leaving `Copy` uses `0 ms` delay (`90 ms EXIT`), while re-entering `Working`
//!   waits `90 ms` when `Copy` was visible on the same run.

use std::cell::{Cell, RefCell};

use rune::{Anim, AnimExt as _, Curve, Easing, Live, Tween, WakeKey};

/// How long an exiting status or footer element fades out (`Easing::EXIT`).
pub(super) const FADE_OUT: f32 = 0.09;
/// Delay before `Copy`, `Sources`, or `Interrupted` enters: equals `FADE_OUT` so `Working` is
/// 100% gone before `Copy`'s icon appears at the exact same x = 0 footprint (zero ghost overlap).
pub(super) const HANDOFF_DELAY: f32 = FADE_OUT;
/// How long an entering status or footer element fades in (`Easing::EASE_OUT`).
pub(super) const FADE_IN: f32 = 0.14;
/// A new thought row first reveals its top padding. Keep the old word
/// visible below that edge until the incoming glyphs clear the feather.
pub(super) fn status_exit(growing_thought: bool) -> f32 {
    if growing_thought { FADE_IN } else { FADE_OUT }
}

/// Last mounted activity, held through the exit even if the transcript changes.
#[derive(Default, Hash)]
pub(crate) enum Activity {
    #[default]
    Empty,
    Label { words: &'static str, heading: Option<String>, retry: Option<(String, String)>, shell: Option<super::ShellNote> },
}

/// The tray label and the arriving cards share the existing launch and slot clip.
pub(crate) struct Delivery {
    prompt: Box<str>,
    until: f64,
    pub(crate) count: Tween<f32>,
    pub(crate) soften: Tween<f32>,
    pub(crate) surface: Tween<f32>,
    pub(crate) caption: Tween<f32>,
    pub(crate) grow: Tween<f32>,
}

pub struct Fades {
    pub(crate) activity: RefCell<Activity>,
    /// A second launch can start before the first caption finishes.
    deliveries: RefCell<Vec<Delivery>>,
    /// Working's words + heading wrapper (`timeline::tail::status_row`).
    pub working: Fade,
    /// The stopped turn's label, Interrupted before Copy (`timeline::tail::turn_tail`).
    pub interrupted: Fade,
    /// A finished turn's Copy + Sources chip, which show as the run ends (`timeline::tail::turn_tail`).
    pub footer: Fade,
    /// Flight-synchronized visibility gate for a newly opened turn's `TurnTail` status lane
    /// (`timeline::tail::status_row`): held at `0.0` by `Tx::launch_gated` while the prompt
    /// bubble opening that turn flies into the timeline, then released to `1.0` on landing.
    pub pending_gate: Live<f32>,
    /// Only the delivered prompt owns the status gate. Image matches also happen
    /// on undelivered steers and must not change that owner.
    launched: RefCell<String>,
    /// Monotonic counter assigned to [`Self::live_bound`] entries when shared tracks change owner,
    /// settle, are moved out, or are replaced by a new prompt launch.
    live_gen: Cell<u64>,
    /// Sessions whose last-built `TurnTail` bound a shared `Live<f32>` opacity/gate track, matched
    /// `launched`, or displayed a `Phase::Leaving` lane: `(session, generation, invalidated)`.
    /// Stays empty on settled tabs so resting shared-track overwrites never bust their region stamp.
    live_bound: RefCell<Vec<(String, u64, bool)>>,
    attachments: RefCell<Attachments>,
}

#[derive(Debug, Default)]
struct Attachments {
    epoch: u64,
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
            live_gen: Cell::new(0),
            live_bound: RefCell::default(),
            attachments: RefCell::default(),
        }
    }
}

impl Fades {
    /// Swap captions during takeoff. The localized count and filename share
    /// a baseline, so let the count leave before the title comes into focus.
    pub fn deliver_files(&self, prompt: String, scale: f32, now: f64) {
        if !scale.is_finite() || scale <= 0.0 { return; }
        let duration = |seconds| std::time::Duration::from_secs_f64(seconds / f64::from(scale.max(1e-3)));
        let exit = duration(0.060);
        let enter = duration(0.120);
        let mut deliveries = self.deliveries.borrow_mut();
        deliveries.retain(|d| d.until > now);
        if deliveries.iter().any(|d| d.prompt.as_ref() == prompt.as_str()) { return; }
        // Bound even a burst delivered together while replaying the event stream.
        if deliveries.len() >= 16 {
            deliveries.remove(0);
        }
        deliveries.push(Delivery {
            prompt: prompt.into(),
            // The read precedes first paint. Retain the tracks through the launch
            // so a commit near 120 ms cannot strip the last frame of live scale.
            until: now + duration(f64::from(opencode_ui::roll::SLIDE.duration)).as_secs_f64(),
            // Opacity is clamped to 0..1. Keep the count legible for 30 ms,
            // then pass it to the caption (45–90 ms) on one moving surface.
            count: Tween::linear(2.0, 0.0, exit),
            soften: Tween::linear(0.0, 1.5, exit),
            surface: Tween::linear(0.0, 1.0, duration(0.045)),
            caption: Tween::linear(-1.0, 1.0, duration(0.090)),
            grow: Tween::linear(0.75, 1.0, enter),
        });
    }

    /// A caption finishes on its own clock, independent of the shared status gate.
    pub(crate) fn file_delivery(&self, id: &str, now: f64) -> Option<std::cell::Ref<'_, Delivery>> {
        std::cell::Ref::filter_map(self.deliveries.borrow(), |entries| {
            entries.iter().find(|d| d.until > now && d.prompt.as_ref() == id)
        }).ok()
    }

    /// True while `id` still has an unexpired single-file delivery overlay; skips reading `now`
    /// when no entry matches `id` and prunes expired entries once observed.
    pub(crate) fn has_active_file_delivery(&self, id: &str, now: impl FnOnce() -> f64) -> bool {
        let mut deliveries = self.deliveries.borrow_mut();
        if !deliveries.iter().any(|d| d.prompt.as_ref() == id) { return false; }
        let now = now();
        deliveries.retain(|d| d.until > now);
        deliveries.iter().any(|d| d.prompt.as_ref() == id)
    }

    pub(super) fn take_tracks(&mut self) -> Self {
        let taken = Self {
            working: std::mem::take(&mut self.working),
            interrupted: std::mem::take(&mut self.interrupted),
            footer: std::mem::take(&mut self.footer),
            activity: std::mem::take(&mut self.activity),
            ..Default::default()
        };
        self.invalidate_all_live();
        taken
    }

    pub(super) fn activity_bytes(&self) -> usize {
        let activity = match &*self.activity.borrow() {
            Activity::Empty => 0,
            Activity::Label { heading, retry, shell, .. } => heading.as_ref().map_or(0, String::capacity)
                + shell.as_ref().map_or(0, super::ShellNote::bytes)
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

    /// Narrow per-session fade state stamp (`0` when no relevant lane fade belongs to `session`).
    ///
    /// `working`, `interrupted`, and `footer` are single shared tracks overwritten by whichever
    /// tab renders last. Settled tabs render with static opacity and never enter `live_bound`, so
    /// resting `Phase::Out` and `Phase::In` overwrites keep their stamp at `0`. Once a session
    /// builds a `TurnTail` that binds shared `Live<f32>` tracks, matches `launched`, or displays a
    /// `Phase::Leaving` lane, its entry in `live_bound` keeps hashing its monotonic generation (plus
    /// `Phase::In`) and is bumped once whenever another session uses the shared tracks or tracks
    /// settle/launch/move, preventing stale cached opacity even across rapid A -> B -> A switches
    /// where `session-content-A` captured `0` before the fade started.
    pub(super) fn session_stamp(&self, session: &str) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let bound_gen = self.live_bound.borrow().iter().find_map(|(s, g, _)| (s == session).then_some(*g));
        let mut h = DefaultHasher::new();
        let mut any = false;
        if let Some(g) = bound_gen {
            any = true;
            g.hash(&mut h);
        }
        let include_in = bound_gen.is_some();
        for (slot, fade) in [&self.working, &self.interrupted, &self.footer].into_iter().enumerate() {
            let st = fade.state.borrow();
            let relevant = matches!(st.phase, Phase::Leaving { .. })
                || (include_in && st.phase == Phase::In);
            if relevant && st.key.strip_prefix(session).is_some_and(|r| r.starts_with('\u{0}')) {
                any = true;
                (slot as u8, st.key.as_str(), std::mem::discriminant(&st.phase)).hash(&mut h);
            }
        }
        if any { h.finish().max(1) } else { 0 }
    }
    /// Marks `session` as owning the shared fade tracks for this render and bumps every other
    /// live-bound session once so its cached `TurnTail` rebuilds before reusing overwritten tracks.
    pub(crate) fn note_track_owner(&self, session: &str) {
        let mut bound = self.live_bound.borrow_mut();
        if bound.is_empty() { return; }
        let mut next = self.live_gen.get();
        for (s, g, invalidated) in bound.iter_mut() {
            if s == session {
                *invalidated = false;
            } else if !*invalidated {
                next = next.checked_add(1).unwrap_or(1);
                *g = next;
                *invalidated = true;
            }
        }
        self.live_gen.set(next);
    }
    /// Records whether `session`'s freshly built `TurnTail` depends on the shared live fade tracks.
    pub(crate) fn set_live_bound(&self, session: &str, live: bool) {
        let mut bound = self.live_bound.borrow_mut();
        if live {
            if let Some((_, _, invalidated)) = bound.iter_mut().find(|(s, _, _)| s == session) {
                *invalidated = false;
            } else {
                let next = self.live_gen.get().checked_add(1).unwrap_or(1);
                self.live_gen.set(next);
                bound.push((session.to_owned(), next, false));
            }
        } else if let Some(ix) = bound.iter().position(|(s, _, _)| s == session) {
            bound.swap_remove(ix);
        }
    }
    fn invalidate_all_live(&self) {
        let mut bound = self.live_bound.borrow_mut();
        if bound.is_empty() { return; }
        let mut next = self.live_gen.get();
        for (_, g, invalidated) in bound.iter_mut() {
            if !*invalidated {
                next = next.checked_add(1).unwrap_or(1);
                *g = next;
                *invalidated = true;
            }
        }
        self.live_gen.set(next);
    }
    pub(super) fn has_session(&self, session: &str) -> bool {
        self.live_bound.borrow().iter().any(|(s, _, _)| s == session)
    }
    pub(super) fn has_prunable_sessions(&self, keep: &dyn Fn(&str) -> bool) -> bool {
        self.live_bound.borrow().iter().any(|(s, _, _)| !keep(s))
    }
    pub(super) fn retain_sessions(&mut self, keep: &dyn Fn(&str) -> bool) -> bool {
        let bound = self.live_bound.get_mut();
        let before = bound.len();
        bound.retain(|(s, _, _)| keep(s));
        bound.len() != before
    }
    /// Whether a fade has finished leaving by `now` and waits for [`Self::settle`].
    pub fn due(&self, now: f64) -> bool {
        self.leaving_until().is_some_and(|u| now >= u)
    }
    /// True when no fade is currently leaving.
    pub fn resting(&self) -> bool {
        self.leaving_until().is_none()
    }
    /// A stop or steer may arrive partway through a longer thought handoff.
    pub(crate) fn handoff_delay(&self, now: f64) -> f32 {
        let remaining = self.working.leaving_until().unwrap_or(now) - now;
        HANDOFF_DELAY.max(remaining as f32)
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
        // The lane releases its label after the adjacent hint finishes leaving.
        let settled = self.working.settle(now) | self.interrupted.settle(now) | self.footer.settle(now);
        if settled { self.invalidate_all_live(); }
        settled
    }
    /// Prompt `prompt`'s bubble launches into the timeline: the gate `Tx::launch_gated` holds
    /// at 0 until it lands, noting the prompt so its own turn's lane waits for it ([`Self::launched`]).
    pub fn launch(&self, prompt: &str) -> Live<f32> {
        prompt.clone_into(&mut self.launched.borrow_mut());
        self.invalidate_all_live();
        self.pending_gate.clone()
    }
    pub fn launched(&self, prompt: &str) -> bool {
        self.launched.borrow().as_str() == prompt
    }
    pub(crate) fn launch_attachments(&self, prompt: &str) {
        let mut a = self.attachments.borrow_mut();
        a.epoch = a.epoch.wrapping_add(1);
        prompt.clone_into(&mut a.prompt);
    }
    pub(crate) fn attachment_epoch(&self) -> u64 {
        self.attachments.borrow().epoch
    }
    pub fn launched_epoch(&self, prompt: &str) -> Option<u64> {
        let a = self.attachments.borrow();
        (a.prompt == prompt).then(|| a.epoch.wrapping_sub(1))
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
    Leaving { until: f64, duration: f32 },
}

impl Phase {
    fn opacity(self) -> f32 {
        if self == Phase::In { 1.0 } else { 0.0 }
    }
}

enum Event<'a> {
    Seen { key: &'a str, on: bool, now: f64, reduced: bool, fade_fresh_in: bool, exit: f32 },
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
        Event::Seen { key, on, now, reduced, fade_fresh_in, exit } => {
            let fresh = state.key != key;
            let live_transfer = fresh && on && state.phase == Phase::In && same_session(&state.key, key);
            let smooth_fresh = fresh && !live_transfer && fade_fresh_in && on && !reduced && same_session(&state.key, key);
            let next = match (state.phase, on) {
                (_, true) => Phase::In,
                _ if fresh || reduced => Phase::Out,
                (Phase::In, false) => Phase::Leaving { until: now + f64::from(exit), duration: exit },
                (phase @ Phase::Leaving { until, .. }, false) if now < until => phase,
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
            Phase::Leaving { until, .. } if now >= until => {
                state.phase = Phase::Out;
                Effects { publish: None, changed: true }
            }
            _ => Effects::default(),
        },
    }
}

impl Fade {
    pub fn show(&self, key: &str, on: bool, now: f64, reduced: bool) -> bool {
        self.show_with(key, on, now, reduced, None)
    }

    pub fn show_working(&self, key: &str, on: bool, now: f64, reduced: bool, thought_entering: bool) -> bool {
        self.show_with(key, on, now, reduced, Some(status_exit(thought_entering)))
    }

    fn show_with(&self, key: &str, on: bool, now: f64, reduced: bool, working_exit: Option<f32>) -> bool {
        let fade_fresh_in = working_exit.is_some();
        let exit = working_exit.unwrap_or(FADE_OUT);
        let mut state = self.state.borrow_mut();
        let fx = step(&mut state, Event::Seen { key, on, now, reduced, fade_fresh_in, exit });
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

    pub fn binding_after(&self, delay: f32) -> rune::live::Binding<f32> {
        self.opacity
            .smooth_with(Anim::from(Curve::tween(FADE_IN, Easing::EASE_OUT)).delay(delay))
            .rest_with(Curve::tween(FADE_OUT, Easing::EXIT))
    }

    pub fn binding_working(&self, delay_in: bool) -> rune::live::Binding<f32> {
        let enter = if delay_in {
            Anim::from(Curve::tween(FADE_IN, Easing::EASE_OUT)).delay(HANDOFF_DELAY)
        } else {
            Anim::from(Curve::tween(FADE_IN, Easing::EASE_OUT))
        };
        let exit = match self.state.borrow().phase {
            Phase::Leaving { duration, .. } => duration,
            _ => FADE_OUT,
        };
        self.opacity.smooth_with(enter).rest_with(Curve::tween(exit, Easing::EXIT))
    }

    fn leaving_until(&self) -> Option<f64> {
        match self.state.borrow().phase {
            Phase::Leaving { until, .. } => Some(until),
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
