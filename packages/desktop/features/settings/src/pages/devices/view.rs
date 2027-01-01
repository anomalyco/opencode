//! Settings › Link view: one card per server. The selected server's card opens onto the
//! computers and phones linked with it, with inline per-device removal confirmation.

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::PopupHost;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, BODY, BODY_MED};
use rune::{Color, El, Icon, Span, TextStyle, Tx, col, el, icon, rich, row, rule, spacer, text};
use rune_kit::{Button, ButtonVariant};
use rune_theme_opencode::icons as ic;

use super::machine::{Event, LoadPhase, RemovePhase};
use super::wire::{CapabilityBadge, DeviceConnection, DeviceInfo, DeviceKind, DeviceStatus};
use crate::host::SettingsHost;
use crate::pages::{header_with, page_with, servers};

const META: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const CAPTION: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const BADGE_TXT: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0);
const NAME: TextStyle = BODY_MED.lh(16.0);

pub(super) static PHONE: Icon = Icon {
    name: "devices-phone",
    view: 16.0,
    body: r#"<path d="M4.5 1.5h7v13h-7zM7 12h2" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Erases the host type so the view below is built once.
type Wire<'a> = &'a dyn Fn(Button, Act) -> Button;

#[derive(Clone)]
enum Act {
    Pair(ServerKey),
    Retry(ServerKey),
    Ask(Box<DeviceInfo>),
    Cancel,
    Confirm(ServerKey),
}

fn run(s: &mut dyn SettingsHost, act: &Act, tx: &mut Tx) {
    let event = match act.clone() {
        Act::Pair(server) => Event::RequestPair { server },
        Act::Retry(server) => Event::RefreshRequested { server },
        Act::Ask(device) => Event::AskRemove(*device),
        Act::Cancel => Event::CancelRemove,
        Act::Confirm(server) => Event::ConfirmRemove { server },
    };
    super::dispatch(s, event, tx);
}

fn display_name(d: &DeviceInfo) -> String {
    if let Some(name) = d.name.as_deref().filter(|s| !s.is_empty()) {
        return name.to_owned();
    }
    if d.is_worker() {
        return d.id.clone();
    }
    if d.kind == DeviceKind::Legacy {
        return t!("rune.settings.devices.role.legacy").to_owned();
    }
    t!("rune.settings.devices.unnamed").to_owned()
}

fn format_relative(ts_ms: Option<i64>, now_ms: i64) -> Option<String> {
    let ts = ts_ms.filter(|&v| v > 0)?;
    let mins = (now_ms - ts).max(0) / 60_000;
    Some(match mins {
        0 => t!("rune.settings.devices.justNow").to_owned(),
        1..60 => t!("common.time.minutesAgo.short", count = mins),
        60..1440 => t!("common.time.hoursAgo.short", count = mins / 60),
        _ => t!("common.time.daysAgo.short", count = mins / 1440),
    })
}

fn capitalized(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// `darwin/arm64` reads `macOS arm64`; anything else stays as reported.
fn platform_label(platform: &str) -> String {
    let (os, arch) = platform.split_once('/').unwrap_or((platform, ""));
    let os = match os.to_ascii_lowercase().as_str() {
        "darwin" | "macos" => "macOS",
        "linux" => "Linux",
        "win32" | "windows" => "Windows",
        "android" => "Android",
        "ios" => "iOS",
        _ => return platform.to_owned(),
    };
    if arch.is_empty() { os.to_owned() } else { format!("{os} {arch}") }
}

fn short_id(id: &str) -> String {
    let n = id.chars().count();
    if n <= 14 {
        return id.to_owned();
    }
    let head: String = id.chars().take(8).collect();
    let tail: String = id.chars().skip(n - 4).collect();
    format!("{head}…{tail}")
}

fn online_status(conn: Option<&DeviceConnection>) -> String {
    let route = match conn {
        Some(DeviceConnection::BloodP2p { path, rtt }) => {
            let route = path.as_deref().map_or_else(|| "P2P".to_owned(), capitalized);
            return match rtt {
                Some(ms) => format!("{route} · {ms} ms"),
                None => route,
            };
        }
        Some(DeviceConnection::WebSocket) => "WebSocket",
        Some(DeviceConnection::P2p) => "P2P",
        Some(DeviceConnection::Http) | None => t!("rune.settings.devices.status.online"),
    };
    route.to_owned()
}

/// The status words, then the quieter details after them.
fn device_meta(d: &DeviceInfo, now_ms: i64) -> (String, Vec<String>) {
    let mut platform = d.platform.as_deref().map(platform_label);
    let mut details = Vec::new();
    let status = match &d.status {
        DeviceStatus::Online { version, os, arch, connection } => {
            if platform.is_none() && let Some(os) = os.as_deref() {
                platform = Some(platform_label(&arch.as_deref().map_or_else(|| os.to_owned(), |a| format!("{os}/{a}"))));
            }
            details.extend(platform);
            details.extend(version.as_deref().map(|v| if v.starts_with('v') { v.to_owned() } else { format!("v{v}") }));
            online_status(connection.as_ref())
        }
        DeviceStatus::Incompatible { reason } => {
            details.extend(platform);
            t!("rune.settings.devices.incompatible", reason = reason)
        }
        DeviceStatus::Offline | DeviceStatus::Unpaired => {
            details.extend(platform);
            match format_relative(d.last_seen, now_ms) {
                _ if d.status == DeviceStatus::Unpaired => t!("rune.settings.devices.status.unpaired").to_owned(),
                Some(time) => t!("rune.settings.devices.lastSeen", time = time),
                None => t!("rune.settings.devices.status.offline").to_owned(),
            }
        }
    };
    match d.running_processes {
        Some(1) => details.push(t!("rune.settings.devices.processOne").to_owned()),
        Some(n) if n > 1 => details.push(t!("rune.settings.devices.processMany", count = n)),
        _ => {}
    }
    (status, details)
}

fn status_color(p: &Pal, status: &DeviceStatus) -> Color {
    match status {
        DeviceStatus::Online { .. } => widgets::status_ink(p, "connected"),
        DeviceStatus::Incompatible { .. } => p.v1_icon_warning,
        DeviceStatus::Offline | DeviceStatus::Unpaired => p.icon_faint,
    }
}

fn badge_label(badge: CapabilityBadge) -> &'static str {
    match badge {
        CapabilityBadge::Desktop => t!("rune.settings.devices.badge.desktop"),
        CapabilityBadge::Worker => t!("rune.settings.devices.badge.worker"),
        CapabilityBadge::Mobile => t!("rune.settings.devices.badge.mobile"),
        CapabilityBadge::Client => t!("rune.settings.devices.badge.client"),
    }
}

pub(super) fn roles_label(badges: &[CapabilityBadge]) -> String {
    badges.iter().map(|b| badge_label(*b)).collect::<Vec<_>>().join(" + ")
}

fn device_glyph(badges: &[CapabilityBadge]) -> &'static Icon {
    match badges.first() {
        Some(CapabilityBadge::Desktop) => &ic::MONITOR,
        Some(CapabilityBadge::Worker) => &ic::TERMINAL,
        Some(CapabilityBadge::Mobile) => &PHONE,
        Some(CapabilityBadge::Client) | None => &ic::GLOBE,
    }
}

fn this_device(p: &Pal) -> El {
    row().h(18.0).px(6.0).center().radius(4.0).fill(p.layer2).box_shadow(Pal::ring_in(p.border))
        .child(text(t!("rune.settings.devices.thisDevice")).font(BADGE_TXT).color(p.muted))
}

fn remove_warning(d: &DeviceInfo) -> String {
    let procs = d.running_processes.filter(|&n| n > 0 && d.is_worker());
    let stopped = procs.map(|n| match n {
        1 => t!("rune.settings.devices.removeConfirm.processOne").to_owned(),
        n => t!("rune.settings.devices.removeConfirm.processMany", count = n),
    });
    match (d.current, stopped) {
        (true, Some(stopped)) => format!("{} {stopped}", t!("rune.settings.devices.removeConfirm.currentBody")),
        (true, None) => t!("rune.settings.devices.removeConfirm.currentBody").to_owned(),
        (false, Some(stopped)) => stopped,
        (false, None) if d.kind == DeviceKind::Legacy => t!("rune.settings.devices.removeConfirm.legacyBody").to_owned(),
        (false, None) => t!("rune.settings.devices.removeConfirm.body").to_owned(),
    }
}

fn confirm_bar(p: &Pal, wire: Wire, server: &ServerKey, d: &DeviceInfo) -> El {
    let k = kit(p);
    let title = t!("rune.settings.devices.removeConfirm.title", name = display_name(d));
    let words = format!("{title} {}", remove_warning(d));
    let words = rich(words, vec![Span::new(0, title.len()).color(p.text).weight(530.0)]).font(META.lh(18.0)).color(p.muted).wrap();
    let actions = row().gap(6.0).center_y()
        .child(wire(widgets::button(t!("common.cancel"), ButtonVariant::Ghost), Act::Cancel).build(&k))
        .child(widgets::danger_surface(p, wire(widgets::button(t!("rune.settings.devices.remove"), ButtonVariant::Danger), Act::Confirm(server.clone())).build(&k)));
    let bar = if crate::rows_wrap() {
        col().items_end().child(words.w_full()).child(actions)
    } else {
        row().center_y().child(words.grow(1.0).shrink().min_w(0.0)).child(actions)
    };
    bar.key("device-unlink-confirm").role("alert").w_full().mb(12.0).pl(12.0).pr(8.0).py(8.0).gap(12.0).radius(6.0)
        .fill(p.layer2).box_shadow(Pal::ring_in(p.border))
}

fn device_row(p: &Pal, wire: Wire, server: &ServerKey, remove: &RemovePhase, d: &DeviceInfo, now_ms: i64) -> El {
    let confirming = matches!(remove, RemovePhase::Confirming { device } if device.id == d.id);
    let removing = matches!(remove, RemovePhase::Removing { device_id } if *device_id == d.id);
    let offline = matches!(d.status, DeviceStatus::Offline | DeviceStatus::Unpaired);
    let badges = d.badges();
    let roles = match d.kind {
        DeviceKind::Legacy if d.name.is_some() => t!("rune.settings.devices.role.legacy").to_owned(),
        DeviceKind::Legacy => String::new(),
        _ => roles_label(&badges),
    };

    let title = row().gap(8.0).center_y().min_w(0.0)
        .child(text(display_name(d)).font(NAME).color(if offline { p.muted } else { p.text }).truncate().shrink().min_w(0.0))
        .children((!roles.is_empty()).then(|| text(roles).font(META).color(p.faint).truncate().shrink().min_w(0.0)))
        .children(d.current.then(|| this_device(p)));

    let (status, mut details) = device_meta(d, now_ms);
    let shows_id = (d.kind == DeviceKind::Legacy || d.name.is_none()) && !d.id.is_empty() && !(d.is_worker() && d.name.is_none());
    let full = shows_id.then(|| [status.as_str()].into_iter().chain(details.iter().map(String::as_str)).chain([d.id.as_str()]).collect::<Vec<_>>().join(" · "));
    if shows_id {
        details.push(short_id(&d.id));
    }
    let line = std::iter::once(status.as_str()).chain(details.iter().map(String::as_str)).collect::<Vec<_>>().join(" · ");
    let lead_ink = if matches!(d.status, DeviceStatus::Incompatible { .. }) { p.warning } else { p.muted };
    let meta = rich(line, vec![Span::new(0, status.len()).color(lead_ink)]).font(META).color(p.faint);
    let meta = if crate::rows_wrap() { meta.wrap() } else { meta.truncate() };
    let meta = match full {
        Some(full) => meta.help(full),
        None => meta,
    };

    let trailing = (!confirming).then(|| {
        let label = if removing { t!("rune.settings.devices.removing") } else { t!("rune.settings.devices.remove") };
        wire(widgets::button(label, ButtonVariant::GhostFaint).disabled(removing), Act::Ask(Box::new(d.clone())))
            .build(&kit(p))
            .mr(-8.0)
    });
    let glyph_ink = if offline { p.icon_faint } else { p.icon_muted };
    let main = row().w_full().gap(12.0).py(11.0).center_y()
        .child(servers::tile(p, device_glyph(&badges), glyph_ink, None))
        .child(col().grow(1.0).shrink().min_w(0.0).gap(3.0).child(title).child(
            row().gap(6.0).items_start().min_w(0.0)
                .child(el().size(6.0, 6.0).mt(5.0).shrink_by(0.0).radius(3.0).fill(status_color(p, &d.status)))
                .child(meta.shrink().min_w(0.0)),
        ))
        .children(trailing);
    with_prefixed_key("device-row-", &d.id, |k| col().key(k)).w_full()
        .child(main)
        .children(confirming.then(|| confirm_bar(p, wire, server, d)))
}

fn notice(glyph: El, words: &str, ink: Color, action: Option<El>) -> El {
    row().w_full().min_h(56.0).py(14.0).gap(12.0).center_y()
        .child(el().size(32.0, 20.0).shrink_by(0.0).center().child(glyph))
        .child(text(words).font(BODY).color(ink).wrap().grow(1.0).shrink().min_w(0.0))
        .children(action)
}

fn pair_button(p: &Pal, wire: Wire, server: &ServerKey) -> El {
    wire(widgets::button(t!("rune.settings.devices.pair.button"), ButtonVariant::Neutral).icon(&ic::PLUS), Act::Pair(server.clone()))
        .build(&kit(p))
        .key("settings-devices-pair")
}

fn empty(p: &Pal, wire: Wire, server: &ServerKey) -> El {
    col().key("settings-devices-empty").w_full().py(28.0).gap(4.0).items_center()
        .child(servers::tile(p, &ic::OUTLINE_PAIR, p.icon_muted, None).mb(8.0))
        .child(text(t!("rune.settings.devices.empty")).font(BODY_MED).color(p.text))
        .child(text(t!("rune.settings.devices.emptyHint")).font(BODY).color(p.muted).align(rune::Align::Center).wrap().max_w(360.0))
        .child(pair_button(p, wire, server).mt(10.0))
}

/// The recessed ground under an open server's row.
fn nest(p: &Pal) -> Color {
    opencode_ui::palette::over(p.layer1, p.bg_base, if p.dark { 0.45 } else { 0.6 })
}

/// The open server's linked devices, under its row.
#[inline(never)]
fn devices(s: &dyn SettingsHost, p: &Pal, wire: Wire, inset: f32) -> El {
    let st = &s.settings_pages().devices;
    let server = &s.settings_pages().server.key;
    let body = col().w_full().pl(16.0 + inset).pr(16.0);
    let warn = || icon(&ic::CIRCLE_EXCLAMATION, 16.0).color(p.danger);
    // A list read from another server never shows under this one.
    let stale = st.active_server().is_some_and(|k| k != server) && s.is_server_listed(server);
    let load = if stale { &LoadPhase::Idle } else { &st.load };
    match load {
        LoadPhase::Idle | LoadPhase::Loading { .. } => body.child(
            notice(widgets::loader().size(14.0).build(&kit(p)), t!("rune.settings.devices.loading"), p.muted, None).role("status"),
        ),
        LoadPhase::Disabled { .. } => body.child(notice(icon(&ic::INFO, 16.0).color(p.icon_muted), t!("rune.settings.devices.disabled"), p.muted, None)),
        LoadPhase::PolicyDenied { message, .. } => body.child(notice(icon(&ic::LOCK, 16.0).color(p.icon_muted), message, p.muted, None)),
        LoadPhase::Error { message, .. } => {
            let retry = wire(widgets::button(t!("common.retry"), ButtonVariant::Neutral).icon(&ic::REFRESH), Act::Retry(server.clone())).build(&kit(p));
            body.child(notice(warn(), message, p.danger, Some(retry)))
        }
        LoadPhase::Ready { devices, .. } if devices.is_empty() => body.pl(16.0).child(empty(p, wire, server)),
        LoadPhase::Ready { devices, .. } => {
            let now_ms = s.now_minute_ms();
            let head = row().key("settings-devices-paired-header").w_full().pt(12.0).pb(4.0).gap(6.0).center_y()
                .child(text(t!("rune.settings.devices.pairedDevices")).role("heading").level(2).font(CAPTION).color(p.muted))
                .child(text(devices.len().to_string()).font(META.features("\"tnum\"")).color(p.faint))
                .child(spacer())
                .child(pair_button(p, wire, server));
            let failed = match &st.remove {
                RemovePhase::Error { message } => Some(notice(warn(), message, p.danger, None)),
                _ => None,
            };
            let mut body = body.pb(4.0).child(head).children(failed);
            for (i, d) in devices.iter().enumerate() {
                if i > 0 {
                    body = body.child(el().w_full().pl(44.0).child(rule(0.5, p.border_muted).w_full()));
                }
                body = body.child(device_row(p, wire, server, &st.remove, d, now_ms));
            }
            body
        }
    }
}

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let wire = |btn: Button, act: Act| btn.on_press(move |s: &mut H, tx: &mut Tx| run(s, &act, tx));
    let ready = servers::inventory::selected(s).availability.pages_connection().is_some();
    let entries = servers::entries(s, p);
    let inset = if entries.first().is_some_and(|e| e.folds) && !crate::rows_wrap() { 24.0 } else { 0.0 };
    let mut inner = Some(if ready { devices(s, p, &wire, inset) } else { servers::unavailable::block(s, p) });
    let cards = entries.into_iter().map(|e| {
        let card = with_prefixed_key("settings-server-card-", e.key.as_str(), |k| col().key(k))
            .w_full().radius(8.0).fill(p.layer1).box_shadow(Pal::ring_in(p.border_muted))
            .child(e.header);
        match e.open.then(|| inner.take()).flatten() {
            Some(inner) => card.child(col().key("settings-devices-paired-section").w_full().corners([0.0, 0.0, 8.0, 8.0]).fill(nest(p))
                .border_sides([0.0, 0.5, 0.5, 0.5], p.border_muted)
                .child(rule(0.5, p.border).w_full()).child(inner)),
            None => card,
        }
    });
    let body = col().w_full().gap(32.0)
        .child(col().key("settings-server-list").w_full().gap(10.0).children(cards))
        .children(s.plugin_sections_for_page(p, "servers"));
    let header = header_with(p, t!("rune.settings.tab.devices"), t!("rune.settings.devices.description"), Some(servers::add_button(s, p)));
    page_with(p, "settings-devices-page", header, body, false)
}
