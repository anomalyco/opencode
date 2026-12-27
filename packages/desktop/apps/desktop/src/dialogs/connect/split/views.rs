//! Visible themed `LazyView` loading skeletons and Retry/Reload failure cards for the server
//! modals (`dialog`, `remove`) and full-window `connect_screen` while the `connect_servers` Wasm chunk loads.

use opencode_i18n::t;
use rune::lazy::{LazyError, LazyView};
use rune::split::{SplitError, SplitSlot};
use rune::{Cx, El, Tx, col, el, row, text};
use rune_kit::ButtonVariant;
use session_view::dialog::DialogSize;

use super::CONNECT_SPLIT;
use super::servers::ServerSplitVtable;
use crate::App;
use crate::palette::{Pal, kit};
use crate::servers::{connect_screen, dialog, remove};
use crate::surfaces::split::skeleton_bar;
use crate::widgets::{self, DialogKind, Fit};

#[derive(Clone, Copy)]
struct ModalMeta {
    modal_key: &'static str,
    card_key: &'static str,
    region_key: &'static str,
    title: &'static str,
    noun: &'static str,
    failed_key: &'static str,
    reload_key: &'static str,
    retry_key: &'static str,
    close_key: &'static str,
}

const DIALOG_META: ModalMeta = ModalMeta {
    modal_key: "dialog-server-modal",
    card_key: "dialog-server",
    region_key: "server-dialog-split-region",
    title: "Server",
    noun: "server dialog",
    failed_key: "server-dialog-split-failed",
    reload_key: "server-dialog-split-reload",
    retry_key: "server-dialog-split-retry",
    close_key: "server-dialog-split-close",
};

const REMOVE_META: ModalMeta = ModalMeta {
    modal_key: "server-remove-dialog",
    card_key: "server-remove-card",
    region_key: "server-remove-split-region",
    title: "Remove server",
    noun: "remove server dialog",
    failed_key: "server-remove-split-failed",
    reload_key: "server-remove-split-reload",
    retry_key: "server-remove-split-retry",
    close_key: "server-remove-split-close",
};

fn failure_copy(noun: &str, err: &LazyError<SplitError>) -> (bool, String, String) {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale {
        "A new version is available".to_owned()
    } else {
        format!("Couldn't load the {noun}")
    };
    let detail = if stale {
        format!("Reload the page to open the {noun} with the latest build.")
    } else if matches!(err, LazyError::TimedOut) {
        "Loading timed out. Check your connection and try again.".to_owned()
    } else {
        "Check your connection and try again.".to_owned()
    };
    (stale, title, detail)
}

fn primary_action(
    p: &Pal,
    stale: bool,
    reload_key: &'static str,
    retry_key: &'static str,
) -> El {
    let k = &kit(p);
    if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                if !super::reload_browser_page() {
                    super::servers_loader::retry_load(s, tx);
                }
            })
            .build(k)
            .key(reload_key)
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                super::servers_loader::retry_load(s, tx);
            })
            .build(k)
            .key(retry_key)
    }
}

fn failed_modal(
    p: &Pal,
    err: &LazyError<SplitError>,
    meta: ModalMeta,
    on_close: fn(&mut App, &mut Tx),
) -> El {
    let (stale, title, detail) = failure_copy(meta.noun, err);
    let primary = primary_action(p, stale, meta.reload_key, meta.retry_key);
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(on_close)
        .build(&kit(p))
        .key(meta.close_key);
    col()
        .key(meta.failed_key)
        .w_full()
        .padding(20.0)
        .gap(12.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary).child(close))
}

fn render_modal_fallback(
    s: &App,
    p: &Pal,
    cx: &Cx<App>,
    slot: &SplitSlot<ServerSplitVtable>,
    meta: ModalMeta,
    on_close: fn(&mut App, &mut Tx),
) -> Vec<El> {
    let win = widgets::dialog_window(cx, s.effective_zoom());
    let body = LazyView::new(slot)
        .region(meta.region_key, meta.title)
        .placeholder(|| super::fallback::dialog_skeleton(p, DialogSize::Normal))
        .failed(|err| failed_modal(p, err, meta, on_close))
        .ready(|_| super::fallback::dialog_skeleton(p, DialogSize::Normal))
        .finish()
        .w_full();
    let card = widgets::dialog_card(p, DialogKind::Form)
        .key(meta.card_key)
        .label(meta.title)
        .child(body)
        .modal_tx(true, on_close);
    widgets::sized_modal(meta.modal_key, p, DialogSize::Normal, Fit::Content, win, card)
}

pub(crate) fn render_dialog_view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let split = s.kernel.slots.get(&CONNECT_SPLIT);
    let direct = dialog::is_open_direct(s);
    if direct && let Some(m) = split.servers_split.ready_module() {
        return (m.dialog_view)(s, p, cx);
    }
    if !direct && !split.servers.has_dialog() {
        return Vec::new();
    }
    render_modal_fallback(s, p, cx, split.servers_split.slot(), DIALOG_META, dialog::close)
}

pub(crate) fn render_remove_view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let split = s.kernel.slots.get(&CONNECT_SPLIT);
    let confirming = remove::is_confirming(s);
    if confirming && let Some(m) = split.servers_split.ready_module() {
        return (m.remove_view)(s, p, cx);
    }
    if !confirming && !split.servers.has_remove() && !remove::is_open_direct(s) {
        return Vec::new();
    }
    render_modal_fallback(s, p, cx, split.servers_split.slot(), REMOVE_META, remove::cancel)
}

fn connect_screen_skeleton(p: &Pal) -> El {
    let header = col()
        .w_full()
        .items_center()
        .gap(10.0)
        .mb(16.0)
        .child(skeleton_bar(p, 160.0, 26.0, 0.24))
        .child(skeleton_bar(p, 200.0, 18.0, 0.72))
        .child(skeleton_bar(p, 260.0, 12.0, 0.48));
    let card = col()
        .w_full()
        .padding(20.0)
        .gap(12.0)
        .radius(10.0)
        .fill(p.layer1)
        .border(0.5, p.border_muted)
        .child(skeleton_bar(p, 110.0, 12.0, 0.65))
        .child(el().w_full().h(44.0).radius(6.0).fill(p.border_muted.alpha(0.32)))
        .child(el().w_full().h(44.0).radius(6.0).fill(p.border_muted.alpha(0.5)));
    col()
        .key("connect-screen-skeleton")
        .w_full()
        .max_w(360.0)
        .items_center()
        .gap(12.0)
        .child(header)
        .child(card)
}

fn connect_screen_failed(p: &Pal, err: &LazyError<SplitError>) -> El {
    let (stale, title, detail) = failure_copy("connect screen", err);
    let primary = primary_action(p, stale, "connect-screen-reload", "connect-screen-retry");
    col()
        .key("connect-screen-failed")
        .w_full()
        .max_w(360.0)
        .padding(20.0)
        .gap(12.0)
        .radius(10.0)
        .fill(p.layer1)
        .border(0.5, p.border_muted)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary))
}

pub(crate) fn render_connect_screen_view(s: &App, p: &Pal, cx: &Cx<App>) -> El {
    let split = s.kernel.slots.get(&CONNECT_SPLIT);
    let direct = connect_screen::is_open_direct(s);
    if direct && let Some(m) = split.servers_split.ready_module() {
        return (m.connect_screen_view)(s, p, cx);
    }
    if !direct && !split.servers.has_connect_screen() {
        return el().key("connect-server-empty").w_full().h_full().fill(p.bg_base);
    }
    let body = LazyView::new(split.servers_split.slot())
        .region("connect-screen-split-region", t!("server.connect.title"))
        .region_role("group")
        .placeholder(|| connect_screen_skeleton(p))
        .failed(|err| connect_screen_failed(p, err))
        .ready(|_| connect_screen_skeleton(p))
        .finish()
        .w_full()
        .max_w(360.0);
    col()
        .key("connect-server")
        .role("main")
        .label(t!("server.connect.title"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(p.bg_base)
        .center()
        .px(24.0)
        .py(32.0)
        .child(body)
}
