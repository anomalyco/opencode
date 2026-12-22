//! Compact loading and retry/reload fallback views shown on `wasm32` while the lazy
//! `terminal_overlays` chunk downloads.

#![forbid(unsafe_code)]

use opencode_i18n::t;
use opencode_ui::dialog::TITLE;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate, Pal, kit};
use opencode_ui::style::UI;
use opencode_ui::widgets::{
    BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal,
};
use rune::{Cx, El, Tx, col, el, row, spacer, text};
use rune_kit::{ButtonVariant, Kit, Loader};

use super::{LoadState, cancel_find_for, invoke_cancel, invoke_reload, load_state, request_retry};
use crate::{TerminalSurfaceHost, ops};

/// Outer height of the mobile extra-key touch bar (`touch_keys::STRIP_H`), preserved while loading.
const TOUCH_STRIP_H: f32 = 53.0;

struct ModalKeys {
    root: &'static str,
    card: &'static str,
    body: &'static str,
    footer: &'static str,
    cancel: &'static str,
    retry: &'static str,
    reload: &'static str,
}

const PASTE_KEYS: ModalKeys = ModalKeys {
    root: "terminal-paste",
    card: "terminal-paste-card",
    body: "terminal-paste-split-body",
    footer: "terminal-paste-footer",
    cancel: "terminal-paste-cancel",
    retry: "terminal-paste-split-retry",
    reload: "terminal-paste-split-reload",
};

const OSC8_KEYS: ModalKeys = ModalKeys {
    root: "terminal-osc8",
    card: "terminal-osc8-dialog",
    body: "terminal-osc8-split-body",
    footer: "terminal-osc8-split-footer",
    cancel: "terminal-osc8-cancel",
    retry: "terminal-osc8-split-retry",
    reload: "terminal-osc8-split-reload",
};

fn paste_dismiss<H: TerminalSurfaceHost + 'static>(s: &mut H, tx: &mut Tx) {
    crate::paste::answer_paste(s, false, tx);
    invoke_cancel(s, tx);
}

fn osc8_dismiss<H: TerminalSurfaceHost + 'static>(s: &mut H, tx: &mut Tx) {
    crate::osc8::answer(s, false, tx);
    invoke_cancel(s, tx);
}

fn paste_title(raw: &str) -> String {
    let count = crate::paste::without_last_break(raw)
        .bytes()
        .filter(|&b| b == b'\n')
        .count()
        + 1;
    if count == 1 {
        t!("rune.terminal.paste.titleOne").to_owned()
    } else {
        t!("rune.terminal.paste.title", count = count.to_string())
    }
}

pub(super) fn paste_modal<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    cx: &Cx<H>,
    raw: &str,
) -> Vec<El> {
    modal(s, p, cx, &PASTE_KEYS, paste_title(raw), paste_dismiss::<H>)
}

pub(super) fn osc8_modal<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let title = t!("rune.terminal.link.confirm").to_owned();
    modal(s, p, cx, &OSC8_KEYS, title, osc8_dismiss::<H>)
}

fn recovery_button<H: TerminalSurfaceHost + 'static>(
    k: &Kit,
    stale: bool,
    variant: ButtonVariant,
    reload_key: &'static str,
    retry_key: &'static str,
) -> El {
    let (label, key) = if stale {
        (t!("rune.plugins.reload"), reload_key)
    } else {
        (t!("common.retry"), retry_key)
    };
    button(label, variant)
        .on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            if stale {
                invoke_reload(s);
                return;
            }
            request_retry();
            let _touched = s.terminal_mut();
        })
        .build(k)
        .key(key)
}

fn modal<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    cx: &Cx<H>,
    keys: &ModalKeys,
    title: String,
    dismiss: fn(&mut H, &mut Tx),
) -> Vec<El> {
    let k = &kit(p);
    let (body, footer) = match load_state() {
        LoadState::Failed { stale } => {
            let body = col()
                .key(keys.body)
                .w_full()
                .padding(16.0)
                .gap(4.0)
                .child(text(title.clone()).font(TITLE).color(p.text))
                .child(
                    text(t!("common.requestFailed"))
                        .role("alert")
                        .font(BODY)
                        .color(p.muted)
                        .wrap()
                        .w_full(),
                );
            let close_btn = button(t!("common.close"), ButtonVariant::Ghost)
                .on_press(dismiss)
                .build(k)
                .key(keys.cancel)
                .focus_default(p);
            let primary =
                recovery_button::<H>(k, stale, ButtonVariant::Contrast, keys.reload, keys.retry)
                    .focus_default(p)
                    .autofocus();
            let footer = row()
                .key(keys.footer)
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .child(spacer())
                .child(close_btn)
                .child(primary);
            (body, footer)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => {
            let body = col()
                .key(keys.body)
                .w_full()
                .padding(16.0)
                .gap(10.0)
                .child(text(title.clone()).font(TITLE).color(p.text))
                .child(
                    row()
                        .role("status")
                        .gap(8.0)
                        .center_y()
                        .child(Loader::new().size(14.0).build(k))
                        .child(text(t!("common.loading")).font(BODY).color(p.muted)),
                );
            let cancel = button(t!("common.cancel"), ButtonVariant::Ghost)
                .on_press(dismiss)
                .build(k)
                .key(keys.cancel)
                .focus_default(p)
                .autofocus();
            let footer = row()
                .key(keys.footer)
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .child(spacer())
                .child(cancel);
            (body, footer)
        }
    };
    let card = dialog_card(p, DialogKind::Form)
        .key(keys.card)
        .role("dialog")
        .label(title)
        .modal_tx(true, dismiss)
        .child(body)
        .child(footer);
    sized_modal(keys.root, p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.zoom()), card)
}

pub(super) fn find_bar<H: TerminalSurfaceHost + 'static>(
    p: &Pal,
    wk: &str,
    tid: &str,
    state: LoadState,
) -> El {
    let k = &kit(p);
    let (wk_close, tid_close) = (wk.to_owned(), tid.to_owned());
    let close_label = if matches!(state, LoadState::Failed { .. }) {
        t!("common.close")
    } else {
        t!("common.cancel")
    };
    let close_btn = button(close_label, ButtonVariant::Ghost)
        .on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            if let Some(tab) = ops::terminal_tab_mut(s, &wk_close, &tid_close)
                && tab.find.is_some()
            {
                tab.find = None;
                tab.session.find(None);
            }
            cancel_find_for(&wk_close, &tid_close);
            invoke_cancel(s, tx);
        })
        .build(k)
        .key("terminal-find-close");
    let mut bar = row()
        .key("terminal-find")
        .pin(None, Some(8.0), Some(8.0), None)
        .min_h(28.0)
        .px(8.0)
        .py(2.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(p.bg_base)
        .elevate(p.floating);
    match state {
        LoadState::Failed { stale } => {
            bar = bar
                .child(text(t!("common.requestFailed")).role("alert").font(BODY).color(p.muted))
                .child(recovery_button::<H>(
                    k,
                    stale,
                    ButtonVariant::Neutral,
                    "terminal-find-reload",
                    "terminal-find-retry",
                ));
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => {
            bar = bar.child(
                row()
                    .role("status")
                    .gap(6.0)
                    .center_y()
                    .child(Loader::new().size(14.0).build(k))
                    .child(text(t!("rune.terminal.find")).font(BODY).color(p.muted)),
            );
        }
    }
    bar.child(close_btn)
}

pub(super) fn narrow<H: TerminalSurfaceHost + 'static>(p: &Pal, state: LoadState) -> El {
    let k = &kit(p);
    let base = col()
        .key("narrow-terminal")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(p.bg_base)
        .center()
        .gap(8.0)
        .px(16.0);
    match state {
        LoadState::Failed { stale } => base
            .child(text(t!("common.requestFailed")).role("alert").font(BODY).color(p.muted).wrap())
            .child(recovery_button::<H>(
                k,
                stale,
                ButtonVariant::Neutral,
                "narrow-terminal-reload",
                "narrow-terminal-retry",
            )),
        LoadState::Idle | LoadState::Loading | LoadState::Ready => base
            .child(Loader::new().size(14.0).build(k))
            .child(text(t!("plugin.terminal.loading")).font(UI).color(p.muted)),
    }
}

pub(super) fn touch_keys(p: &Pal) -> El {
    el().key("narrow-terminal-touch-keys")
        .w_full()
        .h(TOUCH_STRIP_H)
        .min_h(TOUCH_STRIP_H)
        .fill(p.bg_base)
}
