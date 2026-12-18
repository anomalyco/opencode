//! Shared Cmd+F Find bar chrome (`240 × 28 pt`, `r6` surface, `13 pt` UI input, `11 pt` tabular
//! match count hidden while empty, and `20 × 20 r4` step/close buttons) shared by session header
//! search, file/diff viewers, and terminal scrollback search.

use rune::{El, Shadow, TextEdit, TextStyle, Transition, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::focus::FocusExt;
use crate::keymap::Bind;
use crate::palette::{Elevate as _, Pal, kit};
use crate::style::{INSTANT, UI};
use crate::virtual_key::with_prefixed_key;

/// Tabular 11 pt match counter text style shared by Find bars and match previews.
pub const COUNT_FONT: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0).features("\"tnum\"");

/// Base single-line Find text field with accessible `placeholder` label.
pub fn input_base(p: &Pal, prefix: &str, edit: &TextEdit, placeholder: &'static str, spellcheck: bool) -> El {
    with_prefixed_key(prefix, "-input", |k| crate::style::field(edit, UI.lh(20.0)).key(k))
        .single_line()
        .truncate_fade()
        .spellcheck(spellcheck)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(p.text)
        .placeholder(placeholder, p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .label(placeholder)
}

/// Previous (`up`) or next match button (`20 × 20 r4`, preserving focus in the Find field).
pub fn step_button_shell(p: &Pal, prefix: &str, up: bool, enabled: bool) -> El {
    let (suffix, label, bind) = if up {
        ("-prev", opencode_i18n::t!("ui.fileSearch.previousMatch"), Bind::FindPrev)
    } else {
        ("-next", opencode_i18n::t!("ui.fileSearch.nextMatch"), Bind::FindNext)
    };
    // Disabled step buttons have a transparent fill, so multiplying 0.4 directly into icon ink
    // matches container `.opacity(0.4)` with zero isolated `Disposition::Render` layer.
    let ink = if enabled { p.icon_muted } else { p.icon_muted.alpha(p.icon_muted.a * 0.4) };
    let glyph = icon(&ic::CHEVRON_DOWN, 16.0).color(ink);
    let glyph = if up { glyph.icon_rotation(std::f32::consts::PI) } else { glyph };
    let b = with_prefixed_key(prefix, suffix, |k| row().key(k))
        .role("button")
        .label_static(label)
        .help(label)
        .help_keys(bind.keycaps())
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .preserve_focus_on_press(true)
        .child(glyph);
    if enabled {
        b.focus_inset(p).hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT)
    } else {
        b.disabled(true).focusable(false)
    }
}

/// Dismiss button (`20 × 20 r4`) with `Esc` shortcut hint.
pub fn close_button_shell(p: &Pal, prefix: &str) -> El {
    let close_label = opencode_i18n::t!("ui.common.close");
    with_prefixed_key(prefix, "-close", |k| row().key(k))
        .role("button")
        .label_static(close_label)
        .help(close_label)
        .help_keys([opencode_i18n::t!("common.key.esc")])
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .child(icon(&ic::XMARK_SMALL, 16.0).color(p.icon_muted))
}

/// Assembles the `240 × 28 pt` Find bar surface. When `floating` is `Some(top)`, pins the bar
/// at `(top, right: 8.0)` with `p.floating` elevation; when `None`, draws an inline header bar
/// with `Pal::ring_out(p.border)` at rest.
#[allow(clippy::too_many_arguments)]
pub fn chrome(
    p: &Pal,
    root_key: &str,
    prefix: &str,
    floating: Option<f32>,
    focused: bool,
    count: Option<String>,
    field: El,
    steps: [El; 2],
    close_btn: El,
) -> El {
    let count_el = count.map(|c| with_prefixed_key(prefix, "-count", |k| text(c).key(k)).font(COUNT_FONT).color(p.muted));
    chrome_with_count(p, root_key, prefix, floating, focused, count_el, field, steps, close_btn)
}

/// Like [`chrome`], taking a caller-built `count_el` (for interactive match preview triggers).
#[allow(clippy::too_many_arguments)]
pub fn chrome_with_count(
    p: &Pal,
    root_key: &str,
    prefix: &str,
    floating: Option<f32>,
    focused: bool,
    count_el: Option<El>,
    field: El,
    steps: [El; 2],
    close_btn: El,
) -> El {
    let bar = row().key(root_key);
    let bar = match (kit(p).forced, floating.is_some(), focused) {
        (Some(highlight), _, _) => {
            let bar = bar.box_shadow(Shadow { spread: 1.0, color: p.text, ..Shadow::default() });
            if focused { bar.outline(2.0, 2.0, highlight) } else { bar }
        }
        (None, true, true) => {
            // Keep `p.floating`'s drop shadows while replacing its resting 0.5 pt outer ring and
            // top lit edge with the 1 pt focus ring so the two rings do not double up.
            let [far, near, _, _] = p.floating;
            bar.box_shadow(far)
                .box_shadow(near)
                .box_shadow(Shadow { spread: 1.0, color: p.v2.border_focus, ..Shadow::default() })
        }
        (None, true, false) => bar.elevate(p.floating),
        (None, false, true) => bar.box_shadow(Shadow { spread: 1.0, color: p.v2.border_focus, ..Shadow::default() }),
        (None, false, false) => bar.box_shadow(Pal::ring_out(p.border)),
    };
    let bar = match floating {
        Some(top) => bar.pin(None, Some(if top < 0.0 { 8.0 } else { top }), Some(8.0), None),
        None => bar,
    };
    bar.transition(Transition::none())
        .h(28.0)
        .w(240.0)
        .pl(8.0)
        .pr(4.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(p.bg_base)
        .child(
            with_prefixed_key(prefix, "-value", |k| row().key(k))
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted))
                .child(field),
        )
        .children(count_el)
        .child(with_prefixed_key(prefix, "-actions", |k| row().key(k)).center_y().children(steps).child(close_btn))
}
