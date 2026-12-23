//! Loading skeleton, retry/reload failure card, and stale-build browser reload helper shared by
//! the `connect` and `devtools` lazy Wasm split boundaries.

use opencode_i18n::t;
use rune::lazy::LazyError;
use rune::split::SplitError;
use rune::{El, Tx, col, el, row, text};
use rune_kit::ButtonVariant;
use session_view::dialog::DialogSize;
use session_view::palette::Pal;

use super::split::{self, SplitOverlay};
use crate::palette::kit;
pub(crate) use crate::surfaces::split::reload_browser_page;
use crate::{App, widgets};

fn skeleton_bar(p: &Pal, w: f32, h: f32, alpha: f32) -> El {
    el().w(w).h(h).radius(4.0).fill(p.border_muted.alpha(alpha))
}

pub(super) fn dialog_skeleton(p: &Pal, size: DialogSize) -> El {
    let base = col().key("connect-split-skeleton").w_full().padding(20.0).gap(12.0)
        .child(skeleton_bar(p, 180.0, 14.0, 0.85))
        .child(skeleton_bar(p, 260.0, 10.0, 0.55));
    match size {
        DialogSize::Normal => base.child(skeleton_bar(p, 200.0, 10.0, 0.45)),
        DialogSize::Large | DialogSize::Tall | DialogSize::XLarge | DialogSize::Fullscreen => base
            .child(skeleton_bar(p, 280.0, 12.0, 0.6))
            .child(skeleton_bar(p, 220.0, 12.0, 0.5))
            .child(skeleton_bar(p, 250.0, 12.0, 0.45))
            .child(skeleton_bar(p, 190.0, 12.0, 0.4)),
    }
}

pub(super) fn dialog_failed(p: &Pal, which: SplitOverlay, noun: &str, err: &LazyError<SplitError>) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale { "A new version is available".to_owned() } else { format!("Couldn't load the {noun}") };
    let detail = if stale {
        format!("Reload the page to open the {noun} with the latest build.")
    } else if matches!(err, LazyError::TimedOut) {
        "Loading timed out. Check your connection and try again.".to_owned()
    } else {
        "Check your connection and try again.".to_owned()
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { split::retry_load(s, tx); } })
            .build(k)
            .key("connect-split-reload")
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); split::retry_load(s, tx); })
            .build(k)
            .key("connect-split-retry")
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(move |s: &mut App, tx: &mut Tx| split::dismiss_overlay(s, tx, which))
        .build(k)
        .key("connect-split-close");
    col().key("connect-split-failed").w_full().padding(20.0).gap(12.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary).child(close))
}
