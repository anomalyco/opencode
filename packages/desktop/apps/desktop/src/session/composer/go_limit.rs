//! OpenCode Go usage-limit & subscription-standing tray (`packages/app/src/session/composer/go-limit-tray.tsx`,
//! `anomalyco/opencode#68526`).
//!
//! A tray that sits above and tucks under the session composer (like the queue tray) when an
//! OpenCode Go subscriber hits a usage limit — or, under the server `go_notices` flag, when Go
//! refuses for its subscription standing (`ended`, `lapsed`, `paused`) or an empty balance (`402`).
//!
//! State lives in an explicit per-window state machine (`State::Hidden` | `State::Shown`) stored in
//! `App::kernel.slots`.

use opencode_i18n::t;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::model::{
    GoAction, GoActionKind, GoFundingSource, GoReason, GoWindow, decode_go_limit_legacy,
    decode_go_refusal, has_raw_go_action, legacy_go_link,
};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_MED, dock_w};
use rune::{El, LocalTime, Span, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::{Value, json};
use session_view::composer::submit_surface;
use session_view::turn_errors::{date_time, month_day, short_time};

use crate::pickers::PickerHost as _;
use crate::{App, Route};

/// How far the tray tucks under the composer card (`-mb-3`, `go-limit-tray.tsx:219`).
const TUCK: f32 = 12.0;
/// `min-w-[min(100%,18rem)]` (`go-limit-tray.tsx:227`): 18 rem = 288 pt on desktop widths.
const WRAP_MIN_W: f32 = 288.0;

pub(crate) static GO_LIMIT: Slot<GoLimitTray> = Slot::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LapsedBody {
    Pay,
    UpdatePayment,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoNextKind {
    EmptyBalance { go_balance: bool, admin_only: bool },
    Limit { window: Option<GoWindow>, admin_only: bool },
    AccessEnded,
    AccessLapsed { body_kind: LapsedBody },
    AccessPaused { resumes_at: Option<i64> },
}

/// With `go_notices`: what OpenCode Console's refusal metadata says, and the steps it offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoNext {
    pub kind: GoNextKind,
    pub product_teams: bool,
    pub actions: Vec<GoAction>,
}

/// Payload for an active Go limit / refusal tray.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoLimit {
    pub name: Option<String>,
    pub reset_at: Option<i64>,
    pub link: String,
    pub next: Option<GoNext>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub session_id: String,
    pub model_key: String,
    pub limit: GoLimit,
}

/// Explicit Go-limit tray lifecycle: either hidden or shown for one session and model selection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Hidden,
    Shown(Shown),
}

#[derive(Debug, Default)]
pub struct GoLimitTray {
    pub state: State,
}

pub enum Event {
    StepFailed { session_id: String, model_key: String, limit: GoLimit },
    StepStarted { session_id: String },
    ModelChanged { session_id: String, model_key: String },
    SessionDeleted { session_id: String },
    Dismiss,
}

pub fn step(state: &mut State, event: Event) -> bool {
    match event {
        Event::StepFailed { session_id, model_key, limit } => {
            let next = State::Shown(Shown { session_id, model_key, limit });
            if *state == next {
                return false;
            }
            *state = next;
            true
        }
        Event::StepStarted { session_id } => match state {
            State::Shown(shown) if shown.session_id == session_id => {
                *state = State::Hidden;
                true
            }
            _ => false,
        },
        Event::ModelChanged { session_id, model_key } => match state {
            State::Shown(shown) if shown.session_id == session_id && shown.model_key != model_key => {
                *state = State::Hidden;
                true
            }
            _ => false,
        },
        Event::SessionDeleted { session_id } => match state {
            State::Shown(shown) if shown.session_id == session_id => {
                *state = State::Hidden;
                true
            }
            _ => false,
        },
        Event::Dismiss => {
            if matches!(state, State::Hidden) {
                return false;
            }
            *state = State::Hidden;
            true
        }
    }
}

fn dispatch(s: &mut App, event: Event) -> bool {
    let dominated_noop = match (&s.kernel.slots.untracked(&GO_LIMIT).state, &event) {
        (State::Hidden, Event::StepStarted { .. } | Event::ModelChanged { .. } | Event::SessionDeleted { .. } | Event::Dismiss) => true,
        (State::Shown(shown), Event::StepStarted { session_id } | Event::SessionDeleted { session_id }) if shown.session_id != *session_id => true,
        (State::Shown(shown), Event::ModelChanged { session_id, model_key }) if shown.session_id != *session_id || shown.model_key == *model_key => true,
        _ => false,
    };
    if dominated_noop {
        return false;
    }
    let mut probe = s.kernel.slots.untracked(&GO_LIMIT).state.clone();
    if !step(&mut probe, event) {
        return false;
    }
    s.kernel.slots.get_mut(&GO_LIMIT).state = probe;
    true
}

fn current_model_key(s: &App) -> String {
    let m = s.selection().model;
    format!("{}:{}", m.provider, m.id)
}

/// Resolves `session_id`'s own model key without reading another routed tab's selection.
fn model_key_for(s: &App, session_id: &str) -> Option<String> {
    if matches!(&*s.route, Route::Session { id, .. } if id == session_id) {
        return Some(current_model_key(s));
    }
    s.composer_ext
        .pickers
        .selections
        .get(session_id)
        .map(|sel| &sel.model)
        .or_else(|| s.session(session_id).and_then(|info| info.model.as_deref()))
        .map(|m| format!("{}:{}", m.provider, m.id))
}

/// Decodes the structured `go_notices` notice from a `session.step.failed` error
/// (`next()` in `packages/app/src/session/composer/go-limit-tray.tsx:83-163`).
fn decode_next(ty: &str, status: Option<u16>, body: Option<&str>) -> Option<GoNext> {
    let refusal = decode_go_refusal(body)?;
    let product_teams = refusal.product.as_deref() == Some("go-teams");
    let raw_action = has_raw_go_action(body);
    let actions: Vec<GoAction> = [refusal.action, refusal.secondary].into_iter().flatten().collect();

    if status == Some(402) {
        let source = refusal.source?;
        if actions.is_empty() && (refusal.workspace.is_none() || raw_action) {
            return None;
        }
        return Some(GoNext {
            kind: GoNextKind::EmptyBalance {
                go_balance: source == GoFundingSource::GoBalance,
                admin_only: actions.is_empty(),
            },
            product_teams,
            actions,
        });
    }

    if ty == "provider.go-limit" {
        let window = refusal.limit_name.as_deref().and_then(GoWindow::from_limit_name);
        if !actions.is_empty() {
            return Some(GoNext {
                kind: GoNextKind::Limit { window, admin_only: false },
                product_teams,
                actions,
            });
        }
        if refusal.workspace.is_some() && !raw_action {
            return Some(GoNext {
                kind: GoNextKind::Limit { window, admin_only: true },
                product_teams,
                actions,
            });
        }
        return None;
    }

    if actions.is_empty() {
        return None;
    }

    match refusal.reason? {
        GoReason::Ended => Some(GoNext { kind: GoNextKind::AccessEnded, product_teams, actions }),
        GoReason::Lapsed => {
            let body_kind = match actions.first().map(|a| a.kind) {
                Some(GoActionKind::Pay) => LapsedBody::Pay,
                Some(GoActionKind::UpdatePayment) => LapsedBody::UpdatePayment,
                _ => LapsedBody::None,
            };
            Some(GoNext { kind: GoNextKind::AccessLapsed { body_kind }, product_teams, actions })
        }
        GoReason::Paused => Some(GoNext {
            kind: GoNextKind::AccessPaused { resumes_at: refusal.resumes_at },
            product_teams,
            actions,
        }),
        GoReason::None | GoReason::Upcoming => None,
    }
}

/// Handles live session events for the Go limit tray (`go-limit-tray.tsx:171-192`).
pub(crate) fn on_event(s: &mut App, ty: &str, session_id: &str, data: &Value, deleted: &[String], selected: bool) -> bool {
    let mut changed = false;
    if selected && !session_id.is_empty() {
        changed |= on_model_changed(s, session_id);
    }
    for del in deleted {
        changed |= dispatch(s, Event::SessionDeleted { session_id: del.clone() });
    }
    if ty == "session.step.failed" && matches!(&*s.route, Route::Session { id, .. } if id == session_id) {
        changed |= on_step_failed(s, session_id, data);
    } else if ty == "session.step.started" && !session_id.is_empty() {
        changed |= dispatch(s, Event::StepStarted { session_id: session_id.to_owned() });
    }
    changed
}

/// Handles a live `session.step.failed` event on the active session
/// (`go-limit-tray.tsx:174-184`).
pub(crate) fn on_step_failed(s: &mut App, session_id: &str, data: &Value) -> bool {
    if s.session(session_id).is_some_and(|i| i.parent.is_some()) {
        return false;
    }
    let err = &data["error"];
    let ty = err["type"].as_str().unwrap_or("");
    let status = err["status"].as_u64().filter(|n| (100..=599).contains(n)).map(|n| n as u16);
    if ty != "provider.go-limit" && ty != "provider.go-access" && status != Some(402) {
        return false;
    }
    let body = err["response"]["body"].as_str();
    let go_notices = crate::session::meta::flags::go_notices(s, session_id);
    let next = go_notices.then(|| decode_next(ty, status, body)).flatten();
    if ty != "provider.go-limit" && next.is_none() {
        return false;
    }
    let reset_at = if ty == "provider.go-limit" {
        let created_ms = data["eventCreated"].as_i64().unwrap_or(*s.now_ms);
        let retry_after_ms = err["retryAfterMs"]
            .as_i64()
            .or_else(|| err["retryAfterMs"].as_f64().filter(|x| x.is_finite() && *x >= 0.0).map(|x| x as i64));
        crate::free_limit::limit_reset_at(created_ms, retry_after_ms)
    } else {
        None
    };
    let legacy = decode_go_limit_legacy(body);
    let name = legacy.as_ref().and_then(|(_, limit_name)| limit_name.clone());
    let link = legacy_go_link(legacy.as_ref().and_then(|(ws, _)| ws.as_deref()));
    let model_key = current_model_key(s);
    dispatch(
        s,
        Event::StepFailed {
            session_id: session_id.to_owned(),
            model_key,
            limit: GoLimit { name, reset_at, link, next },
        },
    )
}

/// Clears the tray when `session_id`'s model selection changes (`go-limit-tray.tsx:171`).
pub(crate) fn on_model_changed(s: &mut App, session_id: &str) -> bool {
    let matches_shown = matches!(
        &s.kernel.slots.untracked(&GO_LIMIT).state,
        State::Shown(shown) if shown.session_id == session_id
    );
    if !matches_shown {
        return false;
    }
    let Some(model_key) = model_key_for(s, session_id) else {
        return false;
    };
    dispatch(s, Event::ModelChanged { session_id: session_id.to_owned(), model_key })
}

/// Whether the Go limit tray is currently shown for `session_id`.
pub(crate) fn shown_for(s: &App, session_id: &str) -> bool {
    matches!(
        &s.kernel.slots.untracked(&GO_LIMIT).state,
        State::Shown(shown) if shown.session_id == session_id
    )
}

/// Narrow memoization stamp for `composer-dock`: `None` while hidden so the composer keystroke
/// hot path pays zero clock or catalog checks when no Go tray is shown.
pub(crate) fn dock_stamp(s: &App) -> Option<(u64, i64, bool)> {
    let Route::Session { id, .. } = &*s.route else { return None };
    if !shown_for(s, id) {
        return None;
    }
    Some((s.kernel.slots.version(&GO_LIMIT), s.now_minute_ms(), has_free_model(s)))
}

fn is_listed_free_model(s: &App, m: &opencode_kit::model::Model) -> bool {
    let pk = &s.composer_ext.pickers;
    let cat = &*pk.catalog;
    let connected = cat.provider_order.is_empty() || cat.provider_order.iter().any(|p| p == &m.provider);
    m.free && !m.is_speed && pk.visible(m) && connected
}

fn has_free_model(s: &App) -> bool {
    s.composer_ext.pickers.catalog.models.iter().any(|m| is_listed_free_model(s, m))
}

fn free_model_key(s: &App) -> Option<String> {
    s.composer_ext
        .pickers
        .catalog
        .models
        .iter()
        .find(|m| is_listed_free_model(s, m))
        .map(|m| m.key.to_string())
}

fn switch_to_free(s: &mut App, tx: &mut Tx) {
    let Some(key) = free_model_key(s) else { return };
    s.apply_selection_for(crate::pickers::Kind::Model, &key);
    dispatch(s, Event::Dismiss);
    tx.instant();
}

fn format_reset(reset_at: Option<i64>, now_ms: i64) -> Option<String> {
    let at = reset_at?;
    let (t, today) = (LocalTime::at(at), LocalTime::at(now_ms));
    let same_day = (t.year, t.month, t.day) == (today.year, today.month, today.day)
        && at - now_ms < 86_400_000;
    let formatted = if same_day { short_time(t) } else { date_time(t) };
    Some(t!("session.goLimit.reset", time = formatted))
}

fn window_label(window: GoWindow) -> &'static str {
    match window {
        GoWindow::FiveHour => t!("session.goLimit.window.fiveHour"),
        GoWindow::Weekly => t!("session.goLimit.window.weekly"),
        GoWindow::Monthly => t!("session.goLimit.window.monthly"),
    }
}

fn action_label(kind: GoActionKind, product_teams: bool) -> String {
    let product = if product_teams { "Go Teams" } else { "Go" };
    match kind {
        GoActionKind::Renew => t!("session.goAction.renew", product = product),
        GoActionKind::Pay => t!("session.goAction.pay").to_owned(),
        GoActionKind::UpdatePayment => t!("session.goAction.updatePayment").to_owned(),
        GoActionKind::Resume => t!("session.goAction.resume", product = product),
        GoActionKind::ExtraUsage => t!("session.goAction.extraUsage").to_owned(),
        GoActionKind::Upgrade => t!("session.goAction.upgrade").to_owned(),
        GoActionKind::AddBalance => t!("session.goAction.addBalance").to_owned(),
    }
}

fn next_title_and_body(next: &GoNext) -> (String, Option<String>) {
    let product = if next.product_teams { "Go Teams" } else { "Go" };
    match next.kind {
        GoNextKind::EmptyBalance { go_balance, admin_only } => {
            let title = if go_balance {
                t!("session.goBalance.goTitle")
            } else {
                t!("session.goBalance.title")
            }
            .to_owned();
            let mut parts = Vec::with_capacity(2);
            if go_balance {
                parts.push(t!("session.goBalance.empty"));
            }
            if admin_only {
                parts.push(t!("session.goBalance.ownerOrAdmin"));
            }
            let body = (!parts.is_empty()).then(|| parts.join(" "));
            (title, body)
        }
        GoNextKind::Limit { window, admin_only } => {
            let title = match window {
                Some(w) => t!("session.goLimit.titleWindow", product = product, name = window_label(w)),
                None => t!("session.goLimit.title").to_owned(),
            };
            let body = admin_only.then(|| t!("session.goLimit.ownerOrAdmin").to_owned());
            (title, body)
        }
        GoNextKind::AccessEnded => (
            t!("session.goAccess.ended", product = product),
            Some(t!("session.goAccess.unchanged").to_owned()),
        ),
        GoNextKind::AccessLapsed { body_kind } => {
            let body = match body_kind {
                LapsedBody::Pay => Some(t!("session.goAccess.lapsedPay").to_owned()),
                LapsedBody::UpdatePayment => Some(t!("session.goAccess.lapsedUpdatePayment").to_owned()),
                LapsedBody::None => None,
            };
            (t!("session.goAccess.lapsed", product = product), body)
        }
        GoNextKind::AccessPaused { resumes_at } => match resumes_at {
            Some(at) => (
                t!("session.goAccess.paused", product = product, date = month_day(LocalTime::at(at))),
                Some(t!("session.goAccess.pausedBody").to_owned()),
            ),
            None => (t!("session.goAccess.pausedUndated", product = product), None),
        },
    }
}

fn small_button(p: &Pal, key: String, label: String, contrast: bool) -> El {
    let base = row()
        .key(key)
        .role("button")
        .label(label.clone())
        .h(24.0)
        .px(if contrast { 8.0 } else { 6.0 })
        .center()
        .radius(4.0);
    if contrast {
        submit_surface(base, p, true)
            .focus_inset(p)
            .child(text(label).font(UI_MED.features("\"tnum\"")).color(p.q.submit_text))
    } else {
        base.hover(p.hover)
            .press(p.pressed)
            .focus_inset(p)
            .child(text(label).font(UI_MED.features("\"tnum\"")).color(p.faint))
    }
}

/// Renders `SessionGoLimitTray` (`go-limit-tray.tsx:211-278`) when active for `session_id`.
pub(crate) fn tray(s: &App, p: &Pal, session_id: &str) -> Option<El> {
    let State::Shown(shown) = &s.kernel.slots.get(&GO_LIMIT).state else { return None };
    if shown.session_id != session_id {
        return None;
    }
    let current = &shown.limit;
    let has_free = has_free_model(s);
    let reset = format_reset(current.reset_at, s.now_minute_ms());

    let mut action_els: Vec<El> = Vec::new();
    match &current.next {
        Some(next) => {
            for (index, action) in next.actions.iter().enumerate() {
                let label = action_label(action.kind, next.product_teams);
                let url = action.url.clone();
                let btn = small_button(p, format!("session-go-next-{index}"), label, index == 0 && !has_free)
                    .on_press(move |_: &mut App, tx: &mut Tx| {
                        crate::open_in::open_external(tx, &url);
                    });
                action_els.push(btn);
            }
        }
        None => {
            let label = t!("session.goLimit.extraUsage").to_owned();
            let url = current.link.clone();
            let btn = small_button(p, "session-go-limit-extra-usage".to_owned(), label, !has_free)
                .on_press(move |_: &mut App, tx: &mut Tx| {
                    crate::open_in::open_external(tx, &url);
                });
            action_els.push(btn);
        }
    }
    if has_free {
        let label = t!("session.goLimit.switchFree").to_owned();
        action_els.push(
            small_button(p, "session-go-limit-free".to_owned(), label, true).on_press(switch_to_free),
        );
    }
    let dismiss = row()
        .key("session-go-limit-dismiss")
        .role("button")
        .label_static(t!("common.dismiss"))
        .size(24.0, 24.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(|s: &mut App, tx: &mut Tx| {
            dispatch(s, Event::Dismiss);
            tx.instant();
        })
        .child(icon(&ic::CLOSE, 14.0).color(p.icon_muted));
    action_els.push(dismiss);

    let mut actions = row().key("session-go-limit-actions").center_y().gap(4.0).children(action_els);
    if current.next.is_some() {
        actions = actions.flex_wrap().justify_end();
    }

    let frame = row()
        .key("session-go-limit-tray")
        .role("status")
        .w_full()
        .max_w(dock_w())
        .mb(-TUCK)
        .pl(12.0)
        .pr(6.0)
        .pt(6.0)
        .pb(TUCK + 6.0)
        .radius(10.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_in(p.border))
        .center_y();

    let el = match &current.next {
        Some(next) => {
            let (title, body) = next_title_and_body(next);
            let mut detail_parts = Vec::with_capacity(2);
            if let Some(reset) = reset {
                detail_parts.push(reset);
            }
            if let Some(body) = body {
                detail_parts.push(body);
            }
            let detail = (!detail_parts.is_empty()).then(|| detail_parts.join(" "));
            let message = col()
                .key("session-go-limit-message")
                .grow(1.0)
                .shrink()
                .min_w(WRAP_MIN_W.min((opencode_ui::style::content_w() - 18.0).max(0.0)))
                .child(text(title.clone()).key("title").font(UI_MED.features("\"tnum\"")).color(p.text).wrap().w_full())
                .children(detail.as_ref().map(|d| {
                    text(d.clone()).key("body").font(UI.features("\"tnum\"")).color(p.muted).wrap().w_full()
                }));
            let a11y = match detail {
                Some(d) => format!("{title} {d}"),
                None => title,
            };
            frame
                .label(a11y)
                .flex_wrap()
                .gaps(4.0, 10.0)
                .justify_end()
                .child(message)
                .child(actions)
        }
        None => {
            let title = match current.name.as_deref().filter(|n| !n.is_empty()) {
                Some(name) => t!("session.goLimit.titleNamed", name = name),
                None => t!("session.goLimit.title").to_owned(),
            };
            let full = match reset {
                Some(reset) => format!("{title} {reset}"),
                None => title.clone(),
            };
            let message = text(full.clone())
                .key("session-go-limit-message")
                .font(UI.features("\"tnum\""))
                .color(p.muted)
                .spans(vec![Span::new(0, title.len()).weight(530.0).color(p.text)])
                .truncate_fade()
                .grow(1.0)
                .shrink()
                .min_w(0.0);
            frame.label(full).gap(10.0).child(message).child(actions)
        }
    };
    Some(el)
}

/// Kernel feature registration for the Go usage-limit / refusal composer tray.
pub struct GoLimitFeature;

impl Feature<App> for GoLimitFeature {
    fn id(&self) -> &'static str {
        "feature.go_limit"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&GO_LIMIT);
    }
}

fn seed_scene(s: &mut App, go_notices: bool, error: Value) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    let Route::Session { id, .. } = (*s.route).clone() else { return };
    let dir = s.session(&id).map(|i| i.directory.clone()).filter(|d| !d.is_empty());
    crate::session::meta::flags::set_fixture(s, dir, "go_notices", go_notices);
    let now = *s.now_ms;
    s.apply_event(
        "session.prompted",
        &json!({ "sessionID": id, "messageID": "msg_go_scene_user", "text": "Refactor the parser", "eventCreated": now }),
    );
    s.apply_event(
        "session.step.started",
        &json!({ "sessionID": id, "assistantMessageID": "msg_go_scene", "eventCreated": now + 1 }),
    );
    s.apply_event(
        "session.step.failed",
        &json!({
            "sessionID": id,
            "assistantMessageID": "msg_go_scene",
            "eventCreated": now + 2,
            "error": error,
        }),
    );
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("go-limit", |s| {
        let body = json!({ "metadata": { "workspace": "wrk_go", "limitName": "5 hour" } }).to_string();
        seed_scene(s, false, json!({
            "type": "provider.go-limit",
            "message": "OpenCode Go 5 hour usage limit reached.",
            "status": 429,
            "retryAfterMs": 3_600_000,
            "response": { "body": body },
        }));
    }),
    ("go-notices-ended", |s| {
        let body = json!({
            "error": { "type": "permission_error", "message": "An active OpenCode Go subscription is required." },
            "metadata": {
                "workspace": "wrk_go",
                "reason": "ended",
                "action": { "kind": "renew", "url": "https://opencode.ai/console/wrk_go/go?comeback=1" },
            },
        }).to_string();
        seed_scene(s, true, json!({
            "type": "provider.go-access",
            "message": "An active OpenCode Go subscription is required.",
            "status": 403,
            "response": { "body": body },
        }));
    }),
    ("go-notices-limit", |s| {
        let body = json!({
            "type": "error",
            "error": { "type": "GoUsageLimitError", "message": "OpenCode Go usage limit reached" },
            "metadata": {
                "workspace": "wrk_go",
                "limitName": "5 hour",
                "product": "go",
                "action": { "kind": "extra_usage", "url": "https://opencode.ai/console/wrk_go/go?use_balance=1" },
                "secondary": { "kind": "upgrade", "url": "https://opencode.ai/console/wrk_go/go?upgrade=1" },
            },
        }).to_string();
        seed_scene(s, true, json!({
            "type": "provider.go-limit",
            "message": "OpenCode Go 5 hour usage limit reached.",
            "status": 429,
            "retryAfterMs": 3_600_000,
            "response": { "body": body },
        }));
    }),
    ("go-notices-lapsed", |s| {
        let body = json!({
            "error": { "type": "permission_error", "message": "An active OpenCode Go subscription is required." },
            "metadata": {
                "workspace": "wrk_go",
                "reason": "lapsed",
                "action": { "kind": "pay", "url": "https://opencode.ai/console/wrk_go/go?pay=next-month" },
            },
        }).to_string();
        seed_scene(s, true, json!({
            "type": "provider.go-access",
            "message": "An active OpenCode Go subscription is required.",
            "status": 403,
            "response": { "body": body },
        }));
    }),
    ("go-notices-member", |s| {
        let body = json!({
            "type": "error",
            "error": { "type": "GoUsageLimitError", "message": "OpenCode Go usage limit reached" },
            "metadata": { "workspace": "wrk_go", "limitName": "monthly", "product": "go" },
        }).to_string();
        seed_scene(s, true, json!({
            "type": "provider.go-limit",
            "message": "OpenCode Go monthly usage limit reached.",
            "status": 429,
            "retryAfterMs": 3_600_000,
            "response": { "body": body },
        }));
    }),
    ("go-notices-balance", |s| {
        let body = json!({
            "type": "error",
            "error": { "type": "CreditsError", "message": "Your OpenCode Go limit is used up." },
            "metadata": {
                "workspace": "wrk_go",
                "source": "go_balance",
                "action": { "kind": "add_balance", "url": "https://opencode.ai/console/wrk_go/billing?credits=1" },
            },
        }).to_string();
        seed_scene(s, true, json!({
            "type": "provider.quota",
            "message": "Your OpenCode Go limit is used up.",
            "status": 402,
            "response": { "body": body },
        }));
    }),
]);