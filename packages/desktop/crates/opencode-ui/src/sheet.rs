//! Desktop's narrow-window drawer (`mobile-drawer.tsx`, `mobile-drawer.css`): a sheet from the
//! window's bottom over a scrim, 16 pt top corners on the deep background with the overlay
//! elevation, a 28 pt handle row with its 32 × 4 pill, 12 pt sides and foot. It slides up over
//! 240 ms and back down over 200 on `cubic-bezier(0.2, 0.8, 0.2, 1)`; the scrim fades in over
//! 240 ms ease-out and out over 200 ease-in. The host says whether it is `leaving` (sliding out
//! by `travel`, its height at the last layout) and what a press on the scrim does.

use rune::{Curve, Drag, Easing, El, Phase, Spring, SpringPair, Transition, Tx, col, el};

use crate::palette::{Elevate as _, Pal};
use crate::virtual_key::with_prefixed_key;

/// The slide in (`transform 240ms`).
pub const SLIDE_IN: f32 = 0.24;
/// The slide out (`[data-closing] { transition-duration: 200ms }`).
pub const SLIDE_OUT: f32 = 0.2;

const SLIDE: Easing = Easing::cubic(0.2, 0.8, 0.2, 1.0);
const HANDLE_H: f32 = 28.0;
const PAD: f32 = 12.0;

fn metrics(win_h: f32) -> ([f32; 4], f32, f32, f32) {
    let safe = crate::style::safe_area();
    let [top, _, bottom, _] = safe;
    let kb = crate::style::keyboard_inset();
    let bleed_bottom = (bottom - kb).max(0.0);
    let avail_h = (win_h - top - kb).max(0.0);
    let safe_h = (win_h - top - bottom.max(kb)).max(0.0);
    let max_h = (safe_h * 0.75 + bleed_bottom).min((avail_h - 16.0).max(0.0));
    (safe, kb, bleed_bottom, max_h)
}

/// Maximum height available to a sheet's `content` in a window `win_h` tall,
/// after the drag handle, bottom padding, safe-area insets, and open keyboard.
pub fn content_max_h(win_h: f32) -> f32 {
    let (_, _, bleed_bottom, max_h) = metrics(win_h);
    (max_h - HANDLE_H - (PAD + bleed_bottom)).max(0.0)
}

/// The scrim and the sheet keyed `key` holding `content`, in a window `win_h` tall.
pub fn sheet<S: 'static>(p: &Pal, key: &str, leaving: bool, travel: f32, win_h: f32, content: El, dismiss: fn(&mut S, &mut Tx)) -> Vec<El> {
    draggable_sheet(p, key, leaving, travel, win_h, content, dismiss, None, handle(p))
}

/// A hand on a sheet's handle. Corvu's bottom drawer has two snap points (closed/open). A drag is
/// owned by a specific handle, not whichever drawer happens to exist when the finger comes up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Pull {
    #[default]
    Rest,
    Held { key: &'static str, dy: f32, start: rune::time::Instant },
}

impl Pull {
    pub fn clear(&mut self, key: &str) {
        if matches!(self, Self::Held { key: owner, .. } if *owner == key) {
            *self = Self::Rest;
        }
    }

    /// The offset of the sheet keyed `key` while a hand holds its handle.
    pub fn offset(self, key: &str) -> Option<f32> {
        match self {
            Self::Held { key: owner, dy, .. } if owner == key => Some(dy),
            _ => None,
        }
    }

    /// Follows one drag event on `key`'s handle for a sheet `height` tall; true when the release
    /// should dismiss it (far or fast enough).
    pub fn step(&mut self, key: &'static str, d: &Drag, height: f32, zoom: f32) -> bool {
        let offset = (d.dy / zoom).clamp(0.0, height.max(0.0));
        match (*self, d.phase) {
            (_, Phase::Down) => *self = Self::Held { key, dy: 0.0, start: rune::time::Instant::now() },
            (Self::Held { key: owner, start, .. }, Phase::Move) if owner == key => *self = Self::Held { key, dy: offset, start },
            (Self::Held { key: owner, start, .. }, Phase::Up) if owner == key => {
                *self = Self::Rest;
                let pixels_per_ms = offset / (start.elapsed().as_secs_f32() * 1000.0).max(1.0);
                return !d.cancelled() && offset * pixels_per_ms.max(1.0) > height * 0.5;
            }
            _ => {}
        }
        false
    }
}

pub fn handle(p: &Pal) -> El {
    el().key("handle").w_full().h(HANDLE_H).min_h(HANDLE_H).center().child(el().size(32.0, 4.0).radius(2.0).fill(p.q.border_strong))
}

/// A hand moving the handle owns the offset until release; the opening/closing transaction
/// otherwise owns it. The panel's children (especially lists) retain their own touch gestures.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn draggable_sheet<S: 'static>(p: &Pal, key: &str, leaving: bool, travel: f32, win_h: f32, content: El, dismiss: fn(&mut S, &mut Tx), drag: Option<f32>, handle: El) -> Vec<El> {
    let (scrim, panel) = draggable_sheet_parts(p, key, leaving, travel, win_h, content, drag, handle);
    vec![
        scrim.on_press(move |s: &mut S, tx: &mut Tx| dismiss(s, tx)),
        // Presses inside stay inside.
        panel.on_press(|_: &mut S| {}),
    ]
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draggable_sheet_parts(p: &Pal, key: &str, leaving: bool, travel: f32, win_h: f32, content: El, drag: Option<f32>, handle: El) -> (El, El) {
    // On a phone the scrim covers the whole screen and the sheet runs under the side and bottom
    // insets to the screen's edge, its content clear of them (the layer sits inside the safe area).
    // While an on-screen keyboard is open, lift the sheet above it and keep its top clear of the
    // top safe area (Dynamic Island / status bar).
    let ([top, right, bottom, left], kb, bleed_bottom, max_h) = metrics(win_h);
    let fade = if leaving { Curve::tween(SLIDE_OUT, Easing::cubic(0.42, 0.0, 1.0, 1.0)) } else { Curve::tween(SLIDE_IN, Easing::cubic(0.0, 0.0, 0.58, 1.0)) };
    let mut scrim = with_prefixed_key(key, "-scrim", |k| el().key(k))
        .pin(Some(-left), Some(-top), Some(-right), Some(-bottom))
        .fill(p.scrim)
        .opacity(if leaving { 0.0 } else { 1.0 - drag.unwrap_or(0.0) / travel.max(1.0) })
        .opacity_motion(fade)
        .transition(Transition::asymmetric(Transition::opacity().springs(SpringPair::new(Spring::new(SLIDE_IN, 0.0), Spring::NONE)), Transition::none()));
    let panel = col()
        .key(key)
        .role("dialog")
        .pin(Some(-left), None, Some(-right), Some(kb - bottom))
        .max_h(max_h)
        .pl(PAD + left)
        .pr(PAD + right)
        .pb(PAD + bleed_bottom)
        .corners([16.0, 16.0, 0.0, 0.0]);
    let mut panel = if crate::glass::is_active() {
        crate::glass::apply(panel, crate::glass::GlassTier::Menu)
    } else {
        panel.fill(p.bg_deep).elevate(p.overlay)
    }
    .no_window_drag()
        .offset(0.0, if leaving { travel } else { drag.unwrap_or(0.0) })
        .offset_motion(Curve::tween(if leaving { SLIDE_OUT } else { SLIDE_IN }, SLIDE))
        .transition(Transition::asymmetric(
            Transition::move_edge(rune::Edge::Bottom).springs(SpringPair::new(Spring::new(SLIDE_IN, 0.0), Spring::NONE)),
            Transition::none(),
        ))
        .child(handle)
        .child(content);
    if leaving {
        scrim = scrim.inert();
        panel = panel.inert();
    }
    (scrim, panel)
}
