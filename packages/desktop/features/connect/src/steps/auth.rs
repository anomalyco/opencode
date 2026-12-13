//! Sign-in steps: API key entry, OAuth code entry, browser OAuth wait (with optional redirect
//! URL paste), and server-side command execution output.

use opencode_ui::focus::FocusExt;
use rune::{Cursor, El, Link, LinkPaint, Span, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::{Pal, kit};

use super::{current, input, open_url, provider_id, step_text};
use crate::machine::{self as conn, Event as Input, State as Conn};
use crate::ui::{self, BODY, BODY_MED, LABEL};
use crate::{AuthHost, ConnectHost};

const MONO: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(18.0);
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

/// The code to check against the browser: the URL's `user_code`, or the device code after a colon
/// (`providers/connect/dialog.tsx:518-525`: prose instructions without `:` are not a code).
pub(super) fn confirmation_code(c: &Conn) -> Option<String> {
    let auth = conn::authorization(c)?;
    let user = auth
        .url
        .split(['?', '&'])
        .find_map(|kv| kv.strip_prefix("user_code="))
        .map(|v| v.replace("%2D", "-").replace('+', " "));
    user.or_else(|| {
        let i = auth.instructions.as_str();
        i.contains(':').then(|| i.rsplit(':').next().unwrap_or_default().trim().to_owned()).filter(|s| !s.is_empty())
    })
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

/// The older `TextField` read-only and copyable, in code type (`components/text-field.css` with
/// `font-mono`): an `input-base` box in a 1 px `border-base` border that takes its room, the
/// value 12 pt in, Copy at its end; its visible `label` above (when shown), `aria_label` for
/// screen readers when no visible label is shown, and optional `description` below.
pub(super) fn copy_field<H: ConnectHost + 'static>(
    p: &Pal,
    key: &str,
    label: Option<&str>,
    aria_label: Option<&str>,
    description: Option<&str>,
    value: String,
) -> El {
    let weak = p.v1_text_weak;
    let copy = value.clone();
    let copy_btn = el()
        .key("copy")
        .role("button")
        .label_static(opencode_i18n::t!("ui.message.copy"))
        .size(24.0, 24.0)
        .mt(4.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |s: &mut H, tx: &mut Tx| {
            tx.copy(copy.clone());
            s.toast_succeed(opencode_i18n::t!("common.copied").into(), copy.clone());
        })
        .child(icon(&ic::COPY, 16.0).color(weak));
    build_copy_field_layout(p, key, label, aria_label.or(label), description, value, copy_btn)
}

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
    let field = field.build(&kit(p)).key("connect-entry");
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

pub(super) fn key<H: ConnectHost + 'static>(s: &H, p: &Pal) -> El {
    let c = current(s);
    let name = crate::provider_name(s, &provider_id(s));
    col()
        .key("connect-key")
        .px(8.0)
        .gap(20.0)
        .child(step_text(p, opencode_i18n::t!("provider.connect.apiKey.description", provider = name)))
        .child(entry_form(
            s,
            p,
            opencode_i18n::t!("provider.connect.apiKey.label", provider = name),
            opencode_i18n::t!("provider.connect.apiKey.placeholder"),
            entry_error(c, false),
            conn::submitting(c),
            true,
            false,
            None,
        ))
}

/// OpenCode API key step (`ConsoleKeyView` in `packages/app/src/providers/connect/dialog.tsx:1025-1071`,
/// `opencode#66850`): links to OpenCode Console and offers a ghost button back to account sign-in.
pub(super) fn console_key<H: ConnectHost + 'static>(s: &H, p: &Pal, sign_in: Option<usize>) -> El {
    let c = current(s);
    let submitting = conn::submitting(c);
    let console_link = row()
        .key("console-open-console")
        .role("link")
        .label_static(opencode_i18n::t!("provider.connect.console.key.console"))
        .gap(2.0)
        .center_y()
        .radius(4.0)
        .hover_group()
        .focus_inset(p)
        .on_press(|s: &mut H, tx: &mut Tx| { let _ = s.open_external(super::CONSOLE_URL, tx); })
        .child(
            text(opencode_i18n::t!("provider.connect.console.key.console"))
                .font(BODY_MED)
                .color(p.text)
                .group_color(p.muted),
        )
        .child(icon(&ic::ARROW_UP_RIGHT, 14.0).color(p.icon_muted));
    let about = row()
        .w_full()
        .gap(4.0)
        .center_y()
        .wrap()
        .child(text(opencode_i18n::t!("provider.connect.console.serviceKeyDescription")).font(BODY).color(p.muted).wrap())
        .child(console_link);
    let sign_in_btn = sign_in.map(|idx| {
        ui::button(opencode_i18n::t!("provider.connect.console.key.signIn"), ButtonVariant::Ghost)
            .disabled(submitting)
            .on_press(move |s: &mut H, tx: &mut Tx| input(s, Input::MethodSelected(idx), tx))
            .build(&kit(p))
            .key("console-sign-in")
    });
    col()
        .key("connect-console-key")
        .px(8.0)
        .gap(20.0)
        .pb(4.0)
        .child(about)
        .child(entry_form(
            s,
            p,
            opencode_i18n::t!("provider.connect.console.key.label").into(),
            opencode_i18n::t!("provider.connect.apiKey.placeholder"),
            entry_error(c, false),
            submitting,
            true,
            true,
            sign_in_btn,
        ))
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

/// Renders a provider's sign-in notice as one muted paragraph, turning each `http(s)://...` URL
/// into an underlined "Learn more" external link (`SignInNotice` in `providers/connect/dialog.tsx`).
fn auth_notice<H: ConnectHost + 'static>(c: &Conn, p: &Pal) -> Option<El> {
    let notice = conn::authorization(c)?.notice.as_deref().filter(|n| !n.is_empty())?;
    let more = opencode_i18n::t!("common.learnMore");
    let (full, links) = format_notice(notice, more);
    if links.is_empty() {
        return Some(step_text(p, full).key("connect-notice"));
    }
    let hover = LinkPaint::new().color(p.text).underline(p.text);
    let spans: Vec<Span> = links.iter().map(|(r, _)| Span::new(r.start, r.end).underline(p.muted)).collect();
    let mut t = step_text(p, full).key("connect-notice").spans(spans);
    for (range, href) in links {
        t = t.link(Link::new(range, href).role("link").label(more).hover(hover));
    }
    Some(
        t
            // Plain `ExternalLink` (`packages/ui/src/styles/base.css:84` gives `a` `cursor: default`).
            .link_cursor(Cursor::Default)
            .on_link(|s: &mut H, url: &str, tx: &mut Tx| open_url(s, url, tx)),
    )
}

pub(super) fn code<H: ConnectHost + 'static>(s: &H, p: &Pal) -> El {
    let c = current(s);
    let name = crate::provider_name(s, &provider_id(s));
    let method = conn::method(c).map(|m| m.title()).unwrap_or_default();
    let browser_btn = matches!(conn::signin(c), Some(conn::Signin::Code { .. })).then(|| open_browser::<H>(p));
    col()
        .key("connect-code")
        .px(8.0)
        .gap(20.0)
        .child(step_text(p, opencode_i18n::t!("provider.connect.oauth.code.description", provider = name)))
        .children(auth_notice::<H>(c, p))
        .child(entry_form(
            s,
            p,
            opencode_i18n::t!("provider.connect.oauth.code.label", method = method),
            opencode_i18n::t!("provider.connect.oauth.code.placeholder"),
            entry_error(c, true),
            conn::submitting(c),
            false,
            false,
            browser_btn,
        ))
}

pub(super) fn browser<H: ConnectHost + 'static>(s: &H, p: &Pal) -> El {
    let Some(open) = s.connect().dialog() else { return col() };
    let c = current(s);
    let name = crate::provider_name(s, &provider_id(s));
    let mut e = col()
        .key("connect-browser")
        .px(8.0)
        .gap(20.0)
        .child(step_text(p, opencode_i18n::t!("provider.connect.oauth.auto.description", provider = name)))
        .children(auth_notice::<H>(c, p));
    if let Some(code) = confirmation_code(c) {
        e = e.child(copy_field::<H>(p, "connect-confirmation", Some(opencode_i18n::t!("provider.connect.oauth.auto.confirmationCode")), None, None, code));
    }
    let actions = ui::step_actions().child(open_browser::<H>(p));
    if let Some(conn::Signin::Browser { failed, paste, .. }) = conn::signin(c) {
        if *failed {
            e = e.child(text(opencode_i18n::t!("provider.connect.oauth.browserFailed")).role("alert").font(BODY).color(p.danger).wrap());
        }
        if *paste != conn::Paste::Unsupported && matches!(c, Conn::Waiting(..)) {
            let (shown, locked, err) = match paste {
                conn::Paste::Editing { open: expanded, error } => (expanded.unwrap_or(matches!(open.auth_host, AuthHost::Remote(_))), false, error.as_ref()),
                _ => (true, true, None),
            };
            let toggle = opencode_i18n::t!("provider.connect.oauth.paste.toggle");
            // `border-y border-v2-border-border-muted` (`dialog.tsx:1068`, `#63829`).
            let mut block = col()
                .w_full()
                .child(el().w_full().h(0.5).fill(p.border_muted))
                .child(
                    row()
                        .key("connect-paste-toggle")
                        .role("button")
                        .label_static(toggle)
                        .expanded(shown)
                        .h(48.0)
                        .gap(6.0)
                        .center_y()
                        .radius(6.0)
                        .focus_inset(p)
                        .on_press(move |s: &mut H, tx: &mut Tx| toggle_paste(s, locked, shown, tx))
                        .child(icon(if shown { &ic::CHEVRON_DOWN } else { &ic::CHEVRON_RIGHT }, 14.0).mirror_in_rtl().color(p.icon_muted))
                        .child(text(toggle).font(BODY).color(p.text)),
                );
            if shown {
                let label = opencode_i18n::t!("ui.redirectPaste.label");
                let message = err.map(|e| match e {
                    conn::EntryError::Required => opencode_i18n::t!("ui.redirectPaste.required"),
                    conn::EntryError::Rejected(m) => m,
                });
                let field = TextInput::new(&open.entry)
                    .large()
                    .width(None)
                    .label(label)
                    .placeholder(opencode_i18n::t!("ui.redirectPaste.placeholder"))
                    .spellcheck(false)
                    .disabled(locked)
                    .selection_style(p.field_selection)
                    .invalid(err.is_some())
                    .on_edit_opt(|s: &mut H| s.connect_mut().entry_mut())
                    .on_change(|s: &mut H, tx: &mut Tx| input(s, Input::PasteEdited, tx))
                    .on_submit(|s: &mut H, tx: &mut Tx| submit_redirect(s, tx));
                let field = if let Some(msg) = message { field.description(msg) } else { field };
                let field = field.build(&kit(p));
                let mut expanded_body = col()
                    .w_full()
                    .gap(16.0)
                    .pb(20.0)
                    .child(step_text(p, opencode_i18n::t!("provider.connect.oauth.paste.description").into()).mt(-8.0))
                    .child(col().w_full().gap(8.0).child(text(label).font(LABEL).color(p.text)).child(field.key("connect-redirect")));
                if let Some(msg) = message {
                    expanded_body = expanded_body.child(text(msg.to_owned()).role("alert").font(BODY).color(p.danger).wrap());
                }
                block = block.child(expanded_body);
            }
            block = block.child(el().w_full().h(0.5).fill(p.border_muted));
            e = e.child(block);
            if shown && !open.entry.text.trim().is_empty() && *paste != conn::Paste::Accepted {
                return e.child(
                    actions.child(
                        ui::button(opencode_i18n::t!("common.continue"), ButtonVariant::Submit)
                            .disabled(locked)
                            .on_press(|s: &mut H, tx: &mut Tx| submit_redirect(s, tx))
                            .build(&kit(p))
                            .key("connect-paste-submit")
                            .busy(locked),
                    ),
                );
            }
        }
    }
    e.child(actions.child(wait_button(p, opencode_i18n::t!("provider.connect.status.waiting"))))
}

pub(super) fn command<H: ConnectHost + 'static>(s: &H, p: &Pal) -> El {
    let output = match current(s) {
        Conn::Waiting(_, conn::Signin::Command { output, .. }) => output.trim().to_owned(),
        _ => String::new(),
    };
    let mut e = col().key("connect-command").px(8.0).gap(16.0);
    if !output.is_empty() {
        // `max-h-60 overflow-auto`: a plain box's bar (`providers/connect/dialog.tsx:751`).
        let viewport = col().w_full().max_h(240.0).px(12.0).py(8.0).radius(6.0).fill(p.layer3);
        e = e.child(
            opencode_ui::scroller::scroller("connect-command-output")
                .stick_bottom()
                .build::<H>(p, viewport, text(output).font(MONO).color(p.text).wrap().selectable(true)),
        );
    }
    e.child(row().w_full().child(spacer()).child(wait_button(p, opencode_i18n::t!("provider.connect.command.waiting"))))
}
