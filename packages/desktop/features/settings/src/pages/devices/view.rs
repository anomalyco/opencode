//! Settings › Link view: unified list of computers and phones linked with the selected server,
//! showing capability badges (`Desktop`, `Worker`, `Mobile`, `Client`), connection status, and
//! inline per-device removal confirmation.

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::PopupHost;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, BODY_MED};
use rune::{Color, El, TextStyle, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, ControlSize};
use rune_theme_opencode::icons as ic;

use super::machine::{Event, LoadPhase, RemovePhase};
use super::wire::{CapabilityBadge, DeviceConnection, DeviceInfo, DeviceKind, DeviceStatus};
use crate::host::SettingsHost;
use crate::list;
use crate::pages::{DESCRIPTION, NAME, ghost_button, header_with, page_with, servers};

const META: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const BADGE_TXT: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0);

fn card(p: &Pal, rows: Vec<El>) -> El {
    list(p, "settings-devices-card", rows)
}

fn display_name(d: &DeviceInfo) -> String {
    if let Some(name) = d.name.as_deref().filter(|s| !s.is_empty()) {
        return name.to_owned();
    }
    if d.is_worker() {
        return d.id.clone();
    }
    t!("rune.settings.devices.unnamed").to_owned()
}

fn format_relative(ts_ms: Option<i64>, now_ms: i64) -> Option<String> {
    let ts = ts_ms.filter(|&v| v > 0)?;
    let diff_sec = (now_ms - ts).max(0) / 1000;
    if diff_sec < 60 {
        return Some(t!("rune.settings.devices.justNow").to_owned());
    }
    let diff_min = diff_sec / 60;
    if diff_min < 60 {
        return Some(format!("{diff_min}m ago"));
    }
    let diff_hr = diff_min / 60;
    if diff_hr < 24 {
        return Some(format!("{diff_hr}h ago"));
    }
    let diff_days = diff_hr / 24;
    Some(format!("{diff_days}d ago"))
}

fn format_online_status(conn: Option<&DeviceConnection>) -> String {
    let online = t!("rune.settings.devices.status.online");
    match conn {
        Some(DeviceConnection::BloodP2p { path, rtt }) => match (path.as_deref(), rtt) {
            (Some(route), Some(ms)) => format!("{online} · {route} ({ms} ms)"),
            (Some(route), None) => format!("{online} · {route}"),
            (None, Some(ms)) => format!("{online} · {ms} ms"),
            (None, None) => format!("{online} · p2p"),
        },
        Some(DeviceConnection::WebSocket) => format!("{online} · websocket"),
        Some(DeviceConnection::P2p) => format!("{online} · p2p"),
        Some(DeviceConnection::Http) | None => online.to_owned(),
    }
}

fn device_meta(d: &DeviceInfo, now_ms: i64) -> String {
    let mut parts: Vec<String> = Vec::new();
    match &d.status {
        DeviceStatus::Online { version, os, arch, connection } => {
            parts.push(format_online_status(connection.as_ref()));
            if let Some(platform) = d.platform.as_deref() {
                parts.push(platform.to_owned());
            } else if let Some(os) = os.as_deref() {
                match arch.as_deref() {
                    Some(a) => parts.push(format!("{os}/{a}")),
                    None => parts.push(os.to_owned()),
                }
            }
            if let Some(v) = version.as_deref() {
                parts.push(if v.starts_with('v') { v.to_owned() } else { format!("v{v}") });
            }
        }
        DeviceStatus::Incompatible { reason } => {
            parts.push(format!("Incompatible ({reason})"));
            if let Some(platform) = d.platform.as_deref() {
                parts.push(platform.to_owned());
            }
        }
        DeviceStatus::Offline | DeviceStatus::Unpaired => {
            if d.status == DeviceStatus::Unpaired {
                parts.push(t!("rune.settings.devices.status.unpaired").to_owned());
            } else if let Some(rel) = format_relative(d.last_seen, now_ms) {
                parts.push(format!("Last seen {rel}"));
            } else {
                parts.push(t!("rune.settings.devices.status.offline").to_owned());
            }
            if let Some(platform) = d.platform.as_deref() {
                parts.push(platform.to_owned());
            }
        }
    }
    if let Some(n) = d.running_processes.filter(|&n| n > 0) {
        parts.push(if n == 1 {
            "1 running process".to_owned()
        } else {
            format!("{n} running processes")
        });
    }
    if (d.kind == DeviceKind::Legacy || d.name.is_none()) && !d.id.is_empty() {
        parts.push(d.id.clone());
    }
    parts.join(" · ")
}

fn status_dot(p: &Pal, status: &DeviceStatus) -> El {
    let color = match status {
        DeviceStatus::Online { .. } => widgets::status_ink(p, "connected"),
        DeviceStatus::Incompatible { .. } => p.v1_icon_warning,
        DeviceStatus::Offline | DeviceStatus::Unpaired => p.icon_faint,
    };
    el().size(6.0, 6.0).radius(3.0).fill(color)
}

pub(super) fn pill(label: &str, fill: Color, fg: Color) -> El {
    row()
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(fill)
        .center_y()
        .child(text(label).font(BADGE_TXT).color(fg))
}

pub(super) fn capability_pill(p: &Pal, badge: CapabilityBadge) -> El {
    match badge {
        CapabilityBadge::Desktop => pill(t!("rune.settings.devices.badge.desktop"), p.layer3, p.text),
        CapabilityBadge::Worker => pill(t!("rune.settings.devices.badge.worker"), p.layer2, p.text),
        CapabilityBadge::Mobile => pill(t!("rune.settings.devices.badge.mobile"), p.layer2, p.muted),
        CapabilityBadge::Client => pill(t!("rune.settings.devices.badge.client"), p.layer2, p.muted),
    }
}

fn remove_warning(d: &DeviceInfo) -> String {
    let name = display_name(d);
    let procs = d.is_worker().then(|| d.running_processes.filter(|&n| n > 0)).flatten();
    let detail = if d.current {
        match procs {
            Some(1) => format!(
                "{} 1 running process on this device will also be stopped immediately.",
                t!("rune.settings.devices.removeConfirm.currentBody")
            ),
            Some(n) => format!(
                "{} {n} running processes on this device will also be stopped immediately.",
                t!("rune.settings.devices.removeConfirm.currentBody")
            ),
            None => t!("rune.settings.devices.removeConfirm.currentBody").to_owned(),
        }
    } else if let Some(n) = procs {
        if n == 1 {
            "This device has 1 running process that will be stopped immediately.".to_owned()
        } else {
            format!("This device has {n} running processes that will be stopped immediately.")
        }
    } else if d.kind == DeviceKind::Legacy {
        t!("rune.settings.devices.removeConfirm.legacyBody").to_owned()
    } else {
        t!("rune.settings.devices.removeConfirm.body").to_owned()
    };
    format!("Unlink {name}? {detail}")
}

fn device_row<H: SettingsHost + 'static>(s: &H, p: &Pal, d: &DeviceInfo, now_ms: i64) -> El {
    let st = &s.settings_pages().devices;
    let confirming = matches!(&st.remove, RemovePhase::Confirming { device } if device.id == d.id);
    let removing = matches!(&st.remove, RemovePhase::Removing { device_id } if *device_id == d.id);
    let name = display_name(d);
    let meta = device_meta(d, now_ms);

    let mut title_row = row()
        .gap(6.0)
        .center_y()
        .min_w(0.0)
        .child(status_dot(p, &d.status))
        .child(text(name).font(BODY_MED).color(p.text).truncate().shrink().min_w(0.0));

    for badge in d.badges() {
        title_row = title_row.child(capability_pill(p, badge));
    }
    if d.kind == DeviceKind::Legacy {
        title_row = title_row.child(pill(t!("rune.settings.devices.role.legacy"), p.layer2, p.muted));
    }
    if d.current {
        title_row = title_row.child(pill(t!("rune.settings.devices.thisDevice"), p.layer2, p.muted));
    }

    let mut info = col().grow(1.0).shrink().min_w(0.0).gap(3.0).child(title_row);
    if !meta.is_empty() {
        info = info.child(text(meta).font(META).color(p.muted).wrap());
    }

    let dev_for_remove = d.clone();
    let trailing = if confirming {
        let server = s.settings_pages().server.key.clone();
        row()
            .gap(6.0)
            .center_y()
            .child(
                widgets::button(t!("common.cancel"), ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(|s: &mut H, tx: &mut Tx| {
                        super::dispatch(s, Event::CancelRemove, tx);
                    })
                    .build(&kit(p)),
            )
            .child(
                widgets::button(t!("rune.settings.devices.remove"), ButtonVariant::Danger)
                    .control_size(ControlSize::Regular)
                    .on_press(move |s: &mut H, tx: &mut Tx| {
                        super::dispatch(s, Event::ConfirmRemove { server: server.clone() }, tx);
                    })
                    .build(&kit(p)),
            )
    } else {
        let label = if removing {
            t!("rune.settings.devices.removing")
        } else {
            t!("rune.settings.devices.remove")
        };
        row().center_y().child(
            widgets::button(label, ButtonVariant::GhostMuted)
                .control_size(ControlSize::Regular)
                .disabled(removing)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    super::dispatch(s, Event::AskRemove(dev_for_remove.clone()), tx);
                })
                .build(&kit(p)),
        )
    };

    let main_row = row().w_full().gap(16.0).py(12.0).center_y().child(info).child(trailing);
    let mut wrap = with_prefixed_key("device-row-", &d.id, |k| col().key(k)).w_full().child(main_row);
    if confirming {
        wrap = wrap.child(
            row()
                .w_full()
                .pb(12.0)
                .child(text(remove_warning(d)).font(META).color(p.danger).wrap()),
        );
    }
    wrap
}

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let st = &s.settings_pages().devices;
    let server = s.settings_pages().server.key.clone();
    let now_ms = s.now_minute_ms();
    let server_ready = servers::inventory::selected(s).availability.pages_connection().is_some();
    let enabled = server_ready && matches!(st.load, LoadPhase::Ready { .. });

    let servers_section = servers::section(s, p);
    let header_action = servers::switcher::view(s, p).or_else(|| {
        servers_section.is_none().then(|| {
            servers::add_button(s, p, "settings-devices-join-server", t!("rune.settings.devices.joinServer"))
        })
    });

    let srv_pair = server.clone();
    let pair_action = enabled.then(|| {
        ghost_button::<H>(
            p,
            "settings-devices-pair",
            t!("rune.settings.devices.pair.button"),
            Some(&ic::PLUS),
            true,
            true,
            move |s, tx| {
                super::dispatch(s, Event::RequestPair { server: srv_pair.clone() }, tx);
            },
        )
    });

    let section_header = row()
        .key("settings-devices-paired-header")
        .w_full()
        .center_y()
        .gap(12.0)
        .child(text(t!("rune.settings.devices.pairedDevices")).role("heading").level(2).font(NAME).color(p.text))
        .child(rune::spacer())
        .children(pair_action);

    let list_card = if !server_ready {
        servers::unavailable::card(s, p)
    } else {
        match &st.load {
            LoadPhase::Idle | LoadPhase::Loading { .. } => card(
                p,
                vec![
                    row()
                        .w_full()
                        .py(16.0)
                        .gap(8.0)
                        .center_y()
                        .child(widgets::loader().size(14.0).build(&kit(p)))
                        .child(text(t!("rune.settings.devices.loading")).font(META).color(p.muted)),
                ],
            ),
            LoadPhase::Disabled { .. } => card(
                p,
                vec![
                    row()
                        .w_full()
                        .py(16.0)
                        .child(text(t!("rune.settings.devices.disabled")).font(DESCRIPTION).color(p.muted).wrap()),
                ],
            ),
            LoadPhase::PolicyDenied { message, .. } => card(
                p,
                vec![
                    row()
                        .w_full()
                        .py(16.0)
                        .child(text(message.clone()).font(META).color(p.danger).wrap()),
                ],
            ),
            LoadPhase::Error { message, .. } => {
                let srv_retry = server.clone();
                card(
                    p,
                    vec![
                        row()
                            .w_full()
                            .py(16.0)
                            .gap(12.0)
                            .center_y()
                            .child(text(message.clone()).font(META).color(p.danger).wrap().grow(1.0).min_w(0.0))
                            .child(
                                widgets::button(t!("common.retry"), ButtonVariant::Neutral)
                                    .control_size(ControlSize::Regular)
                                    .on_press(move |s: &mut H, tx: &mut Tx| {
                                        super::dispatch(s, Event::RefreshRequested { server: srv_retry.clone() }, tx);
                                    })
                                    .build(&kit(p)),
                            ),
                    ],
                )
            }
            LoadPhase::Ready { devices, .. } => {
                if devices.is_empty() {
                    card(
                        p,
                        vec![
                            row()
                                .w_full()
                                .py(16.0)
                                .child(text(t!("rune.settings.devices.empty")).font(DESCRIPTION).color(p.muted).wrap()),
                        ],
                    )
                } else {
                    let rows: Vec<El> = devices.iter().map(|d| device_row(s, p, d, now_ms)).collect();
                    card(p, rows)
                }
            }
        }
    };

    let mut section = col()
        .key("settings-devices-paired-section")
        .w_full()
        .gap(16.0)
        .child(section_header);
    if server_ready && let RemovePhase::Error { message } = &st.remove {
        section = section.child(text(message.clone()).font(META).color(p.danger).wrap());
    }
    section = section.child(list_card);

    let body = col()
        .w_full()
        .gap(32.0)
        .child(section)
        .children(servers_section)
        .children(s.plugin_sections_for_page(p, "servers"));

    page_with(
        p,
        "settings-devices-page",
        header_with(p, t!("rune.settings.tab.devices"), t!("rune.settings.devices.description"), header_action),
        body,
        true,
    )
}
