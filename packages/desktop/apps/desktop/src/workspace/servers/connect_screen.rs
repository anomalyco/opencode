//! Full-window server connect screen (`packages/app/src/servers/connect/screen.tsx`,
//! `screen.css`, and `packages/app/src/shell/routes/routes.tsx:120-139`): rendered in place of
//! the workspace shell on `wasm32` (and remote-only hosts without a local server slot) when no
//! servers are configured or the lone HTTP server rejects credentials (`401`). Uses the shared
//! [`super::machine`] state machine, [`super::pairing`] redemption (`GET /auth/connect/:code`
//! `Accept: application/json`, zero cookies), and updates the page server's credentials in-place
//! with zero page reload.

use std::time::Duration;

use opencode_i18n::t;
use rune::{Align, Color, Cx, Direction, El, SecretInput, TextEdit, TextStyle, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, TextInput};

use super::machine::{
    self, Effect, Error, Event, Field, Method, Original, Save, SecretString, State, Status, Target,
};
use super::pairing;
use crate::App;
use crate::jobs::Apply;
use crate::palette::{Pal, kit};

/// Explicit screen lifecycle state: `Closed` drops the active machine, cached pairing token, and
/// wipes the non-`Clone` password buffer so credentials never linger after signing in.
#[derive(Default)]
enum ScreenSession {
    #[default]
    Closed,
    Open(Box<Open>),
}

struct Open {
    state: State,
    /// Last redeemed pairing token for this open screen so retrying after a failed health check
    /// reuses the spent single-use code (`useRedeemPairing`).
    redeemed: Option<(String, pairing::Pairing)>,
}

enum ScreenEvent {
    Open(State),
    Step(Event),
    Redeemed { attempt: u64, code: String, paired: pairing::Pairing },
    Close,
}

impl ScreenSession {
    fn is_open(&self) -> bool {
        matches!(self, Self::Open(_))
    }

    fn is_submitting(&self, attempt: u64) -> bool {
        self.state().is_some_and(|st| st.status == Status::Submitting { attempt })
    }

    fn owns_attempt(&self, attempt: u64) -> bool {
        self.state().is_some_and(|st| st.attempt == attempt && st.status != Status::Closed)
    }

    fn state(&self) -> Option<&State> {
        match self {
            Self::Closed => None,
            Self::Open(open) => Some(&open.state),
        }
    }

    fn redeemed_for(&self, code: &str) -> Option<(String, pairing::Pairing)> {
        let Self::Open(open) = self else { return None };
        let (saved, paired) = open.redeemed.as_ref()?;
        if saved.as_str() != code {
            return None;
        }
        let password = paired.password.expose_secret(|pw| SecretString::new(pw));
        Some((saved.clone(), pairing::Pairing { url: paired.url.clone(), password }))
    }

    fn step(&mut self, event: ScreenEvent) -> Option<Vec<Effect>> {
        match (self, event) {
            (session, ScreenEvent::Open(state)) => {
                *session = Self::Open(Box::new(Open { state, redeemed: None }));
                None
            }
            (Self::Open(open), ScreenEvent::Step(ev)) => Some(open.state.step(ev)),
            (Self::Open(open), ScreenEvent::Redeemed { attempt, code, paired }) => {
                if open.state.attempt == attempt && open.state.status != Status::Closed {
                    open.redeemed = Some((code, paired));
                }
                None
            }
            (session, ScreenEvent::Close) => {
                *session = Self::Closed;
                None
            }
            (Self::Closed, _) => None,
        }
    }

    fn submit(&mut self, password: &str) -> Option<Vec<Effect>> {
        match self {
            Self::Open(open) => Some(open.state.submit(password)),
            Self::Closed => None,
        }
    }
}

/// Slot-stored state for the full-window connect screen (zero fields added to `struct App`).
pub struct ConnectScreen {
    session: ScreenSession,
    pub link: TextEdit,
    pub url: TextEdit,
    pub password: SecretInput,
}

impl Default for ConnectScreen {
    fn default() -> Self {
        Self {
            session: ScreenSession::default(),
            link: TextEdit::default(),
            url: TextEdit::default(),
            password: SecretInput::empty(),
        }
    }
}

impl ConnectScreen {
    fn close_session(&mut self) {
        self.session.step(ScreenEvent::Close);
        self.password.clear_and_hide();
        self.password.set_focused(false);
    }
}

impl Drop for ConnectScreen {
    fn drop(&mut self) {
        self.close_session();
    }
}

pub(crate) static CONNECT_SCREEN: opencode_kernel::Slot<ConnectScreen> = opencode_kernel::Slot::new();

/// Whether the window should currently render `ConnectServerScreen` instead of the workspace
/// shell (`packages/app/src/shell/routes/routes.tsx:120-139`).
pub fn should_show(s: &App) -> bool {
    s.kernel.slots.get(&CONNECT_SCREEN).session.is_open()
}

/// Evaluates the official route fallback condition (`routes.tsx:125-138`): on hosts without a
/// controllable local sidecar slot (`wasm32` / remote-only), show when zero servers are listed or
/// when the sole visible HTTP server is signed out (`401`).
fn needs_screen(s: &App) -> Option<Option<String>> {
    if !s.live() || super::has_local_server_slot() {
        return None;
    }
    let visible = super::registry::visible(s);
    if visible.is_empty() {
        return Some(None);
    }
    if visible.len() != 1 {
        return None;
    }
    let only = &visible[0];
    let url = only.conn.http()?.url.clone();
    super::runtime::signed_out(&only.key()).then_some(Some(url))
}

fn initial_pair_error(url: Option<&str>) -> Option<Error> {
    let kind = crate::page_sign_in::take_initial_pair_error()?;
    Some(match kind.as_str() {
        "expired" => Error::Redeem(t!("server.connect.link.expired").to_owned()),
        "insecure" => Error::Redeem(t!("server.connect.mixedContent").to_owned()),
        "forbidden" => Error::Unauthorized,
        "unreachable" | "retryable" => {
            let target = url.unwrap_or("");
            if target.is_empty() {
                Error::ConnectionFailed
            } else {
                Error::Redeem(t!("server.connect.link.unreachable", url = target))
            }
        }
        _ => Error::LinkInvalid,
    })
}

/// Syncs `CONNECT_SCREEN` open/closed state with the server registry and controller auth state.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let want = needs_screen(s);
    let is_open = s.kernel.slots.try_untracked(&CONNECT_SCREEN).is_some_and(|c| c.session.is_open());
    match (want, is_open) {
        (Some(url), false) => {
            let target = match &url {
                Some(u) => Target::Edit(Original {
                    url: u.clone(),
                    name: None,
                    username: None,
                    password: None,
                    unauthorized: true,
                }),
                None => Target::Add,
            };
            let mut state = State::new(target);
            if let Some(err) = initial_pair_error(url.as_deref()) {
                state.status = Status::Editing { error: Some(err) };
            }
            let c = s.kernel.slots.get_mut(&CONNECT_SCREEN);
            c.link = TextEdit::new(&state.draft.link);
            c.url = TextEdit::new(&state.draft.url);
            c.password.clear_and_hide();
            focus_primary(c, state.method);
            c.session.step(ScreenEvent::Open(state));
            tx.instant();
            true
        }
        (None, true) => {
            s.kernel.slots.get_mut(&CONNECT_SCREEN).close_session();
            tx.instant();
            true
        }
        _ => false,
    }
}

fn focus_primary(c: &mut ConnectScreen, method: Method) {
    c.link.focused = method == Method::Link;
    c.url.focused = method == Method::Password;
    c.password.set_focused(false);
}

fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    step_screen(s, tx, |c| c.session.step(ScreenEvent::Step(event)));
}

fn dispatch_attempt(s: &mut App, attempt: u64, event: Event, tx: &mut Tx) {
    if !s.kernel.slots.untracked(&CONNECT_SCREEN).session.is_submitting(attempt) {
        return;
    }
    dispatch(s, event, tx);
}

fn submit_form(s: &mut App, tx: &mut Tx) {
    step_screen(s, tx, |c| c.password.expose_secret(|pw| c.session.submit(pw)));
}

fn step_screen(s: &mut App, tx: &mut Tx, step: impl FnOnce(&mut ConnectScreen) -> Option<Vec<Effect>>) {
    let effects = {
        let c = s.kernel.slots.get_mut(&CONNECT_SCREEN);
        let Some(before) = c.session.state().map(|st| (st.method, st.draft.url.clone(), st.draft.link.clone())) else {
            return;
        };
        let Some(effects) = step(c) else { return };
        if let Some(state) = c.session.state() {
            let (method, url, link) = (state.method, state.draft.url.clone(), state.draft.link.clone());
            if before.0 != method || before.1 != url || before.2 != link {
                if c.url.text != url {
                    c.url = TextEdit::new(&url);
                }
                if c.link.text != link {
                    c.link = TextEdit::new(&link);
                }
                if before.0 != method {
                    focus_primary(c, method);
                }
            }
        }
        effects
    };
    tx.instant();
    for effect in effects {
        run(s, effect, tx);
    }
}

#[cfg(target_arch = "wasm32")]
fn is_mixed_content(url: &str) -> bool {
    let Some(proto) = web_sys::window().and_then(|w| w.location().protocol().ok()) else {
        return false;
    };
    if !proto.eq_ignore_ascii_case("https:") || !url.to_ascii_lowercase().starts_with("http://") {
        return false;
    }
    let rest = &url["http://".len()..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = if let Some(h) = authority.strip_prefix('[') {
        h.split_once(']').map_or(authority, |(inner, _)| inner)
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, p)| if p.parse::<u16>().is_ok() { h } else { authority })
    };
    !(host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1")
}

#[cfg(not(target_arch = "wasm32"))]
fn is_mixed_content(_url: &str) -> bool {
    false
}

fn run(s: &mut App, effect: Effect, tx: &mut Tx) {
    match effect {
        Effect::ConnectHttp { attempt, http } => {
            if is_mixed_content(&http.url) {
                drop(http);
                dispatch_attempt(s, attempt, Event::SubmitFailed { attempt, error: Error::Redeem(t!("server.connect.mixedContent").to_owned()) }, tx);
                return;
            }
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground(move || {
                let health = match http.password.as_ref() {
                    Some(pw) => pw.expose_secret(|p| super::check(&http.url, http.username.as_deref(), Some(p), Duration::from_secs(30))),
                    None => super::check(&http.url, http.username.as_deref(), None, Duration::from_secs(30)),
                };
                let event = match health {
                    super::Health::Healthy => Event::SubmitSucceeded { attempt, http },
                    super::Health::Unauthorized => {
                        drop(http);
                        Event::SubmitFailed { attempt, error: Error::Unauthorized }
                    }
                    super::Health::Unreachable => {
                        drop(http);
                        Event::SubmitFailed { attempt, error: Error::ConnectionFailed }
                    }
                };
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    dispatch_attempt(s, attempt, event, tx);
                }) as Apply);
            });
        }
        Effect::ConnectLink { attempt, link, preferred } => {
            let retry_code = pairing::pairing_link(&link).map(|l| l.code);
            let last = retry_code
                .as_deref()
                .and_then(|c| s.kernel.slots.untracked(&CONNECT_SCREEN).session.redeemed_for(c));
            let deliver = s.deliverer();
            crate::plugin_host::tasks::run_foreground(move || {
                let (event, redeemed) = super::dialog::pair(attempt, &link, preferred, last);
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    let (submitting, owns) = {
                        let session = &s.kernel.slots.untracked(&CONNECT_SCREEN).session;
                        (session.is_submitting(attempt), session.owns_attempt(attempt))
                    };
                    if !owns {
                        return;
                    }
                    let event = match (redeemed, retry_code, event) {
                        (Some((code, paired)), _, ev) => {
                            s.kernel.slots.get_mut(&CONNECT_SCREEN).session.step(ScreenEvent::Redeemed { attempt, code, paired });
                            ev
                        }
                        (None, Some(code), Event::SubmitSucceeded { http, .. }) if !submitting => {
                            if let Some(password) = http.password {
                                let paired = pairing::Pairing { url: http.url, password };
                                s.kernel.slots.get_mut(&CONNECT_SCREEN).session.step(ScreenEvent::Redeemed { attempt, code, paired });
                            }
                            return;
                        }
                        (None, _, ev) => ev,
                    };
                    if submitting {
                        dispatch(s, event, tx);
                    }
                }) as Apply);
            });
        }
        Effect::TimerStart { attempt } => {
            let deliver = s.deliverer();
            rune::task::spawn_after("connect-screen-timeout", Duration::from_millis(machine::CONNECT_TIMEOUT_MS), move || {
                deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                    dispatch_attempt(s, attempt, Event::SubmitTimedOut { attempt }, tx);
                }) as Apply);
            })
            .ok();
        }
        Effect::TimerStop => {}
        Effect::Save(save) => {
            let server = match save {
                Save::Add(server) | Save::Replace { server, .. } => server,
            };
            if let Some(own) = super::runtime::own_server()
                && super::runtime::same_endpoint_base(&server.http.url, &own.base)
            {
                super::dialog::apply_page_server_auth(s, &own, &server, tx);
            } else {
                let key = super::key_for_url(&server.http.url);
                super::add(s, server);
                super::health::nudge(s, &key, tx);
            }
        }
        Effect::Close { .. } => {
            s.kernel.slots.get_mut(&CONNECT_SCREEN).close_session();
        }
    }
}

fn error_words(e: &Error) -> String {
    match e {
        Error::LinkInvalid => t!("server.connect.link.invalid").to_owned(),
        Error::LinkLegacy => t!("server.connect.link.legacy").to_owned(),
        Error::AddressInvalid => t!("server.connect.address.invalid").to_owned(),
        Error::Redeem(words) => words.clone(),
        Error::Unauthorized | Error::ConnectionFailed => t!("server.connect.failed").to_owned(),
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

/// Renders the full-window `ConnectServerScreen` (`packages/app/src/servers/connect/screen.tsx`).
#[allow(deprecated)]
pub fn view(s: &App, p: &Pal, _cx: &Cx<App>) -> El {
    let c = s.kernel.slots.get(&CONNECT_SCREEN);
    let Some(state) = c.session.state() else {
        return el().key("connect-server-empty").w_full().h_full().fill(p.bg_base);
    };
    let v = machine::view(state);
    let k = &kit(p);
    let danger = session_view::palette::token(p.dark, "state-fg-danger").unwrap_or(p.danger);
    let label = |words: &str| text(words.to_owned()).font(TextStyle::new(13.0, 530.0).lh(16.0)).color(p.text);
    let field = |key: &str, edit: &TextEdit, placeholder: &str, invalid: bool, pick: fn(&mut App) -> &mut TextEdit, which: Field| {
        TextInput::new(edit)
            .large()
            .width(None)
            .placeholder(placeholder.to_owned())
            .label(placeholder.to_owned())
            .invalid(invalid)
            .disabled(v.disabled)
            .on_edit(move |s: &mut App| pick(s))
            .on_change(move |s: &mut App, tx: &mut Tx| {
                let value = pick(s).text.clone();
                dispatch(s, Event::FieldChanged(which, value), tx);
            })
            .on_submit(|s: &mut App, tx: &mut Tx| submit_form(s, tx))
            .build(k)
            .min_h(44.0)
            .key(key.to_owned())
    };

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
        .child(text(t!("server.connect.title")).font(TextStyle::new(20.0, 530.0).lh(28.0)).color(p.text).align(Align::Center).wrap())
        .child(text(desc).font(TextStyle::new(13.0, 440.0).lh(20.0)).color(p.muted).align(Align::Center).wrap());

    let invalid = v.error.is_some();
    let mut form = col().key("server-connect-form").w_full().gap(20.0);
    if state.method == Method::Password {
        form = form
            .child(
                col().w_full().gap(8.0)
                    .child(label(t!("dialog.server.add.url")))
                    .child(field("server-connect-url", &c.url, t!("dialog.server.add.placeholder"), invalid, |s| &mut s.kernel.slots.get_mut(&CONNECT_SCREEN).url, Field::Url)),
            )
            .child(
                col().w_full().gap(8.0)
                    .child(label(t!("dialog.server.add.password")))
                    .child(
                        super::dialog::secret_field(
                            k,
                            &c.password,
                            t!("dialog.server.add.passwordPlaceholder"),
                            v.disabled,
                            "server-connect-password",
                            |s| &mut s.kernel.slots.get_mut(&CONNECT_SCREEN).password,
                            |s, tx| dispatch(s, Event::PasswordChanged, tx),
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
                .child(field("server-connect-link", &c.link, t!("server.connect.link.placeholder"), invalid, |s| &mut s.kernel.slots.get_mut(&CONNECT_SCREEN).link, Field::Link)),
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
    form = form.child(submit);

    let (prompt, other, next) = match state.method {
        Method::Link => (t!("server.connect.password.prompt"), t!("server.connect.password.use"), Method::Password),
        Method::Password => (t!("server.connect.link.prompt"), t!("server.connect.link.use"), Method::Link),
    };
    let switch = crate::widgets::button(other, ButtonVariant::GhostMuted)
        .disabled(v.disabled)
        .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::MethodChanged(next), tx))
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

    let mut content = col()
        .key("server-connect-content")
        .w_full()
        .max_w(360.0)
        .gap(16.0)
        .child(brand_wordmark(p))
        .child(header)
        .child(form)
        .child(method_row);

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