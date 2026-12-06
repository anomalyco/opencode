//! MCP's host adapter; shared controls and dialog chrome live in opencode-ui.

use rune::{Cx, El};
use opencode_ui::palette::Pal;
use opencode_ui::widgets::{DialogSize, Fit};
use crate::McpHost;
pub(crate) use opencode_ui::widgets::{BODY, LABEL, DIALOG_CLOSE, button, status_row, modal};
pub use opencode_ui::widgets::{status_ink, status_dot};
pub(crate) const TITLE: rune::TextStyle = opencode_ui::dialog::TITLE;

pub(crate) fn dialog_window<H: McpHost + 'static>(s: &H, cx: &Cx<H>) -> [f32; 2] {
    opencode_ui::widgets::dialog_window(cx, s.zoom())
}

pub(crate) fn fixed_modal(key: &str, p: &Pal, size: DialogSize, win: [f32; 2], card: El) -> Vec<El> {
    opencode_ui::widgets::sized_modal(key, p, size, Fit::Fixed, win, card)
}
