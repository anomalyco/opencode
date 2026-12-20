//! The open diagram over a scrim: drawn again for the window, not the column (so a wide
//! flowchart isn't turned on its side or shrunk as it was there), in a card like the reply's
//! whose padding and border stay their size while the drawing scales with `El::scale`. It
//! mounts over its card in the reply, the drawing fitted inside, then springs to the middle of
//! the window, sized to fit; closing springs it back there before it goes. Mouse wheels, pinches,
//! trackpad scrolls and drags move or zoom it at once, on the fingers.

use opencode_ui::widgets::file_diagram_key;
use rune::{Cx, Drag, El, Phase as Pointer, Spring, SpringPair, Transition, Tx, WheelEvent, el};
use rune_kit::image_zoom::math::wheel_zoom_factor;

use super::{Gesture, Open, Origin, Phase};
use crate::TimelineHost;
use crate::palette::Pal;

/// Points of the card's padding (`rune_mermaid`'s card) on each side of its drawing.
const CARD_PAD: f32 = 16.0;
/// The most a fitted drawing grows; past that only a mouse wheel, pinch or ⌘+ makes it bigger.
const FIT_MAX: f32 = 2.0;
/// The least and most the drawing draws at, as a multiple of its full size.
const SCALE_MIN: f32 = 0.2;
const SCALE_MAX: f32 = 8.0;
/// Points of the drawing that stay in the window however far it's panned.
const KEEP: f32 = 64.0;

/// What the open diagram was last fitted to, in the zoomed shell's points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fit {
    /// The scale that fits the drawing's card in the window, at zoom 1.
    pub k: f32,
    pub win: [f32; 2],
    /// The drawing's full size.
    pub size: [f32; 2],
}

impl Fit {
    /// The drawing's scale and top-left at `zoom` times the fit, `pan` points from the middle.
    pub fn place(&self, zoom: f32, pan: [f32; 2]) -> (f32, [f32; 2]) {
        let k = self.k * zoom;
        let centred = |i: usize| (self.win[i] - k * self.size[i]) / 2.0;
        (k, [centred(0) + pan[0], centred(1) + pan[1]])
    }

    /// `pan` held so at least [`KEEP`] points of the drawing stay in the window.
    fn clamp(&self, zoom: f32, pan: [f32; 2]) -> [f32; 2] {
        let k = self.k * zoom;
        let axis = |i: usize| {
            let reach = ((self.win[i] + k * self.size[i]) / 2.0 - KEEP.min(k * self.size[i])).max(0.0);
            pan[i].clamp(-reach, reach)
        };
        [axis(0), axis(1)]
    }

    /// The card around the drawing at `zoom` and `pan`: its padding stays its size.
    pub fn card(&self, zoom: f32, pan: [f32; 2]) -> [f32; 4] {
        let (k, [x, y]) = self.place(zoom, pan);
        [x - CARD_PAD, y - CARD_PAD, k * self.size[0] + 2.0 * CARD_PAD, k * self.size[1] + 2.0 * CARD_PAD]
    }

    /// Whether `(x, y)` is on the card at `zoom` and `pan`.
    pub fn hits(&self, zoom: f32, pan: [f32; 2], x: f32, y: f32) -> bool {
        let [cx, cy, w, h] = self.card(zoom, pan);
        x >= cx && y >= cy && x <= cx + w && y <= cy + h
    }
}

/// The box a card fits in, in a `win` window: inside 56 points top and bottom and 3% of the
/// width (20 to 48 points) at the sides, as the image viewer fits a still.
fn room(win: [f32; 2]) -> [f32; 2] {
    let side = (win[0] * 0.03).clamp(8.0, 36.0) + 12.0;
    [(win[0] - 2.0 * side).max(1.0), (win[1] - 2.0 * 56.0).max(1.0)]
}

/// The scale that fits a drawing of `size` in a `win` window with its card's padding around it.
pub fn fit_scale(win: [f32; 2], size: [f32; 2]) -> f32 {
    let [bw, bh] = room(win);
    contain([bw, bh], size).min(FIT_MAX)
}

/// The scale that fits `size` inside a card `box_` points big, padding and all.
fn contain(box_: [f32; 2], size: [f32; 2]) -> f32 {
    let inner = |i: usize| (box_[i] - 2.0 * CARD_PAD).max(1.0) / size[i].max(1.0);
    inner(0).min(inner(1))
}

mod ops {
    use rune::Tx;

    use super::super::Diagrams;
    use crate::TimelineHost;

    pub(super) trait LightboxOps: 'static {
        fn diagrams(&self) -> &Diagrams;
        fn diagrams_mut(&mut self) -> &mut Diagrams;
        fn reduced_motion(&self) -> bool;
        fn close(&mut self, tx: &mut Tx);
    }

    const _: Option<&dyn LightboxOps> = None;

    impl<S: TimelineHost> LightboxOps for S {
        fn diagrams(&self) -> &Diagrams { <S as TimelineHost>::diagrams(self) }
        fn diagrams_mut(&mut self) -> &mut Diagrams { <S as TimelineHost>::diagrams_mut(self) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn close(&mut self, tx: &mut Tx) { super::super::close(self, tx); }
    }
}

/// The flight out and back: the image viewer's spring (its knob).
#[inline]
pub(super) fn flight<S: TimelineHost>(s: &S) -> Spring { flight_in(s.knobs()) }

#[inline(never)]
fn flight_in(knobs: &rune_knobs::Knobs) -> Spring {
    let secs = knobs.get(&crate::knobs::IMAGE_FLIGHT);
    let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
    Spring::try_new(secs, 0.0).unwrap_or(Spring::NONE)
}

/// Scales the open diagram by `by` about `(x, y)`, which stays under the pointer.
#[inline]
pub fn pinch<S: TimelineHost>(s: &mut S, by: f32, x: f32, y: f32) { zoom_about(s, by, x, y); }

/// Moves the open diagram `(dx, dy)` points.
#[inline]
pub fn pan<S: TimelineHost>(s: &mut S, dx: f32, dy: f32) { pan_by(s, dx, dy); }

#[inline(never)]
fn zoom_about(s: &mut dyn ops::LightboxOps, by: f32, x: f32, y: f32) -> bool {
    if !by.is_finite() || by <= 0.0 || !x.is_finite() || !y.is_finite() {
        return false;
    }
    let fit = s.diagrams().fit.get();
    if fit.k <= 0.0 {
        return false;
    }
    let Some(o) = s.diagrams().open.as_ref().filter(|o| o.phase == Phase::Open) else {
        return false;
    };
    let (k, [cx, cy]) = fit.place(o.zoom, o.pan);
    let min_zoom = (SCALE_MIN / fit.k).min(1.0);
    let max_zoom = (SCALE_MAX / fit.k).max(1.0);
    let zoom = (o.zoom * by).clamp(min_zoom, max_zoom);
    if zoom == o.zoom {
        return false;
    }
    let k2 = fit.k * zoom;
    let at = [x - (x - cx) / k * k2, y - (y - cy) / k * k2];
    let (_, centred) = fit.place(zoom, [0.0, 0.0]);
    let pan = fit.clamp(zoom, [at[0] - centred[0], at[1] - centred[1]]);
    if let Some(o) = s.diagrams_mut().open.as_mut() {
        o.zoom = zoom;
        o.pan = pan;
    }
    true
}

#[inline(never)]
fn pan_by(s: &mut dyn ops::LightboxOps, dx: f32, dy: f32) -> bool {
    if !dx.is_finite() || !dy.is_finite() {
        return false;
    }
    let fit = s.diagrams().fit.get();
    let Some(o) = s.diagrams().open.as_ref().filter(|o| o.phase == Phase::Open) else {
        return false;
    };
    let pan = fit.clamp(o.zoom, [o.pan[0] + dx, o.pan[1] + dy]);
    if pan == o.pan {
        return false;
    }
    if let Some(o) = s.diagrams_mut().open.as_mut() {
        o.pan = pan;
    }
    true
}

/// Discrete mouse wheels (`!e.precise`) and Cmd/Ctrl + wheel zoom at the cursor while
/// pixel-precise trackpad scrolls, touchscreen pans, Shift + wheel, and horizontal-only tilt
/// wheels pan. Always returns `true` so scrolling over the overlay never leaks to the timeline
/// behind it.
#[inline(never)]
fn wheel(s: &mut dyn ops::LightboxOps, e: WheelEvent, tx: &mut Tx) -> bool {
    let mod_zoom = (e.mods.cmd || e.mods.ctrl) && !e.mods.alt;
    let mouse_zoom = !e.touch && !e.precise && !e.momentum && !e.mods.shift && !e.mods.alt && e.dy != 0.0;

    let changed = if mod_zoom || mouse_zoom {
        if !e.momentum && e.dy.is_finite() && e.dy != 0.0 {
            zoom_about(s, wheel_zoom_factor(-e.dy), e.x, e.y)
        } else {
            false
        }
    } else if e.dx != 0.0 || e.dy != 0.0 {
        pan_by(s, e.dx, e.dy)
    } else {
        false
    };

    if changed {
        tx.instant();
    } else {
        tx.live_only();
    }
    true
}

#[inline(never)]
fn step_tx(s: &dyn ops::LightboxOps, tx: &mut Tx) {
    if s.reduced_motion() {
        tx.instant();
    } else {
        tx.animated();
    }
}

/// ⌘+ and ⌘−: `by` times as big about the middle of the window, on the flight's spring.
#[inline]
pub(super) fn zoom_step<S: TimelineHost>(s: &mut S, by: f32, tx: &mut Tx) {
    zoom_step_inner(s, by, tx);
}

#[inline(never)]
fn zoom_step_inner(s: &mut dyn ops::LightboxOps, by: f32, tx: &mut Tx) {
    let [w, h] = s.diagrams().fit.get().win;
    zoom_about(s, by, w / 2.0, h / 2.0);
    step_tx(s, tx);
}

/// ⌘0: fitted and centred again.
#[inline]
pub(super) fn fit<S: TimelineHost>(s: &mut S, tx: &mut Tx) { fit_inner(s, tx); }

#[inline(never)]
fn fit_inner(s: &mut dyn ops::LightboxOps, tx: &mut Tx) {
    if let Some(o) = s.diagrams_mut().open.as_mut().filter(|o| o.phase == Phase::Open) {
        o.zoom = 1.0;
        o.pan = [0.0, 0.0];
    }
    step_tx(s, tx);
}

/// Smart magnify and a double-click on the card: fitted goes to twice as big about the
/// pointer, anything else back to fitted.
#[inline(never)]
fn toggle(s: &mut dyn ops::LightboxOps, x: f32, y: f32, tx: &mut Tx) {
    if s.diagrams().open.as_ref().is_some_and(|o| (o.zoom - 1.0).abs() < 0.01 && o.pan == [0.0, 0.0]) {
        zoom_about(s, 2.0, x, y);
        step_tx(s, tx);
    } else {
        fit_inner(s, tx);
    }
}

#[inline(never)]
fn drag(s: &mut dyn ops::LightboxOps, d: &mut Drag, tx: &mut Tx) {
    let fit = s.diagrams().fit.get();
    let Some(o) = s.diagrams_mut().open.as_mut() else { return };
    match d.phase {
        Pointer::Down => o.gesture = Gesture::Panning { last: [d.x, d.y] },
        Pointer::Move => {
            if let Gesture::Panning { last: [gx, gy] } = std::mem::replace(&mut o.gesture, Gesture::Panning { last: [d.x, d.y] }) {
                pan_by(s, d.x - gx, d.y - gy);
            }
        }
        Pointer::Up => {
            let (zoom, pan) = (o.zoom, o.pan);
            o.gesture = Gesture::Idle;
            let still = d.dx.hypot(d.dy) < 4.0 && !d.cancelled();
            if still && !fit.hits(zoom, pan, d.x, d.y) {
                s.close(tx);
            } else if still && d.clicks == 2 {
                toggle(s, d.x, d.y, tx);
            }
        }
    }
}

#[inline(never)]
fn lightbox_body(diagrams: &super::Diagrams, shell: [f32; 4], file_target: Option<[f32; 4]>, spring: Spring) -> Option<El> {
    let o = diagrams.open.as_ref()?;
    let win = [shell[2], shell[3]];
    let drawing = rune_kit::mermaid::drawing(&o.drawing.source, &o.drawing.style, room(win)[0])?;
    let fit = Fit { k: fit_scale(win, drawing.size), win, size: drawing.size };
    diagrams.fit.set(fit);
    // Read the card at both ends of the flight. Rune keeps its layout across
    // rebuilds but doesn't fire layout callbacks again for an unchanged rect.
    let target = match (o.phase, o.origin) {
        (Phase::Open, _) => None,
        (_, Origin::Reply(id)) => diagrams.seen.get(&id).map(|v| v.rect),
        (_, Origin::File(_)) => file_target,
    };
    let (card, k) = match target {
        Some([x, y, w, h]) => ([x - shell[0], y - shell[1], w, h], contain([w, h], drawing.size)),
        None => (fit.card(o.zoom, o.pan), fit.place(o.zoom, o.pan).0),
    };
    let inset = |i: usize| (card[2 + i] - k * drawing.size[i]) / 2.0;
    Some(
        el().key("diagram-lightbox")
            .role("dialog")
            .label_static(opencode_i18n::t!("rune.diagram.title"))
            .absolute(card[0], card[1])
            .size(card[2], card[3])
            .radius(6.0)
            .fill(drawing.surface)
            .border(0.5, drawing.surface_border)
            .clip_rounded(6.0)
            .motion(spring)
            .transition(Transition::none())
            .child(
                el().key("diagram-lightbox-drawing")
                    .absolute(inset(0), inset(1))
                    .size(drawing.size[0], drawing.size[1])
                    .origin(0.0, 0.0)
                    .scale(k)
                    .scale_motion(spring)
                    .child(drawing.el),
            ),
    )
}

#[inline(never)]
fn lightbox_stage_base() -> El {
    el().key("diagram-stage")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .transition(Transition::none())
}

#[inline(never)]
fn finish_lightbox_stage(p: &Pal, mut stage: El, body: El, open: bool) -> Vec<El> {
    if open {
        let fade = SpringPair::new(Spring::new(0.15, 0.0), Spring::new(0.12, 0.0));
        stage = stage.child(
            el().key("diagram-scrim")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(p.scrim)
                .transition(Transition::opacity().springs(fade)),
        );
    }
    vec![stage.child(body)]
}

/// The open diagram over the whole window: the scrim, and the card over it.
pub fn view<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
    let Some((phase, origin)) = s.diagrams().open.as_ref().map(|o| (o.phase, o.origin)) else {
        return Vec::new();
    };
    let shell = cx.layout("zoomed").or_else(|| cx.layout("window")).unwrap_or([0.0, 0.0, 1280.0, 820.0]);
    let file_target = match (phase, origin) {
        (Phase::Open, _) | (_, Origin::Reply(_)) => None,
        (_, Origin::File(id)) => cx.window_layout(&file_diagram_key(id)),
    };
    let Some(body) = lightbox_body(s.diagrams(), shell, file_target, flight(s)) else {
        return Vec::new();
    };
    let body = body.on_layout_tx(|s: &mut S, _, tx| {
        if !s.diagrams().open.as_ref().is_some_and(|o| o.phase == Phase::Opening) {
            tx.live_only();
            return;
        }
        if let Some(Open { phase, .. }) = &mut s.diagrams_mut().open {
            *phase = Phase::Open;
        }
        tx.animated();
    });
    let mut stage = lightbox_stage_base().modal_tx(false, |s: &mut S, tx: &mut Tx| {
        super::close(s, tx);
    });
    if !matches!(phase, Phase::Closing { .. }) {
        stage = stage
            // Desktop's `diagram-preview.tsx`: Cmd or Ctrl + wheel scales by `wheelZoomFactor` of
            // the browser's `deltaY`, which a macOS pinch is `-100 ln(1 + delta)` of.
            .on_magnify(|s: &mut S, e, tx| {
                let by = if e.wheel { wheel_zoom_factor(-e.delta * 200.0) } else { (1.0 + e.delta).max(0.01) };
                if zoom_about(s, by, e.x, e.y) {
                    tx.instant();
                } else {
                    tx.live_only();
                }
                true
            })
            .on_smart_magnify(|s: &mut S, x, y, tx| {
                toggle(s, x, y, tx);
                true
            })
            .on_wheel(|s: &mut S, e, tx| wheel(s, e, tx))
            .on_drag(|s: &mut S, d, tx| drag(s, d, tx));
    }
    finish_lightbox_stage(p, stage, body, phase == Phase::Open)
}
