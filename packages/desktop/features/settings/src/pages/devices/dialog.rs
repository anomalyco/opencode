//! Modal pairing dialog for Settings › Devices: shows the QR code and four-word code up top,
//! with a tabbed instructions switcher (`Mobile` | `Desktop` | `CLI` | `Worker`) below.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::scroller::scroller;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, DialogSize, Fit, dialog_window, sized};
use rune::{Color, Cx, El, TextStyle, Tx, col, icon, row, rule, spacer, text};
use rune_kit::{ButtonVariant, ControlSize};
use rune_theme_opencode::icons as ic;

use super::machine::{CopiedField, Event, PairCodeData, PairPhase, PairTab};
use crate::host::SettingsHost;

const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
const META: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const TAB_TXT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const STEP_LABEL: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const MONO_CODE: TextStyle = TextStyle::new(14.0, 560.0).lh(20.0).mono();
const MONO_CMD: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0).mono();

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
        .py(8.0)
        .radius(6.0)
        .fill(p.layer2)
        .gap(10.0)
        .center_y()
        .child(text(content).font(font).color(p.text).wrap_anywhere().grow(1.0).shrink().min_w(0.0))
        .child(
            widgets::button(if copied { t!("common.copied") } else { btn_label }, ButtonVariant::Neutral)
                .control_size(ControlSize::Regular)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    super::dispatch(s, Event::CopyPairField { field, text: copy_val.clone() }, tx);
                })
                .build(&kit(p)),
        )
}

fn tab_pill<H: SettingsHost + 'static>(p: &Pal, id: &'static str, label: &'static str, tab: PairTab, active: PairTab) -> El {
    let picked = tab == active;
    let edge = if picked { p.border_muted } else { Color::TRANSPARENT };
    let label_el = text(label).font(TAB_TXT).color(if picked { p.text } else { p.muted });
    let label_el = if picked { label_el } else { label_el.group_color(p.text) };
    let face = with_prefixed_key("device-pair-tab-", id, |k| row().key(k))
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

fn preferred_server_url(urls: &[String]) -> (Option<&str>, bool) {
    let reachable = urls.iter().find(|u| !is_loopback_url(u)).map(String::as_str);
    let loopback_only = !urls.is_empty() && reachable.is_none();
    (reachable.or_else(|| urls.first().map(String::as_str)), loopback_only)
}

fn link_row<H: SettingsHost + 'static>(p: &Pal, data: &PairCodeData, link: String) -> El {
    let link_copy = link.clone();
    row()
        .w_full()
        .px(10.0)
        .py(7.0)
        .radius(6.0)
        .fill(p.layer2)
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
        )
}

fn mobile_instructions<H: SettingsHost + 'static>(p: &Pal, data: &PairCodeData) -> El {
    let (base, loopback_only) = preferred_server_url(&data.urls);
    let mut out = col()
        .w_full()
        .gap(10.0)
        .child(text(t!("rune.settings.devices.pair.mobileDesc")).font(META).color(p.muted).wrap());
    if let Some(u) = base {
        out = out.child(link_row::<H>(p, data, format!("{}/auth/connect/{}", u.trim_end_matches('/'), data.code)));
    }
    if loopback_only {
        out = out.child(text(t!("rune.settings.devices.pair.loopbackNote")).font(META).color(p.muted).wrap());
    }
    out
}

fn desktop_instructions<H: SettingsHost + 'static>(p: &Pal, data: &PairCodeData) -> El {
    let (base, loopback_only) = preferred_server_url(&data.urls);
    let mut out = col()
        .w_full()
        .gap(10.0)
        .child(text(t!("rune.settings.devices.pair.desktopDesc")).font(META).color(p.muted).wrap());
    if let Some(u) = base {
        out = out.child(link_row::<H>(p, data, format!("{}/auth/connect/{}", u.trim_end_matches('/'), data.code)));
    }
    if loopback_only {
        out = out.child(text(t!("rune.settings.devices.pair.loopbackNote")).font(META).color(p.muted).wrap());
    }
    out
}

pub(super) fn cli_connect_command(urls: &[String]) -> String {
    let (base, _) = preferred_server_url(urls);
    let server_url = base.unwrap_or("http://127.0.0.1:4096").trim_end_matches('/');
    format!("OPENCODE_SERVER_PASSWORD=<token> opencode --server {server_url}")
}

fn cli_instructions<H: SettingsHost + 'static>(p: &Pal, data: &PairCodeData) -> El {
    let (base, loopback_only) = preferred_server_url(&data.urls);
    let server_url = base.unwrap_or("http://127.0.0.1:4096").trim_end_matches('/');
    let token_cmd = format!(
        "curl -fsS -H \"Accept: application/json\" \"{server_url}/auth/connect/{}\"",
        data.code
    );
    let connect_cmd = cli_connect_command(&data.urls);
    let mut out = col()
        .w_full()
        .gap(10.0)
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(text(t!("rune.settings.devices.pair.cliStep1")).font(STEP_LABEL).color(p.text))
                .child(copy_box::<H>(
                    p,
                    token_cmd,
                    MONO_CMD,
                    t!("rune.settings.devices.copyCommand"),
                    data.copied == Some(CopiedField::CliToken),
                    CopiedField::CliToken,
                )),
        )
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(text(t!("rune.settings.devices.pair.cliStep2")).font(STEP_LABEL).color(p.text))
                .child(copy_box::<H>(
                    p,
                    connect_cmd,
                    MONO_CMD,
                    t!("rune.settings.devices.copyCommand"),
                    data.copied == Some(CopiedField::CliConnect),
                    CopiedField::CliConnect,
                )),
        );
    if loopback_only {
        out = out.child(text(t!("rune.settings.devices.pair.loopbackNote")).font(META).color(p.muted).wrap());
    }
    out
}

fn worker_instructions<H: SettingsHost + 'static>(p: &Pal, data: &PairCodeData) -> El {
    let install_cmd = worker_install_command(data.version.as_deref());
    let join_cmd = if install_cmd.is_some() {
        format!("~/.local/bin/opencode-worker join {}", data.code)
    } else {
        format!("opencode-worker join {}", data.code)
    };
    let mut out = col().w_full().gap(10.0);
    if let Some(cmd) = install_cmd {
        out = out.child(
            col()
                .w_full()
                .gap(5.0)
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
            .gap(5.0)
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

fn close_dialog(s: &mut dyn SettingsHost, tx: &mut Tx) {
    let server = s.settings_pages().server.key.clone();
    super::dispatch(s, Event::CancelPair { server }, tx);
}

pub fn dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if !s.settings_open() {
        return Vec::new();
    }
    let pair = &s.settings_pages().devices.pair;
    if matches!(pair, PairPhase::Idle) {
        return Vec::new();
    }

    let subtitle = match pair {
        PairPhase::PairCode(data) => {
            let mins = data.expires_in.div_ceil(60).max(1);
            format!("Keep open until connected · expires in {mins} minutes")
        }
        PairPhase::RequestingPair { .. } => t!("rune.settings.devices.creatingCode").to_owned(),
        PairPhase::Paired { .. } | PairPhase::Ended { .. } | PairPhase::Error { .. } | PairPhase::Idle => String::new(),
    };

    let header = row()
        .key("device-pair-header")
        .w_full()
        .px(16.0)
        .pt(16.0)
        .pb(12.0)
        .items_start()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text(t!("rune.settings.devices.pair.modalTitle")).font(TITLE).color(p.text))
                .children((!subtitle.is_empty()).then(|| text(subtitle).font(META).color(p.muted))),
        )
        .child(crate::dialog_close_button::<H>(p, "device-pair-close", |s: &mut H, tx: &mut Tx| {
            close_dialog(s, tx);
        }));

    let body = match pair {
        PairPhase::Idle => return Vec::new(),
        PairPhase::RequestingPair { .. } => col()
            .w_full()
            .px(16.0)
            .py(36.0)
            .center()
            .gap(10.0)
            .child(widgets::loader().size(18.0).build(&kit(p)))
            .child(text(t!("rune.settings.devices.creatingCode")).font(META).color(p.muted)),
        PairPhase::Paired { device_name, cli_connect, copied } => {
            let label = device_name
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(t!("rune.settings.devices.unnamed"));
            let srv_again = s.settings_pages().server.key.clone();
            let mut out = col()
                .w_full()
                .px(16.0)
                .pb(16.0)
                .gap(14.0)
                .child(
                    row()
                        .w_full()
                        .pt(8.0)
                        .gap(10.0)
                        .center_y()
                        .child(icon(&ic::CHECK, 18.0).color(widgets::status_ink(p, "connected")))
                        .child(text(format!("Paired: {label}")).font(TITLE).color(p.text).wrap()),
                );
            if let Some(cmd) = cli_connect {
                out = out.child(
                    col()
                        .w_full()
                        .gap(5.0)
                        .child(text(t!("rune.settings.devices.pair.cliStep2")).font(STEP_LABEL).color(p.text))
                        .child(copy_box::<H>(
                            p,
                            cmd.clone(),
                            MONO_CMD,
                            t!("rune.settings.devices.copyCommand"),
                            *copied,
                            CopiedField::CliConnect,
                        )),
                );
            }
            out.child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(spacer())
                        .child(
                            widgets::button(t!("rune.settings.devices.pair.another"), ButtonVariant::Neutral)
                                .control_size(ControlSize::Regular)
                                .on_press(move |s: &mut H, tx: &mut Tx| {
                                    super::dispatch(s, Event::RequestPair { server: srv_again.clone() }, tx);
                                })
                                .build(&kit(p)),
                        )
                        .child(
                            widgets::button(t!("rune.settings.devices.done"), ButtonVariant::Contrast)
                                .control_size(ControlSize::Regular)
                                .on_press(|s: &mut H, tx: &mut Tx| {
                                    super::dispatch(s, Event::DismissPair, tx);
                                })
                                .build(&kit(p)),
                        ),
                )
        }
        PairPhase::Ended { reason } => {
            let srv_again = s.settings_pages().server.key.clone();
            col()
                .w_full()
                .px(16.0)
                .pb(16.0)
                .gap(14.0)
                .child(text(reason.clone()).font(META).color(p.muted).wrap())
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(spacer())
                        .child(
                            widgets::button(t!("rune.settings.devices.pair.newCode"), ButtonVariant::Contrast)
                                .control_size(ControlSize::Regular)
                                .on_press(move |s: &mut H, tx: &mut Tx| {
                                    super::dispatch(s, Event::RequestPair { server: srv_again.clone() }, tx);
                                })
                                .build(&kit(p)),
                        )
                        .child(
                            widgets::button(t!("common.close"), ButtonVariant::Ghost)
                                .control_size(ControlSize::Regular)
                                .on_press(|s: &mut H, tx: &mut Tx| {
                                    super::dispatch(s, Event::DismissPair, tx);
                                })
                                .build(&kit(p)),
                        ),
                )
        }
        PairPhase::Error { message } => col()
            .w_full()
            .px(16.0)
            .pb(16.0)
            .gap(12.0)
            .child(text(message.clone()).font(META).color(p.danger).wrap()),
        PairPhase::PairCode(data) => {
            let mut content = col().w_full().px(16.0).pb(16.0).gap(14.0);

            if let Some(owned) = data.qr.as_ref() {
                content = content.child(
                    row().w_full().center().child(
                        row()
                            .px(10.0)
                            .py(10.0)
                            .radius(10.0)
                            .fill(Color::WHITE)
                            .center()
                            .child(rune::icon(owned, 180.0).color(Color::BLACK)),
                    ),
                );
            }

            content = content
                .child(copy_box::<H>(
                    p,
                    data.code.clone(),
                    MONO_CODE,
                    t!("rune.settings.devices.copyWords"),
                    data.copied == Some(CopiedField::Words),
                    CopiedField::Words,
                ))
                .child(rule(1.0, p.border_muted))
                .child(
                    row()
                        .key("device-pair-tabs")
                        .role("tablist")
                        .focus_group()
                        .w_full()
                        .gap(6.0)
                        .child(tab_pill::<H>(
                            p,
                            "mobile",
                            t!("rune.settings.devices.pair.tabMobile"),
                            PairTab::Mobile,
                            data.tab,
                        ))
                        .child(tab_pill::<H>(
                            p,
                            "desktop",
                            t!("rune.settings.devices.pair.tabDesktop"),
                            PairTab::Desktop,
                            data.tab,
                        ))
                        .child(tab_pill::<H>(
                            p,
                            "cli",
                            t!("rune.settings.devices.pair.tabCli"),
                            PairTab::Cli,
                            data.tab,
                        ))
                        .child(tab_pill::<H>(
                            p,
                            "worker",
                            t!("rune.settings.devices.pair.tabWorker"),
                            PairTab::Worker,
                            data.tab,
                        )),
                )
                .child(match data.tab {
                    PairTab::Mobile => mobile_instructions::<H>(p, data),
                    PairTab::Desktop => desktop_instructions::<H>(p, data),
                    PairTab::Cli => cli_instructions::<H>(p, data),
                    PairTab::Worker => worker_instructions::<H>(p, data),
                });

            content
        }
    };

    let scroll_body = scroller("device-pair-scroll").hidden(
        col().w_full().shrink().min_h(0.0),
        body,
    );
    let inner = col().w_full().shrink().min_h(0.0).clip_rounded(12.0).child(header).child(scroll_body);
    let card = col()
        .key("device-pair-card")
        .role("dialog")
        .label(t!("rune.settings.devices.pair.modalTitle").to_owned())
        .radius(12.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .modal_tx(true, |s: &mut H, tx: &mut Tx| {
            close_dialog(s, tx);
        })
        .child(inner);

    let card = sized(card, DialogSize::Normal, Fit::Content, dialog_window(cx, s.zoom()));
    widgets::modal("device-pair", p, card, None)
}
