//! Settings › Devices view: paired workers, clients, and older clients for the selected server,
//! with a single Pair device flow (tabbed between Mobile & app QR and Worker setup instructions)
//! and inline per-device removal confirmation.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::PopupHost;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, BODY_MED};
use rune::{Color, El, TextStyle, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, ControlSize};
use rune_theme_opencode::icons as ic;

use super::machine::{CopiedField, Event, LoadPhase, PairCodeData, PairPhase, PairTab, RemovePhase};
use super::wire::{DeviceConnection, DeviceInfo, DeviceKind, DeviceStatus};
use crate::host::SettingsHost;
use crate::list;
use crate::pages::{DESCRIPTION, header_with, page_with, section, servers};

const META: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const TAB_TXT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const STEP_LABEL: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const BADGE_TXT: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0);
const MONO_CODE: TextStyle = TextStyle::new(14.0, 560.0).lh(20.0).mono();
const MONO_CMD: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0).mono();

fn card(p: &Pal, rows: Vec<El>) -> El {
    list(p, "settings-devices-card", rows)
}

fn display_name(d: &DeviceInfo) -> String {
    if let Some(name) = d.name.as_deref().filter(|s| !s.is_empty()) {
        return name.to_owned();
    }
    if d.kind == DeviceKind::Worker {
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

fn format_connection(conn: &DeviceConnection) -> String {
    match conn {
        DeviceConnection::BloodP2p { path, rtt } => {
            let mut s = String::from("blood-p2p");
            if let Some(p) = path.as_deref() {
                s.push(' ');
                s.push_str(p);
            }
            if let Some(ms) = rtt {
                s.push_str(&format!(" {ms}ms"));
            }
            s
        }
        DeviceConnection::WebSocket => "websocket".to_owned(),
        DeviceConnection::Http => "http".to_owned(),
        DeviceConnection::P2p => "p2p".to_owned(),
    }
}

fn device_meta(d: &DeviceInfo, now_ms: i64) -> String {
    let mut parts: Vec<String> = Vec::new();
    match &d.status {
        DeviceStatus::Online { version, os, arch, connection } => {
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
            if let Some(c) = connection {
                parts.push(format_connection(c));
            }
        }
        DeviceStatus::Incompatible { reason } => {
            parts.push(format!("incompatible ({reason})"));
            if let Some(platform) = d.platform.as_deref() {
                parts.push(platform.to_owned());
            }
        }
        DeviceStatus::Offline | DeviceStatus::Unpaired => {
            if let Some(platform) = d.platform.as_deref() {
                parts.push(platform.to_owned());
            }
            if d.status == DeviceStatus::Unpaired {
                parts.push(t!("rune.settings.devices.status.unpaired").to_owned());
            } else if let Some(rel) = format_relative(d.last_seen, now_ms) {
                parts.push(format!("last seen {rel}"));
            } else {
                parts.push(t!("rune.settings.devices.status.offline").to_owned());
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

fn pill(label: &str, fill: Color, fg: Color) -> El {
    row()
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(fill)
        .center_y()
        .child(text(label).font(BADGE_TXT).color(fg))
}

fn pair_tab_pill<H: SettingsHost + 'static>(p: &Pal, id: &'static str, label: &'static str, tab: PairTab, active: PairTab) -> El {
    let picked = tab == active;
    let edge = if picked { p.border_muted } else { Color::TRANSPARENT };
    let label_el = text(label).font(TAB_TXT).color(if picked { p.text } else { p.muted });
    let label_el = if picked { label_el } else { label_el.group_color(p.text) };
    let face = with_prefixed_key("devices-pair-tab-", id, |k| row().key(k))
        .role("tab")
        .label(label.to_owned())
        .focusable(true)
        .focus_selected(picked)
        .focus_default(p)
        .hover_group_focus()
        .h(26.0)
        .center()
        .radius(6.0)
        .border(0.5, edge)
        .border_layout()
        .child(row().px(10.0).border(0.5, Color::TRANSPARENT).border_layout().center().child(label_el));
    let face = if picked { face.fill(p.layer3) } else { face.hover(p.layer3) };
    face.on_press(move |s: &mut H, tx: &mut Tx| {
        super::dispatch(s, Event::SelectPairTab(tab), tx);
    })
}

fn copy_box<H: SettingsHost + 'static>(
    p: &Pal,
    content: String,
    font: TextStyle,
    btn_label: &'static str,
    copied: bool,
    field: CopiedField,
) -> El {
    let copy_val = content.clone();
    row()
        .w_full()
        .px(12.0)
        .py(9.0)
        .radius(6.0)
        .fill(p.layer2)
        .gap(12.0)
        .center_y()
        .child(text(content).font(font).color(p.text).wrap().grow(1.0).min_w(0.0))
        .child(
            widgets::button(if copied { t!("common.copied") } else { btn_label }, ButtonVariant::Neutral)
                .control_size(ControlSize::Regular)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    super::dispatch(s, Event::CopyPairField { field, text: copy_val.clone() }, tx);
                })
                .build(&kit(p)),
        )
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

fn worker_install_command(version: Option<&str>) -> Option<String> {
    let ver = version.map(|v| v.trim_start_matches('v')).filter(|v| is_published_version(v))?;
    Some(format!(
        "mkdir -p ~/.local/bin && curl -fsSL \"https://opencode.ai/files/bin/{ver}/opencode-worker-$(uname -s | tr A-Z a-z)-$(uname -m)\" -o ~/.local/bin/opencode-worker && chmod +x ~/.local/bin/opencode-worker"
    ))
}

fn pair_app_tab<H: SettingsHost + 'static>(p: &Pal, data: &PairCodeData) -> El {
    let reachable = data.urls.iter().find(|u| !is_loopback_url(u));
    let loopback_only = !data.urls.is_empty() && reachable.is_none();
    let preferred_link = reachable
        .or_else(|| data.urls.first())
        .map(|u| format!("{}/auth/connect/{}", u.trim_end_matches('/'), data.code));

    let qr_el = data.qr.as_ref().map(|owned| {
        row()
            .px(8.0)
            .py(8.0)
            .radius(8.0)
            .fill(Color::WHITE)
            .center()
            .child(rune::icon(owned, 168.0).color(Color::BLACK))
    });

    let mut details = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(10.0)
        .child(text(t!("rune.settings.devices.pair.appTitle")).font(BODY_MED).color(p.text))
        .child(text(t!("rune.settings.devices.pair.appDesc")).font(META).color(p.muted).wrap())
        .child(copy_box::<H>(
            p,
            data.code.clone(),
            MONO_CODE,
            t!("rune.settings.devices.copyWords"),
            data.copied == Some(CopiedField::Words),
            CopiedField::Words,
        ));

    if let Some(link) = preferred_link {
        let link_copy = link.clone();
        details = details.child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(text(link).font(MONO_CMD).color(p.muted).truncate().grow(1.0).min_w(0.0))
                .child(
                    widgets::button(
                        if data.copied == Some(CopiedField::Link) {
                            t!("common.copied")
                        } else {
                            t!("rune.settings.devices.copyLink")
                        },
                        ButtonVariant::Ghost,
                    )
                    .control_size(ControlSize::Regular)
                    .on_press(move |s: &mut H, tx: &mut Tx| {
                        super::dispatch(
                            s,
                            Event::CopyPairField { field: CopiedField::Link, text: link_copy.clone() },
                            tx,
                        );
                    })
                    .build(&kit(p)),
                ),
        );
    }

    if loopback_only {
        details = details.child(text(t!("rune.settings.devices.pair.loopbackNote")).font(META).color(p.muted).wrap());
    }

    match qr_el {
        Some(qr) => row().w_full().gap(20.0).child(qr).child(details),
        None => details,
    }
}

fn pair_worker_tab<H: SettingsHost + 'static>(p: &Pal, data: &PairCodeData) -> El {
    let install_cmd = worker_install_command(data.version.as_deref());
    let join_cmd = if install_cmd.is_some() {
        format!("~/.local/bin/opencode-worker join {}", data.code)
    } else {
        format!("opencode-worker join {}", data.code)
    };
    let mut out = col().w_full().gap(12.0).child(
        col()
            .w_full()
            .gap(4.0)
            .child(text(t!("rune.settings.devices.pair.workerTitle")).font(BODY_MED).color(p.text))
            .child(text(t!("rune.settings.devices.pair.workerDesc")).font(META).color(p.muted).wrap()),
    );
    if let Some(cmd) = install_cmd {
        out = out.child(
            col()
                .w_full()
                .gap(6.0)
                .child(text(t!("rune.settings.devices.pair.workerStep1")).font(STEP_LABEL).color(p.text))
                .child(copy_box::<H>(
                    p,
                    cmd,
                    MONO_CMD,
                    t!("rune.settings.devices.copyCommand"),
                    data.copied == Some(CopiedField::Install),
                    CopiedField::Install,
                )),
        );
    }
    out.child(
        col()
            .w_full()
            .gap(6.0)
            .child(text(t!("rune.settings.devices.pair.workerStep2")).font(STEP_LABEL).color(p.text))
            .child(copy_box::<H>(
                p,
                join_cmd,
                MONO_CMD,
                t!("rune.settings.devices.copyCommand"),
                data.copied == Some(CopiedField::Join),
                CopiedField::Join,
            )),
    )
    .child(text(t!("rune.settings.devices.pair.workerNote")).font(META).color(p.muted).wrap())
}

fn pair_panel<H: SettingsHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    let st = &s.settings_pages().devices;
    let server = s.settings_pages().server.key.clone();
    match &st.pair {
        PairPhase::Idle => None,
        PairPhase::RequestingPair { .. } => Some(card(
            p,
            vec![
                row()
                    .w_full()
                    .py(14.0)
                    .gap(8.0)
                    .center_y()
                    .child(widgets::loader().size(14.0).build(&kit(p)))
                    .child(text(t!("rune.settings.devices.creatingCode")).font(META).color(p.muted)),
            ],
        )),
        PairPhase::PairCode(data) => {
            let mins = data.expires_in.div_ceil(60).max(1);
            let srv_cancel = server.clone();

            let tab_bar = row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    row()
                        .role("tablist")
                        .focus_group()
                        .gap(6.0)
                        .grow(1.0)
                        .child(pair_tab_pill::<H>(p, "app", t!("rune.settings.devices.pair.tabApp"), PairTab::App, data.tab))
                        .child(pair_tab_pill::<H>(
                            p,
                            "worker",
                            t!("rune.settings.devices.pair.tabWorker"),
                            PairTab::Worker,
                            data.tab,
                        )),
                )
                .child(
                    widgets::button(t!("rune.settings.devices.cancelCode"), ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Regular)
                        .on_press(move |s: &mut H, tx: &mut Tx| {
                            super::dispatch(s, Event::CancelPair { server: srv_cancel.clone() }, tx);
                        })
                        .build(&kit(p)),
                )
                .child(
                    widgets::button(t!("rune.settings.devices.done"), ButtonVariant::Ghost)
                        .control_size(ControlSize::Regular)
                        .on_press(|s: &mut H, tx: &mut Tx| {
                            super::dispatch(s, Event::DismissPair, tx);
                        })
                        .build(&kit(p)),
                );

            let tab_content = match data.tab {
                PairTab::App => pair_app_tab::<H>(p, data),
                PairTab::Worker => pair_worker_tab::<H>(p, data),
            };

            let footer = row()
                .w_full()
                .child(
                    text(format!("Single-use code · expires in {mins} minutes"))
                        .font(META)
                        .color(p.faint),
                );

            let body = col()
                .w_full()
                .py(14.0)
                .gap(14.0)
                .child(tab_bar)
                .child(tab_content)
                .child(footer);

            Some(card(p, vec![body]))
        }
        PairPhase::Error { message } => Some(card(
            p,
            vec![
                row()
                    .w_full()
                    .py(12.0)
                    .gap(12.0)
                    .center_y()
                    .child(text(message.clone()).font(META).color(p.danger).wrap().grow(1.0).min_w(0.0))
                    .child(
                        widgets::button(t!("common.close"), ButtonVariant::Ghost)
                            .control_size(ControlSize::Regular)
                            .on_press(|s: &mut H, tx: &mut Tx| {
                                super::dispatch(s, Event::DismissPair, tx);
                            })
                            .build(&kit(p)),
                    ),
            ],
        )),
    }
}

fn remove_warning(d: &DeviceInfo) -> String {
    if d.current {
        return t!("rune.settings.devices.removeConfirm.currentBody").to_owned();
    }
    if d.kind == DeviceKind::Worker
        && let Some(n) = d.running_processes.filter(|&n| n > 0)
    {
        return if n == 1 {
            "This worker has 1 running process that will be stopped immediately.".to_owned()
        } else {
            format!("This worker has {n} running processes that will be stopped immediately.")
        };
    }
    if d.kind == DeviceKind::Legacy {
        return t!("rune.settings.devices.removeConfirm.legacyBody").to_owned();
    }
    t!("rune.settings.devices.removeConfirm.body").to_owned()
}

fn device_row<H: SettingsHost + 'static>(s: &H, p: &Pal, d: &DeviceInfo, now_ms: i64) -> El {
    let st = &s.settings_pages().devices;
    let confirming = matches!(&st.remove, RemovePhase::Confirming { device } if device.id == d.id);
    let removing = matches!(&st.remove, RemovePhase::Removing { device_id } if *device_id == d.id);
    let name = display_name(d);
    let meta = device_meta(d, now_ms);

    let mut title_row = row()
        .gap(8.0)
        .center_y()
        .min_w(0.0)
        .child(status_dot(p, &d.status))
        .child(text(name).font(BODY_MED).color(p.text).truncate().shrink().min_w(0.0));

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
    let enabled = matches!(st.load, LoadPhase::Ready { .. });

    let srv_refresh = server.clone();
    let srv_pair = server.clone();

    let mut actions = row().gap(8.0).center_y();
    if let Some(sw) = servers::switcher::view(s, p) {
        actions = actions.child(sw);
    }
    actions = actions.child(
        widgets::button(t!("rune.settings.devices.refresh"), ButtonVariant::GhostMuted)
            .label_with(|_, color| rune::icon(&ic::REFRESH, 14.0).color(color))
            .control_size(ControlSize::Regular)
            .on_press(move |s: &mut H, tx: &mut Tx| {
                super::dispatch(s, Event::RefreshRequested { server: srv_refresh.clone() }, tx);
            })
            .build(&kit(p)),
    );
    if enabled {
        actions = actions.child(
            widgets::button(t!("rune.settings.devices.pair.button"), ButtonVariant::Contrast)
                .control_size(ControlSize::Regular)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    super::dispatch(s, Event::RequestPair { server: srv_pair.clone() }, tx);
                })
                .build(&kit(p)),
        );
    }

    let mut body = col().w_full().gap(24.0);

    if let Some(panel) = pair_panel(s, p) {
        body = body.child(panel);
    }

    if let RemovePhase::Error { message } = &st.remove {
        body = body.child(text(message.clone()).font(META).color(p.danger).wrap());
    }

    match &st.load {
        LoadPhase::Idle | LoadPhase::Loading { .. } => {
            body = body.child(card(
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
            ));
        }
        LoadPhase::Disabled { .. } => {
            body = body.child(card(
                p,
                vec![
                    row()
                        .w_full()
                        .py(16.0)
                        .child(text(t!("rune.settings.devices.disabled")).font(DESCRIPTION).color(p.muted).wrap()),
                ],
            ));
        }
        LoadPhase::PolicyDenied { message, .. } => {
            body = body.child(card(
                p,
                vec![
                    row()
                        .w_full()
                        .py(16.0)
                        .child(text(message.clone()).font(META).color(p.danger).wrap()),
                ],
            ));
        }
        LoadPhase::Error { message, .. } => {
            let srv_retry = server.clone();
            body = body.child(card(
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
            ));
        }
        LoadPhase::Ready { devices, .. } => {
            if devices.is_empty() {
                body = body.child(card(
                    p,
                    vec![
                        row()
                            .w_full()
                            .py(16.0)
                            .child(text(t!("rune.settings.devices.empty")).font(DESCRIPTION).color(p.muted).wrap()),
                    ],
                ));
            } else {
                let workers: Vec<&DeviceInfo> = devices.iter().filter(|d| d.kind == DeviceKind::Worker).collect();
                let clients: Vec<&DeviceInfo> = devices.iter().filter(|d| d.kind != DeviceKind::Worker).collect();
                if !workers.is_empty() {
                    let rows: Vec<El> = workers.iter().map(|d| device_row(s, p, d, now_ms)).collect();
                    body = body.child(section(
                        p,
                        "settings-devices-workers",
                        Some(t!("rune.settings.devices.section.workers")),
                        list(p, "settings-devices-workers-list", rows),
                    ));
                }
                if !clients.is_empty() {
                    let rows: Vec<El> = clients.iter().map(|d| device_row(s, p, d, now_ms)).collect();
                    body = body.child(section(
                        p,
                        "settings-devices-clients",
                        Some(t!("rune.settings.devices.section.clients")),
                        list(p, "settings-devices-clients-list", rows),
                    ));
                }
            }
        }
    }

    page_with(
        p,
        "settings-devices-page",
        header_with(p, t!("rune.settings.tab.devices"), t!("rune.settings.devices.description"), Some(actions)),
        body,
        true,
    )
}
