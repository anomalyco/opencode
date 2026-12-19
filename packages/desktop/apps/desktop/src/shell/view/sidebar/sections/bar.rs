//! The selection bar: while tabs are selected, a small raised bar along the sidebar's foot, as
//! wide as a tab's pill, counts them (on the tabs' spine) and offers Group (⌘G, a new section of
//! them) and Clear (Esc), its cross on the tabs' own end column.

use super::*;
use crate::tabs::sections as sec;
use opencode_i18n::t;

const COUNT: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0).features("\"tnum\"");
const BUTTON: TextStyle = TextStyle::new(12.0, 520.0).lh(16.0);
/// The bar's height; its buttons stand 6 pt in from its edges all round.
pub(super) const H: f32 = 36.0;
const BUTTON_H: f32 = 24.0;

/// Group (⌘G) for the selection, `h` tall.
fn group_button(p: &Pal, h: f32) -> El {
    let keys = crate::keymap::Bind::GroupTabs.keycaps();
    let hint = (!keys.is_empty()).then(|| {
        opencode_ui::keycap::chord(p, &keys, opencode_ui::keycap::Size::Sm, opencode_ui::keycap::Tone::Row).key("keys")
    });
    let group_fill = if p.dark && p.theme == 0 { Color::WHITE.alpha(0.06) } else { p.q.neutral };
    row()
        .key("sections-group")
        .role("button")
        .label_static(t!("rune.sections.new"))
        .help(t!("rune.sections.new"))
        .help_keys(keys)
        .h(h)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .fill(group_fill)
        .elevate(opencode_ui::toast::neutral_lift(p))
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .on_press(|s: &mut App, tx: &mut Tx| {
            let uids = sec::state(s).selection.uids().to_vec();
            sec::create(s, &uids, tx);
        })
        .child(text(t!("rune.sections.group")).font(BUTTON).color(p.text))
        .children(hint)
}

/// Clear (Esc), on the tabs' own end column.
fn clear_button(p: &Pal) -> El {
    row()
        .key("sections-clear")
        .role("button")
        .label_static(t!("rune.sections.clearSelection"))
        .help(t!("rune.sections.clearSelection"))
        .size(super::row::SLOT, super::row::SLOT)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .on_press(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            sec::clear_selection(s);
        })
        .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted))
}

/// The bar's raised surface: lit from above in dark, where a shadow alone is lost on the
/// sidebar; a plain hairline in light.
fn lift(p: &Pal, b: El) -> El {
    // Only apply `p.floating`'s drop shadows (`[0..2]`); `[2]` and `[3]` paint an outer 0.5 pt
    // ring + top lit edge that otherwise double up against the custom inner rim above.
    let [far, near, _, _] = p.floating;
    let b = if p.dark { b.border_gradient(0.5, Color::WHITE.alpha(0.16), Color::WHITE.alpha(0.06)) } else { b.box_shadow(Pal::ring_in(p.border)) };
    b.box_shadow(far).box_shadow(near)
}

/// The Group bar at the sidebar's foot.
pub(super) fn bar(s: &App, p: &Pal) -> El {
    let n = sec::state(s).selection.len();
    let b = row()
        .key("sections-bar")
        .role("toolbar")
        .label(t!("rune.sections.selected", count = n))
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(H)
        .pl(8.0)
        .pr(super::row::SLOT_END)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(if p.dark { p.layer1 } else { p.layer2 })
        .child(text(t!("rune.sections.selected", count = n)).key("count").font(COUNT).color(p.muted).grow(1.0).shrink().min_w(0.0).truncate_fade_width(super::super::section_head::FADE / COUNT.size))
        .child(group_button(p, BUTTON_H))
        .child(clear_button(p))
        .transition(rune::Transition::none())
        .raise();
    lift(p, b)
}
