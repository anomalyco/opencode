//! The model button's provider glyph (⌘⇧K › Composer chrome › Provider icon): bare, or in a
//! 20 pt whisper squircle box. A provider without a glyph shows its initial.

use opencode_ui::palette::Pal;
use rune::{Color, El, TextStyle, el, icon, text};

/// The box: 20 pt, a quarter of that for its corners (`project-icon` `RADIUS`), the glyph 13.
pub const BOX: f32 = 20.0;
const RADIUS: f32 = BOX * 0.25;
const GLYPH: f32 = 13.0;
/// A bare glyph's size, as the provider marks elsewhere.
pub const BARE: f32 = 16.0;
/// The initial standing in for a missing glyph.
const INITIAL: TextStyle = TextStyle::new(11.0, 600.0).lh(14.0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    /// No glyph (today).
    None,
    /// The glyph alone.
    Bare,
    Whisper,
}

impl Look {
    /// The Provider icon knob's choice.
    pub fn from_knob(v: f32) -> Self {
        match v.round() as u8 {
            1 => Look::Bare,
            2 => Look::Whisper,
            _ => Look::None,
        }
    }

    pub fn boxed(self) -> bool {
        !matches!(self, Look::None | Look::Bare)
    }
}

fn w(a: f32) -> Color {
    Color::WHITE.alpha(a)
}

fn b(a: f32) -> Color {
    Color::BLACK.alpha(a)
}

/// K2's letter ink (`keycap.rs` `letter_ink`): white 80% dark, black 66% light.
fn tile_ink(p: &Pal) -> Color {
    if p.dark { w(0.80) } else if opencode_ui::glass::is_active() { b(0.80) } else { b(0.66) }
}

/// The provider's own glyph: by the model's vendor prefix or downstream maker, the provider's id,
/// or its id less `console-` (`provider_mark::icon_for`).
fn named(provider: &str, model: &str) -> Option<&'static rune::Icon> {
    opencode_ui::provider_mark::icon_for(provider, None, Some(model))
}

/// Whether [`glyph`] draws anything for `look`: a box always does, a bare look only with a glyph.
pub fn shows(look: Look, provider: &str, model: &str) -> bool {
    match look {
        Look::None => false,
        Look::Bare => named(provider, model).is_some(),
        Look::Whisper => true,
    }
}

/// The glyph in `look` for `provider`'s `model`, or nothing for [`Look::None`] and a bare look
/// without a glyph. `name` gives a boxed look without a glyph its initial.
pub fn glyph(p: &Pal, look: Look, provider: &str, model: &str, name: &str) -> Option<El> {
    let found = named(provider, model);
    let mark = |c: Color, size: f32| -> El {
        match found {
            Some(i) => icon(i, size).color(c),
            None => {
                let initial = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_default();
                text(initial).font(INITIAL).color(c)
            }
        }
    };
    Some(match look {
        Look::None => return None,
        Look::Bare => return found.map(|i| icon(i, BARE).key("provider-glyph").color(p.icon_muted)),
        Look::Whisper => {
            let box_el = el().key("provider-box").size(BOX, BOX).radius(RADIUS).center();
            let box_el = if opencode_ui::glass::is_active() {
                box_el.fill(p.layer2).border(0.5, p.border_muted)
            } else {
                box_el.fill(if p.dark { w(0.07) } else { b(0.045) })
            };
            box_el.child(mark(tile_ink(p), GLYPH))
        }
    })
}