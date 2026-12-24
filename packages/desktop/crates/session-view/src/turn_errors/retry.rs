//! Optional `Retry` action appended below the latest terminal failed turn's error row.

use opencode_kit::model::StepError;
use opencode_ui::palette::kit;
use opencode_ui::widgets;
use rune::{El, Tx, col, row};
use rune_kit::ButtonVariant;

use crate::TimelineHost;
use crate::palette::Pal;

/// Whether the host offers a manual retry action on the latest failed turn's error row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TurnRetryState {
    #[default]
    Hidden,
    Ready,
    /// A retry request is in flight or accepted and awaiting `session.execution.started`.
    Pending,
}

/// Wraps `body` with a `Retry` button below it when `state` is not [`TurnRetryState::Hidden`].
/// Standard warning-mark rows indent the button by `16 + 8 = 24 pt` to align with the error text;
/// limit and Go status notices have no leading icon and stay flush left.
pub fn with_retry<S: TimelineHost>(
    p: &Pal,
    session: &str,
    state: TurnRetryState,
    failure: Option<&StepError>,
    base_ms: i64,
    body: El,
) -> El {
    let pending = match state {
        TurnRetryState::Hidden => return body,
        TurnRetryState::Ready => false,
        TurnRetryState::Pending => true,
    };
    let label = if pending {
        opencode_i18n::t!("rune.retry.retrying")
    } else {
        opencode_i18n::t!("rune.send.retry")
    };
    let mut btn = widgets::button(label, ButtonVariant::Neutral).disabled(pending);
    if !pending {
        let sid = session.to_owned();
        btn = btn.on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.retry_turn(&sid, tx);
        });
    }
    let indent = if super::is_status_notice(failure, base_ms) { 0.0 } else { 24.0 };
    let k = kit(p);
    col()
        .key("error-with-retry")
        .w_full()
        .gap(8.0)
        .child(body)
        .child(row().key("retry-row").pl(indent).child(btn.build(&k).key("turn-retry")))
}