//! Compact dock parts for the monochrome dock designs (the permission prototypes' Amber edge and
//! One line, the location card's): one surface on the composer's fill, a thin amber mark as the
//! only colour, 24 pt soft-fill buttons with instant hovers, and a busy button that keeps its width.

use rune::{Color, El, Shadow, TextStyle, col, el, row, text};
use rune_kit::Loader;

use crate::palette::{Elevate as _, Pal, kit};
use crate::style::INSTANT;

/// The ask's one line.
pub const STRONG: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
/// Running text on the same line as the ask.
pub const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
/// The muted second line.
pub const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).features("\"tnum\"");
/// A compact button's label.
pub const BUTTON: TextStyle = TextStyle::new(12.5, 530.0).lh(16.0).tracking(-0.02);
/// A compact button's height.
pub const BUTTON_H: f32 = 24.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    /// No fill until hovered.
    Quiet,
    /// A soft neutral fill with a hairline: the likely answer, never a bright slab.
    Raised,
}

/// What a compact button can do now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Press {
    Live,
    /// Dimmed: another answer runs.
    Off,
    /// Its own work runs: the label stays (unseen) so the button keeps its width, a spinner over it.
    Busy,
}

pub fn raised_fill(p: &Pal) -> Color {
    if p.dark { Color::WHITE.alpha(0.08) } else { Color::BLACK.alpha(0.045) }
}

pub fn hairline(p: &Pal) -> Shadow {
    Shadow { spread: 0.5, color: p.border, inset: true, ..Shadow::default() }
}

/// The thin amber mark on the card's straight left edge, as tall as the ask's first line.
pub fn edge_mark(p: &Pal) -> El {
    el().key("dock-edge").w(2.0).h(20.0).corners([0.0, 1.0, 1.0, 0.0]).fill(p.warning)
}

/// The card every compact face sits on: the composer's surface and lift, one piece.
pub fn surface(p: &Pal, key: &str) -> El {
    col()
        .key(key)
        .w_full()
        .max_w(crate::style::dock_w())
        .radius(crate::composer::RADIUS)
        .fill(crate::composer::composer_fill(p))
        .box_shadow(Pal::ring_out(p.bg_base))
        .elevate(p.raised)
}

/// A compact button: 24 pt, its label, instant hover. The caller adds its press while `Live`.
pub fn button(p: &Pal, key: &str, label: &str, look: Look, press: Press) -> El {
    let busy = press == Press::Busy;
    let b = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .h(BUTTON_H)
        .px(8.0)
        .center()
        .radius(6.0)
        .fill(if look == Look::Raised { raised_fill(p) } else { Color::TRANSPARENT })
        .hover_motion(INSTANT, INSTANT)
        .child(text(label.to_owned()).font(BUTTON).color(p.text).opacity(if busy { 0.0 } else { 1.0 }))
        .children(busy.then(|| row().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().child(Loader::new().size(14.0).color(p.text).build(&kit(p)))));
    let b = if look == Look::Raised { b.box_shadow(hairline(p)) } else { b };
    match press {
        Press::Live => crate::focus::FocusExt::focus_default(b, p).hover(p.hover).press(p.pressed),
        Press::Off => b.opacity(0.5).disabled(true).focusable(false),
        Press::Busy => b.busy(true).disabled(true).focusable(false),
    }
}
