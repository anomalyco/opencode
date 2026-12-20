//! The search dialog's type tabs, under its field (`tabs.rs`).

use opencode_i18n::t;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI_SMALL;
use rune::{Color, El, Spring, Transition, Tx, row, text};

use crate::SwitcherPalette;
use crate::tabs::{self, MODES};

const TAB_H: f32 = 24.0;
/// The tab row under the field: 4 above its tabs.
const TABS_H: f32 = 4.0 + TAB_H;

/// The tab row's height: none without the unified dialog (`unified_search`).
pub(super) fn height(host: &dyn crate::SwitcherHost) -> f32 {
    if host.unified_search() { TABS_H } else { 0.0 }
}

/// One tab a mode. The field keeps the keys: a press changes the tab and leaves the caret.
pub(super) fn strip<H: SwitcherPalette>(s: &H, p: &Pal) -> El {
    let chosen = s.switcher().mode;
    row().key("switcher-tabs").role("tablist").label_static(t!("rune.search.type")).w_full().h(TABS_H).pt(4.0).gap(2.0).children(MODES.iter().enumerate().map(|(i, &mode)| {
        let on = mode == chosen;
        row()
            .key(format!("switcher-tab-{i}"))
            .role("tab")
            .label_static(tabs::label(mode))
            .focus_selected(on)
            .h(TAB_H)
            .px(8.0)
            .center_y()
            .radius(6.0)
            .fill(if on { p.layer2 } else { Color::TRANSPARENT })
            .hover(p.hover)
            .preserve_focus_on_press(true)
            .focus_inset(p)
            .transition(Transition::none())
            .motion(Spring::NONE)
            .child(text(tabs::label(mode)).font(UI_SMALL).color(if on { p.text } else { p.muted }))
            .on_press(move |s: &mut H, tx: &mut Tx| tabs::switch(s, mode, tx))
    }))
}