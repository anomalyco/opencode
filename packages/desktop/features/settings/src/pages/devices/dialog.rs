//! Modal dialog for Settings › Link: the QR code beside `Mobile`, `Desktop` and `Headless`
//! tabs, over the 22-character code. Every phase and tab keeps the same frame, so nothing
//! moves under the pointer.

use opencode_i18n::t;
use opencode_ui::dialog::TITLE;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit, over};
use opencode_ui::scroller::scroller;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, BODY, DialogSize, Fit, dialog_window, sized};
use rune::{Align, Color, Cx, El, Icon, OwnedIcon, Span, TextStyle, Tx, TxHandler, col, el, icon, rich, row, rule, spacer, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use super::machine::{CopiedField, Event, PairCodeData, PairPhase, PairTab};
use super::view::{PHONE, roles_label};
use super::wire::{DeviceKind, capability_badges};
use crate::host::SettingsHost;

const META: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0);
const CAPTION: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const TAB_TXT: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const MONO_CODE: TextStyle = TextStyle::new(14.0, 500.0).lh(20.0).mono().tracking(0.3);
const MONO: TextStyle = TextStyle::new(12.0, 440.0).lh(19.0).mono();

const PAD: f32 = 20.0;
const QR_BOX: f32 = 184.0;
/// A copy box: its 36 pt head, a rule and three padded lines.
const BOX_H: f32 = 36.0 + 1.0 + 20.0 + 57.0;
/// The height both columns share in the wide layout: tabs, two lines of help and the box.
const BODY_H: f32 = 32.0 + 12.0 + 40.0 + 12.0 + BOX_H;
const FULL_H: f32 = BODY_H + 16.0 + 40.0;
const STACK_BELOW: f32 = 660.0;

const INSTALL: &str = "curl -fsSL https://opencode.ai/link/install |";

#[derive(Clone)]
enum Act {
    Close,
    Dismiss,
    Again,
    Tab(PairTab),
    Copy(CopiedField, String),
}

type Wire<'a> = &'a dyn Fn(Act) -> TxHandler;

fn run(s: &mut dyn SettingsHost, act: &Act, tx: &mut Tx) {
    let server = s.settings_pages().server.key.clone();
    let event = match act.clone() {
        Act::Close => Event::CancelPair { server },
        Act::Dismiss => Event::DismissPair,
        Act::Again => Event::RequestPair { server },
        Act::Tab(tab) => Event::SelectPairTab(tab),
        Act::Copy(field, text) => Event::CopyPairField { field, text },
    };
    super::dispatch(s, event, tx);
}

fn is_loopback_url(url: &str) -> bool {
    url.contains("127.0.0.1") || url.contains("localhost") || url.contains("[::1]")
}

fn is_published_version(v: &str) -> bool {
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

/// The command's parts, joined by spaces when copied, and whether it installs a release.
fn headless_join_command(version: Option<&str>, code: &str) -> (Vec<String>, bool) {
    let Some(ver) = version.map(|v| v.trim_start_matches('v')).filter(|v| is_published_version(v)) else {
        let sep = if code.starts_with('-') { "-- " } else { "" };
        return (vec!["opencode-link join --install".to_owned(), format!("{sep}{code}")], false);
    };
    let channel = if ver.contains("-dev-") { "CHANNEL=dev " } else { "" };
    (vec![INSTALL.to_owned(), format!("{channel}VERSION={ver}"), format!("sh -s -- {code}")], true)
}

fn reachable_connect_link(data: &PairCodeData) -> Option<String> {
    data.urls
        .iter()
        .find(|u| !is_loopback_url(u))
        .map(|u| format!("{}/auth/connect/{}", u.trim_end_matches('/'), data.code))
}

/// Recessed fill shared by the tab track and every copy box.
fn well(p: &Pal) -> Color {
    if p.dark { p.bg_base } else { p.layer2 }
}

fn well_box(p: &Pal, e: El) -> El {
    e.radius(8.0).fill(well(p)).box_shadow(Pal::ring_in(p.border))
}

fn copy_button(p: &Pal, wire: Wire, data: &PairCodeData, field: CopiedField, value: String) -> El {
    let (id, name) = match field {
        CopiedField::Code => ("code", t!("rune.settings.devices.copyCode")),
        CopiedField::Link => ("url", t!("rune.settings.devices.copyLink")),
        CopiedField::Command => ("command", t!("rune.settings.devices.copyCommand")),
    };
    let copied = data.copied == Some(field);
    let (glyph, ink, label) = if copied {
        (&ic::CHECK, p.success, t!("common.copied"))
    } else {
        (&ic::COPY, p.icon_muted, t!("rune.settings.devices.copy"))
    };
    with_prefixed_key("device-pair-copy-", id, |k| row().key(k))
        .role("button")
        .label_static(if copied { label } else { name })
        .h(24.0).min_w(76.0).px(8.0).gap(6.0).center().radius(6.0).shrink_by(0.0)
        .fill(p.q.neutral).elevate(p.raised).hover(p.hover).press(p.pressed).focus_default(p)
        .child(icon(glyph, 12.0).color(ink))
        .child(text(label).font(CAPTION).color(p.text))
        .on_press(wire(Act::Copy(field, value)))
}

fn copy_head(p: &Pal, label: &'static str, button: El) -> El {
    row().w_full().h(36.0).shrink_by(0.0).pl(12.0).pr(6.0).gap(8.0).center_y()
        .child(text(label).font(CAPTION).color(p.muted).truncate().grow(1.0).shrink().min_w(0.0))
        .child(button)
}

/// Whole device pixels per module where that costs little size, so the modules stay crisp.
fn qr_side(qr: &OwnedIcon) -> f32 {
    let scale = opencode_ui::scroller::device_scale().max(1.0);
    let modules = qr.view().max(1.0);
    let snapped = (QR_BOX * scale / modules).floor() * modules / scale;
    if snapped >= QR_BOX * 0.85 { snapped } else { QR_BOX }
}

fn qr_frame(p: &Pal, qr: &OwnedIcon, wide: bool) -> El {
    // Scanners need dark modules on a light ground in every theme; the SVG carries the quiet zone.
    let ground = if p.dark { over(Color::WHITE, Color::BLACK, 0.04) } else { Color::WHITE };
    let tile = el().key("device-pair-qr").role("img").label_static(t!("rune.settings.devices.pair.qr"))
        .size(QR_BOX, QR_BOX).shrink_by(0.0).radius(6.0).center().fill(ground).box_shadow(Pal::ring_out(p.border))
        .child(icon(qr, qr_side(qr)).color(Color::BLACK));
    let frame = well_box(p, col().key("device-pair-qr-frame")).h(BODY_H).shrink_by(0.0).center().child(tile);
    if wide { frame.w(BODY_H) } else { frame.w_full() }
}

fn code_row(p: &Pal, wire: Wire, data: &PairCodeData, labelled: bool) -> El {
    well_box(p, row().key("device-pair-credentials")).h(40.0).shrink_by(0.0).pl(12.0).pr(8.0).gap(12.0).center_y()
        .children(labelled.then(|| text(t!("rune.settings.devices.pair.codeLabel")).font(CAPTION).color(p.muted)))
        .children(labelled.then(|| el().w(1.0).h(16.0).fill(p.border)))
        .child(text(data.code.clone()).key("device-pair-code").font(MONO_CODE).color(p.text).truncate().grow(1.0).shrink().min_w(0.0).dir(rune::Direction::Ltr))
        .child(copy_button(p, wire, data, CopiedField::Code, data.code.clone()))
}
fn tabs(p: &Pal, wire: Wire, active: PairTab) -> El {
    let items: [(&'static str, &'static str, &'static Icon, PairTab); 3] = [
        ("mobile", t!("rune.settings.devices.pair.tabMobile"), &PHONE, PairTab::Mobile),
        ("desktop", t!("rune.settings.devices.pair.tabDesktop"), &ic::MONITOR, PairTab::Desktop),
        ("headless", t!("rune.settings.devices.pair.tabHeadless"), &ic::TERMINAL, PairTab::Headless),
    ];
    let segments = items.into_iter().map(|(id, label, glyph, tab)| {
        let picked = tab == active;
        let seg = with_prefixed_key("device-pair-tab-", id, |k| row().key(k))
            .role("tab").label_static(label).focusable(true).focus_selected(picked).focus_inset(p)
            .grow(1.0).w(0.0).h_full().gap(6.0).center().radius(6.0);
        let seg = if picked {
            seg.fill(if p.dark { p.layer3 } else { p.bg_base }).elevate(p.raised)
                .child(icon(glyph, 14.0).color(p.icon))
                .child(text(label).font(TAB_TXT).color(p.text))
        } else {
            seg.hover_group_focus()
                .child(icon(glyph, 14.0).color(p.icon_muted).group_color(p.icon))
                .child(text(label).font(TAB_TXT).color(p.muted).group_color(p.text))
        };
        seg.on_press(wire(Act::Tab(tab)))
    });
    well_box(p, row().key("device-pair-tabs")).role("tablist").label_static(t!("rune.settings.devices.pair.tabs"))
        .focus_group().w_full().h(32.0).shrink_by(0.0).padding(2.0).gap(2.0).children(segments)
}

/// Lines of monospace with the code picked out wherever it appears.
fn mono_lines(p: &Pal, lines: &[String], code: &str) -> El {
    let joined = lines.join("\n");
    let spans = joined.match_indices(code).map(|(at, m)| Span::new(at, at + m.len()).color(p.text)).collect();
    rich(joined, spans).font(MONO).color(p.muted).wrap_anywhere().dir(rune::Direction::Ltr)
}

/// What a copy box copies and the lines it shows.
type Copyable = (CopiedField, String, Vec<String>);

/// The tab's copyable value. Every tab's box keeps the same frame in the wide layout, so its
/// copy button never moves.
fn copy_block(p: &Pal, wire: Wire, data: &PairCodeData, wide: bool, label: &'static str, value: Option<Copyable>) -> El {
    let frame = well_box(p, col().key("device-pair-copy-box")).w_full();
    let frame = if wide { frame.h(BOX_H).shrink_by(0.0) } else { frame.min_h(BOX_H) };
    let Some((field, value, lines)) = value else {
        return frame.center().px(24.0).gap(8.0)
            .child(icon(&ic::INFO, 16.0).color(p.icon_muted))
            .child(text(t!("rune.settings.devices.pair.loopbackNote")).font(META).color(p.muted).align(Align::Center).wrap());
    };
    let body = mono_lines(p, &lines, &data.code);
    frame.child(copy_head(p, label, copy_button(p, wire, data, field, value)))
        .child(rule(1.0, p.border_muted).w_full())
        .child(col().w_full().grow(1.0).px(12.0).py(10.0).justify_center().child(if wide { body.max_lines(3).elide_middle() } else { body }))
}

fn url_value(url: Option<String>) -> Option<Copyable> {
    url.map(|url| {
        // Break before the path so a long address keeps its code in view.
        let lines = match url.find("/auth/connect/") {
            Some(at) if url.len() > 48 => vec![url[..at].to_owned(), url[at..].to_owned()],
            _ => vec![url.clone()],
        };
        (CopiedField::Link, url, lines)
    })
}

fn command_value(data: &PairCodeData) -> (Copyable, bool) {
    let (parts, published) = headless_join_command(data.version.as_deref(), &data.code);
    // Display only: continue lines the way a shell would. The copy stays on one line.
    let last = parts.len() - 1;
    let lines = parts.iter().enumerate()
        .map(|(i, part)| if i == last || part.ends_with('|') { part.clone() } else { format!("{part} \\") })
        .collect();
    ((CopiedField::Command, parts.join(" "), lines), published)
}

fn described(p: &Pal, words: &'static str, wide: bool) -> El {
    const PATH: &str = "Settings › Link → Add server";
    let words = if wide { words.to_owned() } else { words.replace('\n', " ") };
    let t = match words.find(PATH) {
        Some(at) => rich(words, vec![Span::new(at, at + PATH.len()).color(p.text).weight(530.0)]).wrap().no_wrap_range(at..at + PATH.len()),
        None => text(words).wrap(),
    };
    t.font(BODY).color(p.muted)
}

fn panel(p: &Pal, wire: Wire, data: &PairCodeData, wide: bool) -> El {
    let url = t!("rune.settings.devices.pair.urlLabel");
    let (desc, label, value) = match data.tab {
        PairTab::Mobile => (t!("rune.settings.devices.pair.mobileDesc"), url, url_value(reachable_connect_link(data))),
        PairTab::Desktop => {
            let link = if data.id.is_some() { Some(format!("opencode://link#{}", data.code)) } else { reachable_connect_link(data) };
            (t!("rune.settings.devices.pair.desktopDesc"), url, url_value(link))
        }
        PairTab::Headless => {
            let (value, published) = command_value(data);
            let desc = if published { t!("rune.settings.devices.pair.headlessDesc") } else { t!("rune.settings.devices.pair.headlessLocalDesc") };
            (desc, t!("rune.settings.devices.pair.commandLabel"), Some(value))
        }
    };
    let intro = col().w_full().shrink_by(0.0).child(described(p, desc, wide));
    col().key("device-pair-tab-panel").role("tabpanel").w_full().gap(12.0)
        .child(if wide { intro.h(40.0) } else { intro })
        .child(copy_block(p, wire, data, wide, label, value))
}

fn code_body(p: &Pal, wire: Wire, data: &PairCodeData, width: f32) -> El {
    let wide = width >= STACK_BELOW;
    let side = col().gap(12.0).child(tabs(p, wire, data.tab)).child(panel(p, wire, data, wide));
    let code = code_row(p, wire, data, width >= 410.0);
    let qr = data.qr.as_ref().map(|qr| qr_frame(p, qr, wide));
    if wide {
        col().w_full().gap(16.0)
            .child(row().w_full().h(BODY_H).gap(16.0).children(qr).child(side.grow(1.0).shrink().min_w(0.0)))
            .child(row().w_full().h(40.0).gap(16.0).center_y().child(code.grow(1.0).min_w(0.0)).child(status(p, data)))
    } else {
        col().w_full().gap(12.0).children(qr).child(code.w_full()).child(side.w_full().mt(8.0)).child(status(p, data).mt(4.0))
    }
}

fn action(p: &Pal, wire: Wire, key: &'static str, label: &'static str, variant: ButtonVariant, act: Act) -> El {
    widgets::button(label, variant).build(&kit(p)).key(key).on_press(wire(act))
}

/// Loading, success and failure share one centred layout.
fn outcome(p: &Pal, mark: El, title: String, detail: Option<(String, Color)>, actions: Vec<El>, wide: bool) -> El {
    let body = col().key("device-pair-outcome").role("status").w_full().center().px(24.0)
        .child(mark.mb(16.0))
        .child(text(title).font(TITLE).color(p.text).align(Align::Center).wrap())
        .children(detail.map(|(d, ink)| text(d).font(BODY).color(ink).align(Align::Center).wrap().max_lines(4).max_w(360.0).mt(4.0)))
        .children((!actions.is_empty()).then(|| row().gap(8.0).mt(20.0).children(actions)));
    // Optical centre: the header above already takes 56 pt.
    if wide { body.h(FULL_H).pb(28.0) } else { body.pt(24.0).pb(40.0) }
}

fn emblem(glyph: &'static Icon, ink: Color, fill: Color, edge: Color) -> El {
    el().size(44.0, 44.0).radius(22.0).center().fill(fill).box_shadow(Pal::ring_in(edge)).child(icon(glyph, 20.0).color(ink))
}

fn status(p: &Pal, data: &PairCodeData) -> El {
    let status = if data.id.as_ref().is_some_and(|s| !s.is_empty()) {
        t!("rune.settings.devices.pair.waiting")
    } else {
        t!("rune.settings.devices.pair.keepOpen")
    };
    let words = format!("{status} · {}", t!("rune.settings.devices.pair.expires", count = data.expires_in.div_ceil(60).max(1)));
    row().key("device-pair-status").role("status").label(words.clone()).gap(8.0).center_y().shrink().min_w(0.0)
        .child(widgets::loader().size(14.0).build(&kit(p)))
        .child(rich(words, vec![Span::new(0, status.len()).color(p.muted)]).font(META).color(p.faint).truncate().shrink().min_w(0.0))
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
    let pair = &s.settings_pages().devices.pair;
    let width = DialogSize::Large.width(win[0]);
    let wide = width >= STACK_BELOW;
    let title = t!("rune.settings.devices.pair.modalTitle");
    let server = crate::pages::servers::inventory::selected(s);
    let local = matches!(server.kind, crate::host::ServerKind::Own { .. }) && server.connection.as_ref().is_none_or(|c| c.is_local_builtin());

    let header = row().key("device-pair-header").w_full().h(56.0).shrink_by(0.0).px(PAD).gap(8.0).center_y()
        .child(text(title).role("heading").level(2).font(TITLE).color(p.text))
        .child(row().h(22.0).px(8.0).gap(6.0).center_y().radius(6.0).shrink().min_w(0.0).fill(p.layer2).box_shadow(Pal::ring_in(p.border))
            .child(icon(if local { &ic::MONITOR } else { &ic::SERVER }, 12.0).color(p.icon_muted))
            .child(text(server.name).font(CAPTION).color(p.muted).truncate().shrink().min_w(0.0)))
        .child(spacer())
        .child(opencode_ui::dialog::dialog_close_button(p, "device-pair-close").focus_default(p).on_press(wire(Act::Close)));

    let again = |label, variant| action(p, wire, "device-pair-again", label, variant, Act::Again);
    let neutral = |glyph| emblem(glyph, p.icon_muted, p.layer2, p.border);
    let body = match pair {
        PairPhase::Idle => el(),
        PairPhase::PairCode(data) => code_body(p, wire, data, width),
        PairPhase::RequestingPair { .. } => {
            outcome(p, widgets::loader().size(20.0).build(&kit(p)), t!("rune.settings.devices.creatingCode").to_owned(), None, Vec::new(), wide)
        }
        PairPhase::Paired { device_name, capabilities, platform } => {
            let name = device_name.as_deref().filter(|s| !s.is_empty()).unwrap_or(t!("rune.settings.devices.unnamed"));
            let roles = roles_label(&capability_badges(capabilities, "", DeviceKind::Client, platform.as_deref()));
            let ok = p.v2.success;
            let actions = vec![
                again(t!("rune.settings.devices.pair.another"), ButtonVariant::Neutral),
                action(p, wire, "device-pair-done", t!("rune.settings.devices.done"), ButtonVariant::Contrast, Act::Dismiss),
            ];
            let detail = (!roles.is_empty()).then_some((roles, p.muted));
            outcome(p, emblem(&ic::CHECK, ok.fg, ok.bg, ok.border), t!("rune.settings.devices.pair.linked", name = name), detail, actions, wide)
        }
        PairPhase::Ended { reason } => {
            let actions = vec![
                action(p, wire, "device-pair-dismiss", t!("common.close"), ButtonVariant::Neutral, Act::Dismiss),
                again(t!("rune.settings.devices.pair.newCode"), ButtonVariant::Contrast),
            ];
            outcome(p, neutral(&ic::REFRESH), t!("rune.settings.devices.pair.endedTitle").to_owned(), Some((reason.clone(), p.muted)), actions, wide)
        }
        PairPhase::Error { message } => {
            let bad = p.v2.danger;
            let actions = vec![
                action(p, wire, "device-pair-dismiss", t!("common.close"), ButtonVariant::Neutral, Act::Dismiss),
                again(t!("common.retry"), ButtonVariant::Contrast),
            ];
            let mark = emblem(&ic::CIRCLE_EXCLAMATION, bad.fg, bad.bg, bad.border);
            outcome(p, mark, t!("rune.settings.devices.pair.errorTitle").to_owned(), Some((message.clone(), p.muted)), actions, wide)
        }
    };
    let content = col().w_full().px(PAD).pb(PAD).child(body);
    let inner = col().w_full().shrink().min_h(0.0).clip_rounded(12.0)
        .child(header)
        .child(scroller("device-pair-scroll").hidden(col().w_full().shrink().min_h(0.0), content));
    let card = col().key("device-pair-card").role("dialog").label_static(title)
        .radius(12.0).fill(p.layer1).elevate(p.overlay)
        .child(inner);
    // `Large` for its width; centred, since the height never changes.
    sized(card, DialogSize::Large, Fit::Content, win).max_h((win[1] - 32.0).max(0.0))
}
