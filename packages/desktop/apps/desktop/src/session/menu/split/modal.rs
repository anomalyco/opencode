//! Visible `LazyView` placeholder and failure/stale-build recovery modal for pending delete and
//! rename dialogs while `#[rune::split("session_menu")]` loads
//! (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use opencode_i18n::t;
use opencode_kernel::AppEnv;
use rune::lazy::{LazyError, LazyView};
use rune::split::SplitError;
use rune::{Cx, El, Tx, col, el, row, text};
use rune_kit::ButtonVariant;

use super::SESSION_MENU_SPLIT;
use super::lazy::{dismiss_modal, retry_modal, schedule_poll_now};
use super::pending::{ModalKind, ModalMeta};
use crate::App;
use crate::palette::{Pal, kit};
use crate::surfaces::split::{reload_browser_page, skeleton_bar, toast_load_failure};
use crate::widgets::{self, DialogKind, DialogSize, Fit};

fn modal_skeleton(p: &Pal, meta: &'static ModalMeta) -> El {
    col().key(meta.skeleton).w_full().padding(20.0).gap(12.0)
        .child(skeleton_bar(p, 160.0, 14.0, 0.85))
        .child(skeleton_bar(p, 260.0, 12.0, 0.55))
        .child(skeleton_bar(p, 200.0, 12.0, 0.4))
}

fn modal_failed(p: &Pal, kind: ModalKind, err: &LazyError<SplitError>) -> El {
    let meta = kind.meta();
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale {
        "A new version is available".to_owned()
    } else {
        format!("Couldn't load the {}", meta.noun)
    };
    let detail = if stale {
        format!("Reload the page to open the {} with the latest build.", meta.noun)
    } else if matches!(err, LazyError::TimedOut) {
        "Loading timed out. Check your connection and try again.".to_owned()
    } else {
        "Check your connection and try again.".to_owned()
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                if !reload_browser_page() {
                    toast_load_failure(s, meta.noun, true);
                }
            })
            .build(k)
            .key(meta.reload)
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                retry_modal(s, kind, tx);
            })
            .build(k)
            .key(meta.retry)
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(move |s: &mut App, tx: &mut Tx| dismiss_modal(s, kind, tx))
        .build(k)
        .key(meta.close);
    col().key(meta.failed).w_full().padding(20.0).gap(12.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary).child(close))
}

pub(super) fn render_pending_modal(s: &App, cx: &Cx<App>, kind: ModalKind) -> Vec<El> {
    let split = s.kernel.slots.get(&SESSION_MENU_SPLIT);
    let Some(show) = split.lazy.check_modal(s, kind, true) else {
        return Vec::new();
    };
    if !show || split.slot.value().is_some() {
        schedule_poll_now(s);
    }
    if !show {
        return Vec::new();
    }
    let meta = kind.meta();
    let p = &crate::palette::pal(s.dark(cx));
    let win = widgets::dialog_window(cx, AppEnv::zoom(s));
    let body = if split.phase.is_requested() && split.slot.is_failed() {
        modal_skeleton(p, meta)
    } else {
        LazyView::new(&split.slot)
            .region(meta.region, kind.title())
            .placeholder(|| modal_skeleton(p, meta))
            .failed(|err| modal_failed(p, kind, err))
            .ready(|_| el())
            .finish()
            .w_full()
    };
    let card = widgets::dialog_card(p, DialogKind::Form)
        .key(meta.card)
        .child(body)
        .modal_tx(true, move |s: &mut App, tx: &mut Tx| dismiss_modal(s, kind, tx));
    widgets::sized_modal(meta.modal, p, DialogSize::Normal, Fit::Content, win, card)
}
