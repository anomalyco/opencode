//! A paste into a terminal, and when it asks first.
//!
//! | The paste | The program asked for bracketed paste | It didn't |
//! | --- | --- | --- |
//! | one line | sent | sent |
//! | one line and a line break | sent (the program sees a paste, runs nothing) | sent without the break, so it waits for Enter |
//! | several lines, or control characters | sent | asks first, showing what runs; then sent without the last break |
//! | the paste-end sequence (`ESC [201~`) | asks first: it would end the paste early | asks first |
//!
//! Without bracketed paste a shell reads each line break as Enter, so a pasted script runs line
//! by line as it arrives; Ghostty's own `clipboard-paste-protection` asks in the same cases.

#[cfg(target_arch = "wasm32")]
use std::any::Any;

use opencode_i18n::t;
use opencode_ui::dialog::TITLE;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{UI, UI_SMALL};
use opencode_ui::virtual_key::with_u64_key;
use opencode_ui::widgets::{DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, TextStyle, Tx, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant};

use crate::{FocusClaimEvent, TerminalSurfaceHost, ops};

pub const PASTE_OVERLAY_ID: &str = "dialog.terminal.paste";

const BODY: TextStyle = UI.lh(18.0);
/// The pasted lines, in the code font.
const CODE: TextStyle = UI_SMALL.mono().lh(18.0);
/// Lines of a paste the question shows.
const SHOWN_LINES: usize = 8;
/// Characters of each shown line.
const SHOWN_CHARS: usize = 120;

/// What a paste does: goes to the program as this text, or waits for the user.
#[derive(Debug, PartialEq, Eq)]
pub enum Paste {
    Send(String),
    Ask,
}

/// A paste waiting for the user's answer: into which terminal, and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub ws: String,
    pub tab: String,
    pub text: String,
}

/// What pasting `text` does in a program that has (`bracketed`) or hasn't asked for bracketed paste.
pub fn judge(text: &str, bracketed: bool) -> Paste {
    if text.contains("\x1b[201~") {
        return Paste::Ask;
    }
    if bracketed {
        return Paste::Send(text.to_owned());
    }
    let body = without_last_break(text);
    let runs = body.contains(['\n', '\r']) || body.chars().any(|c| c.is_control() && c != '\t');
    if runs { Paste::Ask } else { Paste::Send(body.to_owned()) }
}

/// `text` without one line break at its end.
pub fn without_last_break(text: &str) -> &str {
    text.strip_suffix("\r\n").or_else(|| text.strip_suffix(['\n', '\r'])).unwrap_or(text)
}

/// The paste's lines as the question shows them: control characters as their pictures (`␛`, `␃`).
fn shown(text: &str) -> (Vec<String>, usize) {
    let picture = |c: char| match c {
        '\t' => ' ',
        c if (c as u32) < 0x20 => char::from_u32(0x2400 + c as u32).unwrap_or('?'),
        '\u{7f}' => '\u{2421}',
        c => c,
    };
    let mut shown = Vec::with_capacity(SHOWN_LINES);
    let mut count = 0usize;
    for line in without_last_break(text).split('\n') {
        count += 1;
        if shown.len() < SHOWN_LINES {
            let l = line.strip_suffix('\r').unwrap_or(line);
            let mut chars = l.chars();
            let mut s = String::with_capacity(l.len().min(SHOWN_CHARS));
            for c in chars.by_ref().take(SHOWN_CHARS) {
                s.push(picture(c));
            }
            if chars.next().is_some() {
                s.push('…');
            }
            shown.push(s);
        }
    }
    (shown, count)
}

/// Pastes `text` into terminal `tab`, or asks first ([`judge`]).
pub fn paste_into_terminal(host: &mut dyn TerminalSurfaceHost, ws: &str, tab: &str, text: String, _tx: &mut Tx) {
    let now = host.clock();
    let Some(bracketed) = ops::terminal_tab_mut(host, ws, tab).map(|t| t.session.snapshot().bracketed_paste) else {
        return;
    };
    match judge(&text, bracketed) {
        Paste::Send(text) => {
            if let Some(t) = ops::terminal_tab_mut(host, ws, tab) {
                t.session.paste(text.clone());
                if let Some(st) = t.backend.fixture_stream() {
                    st.feed(text.as_bytes());
                }
            }
            host.terminal_mut().reset_blink(now);
        }
        Paste::Ask => {
            host.terminal_mut().pending_paste = Some(Pending { ws: ws.to_owned(), tab: tab.to_owned(), text });
            host.on_overlay_opened(PASTE_OVERLAY_ID, None);
            #[cfg(target_arch = "wasm32")]
            crate::split_bridge::request_overlay();
        }
    }
}

pub(crate) fn matches_routed_server(host: &dyn TerminalSurfaceHost, ws: &str) -> bool {
    host.is_story_stage()
        || (host.is_checked_out_server_routed()
            && ws.split_once('\0').is_some_and(|(srv, _)| srv == ops::server_id_str(host)))
}

/// Cancels a pending paste confirmation modal whose server is no longer routed, removing its
/// kernel overlay blocker without reclaiming focus or bumping state when absent.
pub(crate) fn dismiss_stale(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    let h: &dyn TerminalSurfaceHost = &*host;
    let stale = h
        .terminal_untracked()
        .pending_paste
        .as_ref()
        .is_some_and(|p| !matches_routed_server(h, &p.ws));
    if stale {
        answer_paste(host, false, tx);
    }
    stale
}

/// Dismisses a pending paste modal while the `terminal_overlays` chunk is still unloaded.
#[cfg(target_arch = "wasm32")]
pub(crate) fn dismiss_unloaded(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) {
    let Some(p) = host.terminal_mut().pending_paste.take() else { return };
    tx.animated();
    host.on_overlay_closed(PASTE_OVERLAY_ID);
    if matches_routed_server(host, &p.ws) {
        drop(host.terminal_mut().focus_claim.step(FocusClaimEvent::Request));
    }
}

/// The answer to the paste question: send it (without its last line break) or drop it.
pub fn answer_paste(host: &mut dyn TerminalSurfaceHost, send: bool, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::paste_answer(host, send, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        answer_paste_impl(host, send, tx);
    }
}

pub(crate) fn send_paste_core(host: &mut dyn TerminalSurfaceHost, ws: &str, tab: &str, text: &str) {
    if let Some(t) = ops::terminal_tab_mut(host, ws, tab) {
        let body = without_last_break(text);
        t.session.paste(body.to_owned());
        if let Some(st) = t.backend.fixture_stream() {
            st.feed(body.as_bytes());
        }
        let now = host.clock();
        host.terminal_mut().reset_blink(now);
    }
}

pub(crate) fn answer_paste_impl(host: &mut dyn TerminalSurfaceHost, send: bool, tx: &mut Tx) {
    let Some(p) = host.terminal_mut().pending_paste.take() else { return };
    tx.animated();
    host.on_overlay_closed(PASTE_OVERLAY_ID);
    #[cfg(target_arch = "wasm32")]
    let routed = crate::split_bridge::core_ops::is_routed_server(host, &p.ws);
    #[cfg(not(target_arch = "wasm32"))]
    let routed = matches_routed_server(host, &p.ws);
    if !routed {
        return;
    }
    if send {
        #[cfg(target_arch = "wasm32")]
        crate::split_bridge::core_ops::send_paste(host, &p.ws, &p.tab, &p.text);
        #[cfg(not(target_arch = "wasm32"))]
        send_paste_core(host, &p.ws, &p.tab, &p.text);
    }
    drop(host.terminal_mut().focus_claim.step(FocusClaimEvent::Request));
}

/// The question a paste that would run commands asks, over the window (`DialogSize::Normal`,
/// `Fit::Content`, `12 pt` confirmation surface with smooth scrim/scale transition).
pub fn dialog<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    #[cfg(target_arch = "wasm32")]
    {
        let Some(pending) = &s.terminal().pending_paste else { return Vec::new() };
        if !matches_routed_server(s, &pending.ws) {
            return Vec::new();
        }
        crate::split_bridge::paste_dialog(s, p, cx, &pending.text)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        dialog_impl(s, p, cx)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn dialog_any<H: 'static>(host: &dyn Any, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some(s) = crate::split_bridge::core_ops::as_host(host) else {
        return Vec::new();
    };
    let Some(pending) = &s.terminal().pending_paste else { return Vec::new() };
    if !crate::split_bridge::core_ops::is_routed_server(s, &pending.ws) {
        return Vec::new();
    }
    let win = dialog_window(cx, s.zoom());
    dialog_for(
        pending,
        p,
        win,
        |btn, send| {
            btn.on_press(move |s: &mut H, tx: &mut Tx| {
                crate::split_bridge::core_ops::with_host_mut(s, |h| answer_paste_impl(h, send, tx));
            })
        },
        |card| {
            card.modal_tx(true, |s: &mut H, tx: &mut Tx| {
                crate::split_bridge::core_ops::with_host_mut(s, |h| answer_paste_impl(h, false, tx));
            })
        },
    )
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn dialog_impl<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some(pending) = &s.terminal().pending_paste else { return Vec::new() };
    if !matches_routed_server(s, &pending.ws) {
        return Vec::new();
    }
    let win = dialog_window(cx, s.zoom());
    dialog_for(
        pending,
        p,
        win,
        |btn, send| btn.on_press(move |s: &mut H, tx: &mut Tx| answer_paste(s, send, tx)),
        |card| card.modal_tx(true, |s: &mut H, tx: &mut Tx| answer_paste(s, false, tx)),
    )
}

fn dialog_for(
    pending: &Pending,
    p: &Pal,
    win: [f32; 2],
    wire_btn: fn(Button, bool) -> Button,
    wire_modal: fn(El) -> El,
) -> Vec<El> {
    let k = &kit(p);
    let cancel = wire_btn(button(t!("common.cancel"), ButtonVariant::Ghost), false)
        .build(k)
        .key("terminal-paste-cancel")
        .focus_default(p)
        .autofocus();
    let paste = wire_btn(button(t!("rune.terminal.paste.confirm"), ButtonVariant::Contrast), true)
        .build(k)
        .key("terminal-paste-confirm")
        .focus_default(p);
    let card = wire_modal(build_card_shell(pending, p, cancel, paste));
    sized_modal("terminal-paste", p, DialogSize::Normal, Fit::Content, win, card)
}

fn build_card_shell(pending: &Pending, p: &Pal, cancel: El, paste: El) -> El {
    let (lines, count) = shown(&pending.text);
    let title = if count == 1 {
        t!("rune.terminal.paste.titleOne").to_owned()
    } else {
        t!("rune.terminal.paste.title", count = count.to_string())
    };
    let mut preview = col()
        .key("terminal-paste-preview")
        .w_full()
        .padding(10.0)
        .radius(6.0)
        .fill(p.layer2)
        .box_shadow(Pal::ring_in(p.border_muted))
        .clip_soft(0.0);
    for (i, line) in lines.iter().enumerate() {
        preview = preview.child(with_u64_key("terminal-paste-line-", i as u64, |k| text(line.clone()).key(k)).font(CODE).color(p.text).truncate());
    }
    if count > SHOWN_LINES {
        preview = preview.child(
            text(t!("rune.terminal.paste.more", count = (count - SHOWN_LINES).to_string()))
                .font(BODY)
                .color(p.muted),
        );
    }
    dialog_card(p, DialogKind::Form)
        .key("terminal-paste-card")
        .role("alertdialog")
        .label(title.clone())
        .described_by("terminal-paste-desc")
        .w_full()
        .padding(20.0)
        .gap(12.0)
        .clip_soft(0.0)
        .child(text(title).font(TITLE).color(p.text))
        .child(text(t!("rune.terminal.paste.description")).key("terminal-paste-desc").font(BODY).color(p.muted).wrap().w_full())
        .child(preview)
        .child(row().key("terminal-paste-footer").w_full().gap(8.0).pt(4.0).child(spacer()).child(cancel).child(paste))
}
