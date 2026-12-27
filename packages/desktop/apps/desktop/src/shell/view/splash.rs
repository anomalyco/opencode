//! First-launch startup splash screen and outlined OpenCode wordmark draw animation.
//!
//! Official Electron references:
//! - `packages/desktop/src/renderer/startup/splash.tsx` (geometry, insets, wordmark placement)
//! - `packages/desktop/src/renderer/startup/splash.css` (1000 ms ease-out normalized stroke draw)
//! - `packages/desktop/src/renderer/startup/machine.ts` (`Booting -> Hydrating -> Fading -> Revealed`)
//! - `packages/desktop/src/renderer/desktop-app.tsx` (300 ms ease-out opacity fade, `pointer-events-none`)
//! - `packages/app/src/new-session/wordmark.tsx` (exact 8-path `234×42` outline geometry + `fitStage` pitch grid)

#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use opencode_kernel::Slot;
#[cfg(not(target_arch = "wasm32"))]
use rune::machine::Effects;
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;
use rune::{Cx, El, Tx};
#[cfg(not(target_arch = "wasm32"))]
use rune::{
    Anim, Color, Direction, Easing, LineCap, LineJoin, Path, Shape, StrokeStyle, Transition,
    WakeKey, canvas, el,
};

use crate::palette::Pal;
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::Route;
#[cfg(not(target_arch = "wasm32"))]
use super::TitlebarDrag as _;

// Browser (`wasm32`) targets skip native first-launch onboarding, so keep `Splash` as an
// always-revealed zero-sized slot and stub entrypoints inline (`onboarding_settled` stays
// native-only because its sole caller is native `workspace/lifecycle/launch/onboarding.rs`).
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub(crate) struct Splash;

#[cfg(target_arch = "wasm32")]
impl Splash {
    /// Always `true` on `wasm32`, where the native first-launch splash never displays.
    #[inline]
    pub(crate) fn is_revealed(&self) -> bool { true }
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn on_ready(_s: &mut App, _tx: &mut Tx) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn reveal_now(_s: &mut App, _tx: &mut Tx) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn poll(_s: &mut App, _tx: &mut Tx) -> bool { false }

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn view(
    _s: &App,
    _p: &Pal,
    _cx: &Cx<App>,
    _safe: [f32; 4],
    _reduced_motion: bool,
) -> Option<El> {
    None
}

/// How long the splash waits while hydrating before revealing the app anyway
/// (`packages/desktop/src/renderer/startup/machine.ts:12`).
#[cfg(not(target_arch = "wasm32"))]
const HYDRATION_TIMEOUT_MS: u64 = 30_000;
/// Fallback timeout for the 300 ms opacity fade (`packages/desktop/src/renderer/startup/machine.ts:15`).
#[cfg(not(target_arch = "wasm32"))]
const FADE_TIMEOUT_MS: u64 = 350;

#[cfg(not(target_arch = "wasm32"))]
const HYDRATION_TIMEOUT: Duration = Duration::from_millis(HYDRATION_TIMEOUT_MS);
#[cfg(not(target_arch = "wasm32"))]
const FADE_TIMEOUT: Duration = Duration::from_millis(FADE_TIMEOUT_MS);
#[cfg(not(target_arch = "wasm32"))]
const DRAW_DURATION_MS: f32 = 1_000.0;
#[cfg(not(target_arch = "wasm32"))]
const DRAW_DURATION: Duration = Duration::from_millis(1_000);
#[cfg(not(target_arch = "wasm32"))]
const FADE_DURATION_SECS: f32 = 0.3;
/// Animation tick cadence (~60 Hz, aligned with `crate::AMBIENT_FPS`).
#[cfg(not(target_arch = "wasm32"))]
const DRAW_STEP_INTERVAL: Duration = Duration::from_millis(16);
/// Unique even ASCII `WakeKey` (`b"splsh_w0"`, LSB `0`) for first-launch splash draw and timeout wakes.
#[cfg(not(target_arch = "wasm32"))]
const SPLASH_WAKE_KEY: WakeKey = WakeKey::new(0x7370_6c73_685f_7730);

#[cfg(not(target_arch = "wasm32"))]
const WORDMARK_VIEW_W: f32 = 234.0;
#[cfg(not(target_arch = "wasm32"))]
const WORDMARK_VIEW_H: f32 = 42.0;

/// Exact 8-path `234×42` OpenCode wordmark outline (`packages/app/src/new-session/wordmark.tsx:16-67`),
/// matching `features/egg/src/view.rs::logo_at`'s integer `78×14` pitch grid vertex-for-vertex so the
/// splash outline and New Session wordmark overlap with zero sub-pixel shift.
#[cfg(not(target_arch = "wasm32"))]
const WORDMARK_PATHS: [&str; 8] = [
    "M18 12H6V30H18V12ZM24 36H0V6H24V36Z",
    "M36 30H48V12H36V30ZM54 36H36V42H30V6H54V36Z",
    "M84 24H66V30H84V36H60V6H84V24ZM66 18H78V12H66V18Z",
    "M108 12H96V36H90V6H108V12ZM114 36H108V12H114V36Z",
    "M144 12H126V30H144V36H120V6H144V12Z",
    "M168 12H156V30H168V12ZM174 36H150V6H174V36Z",
    "M198 12H186V30H198V12ZM204 36H180V6H198V0H204V36Z",
    "M216 12V18H228V12H216ZM234 24H216V30H234V36H210V6H234V24Z",
];

#[cfg(not(target_arch = "wasm32"))]
fn wordmark_paths() -> &'static [Path; 8] {
    static PARSED: OnceLock<[Path; 8]> = OnceLock::new();
    PARSED.get_or_init(|| std::array::from_fn(|i| Path::from_svg(WORDMARK_PATHS[i])))
}

/// Stroke-draw progress sub-phase while [`State::Hydrating`] is active.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrawPhase {
    /// Tracing the 8 wordmark paths from `0.0 -> 1.0` over `1000 ms ease-out`.
    Drawing,
    /// Full static wordmark outline painted (`1.0`); waiting quietly for onboarding or 30 s timeout.
    Complete,
}

/// Explicit first-launch startup splash state machine
/// (`packages/desktop/src/renderer/startup/machine.ts`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    /// Before Frame 1 has decided whether this window displays the first-launch splash.
    #[default]
    Booting,
    /// Full-window splash is visible while sidecar startup and first-launch onboarding run.
    Hydrating {
        started: Instant,
        draw: DrawPhase,
    },
    /// Default-project draft opened before the 1000 ms stroke draw completed; finish tracing
    /// cleanly to 100% outline while the aligned draft settles underneath, then enter `Fading`.
    FinishingDraw {
        draw_started: Instant,
        target_stamp: u64,
    },
    /// Default-project draft opened and stroke draw finished; overlay fades `opacity: 1.0 -> 0.0`
    /// over `300 ms ease-out` (`FADE_TIMEOUT_MS` fallback) while passing pointer and keyboard input through.
    Fading {
        draw_started: Instant,
        started: Instant,
        /// Route + tabs fingerprint at fade start; any route or tab change aborts the fade immediately.
        target_stamp: u64,
    },
    /// Splash is dismissed and unmounted.
    Revealed,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
enum Event {
    Activate { show: bool, now: Instant, reduced_motion: bool },
    /// Immediate dismissal without fade (offline, non-local/Drive launch, restored tabs, Settings,
    /// skipped onboarding, or hydration timeout).
    RevealNow,
    /// Onboarding created and opened the default-project draft: finish any remaining stroke draw
    /// then fade out over `300 ms ease-out` (or reveal immediately under reduced motion).
    DraftReady { now: Instant, reduced_motion: bool, target_stamp: u64 },
    Tick { now: Instant, reduced_motion: bool },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    WakeAfter(Duration),
    Repaint,
}

/// Pure transition function for the first-launch splash state machine.
#[cfg(not(target_arch = "wasm32"))]
fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::Booting, Event::Activate { show: false, .. }) => {
            *state = State::Revealed;
            Effects::none()
        }
        (State::Booting, Event::Activate { show: true, now, reduced_motion }) => {
            let draw = if reduced_motion { DrawPhase::Complete } else { DrawPhase::Drawing };
            let wake = if reduced_motion { HYDRATION_TIMEOUT } else { DRAW_STEP_INTERVAL };
            *state = State::Hydrating { started: now, draw };
            Effects::one(Effect::WakeAfter(wake))
        }
        (State::Booting, Event::RevealNow | Event::DraftReady { .. }) => {
            *state = State::Revealed;
            Effects::none()
        }
        (State::Hydrating { .. } | State::FinishingDraw { .. } | State::Fading { .. }, Event::RevealNow) => {
            *state = State::Revealed;
            Effects::one(Effect::Repaint)
        }
        (
            State::Hydrating { started: draw_started, draw },
            Event::DraftReady { now, reduced_motion, target_stamp },
        ) => {
            let elapsed = now.saturating_duration_since(draw_started);
            if reduced_motion || elapsed >= HYDRATION_TIMEOUT {
                *state = State::Revealed;
                Effects::one(Effect::Repaint)
            } else {
                if draw == DrawPhase::Drawing && elapsed < DRAW_DURATION {
                    let next = DRAW_STEP_INTERVAL.min(DRAW_DURATION.saturating_sub(elapsed));
                    *state = State::FinishingDraw { draw_started, target_stamp };
                    Effects::two(Effect::Repaint, Effect::WakeAfter(next))
                } else {
                    *state = State::Fading { draw_started, started: now, target_stamp };
                    Effects::two(Effect::Repaint, Effect::WakeAfter(DRAW_STEP_INTERVAL))
                }
            }
        }
        (State::Hydrating { started, draw }, Event::Tick { now, reduced_motion }) => {
            let elapsed = now.saturating_duration_since(started);
            if elapsed >= HYDRATION_TIMEOUT {
                // Hydration timed out without opening the default draft: reveal immediately (no fade).
                *state = State::Revealed;
                return Effects::one(Effect::Repaint);
            }
            let remaining = HYDRATION_TIMEOUT.saturating_sub(elapsed);
            match draw {
                DrawPhase::Drawing if reduced_motion || elapsed >= DRAW_DURATION => {
                    *state = State::Hydrating { started, draw: DrawPhase::Complete };
                    Effects::two(Effect::Repaint, Effect::WakeAfter(remaining))
                }
                DrawPhase::Drawing => {
                    let next = DRAW_STEP_INTERVAL.min(DRAW_DURATION.saturating_sub(elapsed));
                    Effects::two(Effect::Repaint, Effect::WakeAfter(next))
                }
                DrawPhase::Complete => Effects::one(Effect::WakeAfter(remaining)),
            }
        }
        (State::FinishingDraw { draw_started, target_stamp }, Event::Tick { now, reduced_motion }) => {
            if reduced_motion {
                *state = State::Revealed;
                Effects::one(Effect::Repaint)
            } else {
                let elapsed = now.saturating_duration_since(draw_started);
                if elapsed >= DRAW_DURATION {
                    *state = State::Fading { draw_started, started: now, target_stamp };
                    Effects::two(Effect::Repaint, Effect::WakeAfter(DRAW_STEP_INTERVAL))
                } else {
                    let next = DRAW_STEP_INTERVAL.min(DRAW_DURATION.saturating_sub(elapsed));
                    Effects::two(Effect::Repaint, Effect::WakeAfter(next))
                }
            }
        }
        (State::Fading { started, .. }, Event::Tick { now, reduced_motion }) => {
            let elapsed = now.saturating_duration_since(started);
            if reduced_motion || elapsed >= FADE_TIMEOUT {
                *state = State::Revealed;
                Effects::one(Effect::Repaint)
            } else {
                let next = DRAW_STEP_INTERVAL.min(FADE_TIMEOUT.saturating_sub(elapsed));
                Effects::two(Effect::Repaint, Effect::WakeAfter(next))
            }
        }
        (State::Revealed, _)
        | (State::Booting, Event::Tick { .. })
        | (State::Hydrating { .. }, Event::Activate { .. })
        | (State::FinishingDraw { .. }, Event::Activate { .. } | Event::DraftReady { .. })
        | (State::Fading { .. }, Event::Activate { .. } | Event::DraftReady { .. }) => Effects::none(),
    }
}

/// Per-window splash state stored in `opencode_kernel::StateSlots` (zero `struct App` fields).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct Splash {
    state: Cell<State>,
    wake_armed: Cell<bool>,
}

#[cfg(not(target_arch = "wasm32"))]
fn arm_wake(slot: &Splash, delay: Duration, tx: &mut Tx) {
    slot.wake_armed.set(true);
    tx.wake_after_key(SPLASH_WAKE_KEY, delay);
}

#[cfg(not(target_arch = "wasm32"))]
fn disarm_wake(slot: &Splash, tx: &mut Tx) {
    if slot.wake_armed.get() {
        slot.wake_armed.set(false);
        tx.cancel_wake(SPLASH_WAKE_KEY);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Splash {
    /// True once the boot splash has settled into [`State::Revealed`].
    #[inline]
    pub(crate) fn is_revealed(&self) -> bool {
        self.state.get() == State::Revealed
    }
}

pub(crate) static SPLASH: Slot<Splash> = Slot::new();

#[cfg(not(target_arch = "wasm32"))]
fn should_show(s: &App) -> bool {
    crate::launch::onboarding::eligible_for_splash(s)
        && !crate::launch::offline(s)
        && !s.settings_open()
        && crate::launch::onboarding::is_pending()
        && *rune::Tracked::untracked(&s.route) == Route::Home
        && rune::Tracked::untracked(&s.tabs).is_empty()
}

/// Conditions under which an active `Hydrating` splash reveals immediately without a 300 ms fade:
/// offline/non-local/Drive launch, in-window Settings opening, or restored tabs / route changes.
#[cfg(not(target_arch = "wasm32"))]
fn should_reveal_immediately(s: &App) -> bool {
    !crate::launch::onboarding::eligible_for_splash(s)
        || crate::launch::offline(s)
        || s.settings_open()
        || *rune::Tracked::untracked(&s.route) != Route::Home
        || !rune::Tracked::untracked(&s.tabs).is_empty()
}

#[cfg(not(target_arch = "wasm32"))]
fn fade_target_stamp(s: &App) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let route = rune::Tracked::untracked(&s.route);
    route.hash(&mut h);
    let tabs = rune::Tracked::untracked(&s.tabs);
    tabs.hash(&mut h);
    h.finish()
}

#[cfg(not(target_arch = "wasm32"))]
fn should_abort_fade(s: &App, target_stamp: u64) -> bool {
    !crate::launch::onboarding::eligible_for_splash(s)
        || crate::launch::offline(s)
        || s.settings_open()
        || fade_target_stamp(s) != target_stamp
}

/// Arms the first animation or timeout wake right after Frame 1 presents (`launch::ready`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn on_ready(s: &mut App, tx: &mut Tx) {
    let Some(slot) = s.kernel.slots.try_untracked(&SPLASH) else {
        return;
    };
    let state = slot.state.get();
    let now = Instant::now();
    let reduced_motion = s.effective_reduced_motion_now();
    let delay = match state {
        State::Hydrating { started, draw } => {
            let elapsed = now.saturating_duration_since(started);
            if elapsed >= HYDRATION_TIMEOUT {
                Some(Duration::ZERO)
            } else if !reduced_motion && draw == DrawPhase::Drawing && elapsed < DRAW_DURATION {
                Some(DRAW_STEP_INTERVAL.min(DRAW_DURATION.saturating_sub(elapsed)))
            } else {
                Some(HYDRATION_TIMEOUT.saturating_sub(elapsed))
            }
        }
        State::FinishingDraw { draw_started, .. } => {
            let elapsed = now.saturating_duration_since(draw_started);
            if reduced_motion || elapsed >= DRAW_DURATION {
                Some(Duration::ZERO)
            } else {
                Some(DRAW_STEP_INTERVAL.min(DRAW_DURATION.saturating_sub(elapsed)))
            }
        }
        State::Fading { started, .. } => {
            let elapsed = now.saturating_duration_since(started);
            if reduced_motion || elapsed >= FADE_TIMEOUT {
                Some(Duration::ZERO)
            } else {
                Some(DRAW_STEP_INTERVAL.min(FADE_TIMEOUT.saturating_sub(elapsed)))
            }
        }
        State::Booting | State::Revealed => None,
    };
    if let Some(delay) = delay {
        arm_wake(slot, delay, tx);
    } else {
        disarm_wake(slot, tx);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn apply_event(s: &mut App, event: Event, tx: &mut Tx) {
    let Some(slot) = s.kernel.slots.try_untracked(&SPLASH) else {
        return;
    };
    let current = slot.state.get();
    if current == State::Revealed {
        disarm_wake(slot, tx);
        return;
    }
    let mut state = current;
    let effects = step(&mut state, event);
    slot.state.set(state);
    let mut armed = false;
    let mut repaint = false;
    for effect in effects {
        match effect {
            Effect::WakeAfter(dur) => {
                arm_wake(slot, dur, tx);
                armed = true;
            }
            Effect::Repaint => repaint = true,
        }
    }
    if !armed && state == State::Revealed {
        disarm_wake(slot, tx);
    }
    if repaint && !armed {
        tx.wake_after(Duration::ZERO);
    }
}

/// Immediately reveals the app without a 300 ms fade (for bypassed/ineligible launches, offline
/// fallback, deferred Desktop seeds, restored tabs, or in-window Settings).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn reveal_now(s: &mut App, tx: &mut Tx) {
    apply_event(s, Event::RevealNow, tx);
}

/// Notifies the splash that first-launch onboarding created and opened the default-project draft
/// (finishes any remaining stroke draw then transitions to the 300 ms ease-out fade into New Session,
/// or skips straight to `Revealed` under reduced motion or open Settings).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn onboarding_settled(s: &mut App, tx: &mut Tx) {
    if s.settings_open() {
        reveal_now(s, tx);
        return;
    }
    apply_event(
        s,
        Event::DraftReady {
            now: Instant::now(),
            reduced_motion: s.effective_reduced_motion_now(),
            target_stamp: fade_target_stamp(s),
        },
        tx,
    );
}

/// Per-frame poll advancing the stroke draw, 30 s hydration cap, instant reveals, and 350 ms fade.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let Some(slot) = s.kernel.slots.try_untracked(&SPLASH) else {
        return false;
    };
    let current = slot.state.get();
    if current == State::Revealed {
        disarm_wake(slot, tx);
        return false;
    }
    let now = Instant::now();
    let reduced_motion = s.effective_reduced_motion_now();
    let event = match current {
        State::Booting => Event::Activate { show: should_show(s), now, reduced_motion },
        State::Hydrating { .. }
            if should_reveal_immediately(s) || !crate::launch::onboarding::is_pending() =>
        {
            Event::RevealNow
        }
        State::Hydrating { .. } => Event::Tick { now, reduced_motion },
        State::FinishingDraw { target_stamp, .. } if should_abort_fade(s, target_stamp) => {
            Event::RevealNow
        }
        State::FinishingDraw { .. } => Event::Tick { now, reduced_motion },
        State::Fading { target_stamp, .. } if should_abort_fade(s, target_stamp) => Event::RevealNow,
        State::Fading { .. } => Event::Tick { now, reduced_motion },
        State::Revealed => return false,
    };
    let mut state = current;
    let effects = step(&mut state, event);
    slot.state.set(state);
    let mut armed = false;
    let mut changed = false;
    for effect in effects {
        match effect {
            Effect::WakeAfter(dur) => {
                arm_wake(slot, dur, tx);
                armed = true;
            }
            Effect::Repaint => changed = true,
        }
    }
    if !armed && state == State::Revealed {
        disarm_wake(slot, tx);
    }
    changed
}

/// Computes the exact `[x, y, w, h]` of the New Session wordmark in `inner` view points, matching
/// `draft.rs` (`48 + (0.25375 * panel_h - 48).max(0)`) and `features/egg/src/lib.rs::Geo::stage`
/// (`78×14` whole-point pitch grid rounded inside `panel`) so the splash outline and New Session
/// wordmark overlap with zero horizontal, vertical, or scale shift.
#[cfg(not(target_arch = "wasm32"))]
fn wordmark_rect(s: &App, cx: &Cx<App>, safe: [f32; 4]) -> ([f32; 2], [f32; 4]) {
    let (raw_w, raw_h) = cx.window_size();
    let win_w = (if raw_w > 0.0 { raw_w } else { 1280.0 } - safe[1] - safe[3]).max(0.0);
    let win_h = (if raw_h > 0.0 { raw_h } else { 800.0 } - safe[0] - safe[2]).max(0.0);
    let c = super::chrome();
    let inset = if s.narrow() { 1.0 } else { 8.0 };
    let sidebar_open = *s.sidebar_open && s.shows_sidebar();
    let main_x = match *s.gestures.sidebar_drag {
        super::sidebar::Resize::Dragging(from) if sidebar_open => from,
        _ => s.sidebar_shown_w(),
    };
    let main = [main_x, c.main_top()];
    let rtl = super::ui_direction() == Direction::Rtl;
    let fallback_panel = [
        if rtl { inset } else { main_x + inset },
        c.top(),
        (win_w - main_x - 2.0 * inset).max(0.0),
        (win_h - c.top() - (8.0 + c.foot())).max(0.0),
    ];
    let [panel_x, panel_y, panel_w, panel_h] = cx
        .layout("panel")
        .filter(|r| r[2] > 0.0 && r[3] > 0.0)
        .map(|r| [r[0] - safe[3], r[1] - safe[0], r[2], r[3]])
        .unwrap_or(fallback_panel);
    let draft_h = cx
        .layout("draft")
        .filter(|r| r[3] > 0.0)
        .map(|r| r[3])
        .unwrap_or_else(|| if *s.diag.debug { (panel_h - 28.0).max(0.0) } else { panel_h });
    if panel_w <= 48.0 || draft_h <= 0.0 {
        return (main, [0.0; 4]);
    }
    let pw = f64::from(panel_w);
    let bw = 0.8 * (pw - 48.0).min(720.0);
    let bh = bw * (f64::from(WORDMARK_VIEW_H) / f64::from(WORDMARK_VIEW_W));
    let content = (pw - 48.0).min(880.0);
    let bx = 24.0 + (pw - 48.0 - content) / 2.0 + (content - bw) / 2.0;
    let by = f64::from(48.0 + (0.25375 * draft_h - 48.0).max(0.0));
    let pitch = (bw / 78.0).round().max(3.0);
    let stage_w = pitch * 78.0;
    let stage_h = pitch * 14.0;
    let stage_x = (bx + (bw - stage_w) / 2.0).round();
    let stage_y = (by + (bh - stage_h) / 2.0).round();
    (main, [panel_x + stage_x as f32, panel_y + stage_y as f32, stage_w as f32, stage_h as f32])
}

/// Builds the 8-path `234×42` outlined OpenCode wordmark trimmed to normalized `progress` (`0..=1`),
/// matching SVG `pathLength="1"` (`wordmark.tsx:24-56`, `splash.css:1-14`) with a non-scaling `1.0`
/// stroke (`Shape::view_box` preserves point stroke width).
#[cfg(not(target_arch = "wasm32"))]
fn wordmark_shape(color: Color, progress: f32) -> Shape {
    let paths = wordmark_paths();
    let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);
    let p = progress.clamp(0.0, 1.0);
    if p <= 0.0 {
        return Shape::new().view_box(WORDMARK_VIEW_W, WORDMARK_VIEW_H);
    }
    if p >= 1.0 {
        let mut shape = Shape::with_capacity(15).view_box(WORDMARK_VIEW_W, WORDMARK_VIEW_H);
        for path in paths {
            shape = shape.stroke_path_styled(path, 1.0, &style, color);
        }
        return shape;
    }
    let mut combined = Shape::with_capacity(15).view_box(WORDMARK_VIEW_W, WORDMARK_VIEW_H);
    for path in paths {
        let letter = Shape::new().stroke_path_styled(path, 1.0, &style, color).drawn(p);
        combined.ops.extend(letter.ops);
    }
    combined
}

/// Renders the full-window first-launch splash overlay while `Hydrating`, `FinishingDraw`, or
/// `Fading`; returns `None` once revealed so returning users incur zero layout or paint overhead.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn view(s: &App, p: &Pal, cx: &Cx<App>, safe: [f32; 4], reduced_motion: bool) -> Option<El> {
    let slot = s.kernel.slots.try_untracked(&SPLASH)?;
    let now = Instant::now();
    let mut state = slot.state.get();
    if state == State::Booting {
        for _ in step(&mut state, Event::Activate { show: should_show(s), now, reduced_motion }) {}
        slot.state.set(state);
    }
    let (draw_started, draw_done, opacity, fading) = match state {
        State::Booting | State::Revealed => return None,
        State::Hydrating { started, draw } => {
            if should_reveal_immediately(s) {
                for _ in step(&mut state, Event::RevealNow) {}
                slot.state.set(state);
                return None;
            }
            (started, draw == DrawPhase::Complete, 1.0, false)
        }
        State::FinishingDraw { draw_started, target_stamp } => {
            if should_abort_fade(s, target_stamp) || reduced_motion {
                for _ in step(&mut state, Event::RevealNow) {}
                slot.state.set(state);
                return None;
            }
            (draw_started, false, 1.0, false)
        }
        State::Fading { draw_started, started, target_stamp } => {
            if should_abort_fade(s, target_stamp) || reduced_motion {
                for _ in step(&mut state, Event::RevealNow) {}
                slot.state.set(state);
                return None;
            }
            let t = (now.saturating_duration_since(started).as_secs_f32() / FADE_DURATION_SECS).clamp(0.0, 1.0);
            let opacity = (1.0 - Easing::EASE_OUT.eval(t)).clamp(0.0, 1.0);
            (draw_started, true, opacity, true)
        }
    };

    let progress = if reduced_motion || draw_done {
        1.0
    } else {
        let t = (now.saturating_duration_since(draw_started).as_secs_f32() * 1000.0 / DRAW_DURATION_MS)
            .clamp(0.0, 1.0);
        Easing::EASE_OUT.eval(t)
    };

    let c = super::chrome();
    let top_pad = c.top();
    let (main, [mark_x, mark_y, mark_w, mark_h]) = wordmark_rect(s, cx, safe);

    let stroke = p.icon_faint.alpha(p.icon_faint.a * 0.5);
    let mark = (mark_w > 0.0 && mark_h > 0.0).then(|| {
        // Match `main-content`'s `.paint_contained(main)` so fractional-DPI pixel snapping aligns
        // the splash outline with `draft.rs` / `egg::view::wordmark` to 0 px.
        el().key("first-launch-splash-stage")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .dir(Direction::Ltr)
            .unmirrored()
            .paint_contained(main)
            .child(
                canvas(wordmark_shape(stroke, progress))
                    .key("first-launch-splash-mark")
                    .absolute(mark_x, mark_y)
                    .size(mark_w, mark_h)
                    .dir(Direction::Ltr)
                    .unmirrored(),
            )
    });

    let mut overlay = el()
        .key("first-launch-splash")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .paint_order(100)
        .fill(p.bg_base)
        .opacity(opacity)
        .opacity_motion(Anim::INSTANT)
        .transition(Transition::none())
        .a11y_hidden()
        .children((!fading).then(|| {
            el().key("first-launch-splash-drag")
                .pin(Some(0.0), Some(0.0), Some(c.caption_w), None)
                .h(top_pad)
                .titlebar_drag()
                .unmirrored()
        }))
        .children(mark);
    if fading {
        overlay = overlay.inert();
    }
    Some(overlay)
}
