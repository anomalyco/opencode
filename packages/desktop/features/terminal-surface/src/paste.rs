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

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::style::{UI, UI_SMALL};
use opencode_ui::widgets::{DialogSize, Fit, button, dialog_window, sized};
use rune::{Cx, El, Spring, SpringPair, TextStyle, Transition, Tx, col, el, row, spacer, text};
use rune_kit::ButtonVariant;

use crate::{FocusClaimEvent, TerminalSurfaceHost, ops};

pub const PASTE_OVERLAY_ID: &str = "dialog.terminal.paste";

/// `dialog-title`: 15 on 20 at 530, matching confirmation dialog titles.
const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
const BODY: TextStyle = UI.lh(18.0);
/// The pasted lines, in the code font.
const CODE: TextStyle = UI_SMALL.mono().lh(18.0);
/// Lines of a paste the question shows.
const SHOWN_LINES: usize = 8;
/// Characters of each shown line.
const SHOWN_CHARS: usize = 120;

fn modal_springs() -> SpringPair {
    SpringPair::new(Spring::new(0.15, 0.0), Spring::new(0.12, 0.0))
}

fn modal_transition(reduced: bool) -> Transition {
    let springs = modal_springs();
    if reduced {
        Transition::opacity().springs(springs)
    } else {
        Transition::scale(0.96).combined(Transition::opacity()).springs(springs)
    }
}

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
    let lines: Vec<&str> = without_last_break(text).split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let picture = |c: char| match c {
        '\t' => ' ',
        c if (c as u32) < 0x20 => char::from_u32(0x2400 + c as u32).unwrap_or('?'),
        '\u{7f}' => '\u{2421}',
        c => c,
    };
    let shown = lines.iter().take(SHOWN_LINES).map(|l| {
        let mut s: String = l.chars().map(picture).take(SHOWN_CHARS).collect();
        if l.chars().count() > SHOWN_CHARS {
            s.push('…');
        }
        s
    });
    (shown.collect(), lines.len())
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
        }
    }
}

/// The answer to the paste question: send it (without its last line break) or drop it.
pub fn answer_paste(host: &mut dyn TerminalSurfaceHost, send: bool, tx: &mut Tx) {
    let Some(p) = host.terminal_mut().pending_paste.take() else { return };
    tx.animated();
    host.on_overlay_closed(PASTE_OVERLAY_ID);
    if send && let Some(t) = ops::terminal_tab_mut(host, &p.ws, &p.tab) {
        t.session.paste(without_last_break(&p.text).to_owned());
    }
    drop(host.terminal_mut().focus_claim.step(FocusClaimEvent::Request));
}

/// The question a paste that would run commands asks, over the window (`DialogSize::Normal`,
/// `Fit::Content`, `12 pt` confirmation surface with smooth scrim/scale transition).
pub fn dialog<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some(pending) = &s.terminal().pending_paste else { return Vec::new() };
    let win = dialog_window(cx, s.zoom());
    let reduced = s.reduced_motion() || cx.system_reduced_motion();
    dialog_for::<H>(pending, p, win, reduced)
}

fn dialog_for<H: TerminalSurfaceHost + 'static>(pending: &Pending, p: &Pal, win: [f32; 2], reduced: bool) -> Vec<El> {
    let k = kit(p);
    let cancel = button(t!("common.cancel"), ButtonVariant::Ghost)
        .on_press_tx(|s: &mut H, tx: &mut Tx| answer_paste(s, false, tx))
        .build(k)
        .key("terminal-paste-cancel")
        .focus_default(p)
        .autofocus();
    let paste = button(t!("rune.terminal.paste.confirm"), ButtonVariant::Contrast)
        .on_press_tx(|s: &mut H, tx: &mut Tx| answer_paste(s, true, tx))
        .build(k)
        .key("terminal-paste-confirm")
        .focus_default(p);
    let card = build_card_shell(pending, p, cancel, paste)
        .transition(Transition::none())
        .modal_tx(true, |s: &mut H, tx: &mut Tx| answer_paste(s, false, tx));
    let card = sized(card, DialogSize::Normal, Fit::Content, win);
    vec![
        el().key("terminal-paste-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(p.scrim)
            .transition(Transition::opacity().springs(modal_springs())),
        el().key("terminal-paste-modal")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .transition(modal_transition(reduced))
            .child(card)
            .raise(),
    ]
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
        preview = preview.child(text(line.clone()).key(format!("terminal-paste-line-{i}")).font(CODE).color(p.text).truncate());
    }
    if count > SHOWN_LINES {
        preview = preview.child(
            text(t!("rune.terminal.paste.more", count = (count - SHOWN_LINES).to_string()))
                .font(BODY)
                .color(p.muted),
        );
    }
    col()
        .key("terminal-paste-card")
        .role("alertdialog")
        .label(title.clone())
        .w_full()
        .padding(20.0)
        .gap(12.0)
        .radius(12.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .clip_soft(0.0)
        .child(text(title).font(TITLE).color(p.text))
        .child(text(t!("rune.terminal.paste.description")).font(BODY).color(p.muted).wrap().w_full())
        .child(preview)
        .child(row().key("terminal-paste-footer").w_full().gap(8.0).pt(4.0).child(spacer()).child(cancel).child(paste))
}
