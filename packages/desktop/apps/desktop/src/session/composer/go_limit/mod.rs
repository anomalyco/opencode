//! OpenCode Go usage-limit & subscription-standing tray (`packages/app/src/session/composer/go-limit-tray.tsx`,
//! `anomalyco/opencode#68526`, `#69590`, `#69619`, `#69823`).
//!
//! A tray that sits above and tucks under the session composer (like the queue tray) when an
//! OpenCode Go subscriber hits a usage limit, when Go refuses for its subscription standing
//! (`ended`, `lapsed`, `paused`), on an empty balance (`402`), or when a free-limit refusal says
//! the workspace has OpenCode Go (`provider.go-active`).
//!
//! State lives in an explicit per-window state machine (`State::Hidden` | `State::Shown`) stored in
//! `App::kernel.slots`.

#[cfg(not(target_arch = "wasm32"))]
mod scenes;
mod view;

use std::cell::Cell;
use std::collections::HashSet;

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::model::{
    GoAction, GoActionKind, GoFundingSource, GoProduct, GoReason, GoWindow, Message, ModelRef,
    NoticeKind, decode_go_limit_legacy, decode_go_refusal, has_raw_go_action, legacy_go_link,
};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use rune::{El, Tracked, Tx};
use serde_json::Value;

use crate::jobs::Apply;
use crate::pickers::PickerHost as _;
use crate::servers::runtime::same_peer_key;
use crate::{App, Route};

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) use scenes::{go_access_error, go_limit_error};

pub(crate) fn tray_ready(s: &App, p: &Pal, session_id: &str) -> Option<El> {
    view::tray(s, p, session_id)
}

/// Renders `SessionGoLimitTray`, routing across `#[rune::split("composer_guards")]` on split web.
pub(crate) fn tray(s: &App, p: &Pal, session_id: &str) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (crate::location_missing::split::eager_module().go_limit_tray)(s, p, session_id)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = crate::location_missing::split::lazy::ready_tracked(s)
            && let Some(el) = (m.go_limit_tray)(s, p, session_id)
        {
            return Some(el);
        }
        if shown_for(s, session_id) {
            return crate::location_missing::split::lazy::render_go_limit_tray(s, p);
        }
        let server = match &*s.route {
            Route::Session { server, id } if id == session_id => server,
            _ => s.checkout.active_untracked(),
        };
        if crate::location_missing::split::lazy::pending_go_tray_version(s, server, session_id).is_some() {
            return crate::location_missing::split::lazy::render_go_limit_tray(s, p);
        }
        None
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn dismiss(s: &mut App) {
    let _changed = dispatch(s, Event::Dismiss);
}

/// Window in which a refused step loaded from history still opens the tray once
/// (`recentFailure`, `go-limit-tray.tsx:87-99`, `opencode#69590`).
const RECENT_FAILURE_MS: i64 = 60_000;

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
    /// Free limit refused a workspace that has OpenCode Go (`provider.go-active`, `opencode#69823`).
    GoActive,
}

/// What OpenCode Console's refusal metadata says, and the steps it offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoNext {
    pub kind: GoNextKind,
    pub product: GoProduct,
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

impl GoLimit {
    pub fn is_go_active(&self) -> bool {
        self.next.as_ref().is_some_and(|n| matches!(n.kind, GoNextKind::GoActive))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PollStamp {
    route_ver: u64,
    checkout_ver: u64,
    transcripts_id: u64,
    own_transcript_ver: u64,
    sessions_structural: (u64, u64),
    catalog_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub server: ServerKey,
    pub session_id: String,
    pub model_key: Option<String>,
    pub limit: GoLimit,
}

impl Shown {
    pub(super) fn matches_session(&self, server: &ServerKey, session_id: &str) -> bool {
        self.session_id == session_id && same_peer_key(&self.server, server)
    }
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
    /// Per-server set of already-shown refusal keys (`(server, "{session_id}:{assistant_id}:{created_ms}")`),
    /// so leaving a session and coming back while its refusal is still fresh does not re-show it.
    pub(super) handled: HashSet<(ServerKey, String)>,
    /// Per-session stamp gate keyed on `own_transcript_version` and `sessions_structural_version`
    /// so unrelated transcripts and pure `.cost` updates skip history scans while server swaps
    /// always re-check.
    poll_stamp: Cell<Option<PollStamp>>,
    /// Monotonic id for in-flight "Choose a Go model" catalog reloads.
    choose_seq: u64,
    /// Active reload id while waiting on `/api/provider` + `/api/model`; cleared on completion
    /// or any tray state transition.
    choosing: Option<u64>,
}

pub enum Event {
    StepFailed { server: ServerKey, session_id: String, model_key: Option<String>, limit: GoLimit },
    StepStarted { server: ServerKey, session_id: String },
    ModelChanged { server: ServerKey, session_id: String, model_key: Option<String> },
    SessionDeleted { server: ServerKey, session_id: String },
    ForgetServer { server: ServerKey },
    Dismiss,
}

pub fn step(state: &mut State, event: Event) -> bool {
    match event {
        Event::StepFailed { server, session_id, model_key, limit } => {
            if let State::Shown(cur) = state
                && cur.matches_session(&server, &session_id)
                && cur.model_key == model_key
                && cur.limit == limit
            {
                return false;
            }
            *state = State::Shown(Shown { server, session_id, model_key, limit });
            true
        }
        Event::StepStarted { server, session_id } | Event::SessionDeleted { server, session_id } => match state {
            State::Shown(shown) if shown.matches_session(&server, &session_id) => {
                *state = State::Hidden;
                true
            }
            _ => false,
        },
        Event::ForgetServer { server } => match state {
            State::Shown(shown) if same_peer_key(&shown.server, &server) => {
                *state = State::Hidden;
                true
            }
            _ => false,
        },
        Event::ModelChanged { server, session_id, model_key } => match state {
            // Switching models dismisses the tray; the session's model loading after a refusal it
            // shows from history records the key without dismissing (`go-limit-tray.tsx:236-245`).
            State::Shown(shown) if shown.matches_session(&server, &session_id) => match (&shown.model_key, model_key) {
                (None, Some(next)) => {
                    shown.model_key = Some(next);
                    true
                }
                (Some(prev), Some(next)) if *prev != next => {
                    *state = State::Hidden;
                    true
                }
                _ => false,
            },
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

pub(super) fn dispatch(s: &mut App, event: Event) -> bool {
    let dominated_noop = match (&s.kernel.slots.untracked(&GO_LIMIT).state, &event) {
        (State::Hidden, Event::StepStarted { .. } | Event::ModelChanged { .. } | Event::SessionDeleted { .. } | Event::ForgetServer { .. } | Event::Dismiss) => true,
        (State::Shown(shown), Event::StepStarted { server, session_id } | Event::SessionDeleted { server, session_id }) if !shown.matches_session(server, session_id) => true,
        (State::Shown(shown), Event::ForgetServer { server }) if !same_peer_key(&shown.server, server) => true,
        (State::Shown(shown), Event::ModelChanged { server, session_id, model_key })
            if !shown.matches_session(server, session_id) || model_key.is_none() || shown.model_key == *model_key =>
        {
            true
        }
        _ => false,
    };
    if dominated_noop {
        return false;
    }
    let mut probe = s.kernel.slots.untracked(&GO_LIMIT).state.clone();
    if !step(&mut probe, event) {
        return false;
    }
    let slot = s.kernel.slots.get_mut(&GO_LIMIT);
    slot.state = probe;
    slot.choosing = None;
    true
}

fn non_empty_model(m: &ModelRef) -> Option<String> {
    (!m.provider.is_empty() && !m.id.is_empty()).then(|| format!("{}:{}", m.provider, m.id))
}

/// Resolves `session_id`'s own model key without mistaking an unloaded session's catalog fallback
/// for the session's model (`go-limit-tray.tsx:236-245`).
fn model_key_for(s: &App, session_id: &str) -> Option<String> {
    if let Some(sel) = s.composer_ext.pickers.selections.get(session_id)
        && let Some(key) = non_empty_model(&sel.model)
    {
        return Some(key);
    }
    if let Some(info) = s.session(session_id) {
        if let Some(key) = info.model.as_deref().and_then(non_empty_model) {
            return Some(key);
        }
        let active = s.checkout.active_untracked();
        if matches!(&*s.route, Route::Session { server, id } if id == session_id && same_peer_key(server, active)) {
            return non_empty_model(&s.selection().model);
        }
    }
    None
}

/// Decodes the structured Go notice from a `session.step.failed` error
/// (`next()` in `packages/app/src/session/composer/go-limit-tray.tsx:136-216`).
fn decode_next(ty: &str, status: Option<u16>, body: Option<&str>) -> Option<GoNext> {
    let refusal = decode_go_refusal(body)?;
    let product = GoProduct::from_product(refusal.product.as_deref());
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
            product,
            actions,
        });
    }

    if ty == "provider.go-limit" {
        let window = refusal.limit_name.as_deref().and_then(GoWindow::from_limit_name);
        let admin_only = actions.is_empty();
        if admin_only && (refusal.workspace.is_none() || raw_action) {
            return None;
        }
        return Some(GoNext { kind: GoNextKind::Limit { window, admin_only }, product, actions });
    }

    if actions.is_empty() {
        return None;
    }

    match refusal.reason? {
        GoReason::Ended => Some(GoNext { kind: GoNextKind::AccessEnded, product, actions }),
        GoReason::Lapsed => {
            let body_kind = match actions.first().map(|a| a.kind) {
                Some(GoActionKind::Pay) => LapsedBody::Pay,
                Some(GoActionKind::UpdatePayment) => LapsedBody::UpdatePayment,
                _ => LapsedBody::None,
            };
            Some(GoNext { kind: GoNextKind::AccessLapsed { body_kind }, product, actions })
        }
        GoReason::Paused => Some(GoNext {
            kind: GoNextKind::AccessPaused { resumes_at: refusal.resumes_at },
            product,
            actions,
        }),
        GoReason::None | GoReason::Upcoming => None,
    }
}

/// Handles live session events for the Go limit tray (`go-limit-tray.tsx:236-274`).
pub(crate) fn on_event(s: &mut App, ty: &str, session_id: &str, data: &Value, deleted: &[String], selected: bool) -> bool {
    let server = s.checkout.active_untracked().clone();
    let mut changed = false;
    if selected && !session_id.is_empty() {
        changed |= on_model_changed(s, session_id);
    }
    for del in deleted {
        changed |= dispatch(s, Event::SessionDeleted { server: server.clone(), session_id: del.clone() });
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            changed |= crate::location_missing::split::lazy::cancel_go_for_session(s, &server, del);
        }
    }
    if ty == "session.step.failed"
        && matches!(&*s.route, Route::Session { server: rsrv, id } if id == session_id && same_peer_key(rsrv, &server))
    {
        changed |= on_step_failed(s, session_id, data);
    } else if ty == "session.step.started" && !session_id.is_empty() {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            changed |= crate::location_missing::split::lazy::cancel_go_for_session(s, &server, session_id);
        }
        changed |= dispatch(s, Event::StepStarted { server, session_id: session_id.to_owned() });
    }
    changed
}

struct FailureRef<'a> {
    assistant_id: &'a str,
    created_ms: i64,
    ty: &'a str,
    status: Option<u16>,
    retry_after_ms: Option<i64>,
    body: Option<&'a str>,
}

/// Owned Go/402 step-failure payload forwarded across `#[rune::split("composer_guards")]`.
pub(crate) struct GoFailureInput {
    pub(crate) server: ServerKey,
    pub(crate) session_id: String,
    pub(crate) assistant_id: String,
    pub(crate) created_ms: i64,
    pub(crate) ty: String,
    pub(crate) status: Option<u16>,
    pub(crate) retry_after_ms: Option<i64>,
    pub(crate) body: Option<String>,
}

fn is_handled(s: &App, server: &ServerKey, key: &str) -> bool {
    s.kernel
        .slots
        .untracked(&GO_LIMIT)
        .handled
        .iter()
        .any(|(srv, k)| k == key && same_peer_key(srv, server))
}

fn claim_tray(s: &mut App, server: &ServerKey, session_id: &str, assistant_id: &str, created_ms: i64) -> bool {
    let key = format!("{session_id}:{assistant_id}:{created_ms}");
    if is_handled(s, server, &key) {
        return false;
    }
    let handled = &mut s.kernel.slots.get_mut(&GO_LIMIT).handled;
    if handled.len() >= 256 {
        handled.clear();
    }
    handled.insert((server.clone(), key));
    true
}

pub(crate) fn show_failure_ready(s: &mut App, input: GoFailureInput) -> bool {
    if s.session(&input.session_id).is_some_and(|i| i.parent.is_some()) {
        return false;
    }
    if !input.assistant_id.is_empty()
        && !claim_tray(s, &input.server, &input.session_id, &input.assistant_id, input.created_ms)
    {
        return false;
    }
    let body = input.body.as_deref();
    let next = if input.ty == "provider.go-active" {
        Some(GoNext { kind: GoNextKind::GoActive, product: GoProduct::Go, actions: Vec::new() })
    } else {
        decode_next(&input.ty, input.status, body)
    };
    if input.ty != "provider.go-limit" && next.is_none() {
        return false;
    }
    let reset_at = if input.ty == "provider.go-limit" {
        crate::free_limit::limit_reset_at(input.created_ms, input.retry_after_ms)
    } else {
        None
    };
    let legacy = decode_go_limit_legacy(body);
    let name = legacy.as_ref().and_then(|(_, limit_name)| limit_name.clone());
    let link = legacy_go_link(legacy.as_ref().and_then(|(ws, _)| ws.as_deref()));
    let model_key = model_key_for(s, &input.session_id);
    dispatch(
        s,
        Event::StepFailed {
            server: input.server,
            session_id: input.session_id,
            model_key,
            limit: GoLimit { name, reset_at, link, next },
        },
    )
}

fn show_failure(s: &mut App, server: ServerKey, session_id: &str, f: FailureRef<'_>) -> bool {
    if s.session(session_id).is_some_and(|i| i.parent.is_some()) {
        return false;
    }
    if f.ty != "provider.go-limit"
        && f.ty != "provider.go-access"
        && f.ty != "provider.go-active"
        && f.status != Some(402)
    {
        return false;
    }
    if !f.assistant_id.is_empty() {
        let key = format!("{session_id}:{}:{}", f.assistant_id, f.created_ms);
        if is_handled(s, &server, &key) {
            return false;
        }
    }
    let input = GoFailureInput {
        server,
        session_id: session_id.to_owned(),
        assistant_id: f.assistant_id.to_owned(),
        created_ms: f.created_ms,
        ty: f.ty.to_owned(),
        status: f.status,
        retry_after_ms: f.retry_after_ms,
        body: f.body.map(str::to_owned),
    };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (crate::location_missing::split::eager_module().go_limit_show_failure)(s, input)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = crate::location_missing::split::ready_module(s) {
        let _cleared = crate::location_missing::split::lazy::cancel_go_for_session(
            s,
            &input.server,
            &input.session_id,
        );
        (m.go_limit_show_failure)(s, input)
    } else {
        let model_key = model_key_for(s, session_id);
        crate::location_missing::split::lazy::enqueue_go_failure(s, input, model_key)
    }
}

/// Handles a live `session.step.failed` event on the active session
/// (`go-limit-tray.tsx:247-257`).
pub(crate) fn on_step_failed(s: &mut App, session_id: &str, data: &Value) -> bool {
    let err = &data["error"];
    let ty = err["type"].as_str().unwrap_or("");
    let status = err["status"].as_u64().filter(|n| (100..=599).contains(n)).map(|n| n as u16);
    let created_ms = data["eventCreated"].as_i64().unwrap_or(*s.now_ms);
    let retry_after_ms = err["retryAfterMs"]
        .as_i64()
        .or_else(|| err["retryAfterMs"].as_f64().filter(|x| x.is_finite() && *x >= 0.0).map(|x| x as i64));
    let assistant_id = data["assistantMessageID"].as_str().unwrap_or("");
    let body = err["response"]["body"].as_str();
    let server = s.checkout.active_untracked().clone();
    show_failure(s, server, session_id, FailureRef { assistant_id, created_ms, ty, status, retry_after_ms, body })
}

/// Clears the tray when `session_id`'s model selection changes (`go-limit-tray.tsx:236-245`).
pub(crate) fn on_model_changed(s: &mut App, session_id: &str) -> bool {
    let server = s.checkout.active_untracked();
    let matches_shown = matches!(
        &s.kernel.slots.untracked(&GO_LIMIT).state,
        State::Shown(shown) if shown.matches_session(server, session_id)
    );
    if !matches_shown {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(model_key) = model_key_for(s, session_id) {
            let server = server.clone();
            return crate::location_missing::split::lazy::on_go_model_changed(s, &server, session_id, &model_key);
        }
        return false;
    }
    let server = server.clone();
    let Some(model_key) = model_key_for(s, session_id) else {
        return false;
    };
    dispatch(s, Event::ModelChanged { server, session_id: session_id.to_owned(), model_key: Some(model_key) })
}

/// Dismisses any tray and drops handled refusal keys belonging to `server` (or an aliased peer).
pub(crate) fn forget_server(app: &mut App, server: &ServerKey) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    crate::location_missing::split::lazy::cancel_for_server(app, server);
    if app.kernel.slots.try_untracked(&GO_LIMIT).is_none() {
        return;
    }
    let _ = dispatch(app, Event::ForgetServer { server: server.clone() });
    let has_handled = app
        .kernel
        .slots
        .untracked(&GO_LIMIT)
        .handled
        .iter()
        .any(|(srv, _)| same_peer_key(srv, server));
    if has_handled {
        let handled = &mut app.kernel.slots.get_mut(&GO_LIMIT).handled;
        handled.retain(|(srv, _)| !same_peer_key(srv, server));
        if handled.is_empty() {
            handled.shrink_to_fit();
        }
    }
    app.kernel.slots.untracked(&GO_LIMIT).poll_stamp.set(None);
}

/// Recovers a fresh (`<= 60 s`) Go/limit refusal from the active session's history when the
/// refusal arrived before the session view was routed (e.g. a new session's first prompt while
/// its draft was promoting), and records the session's model once it finishes loading
/// (`go-limit-tray.tsx:261-266`, `region.tsx:294-300`, `opencode#69590`).
fn poll(s: &mut App, _now: f64, _tx: &mut Tx) -> bool {
    let route_ver = Tracked::version(&s.route);
    let checkout_ver = s.checkout.version();
    let (server, id) = match Tracked::untracked(&s.route) {
        Route::Session { server, id } => (server, id.as_str()),
        _ => {
            let stamp = PollStamp { route_ver, checkout_ver, ..PollStamp::default() };
            let slot = s.kernel.slots.untracked(&GO_LIMIT);
            if slot.poll_stamp.get() != Some(stamp) {
                slot.poll_stamp.set(Some(stamp));
            }
            return false;
        }
    };
    if !same_peer_key(server, s.checkout.active_untracked()) {
        return false;
    }
    let stamp = PollStamp {
        route_ver,
        checkout_ver,
        transcripts_id: Tracked::id(&s.transcripts),
        own_transcript_ver: s.own_transcript_version(id),
        sessions_structural: crate::session_cost::sessions_structural_version(s),
        catalog_len: Tracked::untracked(&s.composer_ext.pickers.catalog).models.len(),
    };
    let slot = s.kernel.slots.untracked(&GO_LIMIT);
    if slot.poll_stamp.get() == Some(stamp) {
        return false;
    }
    slot.poll_stamp.set(Some(stamp));

    let needs_model = matches!(
        &slot.state,
        State::Shown(shown) if shown.matches_session(server, id) && shown.model_key.is_none()
    );
    let model_update = needs_model
        .then(|| model_key_for(s, id).map(|model_key| (server.clone(), id.to_owned(), model_key)))
        .flatten();
    let now_ms = *s.now_ms;
    let recent = Tracked::untracked(&s.transcripts).get(id).and_then(|t| {
        let last = t
            .messages
            .iter()
            .rfind(|m| !matches!(m, Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_))))?;
        let Message::Assistant(a) = last else { return None };
        let failure = a.failure()?;
        let completed = a.completed.get()?;
        if now_ms.saturating_sub(completed) > RECENT_FAILURE_MS {
            return None;
        }
        Some((server.clone(), id.to_owned(), a.id.clone(), completed, failure.clone()))
    });

    let mut changed = false;
    if let Some((srv, sid, model_key)) = model_update {
        changed |= dispatch(s, Event::ModelChanged { server: srv, session_id: sid, model_key: Some(model_key) });
    }
    if let Some((server, session_id, assistant_id, created_ms, err)) = recent {
        changed |= show_failure(
            s,
            server,
            &session_id,
            FailureRef {
                assistant_id: &assistant_id,
                created_ms,
                ty: &err.kind,
                status: err.status,
                retry_after_ms: err.retry_after_ms,
                body: err.body.as_deref(),
            },
        );
        changed |= crate::rewind::limit_recall::recall_recent_limit(s, &session_id);
    }
    changed
}

fn shown_on(s: &App, server: &ServerKey, session_id: &str) -> bool {
    matches!(
        &s.kernel.slots.untracked(&GO_LIMIT).state,
        State::Shown(shown) if shown.matches_session(server, session_id)
    )
}

/// Whether the Go limit tray is currently shown for `session_id`.
pub(crate) fn shown_for(s: &App, session_id: &str) -> bool {
    let server = match Tracked::untracked(&s.route) {
        Route::Session { server, id } if id == session_id => server,
        _ => s.checkout.active_untracked(),
    };
    shown_on(s, server, session_id)
}

/// Narrow memoization stamp for `composer-dock`: `None` while hidden so the composer keystroke
/// hot path pays zero clock or catalog checks when no Go tray is shown.
pub(crate) fn dock_stamp(s: &App) -> Option<(u64, i64, bool)> {
    let Route::Session { server, id } = &*s.route else { return None };
    if shown_on(s, server, id) {
        return Some((s.kernel.slots.version(&GO_LIMIT), s.now_minute_ms(), has_free_model(s)));
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(ver) = crate::location_missing::split::lazy::pending_go_tray_version(s, server, id) {
        return Some((s.kernel.slots.version(&GO_LIMIT) ^ ver.rotate_left(17), 0, false));
    }
    None
}

fn is_listed_free_model(s: &App, m: &opencode_kit::model::Model) -> bool {
    let pk = &s.composer_ext.pickers;
    let cat = &*pk.catalog;
    let connected = cat.provider_order.is_empty() || cat.provider_order.iter().any(|p| p.as_str() == m.provider());
    m.free() && !m.is_speed() && pk.visible(m) && connected
}

pub(super) fn has_free_model(s: &App) -> bool {
    s.composer_ext.pickers.catalog.models.iter().any(|m| is_listed_free_model(s, m))
}

pub(super) fn free_model_key(s: &App) -> Option<String> {
    s.composer_ext
        .pickers
        .catalog
        .models
        .iter()
        .find(|m| is_listed_free_model(s, m))
        .map(|m| m.key.to_string())
}

fn go_model_keys(s: &App) -> Vec<String> {
    let cat = &*s.composer_ext.pickers.catalog;
    let connected = cat.provider_order.is_empty() || cat.provider_order.iter().any(|p| p.as_str() == "opencode-go");
    if !connected {
        return Vec::new();
    }
    cat.models
        .iter()
        .filter(|m| m.provider() == "opencode-go" && !m.is_speed())
        .map(|m| m.key.to_string())
        .collect()
}

fn finish_choose_go_synced(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Dismiss);
    let keys = go_model_keys(s);
    // The refusal names the workspace that has Go. If this client is signed in to another one,
    // its catalog has no Go models to pick, so connecting the OpenCode account fixes it.
    if keys.is_empty() {
        s.open_connect(Some("opencode"), false, tx);
        return;
    }
    crate::model_prefs::ensure_loaded(s);
    s.composer_ext.pickers.prefs.set_visibility(keys.iter().map(String::as_str), true);
    s.open_model_picker_for_provider("opencode-go", tx);
}

fn finish_choose_go(
    s: &mut App,
    seq: u64,
    server: &ServerKey,
    session_id: &str,
    dir: Option<&str>,
    read: crate::connect::ProviderModelsRead,
    tx: &mut Tx,
) {
    let same_server = same_peer_key(s.checkout.active_untracked(), server);
    let synced = same_server && crate::connect::apply_provider_models(s, dir, read, tx);
    let still_waiting = same_server && {
        let slot = s.kernel.slots.untracked(&GO_LIMIT);
        slot.choosing == Some(seq)
            && matches!(&slot.state, State::Shown(shown) if shown.matches_session(server, session_id) && shown.limit.is_go_active())
    };
    if s.kernel.slots.untracked(&GO_LIMIT).choosing == Some(seq) {
        s.kernel.slots.get_mut(&GO_LIMIT).choosing = None;
    }
    // A failed sync leaves the tray in place so the user can try again; it says nothing about the workspace.
    if !still_waiting || !synced {
        return;
    }
    if !matches!(&*s.route, Route::Session { server: rsrv, id } if id == session_id && same_peer_key(rsrv, server)) {
        return;
    }
    finish_choose_go_synced(s, tx);
}

/// Reloads `/api/provider` and `/api/model` before opening Go's models (the refusal can arrive
/// before the periodic Console config refresh brought Go in; `chooseGo` in `go-limit-tray.tsx`,
/// `opencode#69823`).
pub(super) fn choose_go(s: &mut App, tx: &mut Tx) {
    let (server, session_id) = match &s.kernel.slots.untracked(&GO_LIMIT).state {
        State::Shown(shown) if shown.limit.is_go_active() => (shown.server.clone(), shown.session_id.clone()),
        _ => return,
    };
    if !same_peer_key(&server, s.checkout.active_untracked())
        || !matches!(&*s.route, Route::Session { server: rsrv, id } if id == &session_id && same_peer_key(rsrv, &server))
    {
        return;
    }
    if !s.live() {
        finish_choose_go_synced(s, tx);
        return;
    }
    if s.kernel.slots.untracked(&GO_LIMIT).choosing.is_some() {
        return;
    }
    let seq = {
        let slot = s.kernel.slots.get_mut(&GO_LIMIT);
        slot.choose_seq = slot.choose_seq.wrapping_add(1);
        let seq = slot.choose_seq;
        slot.choosing = Some(seq);
        seq
    };
    let dir = crate::connect::ConnectHost::agent_directory(s);
    s.job_async(move |srv| async move {
        let read = crate::connect::fetch_provider_models(&srv, dir.as_deref()).await;
        Box::new(move |s: &mut App, tx: &mut Tx| {
            finish_choose_go(s, seq, &server, &session_id, dir.as_deref(), read, tx);
        }) as Apply
    });
}

/// Kernel feature registration for the Go usage-limit / refusal composer tray.
pub struct GoLimitFeature;

impl Feature<App> for GoLimitFeature {
    fn id(&self) -> &'static str {
        "feature.go_limit"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&GO_LIMIT);
        builder.schedule(crate::tick::stage::DERIVE_TIMELINE, "go_limit.poll", poll);
    }
}
