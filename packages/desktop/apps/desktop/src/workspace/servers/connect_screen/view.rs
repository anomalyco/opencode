//! View rendering for [`super`] (`packages/app/src/servers/connect/screen.tsx`, `screen.css`, and
//! `scanner.tsx`): 160 pt OpenCode wordmark, pairing link / password form, camera scan button and
//! availability hints, live QR scanner view, and selectable `opencode pair` footer pill.

use opencode_i18n::t;
use rune::{Align, Color, Cx, Direction, El, TextEdit, TextStyle, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, TextInput};

use super::camera::{CameraState, ScanError, ScanState};
use super::super::machine::{self, Error, Event, Field, Method};
use super::{CONNECT_SCREEN, Mode, ScreenEvent, dispatch_form, dispatch_screen, submit_form};
use crate::App;
use crate::palette::{Pal, kit};

fn error_words(e: &Error) -> String {
    match e {
        Error::LinkInvalid => t!("server.connect.link.invalid").to_owned(),
        Error::LinkLegacy => t!("server.connect.link.legacy").to_owned(),
        Error::AddressInvalid => t!("server.connect.address.invalid").to_owned(),
        Error::Redeem(words) => words.clone(),
        Error::Unauthorized | Error::ConnectionFailed => t!("server.connect.failed").to_owned(),
    }
}

fn scan_error_words(e: ScanError) -> &'static str {
    match e {
        ScanError::Camera => t!("server.connect.camera.error"),
        ScanError::Invalid => t!("server.connect.scan.invalid"),
        ScanError::Decode { stale: true } => "A new version is available. Reload the page to scan a QR code.",
        ScanError::Decode { stale: false } => t!("server.connect.scan.failed"),
    }
}

/// 160 pt OpenCode wordmark matching `@opencode/ui/wordmark` (`screen.css:19-23`).
fn brand_wordmark(p: &Pal) -> El {
    const RECTS: [(f32, f32, f32, f32, bool); 40] = [
        (0., 6., 24., 6., false), (0., 12., 6., 24., false), (18., 12., 6., 24., false), (6., 30., 12., 6., false), (6., 18., 12., 12., true),
        (30., 6., 24., 6., false), (30., 12., 6., 30., false), (48., 12., 6., 24., false), (36., 30., 12., 6., false), (36., 18., 12., 12., true),
        (60., 6., 24., 6., false), (60., 12., 6., 24., false), (78., 12., 6., 12., false), (66., 18., 12., 6., false), (66., 30., 18., 6., false), (66., 24., 18., 6., true),
        (90., 6., 18., 6., false), (90., 12., 6., 24., false), (108., 12., 6., 24., false), (96., 18., 12., 18., true),
        (120., 6., 24., 6., false), (120., 12., 6., 18., false), (120., 30., 24., 6., false), (126., 18., 18., 12., true),
        (150., 6., 24., 6., false), (150., 12., 6., 24., false), (168., 12., 6., 24., false), (156., 30., 12., 6., false), (156., 18., 12., 12., true),
        (180., 6., 18., 6., false), (198., 0., 6., 36., false), (180., 12., 6., 24., false), (186., 30., 12., 6., false), (186., 18., 12., 12., true),
        (210., 6., 24., 6., false), (210., 12., 6., 24., false), (228., 12., 6., 12., false), (216., 18., 12., 6., false), (216., 30., 18., 6., false), (216., 24., 18., 6., true),
    ];
    let w = 160.0_f32;
    let k = w / 234.0;
    let h = 42.0 * k;
    let stem: Color = p.text.alpha(if p.dark { 0.28 } else { 0.22 });
    let weak: Color = p.text.alpha(if p.dark { 0.12 } else { 0.08 });
    let mut logo = el().key("server-connect-brand").role("img").label("OpenCode").size(w, h).dir(Direction::Ltr);
    for (x, y, rw, rh, counter) in RECTS {
        logo = logo.child(el().absolute(x * k, y * k).size(rw * k, rh * k).fill(if counter { weak } else { stem }));
    }
    row().w_full().justify_center().mb(16.0).child(logo)
}

#[allow(deprecated)]
fn scanner_section(p: &Pal, k: &rune_kit::Kit, scan: ScanState, video_view: &rune::NativeView, danger: Color) -> El {
    // Keep the `NativeView` mounted during `Starting` so the hosted `<video>` is connected to the
    // DOM before `video.play()` runs, and unmount it on terminal camera/decoder failure.
    let mount_video = matches!(scan, ScanState::Starting | ScanState::Active { error: None | Some(ScanError::Invalid) });
    let mut frame = col()
        .key("server-connect-video")
        .size(260.0, 260.0)
        .radius(10.0)
        .border(1.0, p.border)
        .border_layout()
        .fill(p.layer1)
        .clip_rounded(10.0)
        .items_center()
        .justify_center();
    if mount_video {
        frame = frame.child(
            el().key("server-connect-video-surface")
                .w_full()
                .h_full()
                .native_view(video_view),
        );
    }
    let mut sec = col()
        .key("server-connect-scanner")
        .w_full()
        .items_center()
        .gap(16.0)
        .child(text(t!("server.connect.scan.description")).font(TextStyle::new(13.0, 440.0).lh(20.0)).color(p.muted).align(Align::Center).wrap())
        .child(frame);
    if scan == ScanState::Starting {
        sec = sec.child(
            text(t!("server.connect.camera.starting"))
                .key("server-connect-scan-status")
                .role("status")
                .font(TextStyle::new(13.0, 440.0).lh(20.0))
                .color(p.muted)
                .align(Align::Center),
        );
    }
    if let ScanState::Active { error: Some(err) } = scan {
        sec = sec.child(
            text(scan_error_words(err))
                .key("server-connect-scan-error")
                .role("alert")
                .font(TextStyle::new(13.0, 440.0).lh(20.0))
                .color(danger)
                .align(Align::Center)
                .wrap(),
        );
    }
    if let ScanState::Active { error: Some(ScanError::Decode { stale }) } = scan {
        let primary = if stale {
            crate::widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
                .size(rune_kit::ButtonSize::Large)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    if !crate::surfaces::split::reload_browser_page() {
                        dispatch_screen(s, ScreenEvent::ScanRetried, tx);
                    }
                })
                .build(k)
                .w_full()
                .min_h(44.0)
                .key("server-connect-scan-reload")
        } else {
            crate::widgets::button(t!("common.retry"), ButtonVariant::Contrast)
                .size(rune_kit::ButtonSize::Large)
                .on_press(|s: &mut App, tx: &mut Tx| dispatch_screen(s, ScreenEvent::ScanRetried, tx))
                .build(k)
                .w_full()
                .min_h(44.0)
                .key("server-connect-scan-retry")
        };
        sec = sec.child(primary);
    }
    let cancel = crate::widgets::button(t!("common.cancel"), ButtonVariant::Neutral)
        .size(rune_kit::ButtonSize::Large)
        .on_press(|s: &mut App, tx: &mut Tx| dispatch_screen(s, ScreenEvent::ScanCancelled, tx))
        .build(k)
        .w_full()
        .min_h(44.0)
        .key("server-connect-scan-cancel");
    sec.child(cancel)
}

/// Renders the full-window `ConnectServerScreen` (`packages/app/src/servers/connect/screen.tsx`).
#[allow(deprecated)]
pub fn view(s: &App, p: &Pal, _cx: &Cx<App>) -> El {
    let c = s.kernel.slots.get(&CONNECT_SCREEN);
    let Some(open) = c.session.open_ref() else {
        return el().key("connect-server-empty").w_full().h_full().fill(p.bg_base);
    };
    let state = &open.state;
    let v = machine::view(state);
    let k = &kit(p);
    let danger = session_view::palette::token(p.dark, "state-fg-danger").unwrap_or(p.danger);
    let desc = if state.method == Method::Link {
        t!("server.connect.description.pairing")
    } else {
        t!("server.connect.description")
    };
    let header = col()
        .w_full()
        .items_center()
        .gap(8.0)
        .mb(16.0)
        .child(text(t!("server.connect.title")).role("heading").level(1).font(TextStyle::new(20.0, 530.0).lh(28.0)).color(p.text).align(Align::Center).wrap())
        .child(text(desc).font(TextStyle::new(13.0, 440.0).lh(20.0)).color(p.muted).align(Align::Center).wrap());

    let mut content = col()
        .key("server-connect-content")
        .w_full()
        .max_w(360.0)
        .gap(16.0)
        .child(brand_wordmark(p))
        .child(header);

    if let Mode::Scanning(scan) = open.mode {
        content = content.child(scanner_section(p, k, scan, &open.scanner_view, danger));
    } else {
        let error_text = v.error.as_ref().map(error_words);
        let label = |words: &str| text(words.to_owned()).font(TextStyle::new(13.0, 530.0).lh(16.0)).color(p.text);
        let field = |key: &str, edit: &TextEdit, name: &str, placeholder: &str, invalid: bool, pick: fn(&mut App) -> &mut TextEdit, which: Field| {
            let mut input = TextInput::new(edit)
                .large()
                .width(None)
                .placeholder(placeholder.to_owned())
                .label(name.to_owned())
                .selection_style(p.field_selection)
                .invalid(invalid)
                .disabled(v.disabled)
                .on_edit(move |s: &mut App| pick(s))
                .on_change(move |s: &mut App, tx: &mut Tx| {
                    let value = pick(s).text.clone();
                    dispatch_form(s, Event::FieldChanged(which, value), tx);
                })
                .on_submit(|s: &mut App, tx: &mut Tx| submit_form(s, tx));
            if invalid && let Some(msg) = error_text.as_deref() {
                input = input.description(msg);
            }
            let built = input.build(k).min_h(44.0).key(key.to_owned());
            if invalid && error_text.is_some() {
                built.described_by("server-connect-error")
            } else {
                built
            }
        };

        let invalid = v.error.is_some();
        let mut form = col().key("server-connect-form").w_full().gap(20.0);
        if state.method == Method::Password {
            form = form
                .child(
                    col().w_full().gap(8.0)
                        .child(label(t!("dialog.server.add.url")))
                        .child(field("server-connect-url", &c.url, t!("dialog.server.add.url"), t!("dialog.server.add.placeholder"), invalid, |s| &mut s.kernel.slots.get_mut(&CONNECT_SCREEN).url, Field::Url)),
                )
                .child(
                    col().w_full().gap(8.0)
                        .child(label(t!("dialog.server.add.password")))
                        .child(
                            super::super::dialog::secret_field(
                                k,
                                p.field_selection,
                                &c.password,
                                t!("dialog.server.add.password"),
                                t!("dialog.server.add.passwordPlaceholder"),
                                v.disabled,
                                "server-connect-password",
                                |s| &mut s.kernel.slots.get_mut(&CONNECT_SCREEN).password,
                                |s, tx| dispatch_form(s, Event::PasswordChanged, tx),
                                submit_form,
                            )
                            .min_h(44.0),
                        )
                        .child(text(t!("server.connect.password.hint")).font(TextStyle::new(12.0, 440.0).lh(16.0)).color(p.muted).wrap()),
                );
        } else {
            form = form.child(
                col().w_full().gap(8.0)
                    .child(label(t!("server.connect.link")))
                    .child(field("server-connect-link", &c.link, t!("server.connect.link"), t!("server.connect.link.placeholder"), invalid, |s| &mut s.kernel.slots.get_mut(&CONNECT_SCREEN).link, Field::Link)),
            );
        }
        if let Some(err) = v.error.as_ref() {
            form = form.child(
                text(error_words(err))
                    .key("server-connect-error")
                    .role("alert")
                    .font(TextStyle::new(13.0, 440.0).lh(20.0))
                    .color(danger)
                    .wrap(),
            );
        }
        let has_input = if state.method == Method::Link { !state.draft.link.trim().is_empty() } else { !state.draft.url.trim().is_empty() };
        let submit_label = if v.busy { t!("dialog.server.add.checking") } else { t!("server.connect.button") };
        let submit = crate::widgets::button(submit_label, ButtonVariant::Contrast)
            .size(rune_kit::ButtonSize::Large)
            .disabled(v.disabled || !has_input)
            .on_press(|s: &mut App, tx: &mut Tx| submit_form(s, tx))
            .build(k)
            .w_full()
            .min_h(44.0)
            .key("server-connect-submit");
        content = content.child(form.child(submit));

        if state.method == Method::Link {
            let show_scan = matches!(open.camera, CameraState::Available | CameraState::Probing { .. });
            if show_scan {
                let can_scan = !v.disabled && open.camera == CameraState::Available;
                let scan_btn = crate::widgets::button(t!("server.connect.scan"), ButtonVariant::Neutral)
                    .size(rune_kit::ButtonSize::Large)
                    .disabled(!can_scan)
                    .on_press(|s: &mut App, tx: &mut Tx| dispatch_screen(s, ScreenEvent::ScanStarted, tx))
                    .build(k)
                    .w_full()
                    .min_h(44.0)
                    .key("server-connect-scan");
                content = content.child(scan_btn);
            }
            let camera_hint = match open.camera {
                CameraState::Insecure => Some(t!("server.connect.camera.native")),
                CameraState::Unavailable => Some(t!("server.connect.camera.unavailable")),
                _ => None,
            };
            if let Some(hint) = camera_hint {
                content = content.child(
                    text(hint)
                        .key("server-connect-camera-hint")
                        .font(TextStyle::new(13.0, 440.0).lh(20.0))
                        .color(p.muted)
                        .align(Align::Center)
                        .wrap(),
                );
            }
        }

        let (prompt, other, next) = match state.method {
            Method::Link => (t!("server.connect.password.prompt"), t!("server.connect.password.use"), Method::Password),
            Method::Password => (t!("server.connect.link.prompt"), t!("server.connect.link.use"), Method::Link),
        };
        let switch = crate::widgets::button(other, ButtonVariant::GhostMuted)
            .disabled(v.disabled)
            .on_press(move |s: &mut App, tx: &mut Tx| dispatch_form(s, Event::MethodChanged(next), tx))
            .build(k)
            .key("server-connect-method-btn");
        let method_row = row()
            .key("server-connect-method")
            .w_full()
            .min_h(28.0)
            .gap(4.0)
            .center_y()
            .justify_center()
            .wrap()
            .child(text(prompt).font(TextStyle::new(13.0, 440.0).lh(20.0)).color(p.faint))
            .child(switch);
        content = content.child(method_row);

        if state.method == Method::Link {
            // `packages/app/src/servers/connect/screen.css:106` (`code { user-select: all }`).
            let code_pill = row()
                .dir(Direction::Ltr)
                .px(16.0)
                .py(8.0)
                .radius(6.0)
                .border(1.0, p.border)
                .border_layout()
                .fill(p.layer1)
                .child(text("opencode pair").font(TextStyle::new(13.0, 440.0).mono().lh(20.0)).color(p.text).selectable(true));
            let footer = col()
                .key("server-connect-footer")
                .w_full()
                .mt(16.0)
                .items_center()
                .gap(12.0)
                .child(text(t!("server.connect.pair.link")).font(TextStyle::new(13.0, 440.0).lh(20.0)).color(p.muted).align(Align::Center).wrap())
                .child(code_pill);
            content = content.child(footer);
        }
    }

    col()
        .key("connect-server")
        .role("main")
        .label(t!("server.connect.title"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(p.bg_base)
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .items_center()
        .justify_center()
        .pt(48.0)
        .pb(32.0)
        .px(24.0)
        .child(content)
}