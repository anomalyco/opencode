//! Link a device from Settings, with all three pairing methods visible.

use opencode_i18n::t;
use opencode_ui::dialog::TITLE;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::scroller::scroller;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, BODY, BODY_MED, dialog_window};
use rune::{Align, Color, Cx, El, Icon, OwnedIcon, Span, TextStyle, Tx, TxHandler, col, el, icon, rich, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use super::machine::{CopiedField, Event, JoinTarget, PairCodeData, PairPhase};
use crate::host::SettingsHost;

const MONO_FIELD: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).mono();
const MONO_CMD: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0).mono();

const INSTALL: &str = "curl -fsSL https://opencode.ai/link/install |";

#[derive(Clone)]
enum Act {
    Close,
    Dismiss,
    Again,
    Copy(CopiedField, String),
}

type Wire<'a> = &'a dyn Fn(Act) -> TxHandler;

fn run(s: &mut dyn SettingsHost, act: &Act, tx: &mut Tx) {
    let Some(server) = s.settings_pages().devices.pair_server.clone() else { return };
    let event = match act.clone() {
        Act::Close => Event::CancelPair,
        Act::Dismiss => Event::DismissPair,
        Act::Again => Event::RequestPair { server },
        Act::Copy(field, text) => Event::CopyPairField { field, text },
    };
    super::dispatch(s, event, tx);
}

fn is_published_version(v: &str) -> bool {
    if !v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')) {
        return false;
    }
    let mut parts = v.split('.');
    let Some(major) = parts.next() else { return false };
    let Some(minor) = parts.next() else { return false };
    let Some(rest) = parts.next() else { return false };
    !major.is_empty()
        && major.bytes().all(|b| b.is_ascii_digit())
        && !minor.is_empty()
        && minor.bytes().all(|b| b.is_ascii_digit())
        && !rest.is_empty()
        && rest.bytes().next().is_some_and(|b| b.is_ascii_digit())
}

/// Keeps strict `[A-Za-z0-9_-]+` tokens readable and POSIX single-quotes anything else.
fn shell_quote_token(value: &str) -> std::borrow::Cow<'_, str> {
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return std::borrow::Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    std::borrow::Cow::Owned(out)
}

/// The display can break at the pipe. Copy always uses a single shell command.
fn headless_join_command(
    version: Option<&str>,
    code: &str,
    target: Option<&JoinTarget>,
) -> (String, String, &'static str) {
    let arg = shell_quote_token(code);
    let flag = target.map(|t| match t {
        JoinTarget::Relay(url) => format!("--relay {}", shell_quote_token(url)),
        JoinTarget::Server(url) => format!("--server {}", shell_quote_token(url)),
    });
    let Some(ver) = version.map(|v| v.trim_start_matches('v')).filter(|v| is_published_version(v)) else {
        let cmd = match &flag {
            Some(f) => format!("opencode-link join --install {f} -- {arg}"),
            None => format!("opencode-link join --install -- {arg}"),
        };
        return (cmd.clone(), cmd, t!("rune.settings.devices.pair.headlessLocalDesc"));
    };
    let sh = match &flag {
        Some(f) => format!("sh -s -- join {f} -- {arg}"),
        None => format!("sh -s -- {arg}"),
    };
    let desc = t!("rune.settings.devices.pair.headlessDesc");
    if ver.contains("-dev-") {
        return (format!("{INSTALL} CHANNEL=dev {sh}"), format!("{INSTALL}\nCHANNEL=dev {sh}"), desc);
    }
    (format!("{INSTALL} VERSION={ver} {sh}"), format!("{INSTALL}\nVERSION={ver} {sh}"), desc)
}

fn copy_icon(p: &Pal, wire: Wire, data: &PairCodeData, field: CopiedField, value: String) -> El {
    let (id, name) = match field {
        CopiedField::MobileCode => ("mobile-code", t!("rune.settings.devices.copyCode")),
        CopiedField::Code => ("code", t!("rune.settings.devices.copyCode")),
        CopiedField::Command => ("command", t!("rune.settings.devices.copyCommand")),
    };
    let copied = data.copied == Some(field);
    let (glyph, ink, label) = if copied {
        (&ic::CHECK, p.success, t!("common.copied"))
    } else {
        (&ic::COPY, p.icon_muted, name)
    };
    with_prefixed_key("device-pair-copy-", id, |k| el().key(k))
        .role("button")
        .label_static(label)
        .size(24.0, 24.0)
        .radius(5.0)
        .shrink_by(0.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .focus_default(p)
        .hover_group_focus()
        .child(icon(glyph, 16.0).color(ink).group_color(if copied { p.success } else { p.icon }))
        .on_press(wire(Act::Copy(field, value)))
}

fn qr_side(qr: &OwnedIcon) -> f32 {
    // The icon view includes the four-module quiet zone.
    let scale = opencode_ui::scroller::device_scale();
    let modules = qr.view();
    let pixels = (100.0 * scale / modules).floor().max(2.0);
    pixels * modules / scale
}

fn qr_tile(qr: &OwnedIcon, side: f32) -> El {
    let tile = side.max(100.0);
    el().key("device-pair-qr")
        .role("img")
        .label_static(t!("rune.settings.devices.pair.qr"))
        .size(tile, tile)
        .shrink_by(0.0)
        .radius(5.0)
        .center()
        .fill(Color::WHITE)
        .child(icon(qr, side).color(Color::BLACK))
}

fn code_field(p: &Pal, wire: Wire, data: &PairCodeData, field: CopiedField) -> El {
    let key = if field == CopiedField::MobileCode { "device-pair-mobile-code" } else { "device-pair-code" };
    row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text(data.code.clone()).key(key).font(MONO_FIELD).color(p.text).wrap_anywhere().shrink().min_w(0.0).dir(rune::Direction::Ltr))
        .child(copy_icon(p, wire, data, field, data.code.clone()))
}

fn description(p: &Pal, title: &'static str, words: &'static str) -> El {
    const PATH: &str = "Settings › Link → Add server";
    let words = words.to_owned();
    let detail = match words.find(PATH) {
        Some(at) => rich(words, vec![Span::new(at, at + PATH.len()).color(p.text).weight(530.0)]).wrap(),
        None => text(words).wrap(),
    };
    col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(text(title).role("heading").level(3).font(BODY_MED).color(p.text))
        .child(detail.font(BODY).color(p.muted))
}

fn close_button(p: &Pal, wire: Wire) -> El {
    opencode_ui::dialog::dialog_close_button(p, "device-pair-close")
        .focus_default(p)
        .on_press(wire(Act::Close))
}

fn divider(p: &Pal) -> El {
    el().w_full().h(1.0).shrink_by(0.0).fill(p.border_muted)
}

fn section(key: &'static str, summary: El, value: El) -> El {
    col().key(key).w_full().px(16.0).py(15.0).gap(6.0).child(summary).child(value)
}

fn code_body(p: &Pal, wire: Wire, data: &PairCodeData, width: f32) -> El {
    let summary = description(p, t!("rune.settings.devices.pair.tabMobile"), t!("rune.settings.devices.pair.mobileDesc"));
    let code = code_field(p, wire, data, CopiedField::MobileCode);
    let side = data.qr.as_ref().map_or(0.0, qr_side).min(160.0).min((width - 156.0).max(0.0));
    let qr = data.qr.as_ref().map(|qr| qr_tile(qr, side));
    // Keep the 22 characters together when the QR and copy control no longer fit beside them.
    let mobile = if width < 252.0 + side.max(100.0) {
        let top = row().w_full().gap(12.0).center_y().child(summary).children(qr);
        section("device-pair-mobile", top, code)
    } else {
        row()
            .key("device-pair-mobile")
            .w_full()
            .px(16.0)
            .py(15.0)
            .gap(16.0)
            .center_y()
            .child(summary.child(code.mt(4.0)))
            .children(qr)
    };
    let desktop = section(
        "device-pair-desktop",
        description(p, t!("rune.settings.devices.pair.tabDesktop"), t!("rune.settings.devices.pair.desktopDesc")),
        code_field(p, wire, data, CopiedField::Code),
    );
    let (command, display, desc) = headless_join_command(data.version.as_deref(), &data.code, data.join_target.as_ref());
    let line = |words: String| text(words)
        .font(MONO_CMD)
        .color(p.text)
        .wrap_anywhere()
        .min_w(0.0)
        .dir(rune::Direction::Ltr);
    // Only the first line shares space with the copy button.
    let (first, rest) = display.split_once('\n').map_or((display.as_str(), None), |(a, b)| (a, Some(b)));
    let cmd = col()
        .w_full()
        .pl(11.0)
        .pr(7.0)
        .py(10.0)
        .radius(6.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_in(p.border_muted))
        .child(row().w_full().gap(8.0).items_start()
            .child(line(first.to_owned()).key("device-pair-command").grow(1.0).shrink())
            .child(copy_icon(p, wire, data, CopiedField::Command, command).mt(-3.0).mb(-3.0)))
        .children(rest.map(|words| line(words.to_owned()).w_full()));
    let headless = section("device-pair-headless", description(p, t!("rune.settings.devices.pair.tabHeadless"), desc), cmd);

    let header = row()
        .key("device-pair-header")
        .w_full()
        .center_y()
        .px(16.0)
        .py(14.0)
        .child(text(t!("rune.settings.devices.pair.modalTitle")).role("heading").level(2).font(BODY_MED).color(p.text))
        .child(spacer())
        .child(close_button(p, wire));
    col()
        .w_full()
        .child(header)
        .child(divider(p).fill(p.border))
        .child(mobile)
        .child(divider(p))
        .child(desktop)
        .child(divider(p))
        .child(headless)
}

fn action(p: &Pal, wire: Wire, key: &'static str, label: &'static str, variant: ButtonVariant, act: Act) -> El {
    widgets::button(label, variant).build(&kit(p)).key(key).on_press(wire(act))
}

fn emblem(glyph: &'static Icon, ink: Color, fill: Color, edge: Color) -> El {
    el().size(44.0, 44.0).radius(22.0).center().fill(fill).box_shadow(Pal::ring_in(edge)).child(icon(glyph, 20.0).color(ink))
}

fn outcome(p: &Pal, wire: Wire, mark: El, title: String, detail: Option<(String, Color)>, actions: Vec<El>) -> El {
    let header = row()
        .key("device-pair-header")
        .w_full()
        .pt(12.0)
        .px(12.0)
        .child(spacer())
        .child(close_button(p, wire));
    let body = col()
        .key("device-pair-outcome")
        .role("status")
        .w_full()
        .grow(1.0)
        .center()
        .px(24.0)
        .pb(32.0)
        .child(mark.mb(14.0))
        .child(text(title).font(TITLE).color(p.text).align(Align::Center).wrap())
        .children(detail.map(|(d, ink)| text(d).font(BODY).color(ink).align(Align::Center).wrap().max_lines(4).max_w(360.0).mt(4.0)))
        .children((!actions.is_empty()).then(|| row().gap(8.0).mt(18.0).children(actions)));
    col().w_full().min_h(220.0).child(header).child(body)
}

pub fn dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if !s.settings_open() || matches!(s.settings_pages().devices.pair, PairPhase::Idle) {
        return Vec::new();
    }
    let wire = |act: Act| TxHandler::new(move |s: &mut H, tx: &mut Tx| run(s, &act, tx));
    let card = dialog_inner(s, p, &wire, dialog_window(cx, s.zoom()));
    widgets::modal("device-pair", p, card.modal_tx(true, |s: &mut H, tx: &mut Tx| run(s, &Act::Close, tx)), None)
}

#[inline(never)]
fn dialog_inner(s: &dyn SettingsHost, p: &Pal, wire: Wire, win: [f32; 2]) -> El {
    let width = 408.0_f32.min((win[0] - 32.0).max(0.0)); // dialog-size: ok
    let pair = &s.settings_pages().devices.pair;
    let title = t!("rune.settings.devices.pair.modalTitle");

    let again = |label, variant| action(p, wire, "device-pair-again", label, variant, Act::Again);
    let neutral = |glyph| emblem(glyph, p.icon_muted, p.layer2, p.border);
    let body = match pair {
        PairPhase::Idle => el(),
        PairPhase::PairCode(data) => code_body(p, wire, data, width),
        PairPhase::RequestingPair { .. } => {
            outcome(p, wire, widgets::loader().size(20.0).build(&kit(p)), t!("rune.settings.devices.creatingCode").to_owned(), None, Vec::new())
        }
        PairPhase::Ended { reason } => {
            let actions = vec![
                action(p, wire, "device-pair-dismiss", t!("common.close"), ButtonVariant::Neutral, Act::Dismiss),
                again(t!("rune.settings.devices.pair.newCode"), ButtonVariant::Contrast),
            ];
            outcome(p, wire, neutral(&ic::REFRESH), t!("rune.settings.devices.pair.endedTitle").to_owned(), Some((reason.clone(), p.muted)), actions)
        }
        PairPhase::Error { message } => {
            let bad = p.v2.danger;
            let actions = vec![
                action(p, wire, "device-pair-dismiss", t!("common.close"), ButtonVariant::Neutral, Act::Dismiss),
                again(t!("common.retry"), ButtonVariant::Contrast),
            ];
            let mark = emblem(&ic::CIRCLE_EXCLAMATION, bad.fg, bad.bg, bad.border);
            outcome(p, wire, mark, t!("rune.settings.devices.pair.errorTitle").to_owned(), Some((message.clone(), p.muted)), actions)
        }
    };
    let inner = col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .clip_rounded(12.0)
        .child(scroller("device-pair-scroll").hidden(col().w_full().shrink().min_h(0.0), body));
    let card = col()
        .key("device-pair-card")
        .role("dialog")
        .label_static(title)
        .radius(12.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .child(inner);
    card.w(width).max_h((win[1] - 32.0).max(0.0))
}
