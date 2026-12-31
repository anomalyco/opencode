//! Settings › Devices view: paired workers, clients, and older clients for the selected server,
//! with inline Pair device / Add worker flows and per-device removal confirmation.

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::PopupHost;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, BODY_MED};
use rune::{Color, El, TextStyle, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, ControlSize, TextInput};
use rune_theme_opencode::icons as ic;

use super::machine::{Event, LoadPhase, PairPhase, RemovePhase};
use super::wire::{DeviceConnection, DeviceInfo, DeviceKind, DeviceStatus};
use crate::pages::{DESCRIPTION, header_with, page_with, section, servers};
use crate::list;
use crate::host::SettingsHost;

const META: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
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

fn role_pill(p: &Pal, d: &DeviceInfo) -> El {
    match d.kind {
        DeviceKind::Worker => pill(t!("rune.settings.devices.role.worker"), p.layer2, p.text),
        DeviceKind::Legacy => pill(t!("rune.settings.devices.role.legacy"), p.layer2, p.muted),
        DeviceKind::Client => pill(t!("rune.settings.devices.role.client"), p.layer2, p.muted),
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
        .child(text(name).font(BODY_MED).color(p.text).truncate().shrink().min_w(0.0))
        .child(role_pill(p, d));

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

fn pair_panel<H: SettingsHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    let st = &s.settings_pages().devices;
    let server = s.settings_pages().server.key.clone();
    match &st.pair {
        PairPhase::Idle => None,
        PairPhase::AddingWorker { submitting, error } => {
            let srv_submit = server.clone();
            let srv_enter = server.clone();
            let input = TextInput::new(&st.worker_name)
                .placeholder("e.g. gpu-box".to_owned())
                .label(t!("rune.settings.devices.addWorker.title").to_owned())
                .text_style(META)
                .height(28.0)
                .selection_style(p.field_selection)
                .on_edit(|s: &mut H| &mut s.settings_pages_mut().devices.worker_name)
                .on_change(|s: &mut H, tx: &mut Tx| {
                    super::dispatch(s, Event::WorkerNameChanged, tx);
                })
                .on_submit(move |s: &mut H, tx: &mut Tx| {
                    super::dispatch(s, Event::SubmitAddWorker { server: srv_enter.clone() }, tx);
                })
                .build(&kit(p))
                .key("devices-worker-name-input");

            let mut body = col()
                .w_full()
                .py(14.0)
                .gap(10.0)
                .child(text(t!("rune.settings.devices.addWorker.title")).font(BODY_MED).color(p.text))
                .child(text(t!("rune.settings.devices.addWorker.description")).font(META).color(p.muted).wrap())
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(col().grow(1.0).min_w(0.0).child(input))
                        .child(
                            widgets::button(t!("rune.settings.devices.addWorker.create"), ButtonVariant::Contrast)
                                .control_size(ControlSize::Regular)
                                .disabled(*submitting)
                                .on_press(move |s: &mut H, tx: &mut Tx| {
                                    super::dispatch(
                                        s,
                                        Event::SubmitAddWorker { server: srv_submit.clone() },
                                        tx,
                                    );
                                })
                                .build(&kit(p)),
                        )
                        .child(
                            widgets::button(t!("common.cancel"), ButtonVariant::Ghost)
                                .control_size(ControlSize::Regular)
                                .on_press(|s: &mut H, tx: &mut Tx| {
                                    super::dispatch(s, Event::DismissPair, tx);
                                })
                                .build(&kit(p)),
                        ),
                );
            if let Some(msg) = error {
                body = body.child(text(msg.clone()).font(META).color(p.danger).wrap());
            }
            Some(card(p, vec![body]))
        }
        PairPhase::WorkerCode { name, code, expires_in, copied_cmd, copied_code, .. } => {
            let cmd = format!("opencode-worker join {code}");
            let mins = (*expires_in).div_ceil(60).max(1);
            let srv_cancel = server.clone();
            let body = col()
                .w_full()
                .py(14.0)
                .gap(10.0)
                .child(text(format!("Worker code for {name}")).font(BODY_MED).color(p.text))
                .child(text(format!("Run on {name}. Works once and expires in {mins} minutes.")).font(META).color(p.muted).wrap())
                .child(
                    row()
                        .w_full()
                        .px(12.0)
                        .py(10.0)
                        .radius(6.0)
                        .fill(p.layer2)
                        .gap(12.0)
                        .center_y()
                        .child(text(cmd).font(MONO_CMD).color(p.text).wrap().grow(1.0).min_w(0.0))
                        .child(
                            widgets::button(
                                if *copied_cmd { t!("common.copied") } else { t!("rune.settings.devices.copyCommand") },
                                ButtonVariant::Neutral,
                            )
                            .control_size(ControlSize::Regular)
                            .on_press(|s: &mut H, tx: &mut Tx| {
                                super::dispatch(s, Event::CopyWorkerCommand, tx);
                            })
                            .build(&kit(p)),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(text(code.clone()).font(MONO_CODE).color(p.muted).grow(1.0).min_w(0.0))
                        .child(
                            widgets::button(
                                if *copied_code { t!("common.copied") } else { t!("rune.settings.devices.copyWords") },
                                ButtonVariant::Ghost,
                            )
                            .control_size(ControlSize::Regular)
                            .on_press(|s: &mut H, tx: &mut Tx| {
                                super::dispatch(s, Event::CopyWorkerCode, tx);
                            })
                            .build(&kit(p)),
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
                        ),
                );
            Some(card(p, vec![body]))
        }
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
        PairPhase::PairCode { code, urls, expires_in, copied_words, copied_link, .. } => {
            let mins = (*expires_in).div_ceil(60).max(1);
            let preferred = urls
                .iter()
                .find(|u| !u.contains("127.0.0.1") && !u.contains("localhost") && !u.contains("[::1]"))
                .or_else(|| urls.first())
                .map(|u| format!("{}/auth/connect/{code}", u.trim_end_matches('/')));
            let srv_cancel = server.clone();
            let mut body = col()
                .w_full()
                .py(14.0)
                .gap(10.0)
                .child(text(t!("rune.settings.devices.pairCode.title")).font(BODY_MED).color(p.text))
                .child(
                    text(format!("Works once for any worker or client. Expires in {mins} minutes."))
                        .font(META)
                        .color(p.muted)
                        .wrap(),
                )
                .child(
                    row()
                        .w_full()
                        .px(12.0)
                        .py(10.0)
                        .radius(6.0)
                        .fill(p.layer2)
                        .gap(12.0)
                        .center_y()
                        .child(text(code.clone()).font(MONO_CODE).color(p.text).grow(1.0).min_w(0.0))
                        .child(
                            widgets::button(
                                if *copied_words { t!("common.copied") } else { t!("rune.settings.devices.copyWords") },
                                ButtonVariant::Neutral,
                            )
                            .control_size(ControlSize::Regular)
                            .on_press(|s: &mut H, tx: &mut Tx| {
                                super::dispatch(s, Event::CopyPairWords, tx);
                            })
                            .build(&kit(p)),
                        ),
                );
            if let Some(link) = preferred {
                let link_copy = link.clone();
                body = body.child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(text(link).font(MONO_CMD).color(p.muted).truncate().grow(1.0).min_w(0.0))
                        .child(
                            widgets::button(
                                if *copied_link { t!("common.copied") } else { t!("rune.settings.devices.copyLink") },
                                ButtonVariant::Ghost,
                            )
                            .control_size(ControlSize::Regular)
                            .on_press(move |s: &mut H, tx: &mut Tx| {
                                super::dispatch(s, Event::CopyPairLink(link_copy.clone()), tx);
                            })
                            .build(&kit(p)),
                        ),
                );
            }
            body = body.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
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
                    ),
            );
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
            .icon(&ic::REFRESH)
            .control_size(ControlSize::Regular)
            .on_press(move |s: &mut H, tx: &mut Tx| {
                super::dispatch(s, Event::RefreshRequested { server: srv_refresh.clone() }, tx);
            })
            .build(&kit(p)),
    );
    if enabled {
        actions = actions
            .child(
                widgets::button(t!("rune.settings.devices.addWorker.button"), ButtonVariant::Neutral)
                    .control_size(ControlSize::Regular)
                    .icon(&ic::PLUS)
                    .on_press(|s: &mut H, tx: &mut Tx| {
                        super::dispatch(s, Event::OpenAddWorker, tx);
                    })
                    .build(&kit(p)),
            )
            .child(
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
