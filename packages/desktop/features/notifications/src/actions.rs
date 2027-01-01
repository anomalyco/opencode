//! Toasts you answer where you are: a permission's Allow once, Allow always and Deny, and a
//! one-question form's choices or a text box, on the request's notification (Windows; macOS
//! takes the same `Ask` once `rune_notify` builds its categories). A button answers through the
//! window that posted the toast, as its dock would, without bringing the app forward; the
//! answer takes the toast out everywhere ([`crate::answered`]). Anything the toast can't
//! answer whole (several questions, a request the window no longer holds) opens the session
//! instead, as a click on the toast does.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use opencode_kit::model::{FieldKind, Pending};
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rune::{Tx, WakeKey};
use serde_json::{Value, json};

use crate::host::{NotificationReply, NotificationsHost};

/// What a request's toast can answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// A tool wants to run: `what` is the action and what it acts on; `can_save` reflects whether
    /// the request has a non-empty `save` list (matching the in-app permission dock).
    Permission { request: String, what: String, can_save: bool },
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
        Pending::Permission { id, action, resources, can_save, .. } => {
            let what = if resources.is_empty() {
                action.clone()
            } else {
                format!("{action}: {}", resources.join(", "))
            };
            Ask::Permission { request: id.clone(), what: clip(&what), can_save: *can_save }
        }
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
        Ask::Permission { can_save, .. } => {
            let n = n
                .info("kind", "permission")
                .action("once", opencode_i18n::t!("ui.permission.allowOnce"));
            let n = if *can_save {
                n.action("always", opencode_i18n::t!("ui.permission.allowAlways"))
            } else {
                n
            };
            n.action("reject", opencode_i18n::t!("ui.permission.deny"))
        }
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

/// Routing ownership state of a queued notification click across live windows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum RouteTarget {
    #[default]
    Unresolved,
    /// Assigned to a specific window id; has not been re-routed after an inline button fell back.
    Assigned(String),
    /// Re-routed once after an inline button fell back to opening the session (prevents ping-pong).
    Rerouted(String),
}

impl RouteTarget {
    fn window(&self) -> Option<&str> {
        match self {
            Self::Unresolved => None,
            Self::Assigned(id) | Self::Rerouted(id) => Some(id.as_str()),
        }
    }

    fn is_rerouted(&self) -> bool {
        matches!(self, Self::Rerouted(_))
    }
}

/// Click held in the process-wide click queue alongside its [`WaitState`] and [`RouteTarget`], so
/// any window claiming or re-queueing an orphaned click inherits its remaining deadline and pacing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QueuedClick {
    pub(crate) click: rune_notify::Click,
    pub(crate) wait: WaitState,
    pub(crate) route: RouteTarget,
}

impl QueuedClick {
    pub(crate) fn new(click: rune_notify::Click) -> Self {
        Self { click, wait: WaitState::Idle, route: RouteTarget::Unresolved }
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

/// Builds the outgoing `rune_notify::Notification` for `note`, including `route_session` when a
/// subagent/child request fell back to posting under its parent/root session.
pub(crate) fn build_notification(note: &crate::Note, server: &str) -> rune_notify::Notification {
    let n = rune_notify::Notification::new(&note.id, note.title)
        .body(&note.body)
        .info("session", &note.session)
        .info("server", server)
        .info("window", &note.window);
    let n = match note.route_session.as_deref() {
        Some(rs) if !rs.is_empty() && rs != note.session => n.info("route_session", rs),
        _ => n,
    };
    match note.ask.as_ref() {
        Some(ask) => buttons(n, ask),
        None => n,
    }
}

fn click_route_session(c: &rune_notify::Click) -> Option<(&str, Option<&str>)> {
    let session = c.get("session").filter(|s| !s.is_empty());
    let route = c.get("route_session").filter(|s| !s.is_empty());
    match (route, session) {
        (Some(rs), Some(s)) if rs != s => Some((rs, Some(s))),
        (Some(rs), _) => Some((rs, None)),
        (None, Some(s)) => Some((s, None)),
        (None, None) => None,
    }
}

fn resolve_click_target(
    host: &dyn NotificationsHost,
    own_base: Option<&str>,
    q: &mut QueuedClick,
) -> Option<String> {
    let c = &q.click;
    let orphan = |w: &str| w.is_empty() || !host.window_exists(w);
    if let Some(target) = q.route.window() {
        if !orphan(target) {
            return Some(target.to_owned());
        }
        q.route = RouteTarget::Unresolved;
    }
    let posting = c.get("window").filter(|w| !w.is_empty());
    let kind = c.get("kind");
    if kind == Some("extension") {
        return posting.filter(|w| !orphan(w)).map(str::to_owned);
    }
    let route = click_route_session(c);
    if kind == Some("plugin") {
        let has_window_cb = c.get("callback_id").is_some_and(|cb| cb.starts_with("w:"));
        if has_window_cb && let Some(w) = posting.filter(|w| !orphan(w)) {
            return Some(w.to_owned());
        }
        if let Some((session, fallback_root)) = route {
            let server = crate::click_server(own_base, c.get("server").unwrap_or(""));
            if let Some(target) =
                host.preferred_window_for_session(&server, session, fallback_root, posting)
            {
                return Some(target);
            }
        }
        return posting.filter(|w| !orphan(w)).map(str::to_owned);
    }
    // Inline toast button clicks answer through the posting window without raising it while alive;
    // body clicks (and orphaned button clicks) reuse whichever live main window holds the session.
    if c.action().is_some()
        && q.wait != WaitState::Done
        && let Some(w) = posting.filter(|w| !orphan(w))
    {
        return Some(w.to_owned());
    }
    if let Some((session, fallback_root)) = route {
        let server = crate::click_server(own_base, c.get("server").unwrap_or(""));
        if let Some(target) =
            host.preferred_window_for_session(&server, session, fallback_root, posting)
        {
            return Some(target);
        }
    }
    posting.filter(|w| !orphan(w)).map(str::to_owned)
}

/// The queued clicks routed to this window, plus deduplicated target window ids newly deferred to
/// another window (caller must wake them). `CLICKS` is released before invoking any host callback
/// and reacquired only to prepend deferred clicks ahead of newly arrived ones (preserving FIFO).
pub(crate) fn take_queued(host: &dyn NotificationsHost) -> (Vec<QueuedClick>, Vec<String>) {
    if !has_queued_clicks() {
        return (Vec::new(), Vec::new());
    }
    let pending = {
        let mut all = CLICKS.lock().unwrap_or_else(|e| e.into_inner());
        if all.is_empty() {
            HAS_CLICKS.store(false, Ordering::Relaxed);
            return (Vec::new(), Vec::new());
        }
        HAS_CLICKS.store(false, Ordering::Relaxed);
        std::mem::take(&mut *all)
    };
    let own_base = host.own_server_base();
    let window_id = host.window_id();
    let mut taken = Vec::new();
    let mut kept = Vec::new();
    let mut wake: Vec<String> = Vec::new();
    for mut q in pending {
        let prev_target = q.route.window().map(str::to_owned);
        let resolved = resolve_click_target(host, own_base.as_deref(), &mut q);
        let mine = match resolved.as_deref() {
            Some(target) => target == window_id,
            None => q.click.get("kind") != Some("extension") || host.takes_extension_clicks(),
        };
        if mine {
            if q.route == RouteTarget::Unresolved
                && let Some(target) = resolved
            {
                q.route = RouteTarget::Assigned(target);
            }
            taken.push(q);
            continue;
        }
        if let Some(target) = resolved
            && prev_target.as_deref() != Some(target.as_str())
        {
            if !wake.iter().any(|w| w == &target) {
                wake.push(target.clone());
            }
            q.route = RouteTarget::Assigned(target);
        }
        kept.push(q);
    }
    if !kept.is_empty() {
        let mut all = CLICKS.lock().unwrap_or_else(|e| e.into_inner());
        if all.is_empty() {
            *all = kept;
        } else {
            let newly_arrived = std::mem::take(&mut *all);
            kept.extend(newly_arrived);
            *all = kept;
        }
        HAS_CLICKS.store(true, Ordering::Release);
    }
    (taken, wake)
}

/// Takes clicks routed to this window and wakes any sibling windows that just received a deferred
/// click (outside `CLICKS`), avoiding quiet-mode poll stalls.
pub(crate) fn take_and_wake(host: &dyn NotificationsHost) -> Vec<QueuedClick> {
    let (taken, wake) = take_queued(host);
    let mut missed = false;
    for target in wake {
        missed |= !host.wake_window_for_notifications(&target);
    }
    if missed {
        crate::wake_all();
    }
    taken
}

/// When an inline toast button falls back to opening `session`, re-routes the click once to a live
/// main window that already displays or holds a tab for it (returning `None` when forwarded).
pub(crate) fn reroute_open(
    host: &dyn NotificationsHost,
    server: &ServerKey,
    session: &str,
    queued: QueuedClick,
) -> Option<QueuedClick> {
    if queued.click.action().is_none() || queued.route.is_rerouted() {
        return Some(queued);
    }
    let posting = queued.click.get("window").filter(|w| !w.is_empty());
    let (lookup, fallback_root) = click_route_session(&queued.click).unwrap_or((session, None));
    if let Some(target) =
        host.preferred_window_for_session(server, lookup, fallback_root, posting)
        && target != host.window_id()
    {
        let mut forwarded = queued;
        forwarded.wait = WaitState::Done;
        forwarded.route = RouteTarget::Rerouted(target.clone());
        push_queued(forwarded);
        if !host.wake_window_for_notifications(&target) {
            crate::wake_all();
        }
        return None;
    }
    Some(queued)
}

/// The clicks for this window: those routed to it, and those whose window is gone.
pub fn take(host: &dyn NotificationsHost) -> Vec<rune_notify::Click> {
    take_queued(host).0.into_iter().map(|q| q.click).collect()
}

/// What a click on a toast comes to in this window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Its button answered the request.
    Answered,
    /// The request isn't here yet (a launch the click started is still connecting or reading
    /// the session's requests): the click waits until the returned retry or timeout deadline.
    Wait(Instant),
    /// A click on the toast itself, or an answer the window can't give: the session opens.
    Open,
}

/// Maximum time an actionable toast click waits for its pending request to appear.
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Initial spacing between `read_requests_on` calls while waiting (limits parked-server swaps).
const RETRY_INTERVAL: Duration = Duration::from_millis(250);
/// Maximum spacing between `read_requests_on` calls under bounded exponential backoff.
const MAX_RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// Even static wake key (`"notif_wt"`; `cold_pack.rs` reserves odd keys via `hash | 1`).
const WAIT_WAKE_KEY: WakeKey = WakeKey::new(0x6e6f_7469_665f_7774);

/// Bounded exponential retry spacing: `250 ms -> 500 ms -> 1,000 ms -> 2,000 ms`.
fn retry_interval(retries: u8) -> Duration {
    RETRY_INTERVAL.saturating_mul(1u32 << u32::from(retries.min(3))).min(MAX_RETRY_INTERVAL)
}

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
    /// Waiting until `deadline`, pacing `read_requests_on` calls to `next_retry_at` with
    /// bounded exponential backoff (`retries` selects the next interval step).
    Waiting { deadline: Instant, next_retry_at: Instant, retries: u8 },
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
    ReadAndWait(Instant),
    Wait(Instant),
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
            *state = WaitState::Waiting { deadline, next_retry_at, retries: 1 };
            WaitEffect::ReadAndWait(next_retry_at)
        }
        (WaitState::Waiting { deadline, next_retry_at, retries }, TargetStatus::Missing) => {
            if now >= deadline {
                *state = WaitState::Done;
                WaitEffect::Open
            } else if now >= next_retry_at {
                let next_retry_at =
                    now.checked_add(retry_interval(retries)).unwrap_or(deadline).min(deadline);
                *state = WaitState::Waiting {
                    deadline,
                    next_retry_at,
                    retries: retries.saturating_add(1),
                };
                WaitEffect::ReadAndWait(next_retry_at)
            } else {
                WaitEffect::Wait(next_retry_at.min(deadline))
            }
        }
    }
}

/// Arms or replaces this window's keyed wake for the earliest waiting click deadline, or cancels
/// it once no click waits (skipping `Tx::wake_at_key` while the same deadline's wake stays ahead
/// of `tx.clock()` and `Tx::cancel_wake` when already disarmed to avoid allocating `TxCold`).
pub(crate) fn sync_wait_wake(
    armed: &Cell<Option<(Instant, f64)>>,
    earliest_due: Option<Instant>,
    tx: &mut Tx,
) {
    if let Some(due) = earliest_due {
        let clock = tx.clock();
        if clock.is_finite() {
            if armed.get().is_some_and(|(armed_due, due_clock)| armed_due == due && due_clock > clock) {
                return;
            }
            let due_clock = clock + due.saturating_duration_since(Instant::now()).as_secs_f64();
            if due_clock.is_finite() {
                armed.set(Some((due, due_clock)));
                tx.wake_at_key(WAIT_WAKE_KEY, due_clock);
                return;
            }
        }
    }
    if armed.take().is_some() {
        tx.cancel_wake(WAIT_WAKE_KEY);
    }
}

pub(crate) fn has_queued_clicks() -> bool {
    HAS_CLICKS.load(Ordering::Acquire)
}

/// True when any queued click in [`WaitState::Waiting`] routed to this window targets a known live
/// server whose matching request is now pending (matching [`act`]'s `TargetStatus::Pending` check).
/// Releases `CLICKS` before invoking any host callback.
pub fn has_ready_wait(host: &dyn NotificationsHost) -> bool {
    if !has_queued_clicks() {
        return false;
    }
    let window_id = host.window_id();
    let candidates: Vec<(String, String)> = {
        let all = CLICKS.lock().unwrap_or_else(|e| e.into_inner());
        all.iter()
            .filter_map(|q| {
                if !matches!(q.wait, WaitState::Waiting { .. })
                    || matches!(q.click.get("kind"), Some("plugin" | "extension"))
                    || q.click.action().is_none()
                    || q.route.window().is_some_and(|w| w != window_id)
                {
                    return None;
                }
                let request = q.click.get("request")?;
                Some((q.click.get("server").unwrap_or("").to_owned(), request.to_owned()))
            })
            .collect()
    };
    if candidates.is_empty() {
        return false;
    }
    let own_base = host.own_server_base();
    candidates.iter().any(|(from, request)| {
        let server = crate::click_server(own_base.as_deref(), from);
        host.is_known_live_server(&server) && host.has_pending_request_on(&server, request)
    })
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
        WaitEffect::ReadAndWait(due) => {
            host.read_requests_on(&server, session);
            return Outcome::Wait(due);
        }
        WaitEffect::Wait(due) => return Outcome::Wait(due),
        WaitEffect::Open => return Outcome::Open,
    }
    match click.get("kind") {
        Some("permission") if matches!(action, "once" | "always" | "reject") => {
            if action == "always" && !host.can_save_permission_on(&server, request) {
                return Outcome::Open;
            }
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
