//! Nine `Jump to latest` button styles (`0`..=`8`) and their bottom-edge placement over the
//! timeline and composer (`⌥⇧⌘K › Jump to latest › Style`).
//!
//! Default `0` (`Today`) shares the activity capsule's surface without `backdrop_blur` so
//! `CAMetalLayer.framebufferOnly` and Apple Silicon AFBC compression stay active. Choice `8`
//! (`Frosted circle`) is strictly opt-in and attaches `.backdrop_blur` only while visible on GPU
//! canvases outside forced-colors mode.

use std::sync::OnceLock;

use rune::{Anim, Color, Cycle, Direction, El, Icon, Shadow, TextStyle, el, icon, row, text};
use rune_knobs::Knobs;

use crate::focus::FocusExt;
use crate::knobs::{CAPSULE_FILL, CAPSULE_RADIUS, CAPSULE_RING};
use crate::palette::{Elevate as _, Pal};
use crate::style::{UI, UI_SMALL, activity_ring_sized, activity_ring_static};

/// Centred vertical lift (`bottom: 32 pt`) matching Desktop's default (`virtualizer.tsx:1128`).
pub const LIFT_DEFAULT: f32 = 32.0;
/// Docked composer-edge tab dimensions (`48×20 pt`).
pub const TAB_W: f32 = 48.0;
pub const TAB_H: f32 = 20.0;
/// Trailing inset from the composer's inline-end edge for `Composer tab`, clearing the composer's
/// `10 pt` top corner radius so the `48 pt` tab rests cleanly on flat bezel in both LTR and RTL.
pub const TAB_END_INSET: f32 = 16.0;
/// Bottom clearance when `Composer tab` detaches into a closed capsule over non-composer docks.
pub const TAB_DETACHED_LIFT: f32 = 6.0;
/// Tallest floating faces (opaque and frosted circles).
const DISC: f32 = 32.0;

/// The centred button clears even a full activity lane in a narrow pane.
pub(super) fn crowded_lift() -> f32 { super::lane(true) + 8.0 }

/// Visual surface and placement choice for `Jump to latest` (`session_view::knobs::JUMP_STYLE`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum JumpStyle {
    /// `0`: A square, the activity capsule's height, on the same centre line.
    #[default]
    Today = 0,
    /// `1`: `28 pt` composer-matched pill sharing every surface/border/shadow/hover token and the
    /// exact vertical text baseline of `features/subagents`'s `"2 subagents"` capsule beside it.
    SubagentsPill = 1,
    /// `2`: `32×32` solid floating disc (`J2`).
    OpaqueCircle = 2,
    /// `3`: `30×30` top-lit monochrome dome (`J3`).
    SoftDome = 3,
    /// `4`: `28×28` solid opaque continuous squircle (`J4`).
    SlimSquircle = 4,
    /// `5`: `44×26` low horizontal capsule over the composer (`J5`).
    WideCapsule = 5,
    /// `6`: `28 pt` rounded `↓ Latest` pill with monochrome live streaming dot (`J6`).
    LatestPill = 6,
    /// `7`: `48×20` tab docked on the composer's top trailing rim (`J7`).
    ComposerTab = 7,
    /// `8`: `32×32` opt-in backdrop-blur glass circle (`J1`).
    FrostedCircle = 8,
}

impl JumpStyle {
    pub const ALL: [Self; 9] = [
        Self::Today, Self::SubagentsPill, Self::OpaqueCircle, Self::SoftDome, Self::SlimSquircle,
        Self::WideCapsule, Self::LatestPill, Self::ComposerTab, Self::FrostedCircle,
    ];

    pub const fn index(self) -> usize { self as usize }

    pub fn from_index(idx: usize) -> Self { Self::ALL.get(idx).copied().unwrap_or(Self::Today) }

    pub fn from_knob(v: f32) -> Self { Self::from_index(v.round().max(0.0) as usize) }

    pub fn next(self) -> Self { Self::from_index((self.index() + 1) % Self::ALL.len()) }

    pub(super) fn fixed_width(self) -> Option<f32> {
        Some(match self {
            Self::Today => super::chip_height(),
            Self::OpaqueCircle | Self::FrostedCircle => DISC,
            Self::SoftDome => 30.0,
            Self::SlimSquircle => 28.0,
            Self::WideCapsule => 44.0,
            Self::ComposerTab => TAB_W,
            Self::SubagentsPill | Self::LatestPill => return None,
        })
    }
}

/// How `over_scroll` places the button relative to the timeline's bottom edge and composer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    /// Floating above the composer (respecting `JUMP_PLACE` Right vs Centre), `lift` points up.
    Floating { lift: f32 },
    /// Perched on the composer's top rim, inset `end_inset` points from its trailing edge.
    ComposerRim { end_inset: f32 },
}

fn capsule_band_lift(height: f32) -> f32 {
    (super::GAP + (super::chip_height() - height) * 0.5).max(super::GAP)
}

pub fn placement(style: JumpStyle) -> Placement {
    match style {
        JumpStyle::Today => Placement::Floating { lift: super::GAP },
        JumpStyle::OpaqueCircle | JumpStyle::SoftDome | JumpStyle::SlimSquircle | JumpStyle::FrostedCircle => {
            Placement::Floating { lift: LIFT_DEFAULT }
        }
        JumpStyle::SubagentsPill | JumpStyle::LatestPill => Placement::Floating { lift: capsule_band_lift(28.0) },
        JumpStyle::WideCapsule => Placement::Floating { lift: capsule_band_lift(26.0) },
        JumpStyle::ComposerTab => Placement::ComposerRim { end_inset: TAB_END_INSET },
    }
}

fn w(a: f32) -> Color { Color::WHITE.alpha(a) }
fn b(a: f32) -> Color { Color::BLACK.alpha(a) }
fn surface_fill(p: &Pal) -> Color { if p.forced { p.bg_base } else { crate::composer::composer_fill(p) } }

/// Legacy `16×16` square-capped arrow used by `Today` (`0`).
static ARROW_DOWN_LEGACY: Icon = Icon {
    name: "arrow-down", view: 16.0,
    body: r#"<path d="M12.3333 8.66665L8 13L3.66667 8.66665M8 12.6667V2.83332" stroke="currentColor" stroke-linecap="square"/>"#,
};
/// Optically centred `14×14` crisp round-cap down arrow (`Opaque circle`, `Soft dome`, `Frosted circle`).
static ARROW_DOWN_CRISP: Icon = Icon {
    name: "jump-arrow-crisp", view: 14.0,
    body: r#"<path d="M7 2.85V10.75M3.85 7.75L7 10.9L10.15 7.75" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};
/// Lighter `1.15` stroke down arrow for `Slim squircle`.
static ARROW_DOWN_SOFT: Icon = Icon {
    name: "jump-arrow-soft", view: 14.0,
    body: r#"<path d="M7 3.0V10.7M4.0 7.8L7 10.8L10.0 7.8" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};
/// Slightly wider-poise `14×14` down arrow tailored to `Wide capsule` (`44×26`).
static ARROW_DOWN_CAPSULE: Icon = Icon {
    name: "jump-arrow-capsule", view: 14.0,
    body: r#"<path d="M7 3.0V10.75M3.55 7.65L7 10.9L10.45 7.65" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};
/// Compact `12×12` down arrow paired with `12 px` `"Latest"` in `Subagents pill` and `Latest pill`.
static ARROW_DOWN_COMPACT: Icon = Icon {
    name: "jump-arrow-compact", view: 12.0,
    body: r#"<path d="M6 2.35V9.45M3.25 6.8L6 9.55L8.75 6.8" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};
/// Crisp `12×12` downward chevron centred inside `Composer tab`'s `48×20` rim tab.
static CHEVRON_DOWN_TAB: Icon = Icon {
    name: "jump-chevron-tab", view: 12.0,
    body: r#"<path d="M2.75 4.55L6 7.8L9.25 4.55" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

const LATEST_PILL_FONT: TextStyle = TextStyle::new(12.0, 510.0).lh(16.0).tracking(-0.01);

fn live_halo_cycle() -> Cycle {
    static STOPS: OnceLock<&'static [(f32, f32)]> = OnceLock::new();
    let stops = *STOPS.get_or_init(|| {
        let v: Vec<(f32, f32)> = (0..=32)
            .map(|k| {
                let x = k as f32 / 32.0;
                (x, 0.10 + 0.18 * (0.5 - 0.5 * (std::f32::consts::TAU * x).cos()))
            })
            .collect();
        Box::leak(v.into_boxed_slice())
    });
    Cycle { period: 1.8, phase: 0.0, stops, still: 0.18, fps: 30.0 }
}

fn attach_button(node: El, p: &Pal, inset_focus: bool) -> El {
    let node = node.key("jump-latest").role("button").label_static(opencode_i18n::t!("session.messages.jumpToLatest"));
    let node = if inset_focus { node.focus_inset(p) } else { node.focus_default(p) };
    node.hover(p.hover).press(p.pressed).hover_motion(Anim::INSTANT, Anim::INSTANT)
}

fn forced_or(node: El, p: &Pal, decorate: impl FnOnce(El) -> El) -> El {
    if p.forced { node.border(1.0, p.border) } else { decorate(node) }
}

fn elevated_box(node: El, p: &Pal) -> El {
    forced_or(node, p, |el| el.elevate(p.floating))
}

fn latest_pill_row(p: &Pal, font: TextStyle, arrow_ink: Color, label_ink: Color, pl: f32, pr: f32, radius: f32) -> El {
    let label = opencode_ui::style::align_baseline(
        text(opencode_i18n::t!("model.tag.latest")).dir(Direction::Auto).font(font).color(label_ink),
        UI,
        font,
    );
    attach_button(row(), p, false)
        .h(28.0)
        .pl(pl)
        .pr(pr)
        .gap(5.0)
        .center_y()
        .radius(radius)
        .child(icon(&ARROW_DOWN_COMPACT, 12.0).color(arrow_ink))
        .child(label)
}

/// Builds the requested [`JumpStyle`] face.
pub fn face_styled(
    p: &Pal,
    style: JumpStyle,
    knobs: &Knobs,
    streaming: bool,
    reduced_motion: bool,
    shown: bool,
    rim_attached: bool,
) -> El {
    match style {
        JumpStyle::Today => face_today(p, knobs),
        JumpStyle::SubagentsPill => face_subagents_pill(p, knobs),
        JumpStyle::OpaqueCircle => face_opaque_circle(p),
        JumpStyle::SoftDome => face_soft_dome(p),
        JumpStyle::SlimSquircle => face_slim_squircle(p),
        JumpStyle::WideCapsule => face_wide_capsule(p),
        JumpStyle::LatestPill => face_latest_pill(p, streaming, reduced_motion, shown),
        JumpStyle::ComposerTab => face_composer_tab(p, rim_attached),
        JumpStyle::FrostedCircle => face_frosted_circle(p, shown),
    }
}

/// Keep the arrow clear of the last line at rest and legible over scrolling text.
pub fn face_today(p: &Pal, knobs: &Knobs) -> El {
    let side = super::chip_height();
    let button = attach_button(el(), p, false)
        .size(side, side)
        .radius(knobs.get(&CAPSULE_RADIUS))
        .center()
        .child(icon(&ARROW_DOWN_LEGACY, 16.0).color(p.text));
    capsule_surface(button, p, knobs)
}

/// `1`: `Subagents pill` — matches every surface, radius, `0.5 pt` hairline ring, raised shadow,
/// and hover/press token of `features/subagents`'s `chip_with_knobs` at `28 pt` height, with a
/// crisp `12 pt` muted arrow and muted `12 px` `"Latest"` label shifted onto the exact vertical
/// glyph baseline of the `"2 subagents"` capsule beside it.
fn face_subagents_pill(p: &Pal, knobs: &Knobs) -> El {
    let arrow_ink = if p.forced { p.text } else { p.icon_muted };
    let label_ink = if p.forced { p.text } else { p.muted };
    let pill = latest_pill_row(p, UI_SMALL, arrow_ink, label_ink, 8.5, 10.0, knobs.get(&CAPSULE_RADIUS));
    capsule_surface(pill, p, knobs)
}

fn capsule_surface(node: El, p: &Pal, knobs: &Knobs) -> El {
    let solid = if p.forced { 1.0 } else { knobs.get(&CAPSULE_FILL) };
    let bg = surface_fill(p);
    forced_or(node.fill(bg.alpha(bg.a * solid)), p, |el| {
        let [far, near, ring, edge] = p.raised;
        let thin = |sh: Shadow| Shadow { color: sh.color.alpha(sh.color.a * solid), ..sh };
        let ring = Shadow { color: p.border_muted.mix(ring.color, knobs.get(&CAPSULE_RING)), ..ring };
        el.box_shadow(thin(far)).box_shadow(thin(near)).box_shadow(ring).box_shadow(thin(edge))
    })
}

/// `2`: `Opaque circle` — `32×32` solid floating disc (`J2`).
fn face_opaque_circle(p: &Pal) -> El {
    elevated_box(
        attach_button(el(), p, false).size(DISC, DISC).radius(16.0).center().fill(surface_fill(p))
            .child(icon(&ARROW_DOWN_CRISP, 14.0).color(p.text)),
        p,
    )
}

/// `3`: `Soft dome` — `30×30` tactile top-lit monochrome dome (`J3`).
fn face_soft_dome(p: &Pal) -> El {
    const S: f32 = 30.0;
    const R: f32 = 15.0;
    if p.forced {
        return attach_button(el(), p, false).size(S, S).radius(R).center().fill(p.bg_base).border(1.0, p.border)
            .child(icon(&ARROW_DOWN_CRISP, 13.0).color(p.text));
    }
    let base = surface_fill(p);
    let (grad_top, grad_bot) = if p.dark {
        (base.mix(Color::WHITE, 0.05), base.mix(Color::BLACK, 0.20))
    } else {
        (Color::WHITE, base.mix(Color::BLACK, 0.06))
    };
    let peak = if p.dark { w(0.16) } else { w(0.75) };
    let (rim_hi, rim_lo) = if p.dark { (w(0.24), w(0.06)) } else { (b(0.09), b(0.17)) };
    let glaze = el().key("dome").absolute(0.0, 0.0).size(S, S).radius(R)
        .radial_gradient([0.5, -0.15], [S * 0.95, S * 0.62], [(0.0, peak), (0.55, peak.alpha(peak.a * 0.35)), (1.0, peak.alpha(0.0))])
        .a11y_hidden();
    let ring = el().key("ring").absolute(0.0, 0.0).size(S, S).radius(R).border_gradient(0.5, rim_hi, rim_lo).a11y_hidden();
    attach_button(el(), p, false)
        .size(S, S)
        .radius(R)
        .center()
        .fill(grad_top.mix(grad_bot, 0.5))
        .gradient(grad_top, grad_bot)
        .shadow(3.0, 8.0, b(if p.dark { 0.44 } else { 0.09 }))
        .shadow(1.0, 2.0, b(if p.dark { 0.32 } else { 0.07 }))
        .child(glaze)
        .child(icon(&ARROW_DOWN_CRISP, 13.0).color(p.text.alpha(if p.dark { 0.90 } else { 0.82 })))
        .child(ring)
}

/// `4`: `Slim squircle` — `28×28`, `8 pt` solid continuous squircle (`J4`).
fn face_slim_squircle(p: &Pal) -> El {
    let arrow_ink = if p.forced { p.text } else { p.text.mix(p.muted, 0.30) };
    let node = attach_button(el(), p, false)
        .size(28.0, 28.0)
        .radius(8.0)
        .continuous_corners()
        .center()
        .fill(surface_fill(p))
        .child(icon(&ARROW_DOWN_SOFT, 14.0).color(arrow_ink));
    forced_or(node, p, |el| {
        let (rim_top, rim_bot) = if p.dark { (w(0.18), w(0.10)) } else { (b(0.10), b(0.15)) };
        el.border_gradient(0.5, rim_top, rim_bot)
            .shadow(3.5, 10.0, b(if p.dark { 0.36 } else { 0.07 }))
            .shadow(1.0, 2.5, b(if p.dark { 0.26 } else { 0.06 }))
    })
}

/// `5`: `Wide capsule` — `44×26` low horizontal capsule over the composer (`J5`).
fn face_wide_capsule(p: &Pal) -> El {
    elevated_box(
        attach_button(el(), p, false).size(44.0, 26.0).radius(13.0).center().fill(surface_fill(p))
            .child(icon(&ARROW_DOWN_CAPSULE, 14.0).color(p.text)),
        p,
    )
}

/// `6`: `Latest pill` — `28 pt` rounded `↓ Latest` pill with monochrome streaming dot (`J6`).
fn face_latest_pill(p: &Pal, streaming: bool, reduced_motion: bool, shown: bool) -> El {
    let arrow_ink = if p.forced { p.text } else { p.text.mix(p.muted, 0.35) };
    let pr = if streaming { 9.5 } else { 11.5 };
    let mut pill = elevated_box(
        latest_pill_row(p, LATEST_PILL_FONT, arrow_ink, p.text, 10.0, pr, 14.0).fill(surface_fill(p)),
        p,
    );
    if streaming {
        let halo_base = el().key("live-halo").absolute(0.0, 0.0).size(9.0, 9.0).radius(4.5).fill(p.text);
        let halo = if shown && !reduced_motion { halo_base.cycle(live_halo_cycle()) } else { halo_base.opacity(0.18) };
        let core = el().key("live-core").size(4.5, 4.5).radius(2.25).fill(p.text);
        pill = pill.child(el().key("live-dot").size(9.0, 9.0).ml(1.5).center().a11y_hidden().child(halo).child(core));
    }
    pill
}

/// `7`: `Composer tab` — `48×20` tab docked flush on the composer's top trailing rim (`J7`).
///
/// Over the standard raised composer card (`attached`), uses `[7, 7, 0, 0]` continuous top
/// corners, the composer's own `Pal::ring_out(p.bg_base)` + `p.raised` bezel tokens, a closed
/// `0.5 pt` bottom inset seam, and an inset keyboard focus ring. Over any non-composer dock
/// (`queue-panel`, subagent `status_line`, question/permission/location-missing docks, or
/// standalone `session-view`), falls back to a self-contained `[7; 4]` floating capsule.
fn face_composer_tab(p: &Pal, attached: bool) -> El {
    let chevron_ink = if p.forced { p.text } else { p.text.mix(p.muted, 0.35) };
    let corners = if attached { [7.0, 7.0, 0.0, 0.0] } else { [7.0; 4] };
    let node = attach_button(el(), p, attached)
        .size(TAB_W, TAB_H)
        .corners(corners)
        .continuous_corners()
        .center()
        .fill(surface_fill(p))
        .child(icon(&CHEVRON_DOWN_TAB, 12.0).color(chevron_ink));
    if !attached {
        return elevated_box(node, p);
    }
    forced_or(node, p, |el| {
        el.box_shadow(Shadow { y: -1.5, blur: 6.0, color: b(if p.dark { 0.34 } else { 0.06 }), ..Shadow::default() })
            .box_shadow(Pal::ring_out(p.bg_base))
            .elevate(p.raised)
            .box_shadow(Shadow { y: -0.5, color: p.raised[2].color, inset: true, ..Shadow::default() })
    })
}

/// `8`: `Frosted circle` — `32×32` opt-in frosted glass circle (`J1`).
///
/// Attaches `.backdrop_blur(14.0)` only while `shown` on a hardware GPU outside forced-colors
/// mode, so sitting at the tail of a session or running on settled software / `CpuCanvas` / High
/// Contrast incurs zero backdrop-blur overhead or nested-layer `NeedsGpu` escalation.
fn face_frosted_circle(p: &Pal, shown: bool) -> El {
    if p.forced {
        return face_opaque_circle(p);
    }
    let blur_active = shown && !crate::style::settled_software();
    let tint = surface_fill(p).alpha(if blur_active { if p.dark { 0.80 } else { 0.82 } } else { 0.94 });
    let (rim_top, rim_bot) = if p.dark { (w(0.24), w(0.08)) } else { (b(0.09), b(0.16)) };
    let mut node = attach_button(el(), p, false)
        .size(DISC, DISC)
        .radius(16.0)
        .center()
        .fill(tint)
        .border_gradient(0.5, rim_top, rim_bot)
        .shadow(4.0, 12.0, b(if p.dark { 0.42 } else { 0.09 }))
        .shadow(1.5, 3.0, b(if p.dark { 0.28 } else { 0.07 }))
        .child(icon(&ARROW_DOWN_CRISP, 14.0).color(p.text));
    if blur_active {
        node = node.backdrop_blur(14.0);
    }
    if !p.dark {
        node = node.box_shadow(Shadow { y: 0.5, color: w(0.85), inset: true, ..Shadow::default() });
    }
    node
}

/// Loading pill shown below the header while fetching older timeline history.
pub(super) fn older_loading_pill(p: &Pal, sw_quiet: bool) -> El {
    let ring = if sw_quiet { activity_ring_static(p, 12.0) } else { activity_ring_sized(p, 12.0) };
    let bg = if p.forced { p.bg_base } else { crate::composer::composer_fill(p) };
    let label_ink = if p.forced { p.text } else { p.muted };
    let pill = row()
        .key("older-loading-pill")
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(999.0)
        .fill(bg)
        .child(ring)
        .child(text(opencode_i18n::t!("rune.session.loadingEarlier")).font(UI_SMALL).color(label_ink));
    if p.forced { pill.border(1.0, p.border) } else { pill.elevate(p.raised) }
}
