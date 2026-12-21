//! Connect's host adapter; shared controls and dialog chrome live in opencode-ui.

use rune::{Cx, El, row};
use crate::ConnectHost;
pub(crate) use opencode_ui::widgets::{BODY, BODY_MED, LABEL, DIALOG_CLOSE, button, badge, status_row, provider_mark, overlay, Fit, sized_modal};

pub(crate) fn dialog_window<H: ConnectHost + 'static>(s: &H, cx: &Cx<H>) -> [f32; 2] {
    opencode_ui::widgets::dialog_window(cx, s.zoom())
}

/// Unified footer: primary action furthest right (providers/connect/step-actions.tsx).
pub(crate) fn step_actions() -> El {
    row().w_full().justify_end().center_y().gap(8.0)
}

pub(crate) fn search_fold() -> rune_kit::search::Fold {
    rune_kit::search::Fold::for_language(opencode_i18n::locale().tag())
}
