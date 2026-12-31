//! Sign-in steps: API key entry, OAuth code entry, browser OAuth wait (with optional redirect
//! URL paste), and server-side command execution output.

use opencode_ui::focus::FocusExt;
use rune::{Cursor, El, Link, LinkPaint, Span, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Button, ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::{Pal, kit};

use super::{current, input, open_url, provider_id, step_text};
use crate::dialog::{CopiedKind, Event};
use crate::machine::{self as conn, Event as Input, State as Conn};
use crate::ui::{self, BODY, BODY_MED, LABEL};
use crate::{AuthHost, ConnectHost};

const MONO: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(18.0);
/// Device code digit, sized for the 50 pt tiles inside `DialogSize::Tall` (480 pt).
const CODE_DIGIT: TextStyle = TextStyle::new(22.0, 530.0).mono().lh(28.0);
/// The older field's value in code type, and its label (`text-field.css`).
const FIELD: TextStyle = TextStyle::new(14.0, 440.0).mono().lh(21.0);
const FIELD_LABEL: TextStyle = TextStyle::new(13.0, 530.0).lh(18.0);

/// The entry error under the API key or code field.
fn entry_error(c: &Conn, code: bool) -> Option<String> {
    match c {
        Conn::Entering(_, _, Some(conn::EntryError::Rejected(m))) => Some(m.to_string()),
        Conn::Entering(_, _, Some(conn::EntryError::Required)) => Some(
            if code {
                opencode_i18n::t!("provider.connect.oauth.code.required")
            } else {
                opencode_i18n::t!("provider.connect.apiKey.required")
            }
            .into(),
        ),
        _ => None,
    }
}

fn submit_entry(host: &mut dyn ConnectHost, tx: &mut Tx) {
    let value = host.connect().dialog().map_or(String::new(), |o| o.entry.text.clone());
    input(host, Input::EntrySubmitted(value), tx);
}

fn submit_redirect(host: &mut dyn ConnectHost, tx: &mut Tx) {
    let value = host.connect().dialog().map_or(String::new(), |o| o.entry.text.clone());
    input(host, Input::PasteSubmit(value), tx);
}

fn toggle_paste(host: &mut dyn ConnectHost, locked: bool, shown: bool, tx: &mut Tx) {
    if locked {
        return;
    }
    input(host, Input::PasteToggle(!shown), tx);
    if let Some(o) = host.connect_mut().dialog_mut() {
        o.entry.focused = !shown;
    }
}

/// The code to check or enter in the browser, plus whether `auth.url` already prefills it via
/// `user_code=`. Falls back to the single token after the last `:` in `instructions`, ignoring
/// URLs (`//...`) and prose containing whitespace.
fn confirmation_code(c: &Conn) -> Option<(String, bool)> {
    let auth = conn::authorization(c)?;
    let prefilled = auth
        .url
        .split_once('?')
        .and_then(|(_, q)| q.split('#').next())
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("user_code=")))
        .map(|v| v.replace("%2D", "-").replace('+', " "))
        .filter(|v| !v.trim().is_empty());
    if let Some(code) = prefilled {
        return Some((code, true));
    }
    let (_, tail) = auth.instructions.rsplit_once(':')?;
    let code = tail.trim();
    if code.is_empty() || code.starts_with("//") || code.chars().any(char::is_whitespace) {
        return None;
    }
    Some((code.to_owned(), false))
}

fn is_tile_code(code: &str) -> bool {
    (1..=12).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `WaitingButton` (`step-actions.tsx`): the loading button with a 16 pt Soft Radar in
/// `icon_muted` before its words, 6 in from the left (`!ps-1.5`), 6 apart.
pub(super) fn wait_button(p: &Pal, title: &str) -> El {
    let label = title.to_owned();
    let spinner = opencode_ui::style::activity_ring_sized(p, 16.0);
    ui::button(title.to_owned(), ButtonVariant::Loading)
        .label_with(move |font, ink| {
            row().gap(6.0).center_y().child(spinner).child(text(label).key("label").font(font.features("\"tnum\"")).color(ink))
        })
        .disabled(true)
        .build(&kit(p))
        .pl(6.0)
        .key("connect-waiting")
        .role("status")
        .busy(true)
}

fn open_browser<H: ConnectHost + 'static>(p: &Pal) -> El {
    ui::button(opencode_i18n::t!("provider.connect.oauth.openBrowser"), ButtonVariant::Ghost)
        .on_press(|s: &mut H, tx: &mut Tx| input(s, Input::BrowserOpen, tx))
        .build(&kit(p))
        .key("connect-open-browser")
}

#[inline(never)]
fn copy_button_face(p: &Pal) -> El {
    el().key("copy").role("button").label_static(opencode_i18n::t!("ui.message.copy"))
        .size(24.0, 24.0).mt(4.0).radius(6.0).center().hover(p.hover).press(p.pressed)
        .child(icon(&ic::COPY, 16.0).color(p.v1_text_weak))
}

/// The older `TextField` read-only and copyable, in code type (`components/text-field.css` with
/// `font-mono`): an `input-base` box in a 1 px `border-base` border that takes its room, the
/// value 12 pt in, Copy at its end; its visible `label` above (when shown), `aria_label` for
/// screen readers when no visible label is shown, and optional `description` below.
pub(super) fn copy_field<H: ConnectHost + 'static>(
    p: &Pal, key: &str, label: Option<&str>, aria_label: Option<&str>, description: Option<&str>, value: String,
) -> El {
    let copy = value.clone();
    let copy_btn = copy_button_face(p).on_press(move |s: &mut H, tx: &mut Tx| {
        tx.copy(copy.clone());
        s.toast_succeed(opencode_i18n::t!("common.copied").into(), copy.clone());
    });
    build_copy_field_layout(p, key, label, aria_label.or(label), description, value, copy_btn)
}

#[inline(never)]
fn build_copy_field_layout(
    p: &Pal,
    key: &str,
    label: Option<&str>,
    aria_label: Option<&str>,
    description: Option<&str>,
    value: String,
    copy_btn: El,
) -> El {
    let weak = p.v1_text_weak;
    let fill = if p.theme == 0 {
        rune::color::hex(if p.dark { "#151515" } else { "#f8f8f8" }).unwrap_or(p.layer1)
    } else {
        p.layer1
    };
    let wrapper = row()
        .key(key.to_owned())
        .role("textbox")
        .label(aria_label.unwrap_or_default().to_owned())
        .w_full()
        .pr(4.0)
        .radius(6.0)
        .fill(fill)
        .border(1.0, p.border)
        .border_layout()
        // A value wider than the box runs past its end, clipped, as an input's does.
        .child(
            row()
                .h(32.0)
                .px(12.0)
                .py(2.0)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .center_y()
                .clip_x()
                .child(text(value).font(FIELD).color(p.standard.text).selectable(true).selection_style(p.field_selection)),
        )
        .child(copy_btn);
    col()
        .w_full()
        .gap(8.0)
        .children(label.map(|l| text(l.to_owned()).font(FIELD_LABEL).color(weak)))
        .child(wrapper)
        .children(description.map(|d| text(d.to_owned()).font(BODY).color(p.muted).wrap()))
}

/// A labelled entry field, its error and Continue (`ApiAuthView`, `ConsoleKeyView`, `OAuthCodeView`).
#[allow(clippy::too_many_arguments)]
fn entry_form<H: ConnectHost + 'static>(
    s: &H,
    p: &Pal,
    label: String,
    placeholder: &str,
    error: Option<String>,
    submitting: bool,
    secure: bool,
    console: bool,
    leading_action: Option<El>,
) -> El {
    let Some(open) = s.connect().dialog() else { return col() };
    let field = TextInput::new(&open.entry)
        .large()
        .spellcheck(false)
        .disabled(submitting)
        .placeholder(placeholder)
        .label(label.clone())
        .width(None)
        .selection_style(p.field_selection)
        .invalid(error.is_some())
        .on_edit_opt(|s: &mut H| s.connect_mut().entry_mut())
        .on_submit(|s: &mut H, tx: &mut Tx| submit_entry(s, tx));
    let field = if secure { field.secure() } else { field };
    let field = if let Some(message) = &error { field.description(message) } else { field };
    let mut field = field.build(&kit(p)).key("connect-entry");
    if error.is_some() {
        field = field.described_by("connect-entry-error");
    }
    let mut cont = ui::button(opencode_i18n::t!("common.continue"), ButtonVariant::Submit)
        .disabled(submitting)
        .on_press(|s: &mut H, tx: &mut Tx| submit_entry(s, tx))
        .build(&kit(p))
        .key("connect-submit")
        .busy(submitting);
    if console {
        cont = cont.px(12.0);
    }
    build_entry_form_layout(p, label, field, error, leading_action, cont)
}

#[inline(never)]
fn build_entry_form_layout(p: &Pal, label: String, field: El, error: Option<String>, leading_action: Option<El>, cont: El) -> El {
    let mut form = col()
        .key("connect-entry-form")
        .w_full()
        .gap(20.0)
        .child(col().w_full().gap(8.0).child(text(label).font(LABEL).color(p.text)).child(field));
    if let Some(e) = error {
        form = form.child(text(e).key("connect-entry-error").role("alert").font(BODY).color(p.danger).mt(-16.0));
    }
    form.child(row().w_full().center_y().gap(8.0).child(spacer()).children(leading_action).child(cont))
}

#[inline(never)]
fn key_step_frame(p: &Pal, name: &str, form: El) -> El {
    col().key("connect-key").px(8.0).gap(20.0)
        .child(step_text(p, opencode_i18n::t!("provider.connect.apiKey.description", provider = name)))
        .child(form)
}

pub(super) fn key<H: ConnectHost + 'static>(s: &H, p: &Pal) -> El {
    let c = current(s);
    let name = crate::provider_name(s, &provider_id(s));
    let form = entry_form(
        s, p, opencode_i18n::t!("provider.connect.apiKey.label", provider = name),
        opencode_i18n::t!("provider.connect.apiKey.placeholder"), entry_error(c, false), conn::submitting(c), true, false, None,
    );
    key_step_frame(p, &name, form)
}

#[inline(never)]
fn console_link_face(p: &Pal) -> El {
    row().key("console-open-console").role("link").label_static(opencode_i18n::t!("provider.connect.console.key.console"))
        .gap(2.0).center_y().radius(4.0).hover_group().focus_inset(p)
        .child(text(opencode_i18n::t!("provider.connect.console.key.console")).font(BODY_MED).color(p.text).group_color(p.muted))
        .child(icon(&ic::ARROW_UP_RIGHT, 14.0).color(p.icon_muted))
}

#[inline(never)]
fn console_key_frame(p: &Pal, console_link: El, form: El) -> El {
    let about = col().w_full().gap(4.0).items_start()
        .child(step_text(p, opencode_i18n::t!("provider.connect.console.serviceKeyDescription").into()))
        .child(console_link);
    col().key("connect-console-key").px(8.0).gap(20.0).pb(4.0).child(about).child(form)
}

/// OpenCode API key step (`ConsoleKeyView` in `packages/app/src/providers/connect/dialog.tsx:1025-1071`,
/// `opencode#66850`): links to OpenCode Console and offers a ghost button back to account sign-in.
pub(super) fn console_key<H: ConnectHost + 'static>(s: &H, p: &Pal, sign_in: Option<usize>) -> El {
    let c = current(s);
    let submitting = conn::submitting(c);
    let console_link = console_link_face(p).on_press(|s: &mut H, tx: &mut Tx| { let _ = s.open_external(super::CONSOLE_KEY_URL, tx); });
    let sign_in_btn = sign_in.map(|idx| {
        ui::button(opencode_i18n::t!("provider.connect.console.key.signIn"), ButtonVariant::Ghost)
            .disabled(submitting)
            .on_press(move |s: &mut H, tx: &mut Tx| input(s, Input::MethodSelected(idx), tx))
            .build(&kit(p))
            .key("console-sign-in")
    });
    let form = entry_form(
        s, p, opencode_i18n::t!("provider.connect.console.key.label").into(),
        opencode_i18n::t!("provider.connect.apiKey.placeholder"), entry_error(c, false), submitting, true, true, sign_in_btn,
    );
    console_key_frame(p, console_link, form)
}

/// Replaces every `http(s)://...` URL in a provider sign-in notice with `more`, keeping all text
/// before, between, and after links (`SignInNotice` in `packages/app/src/providers/connect/dialog.tsx`).
fn format_notice<'a>(raw: &'a str, more: &str) -> (String, Vec<(std::ops::Range<usize>, &'a str)>) {
    let mut full = String::new();
    let mut links = Vec::new();
    let mut emitted = 0;
    let mut offset = 0;
    while let Some(rest) = raw.get(offset..) {
        let found = match (rest.find("https://"), rest.find("http://")) {
            (Some(a), Some(b)) if a < b => Some((a, 8)),
            (Some(_), Some(b)) => Some((b, 7)),
            (Some(a), None) => Some((a, 8)),
            (None, Some(b)) => Some((b, 7)),
            (None, None) => None,
        };
        let Some((rel, scheme)) = found else { break };
        let start = offset + rel;
        let after = start + scheme;
        let tail = &raw[after..];
        let end = tail.find(char::is_whitespace).map_or(raw.len(), |i| after + i);
        if end > after {
            if links.is_empty() {
                full.reserve(raw.len());
            }
            full.push_str(&raw[emitted..start]);
            let link_start = full.len();
            full.push_str(more);
            links.push((link_start..full.len(), &raw[start..end]));
            emitted = end;
            offset = end;
        } else {
            offset = after;
        }
    }
    if links.is_empty() {
        return (raw.to_owned(), links);
    }
    full.push_str(&raw[emitted..]);
    (full, links)
}

#[inline(never)]
fn auth_notice_face(c: &Conn, p: &Pal) -> Option<(El, bool)> {
    let notice = conn::authorization(c)?.notice.as_deref().filter(|n| !n.is_empty())?;
    let more = opencode_i18n::t!("common.learnMore");
    let (full, links) = format_notice(notice, more);
    if links.is_empty() {
        return Some((step_text(p, full).key("connect-notice"), false));
    }
    let hover = LinkPaint::new().color(p.text).underline(p.text);
    let spans: Vec<Span> = links.iter().map(|(r, _)| Span::new(r.start, r.end).underline(p.muted)).collect();
    let mut t = step_text(p, full).key("connect-notice").spans(spans);
    for (range, href) in links {
        t = t.link(Link::new(range, href).role("link").label(more).hover(hover));
    }
    // Plain `ExternalLink` (`packages/ui/src/styles/base.css:84` gives `a` `cursor: default`).
    Some((t.link_cursor(Cursor::Default), true))
}

/// Renders a provider's sign-in notice as one muted paragraph, turning each `http(s)://...` URL
/// into an underlined "Learn more" external link (`SignInNotice` in `providers/connect/dialog.tsx`).
fn auth_notice<H: ConnectHost + 'static>(c: &Conn, p: &Pal) -> Option<El> {
    let (el, has_links) = auth_notice_face(c, p)?;
    Some(if has_links { el.on_link(|s: &mut H, url: &str, tx: &mut Tx| open_url(s, url, tx)) } else { el })
}

#[inline(never)]
fn code_step_frame(p: &Pal, name: &str, notice: Option<El>, form: El) -> El {
    col().key("connect-code").px(8.0).gap(20.0)
        .child(step_text(p, opencode_i18n::t!("provider.connect.oauth.code.description", provider = name)))
        .children(notice)
        .child(form)
}

pub(super) fn code<H: ConnectHost + 'static>(s: &H, p: &Pal) -> El {
    let c = current(s);
    let name = crate::provider_name(s, &provider_id(s));
    let method = conn::method(c).map(|m| m.title()).unwrap_or_default();
    let browser_btn = matches!(conn::signin(c), Some(conn::Signin::Code { .. })).then(|| open_browser::<H>(p));
    let form = entry_form(
        s, p, opencode_i18n::t!("provider.connect.oauth.code.label", method = method),
        opencode_i18n::t!("provider.connect.oauth.code.placeholder"), entry_error(c, true), conn::submitting(c), false, false, browser_btn,
    );
    code_step_frame(p, &name, auth_notice::<H>(c, p), form)
}

#[inline(never)]
fn paste_toggle_face(p: &Pal, shown: bool) -> El {
    let toggle = opencode_i18n::t!("provider.connect.oauth.paste.toggle");
    row().key("connect-paste-toggle").role("button").label_static(toggle).expanded(shown)
        .h(48.0).gap(6.0).center_y().radius(6.0).focus_inset(p)
        .child(icon(if shown { &ic::CHEVRON_DOWN } else { &ic::CHEVRON_RIGHT }, 14.0).mirror_in_rtl().color(p.icon_muted))
        .child(text(toggle).font(BODY).color(p.text))
}

#[inline(never)]
fn paste_block_frame(p: &Pal, toggle: El, expanded: Option<(El, Option<&str>)>) -> El {
    // Top hairline only; the footer directly below draws the closing hairline.
    let mut block = col().w_full().child(rune::hairline(p.border).w_full()).child(toggle);
    if let Some((field, message)) = expanded {
        let label = opencode_i18n::t!("ui.redirectPaste.label");
        let mut expanded_body = col().w_full().gap(16.0).pb(16.0)
            .child(step_text(p, opencode_i18n::t!("provider.connect.oauth.paste.description").into()).mt(-8.0))
            .child(col().w_full().gap(8.0).child(text(label).font(LABEL).color(p.text)).child(field.key("connect-redirect")));
        if let Some(msg) = message {
            expanded_body = expanded_body.child(
                text(msg.to_owned())
                    .key("connect-redirect-error")
                    .role("alert")
                    .font(BODY)
                    .color(p.danger)
                    .wrap(),
            );
        }
        block = block.child(expanded_body);
    }
    block
}

#[inline(never)]
fn copy_code_button_face(p: &Pal, copied: bool) -> El {
    let label = if copied { opencode_i18n::t!("common.copied") } else { opencode_i18n::t!("ui.tool.execute.copyCode") };
    let (glyph, color) = if copied { (&ic::CHECK, p.success) } else { (&ic::COPY, p.icon_muted) };
    el().key("connect-copy-code").role("button").label_static(label).help(label)
        .size(24.0, 24.0).mr(-4.0).radius(6.0).center().hover(p.hover).press(p.pressed).focus_inset(p)
        .child(icon(glyph, 14.0).color(color))
}

#[inline(never)]
fn device_code_tiles(p: &Pal, code: &str, copy_btn: El) -> El {
    let mut digits = row().dir(rune::Direction::Ltr).role("group").w_full().gap(6.0);
    for ch in code.chars() {
        digits = digits.child(if ch == '-' {
            row().h(50.0).mx(2.0).center_y().child(text("-").font(CODE_DIGIT).color(p.faint))
        } else {
            row().h(50.0).grow(1.0).shrink().min_w(0.0).center().radius(6.0)
                .border(1.0, p.border).fill(p.layer2)
                .child(text(ch.to_string()).font(CODE_DIGIT).color(p.text))
        });
    }
    let header = row().w_full().center_y()
        .child(text(opencode_i18n::t!("provider.connect.console.deviceCode")).font(LABEL).color(p.text))
        .child(spacer())
        .child(copy_btn);
    col().w_full().gap(6.0).child(header)
        .child(digits.label(opencode_i18n::t!("provider.connect.console.deviceCode.label", code = code)))
}

fn copy_link(host: &mut dyn ConnectHost, tx: &mut Tx) {
    let Some((session, auth)) = host.connect().dialog().and_then(|o| {
        let auth = o.dialog.provider.as_ref().and_then(|p| p.step.connect()).and_then(conn::authorization).cloned()?;
        (!auth.url.trim().is_empty()).then_some((o.dialog.session, auth))
    }) else {
        return;
    };
    tx.copy(auth.url);
    tx.instant();
    crate::connect_event(host, Event::Copied { session, attempt_id: auth.attempt, kind: CopiedKind::Link }, tx);
}

fn copy_code(host: &mut dyn ConnectHost, code: &str, tx: &mut Tx) {
    let Some((session, attempt_id)) = host.connect().dialog().and_then(|o| {
        let auth = o.dialog.provider.as_ref().and_then(|p| p.step.connect()).and_then(conn::authorization)?;
        Some((o.dialog.session, auth.attempt.clone()))
    }) else {
        return;
    };
    tx.copy(code.to_owned());
    tx.instant();
    crate::connect_event(host, Event::Copied { session, attempt_id, kind: CopiedKind::Code }, tx);
}

struct BrowserStepSlots {
    lead: &'static str,
    waiting: &'static str,
    notice: Option<El>,
    confirmation: Option<El>,
    copy_failed: bool,
    paste_block: Option<El>,
    copy_btn: Option<El>,
    open_btn: Option<El>,
    submit_btn: Option<El>,
}

#[inline(never)]
fn browser_step_frame(p: &Pal, slots: BrowserStepSlots) -> El {
    // Keep status and buttons on one line when they fit, and wrap buttons right-aligned below the
    // status (and wrap the buttons themselves) in longer locales instead of overlapping or clipping.
    let status = ui::status_row(p, "connect-waiting", slots.waiting).busy(true).grow(1.0);
    let has_buttons = slots.copy_btn.is_some() || slots.open_btn.is_some() || slots.submit_btn.is_some();
    let buttons = has_buttons.then(|| {
        row()
            .shrink()
            .min_w(0.0)
            .flex_wrap()
            .justify_end()
            .center_y()
            .gap(6.0)
            .children(slots.copy_btn)
            .children(slots.open_btn)
            .children(slots.submit_btn)
    });
    let actions = row()
        .key("connect-browser-actions")
        .w_full()
        .flex_wrap()
        .gaps(8.0, 12.0)
        .center_y()
        .justify_end()
        .child(status)
        .children(buttons);
    let footer = col().w_full().gap(12.0).child(rune::hairline(p.border).w_full()).child(actions);
    let bottom = match slots.paste_block {
        Some(paste) => col().w_full().child(paste).child(footer),
        None => footer,
    };
    let mut e = col().key("connect-browser").px(8.0).pt(2.0).gap(18.0)
        .child(step_text(p, slots.lead.into()))
        .children(slots.notice)
        .children(slots.confirmation);
    if slots.copy_failed {
        e = e.child(text(opencode_i18n::t!("provider.connect.console.copyFailed")).role("alert").font(BODY).color(p.muted));
    }
    e.child(bottom)
}

trait BrowserStepOps {
    fn auth_notice(&self, c: &Conn, p: &Pal) -> Option<El>;
    fn confirmation_field(&self, p: &Pal, code: String) -> El;
    fn wire_copy_code(&self, el: El, code: String) -> El;
    fn wire_copy_link(&self, btn: Button) -> Button;
    fn wire_open_browser(&self, btn: Button) -> Button;
    fn wire_paste_toggle(&self, el: El, locked: bool, shown: bool) -> El;
    fn wire_paste_input(&self, field: TextInput) -> TextInput;
    fn wire_submit_btn(&self, btn: Button) -> Button;
}

const _: Option<&dyn BrowserStepOps> = None;

impl<H: ConnectHost + 'static> BrowserStepOps for H {
    fn auth_notice(&self, c: &Conn, p: &Pal) -> Option<El> {
        auth_notice::<H>(c, p)
    }

    fn confirmation_field(&self, p: &Pal, code: String) -> El {
        copy_field::<H>(p, "connect-confirmation", Some(opencode_i18n::t!("provider.connect.oauth.auto.confirmationCode")), None, None, code)
    }

    fn wire_copy_code(&self, el: El, code: String) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| copy_code(s, &code, tx))
    }

    fn wire_copy_link(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H, tx: &mut Tx| copy_link(s, tx))
    }

    fn wire_open_browser(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H, tx: &mut Tx| input(s, Input::BrowserOpen, tx))
    }

    fn wire_paste_toggle(&self, el: El, locked: bool, shown: bool) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| toggle_paste(s, locked, shown, tx))
    }

    fn wire_paste_input(&self, field: TextInput) -> TextInput {
        field
            .on_edit_opt(|s: &mut H| s.connect_mut().entry_mut())
            .on_change(|s: &mut H, tx: &mut Tx| input(s, Input::PasteEdited, tx))
            .on_submit(|s: &mut H, tx: &mut Tx| submit_redirect(s, tx))
    }

    fn wire_submit_btn(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H, tx: &mut Tx| submit_redirect(s, tx))
    }
}

pub(super) fn browser<H: ConnectHost + 'static>(s: &H, p: &Pal, copied: Option<CopiedKind>) -> El {
    browser_inner(s, p, copied, s)
}

#[inline(never)]
fn browser_inner(s: &dyn ConnectHost, p: &Pal, copied: Option<CopiedKind>, ops: &dyn BrowserStepOps) -> El {
    let Some(open) = s.connect().dialog() else { return col() };
    let c = current(s);
    let has_url = conn::authorization(c).is_some_and(|a| !a.url.trim().is_empty());
    let notice = ops.auth_notice(c, p);
    let code = confirmation_code(c);
    let code_kind = code.as_ref().map(|(_, prefilled)| *prefilled);
    let confirmation = code.map(|(value, _)| {
        if is_tile_code(&value) {
            let btn = ops.wire_copy_code(copy_code_button_face(p, copied == Some(CopiedKind::Code)), value.clone());
            device_code_tiles(p, &value, btn)
        } else {
            ops.confirmation_field(p, value)
        }
    });
    let mut failed_flag = false;
    let mut paste_block = None;
    let mut submit_btn = None;
    if let Some(conn::Signin::Browser { failed, paste, .. }) = conn::signin(c) {
        failed_flag = *failed;
        if *paste != conn::Paste::Unsupported && matches!(c, Conn::Waiting(..)) {
            let (shown, locked, err) = match paste {
                conn::Paste::Editing { open: expanded, error } => (expanded.unwrap_or(matches!(open.auth_host, AuthHost::Remote(_))), false, error.as_ref()),
                _ => (true, true, None),
            };
            let toggle = ops.wire_paste_toggle(paste_toggle_face(p, shown), locked, shown);
            let expanded = shown.then(|| {
                let label = opencode_i18n::t!("ui.redirectPaste.label");
                let message = err.map(|e| match e {
                    conn::EntryError::Required => opencode_i18n::t!("ui.redirectPaste.required"),
                    conn::EntryError::Rejected(m) => m,
                });
                let field = ops.wire_paste_input(
                    TextInput::new(&open.entry)
                        .large().width(None).label(label).placeholder(opencode_i18n::t!("ui.redirectPaste.placeholder"))
                        .spellcheck(false).disabled(locked).selection_style(p.field_selection).invalid(err.is_some()),
                );
                let field = if let Some(msg) = message { field.description(msg) } else { field };
                let mut built = field.build(&kit(p));
                if err.is_some() {
                    built = built.described_by("connect-redirect-error");
                }
                (built, message)
            });
            paste_block = Some(paste_block_frame(p, toggle, expanded));
            if shown && !open.entry.text.trim().is_empty() && *paste != conn::Paste::Accepted {
                submit_btn = Some(
                    ops.wire_submit_btn(ui::button(opencode_i18n::t!("common.continue"), ButtonVariant::Submit).disabled(locked))
                        .build(&kit(p))
                        .key("connect-paste-submit")
                        .busy(locked),
                );
            }
        }
    }
    let has_submit = submit_btn.is_some();
    let copy_btn = (has_url && !has_submit).then(|| {
        let label = if copied == Some(CopiedKind::Link) { opencode_i18n::t!("common.copied") } else { opencode_i18n::t!("ui.textField.copyLink") };
        let variant = if failed_flag { ButtonVariant::Ghost } else { ButtonVariant::GhostMuted };
        ops.wire_copy_link(ui::button(label, variant)).build(&kit(p)).key("connect-copy-link")
    });
    let open_btn = has_url.then(|| {
        let (label, variant) = if has_submit {
            (opencode_i18n::t!("provider.connect.oauth.openBrowser"), ButtonVariant::Ghost)
        } else if failed_flag {
            (opencode_i18n::t!("provider.connect.oauth.openBrowser"), ButtonVariant::Submit)
        } else {
            (opencode_i18n::t!("provider.connect.console.openBrowserAgain"), ButtonVariant::Neutral)
        };
        ops.wire_open_browser(ui::button(label, variant)).build(&kit(p)).key("connect-open-browser")
    });
    let lead = match (code_kind, failed_flag) {
        (Some(true), false) => opencode_i18n::t!("rune.connect.browser.confirm"),
        (Some(true), true) => opencode_i18n::t!("rune.connect.browser.confirmManual"),
        (Some(false), false) => opencode_i18n::t!("rune.connect.browser.enter"),
        (Some(false), true) => opencode_i18n::t!("rune.connect.browser.enterManual"),
        (None, false) => opencode_i18n::t!("rune.connect.browser.finish"),
        (None, true) => opencode_i18n::t!("rune.connect.browser.finishManual"),
    };
    let waiting = if has_url || code_kind.is_some() {
        opencode_i18n::t!("provider.connect.console.waiting")
    } else {
        opencode_i18n::t!("provider.connect.console.openingBrowser")
    };
    browser_step_frame(p, BrowserStepSlots {
        lead, waiting, notice, confirmation, copy_failed: copied == Some(CopiedKind::LinkFailed),
        paste_block, copy_btn, open_btn, submit_btn,
    })
}

#[inline(never)]
fn command_output_parts(p: &Pal, output: String) -> (El, El) {
    // `max-h-60 overflow-auto`: a plain box's bar (`providers/connect/dialog.tsx:751`).
    let viewport = col().w_full().max_h(240.0).px(12.0).py(8.0).radius(6.0).fill(p.layer3);
    let content = text(output).font(MONO).color(p.text).wrap().selectable(true);
    (viewport, content)
}

#[inline(never)]
fn command_step_frame(p: &Pal, output_el: Option<El>) -> El {
    col().key("connect-command").px(8.0).gap(16.0)
        .children(output_el)
        .child(row().w_full().child(spacer()).child(wait_button(p, opencode_i18n::t!("provider.connect.command.waiting"))))
}

pub(super) fn command<H: ConnectHost + 'static>(s: &H, p: &Pal) -> El {
    let output = match current(s) {
        Conn::Waiting(_, conn::Signin::Command { output, .. }) => output.trim().to_owned(),
        _ => String::new(),
    };
    let output_el = (!output.is_empty()).then(|| {
        let (viewport, content) = command_output_parts(p, output);
        opencode_ui::scroller::scroller("connect-command-output").stick_bottom().build::<H>(p, viewport, content)
    });
    command_step_frame(p, output_el)
}
