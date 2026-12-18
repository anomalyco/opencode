//! Shared toolbar button and separator helpers for composer pickers.

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::INSTANT;
use rune::{El, TextStyle, icon, row, text};
use rune_theme_opencode::icons as ic;

/// Ghost toolbar button around any label: `button-v2` ghost-muted at size normal
/// (`button.css:41-44, 247-283`), 28 tall with 6 pt corners and 11 in from its start. The chevron
/// (`editor.tsx:1108`, `-ms-0.5 -me-1` on the 6 pt gap) sits 4 after the label and 7 in from the
/// end, in `icon-icon-muted` (`icon-icon-base` while `open`). Its keyboard ring sits 2 inside it
/// (`editor.css:70-73`).
pub(crate) fn ghost_with(p: &Pal, key: &str, label: El, chevron: bool, open: bool) -> El {
    let room = chevron;
    row()
        .key(key)
        .role("button")
        .h(28.0)
        .pl(11.0)
        .pr(if room { 7.0 } else { 11.0 })
        .gap(4.0)
        .center_y()
        .radius(6.0)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .focus_inset(p)
        .child(label)
        .children(room.then(|| {
            icon(&ic::CHEVRON_DOWN, 16.0)
                .key("chevron")
                .color(if open { p.icon } else { p.icon_muted })
                .opacity_motion(INSTANT)
        }))
}

/// The `/` between a provider and its model (`slash.css`): the neighbouring text's size and
/// the page's 440 (`var(--font-weight-normal)` is never set), `icon-icon-faint`, 6 pt of space
/// to its ink on each side.
pub(crate) fn slash(p: &Pal, gap: f32) -> El {
    // The margins less the glyph's side bearings (`margin-inline: -0.25px -0.34px`).
    text("/")
        .font(SLASH)
        .color(p.icon_faint)
        .ml((gap - 0.5).max(0.0) - 0.25)
        .mr((gap - 0.5).max(0.0) - 0.34)
}

const SLASH: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
