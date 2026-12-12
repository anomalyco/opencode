//! Transcript errors, usage-limit notices, retries, and free-limit prompt recovery.

use std::collections::HashSet;

use opencode_api::generated::{SessionMessageAssistant, SessionMessageAssistantRetry, SessionStructuredError};
use opencode_util::time::{self, Zone};

use super::list::Context;
use crate::dialogs::{go_upsell, usage};
use crate::prelude::*;

const DAY_MS: f64 = 86_400_000.0;

pub fn message(error: &SessionStructuredError) -> String {
    if !error.message.is_empty() {
        return error.message.clone();
    }
    serde_json::to_string_pretty(error).unwrap_or_else(|_| "unknown error".to_owned())
}

pub struct ExecutionError {
    root: View,
    text: Text,
}

impl ExecutionError {
    pub fn new(cx: &Context<'_>) -> Self {
        let text = Text::new(cx.app, "").fg(cx.theme.text.feedback.error.base);
        let root = View::new(cx.app).padding_edge(Edge::Left, 3).shrink(0.0).child(&text);
        Self { root, text }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn restyle(&self, cx: &Context<'_>) {
        self.text.fg(cx.theme.text.feedback.error.base);
    }

    pub fn update(&self, message: &SessionMessageInfo) {
        if let SessionMessageInfo::Idle(idle) = message
            && let Some(error) = &idle.error
        {
            self.text.set_text(format!("Error: {}", self::message(error)));
        }
    }
}

/// The footer's error: the free-limit notice, a usage-limit notice, or `Error: …`, then the retry line.
pub struct StepError {
    root: View,
    notice: View,
    retry: Retry,
    rendered: RefCell<Option<Notice>>,
}

#[derive(Clone, Debug, PartialEq)]
enum Notice {
    None,
    Plain(String),
    FreeLimit(Option<String>),
    Limit(LimitNotice),
}

#[derive(Clone, Debug, PartialEq)]
pub struct LimitNotice {
    pub title: String,
    pub body: String,
    pub key: Option<String>,
    /// The next steps OpenCode Console offers, as a label and the URL it opens.
    pub links: Vec<(String, String)>,
}

impl StepError {
    pub fn new(cx: &Context<'_>) -> Self {
        let notice = View::new(cx.app).column().visible(false);
        let retry = Retry::new(cx);
        let root = View::new(cx.app).column().shrink(0.0).child(&notice).child(retry.root());
        Self { root, notice, retry, rendered: RefCell::default() }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn restyle(&self, cx: &Context<'_>) {
        self.retry.0.text.fg(cx.theme.text.feedback.warning.base);
        self.rendered.take();
    }

    pub fn update(&self, cx: &Context<'_>, message: &SessionMessageAssistant) {
        self.retry.update(message.retry.as_ref());
        let interrupted = message.error.as_ref().is_some_and(|error| error.message == "Step interrupted");
        let notice = match &message.error {
            Some(error) if !interrupted && message.retry.is_none() => {
                if error.r#type == "provider.free-limit" {
                    Notice::FreeLimit(free_limit_reset(
                        error.retry_after_ms.map(|delay| delay as f64),
                        message.time.completed.unwrap_or(message.time.created),
                        now(),
                    ))
                } else if let Some(limit) = limit_notice(cx, message, error) {
                    Notice::Limit(limit)
                } else {
                    Notice::Plain(format!("Error: {}", self::message(error)))
                }
            }
            _ => Notice::None,
        };
        if self.rendered.borrow().as_ref() == Some(&notice) {
            return;
        }
        let theme = cx.theme;
        let app = cx.app;
        let (muted, base) = (theme.text.muted, theme.text.base);
        self.notice.clear();
        self.notice.visible(notice != Notice::None);
        match &notice {
            Notice::None => {}
            Notice::Plain(text) => {
                self.notice.add(
                    &View::new(app)
                        .padding_edge(Edge::Left, 3)
                        .child(&Text::new(app, text.as_str()).fg(theme.text.feedback.error.base)),
                );
            }
            Notice::FreeLimit(reset) => {
                let first = match reset {
                    Some(reset) => {
                        format!("You've used today's free messages. They reset at {reset}.")
                    }
                    None => "You've used today's free messages.".to_owned(),
                };
                let second = vec![
                    Span::styled("Upgrade to OpenCode Go → ", Style::new().fg(muted)),
                    Span::styled("/connect", Style::new().fg(base)),
                    Span::styled(" · Switch model → ", Style::new().fg(muted)),
                    Span::styled("/models", Style::new().fg(base)),
                ];
                self.notice.add(
                    &View::new(app)
                        .column()
                        .padding_edge(Edge::Left, 3)
                        .child(&Text::new(app, first).fg(muted))
                        .child(&Text::new(app, second).fg(muted)),
                );
            }
            Notice::Limit(limit) => {
                let mut body = vec![Span::styled(limit.body.clone(), Style::new().fg(muted))];
                if let Some(key) = &limit.key {
                    body.push(Span::styled(" ", Style::new().fg(muted)));
                    body.push(Span::styled(key.clone(), Style::new().fg(base)));
                    body.push(Span::styled(" to continue.", Style::new().fg(muted)));
                }
                let view = View::new(app)
                    .column()
                    .margin_edge(Edge::Left, 2)
                    .border(BorderStyle::Heavy)
                    .border_sides(Sides::LEFT)
                    .border_color(theme.border.base)
                    .padding_edge(Edge::Left, 1)
                    .padding_edge(Edge::Top, 1)
                    .padding_edge(Edge::Bottom, 1)
                    .child(&Text::new(app, limit.title.as_str()).fg(base))
                    .child(&Text::new(app, body).fg(muted).wrap(WrapMode::Word));
                if !limit.links.is_empty() {
                    let links = View::new(app).column().padding_edge(Edge::Top, 1);
                    for (index, (label, href)) in limit.links.iter().enumerate() {
                        let item = View::new(app).column();
                        if index > 0 {
                            item.padding_edge(Edge::Top, 1);
                        }
                        links.add(
                            &item
                                .child(&Text::new(app, label.as_str()).fg(muted).wrap(WrapMode::Word))
                                .child(&Text::new(app, href.as_str()).fg(base)),
                        );
                    }
                    view.add(&links);
                }
                self.notice.add(&view);
            }
        }
        *self.rendered.borrow_mut() = Some(notice);
    }
}

pub struct Retry(Rc<RetryInner>);

struct RetryInner {
    app: App,
    root: View,
    text: Text,
    retry: RefCell<Option<SessionMessageAssistantRetry>>,
    timer: Cell<Option<TimerId>>,
    this: Weak<RetryInner>,
}

impl Retry {
    fn new(cx: &Context<'_>) -> Self {
        let text = Text::new(cx.app, "").fg(cx.theme.text.feedback.warning.base);
        let root = View::new(cx.app).padding_edge(Edge::Left, 3).visible(false).child(&text);
        Self(Rc::new_cyclic(|this| RetryInner {
            app: cx.app.clone(),
            root,
            text,
            retry: RefCell::default(),
            timer: Cell::new(None),
            this: this.clone(),
        }))
    }

    fn root(&self) -> &View {
        &self.0.root
    }

    fn update(&self, retry: Option<&SessionMessageAssistantRetry>) {
        if self.0.retry.borrow().as_ref() == retry {
            return;
        }
        *self.0.retry.borrow_mut() = retry.cloned();
        if let Some(timer) = self.0.timer.take() {
            self.0.app.cancel_timer(timer);
        }
        self.0.root.visible(retry.is_some());
        if self.0.render() > 0 {
            self.0.timer.set(Some(self.0.app.set_interval(
                Duration::from_secs(1),
                bind!(self.0.this, |inner, _| {
                    if inner.render() == 0
                        && let Some(timer) = inner.timer.take()
                    {
                        inner.app.cancel_timer(timer);
                    }
                }),
            )));
        }
    }
}

impl Drop for Retry {
    fn drop(&mut self) {
        if let Some(timer) = self.0.timer.take() {
            self.0.app.cancel_timer(timer);
        }
    }
}

impl RetryInner {
    fn render(&self) -> u64 {
        let Some(retry) = self.retry.borrow().clone() else { return 0 };
        let seconds = ((retry.at - now()) / 1000.0).ceil().max(0.0) as u64;
        let when = if seconds > 0 { format!("Retrying in {seconds}s") } else { "Retry due".to_owned() };
        self.text.set_text(format!("⚠ {when} · attempt {} · {}", retry.attempt, retry.error.message));
        seconds
    }
}

/// `useLimitNotice`: why a turn stopped at a usage limit or for lack of credits, and how to go on.
fn limit_notice(
    cx: &Context<'_>,
    message: &SessionMessageAssistant,
    error: &SessionStructuredError,
) -> Option<LimitNotice> {
    let local = &cx.tui.local;
    let body = error.response.as_ref().map(|response| response.body.as_str());
    let reset = body.and_then(refusal_reset).or_else(|| {
        retry_reset(
            error.retry_after_ms.map(|delay| delay as f64),
            message.time.completed.unwrap_or(message.time.created),
        )
    });
    let resets = reset.map_or_else(String::new, |at| format!("Resets {}. ", usage::format_reset(at)));
    let key = Some(cx.keys.model_list.clone().unwrap_or_else(|| "/models".to_owned()));
    let name = local.models(|models| {
        models
            .iter()
            .find(|model| model.provider_id == message.model.provider_id && model.id == message.model.id)
            .map_or_else(|| message.model.id.clone(), |model| model.name.clone())
    });
    let from_console = local
        .provider(message.model.provider_id.as_str())
        .is_some_and(|provider| provider.integration_id.as_ref().is_some_and(|id| id.0 == "opencode"));
    if let Some(mut notice) = go_notice(error, &resets, from_console) {
        notice.key = key;
        return Some(notice);
    }
    match error.r#type.as_str() {
        "provider.go-limit" => {
            let title = match body.and_then(|body| json_string(body, "limitName")) {
                Some(limit) => format!("OpenCode Go {limit} usage limit reached"),
                None => "OpenCode Go usage limit reached".to_owned(),
            };
            let link = match body.and_then(|body| json_string(body, "workspace")).filter(|id| valid_workspace(id)) {
                Some(workspace) => format!("https://opencode.ai/console/{workspace}/go"),
                None => "https://opencode.ai/console".to_owned(),
            };
            Some(LimitNotice {
                title,
                body: format!("{resets}Switch to a free model with"),
                key,
                links: vec![("Or turn on Extra Usage on your Go page to keep going now:".to_owned(), link)],
            })
        }
        "provider.model-budget-limit" => Some(LimitNotice {
            title: format!("{name} usage limit reached"),
            body: format!("{resets}Switch model with"),
            key,
            links: Vec::new(),
        }),
        "provider.budget-limit" => Some(LimitNotice {
            title: "Usage limit reached".to_owned(),
            body: format!("{resets}Paid models are paused. Switch to a free model with"),
            key,
            links: Vec::new(),
        }),
        _ if error.status == Some(402)
            && usage::served_by_console(local.provider(message.model.provider_id.as_str()).as_ref()) =>
        {
            let workspace = local.usage().flatten().and_then(|info| info.workspace.and_then(|w| w.name));
            Some(LimitNotice {
                title: format!("{} is out of credits", workspace.as_deref().unwrap_or("Your workspace")),
                body: "Paid models are paused until an admin adds credits in OpenCode Console.".to_owned(),
                key: None,
                links: Vec::new(),
            })
        }
        _ => None,
    }
}

/// `goNotice`: a Go refusal's own title and next steps from the metadata OpenCode Console sends. None when Console
/// offers no step a plain member or service key can take, so the usage notice or error line before it stays.
fn go_notice(error: &SessionStructuredError, resets: &str, from_console: bool) -> Option<LimitNotice> {
    // Console's free limit says the workspace has Go while this client is still on a free model: the fix is to pick a
    // Go model, not a step in Console's metadata.
    if error.r#type == "provider.go-active" {
        return Some(LimitNotice {
            title: "OpenCode Go is active".to_owned(),
            body: "Switch to an OpenCode Go model with".to_owned(),
            key: None,
            links: Vec::new(),
        });
    }
    let funding = error.status == Some(402) && from_console;
    if !funding && error.r#type != "provider.go-limit" && error.r#type != "provider.go-access" {
        return None;
    }
    let refusal = Refusal::decode(error.response.as_ref().map(|response| response.body.as_str()))?;
    let plan = match refusal.product.as_deref() {
        Some("go-teams") => "Go Teams",
        Some("go-plus") => "Go Plus",
        _ => "Go",
    };
    let links = refusal.links(plan);
    let offered = !links.is_empty();
    let admin = |text: &str| if offered { String::new() } else { format!("{text} ") };
    if funding {
        let source = refusal.source.as_deref()?;
        if !offered && refusal.workspace.is_none() {
            return None;
        }
        let go = source == "go_balance";
        return Some(LimitNotice {
            title: if go { "OpenCode Go limit used up" } else { "Your balance is empty" }.to_owned(),
            body: format!(
                "{}{}Switch to a free model with",
                if go { "Your balance has run out. " } else { "" },
                admin("An owner or admin can add balance.")
            ),
            key: None,
            links,
        });
    }
    if error.r#type == "provider.go-limit" {
        if !offered && refusal.workspace.is_none() {
            return None;
        }
        let title = match refusal.limit_name.as_deref().filter(|name| !name.is_empty()) {
            Some("5 hour") => format!("OpenCode {plan} 5-hour limit reached"),
            Some(name) => format!("OpenCode {plan} {name} limit reached"),
            None => format!("OpenCode {plan} limit reached"),
        };
        return Some(LimitNotice {
            title,
            body: format!("{resets}{}Switch to a free model with", admin("An owner or admin can turn on Use balance.")),
            key: None,
            links,
        });
    }
    if !offered {
        return None;
    }
    let (title, text) = match refusal.reason.as_deref() {
        Some("ended") => (format!("OpenCode {plan} has ended"), "Your sessions and settings are unchanged.".to_owned()),
        Some("paused") => match refusal.resumes_at {
            Some(at) => (
                format!("OpenCode {plan} is paused until {}", Zone::Local.at(at as i64)?.month_day()),
                "It resumes on its own then.".to_owned(),
            ),
            None => (format!("OpenCode {plan} is paused"), "It resumes on its own at the end of the pause.".to_owned()),
        },
        Some("lapsed") => (
            format!("OpenCode {plan} is waiting for its renewal"),
            if refusal.action.as_ref().is_some_and(|action| action.kind == GoActionKind::Pay) {
                format!("{plan} comes back as soon as next month is paid.")
            } else {
                format!("{plan} comes back once the payment method is updated.")
            },
        ),
        _ => return None,
    };
    Some(LimitNotice { title, body: format!("{text} Switch to a free model with"), key: None, links })
}

/// OpenCode Console's Go refusal (`GoRefusal` in `packages/schema/src/go-refusal.ts`): the top-level `metadata`
/// of an error body.
struct Refusal {
    workspace: Option<String>,
    reason: Option<String>,
    resumes_at: Option<f64>,
    limit_name: Option<String>,
    product: Option<String>,
    source: Option<String>,
    action: Option<GoAction>,
    secondary: Option<GoAction>,
}

struct GoAction {
    kind: GoActionKind,
    url: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GoActionKind {
    Renew,
    Pay,
    UpdatePayment,
    Resume,
    ExtraUsage,
    Upgrade,
    AddBalance,
}

impl GoActionKind {
    fn parse(kind: &str) -> Option<Self> {
        Some(match kind {
            "renew" => Self::Renew,
            "pay" => Self::Pay,
            "update_payment" => Self::UpdatePayment,
            "resume" => Self::Resume,
            "extra_usage" => Self::ExtraUsage,
            "upgrade" => Self::Upgrade,
            "add_balance" => Self::AddBalance,
            _ => return None,
        })
    }

    fn label(self, plan: &str) -> String {
        match self {
            Self::Renew => format!("Renew {plan}"),
            Self::Pay => "Pay for next month".to_owned(),
            Self::UpdatePayment => "Update payment method".to_owned(),
            Self::Resume => format!("Resume {plan}"),
            Self::ExtraUsage => "Turn on Use balance".to_owned(),
            Self::Upgrade => "Upgrade to Go Plus".to_owned(),
            Self::AddBalance => "Add balance".to_owned(),
        }
    }
}

impl Refusal {
    /// A field of the wrong shape reads as absent, and a body without a `metadata` object is no refusal at all.
    fn decode(body: Option<&str>) -> Option<Self> {
        let parsed: serde_json::Value = serde_json::from_str(body?).ok()?;
        let metadata = parsed.get("metadata")?.as_object()?;
        let text = |key: &str| metadata.get(key).and_then(serde_json::Value::as_str).map(str::to_owned);
        Some(Self {
            workspace: text("workspace").filter(|workspace| valid_workspace(workspace)),
            reason: text("reason"),
            resumes_at: text("resumesAt").and_then(|at| time::parse_rfc3339(&at)).map(|at| at as f64),
            limit_name: text("limitName"),
            product: text("product"),
            source: text("source").filter(|source| matches!(source.as_str(), "go_balance" | "balance")),
            action: console_action(metadata.get("action")),
            secondary: console_action(metadata.get("secondary")),
        })
    }

    /// The steps Console offers, labelled for `plan`.
    fn links(&self, plan: &str) -> Vec<(String, String)> {
        [self.action.as_ref(), self.secondary.as_ref()]
            .into_iter()
            .flatten()
            .map(|action| (format!("{}:", action.kind.label(plan)), action.url.clone()))
            .collect()
    }
}

/// Any provider can send an error body, so only an action that opens OpenCode Console is offered.
fn console_action(value: Option<&serde_json::Value>) -> Option<GoAction> {
    let value = value?;
    let kind = GoActionKind::parse(value.get("kind")?.as_str()?)?;
    let url = opencode_api::js::parse_url(value.get("url")?.as_str()?).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    (host == "opencode.ai" || host.ends_with(".opencode.ai")).then(|| GoAction { kind, url: url.to_string() })
}

/// `GoRefusal`'s workspace: an `org_` or `wrk_` ID.
fn valid_workspace(workspace: &str) -> bool {
    ["org_", "wrk_"].iter().any(|prefix| {
        workspace.strip_prefix(prefix).is_some_and(|rest| {
            !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        })
    })
}

pub fn free_limit_reset(delay: Option<f64>, base: f64, now: f64) -> Option<String> {
    let delay = delay.filter(|delay| delay.is_finite() && *delay >= 0.0 && *delay <= 7.0 * DAY_MS)?;
    let at = base + delay;
    let date = Zone::Local.at(at as i64)?;
    let today = Zone::Local.at(now as i64)?;
    let time = date.short_time();
    if date.date == today.date && at - now < DAY_MS {
        return Some(time);
    }
    Some(format!("{time} · {}", date.numeric_date()))
}

fn refusal_reset(body: &str) -> Option<f64> {
    let at = json_string(body, "resetsAt")?;
    time::parse_rfc3339(at).map(|at| at as f64)
}

/// `retryReset`: `retry-after` from `base`; nothing past 45 days, as a bad header.
fn retry_reset(delay: Option<f64>, base: f64) -> Option<f64> {
    let delay = delay.filter(|delay| delay.is_finite() && *delay >= 0.0 && *delay <= 45.0 * DAY_MS)?;
    Some(base + delay)
}

/// Extract the first string value for `key` from `body`.
fn json_string<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut rest = body;
    while let Some(at) = rest.find(&needle) {
        rest = &rest[at + needle.len()..];
        let value = rest.trim_start();
        let Some(value) = value.strip_prefix(':') else { continue };
        let Some(value) = value.trim_start().strip_prefix('"') else { continue };
        let end = value.find('"')?;
        if end > 0 {
            return Some(&value[..end]);
        }
    }
    None
}

pub fn now() -> f64 {
    time::now_ms() as f64
}

/// The free-limit and Go-limit stops (`session.step.failed`): restore the stopped prompt when the prompt is empty, and
/// offer OpenCode Go on the first free-limit stop of a day. Only stops seen live count: an error that is already
/// there when a message first shows is history.
#[derive(Default)]
pub struct LimitWatch {
    /// Assistant messages seen while they had no error.
    live: RefCell<HashSet<String>>,
    handled: RefCell<HashSet<String>>,
}

/// A limit stop to act on once the store is unlocked.
pub struct Stop {
    recalled: Option<String>,
    /// The free limit's reset time, for the Go offer; `None` for a Go limit, which only restores the prompt.
    offer: Option<Option<String>>,
}

impl Stop {
    pub fn run(self, tui: &Tui) {
        stopped(tui, self.recalled, self.offer);
    }
}

impl LimitWatch {
    /// The new limit stops among the visible messages, after a store flush.
    pub fn check(&self, messages: &[SessionMessageInfo], pending: &dyn Fn(&str) -> bool) -> Vec<Stop> {
        let mut stops = Vec::new();
        for (index, message) in messages.iter().enumerate() {
            let SessionMessageInfo::Assistant(assistant) = message else { continue };
            let Some(error) = &assistant.error else {
                if !self.live.borrow().contains(assistant.id.as_str()) {
                    self.live.borrow_mut().insert(assistant.id.0.clone());
                }
                continue;
            };
            let free = error.r#type == "provider.free-limit";
            if !(free || error.r#type == "provider.go-limit" || error.r#type == "provider.go-access")
                || !self.live.borrow().contains(assistant.id.as_str())
                || !self.handled.borrow_mut().insert(assistant.id.0.clone())
            {
                continue;
            }
            // The prompt that stopped: the last user message of the turn not still waiting in the inbox.
            let recalled = messages[..index]
                .iter()
                .rev()
                .take_while(|item| !matches!(item, SessionMessageInfo::Shell(_) | SessionMessageInfo::Idle(_)))
                .find_map(|item| match item {
                    SessionMessageInfo::User(user) if !pending(user.id.as_str()) => Some(user.text.clone()),
                    _ => None,
                });
            let reset = free_limit_reset(
                error.retry_after_ms.map(|delay| delay as f64),
                assistant.time.completed.unwrap_or(assistant.time.created),
                now(),
            );
            stops.push(Stop { recalled, offer: free.then_some(reset) });
        }
        stops
    }
}

fn stopped(tui: &Tui, recalled: Option<String>, offer: Option<Option<String>>) {
    let Some(textarea) = tui.textarea.borrow().clone() else { return };
    if !textarea.text().trim().is_empty() {
        return;
    }
    if let Some(text) = &recalled {
        textarea.set_text(text);
    }
    let Some(reset) = offer else { return };
    if tui.dialogs.is_open() {
        return;
    }
    let expected = textarea.text();
    let weak = tui.weak();
    let check = textarea.clone();
    go_upsell::offer(
        &tui.local,
        go_upsell::Offer {
            reset,
            can_continue: Rc::new(move || weak.upgrade().is_some() && check.text() == expected),
            on_subscribe: Rc::new(bind!(tui, |tui| {
                tui.keymap.dispatch("prompt.submit", None);
            })),
        },
        now(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencode_api::generated::SessionStructuredErrorResponse;

    #[test]
    fn free_limit_reset_drops_bad_delays() {
        assert_eq!(free_limit_reset(None, 0.0, 0.0), None);
        assert_eq!(free_limit_reset(Some(-1.0), 0.0, 0.0), None);
        assert_eq!(free_limit_reset(Some(8.0 * DAY_MS), 0.0, 0.0), None);
        let far = free_limit_reset(Some(2.0 * DAY_MS), 1_768_478_400_000.0, 1_768_478_400_000.0).unwrap();
        assert!(far.contains(" · "), "{far}");
        // `Locale.time` under Bun puts an ASCII space before AM/PM.
        assert!(far.contains(" AM") || far.contains(" PM"), "{far:?}");
    }

    fn refusal(r#type: &str, status: i64, body: &str) -> SessionStructuredError {
        SessionStructuredError {
            r#type: r#type.to_owned(),
            message: "refused".to_owned(),
            status: Some(status),
            response: Some(SessionStructuredErrorResponse { body: body.to_owned() }),
            retry_after_ms: None,
        }
    }

    #[test]
    fn a_console_402_balance_refusal_names_the_go_balance() {
        let error = refusal(
            "provider",
            402,
            r#"{"metadata":{"source":"go_balance","workspace":"wrk_1","action":{"kind":"add_balance","url":"https://opencode.ai/console/wrk_1/go"}}}"#,
        );
        let notice = go_notice(&error, "", true).unwrap();
        assert_eq!(notice.title, "OpenCode Go limit used up");
        assert_eq!(notice.body, "Your balance has run out. Switch to a free model with");
        assert_eq!(notice.links, [("Add balance:".to_owned(), "https://opencode.ai/console/wrk_1/go".to_owned())]);
        // The same body from a provider that is not OpenCode Console stays a plain error.
        assert!(go_notice(&error, "", false).is_none());

        // API billing's empty balance keeps the Go wording off, and says who can add balance to a member.
        let balance = refusal("provider", 402, r#"{"metadata":{"source":"balance","workspace":"wrk_1"}}"#);
        let notice = go_notice(&balance, "", true).unwrap();
        assert_eq!(notice.title, "Your balance is empty");
        assert_eq!(notice.body, "An owner or admin can add balance. Switch to a free model with");
        assert!(notice.links.is_empty());

        // A source this client does not know yet is no Go balance notice at all.
        let unknown = refusal("provider", 402, r#"{"metadata":{"source":"future","workspace":"wrk_1"}}"#);
        assert!(go_notice(&unknown, "", true).is_none());
    }

    #[test]
    fn a_go_active_refusal_names_the_model_switch() {
        let notice = go_notice(&refusal("provider.go-active", 429, ""), "", false).unwrap();
        assert_eq!(notice.title, "OpenCode Go is active");
        assert_eq!(notice.body, "Switch to an OpenCode Go model with");
        assert!(notice.links.is_empty());
    }

    #[test]
    fn go_plus_names_itself_in_titles_and_steps() {
        let limit = refusal(
            "provider.go-limit",
            429,
            r#"{"metadata":{"workspace":"wrk_1","limitName":"weekly","product":"go-plus","action":{"kind":"extra_usage","url":"https://opencode.ai/console/wrk_1/go"}}}"#,
        );
        let notice = go_notice(&limit, "Resets Jan 15, 8:00 PM. ", false).unwrap();
        assert_eq!(notice.title, "OpenCode Go Plus weekly limit reached");
        assert_eq!(notice.body, "Resets Jan 15, 8:00 PM. Switch to a free model with");

        let ended = refusal(
            "provider.go-access",
            403,
            r#"{"metadata":{"reason":"ended","product":"go-plus","action":{"kind":"renew","url":"https://opencode.ai/console/wrk_1/go"}}}"#,
        );
        let notice = go_notice(&ended, "", false).unwrap();
        assert_eq!(notice.title, "OpenCode Go Plus has ended");
        assert_eq!(notice.links, [("Renew Go Plus:".to_owned(), "https://opencode.ai/console/wrk_1/go".to_owned())]);
    }

    #[test]
    fn a_lapsed_go_says_how_it_comes_back() {
        let body = |kind: &str| {
            format!(
                r#"{{"metadata":{{"reason":"lapsed","product":"go","action":{{"kind":"{kind}","url":"https://opencode.ai/go"}}}}}}"#
            )
        };
        let pay = go_notice(&refusal("provider.go-access", 403, &body("pay")), "", false).unwrap();
        assert_eq!(pay.body, "Go comes back as soon as next month is paid. Switch to a free model with");
        assert_eq!(pay.links, [("Pay for next month:".to_owned(), "https://opencode.ai/go".to_owned())]);

        let update = go_notice(&refusal("provider.go-access", 403, &body("update_payment")), "", false).unwrap();
        assert_eq!(update.body, "Go comes back once the payment method is updated. Switch to a free model with");
        assert_eq!(update.links, [("Update payment method:".to_owned(), "https://opencode.ai/go".to_owned())]);
    }

    #[test]
    fn go_steps_open_only_opencode_console() {
        for action in [
            r#"{"kind":"renew","url":"https://elsewhere.example/go"}"#,
            r#"{"kind":"renew","url":"https://user:secret@opencode.ai/go"}"#,
            r#"{"kind":"renew","url":"http://opencode.ai/go"}"#,
            r#"{"kind":"teleport","url":"https://opencode.ai/go"}"#,
        ] {
            let body = format!(r#"{{"metadata":{{"reason":"ended","product":"go","action":{action}}}}}"#);
            assert!(go_notice(&refusal("provider.go-access", 403, &body), "", false).is_none(), "{action}");
        }
    }

    /// The simulation clock reads `OPENCODE_DRIVE_NOW` once per process; set it in a child.
    #[test]
    fn screens_read_the_sim_clock() {
        const FIXED: f64 = 1_600_000_000_000.0;
        if std::env::var_os("OPENCODE_RS_CLOCK_CHILD").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "routes::session::messages::errors::tests::screens_read_the_sim_clock"])
                .env("OPENCODE_RS_CLOCK_CHILD", "1")
                .env("OPENCODE_DRIVE_NOW", (FIXED as i64).to_string())
                .env("TZ", "UTC")
                .output()
                .unwrap();
            let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}\n{stderr}");
            return;
        }
        let rows = [
            ("the session list, open and stash dialogs", crate::dialogs::session_list::now_ms as fn() -> f64),
            ("the free-limit reset", now),
        ];
        for (screen, clock) in rows {
            assert!((clock() - FIXED).abs() < 60_000.0, "{screen}: {}", clock());
        }
        let reset = free_limit_reset(Some(60_000.0), FIXED, now()).unwrap();
        assert!(!reset.contains(" · "), "{reset}");
    }
}
