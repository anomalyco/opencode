//! A provider's steps in the connect dialog (`ProviderSteps` in `providers/connect/dialog.tsx`):
//! the methods, a method's form, the API key and code entries, the browser and command waits,
//! failures, the accounts list, Claude Agent's setup, the Console's sign-in and the models to
//! start with.

pub(crate) mod accounts;
mod auth;
mod form;
pub mod models;

use std::borrow::Cow;

use opencode_ui::focus::FocusExt;
use rune::{El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;
use opencode_kit::integration::MethodKind;
use opencode_kit::model::Model;
use opencode_ui::palette::{Pal, kit};

use crate::catalog::{self, ProviderInfo};
use crate::dialog::{self, Body, CONSOLE, CopiedKind, Dialog, Event, Frame, Step};
use crate::form::{Choice, Kind as FormKind};
use crate::machine::{self as conn, Event as Input, Screen, State as Conn};
use crate::ui::{self, BODY, BODY_MED, LABEL};
use crate::ConnectHost;

/// Console device code digit, sized for the 50 pt tiles inside `DialogSize::Tall` (480 pt).
const CODE_DIGIT: TextStyle = TextStyle::new(22.0, 530.0).mono().lh(28.0);
/// `ConsoleStart` heading (`providers/connect/dialog.tsx:1000`, `opencode#66850`): `text-[15px] font-[530] leading-5 tracking-[-0.13px]`.
const START_TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
/// Secondary line inside a `ConsoleStart` option row.
const OPTION_NOTE: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0);
pub(super) const CONSOLE_KEY_URL: &str = "https://opencode.ai/console?utm_source=opencode-desktop&utm_medium=app&utm_campaign=connect-api-key";
const CONSOLE_NO_MODELS_URL: &str = "https://opencode.ai/console?utm_source=opencode-desktop&utm_medium=app&utm_campaign=connect-no-models";

/// Which step the inputs belong to: a new one starts them empty.
pub fn inputs_id(d: &Dialog) -> String {
    let Some(p) = &d.provider else { return d.group.as_ref().map_or("picker".into(), |group| format!("group:{group}")) };
    let step = match &p.step {
        Step::Models => "models".to_owned(),
        Step::Accounts { .. } => "accounts".to_owned(),
        s => match s.connect() {
            Some(Conn::Form(_, f)) => format!("form:{}", f.key()),
            Some(c) => format!("{:?}:{}", conn::screen(c), conn::sel(c).map_or(0, |s| s.method)),
            None => String::new(),
        },
    };
    format!("{}:{}:{step}", d.session, p.id)
}

/// A text step's prefilled answer.
pub fn field_default(d: &Dialog) -> String {
    match d.provider.as_ref().and_then(|p| p.step.connect()) {
        Some(Conn::Form(_, f)) => match &f.step.kind {
            FormKind::Text { text, .. } => text.clone(),
            FormKind::Choice { choice: Choice::Custom { text }, .. } => text.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// Borrowed providers a connection to `id` brings and their models, in the server's order.
///
/// Synthesizes an owned [`ProviderInfo`] only when the provider catalog lacks `id` while the
/// model list still contains models for `id`.
pub(crate) fn connection_groups_ref<'a>(host: &'a dyn ConnectHost, id: &str) -> Vec<(Cow<'a, ProviderInfo>, Vec<&'a Model>)> {
    let models = match host.connect().dialog() {
        Some(open) => host.models_for(&open.server),
        None => host.models(),
    };
    let mut infos: Vec<Cow<'a, ProviderInfo>> = catalog::dialog_provider_infos(host)
        .unwrap_or_default()
        .iter()
        .filter(|p| p.id == id || p.integration.as_deref() == Some(id))
        .map(Cow::Borrowed)
        .collect();
    if infos.is_empty() && models.iter().any(|m| m.provider() == id) {
        infos.push(Cow::Owned(ProviderInfo { id: id.to_owned(), name: crate::provider_name(host, id), integration: None }));
    }
    infos
        .into_iter()
        .filter_map(|p| {
            let list: Vec<&'a Model> = models.iter().filter(|m| m.provider() == p.id.as_str()).collect();
            (!list.is_empty()).then_some((p, list))
        })
        .collect()
}

/// The providers a connection to `id` brings and their models, in the server's order.
pub fn connection_groups(host: &dyn ConnectHost, id: &str) -> Vec<(ProviderInfo, Vec<Model>)> {
    connection_groups_ref(host, id)
        .into_iter()
        .map(|(p, list)| (p.into_owned(), list.into_iter().cloned().collect()))
        .collect()
}

pub(super) fn input(host: &mut dyn ConnectHost, event: Input, tx: &mut Tx) {
    tx.instant();
    crate::connect_event(host, Event::Input(event), tx);
}

pub(super) fn open_url(host: &mut dyn ConnectHost, url: &str, tx: &mut Tx) {
    let _ = host.open_external(url, tx);
}

pub(super) fn step_text(p: &Pal, words: String) -> El {
    text(words).font(BODY).color(p.muted).wrap().w_full()
}

pub(super) fn current(host: &dyn ConnectHost) -> &Conn {
    host.connect()
        .dialog()
        .and_then(|o| o.dialog.provider.as_ref())
        .and_then(|p| p.step.connect())
        .unwrap_or(&Conn::Disposed)
}

pub(super) fn account_options_key(id: &str) -> String {
    format!("account-options-{id}")
}

/// Closes the open account options menu, returning focus to its `⋯` trigger button.
pub(crate) fn close_menu(host: &mut dyn ConnectHost, by_keys: bool, tx: &mut Tx) -> bool {
    let Some(menu) = host.connect_mut().dialog_mut().and_then(|o| o.menu.take()) else {
        return false;
    };
    tx.instant();
    tx.focus(account_options_key(&menu.id), by_keys && menu.by_keys);
    true
}

pub(super) fn provider_id(host: &dyn ConnectHost) -> String {
    host.connect()
        .dialog()
        .and_then(|o| o.dialog.provider.as_ref())
        .map(|p| p.id.clone())
        .unwrap_or_default()
}

pub fn body<H: ConnectHost + 'static>(s: &H, p: &Pal, frame: Frame) -> El {
    let Some(open) = s.connect().dialog() else { return col() };
    let d = &open.dialog;
    let Some(provider) = d.provider.as_ref() else { return col() };
    let console = provider.id == CONSOLE;
    let kind = dialog::body(d);
    let is_methods = matches!(kind, Body::Screen(Screen::Methods));
    let content = match kind {
        Body::Models => return col(),
        Body::Accounts { can_add, identity } => {
            #[cfg(not(target_arch = "wasm32"))]
            { accounts::view(s, p, can_add, identity.as_deref()) }
            #[cfg(target_arch = "wasm32")]
            { crate::accounts_split::view(s, p, can_add, identity.as_deref()) }
        }
        Body::Claude { checking, can_check, timed_out } => claude(s, p, checking, can_check, timed_out),
        Body::NoModels { pending, refreshing } => no_models::<H>(p, pending, refreshing),
        Body::ConsoleSignIn { copied } => col().px(8.0).child(console_sign_in(s, p, copied)),
        Body::ConsoleStart { sign_in, api_key } => console_start::<H>(p, sign_in, api_key),
        Body::ConsoleKey { sign_in } => auth::console_key(s, p, sign_in),
        Body::Screen(Screen::Busy) => col().px(8.0).child(ui::status_row(p, "connect-busy", opencode_i18n::t!("provider.connect.status.inProgress"))),
        Body::Screen(Screen::EnvironmentOnly) => col().px(8.0).child(text(opencode_i18n::t!("dialog.provider.environmentOnly")).font(BODY).color(p.muted)),
        Body::Screen(Screen::Methods) => methods(s, p),
        Body::Screen(Screen::Form) => form::view(s, p),
        Body::Screen(Screen::Failed) => col().px(8.0).child(failed(s, p, console)),
        Body::Screen(Screen::Command) => auth::command(s, p),
        Body::Screen(Screen::Key) => auth::key(s, p),
        Body::Screen(Screen::Code) => auth::code(s, p),
        Body::Screen(Screen::Browser) => auth::browser(s, p),
        Body::Picker => col(),
    };
    let (viewport, body_el) = body_scroll_parts(console, frame, is_methods, content);
    let inner = opencode_ui::scroller::scroller("connect-content").build::<H>(p, viewport, body_el);
    body_outer(console, frame, inner)
}

#[inline(never)]
fn body_scroll_parts(console: bool, frame: Frame, is_methods: bool, content: El) -> (El, El) {
    // Every step fits its content and scrolls in it past the dialog's height
    // (`provider-connect-content`: `flex min-h-0 flex-1 flex-col overflow-y-auto`, `dialog.tsx`),
    // with a plain `overflow-y-auto` box's bar and `pb-2` for non-methods provider steps.
    let pad = if console && frame != Frame::Accounts {
        16.0
    } else if frame == Frame::Provider && !is_methods {
        8.0
    } else {
        0.0
    };
    (col().w_full().shrink().min_h(0.0).pb(pad), col().w_full().child(content.w_full()))
}

#[inline(never)]
fn body_outer(console: bool, frame: Frame, inner: El) -> El {
    let (px, pb) = if frame == Frame::Accounts { (8.0, 8.0) } else { (8.0, if console { 0.0 } else { 8.0 }) };
    col().key("connect-body").w_full().grow(1.0).shrink().min_h(0.0).px(px).pb(pb).child(inner)
}

fn method_icon(kind: MethodKind) -> &'static rune::Icon {
    match kind {
        MethodKind::Oauth => &ic::SELECT_ELEMENT,
        MethodKind::Key | MethodKind::Env => &ic::KEYBOARD,
        MethodKind::Command => &ic::TERMINAL,
        MethodKind::External => &ic::SERVER,
    }
}

#[inline(never)]
fn method_row_face(p: &Pal, at: usize, title: String, kind: MethodKind) -> El {
    // `MethodSelection` (`dialog.tsx:844-859`, `#63829`): 32 pt row, method icon, bold label,
    // trailing chevron revealed on hover/focus, inset focus ring.
    row().key(format!("connect-method-{at}")).role("button").label(title.clone())
        .w_full().h(32.0).px(8.0).gap(8.0).center_y().radius(6.0)
        .hover_group().hover(p.hover).press(p.pressed).focus_inset(p)
        .child(icon(method_icon(kind), 16.0).color(p.icon_muted))
        .child(text(title).font(BODY_MED).color(p.text).grow(1.0).shrink().min_w(0.0).truncate())
        .child(icon(&ic::CHEVRON_RIGHT, 16.0).mirror_in_rtl().color(p.icon_muted).group_opacity(0.0, 1.0))
}

#[inline(never)]
fn methods_frame(p: &Pal, description: String, rows: Vec<El>) -> El {
    col().key("connect-methods").child(step_text(p, description).px(8.0).pb(12.0)).children(rows)
}

fn methods<H: ConnectHost + 'static>(s: &H, p: &Pal) -> El {
    let list = conn::catalog(current(s)).map(|c| c.methods.clone()).unwrap_or_default();
    let description = opencode_i18n::t!("provider.connect.methods.description", provider = crate::provider_name(s, &provider_id(s)));
    let rows = list.into_iter().enumerate().map(|(at, m)| {
        method_row_face(p, at, m.title(), m.kind).on_press(move |s: &mut H, tx: &mut Tx| input(s, Input::MethodSelected(at), tx))
    }).collect();
    methods_frame(p, description, rows)
}

/// `ErrorRow` (`dialog.tsx:903-916`, `#63829`): ban sign, error message, right-aligned retry.
fn failed<H: ConnectHost + 'static>(s: &H, p: &Pal, console: bool) -> El {
    let error = match current(s) {
        Conn::Failed(_, e, _) => e.clone(),
        _ => String::new(),
    };
    let retry_label = if console {
        opencode_i18n::t!("provider.connect.console.retry")
    } else {
        opencode_i18n::t!("common.retry")
    };
    let retry = ui::button(retry_label, ButtonVariant::Submit)
        .on_press(|s: &mut H, tx: &mut Tx| input(s, Input::Retry, tx))
        .build(&kit(p))
        .key("connect-retry");
    build_failed_layout(p, console, error, retry)
}

#[inline(never)]
fn build_failed_layout(p: &Pal, console: bool, error: String, retry: El) -> El {
    let words = if console { error } else { opencode_i18n::t!("provider.connect.status.failed", error = error) };
    col()
        .key("connect-failed")
        .gap(20.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(icon(&ic::CIRCLE_BAN_SIGN, 14.0).color(p.danger).mt(3.0))
                .child(text(words).role("alert").font(BODY).color(p.text).wrap().grow(1.0).shrink()),
        )
        .child(ui::step_actions().child(retry))
}

#[inline(never)]
fn console_option_row(p: &Pal, key: &'static str, glyph: &'static rune::Icon, title: &'static str, note: &'static str, recommended: bool) -> El {
    let badge = recommended.then(|| ui::badge(p, opencode_i18n::t!("dialog.provider.tag.recommended")));
    row()
        .key(key)
        .role("button")
        .label_static(title)
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .child(icon(glyph, 16.0).color(p.icon_muted))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(row().gap(6.0).center_y().child(text(title).font(BODY_MED).color(p.text)).children(badge))
                .child(text(note).font(OPTION_NOTE).color(p.muted).wrap()),
        )
        .child(icon(&ic::CHEVRON_RIGHT, 16.0).mirror_in_rtl().color(p.icon_muted))
}

#[inline(never)]
fn build_console_start_layout(p: &Pal, sign_in_row: El, api_key_row: Option<El>) -> El {
    let mut options = col().w_full().radius(8.0).border(1.0, p.border).fill(p.layer1).clip_soft(0.0).child(sign_in_row);
    if let Some(api_key_row) = api_key_row {
        options = options.child(rune::hairline(p.border).w_full()).child(api_key_row);
    }
    col()
        .key("console-start")
        .px(8.0)
        .pt(6.0)
        .gap(16.0)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(text(opencode_i18n::t!("rune.connect.console.start.title")).font(START_TITLE).color(p.text))
                .child(step_text(p, opencode_i18n::t!("rune.connect.console.start.description").into())),
        )
        .child(options)
}

/// OpenCode Console's first screen: brief context followed by a structured choice between
/// browser account sign-in and pasting an API key.
fn console_start<H: ConnectHost + 'static>(p: &Pal, sign_in: usize, api_key: Option<usize>) -> El {
    let sign_in_row = console_option_row(
        p,
        "console-sign-in",
        &ic::GLOBE,
        opencode_i18n::t!("rune.connect.console.start.account"),
        opencode_i18n::t!("rune.connect.console.start.accountDescription"),
        api_key.is_some(),
    )
    .on_press(move |s: &mut H, tx: &mut Tx| input(s, Input::MethodSelected(sign_in), tx));
    let api_key_row = api_key.map(|idx| {
        console_option_row(
            p,
            "console-api-key",
            &ic::LOCK,
            opencode_i18n::t!("provider.connect.method.apiKey"),
            opencode_i18n::t!("rune.connect.console.start.apiKeyDescription"),
            false,
        )
        .on_press(move |s: &mut H, tx: &mut Tx| input(s, Input::MethodSelected(idx), tx))
    });
    build_console_start_layout(p, sign_in_row, api_key_row)
}

#[inline(never)]
fn copy_code_button_face(p: &Pal, copied: bool) -> El {
    let label = if copied {
        opencode_i18n::t!("common.copied")
    } else {
        opencode_i18n::t!("ui.tool.execute.copyCode")
    };
    let (glyph, color) = if copied { (&ic::CHECK, p.success) } else { (&ic::COPY, p.icon_muted) };
    el()
        .key("console-copy-code")
        .role("button")
        .label_static(label)
        .help(label)
        .size(24.0, 24.0)
        .mr(-4.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .child(icon(glyph, 14.0).color(color))
}

/// OpenCode Console's device sign-in step.
fn console_sign_in<H: ConnectHost + 'static>(s: &H, p: &Pal, copied: Option<CopiedKind>) -> El {
    let c = current(s);
    let failed = matches!(c, Conn::Waiting(_, conn::Signin::Browser { failed: true, .. }));
    let code = auth::confirmation_code(c);
    let has_url = conn::authorization(c).is_some_and(|a| !a.url.trim().is_empty());
    let copy_code_btn = code.as_ref().map(|value| {
        let value = value.clone();
        copy_code_button_face(p, copied == Some(CopiedKind::Code))
            .on_press(move |s: &mut H, tx: &mut Tx| copy_code(s, &value, tx))
    });
    let copy_btn = has_url.then(|| {
        let label = if copied == Some(CopiedKind::Link) {
            opencode_i18n::t!("common.copied")
        } else {
            opencode_i18n::t!("ui.textField.copyLink")
        };
        let variant = if failed { ButtonVariant::Ghost } else { ButtonVariant::GhostMuted };
        ui::button(label, variant)
            .on_press(|s: &mut H, tx: &mut Tx| copy_link(s, tx))
            .build(&kit(p))
            .key("console-copy-link")
    });
    let open_btn = has_url.then(|| {
        let (label, variant) = if failed {
            (opencode_i18n::t!("provider.connect.oauth.openBrowser"), ButtonVariant::Submit)
        } else {
            (opencode_i18n::t!("provider.connect.console.openBrowserAgain"), ButtonVariant::Neutral)
        };
        ui::button(label, variant)
            .on_press(|s: &mut H, tx: &mut Tx| input(s, Input::BrowserOpen, tx))
            .build(&kit(p))
            .key("console-open-browser")
    });
    build_console_sign_in_layout(p, failed, code, copied, copy_code_btn, copy_btn, open_btn)
}

#[inline(never)]
fn build_console_sign_in_layout(
    p: &Pal,
    failed: bool,
    code: Option<String>,
    copied: Option<CopiedKind>,
    copy_code_btn: Option<El>,
    copy_btn: Option<El>,
    open_btn: Option<El>,
) -> El {
    let device = code.as_ref().map(|code| {
        let mut digits = row().dir(rune::Direction::Ltr).role("group").w_full().gap(6.0);
        for ch in code.chars() {
            digits = digits.child(if ch == '-' {
                row().h(50.0).mx(2.0).center_y().child(text("-").font(CODE_DIGIT).color(p.faint))
            } else {
                row()
                    .h(50.0)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .center()
                    .radius(6.0)
                    .border(1.0, p.border)
                    .fill(p.layer2)
                    .child(text(ch.to_string()).font(CODE_DIGIT).color(p.text))
            });
        }
        let header = row()
            .w_full()
            .center_y()
            .child(text(opencode_i18n::t!("provider.connect.console.deviceCode")).font(LABEL).color(p.text))
            .child(spacer())
            .children(copy_code_btn);
        col()
            .w_full()
            .gap(6.0)
            .child(header)
            .child(digits.label(opencode_i18n::t!("provider.connect.console.deviceCode.label", code = code)))
    });
    let waiting = if code.is_some() {
        opencode_i18n::t!("provider.connect.console.waiting")
    } else {
        opencode_i18n::t!("provider.connect.console.openingBrowser")
    };
    let status = ui::status_row(p, "connect-waiting", waiting).busy(true).shrink().min_w(0.0);
    let footer = col()
        .w_full()
        .gap(12.0)
        .child(rune::hairline(p.border).w_full())
        .child(
            row()
                .key("console-actions")
                .w_full()
                .gap(6.0)
                .center_y()
                .child(status)
                .child(spacer())
                .children(copy_btn)
                .children(open_btn),
        );
    let lead = if failed {
        opencode_i18n::t!("rune.connect.console.instructionsManual")
    } else {
        opencode_i18n::t!("rune.connect.console.instructions")
    };
    let mut e = col().key("console-authorization").pt(2.0).gap(18.0).child(step_text(p, lead.into())).children(device);
    if copied == Some(CopiedKind::LinkFailed) {
        e = e.child(text(opencode_i18n::t!("provider.connect.console.copyFailed")).role("alert").font(BODY).color(p.muted));
    }
    e.child(footer)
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

fn no_models<H: ConnectHost + 'static>(p: &Pal, pending: bool, refreshing: bool) -> El {
    let open_again = (!pending).then(|| {
        ui::button(opencode_i18n::t!("provider.connect.console.openAgain"), ButtonVariant::Ghost)
            .on_press(|s: &mut H, tx: &mut Tx| open_url(s, CONSOLE_NO_MODELS_URL, tx))
            .build(&kit(p))
    });
    let refresh = ui::button(opencode_i18n::t!("provider.connect.console.refresh"), ButtonVariant::Submit)
        .disabled(refreshing)
        .on_press(|s: &mut H, tx: &mut Tx| input(s, Input::Refresh, tx))
        .build(&kit(p))
        .busy(refreshing);
    build_no_models_layout(p, pending, open_again, refresh)
}

#[inline(never)]
fn build_no_models_layout(p: &Pal, pending: bool, open_again: Option<El>, refresh: El) -> El {
    let about = if pending {
        opencode_i18n::t!("provider.connect.console.modelsLoading")
    } else {
        opencode_i18n::t!("provider.connect.console.noModels")
    };
    let actions = ui::step_actions().children(open_again).child(refresh);
    col()
        .key("connect-no-models")
        .role("status")
        .px(8.0)
        .pt(8.0)
        .gap(20.0)
        .child(
            col()
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&ic::CIRCLE_CHECK, 16.0).color(p.text))
                        .child(text(opencode_i18n::t!("provider.connect.console.connected")).font(BODY_MED).color(p.text)),
                )
                .child(step_text(p, about.into())),
        )
        .child(actions)
}

#[inline(never)]
fn claude_setup_info(s: &dyn ConnectHost, timed_out: bool) -> (Option<String>, bool, String) {
    let problem = catalog::dialog_integration_of(s, dialog::CLAUDE)
        .and_then(|i| i.accounts().first().and_then(|a| a.status.clone()));
    let words = problem
        .as_ref()
        .map(|st| st.message.clone())
        .or_else(|| timed_out.then(|| opencode_i18n::t!("provider.connect.claudeAgent.timeout").to_owned()));
    let again = crate::accounts_of(s, dialog::CLAUDE).count > 0;
    let url = problem.and_then(|st| st.url).unwrap_or_else(|| "https://code.claude.com/docs/en/setup".into());
    (words, again, url)
}

#[inline(never)]
fn build_claude_layout(p: &Pal, words: Option<String>, cmd_field: El, install: El, primary: El) -> El {
    let mut e = col().key("claude-agent-setup").px(8.0).gap(20.0)
        .child(step_text(p, opencode_i18n::t!("provider.connect.claudeAgent.description").into()));
    if let Some(w) = words {
        e = e.child(
            row().gap(8.0)
                .child(icon(&ic::CIRCLE_BAN_SIGN, 14.0).color(p.danger).mt(3.0))
                .child(text(w).role("alert").font(BODY).color(p.text).wrap().grow(1.0).shrink()),
        );
    }
    e.child(cmd_field).child(ui::step_actions().child(install).child(primary))
}

fn claude<H: ConnectHost + 'static>(s: &H, p: &Pal, checking: bool, can_check: bool, timed_out: bool) -> El {
    let (words, again, url) = claude_setup_info(s, timed_out);
    let cmd_field = auth::copy_field::<H>(
        p, "claude-command", None, Some(opencode_i18n::t!("provider.connect.claudeAgent.signIn.command")), None, "claude auth login".into(),
    );
    let install = ui::button(opencode_i18n::t!("provider.connect.claudeAgent.install"), ButtonVariant::Ghost)
        .on_press(move |s: &mut H, tx: &mut Tx| open_url(s, &url, tx))
        .build(&kit(p));
    let primary = if checking {
        auth::wait_button(p, opencode_i18n::t!("provider.connect.claudeAgent.checking")).key("claude-checking")
    } else {
        let submit_label = if again {
            opencode_i18n::t!("provider.connect.claudeAgent.checkAgain")
        } else {
            opencode_i18n::t!("provider.connect.claudeAgent.connect")
        };
        opencode_ui::widgets::not_allowed(
            ui::button(submit_label, ButtonVariant::Submit)
                .disabled(!can_check)
                .on_press(|s: &mut H, tx: &mut Tx| trigger_claude_check(s, tx))
                .build(&kit(p))
                .key("connect-submit"),
            !can_check,
        )
    };
    build_claude_layout(p, words, cmd_field, install, primary)
}

fn trigger_claude_check(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    let replacing = catalog::dialog_integration_of(host, dialog::CLAUDE)
        .map(|i| i.accounts().iter().map(|a| a.id.clone()).collect())
        .unwrap_or_default();
    crate::connect_event(host, Event::ClaudeCheck { replacing }, tx);
}
