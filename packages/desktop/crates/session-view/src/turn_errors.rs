//! A turn's error, a retry's lines and the session's notices, as Desktop draws them
//! (`session-timeline-row.tsx`: `Error`, `Retry`, `Notice`; `session-error.tsx`,
//! `session-retry.tsx`, `timeline-separator.tsx`).
//!
//! An error is a warning mark and its message, or for a spent allowance or budget one muted
//! line saying when it comes back, with Switch model for a budget. While the server waits to try
//! a step again, the turn's tail says what failed and counts down to the next attempt in place
//! (`timeline::tail`, from [`retry_copy_for`]).

use opencode_kit::model::{
    Assistant, GoActionKind, GoFundingSource, GoProduct, GoReason, GoWindow, Message, Notice, NoticeKind,
    Retry, StepError, capitalize, decode_go_refusal, effort_label, has_raw_go_action,
    is_default_effort,
};
use rune::{El, Link, LinkPaint, LocalTime, Span, Tx, col, icon, row, text};

use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{UI, readable};

/// Desktop drops a provider's wait past 45 days as bogus (`packages/session-ui/src/timeline-next/errors.ts:34`).
const MAX_RETRY_AFTER_MS: i64 = 45 * 86_400_000;

/// A spent allowance or budget, which reads as a notice rather than an error.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Limit {
    /// OpenCode Zen's daily free messages.
    Free,
    /// An OpenCode Go subscription's usage limit.
    Go,
    /// An OpenCode Console budget on all spend: paid models pause.
    Budget,
    /// A budget on some models: those pause.
    ModelBudget,
}

/// The limit a step's error is, and when it resets (epoch ms), if known.
pub fn limit(a: &Assistant) -> Option<(Limit, Option<i64>)> {
    let e = a.failure()?;
    Some(match e.kind.as_str() {
        "provider.free-limit" | "provider.go-limit" => {
            // OpenCode Console jitters a free-tier refusal's retry-after on purpose, so it is no reset time.
            if e.kind == "provider.free-limit" {
                return Some((Limit::Free, None));
            }
            let base = a.completed.unwrap_or(a.created);
            let at = e.retry_after_ms.filter(|d| (0..=MAX_RETRY_AFTER_MS).contains(d)).filter(|_| base > 0).map(|d| base + d);
            (Limit::Go, at)
        }
        "provider.budget-limit" | "provider.model-budget-limit" => {
            let kind = if e.kind == "provider.budget-limit" { Limit::Budget } else { Limit::ModelBudget };
            (kind, resets_at(e))
        }
        _ => return None,
    })
}

/// OpenCode Console names when a budget resets in its refusal's body, as `resetsAt`.
fn resets_at(e: &StepError) -> Option<i64> {
    let body = e.body.as_deref()?;
    let at = body.find("\"resetsAt\"")? + "\"resetsAt\"".len();
    let rest = body[at..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    parse_iso(&rest[..rest.find('"')?])
}

/// `2026-11-01T00:00:00Z` or with `.000` and a `+hh:mm` offset, in epoch ms.
pub fn parse_iso(t: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let mut rest = &t[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        rest = frac.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset = match rest {
        "Z" | "" => 0,
        o => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            let hm = o.get(1..)?;
            let (oh, om) = hm.split_once(':').unwrap_or((hm.get(..2)?, hm.get(2..).unwrap_or("0")));
            sign * (oh.parse::<i64>().ok()? * 60 + om.parse::<i64>().ok()?) * 60
        }
    };
    Some((days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - offset) * 1000)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

pub use opencode_ui::style::moment;

/// `3:45 PM`, `15:45`: `Intl`'s `timeStyle: "short"` in the locale.
pub fn short_time(t: LocalTime) -> String {
    opencode_i18n::date::format(opencode_i18n::date::Style::Time, moment(t))
}

/// `Oct 31, 2026, 3:45 PM`: `dateStyle: "medium"` with a short time.
pub fn date_time(t: LocalTime) -> String {
    opencode_i18n::date::format(opencode_i18n::date::Style::DateTime, moment(t))
}

/// `Nov 3`, `3. Nov.`: `Intl`'s `{ month: "short", day: "numeric" }` in the locale.
pub fn month_day(t: LocalTime) -> String {
    opencode_i18n::date::format(opencode_i18n::date::Style::MonthDay, moment(t))
}

/// `Nov 1, 12:00 AM GMT-7`: a month, day, time and `shortOffset` zone.
pub fn budget_time(t: LocalTime) -> String {
    opencode_i18n::date::format(opencode_i18n::date::Style::MonthDayTimeZone, moment(t))
}

fn reset_time(at: i64, now: i64) -> String {
    let (t, today) = (LocalTime::at(at), LocalTime::at(now));
    let same_day = (t.year, t.month, t.day) == (today.year, today.month, today.day) && at - now < 86_400_000;
    if same_day { short_time(t) } else { date_time(t) }
}

/// What a limit's row says, at `now` (epoch ms), with its action for a budget.
pub fn limit_copy(kind: Limit, at: Option<i64>, now: i64) -> (String, Option<&'static str>) {
    use opencode_i18n::t;
    match kind {
        Limit::Free | Limit::Go => {
            let go = kind == Limit::Go;
            let title = if go { t!("ui.sessionTurn.goLimit.title") } else { t!("ui.sessionTurn.freeLimit.title") };
            let Some(at) = at.filter(|_| go) else { return (title.to_owned(), None) };
            (t!("ui.sessionTurn.goLimit.lineReset", time = reset_time(at, now)), None)
        }
        Limit::Budget => (
            match at {
                Some(at) => t!("ui.sessionTurn.budgetLimit.all", time = budget_time(LocalTime::at(at))),
                None => t!("ui.sessionTurn.budgetLimit.allUntilReset").to_owned(),
            },
            Some(t!("ui.sessionTurn.budgetLimit.useFreeModel")),
        ),
        Limit::ModelBudget => (
            match at {
                Some(at) => t!("ui.sessionTurn.budgetLimit.models", time = budget_time(LocalTime::at(at))),
                None => t!("ui.sessionTurn.budgetLimit.modelsUntilReset").to_owned(),
            },
            Some(t!("ui.sessionTurn.budgetLimit.switchModel")),
        ),
    }
}

/// Desktop's `unwrapErrorMessage`: a provider's JSON error envelope as `type: message`.
pub fn unwrap_error(message: &str) -> String {
    let text = message.strip_prefix("Error:").unwrap_or(message).trim();
    let read = |v: &str| -> Option<serde_json::Value> {
        let first: serde_json::Value = serde_json::from_str(v).ok()?;
        match first.as_str() {
            Some(inner) => serde_json::from_str(inner.trim()).ok(),
            None => Some(first),
        }
    };
    let json = read(text).or_else(|| {
        let (a, b) = (text.find('{')?, text.rfind('}')?);
        (b > a).then(|| read(&text[a..=b])).flatten()
    });
    let Some(env) = json.filter(|j| j.is_object()) else { return message.to_owned() };
    let e = &env["error"];
    let field = |k: &str| e[k].as_str().filter(|x| !x.is_empty());
    match (field("type"), field("message")) {
        (Some(t), Some(m)) => format!("{t}: {m}"),
        (None, Some(m)) => m.to_owned(),
        (Some(t), None) => t.to_owned(),
        _ => field("code")
            .or_else(|| env["message"].as_str())
            .or_else(|| e.as_str())
            .map_or_else(|| message.to_owned(), str::to_owned),
    }
}

/// A message with what's before its first colon in bold, as `SessionErrorMessage` sets it.
fn titled(p: &Pal, message: &str) -> El {
    let mut t = text(message.to_owned()).key("message").font(UI).color(p.text);
    if let Some(at) = message.find(':') {
        t = t.spans(vec![Span::new(0, at + 1).weight(530.0)]);
    }
    readable(p, t.wrap().grow(1.0).shrink().min_w(0.0))
}

fn mark(p: &Pal) -> El {
    // On the first line's middle, as `items-start` puts it beside 16 pt lines.
    icon(&rune_theme_opencode::icons::OUTLINE_HEXAGONAL_WARNING, 16.0).key("mark").color(p.danger)
}

const SWITCH_MODEL_HREF: &str = "switch-model";

/// A Go subscription or empty-balance refusal that turns into a muted status line
/// (`packages/session-ui/src/timeline/go-access.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GoAccessKind {
    Ended,
    Lapsed,
    Paused,
    GoBalance,
    Balance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GoStepKind {
    Renew,
    Pay,
    UpdatePayment,
    Resume,
    AddBalance,
}

struct GoLimitMeta {
    window: Option<GoWindow>,
    use_balance: Option<String>,
    upgrade: Option<String>,
    product: GoProduct,
}

struct GoAccessMeta {
    kind: GoAccessKind,
    reset_at: Option<i64>,
    product: GoProduct,
    action: Option<(GoStepKind, String)>,
}

/// A Go usage limit's window and the steps Console offered: Use balance, and on the Go plan,
/// Go Plus (`goLimit`, `packages/session-ui/src/timeline/go-access.ts:43-56`).
fn go_limit_meta(body: Option<&str>) -> GoLimitMeta {
    let refusal = decode_go_refusal(body);
    let window = refusal.as_ref().and_then(|r| r.limit_name.as_deref()).and_then(GoWindow::from_limit_name);
    let find_url = |kind: GoActionKind| {
        refusal.as_ref().and_then(|r| {
            [r.action.as_ref(), r.secondary.as_ref()]
                .into_iter()
                .flatten()
                .find(|a| a.kind == kind)
                .map(|a| a.url.clone())
        })
    };
    let use_balance = find_url(GoActionKind::ExtraUsage);
    let upgrade = find_url(GoActionKind::Upgrade);
    let product = GoProduct::from_product(refusal.as_ref().and_then(|r| r.product.as_deref()));
    GoLimitMeta { window, use_balance, upgrade, product }
}

/// OpenCode Console refusing for an empty balance (402), behind Go's Use balance or for OpenCode
/// API billing, with the Add balance step it offered (`goBalance`,
/// `packages/session-ui/src/timeline/go-access.ts:60-75`). Without one the line says who can take
/// it, unless Console sent a step this client doesn't know.
fn go_balance_meta(body: Option<&str>) -> Option<GoAccessMeta> {
    let refusal = decode_go_refusal(body)?;
    let kind = match refusal.source? {
        GoFundingSource::GoBalance => GoAccessKind::GoBalance,
        GoFundingSource::Balance => GoAccessKind::Balance,
    };
    let action = [refusal.action, refusal.secondary]
        .into_iter()
        .flatten()
        .find(|a| a.kind == GoActionKind::AddBalance)
        .map(|a| (GoStepKind::AddBalance, a.url));
    let product = GoProduct::from_product(refusal.product.as_deref());
    if action.is_some() {
        return Some(GoAccessMeta { kind, reset_at: None, product, action });
    }
    if refusal.workspace.is_none() || has_raw_go_action(body) {
        return None;
    }
    Some(GoAccessMeta { kind, reset_at: None, product, action: None })
}

/// OpenCode Go refusing for its subscription's standing when Console offers a step, or an empty
/// balance (402) (`goAccess`, `packages/session-ui/src/timeline/go-access.ts:12-43`). Anything
/// else stays a plain error.
fn go_access_meta(a: &Assistant) -> Option<GoAccessMeta> {
    let e = a.failure()?;
    if e.kind == "provider.go-limit" {
        return None;
    }
    if e.status == Some(402) {
        return go_balance_meta(e.body.as_deref());
    }
    if e.kind != "provider.go-access" {
        return None;
    }
    let refusal = decode_go_refusal(e.body.as_deref())?;
    let action = [refusal.action, refusal.secondary].into_iter().flatten().find_map(|a| {
        let step_kind = match a.kind {
            GoActionKind::Renew => GoStepKind::Renew,
            GoActionKind::Pay => GoStepKind::Pay,
            GoActionKind::UpdatePayment => GoStepKind::UpdatePayment,
            GoActionKind::Resume => GoStepKind::Resume,
            GoActionKind::ExtraUsage | GoActionKind::Upgrade | GoActionKind::AddBalance => return None,
        };
        Some((step_kind, a.url))
    })?;
    let kind = match refusal.reason? {
        GoReason::Ended => GoAccessKind::Ended,
        GoReason::Lapsed => GoAccessKind::Lapsed,
        GoReason::Paused => GoAccessKind::Paused,
        GoReason::None | GoReason::Upcoming => return None,
    };
    Some(GoAccessMeta {
        kind,
        reset_at: (kind == GoAccessKind::Paused).then_some(refusal.resumes_at).flatten(),
        product: GoProduct::from_product(refusal.product.as_deref()),
        action: Some(action),
    })
}

fn go_product_name(product: GoProduct) -> &'static str {
    product.opencode_name()
}

fn go_window_label(window: GoWindow) -> &'static str {
    match window {
        GoWindow::FiveHour => opencode_i18n::t!("ui.sessionTurn.goLimit.window.fiveHour"),
        GoWindow::Weekly => opencode_i18n::t!("ui.sessionTurn.goLimit.window.weekly"),
        GoWindow::Monthly => opencode_i18n::t!("ui.sessionTurn.goLimit.window.monthly"),
    }
}

fn go_action_label(kind: GoStepKind, product: GoProduct) -> String {
    let product = product.plan_name();
    match kind {
        GoStepKind::Renew => opencode_i18n::t!("ui.sessionTurn.goAction.renew", product = product),
        GoStepKind::Pay => opencode_i18n::t!("ui.sessionTurn.goAction.pay").to_owned(),
        GoStepKind::UpdatePayment => opencode_i18n::t!("ui.sessionTurn.goAction.updatePayment").to_owned(),
        GoStepKind::Resume => opencode_i18n::t!("ui.sessionTurn.goAction.resume", product = product),
        GoStepKind::AddBalance => opencode_i18n::t!("ui.sessionTurn.goAction.addBalance").to_owned(),
    }
}

fn go_access_line(meta: &GoAccessMeta) -> String {
    let product = go_product_name(meta.product);
    match meta.kind {
        GoAccessKind::GoBalance | GoAccessKind::Balance => {
            let title = if meta.kind == GoAccessKind::GoBalance {
                format!(
                    "{} {}",
                    opencode_i18n::t!("ui.sessionTurn.goBalance.goTitle"),
                    opencode_i18n::t!("ui.sessionTurn.goBalance.empty"),
                )
            } else {
                opencode_i18n::t!("ui.sessionTurn.goBalance.title").to_owned()
            };
            if meta.action.is_some() {
                title
            } else {
                format!("{title} {}", opencode_i18n::t!("ui.sessionTurn.goBalance.ownerOrAdmin"))
            }
        }
        GoAccessKind::Ended => opencode_i18n::t!("ui.sessionTurn.goAccess.ended", product = product),
        GoAccessKind::Lapsed => opencode_i18n::t!("ui.sessionTurn.goAccess.lapsed", product = product),
        GoAccessKind::Paused => match meta.reset_at {
            Some(at) => opencode_i18n::t!(
                "ui.sessionTurn.goAccess.paused",
                product = product,
                date = month_day(LocalTime::at(at))
            ),
            None => opencode_i18n::t!("ui.sessionTurn.goAccess.pausedUndated", product = product),
        },
    }
}

enum InlineAction {
    SwitchModel(String),
    External { label: String, url: String },
}

fn status_line<S: TimelineHost>(p: &Pal, words: String, actions: Vec<InlineAction>) -> El {
    let line = if actions.is_empty() {
        text(words.clone()).key("words").font(UI).color(p.muted).wrap().w_full()
    } else {
        // Actions flow on in the same paragraph separated by ` · `, as Desktop's inline links do.
        let mut full = words.clone();
        let mut spans = Vec::with_capacity(actions.len());
        let mut links = Vec::with_capacity(actions.len());
        for action in actions {
            let (label, href, role) = match action {
                InlineAction::SwitchModel(label) => (label, SWITCH_MODEL_HREF.to_owned(), "button"),
                InlineAction::External { label, url } => (label, url, "link"),
            };
            full.push_str(" · ");
            let at = full.len();
            full.push_str(&label);
            let end = full.len();
            spans.push(Span::new(at, end).weight(530.0).color(p.text));
            links.push((at..end, href, role, label));
        }
        let mut t = text(full).key("words").font(UI).color(p.muted).wrap().w_full().spans(spans);
        for (range, href, role, label) in links {
            t = t.link(Link::new(range, href).role(role).label(label).hover(LinkPaint::new().underline(p.text)));
        }
        // A plain `<button>` or `<a>` (`timeline-next/row.tsx:1536,1720`, `base.css:84`): the arrow.
        t.cursor(rune::Cursor::Default).on_link(|s: &mut S, href: &str, tx: &mut Tx| {
            if href == SWITCH_MODEL_HREF {
                // A button: a middle click on it does nothing.
                if tx.button() == rune::PointerButton::Middle {
                    return;
                }
                tx.instant();
                s.switch_model(tx);
            } else {
                tx.instant();
                s.open_external(href, tx);
            }
        })
    };
    row().key("limit").w_full().role("status").label(words).child(readable(p, line))
}

/// The turn's error row: a limit or Go access notice, or the warning mark and the error.
pub fn error<S: TimelineHost>(s: &S, p: &Pal, a: &Assistant) -> El {
    if let Some((kind, at)) = limit(a) {
        if kind == Limit::Go {
            let meta = go_limit_meta(a.failure().and_then(|f| f.body.as_deref()));
            let words = match meta.window {
                Some(window) => {
                    let product = go_product_name(meta.product);
                    let window = go_window_label(window);
                    match at {
                        Some(at) => opencode_i18n::t!(
                            "ui.sessionTurn.goLimit.lineWindowReset",
                            window = window,
                            time = reset_time(at, s.now_minute_ms()),
                            product = product
                        ),
                        None => opencode_i18n::t!(
                            "ui.sessionTurn.goLimit.titleWindow",
                            window = window,
                            product = product
                        ),
                    }
                }
                None => limit_copy(kind, at, s.now_minute_ms()).0,
            };
            let mut actions = Vec::with_capacity(2);
            if let Some(url) = meta.use_balance {
                actions.push(InlineAction::External {
                    label: opencode_i18n::t!("ui.sessionTurn.goLimit.useBalance").to_owned(),
                    url,
                });
            }
            if let Some(url) = meta.upgrade {
                actions.push(InlineAction::External {
                    label: opencode_i18n::t!("ui.sessionTurn.goLimit.upgrade").to_owned(),
                    url,
                });
            }
            return status_line::<S>(p, words, actions);
        }
        let (words, action) = limit_copy(kind, at, s.now_minute_ms());
        let action = action
            .filter(|_| s.can_switch_model())
            .map(|label| InlineAction::SwitchModel(label.to_owned()));
        return status_line::<S>(p, words, action.into_iter().collect());
    }
    if a.failure().is_some_and(|f| f.kind == "provider.go-access" || f.status == Some(402))
        && let Some(meta) = go_access_meta(a)
    {
        let words = go_access_line(&meta);
        let action = meta.action.map(|(kind, url)| InlineAction::External {
            label: go_action_label(kind, meta.product),
            url,
        });
        return status_line::<S>(p, words, action.into_iter().collect());
    }
    let message = unwrap_error(a.failure().map_or(a.error().unwrap_or(""), |f| f.message.as_str()));
    row().key("error").w_full().gap(8.0).role("alert").label(message.clone()).child(mark(p)).child(titled(p, &message))
}

fn retry_copy_secs(r: &Retry, secs: i64) -> (String, String) {
    let message = if r.message.contains("exceeded your current quota") && r.message.contains("gemini") {
        opencode_i18n::t!("ui.sessionTurn.retry.geminiHot").to_owned()
    } else {
        unwrap_error(&r.message)
    };
    let info = if secs > 0 {
        opencode_i18n::plural!("ui.sessionTurn.retry.attemptWaiting", secs, attempt = r.attempt)
    } else {
        opencode_i18n::t!("ui.sessionTurn.retry.attemptRetryingNow", attempt = r.attempt)
    };
    (message, info)
}

/// Retry lines driven by `Working::retry_shown` and an untracked millisecond fallback so
/// countdowns tick on exact `.5s` rounding boundaries without subscribing regions to 60 Hz `now_ms`.
pub fn retry_copy_for<S: TimelineHost>(s: &S, r: &Retry) -> (String, String) {
    let secs = s
        .working_state()
        .retry_shown
        .filter(|&(attempt, at, _)| attempt == r.attempt && at == r.at)
        .map_or_else(|| countdown(r.at, s.now_ms_untracked()), |(_, _, secs)| secs);
    retry_copy_secs(r, secs)
}

/// Whole seconds to the next attempt, as Desktop rounds them.
fn countdown(at: i64, now: i64) -> i64 {
    if now >= at {
        return 0;
    }
    ((at - now) as f64 / 1000.0).round().max(0.0) as i64
}

/// Redraws the open session's countdown when its rounded second count changes, waking right after
/// each `.5s` rounding boundary (and `r.at`) so `poll` and `retry_copy_for` agree with zero
/// whole-second floor lag.
pub fn poll<S: TimelineHost>(s: &mut S, tx: &mut Tx) -> bool {
    use crate::line_reveal::wake::{WakeEvent, apply_wake};
    use crate::run_state::{LiveActivity, open_retry};
    // Only the displayed retry owns a deadline. The outgoing hint is a frozen
    // copy inside the activity fade, even if the transcript is still busy.
    let retrying = s.active_session_id().filter(|_| s.is_timeline_visible() && tx.window_visible()).and_then(|id| {
        let revert = s.session_revert(id);
        if revert.is_some() || s.is_session_stopped(id) { return None; }
        let (attempt, at) = s.with_transcript(id, |t| {
            let r = open_retry(t, revert)?;
            if !t.busy() || t.messages.iter().rev().find(|m| !matches!(m, Message::Notice(_))).is_some_and(crate::run_state::aborted) { return None; }
            Some((r.attempt, r.at))
        })??;
        if s.run_state(id).activity() != Some(LiveActivity::Retrying) { return None; }
        let now = s.now_ms_untracked();
        Some((attempt, at, countdown(at, now), now))
    });
    let shown = retrying.map(|(n, at, secs, _)| (n, at, secs));
    let changed = s.working_state().retry_shown != shown;
    if changed { s.working_state_mut().retry_shown = shown; }
    let event = match retrying {
        Some((_, at, secs, now)) if secs > 0 => {
            let next = (at - (secs * 1_000 - 500) + 1).min(at);
            WakeEvent::Arm { now: tx.clock(), wait: (next - now).max(1) as f64 / 1000.0 }
        }
        _ => WakeEvent::Disarm,
    };
    apply_wake(&s.working_state().retry_wake, event, tx);
    changed
}

/// Whether notice `n` draws as a divider.
pub fn is_divider(n: &Notice) -> bool {
    matches!(n.kind, NoticeKind::Moved { .. } | NoticeKind::Model { .. } | NoticeKind::Agent { .. })
}

/// A notice row; a divider at `run`.
pub fn notice<S: TimelineHost>(s: &S, p: &Pal, n: &Notice, run: crate::compaction::Run) -> El {
    notice_with(s, p, n, None, None, run)
}

/// Compact bare-mark notice row rendered inside an expanded `ContextGroup`'s `14 pt` nested rail.
pub fn grouped_notice<S: TimelineHost>(s: &S, p: &Pal, n: &Notice) -> El {
    crate::activity::notice_glyph::classic(s, p, session_of(s), n, &format!("notice-{}", n.id))
}

/// Like [`notice`], supporting paired agent+model switch dividers (`alongside`) and multi-switch
/// model comparison from the first switch's `previous` (`from`, `packages/session-ui/src/timeline-next/row.tsx:894-955`,
/// `separator.tsx:34-43`, `opencode#67519`).
pub fn notice_with<S: TimelineHost>(
    s: &S,
    p: &Pal,
    n: &Notice,
    alongside: Option<&Notice>,
    from: Option<&Notice>,
    run: crate::compaction::Run,
) -> El {
    notice_in_row(s, p, &format!("n-{}", n.id), n, alongside, from, run)
}

pub(crate) fn notice_in_row<S: TimelineHost>(
    s: &S,
    p: &Pal,
    row_key: &str,
    n: &Notice,
    alongside: Option<&Notice>,
    from: Option<&Notice>,
    run: crate::compaction::Run,
) -> El {
    match &n.kind {
        NoticeKind::Agent { .. } | NoticeKind::Model { .. } => switched_divider(s, p, n, alongside, from, run),
        NoticeKind::Moved { directory, .. } => {
            let words = row()
                .key("words")
                .gap(6.0)
                .center_y()
                .shrink()
                .min_w(0.0)
                .child(text(opencode_i18n::t!("ui.sessionTimeline.notice.movedTo")).key("label").font(UI).color(p.faint))
                .child(text(directory.clone()).key("value").font(UI).color(p.faint).truncate_fade().shrink().min_w(0.0));
            crate::compaction::divider_of(s, p, words, run)
        }
        // Background work reporting back is an event (`noticeEvent`): a subagent's a row of its
        // own, a shell's counted ("Finished 1 shell").
        NoticeKind::Finished(f) if f.subagent => match crate::activity::events::notice_event(n) {
            Some(e) => crate::activity::event_row::subagent(s, p, session_of(s), &e),
            None => col(),
        },
        NoticeKind::Finished(_) => {
            let key = format!("ev-{}", n.id);
            let open = s.expanded().contains(&key);
            let events: Vec<_> = crate::activity::events::notice_event(n).into_iter().collect();
            // The row its trigger draws in (`n-{id}` or pending `c-ev-{id}`): a press holds that while the list folds.
            let hold = format!("{row_key}/trigger");
            crate::activity::event_row::view(
                s,
                p,
                session_of(s),
                &key,
                &events,
                open,
                crate::disclosure::set_in_row::<S>(key.clone(), false, row_key.to_owned(), hold.clone(), 0.0),
                crate::disclosure::collapse_in_row::<S>(key.clone(), false, row_key.to_owned(), hold, 0.0),
            )
        }
        NoticeKind::Idle => col(),
        NoticeKind::Instructions { .. } | NoticeKind::Restart | NoticeKind::Job { .. } | NoticeKind::Text(_) => {
            if s.timeline_tiles() {
                crate::activity::notice_glyph::tile(s, p, session_of(s), n, row_key)
            } else {
                crate::activity::notice_glyph::classic(s, p, session_of(s), n, row_key)
            }
        }
    }
}

/// Renders an agent switch, model switch, or paired agent + model switch as a single separator
/// (`timeline-next/row.tsx:894-955`, `separator.tsx:34-43`, `opencode#67519`).
fn switched_divider<S: TimelineHost>(
    s: &S,
    p: &Pal,
    n: &Notice,
    alongside: Option<&Notice>,
    from: Option<&Notice>,
    run: crate::compaction::Run,
) -> El {
    let pair = [Some(n), alongside];
    let agent = pair.iter().flatten().find_map(|x| match &x.kind {
        NoticeKind::Agent { agent, .. } => Some(agent.as_str()),
        _ => None,
    });
    let model = pair.iter().flatten().find_map(|x| match &x.kind {
        NoticeKind::Model { model, previous } => Some((model.as_ref(), previous.as_deref())),
        _ => None,
    });
    let lead = agent.map(|a| opencode_i18n::t!("ui.timeline.notice.agentSwitched", agent = capitalize(a)));
    let dot = |key: &'static str| rune::el().key(key).size(2.25, 2.25).radius(2.0).fill(p.faint);
    let faint = |key: &'static str, words: String| text(words).key(key).font(UI).color(p.faint).truncate_fade().shrink().min_w(0.0);
    let Some((model, own_previous)) = model else {
        let words = text(lead.unwrap_or_default()).key("label").font(UI).color(p.faint);
        return crate::compaction::divider_of(s, p, words, run);
    };
    let (lead_text, label, variant) = if let Some(lead) = lead {
        (
            Some(lead),
            s.model_name(model),
            Some(model.variant.as_str()).filter(|v| !v.is_empty() && *v != "default"),
        )
    } else {
        let previous = from
            .and_then(|f| match &f.kind {
                NoticeKind::Model { previous, .. } => previous.as_deref(),
                _ => None,
            })
            .or(own_previous);
        let variant_only = previous.is_some_and(|x| x.provider == model.provider && x.id == model.id);
        let speed_switch = if variant_only {
            None
        } else {
            previous.and_then(|prev| s.model_speed_switch(model, prev))
        };
        let (label, variant) = if variant_only {
            let label = if is_default_effort(&model.variant) {
                opencode_i18n::t!("rune.notice.effortDefault").to_owned()
            } else {
                opencode_i18n::t!("rune.notice.effortSwitched", effort = effort_label(&model.variant))
            };
            (label, None)
        } else if let Some(speed) = speed_switch {
            let label = match speed {
                Some(id) => opencode_i18n::t!("ui.sessionTimeline.notice.speedSwitched", speed = id),
                None => opencode_i18n::t!("ui.sessionTimeline.notice.speedStandard").to_owned(),
            };
            (label, None)
        } else {
            (
                opencode_i18n::t!("ui.sessionTimeline.notice.modelSwitched", model = s.model_name(model)),
                Some(model.variant.as_str()).filter(|v| !v.is_empty() && *v != "default"),
            )
        };
        (None, label, variant)
    };
    let mut words = row().key("words").gap(6.0).center_y().shrink().min_w(0.0);
    if let Some(lead) = lead_text {
        words = words.child(text(lead).key("lead").font(UI).color(p.faint)).child(dot("lead-dot"));
    }
    words = words.child(faint("label", label));
    if let Some(v) = variant {
        words = words.child(dot("dot")).child(text(effort_label(v)).key("variant").font(UI).color(p.faint));
    }
    crate::compaction::divider_of(s, p, words, run)
}

/// The session a notice row draws in: the open one.
fn session_of<S: TimelineHost>(s: &S) -> &str {
    s.active_session_id().unwrap_or_default()
}
