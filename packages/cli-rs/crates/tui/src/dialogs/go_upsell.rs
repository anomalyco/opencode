//! OpenCode Go subscription offer and device sign-in.

use std::time::Instant;

use opencode_api::generated::{
    ConnectionInfo, IntegrationAttempt, IntegrationAttemptID, IntegrationAttemptStatus, IntegrationID,
    IntegrationMethod, IntegrationMethodID, IntegrationOauthCancelInput, IntegrationOauthConnectInput,
    IntegrationOauthStatusInput, LocationQueryInput, ModelInfoStatus,
};
use opencode_local::model_pref::Model;
use opencode_store::Catalog;
use opencode_tui_ui::dialog::{DIALOG_INSET, DialogCx, FooterAction, FooterProps, footer, layout_view};

use super::{go_upsell_art, integration};
use crate::local::Local;
use crate::prelude::*;

pub const GO_URL: &str = "https://opencode.ai/go";
pub const GO_UPSELL_URL: &str = "https://opencode.ai/go?utm_source=opencode-tui&utm_medium=app&utm_campaign=go-upsell";
const ACTIONS: [&str; 3] = ["don't show again", "dismiss", "subscribe"];
const DAY_MS: f64 = 86_400_000.0;
const WAIT_POLL: Duration = Duration::from_secs(5);
const WAIT_POLL_SLOW: Duration = Duration::from_secs(15);
const WAIT_POLL_BACKOFF: Duration = Duration::from_secs(2 * 60);
const WAIT_POLL_MAX: Duration = Duration::from_secs(10 * 60);
const MISSING_INTEGRATION: &str = "OpenCode Console integration is unavailable. Retry to check again.";
const MISSING_METHOD: &str = "OpenCode Console device sign-in is unavailable. Retry or connect with /connect.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectPhase {
    Loading,
    Auth,
    Waiting,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ErrorKind {
    Missing,
    Request,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncSource {
    Initial,
    Manual,
    Poll,
}
/// Go models Console serves only to workspaces that allow Global regions, which a new workspace has off. Mirrors
/// `GLOBAL_REGION_MODELS` in `packages/util/src/go-models.ts`.
const GLOBAL_REGION_MODELS: [&str; 3] = ["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-flash"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub last_seen_at: Option<f64>,
    pub dont_show: bool,
}

impl Seen {
    fn from_value(value: &Value) -> Self {
        Self {
            last_seen_at: value.get("lastSeenAt").and_then(Value::as_f64),
            dont_show: value.get("dontShow").and_then(Value::as_bool).unwrap_or(false),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Claim {
    DontShow(Option<f64>),
    /// Another client offered it in the last day.
    Recent(Option<f64>),
    Claimed,
}

fn claim(draft: &mut Value, now: f64) -> Claim {
    let stored = Seen::from_value(draft);
    if stored.dont_show {
        return Claim::DontShow(stored.last_seen_at);
    }
    if stored.last_seen_at.is_some_and(|at| at > 0.0 && now - at < DAY_MS) {
        return Claim::Recent(stored.last_seen_at);
    }
    if !draft.is_object() {
        *draft = json!({});
    }
    draft["lastSeenAt"] = json!(now as i64);
    Claim::Claimed
}

/// What a free-limit stop offers: run `on_subscribe` after a Go subscription, and `can_continue` says whether the
/// restored prompt is still the one to resend.
#[derive(Clone)]
pub struct Offer {
    pub can_continue: Rc<dyn Fn() -> bool>,
    pub on_subscribe: Rc<dyn Fn()>,
}

/// Offer at most once a day across clients. Respect dismissal preferences and check the current session before showing
/// the offer.
pub fn offer(local: &Rc<Local>, offer: Offer, now: f64) {
    if local.dialogs.is_open() {
        return;
    }
    let memory = local.go_memory.borrow().clone();
    if memory.dont_show {
        return;
    }
    if memory.last_seen_at.is_some_and(|at| at > 0.0 && now - at < DAY_MS) {
        return;
    }
    let previous = memory.last_seen_at;
    local.go_memory.borrow_mut().last_seen_at = Some(now);
    let Some(storage) = local.storage.clone() else {
        open_if_allowed(local, offer);
        return;
    };
    local.app.spawn(
        async move {
            tokio::task::spawn_blocking(move || {
                let mut result = Claim::Claimed;
                let written = storage.update("go-upsell", &json!({}), |draft| result = claim(draft, now));
                written.map_or(Claim::Claimed, |_| result)
            })
            .await
            .unwrap_or(Claim::Claimed)
        },
        bind!(local, |local, _, claimed| {
            match claimed {
                Claim::DontShow(at) => {
                    let mut memory = local.go_memory.borrow_mut();
                    memory.dont_show = true;
                    memory.last_seen_at = at.or(previous);
                }
                Claim::Recent(at) => local.go_memory.borrow_mut().last_seen_at = at,
                Claim::Claimed => open_if_allowed(&local, offer),
            }
        }),
    );
}

fn open_if_allowed(local: &Rc<Local>, offer: Offer) {
    if !(offer.can_continue)() || local.dialogs.is_open() || local.go_memory.borrow().dont_show {
        return;
    }
    show(local, offer);
}

/// `DialogGoUpsell`: "Free limit reached" with "don't show again", "dismiss", and "subscribe".
pub fn show(local: &Rc<Local>, offer: Offer) {
    local.dialogs.replace(
        bind!(local, |local, cx| build(cx, &local, offer.clone()), else View::new(&cx.app)),
        None,
        DialogOptions::default(),
    );
}

fn build(cx: &Rc<DialogCx>, local: &Rc<Local>, offer: Offer) -> View {
    let app = &cx.app;
    let theme = &cx.theme;
    let (width, height) = app.size();
    let narrow = width < 52;
    let short = height < 22;
    if short {
        cx.dialogs.set_centered(true);
    }
    // Text sits on a translucent panel so the rings stay legible behind it.
    let base = theme.background.base;
    let text_bg = Color::rgba(base.r, base.g, base.b, 186);
    let primary = theme.background.action.primary.focused;
    let selected = Rc::new(Cell::new(2usize));
    let kept = selected.clone();
    if let Some(index) = cx.keep(move || kept.get()) {
        selected.set(index);
    }
    let buttons: Rc<RefCell<Vec<(View, Text)>>> = Rc::default();

    let paint = {
        let buttons = buttons.clone();
        let selected = selected.clone();
        let theme = theme.clone();
        Rc::new(move || {
            for (index, (button, label)) in buttons.borrow().iter().enumerate() {
                let active = selected.get() == index;
                button.bg(if active { primary } else { Color::TRANSPARENT });
                let fg = if active {
                    theme.text.action.primary.focused
                } else if ACTIONS[index] == "subscribe" {
                    theme.text.base
                } else {
                    theme.text.muted
                };
                label.fg(fg).bg(if active { Color::TRANSPARENT } else { text_bg });
                if active {
                    label.bold();
                } else {
                    label.attributes(Attributes::NONE);
                }
            }
        })
    };
    let run: Rc<dyn Fn(usize)> = {
        let offer = offer.clone();
        Rc::new(bind!(local, |local, index| {
            match ACTIONS[index] {
                "subscribe" => {
                    open_go_url(&local);
                    connect(&local, offer.clone());
                }
                action => {
                    if action == "don't show again" {
                        dont_show_again(&local);
                    }
                    local.dialogs.clear();
                }
            }
        }))
    };
    let step = {
        let selected = selected.clone();
        let paint = paint.clone();
        Rc::new(move |by: i64| {
            let len = ACTIONS.len() as i64;
            selected.set(((selected.get() as i64 + by + len) % len) as usize);
            paint();
        })
    };
    let bind = |key: &str, title: &str, run: Rc<dyn Fn()>| {
        TuiCommand::inline(key, move |_, _| run()).title(title).group("Dialog")
    };
    let confirm: Rc<dyn Fn()> = {
        let run = run.clone();
        let selected = selected.clone();
        Rc::new(move || run(selected.get()))
    };
    let previous: Rc<dyn Fn()> = {
        let step = step.clone();
        Rc::new(move || step(-1))
    };
    let next: Rc<dyn Fn()> = {
        let step = step.clone();
        Rc::new(move || step(1))
    };
    cx.layer(KeymapLayer::new(vec![
        bind("return", "Confirm Go option", confirm),
        bind("left", "Previous Go option", previous.clone()),
        bind("up", "Previous Go option", previous.clone()),
        bind("shift+tab", "Previous Go option", previous),
        bind("right", "Next Go option", next.clone()),
        bind("down", "Next Go option", next.clone()),
        bind("tab", "Next Go option", next),
    ]));

    let button = |index: usize| {
        let label = Text::new(app, ACTIONS[index]);
        let view = View::new(app).padding_x(2).child(&label);
        let hover = selected.clone();
        let paint_hover = paint.clone();
        let run = run.clone();
        view.on_hover(move |_, hovered| {
            if hovered {
                hover.set(index);
                paint_hover();
            }
        });
        view.mouse_pointer(MousePointer::POINTER).on_mouse(move |_, event| {
            if matches!(event.kind, MouseEventKind::Up(_)) {
                run(index);
            }
        });
        buttons.borrow_mut().push((view.clone(), label));
        view
    };

    let inset = if narrow { 2 } else { 3 };
    let root = View::new(app).padding_x(inset).padding_edge(Edge::Bottom, if short { 0 } else { 1 }).gap(if short {
        0
    } else {
        1
    });
    let close = Text::new(app, "esc").fg(theme.text.muted).bg(text_bg);
    let dialogs = cx.dialogs.clone();
    close.mouse_pointer(MousePointer::POINTER).on_mouse(move |_, event| {
        if matches!(event.kind, MouseEventKind::Up(_)) {
            dialogs.clear();
        }
    });
    root.add(
        &View::new(app)
            .row()
            .justify(Justify::SpaceBetween)
            .shrink(0.0)
            .child(&Text::new(app, "Free limit reached").bold().fg(theme.text.base).bg(text_bg))
            .child(&close),
    );
    let used =
        Text::new(app, "You've used today's free messages.").fg(theme.text.muted).bg(text_bg).wrap(WrapMode::Word);
    let pitch = Text::new(app, "OpenCode Go gives you reliable access to the best open-source models for $10/month.")
        .fg(theme.text.muted)
        .bg(text_bg)
        .wrap(WrapMode::Word);
    let link = go_link(app, primary).bg(text_bg).wrap(WrapMode::None);
    let compact = short || height < if narrow { 26 } else { 22 };
    let mut art = None;
    if compact {
        // Reserve the full scroll area to keep the buttons at the bottom.
        let top = if short { 1 } else { height / 4 + 1 };
        let footer_rows = if narrow { ACTIONS.len() as u16 } else { 1 };
        let gaps = if short { 1 } else { 4 };
        let body = height.saturating_sub(top + footer_rows + gaps).max(2);
        let scroll = cx.scroll_box().scrollbars(false).height(u32::from(body)).shrink(1.0);
        scroll.add(&used);
        scroll.add(&pitch);
        scroll.add(&link);
        cx.keep_scroll(&scroll);
        root.add(&scroll);
    } else {
        root.add(&View::new(app).child(&used).child(&pitch));
        let anchor = View::new(app)
            .height(7)
            .padding_edge(Edge::Bottom, 1)
            .align_items(Align::Center)
            .justify(Justify::End)
            .child(&link);
        root.add(&anchor);
        let colors = go_upsell_art::Colors {
            background: base,
            primary,
            logo_base: opencode_tui_ui::theme::tint(base, theme.text.base, 0.62),
        };
        art = Some(go_upsell_art::new(app, colors, &anchor));
    }
    if narrow {
        let column = View::new(app).align_items(Align::Start).shrink(0.0);
        for index in 0..ACTIONS.len() {
            column.add(&button(index));
        }
        root.add(&column);
    } else {
        root.add(
            &View::new(app)
                .row()
                .justify(Justify::SpaceBetween)
                .shrink(0.0)
                .child(&button(0))
                .child(&View::new(app).row().gap(1).child(&button(1)).child(&button(2))),
        );
    }
    paint();
    cx.on_close(opentui::keymap::Disposer::new(move || buttons.borrow_mut().clear()));
    match art {
        Some(art) => View::new(app).child(&art).child(&root),
        None => root,
    }
}

fn dont_show_again(local: &Rc<Local>) {
    local.go_memory.borrow_mut().dont_show = true;
    let Some(storage) = local.storage.clone() else { return };
    local.app.runtime().spawn_blocking(move || {
        let result = storage.update("go-upsell", &json!({}), |draft| {
            if !draft.is_object() {
                *draft = json!({});
            }
            draft["dontShow"] = json!(true);
        });
        if let Err(error) = result {
            log::warn!("go-upsell: {error}");
        }
    });
}

fn open_go_url(local: &Local) {
    if (local.open_url.borrow())(GO_UPSELL_URL).is_err() {
        local
            .toasts
            .show(ToastOptions::new(Variant::Warning, format!("Could not open the browser. Open {GO_URL} manually.")));
    }
}

fn go_link(app: &App, fg: Color) -> Text {
    let link = Text::new(app, vec![GO_URL.fg(fg).link(GO_UPSELL_URL)]);
    crate::features::links::open_on_click(app, &link, GO_UPSELL_URL.to_owned());
    link
}

fn connect(local: &Rc<Local>, offer: Offer) {
    let state = Rc::new_cyclic(|me| Connect {
        local: local.clone(),
        offer,
        ui: RefCell::new(None),
        me: me.clone(),
        phase: Cell::new(ConnectPhase::Loading),
        attempt: RefCell::new(None),
        error: RefCell::new(None),
        checking: Cell::new(false),
        checked_once: Cell::new(false),
        check_error: RefCell::new(None),
        polling_paused: Cell::new(false),
        started: Cell::new(false),
        loading_integrations: Cell::new(false),
        syncing: Cell::new(false),
        settled: Cell::new(false),
        closed: Cell::new(false),
        timer: Cell::new(None),
        wait_started_at: Cell::new(None),
        pending_attempt_id: RefCell::new(None),
    });
    local.dialogs.replace(move |cx| build_connect(cx, &state), None, DialogOptions::default());
}

struct Connect {
    local: Rc<Local>,
    offer: Offer,
    ui: RefCell<Option<ConnectUi>>,
    me: Weak<Connect>,
    phase: Cell<ConnectPhase>,
    attempt: RefCell<Option<IntegrationAttempt>>,
    error: RefCell<Option<(String, ErrorKind)>>,
    checking: Cell<bool>,
    checked_once: Cell<bool>,
    check_error: RefCell<Option<String>>,
    polling_paused: Cell<bool>,
    started: Cell<bool>,
    loading_integrations: Cell<bool>,
    syncing: Cell<bool>,
    settled: Cell<bool>,
    closed: Cell<bool>,
    timer: Cell<Option<TimerId>>,
    wait_started_at: Cell<Option<Instant>>,
    pending_attempt_id: RefCell<Option<IntegrationAttemptID>>,
}

struct ConnectUi {
    cx: Rc<DialogCx>,
    title: Text,
    body: View,
    footer: View,
}

fn build_connect(cx: &Rc<DialogCx>, state: &Rc<Connect>) -> View {
    let app = &cx.app;
    let title = Text::new(app, state.title()).fg(cx.theme.text.base);
    let head = header(cx, HeaderProps { title_view: Some(title.as_any()), ..HeaderProps::default() });
    let body = View::new(app).gap(1);
    let footer_slot = View::new(app);
    *state.ui.borrow_mut() = Some(ConnectUi { cx: cx.clone(), title, body: body.clone(), footer: footer_slot.clone() });
    let cmd = |key: &str, title: &str, run: fn(&Rc<Connect>)| {
        TuiCommand::inline(key, bind!(state, |state, _: Option<&str>, _: Option<&KeyEvent>| run(&state)))
            .title(title)
            .group("Dialog")
    };
    cx.layer(
        KeymapLayer::new(vec![
            cmd("return", "Open authorization URL", |state| state.open_auth()),
            cmd("c", "Copy authorization details", |state| state.copy_auth()),
        ])
        .enabled(Condition::when(bind!(state, |state| {
            state.phase.get() == ConnectPhase::Auth && state.attempt.borrow().is_some()
        }))),
    );
    for (subscribed, title) in [(false, "Open OpenCode Go"), (true, "Browse models")] {
        cx.layer(
            KeymapLayer::new(vec![
                cmd("return", title, |state| state.open()),
                cmd("r", "Check Go subscription", Connect::check_again),
            ])
            .enabled(Condition::when(bind!(state, |state| {
                state.phase.get() == ConnectPhase::Waiting && state.subscribed() == subscribed
            }))),
        );
    }
    cx.layer(
        KeymapLayer::new(vec![cmd("r", "Retry connecting", Connect::retry)])
            .enabled(Condition::when(bind!(state, |state| state.phase.get() == ConnectPhase::Error))),
    );
    cx.on_close(state.local.subscribe(bind!(state, |state| state.on_change())));
    // Closing cancels a pending attempt.
    let closing = state.clone();
    cx.on_dismiss(move || closing.close());
    state.render();
    state.begin();
    layout_view(cx, &head, &body, Some(&footer_slot), DIALOG_INSET, 1)
}

impl Connect {
    fn location(&self) -> Option<LocationQueryInput> {
        self.local.location()
    }

    fn clear_timer(&self) {
        if let Some(timer) = self.timer.take() {
            self.local.app.cancel_timer(timer);
        }
    }

    fn subscribed(&self) -> bool {
        self.local.usage().flatten().is_some_and(|info| info.go.is_some())
    }

    fn title(&self) -> String {
        let fallback = match self.phase.get() {
            ConnectPhase::Waiting => {
                return if self.subscribed() { "OpenCode Go is active" } else { "Waiting for OpenCode Go" }.to_owned();
            }
            ConnectPhase::Error => "Connect OpenCode Console",
            ConnectPhase::Loading | ConnectPhase::Auth => "Connect an integration",
        };
        self.method().map_or_else(|| fallback.to_owned(), |(label, _)| label)
    }

    fn render(&self) {
        let ui = self.ui.borrow();
        let Some(ui) = ui.as_ref() else { return };
        let app = &ui.cx.app;
        let theme = &ui.cx.theme;
        ui.title.set_text(self.title());
        ui.body.clear();
        ui.footer.clear();
        let action = |title: &str, key: &str, run: fn(&Rc<Connect>)| {
            let me = self.me.clone();
            FooterAction::new(title).key(key).on_trigger(bind!(me, |state| run(&state)))
        };
        let attempt = self.attempt.borrow().clone();
        let mut props = FooterProps::default();
        match (self.phase.get(), &attempt) {
            (ConnectPhase::Auth, Some(attempt)) => {
                let link = Text::new(app, vec![attempt.url.as_str().fg(theme.markdown.link).link(attempt.url.clone())])
                    .wrap(WrapMode::Word);
                crate::features::links::open_on_click(app, &link, attempt.url.clone());
                ui.body.add(&link);
                if !attempt.instructions.is_empty() {
                    ui.body.add(&Text::new(app, attempt.instructions.clone()).fg(theme.text.muted));
                }
                ui.body.add(&Text::new(app, "Waiting for authorization…").fg(theme.text.muted));
                let copy =
                    if integration::oauth_code(&attempt.instructions).is_some() { "copy code" } else { "copy link" };
                props.primary = vec![
                    action(copy, "c", |state| state.copy_auth()),
                    action("open link", "enter", |state| state.open_auth()),
                ];
            }
            (ConnectPhase::Waiting, _) => {
                let subscribed = self.subscribed();
                let copy = if subscribed {
                    "No Go model can be selected automatically yet."
                } else {
                    "Finish subscribing to OpenCode Go in your browser, then check again."
                };
                ui.body.add(&Text::new(app, copy).fg(theme.text.muted).wrap(WrapMode::Word));
                if !subscribed {
                    ui.body.add(&go_link(app, theme.markdown.link).wrap(WrapMode::Word));
                }
                match self.check_error.borrow().clone() {
                    Some(message) => {
                        ui.body.add(&Text::new(app, message).fg(theme.text.feedback.error.base).wrap(WrapMode::Word));
                    }
                    None => {
                        let status = if self.polling_paused.get() {
                            "Automatic checks paused. Press r to check again."
                        } else if subscribed {
                            if self.checking.get() {
                                "Checking for Go models…"
                            } else {
                                "We'll keep checking for Go models."
                            }
                        } else if self.checking.get() {
                            "Checking subscription…"
                        } else if self.checked_once.get() {
                            "No active Go subscription found yet. Checking automatically…"
                        } else {
                            "Checking automatically…"
                        };
                        ui.body.add(&Text::new(app, status).fg(theme.text.muted).wrap(WrapMode::Word));
                    }
                }
                props.secondary = vec![action("check again", "r", Connect::check_again).disabled(self.checking.get())];
                let primary = if subscribed { "browse models" } else { "open link" };
                props.primary = vec![action(primary, "enter", |state| state.open())];
            }
            (ConnectPhase::Error, _) => {
                let message = self.error.borrow().as_ref().map(|(msg, _)| msg.clone()).unwrap_or_default();
                ui.body.add(&Text::new(app, message).fg(theme.text.feedback.error.base).wrap(WrapMode::Word));
                ui.body.add(&go_link(app, theme.markdown.link).wrap(WrapMode::Word));
                props.primary = vec![action("retry", "r", Connect::retry)];
            }
            _ => {
                ui.body.add(&Text::new(app, "Starting authorization…").fg(theme.text.muted));
            }
        }
        ui.footer.add(&footer(&ui.cx, props));
        app.request_redraw();
    }

    // The `opencode` integration and its device OAuth method, once the integrations have loaded.
    fn method(&self) -> Option<(String, Vec<Value>)> {
        let integration = self.local.integration("opencode")?;
        integration.methods.into_iter().find_map(|method| match method {
            // The fields as JSON: only `type`, `key`, and `default` matter for the answer.
            IntegrationMethod::Oauth(method) if method.id.0 == "device" => Some((
                method.label,
                method.form.unwrap_or_default().iter().filter_map(|field| serde_json::to_value(field).ok()).collect(),
            )),
            _ => None,
        })
    }

    // The first credential connection has no error status.
    fn valid(&self) -> bool {
        let Some(integration) = self.local.integration("opencode") else { return false };
        integration
            .connections
            .iter()
            .find_map(|connection| match connection {
                ConnectionInfo::Credential(credential) => Some(credential.status.is_none()),
                _ => None,
            })
            .unwrap_or(false)
    }

    fn begin(self: &Rc<Self>) {
        if self.started.get() || self.closed.get() {
            return;
        }
        if self.local.integrations().is_none() {
            if self.loading_integrations.get() {
                return;
            }
            self.loading_integrations.set(true);
            let reload = self.local.reload(Catalog::Integration);
            self.local.app.spawn(
                reload,
                bind!(self, |state, _, result| {
                    state.loading_integrations.set(false);
                    if state.closed.get() {
                        return;
                    }
                    match result {
                        Ok(()) if state.local.integrations().is_some() => state.begin(),
                        Err(error) if state.local.integrations().is_none() => {
                            state.started.set(true);
                            state.fail(error.tui_message(), ErrorKind::Request);
                        }
                        _ => {}
                    }
                }),
            );
            return;
        }
        self.started.set(true);
        if let Some(ui) = self.ui.borrow().as_ref() {
            ui.title.set_text(self.title());
        }
        if self.valid() {
            self.sync(false, SyncSource::Initial, bind!(self, |state| state.reauth()));
            return;
        }
        self.reauth();
    }

    fn on_change(self: &Rc<Self>) {
        if self.closed.get() {
            return;
        }
        // Recover automatically if the opencode integration loads asynchronously after an initial empty list.
        let missing = matches!(*self.error.borrow(), Some((_, ErrorKind::Missing)));
        if self.phase.get() == ConnectPhase::Error && missing && (self.valid() || self.method().is_some()) {
            self.started.set(false);
            *self.error.borrow_mut() = None;
            self.phase.set(ConnectPhase::Loading);
            self.render();
        }
        self.begin();
        if self.closed.get() {
            return;
        }
        if self.phase.get() == ConnectPhase::Waiting {
            if self.valid() && self.go_model().is_some() {
                self.finish();
                return;
            }
            self.render();
            return;
        }
        if let Some(ui) = self.ui.borrow().as_ref() {
            ui.title.set_text(self.title());
        }
    }

    fn reauth(self: &Rc<Self>) {
        if let Some((_, form)) = self.method() {
            self.start_oauth(&form);
            return;
        }
        let message = if self.local.integration("opencode").is_some() { MISSING_METHOD } else { MISSING_INTEGRATION };
        self.fail(message, ErrorKind::Missing);
    }

    fn reset_loading(&self) {
        self.clear_timer();
        self.settled.set(false);
        *self.pending_attempt_id.borrow_mut() = None;
        *self.attempt.borrow_mut() = None;
        *self.error.borrow_mut() = None;
        self.phase.set(ConnectPhase::Loading);
        self.render();
    }

    fn start_oauth(self: &Rc<Self>, form: &[Value]) {
        self.wait_started_at.set(None);
        self.polling_paused.set(false);
        self.reset_loading();
        let mut answer: serde_json::Map<String, Value> = form
            .iter()
            .filter(|field| field["type"] != "external" && !field["default"].is_null())
            .filter_map(|field| Some((field["key"].as_str()?.to_owned(), field["default"].clone())))
            .collect();
        if form.iter().any(|field| field["key"] == "client_id") {
            answer.insert("client_id".to_owned(), Value::String("opencode-tui".to_owned()));
        }
        let input = IntegrationOauthConnectInput {
            integration_id: IntegrationID("opencode".into()),
            location: self.location(),
            method_id: IntegrationMethodID("device".into()),
            answer: (!answer.is_empty()).then(|| serde_json::from_value(Value::Object(answer)).ok()).flatten(),
            label: None,
        };
        let client = self.local.client.clone();
        self.local.app.spawn(
            async move { client.integration_oauth_connect(&input).await },
            bind!(self, |state, _, result| {
                match result {
                    Ok(output) if state.closed.get() => state.cancel(output.data.attempt_id),
                    Ok(output) => {
                        let id = output.data.attempt_id.clone();
                        *state.pending_attempt_id.borrow_mut() = Some(id.clone());
                        *state.attempt.borrow_mut() = Some(output.data);
                        state.phase.set(ConnectPhase::Auth);
                        state.render();
                        state.poll_oauth(id);
                    }
                    Err(error) if !state.closed.get() => state.fail(error.tui_message(), ErrorKind::Request),
                    Err(_) => {}
                }
            }),
        );
    }

    fn poll_oauth(self: &Rc<Self>, attempt: IntegrationAttemptID) {
        let input = IntegrationOauthStatusInput {
            integration_id: IntegrationID("opencode".into()),
            attempt_id: attempt.clone(),
            location: self.location(),
        };
        let client = self.local.client.clone();
        self.local.app.spawn(
            async move {
                let output = client.integration_oauth_status(&input).await.map_err(|error| error.tui_message())?;
                match output.data {
                    IntegrationAttemptStatus::Pending(_) => Ok(false),
                    IntegrationAttemptStatus::Complete(_) => Ok(true),
                    IntegrationAttemptStatus::Failed(failed) => Err(failed.message),
                    _ => Err("Authorization expired. Retry to get a new code.".to_owned()),
                }
            },
            bind!(self, |state, cx, result| {
                if state.closed.get() {
                    return;
                }
                if matches!(result, Ok(false)) {
                    state.timer.set(Some(cx.set_timeout(
                        Duration::from_millis(500),
                        bind!(state, |state, _| {
                            state.timer.set(None);
                            state.poll_oauth(attempt);
                        }),
                    )));
                    return;
                }
                state.settled.set(true);
                *state.pending_attempt_id.borrow_mut() = None;
                match result {
                    Ok(_) => state.sync(true, SyncSource::Initial, bind!(state, |state| state.local.dialogs.clear())),
                    Err(error) => state.fail(error, ErrorKind::Request),
                }
            }),
        );
    }

    fn schedule_wait_poll(self: &Rc<Self>) {
        if self.closed.get() {
            return;
        }
        self.clear_timer();
        let now = self.local.app.now();
        let started = self.wait_started_at.get().unwrap_or_else(|| {
            self.wait_started_at.set(Some(now));
            now
        });
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= WAIT_POLL_MAX {
            self.polling_paused.set(true);
            return;
        }
        self.polling_paused.set(false);
        let interval = if elapsed < WAIT_POLL_BACKOFF { WAIT_POLL } else { WAIT_POLL_SLOW };
        self.timer.set(Some(self.local.app.set_timeout(
            interval,
            bind!(self, |state, _| {
                state.timer.set(None);
                if state.closed.get() || state.phase.get() != ConnectPhase::Waiting {
                    return;
                }
                state.sync(false, SyncSource::Poll, bind!(state, |state| state.reauth()));
            }),
        )));
    }

    // Refreshes usage first, then reloads integrations, models, and providers into the store. `invalid` runs when the
    // dialog is still open and the connection is not valid.
    fn sync(self: &Rc<Self>, announce: bool, source: SyncSource, invalid: impl FnOnce() + 'static) {
        if self.syncing.get() {
            return;
        }
        self.syncing.set(true);
        self.clear_timer();
        if source == SyncSource::Manual {
            *self.check_error.borrow_mut() = None;
            self.wait_started_at.set(Some(self.local.app.now()));
            self.polling_paused.set(false);
        }
        if source != SyncSource::Initial {
            self.checking.set(true);
            self.render();
        }
        // Refresh usage first so the server triggers an opencode provider reload once Go becomes active.
        let usage = self.local.reload(Catalog::UsageLimits);
        self.local.app.spawn(
            usage,
            bind!(self, |state, _, _| {
                if state.closed.get() || state.local.dialogs.is_empty() {
                    state.syncing.set(false);
                    if !state.closed.get() {
                        state.checking.set(false);
                    }
                    return;
                }
                let local = &state.local;
                let reload = futures_util::future::try_join3(
                    local.reload(Catalog::Integration),
                    local.reload(Catalog::Model),
                    local.reload(Catalog::Provider),
                );
                local.app.spawn(
                    reload,
                    bind!(state, |state, _, result| {
                        state.syncing.set(false);
                        if !state.closed.get() {
                            state.checking.set(false);
                        }
                        if state.closed.get() || state.local.dialogs.is_empty() {
                            return;
                        }
                        if let Err(error) = result {
                            if source == SyncSource::Initial {
                                state.local.toasts.show(ToastOptions::new(Variant::Error, error.tui_message()));
                                state.local.dialogs.clear();
                                return;
                            }
                            if source == SyncSource::Manual {
                                *state.check_error.borrow_mut() = Some(error.tui_message());
                            }
                            state.schedule_wait_poll();
                            state.render();
                            return;
                        }
                        if !state.valid() {
                            return invalid();
                        }
                        if announce {
                            let name = state
                                .local
                                .integration("opencode")
                                .map_or("OpenCode Console".to_owned(), |item| item.name);
                            state.local.toasts.show(ToastOptions::new(Variant::Success, format!("Connected {name}")));
                        }
                        if state.finish() {
                            return;
                        }
                        if source == SyncSource::Manual {
                            state.checked_once.set(true);
                        }
                        *state.attempt.borrow_mut() = None;
                        state.phase.set(ConnectPhase::Waiting);
                        state.schedule_wait_poll();
                        state.render();
                    }),
                );
            }),
        );
    }

    fn go_model(&self) -> Option<Model> {
        self.local.models(|models| {
            models
                .iter()
                .find(|item| {
                    item.provider_id.0 == "opencode-go"
                        && !matches!(item.status, ModelInfoStatus::Deprecated)
                        && !GLOBAL_REGION_MODELS.contains(&item.id.as_str())
                })
                .map(|item| Model::new(&item.provider_id.0, &item.id))
        })
    }

    fn finish(&self) -> bool {
        if !(self.offer.can_continue)() {
            self.clear_timer();
            self.closed.set(true);
            self.local.dialogs.clear();
            return true;
        }
        let Some(selected) = self.go_model() else { return false };
        self.clear_timer();
        self.closed.set(true);
        self.local.set(&selected, true);
        self.local.dialogs.clear();
        (self.offer.on_subscribe)();
        true
    }

    fn fail(&self, message: impl Into<String>, kind: ErrorKind) {
        self.clear_timer();
        *self.attempt.borrow_mut() = None;
        *self.error.borrow_mut() = Some((message.into(), kind));
        self.phase.set(ConnectPhase::Error);
        self.render();
    }

    fn cancel(&self, attempt: IntegrationAttemptID) {
        let input = IntegrationOauthCancelInput {
            integration_id: IntegrationID("opencode".into()),
            attempt_id: attempt,
            location: self.location(),
        };
        let client = self.local.client.clone();
        self.local.app.spawn(async move { client.integration_oauth_cancel(&input).await }, |_, _| {});
    }

    fn close(&self) {
        self.closed.set(true);
        self.clear_timer();
        self.ui.borrow_mut().take();
        if self.settled.get() {
            return;
        }
        if let Some(attempt) = self.pending_attempt_id.borrow_mut().take() {
            self.cancel(attempt);
        }
    }

    fn open_auth(&self) {
        let Some(attempt) = self.attempt.borrow().clone() else { return };
        if (self.local.open_url.borrow())(&attempt.url).is_err() {
            self.local
                .toasts
                .show(ToastOptions::new(Variant::Warning, "Could not open the browser. Open the link above manually."));
        }
    }

    fn copy_auth(&self) {
        let Some(attempt) = self.attempt.borrow().clone() else { return };
        integration::copy_oauth(&self.local, &attempt, "Could not copy to the clipboard");
    }

    fn open(&self) {
        if !self.subscribed() {
            open_go_url(&self.local);
            return;
        }
        super::model::show(&self.local, None);
    }

    fn check_again(self: &Rc<Self>) {
        if self.closed.get() || self.syncing.get() {
            return;
        }
        self.sync(false, SyncSource::Manual, bind!(self, |state| state.reauth()));
    }

    fn retry(self: &Rc<Self>) {
        if self.closed.get() {
            return;
        }
        self.started.set(true);
        self.reset_loading();
        let reload = self.local.reload(Catalog::Integration);
        self.local.app.spawn(
            reload,
            bind!(self, |state, _, result| {
                if state.closed.get() {
                    return;
                }
                if let Err(error) = result {
                    state.fail(error.tui_message(), ErrorKind::Request);
                    return;
                }
                state.started.set(false);
                state.begin();
            }),
        );
    }
}
