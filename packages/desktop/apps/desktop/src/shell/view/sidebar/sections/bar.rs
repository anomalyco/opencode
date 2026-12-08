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
/// The bar rises 8 pt as it fades in with the first pick and sinks as it goes.
const RISE: f32 = 8.0;
const IN: Spring = Spring::new(0.24, 0.0);
const OUT: Spring = Spring::new(0.18, 0.0);

pub(super) fn bar(s: &App, p: &Pal) -> El {
    let n = sec::state(s).selection.len();
    let keys = crate::keymap::Bind::GroupTabs.keycaps();
    let hint = (!keys.is_empty()).then(|| {
        opencode_ui::keycap::chord(p, &keys, opencode_ui::keycap::Size::Sm, opencode_ui::keycap::Tone::Row).key("keys")
    });
    let group_fill = if p.dark && p.theme == 0 { Color::WHITE.alpha(0.06) } else { p.q.neutral };
    let group = row()
        .key("sections-group")
        .role("button")
        .label_static(t!("rune.sections.new"))
        .help(t!("rune.sections.new"))
        .help_keys(keys)
        .h(BUTTON_H)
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
        .on_press_tx(|s: &mut App, tx: &mut Tx| {
            let uids = sec::state(s).selection.uids().to_vec();
            sec::create(s, &uids, tx);
        })
        .child(text(t!("rune.sections.group")).font(BUTTON).color(p.text))
        .children(hint);
    let clear = row()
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
        .on_press(sec::clear_selection)
        .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted));
    let mut b = row()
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
        .child(group)
        .child(clear)
        .transition(rune::Transition::offset(0.0, RISE).combined(rune::Transition::opacity()).springs(rune::SpringPair::new(IN, OUT)))
        .raise();
    // Lit from above in dark, where a shadow alone is lost on the sidebar; a plain hairline in light.
    b = if p.dark { b.border_gradient(0.5, Color::WHITE.alpha(0.16), Color::WHITE.alpha(0.06)) } else { b.box_shadow(Pal::ring_in(p.border)) };
    for shadow in p.floating {
        b = b.box_shadow(shadow);
    }
    b
}
