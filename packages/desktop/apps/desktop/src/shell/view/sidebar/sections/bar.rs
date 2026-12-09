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
/// `Compact chip` and `Inline` (`look::GROUP_BAR`): a pill this tall around a smaller Group.
pub(super) const CHIP_H: f32 = 28.0;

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
    b.box_shadow(near).box_shadow(far)
}

/// `Compact chip` / `Inline`: the count, Group and Clear in a small pill, placed by the caller.
pub(super) fn chip(s: &App, p: &Pal) -> El {
    let n = sec::state(s).selection.len();
    let c = row()
        .key("sections-chip")
        .role("toolbar")
        .label(t!("rune.sections.selected", count = n))
        .h(CHIP_H)
        .pl(10.0)
        .pr(2.0)
        .gap(6.0)
        .center_y()
        .radius(CHIP_H / 2.0)
        .fill(if p.dark { p.layer1 } else { p.layer2 })
        .child(text(n.to_string()).key("count").font(COUNT).color(p.muted))
        .child(group_button(p, 22.0).radius(11.0))
        .child(clear_button(p))
        .transition(rune::Transition::none());
    lift(p, c)
}

/// The Group bar at the sidebar's foot: today's full-width bar, or the compact chip at its end.
pub(super) fn bar(s: &App, p: &Pal, look: super::look::Bar) -> El {
    if look == super::look::Bar::Compact {
        return chip(s, p).pin(None, None, Some(0.0), Some(0.0)).raise();
    }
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
        .child(text(t!("rune.sections.selected", count = n)).key("count").font(COUNT).color(p.muted).grow(1.0).shrink().min_w(0.0).truncate())
        .child(group_button(p, BUTTON_H))
        .child(clear_button(p))
        .transition(rune::Transition::none())
        .raise();
    lift(p, b)
}
