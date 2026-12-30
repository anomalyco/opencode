//! The OpenCode Go nameplate after a Go model's name in the composer (`Kimi K2.5 [GO] ⌄`), as the
//! Go Ignition prototype's resting badge: a 25 × 16.5 pt plate with a top-lit 0.75 pt rim round a
//! two-tone fill, and the blocky GO (`opencode-go.svg`'s G, `logo.tsx`'s O) 8 pt tall with its
//! counters recessed at 28 %.

use opencode_ui::palette::Pal;
use rune::{Color, El, Icon, Shadow, el, icon};

pub const W: f32 = 25.0;
pub const H: f32 = 16.5;
const RADIUS: f32 = 4.5;
const RIM: f32 = 0.75;
/// 6 after the name; the chevron's box sits 1 after it, its 4 of air making 5 to its ink.
pub const BEFORE: f32 = 6.0;
const AFTER: f32 = 1.0;
/// What the badge adds to the model button's width: pulled 3 pt into the ghost's 4 pt gap when a
/// `chevron` follows, full width when none does.
pub const fn room(chevron: bool) -> f32 {
    BEFORE + W + if chevron { AFTER - 4.0 } else { 0.0 }
}

/// GO on a 1.6 pt grid (14.4 × 8): the G (`M19.4 21H5V3H19.4V6.6H8.6V17.4H15.8V13.8H12.2V10.2H19.4V21Z`
/// with its 3.6 unit divided out), a one-unit gap, the O with its hole, then the recessed blocks
/// under the G's shelf and in the O's lower counter. A 9-unit square view, GO centred in it.
static GO: Icon = Icon {
    name: "opencode-go-badge",
    view: 9.0,
    body: r#"<g transform="translate(0 2)"><path opacity="0.28" d="M1 2H2V3H3V4H1ZM6 2H8V4H6Z" fill="currentColor"/><path fill-rule="evenodd" d="M4 5H0V0H4V1H1V4H3V3H2V2H4ZM5 0H9V5H5ZM6 1V4H8V1Z" fill="currentColor"/></g>"#,
};
/// The glyphs' square box: 9 units of 1.6 pt.
const GLYPHS: f32 = 9.0 * 1.6;

/// `0xrrggbb` (sRGB) as Rune's linear colour.
fn rgb(hex: u32) -> Color {
    let ch = |s: u32| {
        let c = ((hex >> s) & 0xff) as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    Color { r: ch(16), g: ch(8), b: ch(0), a: 1.0 }
}

/// Whether `provider` is OpenCode Go.
pub fn is_go(provider: &str) -> bool {
    provider == "opencode-go"
}

/// The plate, pulled in to sit 1 before the button's `chevron` when it has one: titanium GO on a whisper of tint (dark) or graphite on porcelain with a 0.5 pt lift
/// (light).
pub fn badge(p: &Pal, chevron: bool) -> El {
    let glass = opencode_ui::glass::is_active();
    let (rim_top, rim_bottom) = if p.dark { (Color::WHITE.alpha(0.22), Color::WHITE.alpha(0.08)) } else { (Color::BLACK.alpha(0.10), Color::BLACK.alpha(0.16)) };
    let (fill_top, fill_bottom) = if glass {
        if p.dark { (Color::WHITE.alpha(0.14), Color::WHITE.alpha(0.08)) } else { (Color::WHITE.alpha(0.65), Color::WHITE.alpha(0.45)) }
    } else if p.dark {
        (rgb(0x222226), rgb(0x1b1b1e))
    } else {
        (rgb(0xffffff), rgb(0xececef))
    };
    let ink = if p.dark { rgb(0xf3f5f8) } else { rgb(0x17181b) };
    let plate = el()
        .key("go-badge")
        .size(W, H)
        .ml(BEFORE)
        .mr(if chevron { AFTER - 4.0 } else { 0.0 })
        .radius(RADIUS)
        .center()
        .fill(if glass { Color::TRANSPARENT } else { fill_top.mix(fill_bottom, 0.5) })
        .gradient(fill_top, fill_bottom)
        .border_gradient(RIM, rim_top, rim_bottom)
        .a11y_hidden()
        .child(icon(&GO, GLYPHS).color(ink));
    if p.dark { plate } else { plate.box_shadow(Shadow { y: 0.5, blur: 1.0, color: Color::BLACK.alpha(0.08), ..Shadow::default() }) }
}
