//! Window, pointer, and keyboard input for the new-session egg. Points are relative to the panel.

use std::time::Duration;

use rune::Tx;

use crate::pins::Pins;
use crate::wordmark::State;
use crate::{EggHost, Geo, Live, brick, gpu, lodger, with_game, wordmark};

/// The palette's Play Brick Breaker: the egg played as a pointer would, one step a frame. It
/// pulls the lodger out of the `e` (`Pull`), waits for it to perch (`Perch`), then carries it
/// onto the composer from where it perched (`Carry`) and lets go there.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Auto {
    #[default]
    Off,
    Pull(u8),
    Perch,
    Carry { from: [f64; 2], step: u8 },
}

/// The pull's and the carry's frames: as long as a quick drag's.
const PULL: u8 = 12;
const CARRY: u8 = 18;

/// The window went off screen or came back (`App::on_visibility`). Back, the egg carries on from
/// where its clock is, as Desktop's loops do: timed moves land where they'd be, physics takes one
/// clamped step.
pub fn visibility(s: &mut dyn EggHost, shown: bool, tx: &mut Tx) {
    let egg = s.egg_mut();
    egg.off_screen = !shown;
    if shown && egg.live.is_some() {
        tx.wake_after(Duration::ZERO);
    }
}

/// The game mounts as the lodger lands on the composer (`selectBrickBreaker`): the composer fades
/// and its focus goes, the pins hurry home, and the ball starts where the lodger is.
fn start_game(live: &mut Live, now: f64, tx: &mut Tx) {
    if live.game.is_some() || !wordmark::brick_breaker(live.state) { return; }
    let geo = live.geo.get();
    let Some(c) = geo.composer else { return };
    // The composer as drawn: sunk under the lodger by however far its hint has run (Desktop
    // reads the form's transformed rect).
    let p = live.sink.value(now);
    let [cx, cy] = geo.wrap.map_or([c[0] + c[2] / 2.0, c[1] + c[3] / 2.0], |w| [w[0] + w[2] / 2.0, w[1] + w[3] / 2.0]);
    let s = 1.0 - 0.015 * p;
    let composer = brick::Box { x: cx + (c[0] - cx) * s, y: cy + (c[1] - cy) * s + 3.0 * p, w: c[2] * s, h: c[3] * s, r: geo.radius };
    live.game = Some(Box::new(brick::Game::new(now, geo.panel[2], geo.panel[3], Some(geo.logo), composer, live.lodger.ball_at())));
    if let Some(b) = live.board.as_deref_mut() { b.pins.play(now, &mut live.rng); b.wake(now); }
    live.page.composer_hidden = true;
    // The composer's focus goes (`wrap.inert`); the game's surface takes the keys.
    tx.focus("egg-game", false);
}

fn ensure_live_at(s: &mut dyn EggHost, geo: Geo, now: f64) -> Option<&mut Live> {
    if s.egg().live.is_none() {
        if !s.is_gpu_renderer() || !gpu::on_gpu() { return None; }
        let still = s.reduced_motion();
        s.egg_mut().live = Some(Box::new(Live::new(now, geo, still)));
    }
    s.egg_mut().live.as_deref_mut()
}

fn board_wake(live: &mut Live, now: f64, tx: Option<&mut Tx>, f: impl FnOnce(&mut Pins)) {
    if let Some(b) = live.board.as_deref_mut() {
        f(&mut b.pins);
        b.wake(now);
        if let Some(tx) = tx { tx.wake_after(Duration::ZERO); }
    }
}

/// The pointer moved over the "e"'s reach or the grip, the egg not necessarily out yet: it wakes
/// once the eyes would show.
pub fn pointer_move_at(s: &mut dyn EggHost, geo: Geo, x: f64, y: f64, tx: &mut Tx) {
    if s.egg().live.is_none() {
        let stage = geo.stage();
        let (ux, uy) = ((x - stage.x) / stage.k, (y - stage.y) / stage.k);
        if (ux - lodger::HOLE[0]).hypot(uy - lodger::HOLE[1]) >= 24.0 || ensure_live_at(s, geo, tx.clock()).is_none() {
            return;
        }
        tx.instant();
    } else {
        tx.live_only();
    }
    pointer_move(s, x, y, tx);
}

/// The pointer moved over the panel.
pub fn pointer_move(s: &mut dyn EggHost, x: f64, y: f64, tx: &mut Tx) {
    let now = tx.clock();
    let Some(live) = s.egg_mut().live.as_deref_mut() else { return };
    if live.lodger.pointer_move(x, y, now, live.state) || live.lodger.frames.is_running() {
        tx.wake_after(Duration::ZERO);
    }
    if let Some(g) = live.game.as_deref_mut() { g.pointer_move(x); }
    board_wake(live, now, Some(tx), |p| p.pointer_move(x, y));
}

/// The pointer came into the panel: the board takes its first point as where it was too, so
/// the entry adds no speed (`onEnter`); the next move gives it.
pub fn pointer_entered(s: &mut dyn EggHost, tx: &mut Tx) {
    let Some(live) = s.egg_mut().live.as_deref_mut() else { return };
    board_wake(live, tx.clock(), Some(tx), Pins::pointer_entered);
    tx.live_only();
}

/// The pointer left the panel.
pub fn pointer_leave(s: &mut dyn EggHost, tx: &mut Tx) {
    let now = tx.clock();
    let Some(live) = s.egg_mut().live.as_deref_mut() else { return };
    live.lodger.pointer_leave(now, live.state);
    board_wake(live, now, None, Pins::pointer_leave);
    tx.wake_after(Duration::ZERO);
    tx.live_only();
}

/// A press on the grip: the lodger is grabbed.
pub fn grab_at(s: &mut dyn EggHost, geo: Geo, x: f64, y: f64, tx: &mut Tx) {
    let now = tx.clock();
    let Some(live) = ensure_live_at(s, geo, now) else { return };
    tx.instant();
    let composer = live.geo.get().composer.map(|[x, y, w, h]| [x, y, x + w, y + h]);
    if live.with_lodger(now, |l, sn| l.grab(x, y, now, composer, sn)) {
        tx.wake_after(Duration::ZERO);
    }
}

/// The grip was let go (or the press was taken away).
pub fn release(s: &mut dyn EggHost, tx: &mut Tx) {
    let now = tx.clock();
    let Some(live) = s.egg_mut().live.as_deref_mut() else { return };
    live.with_lodger(now, |l, sn| l.release(now, sn));
    start_game(live, now, tx);
    tx.wake_after(Duration::ZERO);
}

/// A press on the panel off its controls: the board knocks pins out, or the game serves.
pub fn panel_press(s: &mut dyn EggHost, x: f64, y: f64, tx: &mut Tx) {
    let now = tx.clock();
    let Some(live) = s.egg_mut().live.as_deref_mut() else { return };
    if with_game(live, now, tx, false, |g, pins, lodger, s, rng, asks| g.press(now, pins, lodger, s, rng, asks)).is_some() {
        tx.wake_after(Duration::ZERO);
        return;
    }
    if let Some(b) = live.board.as_deref_mut() && b.pins.pointer_down(x, y, now, &mut live.rng, &mut live.cues) {
        b.wake(now);
        tx.wake_after(Duration::ZERO);
    }
}

pub fn panel_release(s: &mut dyn EggHost) {
    if let Some(b) = s.egg_mut().live.as_deref_mut().and_then(|l| l.board.as_deref_mut()) { b.pins.pointer_up(); }
}

/// A key going down or up while Brick Breaker plays, as Desktop reads `KeyboardEvent.key`:
/// the arrows, `a` and `d`, Space, Escape. True when the game took it.
pub fn game_key(s: &mut dyn EggHost, ev: &rune::KeyEvent, down: bool, tx: &mut Tx) -> bool {
    use brick::GameKey;
    let key = match &ev.key {
        rune::Key::Escape => GameKey::Escape,
        rune::Key::Left => GameKey::Left,
        rune::Key::Right => GameKey::Right,
        rune::Key::Up => GameKey::Serve,
        rune::Key::Text(t) if t == "a" => GameKey::Left,
        rune::Key::Text(t) if t == "d" => GameKey::Right,
        rune::Key::Text(t) if t == " " => GameKey::Serve,
        _ => return false,
    };
    let now = tx.clock();
    let Some(live) = s.egg_mut().live.as_deref_mut() else { return false };
    let Some(took) = with_game(live, now, tx, false, |g, pins, lodger, s, rng, asks| g.key(key, down, now, pins, lodger, s, rng, asks)) else {
        return false;
    };
    tx.wake_after(Duration::ZERO);
    took
}

/// The window lost focus: the game lets held keys go, the board ends a drag.
pub fn blur(s: &mut dyn EggHost) {
    let Some(live) = s.egg_mut().live.as_deref_mut() else { return };
    if let Some(g) = live.game.as_deref_mut() { g.blur(); }
    if let Some(b) = live.board.as_deref_mut() { b.pins.pointer_up(); }
}

// The keyboard's way in. Desktop has none: the egg is the pointer's alone. Here the palette
// plays it the way a hand would, and the game then takes the keys as Desktop's does.

/// The draft page shows, the lodger is in the "e" or perched with no game yet, and the egg has
/// been found in this run: an Easter egg the palette lists isn't hidden. Under Reduce Motion there's
/// no game to play (`wordmark-machine.ts:209`).
pub fn can_play_command(s: &dyn EggHost) -> bool {
    let egg = s.egg();
    egg.found
        && !s.reduced_motion()
        && s.is_draft_route()
        && egg.live.as_deref().is_none_or(|l| l.auto == Auto::Off && matches!(l.state, State::Hidden | State::Idle { .. }))
}

/// Runs the palette's "Play Brick Breaker" command: pulls the lodger out and carries it onto the
/// composer as a hand would.
pub fn run_play_command(s: &mut dyn EggHost, tx: &mut Tx) {
    let rest = s.egg().rest.get();
    let Some(live) = ensure_live_at(s, rest, tx.clock()) else { return };
    live.auto = match live.state {
        State::Hidden => Auto::Pull(0),
        State::Idle { .. } => Auto::Perch,
        _ => return,
    };
    tx.instant();
    tx.wake_after(Duration::ZERO);
}

/// Enter or Space on the "e" (or the perched lodger): the palette's play.
pub fn grip_key(s: &mut dyn EggHost, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    let press = matches!(&ev.key, rune::Key::Enter) || matches!(&ev.key, rune::Key::Text(t) if t == " ");
    if press {
        run_play_command(s, tx);
    }
    press
}

/// One step of the palette's play: the pointer's press, move or release for this frame.
pub(super) fn drive(s: &mut dyn EggHost, tx: &mut Tx) {
    let Some(live) = s.egg().live.as_deref() else { return };
    let (auto, state, geo, still) = (live.auto, live.state, live.geo.get(), live.lodger.still);
    let grip = live.lodger.to_panel(lodger::HOLE[0], lodger::HOLE[1]);
    let perch = live.lodger.to_panel(live.lodger.c.x, live.lodger.c.y - 5.0);
    let next = match auto {
        Auto::Off => return,
        Auto::Pull(0) => { grab_at(s, geo, grip[0], grip[1], tx); Auto::Pull(1) }
        // A long enough pull pops it before the press ends; a short one snaps it back.
        Auto::Pull(_) if matches!(state, State::Show { .. } | State::Idle { .. }) => { release(s, tx); Auto::Perch }
        Auto::Pull(_) if state != State::Drag => Auto::Off,
        Auto::Pull(n) if n <= PULL => {
            let u = f64::from(n) / f64::from(PULL);
            pointer_move(s, grip[0] + 160.0 * u, grip[1] + 80.0 * u, tx);
            Auto::Pull(n + 1)
        }
        Auto::Pull(_) => { release(s, tx); Auto::Perch }
        Auto::Perch => match state {
            // Under Reduce Motion a drop on the composer plays nothing: the lodger stays perched.
            State::Idle { .. } if still => Auto::Off,
            State::Idle { .. } => { grab_at(s, geo, perch[0], perch[1], tx); Auto::Carry { from: perch, step: 1 } }
            State::Show { .. } | State::Hop { .. } | State::Return { .. } => Auto::Perch,
            _ => Auto::Off,
        },
        Auto::Carry { .. } if !matches!(state, State::Carry { .. }) => Auto::Off,
        Auto::Carry { from, step } if step <= CARRY => {
            let to = geo.composer.map_or(from, |[x, y, w, h]| [x + w / 2.0, y + h / 2.0]);
            let u = f64::from(step) / f64::from(CARRY);
            pointer_move(s, from[0] + (to[0] - from[0]) * u, from[1] + (to[1] - from[1]) * u, tx);
            Auto::Carry { from, step: step + 1 }
        }
        Auto::Carry { .. } => { release(s, tx); Auto::Off }
    };
    if let Some(live) = s.egg_mut().live.as_deref_mut() {
        live.auto = next;
    }
}
