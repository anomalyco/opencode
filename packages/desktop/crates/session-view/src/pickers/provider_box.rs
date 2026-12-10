//! The model button's provider glyph (⌘⇧K › Composer chrome › Provider icon): bare, or in a
//! 20 pt box seven ways: a whisper squircle, the timeline tiles' hairline `S3`, the sidebar's soft
//! candy dome `K2` (`project-icon/src/keycap.rs` at this size), a recessed well, an inverted
//! monochrome chip and a whisper brand tint. A provider without a glyph shows its initial.

use rune::{Color, El, Shadow, TextStyle, el, icon, text};

use crate::palette::Pal;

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
    Hairline,
    Dome,
    Well,
    Chip,
    Tint,
}

impl Look {
    /// The Provider icon knob's choice.
    pub fn from_knob(v: f32) -> Self {
        match v.round() as u8 {
            1 => Look::Bare,
            2 => Look::Whisper,
            3 => Look::Hairline,
            4 => Look::Dome,
            5 => Look::Well,
            6 => Look::Chip,
            7 => Look::Tint,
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

/// A maker's hue for the tinted box: terracotta Claude, emerald OpenAI, indigo DeepSeek, else
/// slate blue, each in a dark and a light reading.
fn hue(provider: &str, model: &str, dark: bool) -> Color {
    let (d, l) = match opencode_ui::provider_mark::downstream_maker(model) {
        Some("anthropic") => ("#D98A6C", "#B25F3E"),
        Some("openai") => ("#62BC97", "#2E8A64"),
        Some("deepseek") => ("#8C97F2", "#4B59D2"),
        Some(_) => ("#86A2DA", "#4A6DB0"),
        None => {
            let has = |needle: &str| contains_ignore_ascii_case(provider, needle);
            if has("anthropic") || has("claude") {
                ("#D98A6C", "#B25F3E")
            } else if has("openai") || has("gpt") {
                ("#62BC97", "#2E8A64")
            } else if has("deepseek") {
                ("#8C97F2", "#4B59D2")
            } else {
                ("#86A2DA", "#4A6DB0")
            }
        }
    };
    rune::color::hex(if dark { d } else { l }).unwrap_or(Color::WHITE)
}

/// `hay.to_ascii_lowercase().contains(needle)` for a lowercase ASCII `needle`, without the copy:
/// non-ASCII bytes never fold onto ASCII ones, and an empty needle matches as `contains` does.
fn contains_ignore_ascii_case(hay: &str, needle: &str) -> bool {
    needle.is_empty() || hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// K2's letter ink (`keycap.rs` `letter_ink`): white 80% dark, black 66% light.
fn tile_ink(p: &Pal) -> Color {
    if p.dark { w(0.80) } else { b(0.66) }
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
        _ => true,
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
    let base = || el().key("provider-box").size(BOX, BOX).radius(RADIUS).center();
    Some(match look {
        Look::None => return None,
        Look::Bare => return found.map(|i| icon(i, BARE).key("provider-glyph").color(p.icon_muted)),
        Look::Whisper => base().fill(if p.dark { w(0.07) } else { b(0.045) }).child(mark(tile_ink(p), GLYPH)),
        // `tiles.rs`: the whisper tint (`tint_ink`) under a 0.5 pt `ring_ink`.
        Look::Hairline => base()
            .fill(p.text.alpha(if p.dark { 0.075 } else { 0.06 }))
            .border(0.5, p.text.alpha(if p.dark { 0.17 } else { 0.15 }))
            .child(mark(tile_ink(p), GLYPH)),
        Look::Dome => dome(p, mark(tile_ink(p), GLYPH)),
        Look::Well => base()
            .fill(if p.dark { b(0.28) } else { b(0.06) })
            .box_shadow(Shadow { y: 1.0, blur: 1.5, color: b(if p.dark { 0.45 } else { 0.12 }), inset: true, ..Shadow::default() })
            .box_shadow(Shadow { y: -0.5, blur: 0.0, color: w(if p.dark { 0.06 } else { 0.7 }), inset: true, ..Shadow::default() })
            .child(mark(tile_ink(p), GLYPH)),
        Look::Chip => base()
            .fill(if p.dark { w(0.86) } else { b(0.78) })
            .box_shadow(Shadow { y: 0.5, blur: 1.0, color: b(if p.dark { 0.5 } else { 0.18 }), ..Shadow::default() })
            .child(mark(if p.dark { p.bg_base } else { Color::WHITE }, GLYPH)),
        Look::Tint => {
            let h = hue(provider, model, p.dark);
            base().fill(h.alpha(if p.dark { 0.14 } else { 0.11 })).border(0.5, h.alpha(0.18)).child(mark(h, GLYPH))
        }
    })
}

/// K2 (`keycap.rs` `tile`, a `Body::Mark`): the neutral face, the curved top glaze, the top-lit
/// fading 0.5 pt rim, and light mode's soft lift.
fn dome(p: &Pal, content: El) -> El {
    let dark = p.dark;
    let fill = if dark { w(0.07) } else { b(0.045) };
    let peak = if dark { w(0.20) } else { w(0.26) };
    let (rim_hi, rim_lo) = if dark { (w(0.18), w(0.04)) } else { (b(0.09), b(0.16)) };
    let glaze = el()
        .key("dome")
        .absolute(0.0, 0.0)
        .size(BOX, BOX)
        .radius(RADIUS)
        .radial_gradient([0.5, -0.15], [BOX * 0.95, BOX * 0.62], [(0.0, peak), (0.55, peak.alpha(peak.a * 0.35)), (1.0, peak.alpha(0.0))]);
    let ring = el().key("ring").absolute(0.0, 0.0).size(BOX, BOX).radius(RADIUS).border_gradient(0.5, rim_hi, rim_lo);
    let tile = el().key("provider-box").size(BOX, BOX).radius(RADIUS).center().fill(fill).child(content).child(glaze).child(ring);
    if dark {
        tile
    } else {
        let k = BOX / 16.0;
        tile.box_shadow(Shadow { y: 0.5 * k, blur: 1.0 * k, color: b(0.08), ..Shadow::default() })
    }
}
