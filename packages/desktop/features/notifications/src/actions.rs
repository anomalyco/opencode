//! Toasts you answer where you are: a permission's Allow once, Allow always and Deny, and a
//! one-question form's choices or a text box, on the request's notification (Windows; macOS
//! takes the same `Ask` once `rune_notify` builds its categories). A button answers through the
//! window that posted the toast, as its dock would, without bringing the app forward; the
//! answer takes the toast out everywhere ([`crate::answered`]). Anything the toast can't
//! answer whole (several questions, a request the window no longer holds) opens the session
//! instead, as a click on the toast does.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use opencode_kit::model::{FieldKind, Pending};
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use serde_json::{Value, json};

use crate::host::{NotificationReply, NotificationsHost};

/// What a request's toast can answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// A tool wants to run: `what` is the action and what it acts on.
    Permission { request: String, what: String },
    /// One question: its field and how it's answered.
    Question { request: String, title: String, field: String, choice: Choice },
    /// A form the toast doesn't answer: it opens.
    Form { request: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    /// Free words, in a text box.
    Text,
    /// One of these (value, label), a button each; `own`: or the person's own words, in a text box.
    Options { options: Vec<(String, String)>, own: bool },
    Boolean,
}

/// Windows shows at most five buttons: four choices, or three and the text box's send.
const OPTIONS: usize = 4;
/// What the toast's second line shows of a command, at most.
const WHAT: usize = 160;

impl Ask {
    pub fn request(&self) -> &str {
        match self {
            Ask::Permission { request, .. } | Ask::Question { request, .. } | Ask::Form { request } => request,
        }
    }
}

/// Builds an actionable toast [`Ask`] from an already-parsed [`Pending`] request.
pub(crate) fn ask_from_pending(pending: &Pending) -> Ask {
    match pending {
        // Open the session so unattended automations (full command/code and schedule) cannot be
        // approved blindly from a clipped OS toast.
        Pending::Permission { id, automation: Some(_), .. } => Ask::Form { request: id.clone() },
        Pending::Permission { id, action, resources, .. } => {
            let what = if resources.is_empty() {
                action.clone()
            } else {
                format!("{action}: {}", resources.join(", "))
            };
            Ask::Permission { request: id.clone(), what: clip(&what) }
        }
        Pending::Form { id, secret: Some(_), .. } => Ask::Form { request: id.clone() },
        Pending::Form { id, title, fields, .. } => {
            let [f] = fields.as_slice() else {
                return Ask::Form { request: id.clone() };
            };
            let choice = match f.kind {
                FieldKind::Boolean => Choice::Boolean,
                FieldKind::Text if f.options.is_empty() => Choice::Text,
                FieldKind::Text if f.options.len() + usize::from(f.custom) <= OPTIONS => Choice::Options {
                    options: f.options.iter().map(|o| (o.value.clone(), o.label.clone())).collect(),
                    own: f.custom,
                },
                _ => return Ask::Form { request: id.clone() },
            };
            // The question itself, else its field's name, else the form's.
            let title = [&f.description, &f.title, title].into_iter().find(|t| !t.is_empty()).cloned().unwrap_or_default();
            Ask::Question { request: id.clone(), title: clip(&title), field: f.key.clone(), choice }
        }
    }
}

/// The ask a `permission.asked` or `form.created` event carries.
pub fn ask(ty: &str, data: &Value) -> Option<Ask> {
    match ty {
        "permission.asked" => Some(ask_from_pending(&opencode_kit::model::parse_permission(data)?)),
        "form.created" => Some(ask_from_pending(&opencode_kit::model::parse_form(data)?)),
        _ => None,
    }
}

/// The toast's text under its title: the session, then what it asks.
pub fn body(session: &str, ask: &Ask) -> String {
    match ask {
        Ask::Permission { what, .. } if !what.is_empty() => format!("{session}\n{what}"),
        Ask::Question { title, .. } if !title.is_empty() => format!("{session}\n{title}"),
        _ => session.to_owned(),
    }
}

/// `n` with the ask's buttons and what they answer.
pub fn buttons(n: rune_notify::Notification, ask: &Ask) -> rune_notify::Notification {
    let n = n.info("request", ask.request());
    match ask {
        Ask::Permission { .. } => n
            .info("kind", "permission")
            .action("once", opencode_i18n::t!("ui.permission.allowOnce"))
            .action("always", opencode_i18n::t!("ui.permission.allowAlways"))
            .action("reject", opencode_i18n::t!("ui.permission.deny")),
        Ask::Question { field, choice, .. } => {
            let n = n.info("kind", "question").info("field", field);
            match choice {
                Choice::Text => n.reply("answer", opencode_i18n::t!("ui.question.custom.placeholder"), opencode_i18n::t!("common.submit")),
                Choice::Boolean => n
                    .action("true", opencode_i18n::t!("provider.connect.form.yes"))
                    .action("false", opencode_i18n::t!("provider.connect.form.no")),
                Choice::Options { options, own } => {
                    let n = options.iter().fold(n, |n, (value, label)| n.action(format!("pick:{value}"), label));
                    if *own {
                        n.reply("answer", opencode_i18n::t!("ui.question.custom.placeholder"), opencode_i18n::t!("common.submit"))
                    } else {
                        n
                    }
                }
            }
        }
        Ask::Form { .. } => n,
    }
}

/// Click held in the process-wide click queue alongside its [`WaitState`], so any window
/// claiming or re-queueing an orphaned click inherits its remaining deadline and retry pacing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QueuedClick {
    pub(crate) click: rune_notify::Click,
    pub(crate) wait: WaitState,
}

impl QueuedClick {
    pub(crate) fn new(click: rune_notify::Click) -> Self {
        Self { click, wait: WaitState::Idle }
    }
}

/// Clicks from any thread, for whichever window they're for ([`take`]), paired with
/// their retry [`WaitState`] so orphaned clicks keep their deadline across windows.
static CLICKS: Mutex<Vec<QueuedClick>> = Mutex::new(Vec::new());
/// Fast-path gate mirroring `!CLICKS.is_empty()` so idle polls skip locking [`CLICKS`].
/// Mutated only while holding [`CLICKS`].
static HAS_CLICKS: AtomicBool = AtomicBool::new(false);

/// Appends a queued click and sets [`HAS_CLICKS`] (`Release`) while holding [`CLICKS`].
pub(crate) fn push_queued(queued: QueuedClick) {
    let mut all = CLICKS.lock().unwrap_or_else(|e| e.into_inner());
    all.push(queued);
    HAS_CLICKS.store(true, Ordering::Release);
}

/// The queued clicks for this window: those it posted, and those whose window is gone,
/// carrying any in-flight [`WaitState`].
pub(crate) fn take_queued(host: &dyn NotificationsHost) -> Vec<QueuedClick> {
    if !HAS_CLICKS.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut all = CLICKS.lock().unwrap_or_else(|e| e.into_inner());
    if all.is_empty() {
        HAS_CLICKS.store(false, Ordering::Relaxed);
        return Vec::new();
    }
    let window_id = host.window_id();
    let mine = |q: &QueuedClick| {
        let c = &q.click;
        let orphan = |w: &str| w.is_empty() || !host.window_exists(w);
        // An extension toast's click goes to the window that posted it, or else to one whose
        // engine runs extensions: a window without one would drop it.
        if c.get("kind") == Some("extension") {
            return c.get("window").is_some_and(|w| w == window_id) || (c.get("window").is_none_or(orphan) && host.takes_extension_clicks());
        }
        if c.get("kind") == Some("plugin") {
            return c.get("window").is_some_and(|w| w == window_id) || c.get("window").is_none_or(orphan);
        }
        c.get("window").is_none_or(|w| w == window_id || orphan(w))
    };
    let (taken, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut *all).into_iter().partition(mine);
    *all = kept;
    if all.is_empty() {
        HAS_CLICKS.store(false, Ordering::Relaxed);
    }
    taken
}

/// The clicks for this window: those it posted, and those whose window is gone.
pub fn take(host: &dyn NotificationsHost) -> Vec<rune_notify::Click> {
    take_queued(host).into_iter().map(|q| q.click).collect()
}

/// What a click on a toast comes to in this window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Its button answered the request.
    Answered,
    /// The request isn't here yet (a launch the click started is still connecting or reading
    /// the session's requests): the click waits for a later poll.
    Wait,
    /// A click on the toast itself, or an answer the window can't give: the session opens.
    Open,
}

/// Maximum time an actionable toast click waits for its pending request to appear.
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Minimum spacing between `read_requests_on` calls while waiting (limits parked-server swaps).
const RETRY_INTERVAL: Duration = Duration::from_millis(250);
/// Wake interval used while an actionable toast click is waiting for its request.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Snapshot of the target request's availability used to advance [`WaitState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetStatus {
    /// The request is loaded and ready to answer immediately.
    Pending,
    /// The server is known and live and this window tracks the session, but the request is absent.
    Missing,
    /// The server is unknown/signed out or this window no longer tracks the session.
    Unavailable,
}

/// Explicit lifecycle of an actionable toast click waiting for its pending request to load.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WaitState {
    /// No wait has started yet.
    #[default]
    Idle,
    /// Waiting until `deadline`, pacing `read_requests_on` calls to `next_retry_at`.
    Waiting { deadline: Instant, next_retry_at: Instant },
    /// Wait finished (ready to answer, unavailable, or deadline reached).
    Done,
}

/// Input driving a [`WaitState`] transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitEvent {
    Check { now: Instant, status: TargetStatus },
}

/// Effect returned by [`step_wait`] for the caller to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitEffect {
    Answer,
    ReadAndWait,
    Wait,
    Open,
}

fn step_wait(state: &mut WaitState, WaitEvent::Check { now, status }: WaitEvent) -> WaitEffect {
    match (*state, status) {
        (WaitState::Done, _) | (_, TargetStatus::Unavailable) => {
            *state = WaitState::Done;
            WaitEffect::Open
        }
        (_, TargetStatus::Pending) => {
            *state = WaitState::Done;
            WaitEffect::Answer
        }
        (WaitState::Idle, TargetStatus::Missing) => {
            let deadline = now.checked_add(WAIT_TIMEOUT).unwrap_or(now);
            let next_retry_at = now.checked_add(RETRY_INTERVAL).unwrap_or(deadline).min(deadline);
            *state = WaitState::Waiting { deadline, next_retry_at };
            WaitEffect::ReadAndWait
        }
        (WaitState::Waiting { deadline, next_retry_at }, TargetStatus::Missing) => {
            if now >= deadline {
                *state = WaitState::Done;
                WaitEffect::Open
            } else if now >= next_retry_at {
                let next_retry_at = now.checked_add(RETRY_INTERVAL).unwrap_or(deadline).min(deadline);
                *state = WaitState::Waiting { deadline, next_retry_at };
                WaitEffect::ReadAndWait
            } else {
                WaitEffect::Wait
            }
        }
    }
}

fn has_queued_clicks() -> bool {
    HAS_CLICKS.load(Ordering::Acquire)
}

fn is_actionable_for_server(click: &rune_notify::Click, own_base: Option<&str>, server: &ServerKey) -> bool {
    !matches!(click.get("kind"), Some("plugin" | "extension"))
        && click.action().is_some()
        && click.get("request").is_some()
        && crate::click_server(own_base, click.get("server").unwrap_or("")) == *server
}

/// Drops queued actionable clicks (and their wait state) targeting `server`.
pub(crate) fn forget_server(host: &dyn NotificationsHost, server: &ServerKey) {
    if !has_queued_clicks() {
        return;
    }
    let own_base = host.own_server_base();
    let mut all = CLICKS.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|q| !is_actionable_for_server(&q.click, own_base.as_deref(), server));
    if all.is_empty() {
        HAS_CLICKS.store(false, Ordering::Relaxed);
    }
}

/// Drops queued actionable clicks (and their wait state) once `request` on `server`
/// has been answered or settled.
pub(crate) fn forget_request(host: &dyn NotificationsHost, server: &ServerKey, request: &str) {
    if request.is_empty() || !has_queued_clicks() {
        return;
    }
    let own_base = host.own_server_base();
    let mut all = CLICKS.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|q| {
        !(q.click.get("request") == Some(request) && is_actionable_for_server(&q.click, own_base.as_deref(), server))
    });
    if all.is_empty() {
        HAS_CLICKS.store(false, Ordering::Relaxed);
    }
}

/// Answers `click`'s button, when it's one this window can answer, advancing `wait` across polls.
pub fn act(host: &mut dyn NotificationsHost, click: &rune_notify::Click, wait: &mut WaitState) -> Outcome {
    let (Some(action), Some(request)) = (click.action(), click.get("request")) else {
        *wait = WaitState::Done;
        return Outcome::Open;
    };
    let own_base = host.own_server_base();
    let server = crate::click_server(own_base.as_deref(), click.get("server").unwrap_or(""));
    let session = click.get("session").unwrap_or_default();
    let status = if !host.is_known_live_server(&server) {
        TargetStatus::Unavailable
    } else if host.has_pending_request_on(&server, request) {
        TargetStatus::Pending
    } else if !session.is_empty() && host.has_tab_for_session_on(&server, session) {
        TargetStatus::Missing
    } else {
        TargetStatus::Unavailable
    };
    match step_wait(wait, WaitEvent::Check { now: Instant::now(), status }) {
        WaitEffect::Answer => {}
        WaitEffect::ReadAndWait => {
            host.read_requests_on(&server, session);
            return Outcome::Wait;
        }
        WaitEffect::Wait => return Outcome::Wait,
        WaitEffect::Open => return Outcome::Open,
    }
    match click.get("kind") {
        Some("permission") if matches!(action, "once" | "always" | "reject") => {
            host.reply_permission_or_question_on(&server, request, NotificationReply::Permission(action));
        }
        Some("question") => {
            let field = click.get("field").unwrap_or_default().to_owned();
            let value = match action {
                "answer" => match click.input("answer").map(str::trim).filter(|t| !t.is_empty()) {
                    Some(text) => Value::from(text),
                    None => return Outcome::Open,
                },
                "true" | "false" => Value::Bool(action == "true"),
                pick => match pick.strip_prefix("pick:") {
                    Some(v) => Value::from(v),
                    None => return Outcome::Open,
                },
            };
            host.reply_permission_or_question_on(&server, request, NotificationReply::Question(json!({ field: value })));
        }
        _ => return Outcome::Open,
    }
    crate::answered_click_on(host, &server, request);
    Outcome::Answered
}

fn clip(s: &str) -> String {
    let mut words = s.split_whitespace();
    let Some(first) = words.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(s.len().min(WHAT * 4));
    let mut chars = 0usize;
    let mut cut_byte = 0usize;
    let mut push_ch = |out: &mut String, ch: char| -> bool {
        if chars == WHAT {
            out.truncate(cut_byte);
            out.push('…');
            return false;
        }
        if chars == WHAT - 1 {
            cut_byte = out.len();
        }
        out.push(ch);
        chars += 1;
        true
    };
    for ch in first.chars() {
        if !push_ch(&mut out, ch) {
            return out;
        }
    }
    for word in words {
        if !push_ch(&mut out, ' ') {
            return out;
        }
        for ch in word.chars() {
            if !push_ch(&mut out, ch) {
                return out;
            }
        }
    }
    out
}
