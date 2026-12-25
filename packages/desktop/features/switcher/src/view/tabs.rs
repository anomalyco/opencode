//! The unified search dialog's filter bar: underline type tabs on the left and the project filter
//! trigger on the right, sitting directly on the header's bottom hairline.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI_SMALL;
use rune::{Color, El, Spring, TextStyle, Transition, Tx, el, row, text};

use crate::tabs::{self, MODES};
use crate::{SwitcherHost, SwitcherPalette, scope};

pub(super) const TABS_H: f32 = 32.0;
const TAB_ACTIVE: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);

pub(super) fn visible(host: &dyn SwitcherHost) -> bool {
    host.unified_search() && !scope::explicit_pick(host)
}

pub(super) fn height(host: &dyn SwitcherHost) -> f32 {
    if visible(host) { TABS_H } else { 0.0 }
}

/// Underline tabs on the left (`14 pt` left text edge) and the project filter on the right.
pub(super) fn strip<H: SwitcherPalette>(s: &H, p: &Pal) -> El {
    let chosen = s.switcher().mode;
    let tab_list = row()
        .key("switcher-tabs")
        .role("tablist")
        .label_static(t!("rune.search.type"))
        .h_full()
        .gap(16.0)
        .center_y()
        .children(MODES.iter().enumerate().map(|(i, &mode)| {
            let on = mode == chosen;
            row()
                .key(format!("switcher-tab-{i}"))
                .role("tab")
                .label_static(tabs::label(mode))
                .focus_selected(on)
                .h_full()
                .pt(2.0)
                .center_y()
                .border_sides([0.0, 0.0, 2.0, 0.0], if on { p.text } else { Color::TRANSPARENT })
                .border_layout()
                .hover_group()
                .preserve_focus_on_press(true)
                .focus_inset(p)
                .transition(Transition::none())
                .motion(Spring::NONE)
                .child(
                    text(tabs::label(mode))
                        .font(if on { TAB_ACTIVE } else { UI_SMALL })
                        .color(if on { p.text } else { p.muted })
                        .group_color(p.text),
                )
                .on_press(move |s: &mut H, tx: &mut Tx| tabs::switch(s, mode, tx))
        }));
    row()
        .key("switcher-toolbar")
        .w_full()
        .h(TABS_H)
        .pl(14.0)
        .pr(14.0)
        .center_y()
        .gap(8.0)
        .child(tab_list)
        .child(el().grow(1.0).shrink().min_w(0.0).a11y_hidden())
        .children(super::scope::trigger(s, p))
}
