//! Quote-specific widgets for the floating comment editor; shared compact comment widgets live in
//! [`opencode_ui::compact_comment`].

use rune::{El, TextStyle, row, text};
use session_view::palette::Pal;

pub use opencode_ui::compact_comment::{
    CHECK, CompactAction, FieldAct, compact_action_shell, compact_field_scroller,
    compact_input_field, mention_rows, preview_bar,
};

use super::super::QuoteHost;
use super::{delivery, primary_delivery, saved};

/// The alert under a failed send: 12 on the 16 pt compact line.
const ALERT: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);

pub(super) fn alert_shell(p: &Pal, failed: bool) -> Option<El> {
    failed.then(|| {
        row()
            .key("quote-comment-failed")
            .role("alert")
            .w_full()
            .px(12.0)
            .pb(12.0)
            .child(
                text(opencode_i18n::t!("session.quote.sendFailed"))
                    .font(ALERT)
                    .color(p.text)
                    .wrap(),
            )
    })
}

pub(super) fn action_shell(
    host: &dyn QuoteHost,
    p: &Pal,
    draft: &str,
    alternate: bool,
    sending: bool,
    key: u64,
) -> (El, bool) {
    let empty = draft.trim().is_empty();
    let runnable = host.quote_slash_runnable(draft);
    let primary_label = if runnable {
        primary_delivery(host)
    } else if !saved(host, key).trim().is_empty() {
        opencode_i18n::t!("common.save")
    } else if !empty {
        opencode_i18n::t!("session.quote.addComment")
    } else {
        opencode_i18n::t!("session.quote.done")
    };
    CompactAction {
        key: "quote-comment-submit",
        empty,
        alternate,
        sending,
        available: host.can_send_quote(),
        primary_label,
        alt_label: delivery(host),
        alt_keys: [
            opencode_i18n::t!("common.key.ctrl").to_owned(),
            "⏎".to_owned(),
        ],
    }
    .shell_send(p, runnable)
}
