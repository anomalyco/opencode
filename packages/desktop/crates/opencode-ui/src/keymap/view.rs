//! The table drawn: keycap chips for a command.

use rune::{El, TextStyle, row, text};
use crate::palette::Pal;

use super::Bind;

/// `keybind-v2-label`: 11px, 530, line-height 1, 0.05px tracking, tabular figures (`keybind.css:55-75`).
pub const LABEL: TextStyle = TextStyle::new(11.0, 530.0).lh(11.0).tracking(0.05).features("\"tnum\", \"lnum\"");

/// A command's chord as keycap chips (Desktop's `Keybind`, whose labels are uppercase: CTRL
/// SHIFT T off macOS, ⇧ ⌘ T on it). Empty when the command has no chord here.
pub fn keycaps(p: &Pal, bind: Bind) -> El {
    chips(p, bind.keycaps())
}

/// Desktop's neutral `Keybind` (`keybind.css`): 2px apart, each key 14px tall and at least 14px
/// wide with 4px sides, 2px corners on `bg-layer-03`, its label uppercase in `text-muted`.
pub fn chips(p: &Pal, caps: Vec<String>) -> El {
    // A chord reads left to right in any window: Ctrl Shift P, never P Shift Ctrl.
    caps.iter().fold(row().key("keys").dir(rune::Direction::Ltr).gap(2.0).center_y(), |r, c| {
        let label = text(c.to_uppercase()).font(LABEL).color(p.muted).offset(0.0, optical_drop(c));
        r.child(row().h(14.0).min_w(14.0).px(4.0).center().radius(2.0).fill(p.layer3).child(label))
    })
}

/// How far to lower a key's symbol so its ink centres in the cap the way a capital letter's
/// does. Inter draws a few symbols above the capitals' middle (ink in 2048ths of an em against
/// a 1490 cap height): ⌃ sits at 792 to 1504, 2.16 pt high at 11 pt, ⏎ at 215 to 1490, 0.58 pt,
/// and ⇧ at 0 to 1606, 0.31 pt. Rounded to half points, one device pixel at 2x, so the label
/// stays crisp.
fn optical_drop(cap: &str) -> f32 {
    let em = match cap {
        "⌃" => (792.0 + 1504.0 - 1490.0) / 2.0,
        "⏎" | "↵" => (215.0 + 1490.0 - 1490.0) / 2.0,
        "⇧" => (1606.0 - 1490.0) / 2.0,
        _ => return 0.0,
    } / 2048.0;
    (em * LABEL.size * 2.0).round() / 2.0
}
