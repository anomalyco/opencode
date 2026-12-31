//! Desktop's drop overlay (`composer/dropzone.tsx`) over the page while a file drag is over it:
//! the page frosts under a 1.5 pt blur that fades out toward the edges, then a wash, faint
//! diagonal stripes fading out from the centre, an upload badge, and a label for what the
//! selected model reads (images, PDFs, both or neither), as `attach_path` sends them. It fades in
//! and out over Desktop's 200 ms ease-out cubic, at once under Reduce Motion.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use rune::{Anim, Color, Curve, Easing, El, Spring, SpringPair, TextStyle, Transition, Tx, WakeKey, col, el, icon, text};
use rune_theme_opencode::icons as ic;
use session_view::palette::{Elevate as _, Pal};

pub use opencode_kit::model::AttachmentInput;

/// `backdrop-blur-[1.5px]`.
const BLUR: f32 = 1.5;
const LABEL: TextStyle = TextStyle::new(15.0, 530.0).lh(24.0);

/// `duration-200 ease-[cubic-bezier(0.215,0.61,0.355,1)]`.
pub fn fade() -> Curve {
    Curve::tween(0.2, Easing::cubic(0.215, 0.61, 0.355, 1.0))
}

/// The page's file drag, Desktop's `drag` half of the composer machine (`ComposerInteractionState`
/// `drag: "idle" | "active"`, `suggestions/machine.ts`) with the overlay's presence
/// (`createAnimatedPresence`, `runtime/presence-machine.ts`): files that just landed keep the
/// overlay up through the instant commit that attaches them, and once the drag has gone the
/// overlay stays for its 200 ms exit, its label as it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dropzone {
    #[default]
    Idle,
    /// A file drag is over the page (`drag.enter`).
    Over,
    Landed,
    /// The drag left or the drop settled: the content slides 4 pt down as it fades, until `due`.
    Leaving { due: Due, input: AttachmentInput },
}

/// When the exit ends, in the window clock's milliseconds (so the state stays `Eq`).
pub type Due = u64;

impl Dropzone {
    /// The overlay shows (`data-visible`).
    pub fn shown(self) -> bool {
        matches!(self, Dropzone::Over | Dropzone::Landed)
    }

    /// The overlay is on the page, showing or leaving (`presence.present()`).
    pub fn present(self) -> bool {
        self != Dropzone::Idle
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// The drag came over the page (`drag.enter`).
    Enter,
    /// The drag left (`drag.leave`) with the model reading `input`, at `now`.
    Leave { now: f64, input: AttachmentInput },
    Dropped,
    /// The frame after a drop (`drag.leave`).
    Settled { now: f64, input: AttachmentInput },
    /// The window clock reached `now`.
    Tick { now: f64 },
}

/// What the overlay's change asks of the frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    /// The overlay fades in.
    Fade,
    /// The overlay fades out, its exit ending at the time given (`linger`).
    FadeUntil(f64),
    /// The change lands at once: the chips a drop attached under the overlay, or the exit's end.
    Instant,
}

/// Object-safe host boundary for file drag-and-drop overlay transitions and rendering.
pub trait DropzoneHost: opencode_kernel::AppEnv {
    /// Current dropzone state (must not dirty `Tracked` cells).
    fn dropzone(&self) -> Dropzone;
    /// Mutable access to the dropzone state.
    fn dropzone_mut(&mut self) -> &mut Dropzone;
    /// What the selected model reads natively besides text (images, PDFs).
    fn attachment_input(&self) -> AttachmentInput;
    /// Attaches one dropped file path to the composer.
    fn attach_path(&mut self, path: &Path);
}

/// `duration-200`.
const EXIT: f64 = 0.2;
/// Unique even ASCII `WakeKey` (`b"dropzn_v"`, LSB `0`) for the dropzone overlay's exit timer.
const DROPZONE_WAKE_KEY: WakeKey = WakeKey::new(0x6472_6f70_7a6e_5f76);

pub fn step(state: &mut Dropzone, event: Event) -> Option<Effect> {
    let leave = |now: f64, input| {
        let due = now + EXIT;
        (Dropzone::Leaving { due: (due * 1000.0).ceil() as Due, input }, Effect::FadeUntil(due))
    };
    let (next, effect) = match (*state, event) {
        (Dropzone::Idle | Dropzone::Leaving { .. }, Event::Enter) => (Dropzone::Over, Effect::Fade),
        (Dropzone::Over, Event::Leave { now, input }) => leave(now, input),
        (_, Event::Dropped) => (Dropzone::Landed, Effect::Instant),
        (Dropzone::Landed, Event::Settled { now, input }) => leave(now, input),
        (Dropzone::Leaving { due, .. }, Event::Tick { now }) if now * 1000.0 >= due as f64 => (Dropzone::Idle, Effect::Instant),
        _ => return None,
    };
    *state = next;
    Some(effect)
}

/// Applies a [`step`] effect to `tx`, keying the exit wake under `DROPZONE_WAKE_KEY` and
/// cancelling it whenever a transition leaves [`Dropzone::Leaving`].
pub fn apply_effect(was_leaving: bool, effect: Option<Effect>, tx: &mut Tx) -> bool {
    match effect {
        Some(Effect::Fade) => {
            if was_leaving {
                tx.cancel_wake(DROPZONE_WAKE_KEY);
            }
            tx.animated();
        }
        Some(Effect::FadeUntil(due)) => {
            tx.animated();
            if due.is_finite() {
                tx.wake_at_key(DROPZONE_WAKE_KEY, due);
            } else if was_leaving {
                tx.cancel_wake(DROPZONE_WAKE_KEY);
            }
        }
        Some(Effect::Instant) => {
            if was_leaving {
                tx.cancel_wake(DROPZONE_WAKE_KEY);
            }
            tx.instant();
        }
        None => return false,
    }
    true
}

pub fn hover(host: &mut dyn DropzoneHost, over: bool, tx: &mut Tx) {
    let was_leaving = matches!(host.dropzone(), Dropzone::Leaving { .. });
    let event = if over {
        Event::Enter
    } else {
        Event::Leave { now: tx.clock(), input: host.attachment_input() }
    };
    apply_effect(was_leaving, step(host.dropzone_mut(), event), tx);
}

/// The drop's hover ends in the same commit, which lands the chips at once; the overlay keeps
/// showing through it and fades from [`poll`].
pub fn drop(host: &mut dyn DropzoneHost, paths: &[PathBuf], tx: &mut Tx) {
    let was_leaving = matches!(host.dropzone(), Dropzone::Leaving { .. });
    apply_effect(was_leaving, step(host.dropzone_mut(), Event::Dropped), tx);
    if !paths.is_empty() {
        tx.follow_edge();
    }
    for p in paths {
        host.attach_path(p);
    }
}

pub fn poll(host: &mut dyn DropzoneHost, tx: &mut Tx) -> bool {
    let zone = host.dropzone();
    // Only a landed drop and a fade out hear the clock: at rest the composer isn't written.
    if !matches!(zone, Dropzone::Landed | Dropzone::Leaving { .. }) {
        return false;
    }
    let now = tx.clock();
    let was_leaving = matches!(zone, Dropzone::Leaving { .. });
    let event = match zone {
        Dropzone::Landed => Event::Settled { now, input: host.attachment_input() },
        _ => Event::Tick { now },
    };
    apply_effect(was_leaving, step(host.dropzone_mut(), event), tx)
}

/// The overlay's words for what the model reads (`dropzone.tsx:15-23`).
pub fn label(input: AttachmentInput) -> &'static str {
    match (input.image, input.pdf) {
        (false, false) => opencode_i18n::t!("ui.promptInput.dropFiles"),
        (true, false) => opencode_i18n::t!("ui.promptInput.dropFiles.image"),
        (false, true) => opencode_i18n::t!("ui.promptInput.dropFiles.pdf"),
        (true, true) => opencode_i18n::t!("ui.promptInput.dropFiles.imagePdf"),
    }
}

pub fn overlay(host: &dyn DropzoneHost, p: &Pal, size: (f32, f32)) -> El {
    let zone = host.dropzone();
    let text = match zone {
        Dropzone::Idle => "",
        Dropzone::Leaving { input, .. } => label(input),
        Dropzone::Over | Dropzone::Landed => label(host.attachment_input()),
    };
    layer(p, size, zone, text, host.reduced_motion())
}

/// The overlay's layer over a `w`x`h` page: always there, inert, and empty while hidden; its
/// contents stay while it fades out, the badge and label sliding 4 pt down as they go
/// (`data-[visible=false]:translate-y-1 opacity-0`).
pub fn layer(p: &Pal, (w, h): (f32, f32), zone: Dropzone, label: &str, reduced: bool) -> El {
    let shown = zone.shown();
    let curve = || if reduced { Anim::INSTANT } else { fade().into() };
    let layer = el()
        .key("drop-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .inert()
        .opacity(if shown { 1.0 } else { 0.0 })
        .opacity_motion(curve());
    if !zone.present() || w <= 0.0 || h <= 0.0 {
        return layer;
    }
    // Held until the layer has faded (its opacity does the fading).
    let hold = Transition::identity().springs(SpringPair::new(Spring::new(0.3, 0.0), Spring::new(0.3, 0.0)));
    let glass = opencode_ui::glass::is_active();
    let (wash, stripe, card) = if p.dark { (0.06, 0.14, p.layer1) } else { (0.04, 0.07, p.bg_base) };
    let badge = el()
        .size(40.0, 40.0)
        .radius(20.0)
        .center()
        .child(icon(&ic::ARROW_UP, 20.0).color(if glass { p.icon } else { p.icon_muted }));
    let badge = if glass {
        opencode_ui::glass::apply(badge, opencode_ui::glass::GlassTier::Popover)
    } else {
        // `shadow-[var(--v2-elevation-floating)]` (`dropzone.tsx:66`).
        badge.fill(card).elevate(p.floating)
    };
    let words = col()
        .key("drop-content")
        .gap(20.0)
        .center()
        .offset(0.0, if shown { 0.0 } else { 4.0 })
        .offset_motion(curve())
        .opacity(if shown { 1.0 } else { 0.0 })
        .opacity_motion(curve())
        .child(badge)
        .child(text(label.to_owned()).font(LABEL).color(p.text));
    let scrim_tint = if glass {
        p.bg_base.alpha(if opencode_ui::style::settled_software() { 0.88 } else { 0.68 })
    } else {
        p.bg_base.alpha(0.25)
    };
    let content = el()
        .key("drop-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(p.text.alpha(wash))
        .transition(hold)
        .child(el().absolute(0.0, 0.0).w_full().h_full().fill(scrim_tint).shape(stripes(w, h, p.text.alpha(stripe * 0.6))))
        .center()
        .child(words);
    if session_view::style::settled_software() || opencode_ui::glass::current().fallback_solid {
        return layer.child(content);
    }
    // Desktop's mask: 0→1 over the outer 25% across and 28% down, the two multiplied.
    let frost = el()
        .key("drop-frost")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .clip_fade(0.25 * w, 0.28 * h, 0.25 * w, 0.28 * h)
        .transition(hold)
        .child(el().w_full().h_full().backdrop_blur(if glass { 20.0 } else { BLUR }));
    layer.child(frost).child(content)
}

type ColorKey = [u32; 4];
type StripesKey = (u32, u32, u32, ColorKey);

thread_local! {
    static STRIPES_CACHE: RefCell<Option<(StripesKey, rune::Shape)>> = const { RefCell::new(None) };
    static STRIPES_REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_stripes_cache() {
    STRIPES_CACHE
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = None;
            }
        })
        .ok();
}

/// `repeating-linear-gradient(135deg, …12px, ink 12px 24px)` across the session column,
/// masked by Desktop's horizontal fade (12%–88%) and centred ellipse (59%×40%: full, 0.72 at
/// 58%, gone at the rim). Each stripe is cut into short quads that take the mask at their centre.
/// Cached per thread by `(w, h, cw, ink)` bits (since `content_w()` varies) and cleared on rest.
fn stripes(w: f32, h: f32, ink: Color) -> rune::Shape {
    STRIPES_REST_REGISTERED.with(|registered| {
        if !registered.replace(true) {
            rune::register_thread_rest_hook(clear_stripes_cache);
        }
    });
    let cw = w.min(session_view::style::content_w() + 48.0);
    let key: StripesKey = (
        w.to_bits(),
        h.to_bits(),
        cw.to_bits(),
        [ink.r.to_bits(), ink.g.to_bits(), ink.b.to_bits(), ink.a.to_bits()],
    );
    if let Some(shape) = STRIPES_CACHE.with_borrow(|slot| {
        slot.as_ref()
            .filter(|(cached_key, _)| *cached_key == key)
            .map(|(_, shape)| shape.clone())
    }) {
        return shape;
    }
    let shape = build_stripes(w, h, cw, ink);
    STRIPES_CACHE.with_borrow_mut(|slot| {
        *slot = Some((key, shape.clone()));
    });
    shape
}

fn build_stripes(w: f32, h: f32, cw: f32, ink: Color) -> rune::Shape {
    const PERIOD: f32 = 24.0;
    const STEP: f32 = 12.0;
    let k = std::f32::consts::FRAC_1_SQRT_2;
    let (cx, cy) = (w / 2.0, h / 2.0);
    let at = |t: f32, u: f32| [cx + (t + u) * k, cy + (t - u) * k];
    let mask = |[x, y]: [f32; 2]| {
        let fx = (x - (cx - cw / 2.0)) / cw;
        let side = (fx / 0.12).min((1.0 - fx) / 0.12).clamp(0.0, 1.0);
        let (rx, ry) = ((x - cx) / (0.59 * cw), (y - cy) / (0.4 * h));
        let r = (rx * rx + ry * ry).sqrt();
        let radial = if r < 0.58 { 1.0 - 0.28 * r / 0.58 } else { (0.72 * (1.0 - r) / 0.42).max(0.0) };
        side * radial
    };
    let reach = (cw + h) * k / 2.0;
    let mut shape = rune::Shape::new();
    let mut t = -(reach / PERIOD).ceil() * PERIOD + PERIOD / 2.0;
    while t < reach {
        let mut u = -reach;
        while u < reach {
            let a = ink.a * mask(at(t + PERIOD / 4.0, u + STEP / 2.0));
            if a > 0.002 {
                let quad = vec![at(t, u), at(t + PERIOD / 2.0, u), at(t + PERIOD / 2.0, u + STEP), at(t, u + STEP)];
                shape = shape.fill(quad, ink.alpha(a));
            }
            u += STEP;
        }
        t += PERIOD;
    }
    shape
}
