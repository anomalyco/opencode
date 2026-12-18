//! The `Timeline` window-half service: ordered session turn summaries, active visible message
//! anchor tracking, and programmatic scroll-to-message navigation with cross-session switching,
//! history paging with deadlines, sticky header clearance, and optional pulse highlight.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use opencode_kernel::Slot;
use opencode_kit::model::{Message, Part, Transcript};
use opencode_kit::servers::ServerKey;
use opencode_plugin_runtime::bindings::{Encoded, services::timeline as binding};
use opencode_plugin_spec as spec;
pub use opencode_plugin_spec::TurnSummary;
use rune::Tx;
use session_view::timeline::RowContent;

use super::{HostCtx, JsResult, Val, lazy_signals, spec_half, with_app};
use crate::App;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::vm::Vmx;
use crate::servers::runtime::same_peer_key;

/// Duration of the subtle row pulse highlight after `Timeline.ScrollToMessage({ highlight: true })`.
const PULSE_SECS: f64 = 1.5;
/// Maximum older history pages fetched automatically while searching for an unloaded message.
const MAX_HISTORY_PAGES: usize = 20;
/// Maximum wall-clock seconds to wait for a session open or history page before abandoning seek.
const SEEK_TIMEOUT_SECS: f64 = 8.0;
/// Maximum per-session turn summaries retained in the UI-thread LRU cache.
const MAX_TURNS_CACHE: usize = 16;

#[derive(Clone, Debug, PartialEq)]
pub struct SeekQuery {
    pub server: ServerKey,
    pub session: String,
    pub message_id: String,
    pub highlight: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RowTarget {
    pub server: ServerKey,
    pub session: String,
    pub row_key: String,
}

fn current_server_session(app: &App, server: &ServerKey, session: &str) -> bool {
    same_peer_key(crate::servers::runtime::active(app), server)
        && matches!(&*app.route, crate::Route::Session { server: rsrv, id } if id == session && same_peer_key(rsrv, server))
}

/// Explicit state machine for programmatic timeline scroll-to-message navigation.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum TimelineNavState {
    #[default]
    Idle,
    /// Switched to another session and waiting for its route/transcript to settle.
    Opening { target: SeekQuery, deadline: f64 },
    /// Paging older history above the current top message until `message_id` arrives or timeout.
    Paging {
        target: SeekQuery,
        pages_loaded: usize,
        first_msg_id: Option<String>,
        deadline: f64,
    },
    /// Assistant row revealed via `scroll_into_view_in`; placing below sticky header next frame
    /// without touching `MESSAGE_NAV`'s user-prompt cursor.
    Placing { target: RowTarget, highlight: bool },
    /// Briefly highlighting `row_key` after landing.
    Pulsing { target: RowTarget, until: f64 },
}

pub enum TimelineNavEvent {
    BeginOpening { target: SeekQuery, now: f64 },
    BeginPaging { target: SeekQuery, first_msg_id: Option<String>, now: f64 },
    AdvancePage { first_msg_id: Option<String>, now: f64 },
    BeginPlacing { target: RowTarget, highlight: bool },
    Pulse { target: RowTarget, now: f64 },
    Tick { now: f64 },
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimelineNavEffect {
    WakeAt(f64),
    WakeNextFrame,
}

pub fn step(state: &mut TimelineNavState, event: TimelineNavEvent) -> Option<TimelineNavEffect> {
    match event {
        TimelineNavEvent::BeginOpening { target, now } => {
            *state = TimelineNavState::Opening { target, deadline: now + SEEK_TIMEOUT_SECS };
            Some(TimelineNavEffect::WakeNextFrame)
        }
        TimelineNavEvent::BeginPaging { target, first_msg_id, now } => {
            let deadline = now + SEEK_TIMEOUT_SECS;
            *state = TimelineNavState::Paging { target, pages_loaded: 1, first_msg_id, deadline };
            Some(TimelineNavEffect::WakeAt(deadline))
        }
        TimelineNavEvent::AdvancePage { first_msg_id, now } => {
            if let TimelineNavState::Paging { pages_loaded, first_msg_id: f, deadline, .. } = state {
                *pages_loaded += 1;
                *f = first_msg_id;
                *deadline = now + SEEK_TIMEOUT_SECS;
                return Some(TimelineNavEffect::WakeAt(*deadline));
            }
            None
        }
        TimelineNavEvent::BeginPlacing { target, highlight } => {
            *state = TimelineNavState::Placing { target, highlight };
            Some(TimelineNavEffect::WakeNextFrame)
        }
        TimelineNavEvent::Pulse { target, now } => {
            let until = now + PULSE_SECS;
            *state = TimelineNavState::Pulsing { target, until };
            Some(TimelineNavEffect::WakeAt(until))
        }
        TimelineNavEvent::Tick { now } => match state {
            TimelineNavState::Pulsing { until, .. } if now + 1e-3 >= *until => {
                *state = TimelineNavState::Idle;
                None
            }
            TimelineNavState::Opening { deadline, .. }
            | TimelineNavState::Paging { deadline, .. }
                if now + 1e-3 >= *deadline =>
            {
                *state = TimelineNavState::Idle;
                None
            }
            _ => None,
        },
        TimelineNavEvent::Clear => {
            *state = TimelineNavState::Idle;
            None
        }
    }
}

#[derive(Default)]
pub struct TimelineNavSlot {
    pub state: TimelineNavState,
    /// Last anchor hash seen by render-only `Dep::TimelineActive` readers.
    pub last_render_anchor: Cell<u64>,
    /// Cached `has_render_reader` keyed on `(READER_CACHE_GEN, contrib::epoch())`.
    pub cached_reader: Cell<Option<(u64, u64, bool)>>,
}

/// Kernel-registered slot owning plugin timeline scroll paging and pulse highlight state.
pub(crate) static TIMELINE_NAV: Slot<TimelineNavSlot> = Slot::new();

struct TimelineHost {
    plugin: Rc<str>,
}

impl binding::Service for TimelineHost {
    fn turns(
        &self,
        _ctx: &mut HostCtx<'_>,
        session_id: Option<String>,
    ) -> JsResult<Encoded<Vec<TurnSummary>>> {
        if session_id.is_none() {
            cx::read(Dep::Routed);
        }
        let turns = with_app("Timeline.Turns", |app| {
            let sid =
                session_id.as_deref().or_else(|| app.active_session_id()).unwrap_or_default();
            if sid.is_empty() {
                return Ok(Vec::new());
            }
            cx::read(Dep::TimelineTurns(sid.to_owned()));
            Ok(collect_turns(app, sid))
        })?;
        Ok(turns.into())
    }

    fn active_message(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<String>> {
        cx::read(Dep::Routed);
        cx::read(Dep::TimelineActive);
        with_app("Timeline.ActiveMessage", |app| Ok(active_message(app)))
    }

    fn scroll_to_message(
        &self,
        _ctx: &mut HostCtx<'_>,
        session_id: String,
        message_id: String,
        opts: Option<spec::TimelineScrollOptions>,
    ) -> JsResult<bool> {
        let highlight = opts.and_then(|o| o.highlight).unwrap_or(false);
        if message_id.is_empty() {
            return Ok(false);
        }
        with_app("Timeline.ScrollToMessage", |app| {
            let (server, target_sid) = if session_id.is_empty() {
                let crate::Route::Session { server, id } = &*app.route else {
                    return Ok(false);
                };
                (server.clone(), id.clone())
            } else if let crate::Route::Session { server, id } = &*app.route
                && id == &session_id
            {
                (server.clone(), session_id)
            } else if app.session(&session_id).is_some() {
                (crate::servers::runtime::active(app).clone(), session_id)
            } else {
                return Ok(false);
            };
            cx::ask(
                &self.plugin,
                Request::ScrollToMessage { server, session_id: target_sid, message_id, highlight },
            );
            Ok(true)
        })
    }
}

/// Builds the `Timeline` JS service object.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(TimelineHost { plugin: vmx.half.id.clone() }),
    )?;
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}

/// Ordered user and assistant turn summaries for session `sid`.
pub fn collect_turns(app: &App, sid: &str) -> Vec<TurnSummary> {
    let Some(t) = app.transcripts.get(sid) else {
        return Vec::new();
    };
    let revert = app.session(sid).and_then(opencode_kit::model::SessionInfo::revert);
    let busy = app.busy(sid);
    if t.messages.is_empty() { return Vec::new(); }
    let stamp = (rune::Tracked::id(&app.transcripts), app.own_transcript_version(sid), busy);
    if let Some(out) = lookup_turns(sid, stamp, revert) { return out; }
    let mut out = Vec::new();
    struct PendingAssistant {
        id: String,
        timestamp: f64,
        steps: i64,
        all_settled: bool,
        texts: Vec<String>,
    }
    let mut cur: Option<PendingAssistant> = None;
    let flush = |cur: &mut Option<PendingAssistant>, out: &mut Vec<TurnSummary>, is_tail: bool| {
        if let Some(a) = cur.take() {
            out.push(TurnSummary {
                id: a.id.clone(),
                message_id: a.id,
                role: spec::TurnRole::Assistant,
                text: a.texts.join("\n\n"),
                timestamp: a.timestamp,
                steps: a.steps,
                completed: a.all_settled && !(is_tail && busy),
            });
        }
    };

    for msg in &t.messages[..t.visible_len(revert)] {
        match msg {
            Message::User { id, text } => {
                flush(&mut cur, &mut out, false);
                let ts = opencode_kit::model::user_created(id).unwrap_or(0) as f64;
                out.push(TurnSummary {
                    id: id.clone(),
                    message_id: id.clone(),
                    role: spec::TurnRole::User,
                    text: text.as_cow().into_owned(),
                    timestamp: ts,
                    steps: 1,
                    completed: true,
                });
            }
            Message::Assistant(a) => {
                let ts = if a.created > 0 { a.created } else { a.completed.unwrap_or(0) };
                let entry = cur.get_or_insert_with(|| PendingAssistant {
                    id: a.id.clone(),
                    timestamp: ts as f64,
                    steps: 0,
                    all_settled: true,
                    texts: Vec::new(),
                });
                entry.steps += 1;
                entry.all_settled &= a.completed.is_some() || a.has_error();
                if entry.timestamp == 0.0 && ts > 0 {
                    entry.timestamp = ts as f64;
                }
                for part in &a.parts {
                    if let Part::Text { text } = part
                        && !text.is_blank()
                    {
                        entry.texts.push(text.with_str(|s| s.trim().to_owned()));
                    }
                }
            }
            Message::Note { .. } => flush(&mut cur, &mut out, false),
            Message::Notice(_) | Message::Compaction(_) => {}
        }
    }
    flush(&mut cur, &mut out, true);
    store_turns(sid, stamp, revert, &out);
    out
}

/// O(1) version hash for `Dep::TimelineTurns(sid)` and `Timeline.Changed`.
pub fn turns_version_for(app: &App, sid: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    sid.hash(&mut h);
    if !sid.is_empty() {
        (rune::Tracked::id(&app.transcripts), app.own_transcript_version(sid)).hash(&mut h);
        app.session(sid).and_then(opencode_kit::model::SessionInfo::revert).hash(&mut h);
        app.busy(sid).hash(&mut h);
    }
    h.finish()
}

/// O(1) version hash for `Timeline.Changed` on the active session.
pub fn turns_version(app: &App) -> u64 {
    turns_version_for(app, app.active_session_id().unwrap_or_default())
}

fn seeking_prompt<'a>(app: &'a App, sid: &str) -> Option<&'a str> {
    match &app.kernel.slots.untracked(&crate::message_nav::MESSAGE_NAV).cursor {
        crate::message_nav::Cursor::Selected {
            session,
            prompt,
            seek:
                crate::message_nav::Seek::Revealing
                | crate::message_nav::Seek::Placing
                | crate::message_nav::Seek::Fresh { .. },
            ..
        } if session == sid => Some(prompt.as_str()),
        _ => None,
    }
}

/// Cheap O(1) anchor stamp read by `plugin_watched_stamp`, `surfaces_version`,
/// `stamp_surface_deps`, and `dep_version` without projecting timeline rows on 120 Hz scroll ticks.
pub fn active_anchor_stamp(app: &App) -> u64 {
    use session_view::TimelineHost as H;
    let mut h = std::hash::DefaultHasher::new();
    let Some(sid) = app.active_session_id() else { return 0; };
    sid.hash(&mut h);
    if let Some(prompt) = seeking_prompt(app, sid) { (1u8, prompt).hash(&mut h); return h.finish(); }
    let Some((row_key, _)) = app.timeline_fx.ends.recall.place(sid) else { return h.finish(); };
    (2u8, &row_key).hash(&mut h);
    if row_key.starts_with("u-") || row_key.starts_with("ui-") { return h.finish(); }
    let Some(t) = rune::Tracked::untracked(&app.transcripts).get(sid) else { 0u8.hash(&mut h); return h.finish(); };
    let revert = app.session_untracked(sid).and_then(opencode_kit::model::SessionInfo::revert);
    // Keep the tracked `app.settings` read previously made inside `session_view::timeline::rows`.
    let s = &*app.settings;
    (1u8, app.own_transcript_summary_version(sid), revert, s.turn_diffs, s.timeline_detail, s.new_code_mode_timeline(), H::full_codemode(app, sid)).hash(&mut h);
    let base = row_key.strip_prefix("gap-").unwrap_or(&row_key);
    let pending_gap = row_key.strip_prefix("gap-u-").or_else(|| row_key.strip_prefix("gap-ui-"));
    if base.starts_with("pending-footer-") || base.starts_with("cmpq-") || pending_gap.is_some_and(|id| !t.contains_hot_id(id)) {
        (rune::Tracked::id(&app.inboxes), rune::Tracked::version(&app.inboxes)).hash(&mut h);
    } else if let Some(id) = row_key.strip_prefix("c-ev-").or_else(|| row_key.strip_prefix("a-")).or_else(|| row_key.strip_prefix("c-")).or_else(|| row_key.strip_prefix("n-")) {
        rune::Tracked::untracked(&app.inboxes).get(sid).is_some_and(|i| i.waiting_notices().any(|n| n.id == id)).hash(&mut h);
    } else if base == "fork-origin" {
        active_message(app).hash(&mut h);
    } else if row_key.starts_with("tail-") || row_key.starts_with("gap-reply-") {
        let run = H::run_state(app, sid);
        let hint = H::turn_tail_extra_version(app, sid).map(|(k, _)| (k, H::working_state(app).session_stamp(sid)));
        let inbox = rune::Tracked::untracked(&app.inboxes).get(sid).map_or((false, false, false), |i| (i.compaction.is_some(), i.steering().next().is_some(), i.waiting_notices().next().is_some()));
        (run.is_running(), run.stopped(), H::is_session_executing(app, sid), H::working_label_for(app, sid).is_some(), H::session_waiting(app, sid).is_some(), hint, inbox).hash(&mut h);
    }
    if pending_gap.is_some() || row_key.starts_with("gap-reply-u-") || row_key.starts_with("gap-reply-ui-") { opencode_kit::model::prompt_extras_generation().hash(&mut h); }
    h.finish()
}

/// Returns the message id currently anchored or visible at the top of the active session timeline.
pub fn active_message(app: &App) -> Option<String> {
    let sid = app.active_session_id()?;
    if let Some(prompt) = seeking_prompt(app, sid) {
        return Some(prompt.to_owned());
    }
    let (row_key, _) = app.timeline_fx.ends.recall.place(sid)?;
    if let Some(id) = row_key.strip_prefix("u-").or_else(|| row_key.strip_prefix("ui-")) {
        return Some(id.to_owned());
    }
    let t = rune::Tracked::untracked(&app.transcripts).get(sid)?;
    let rows = session_view::timeline::rows(app, t);
    let idx = (0..rows.len()).find(|&i| rows.get(i).is_some_and(|r| r.key == row_key))?;
    row_message_id(t, &rows, idx)
}

fn first_assistant_id(msgs: &[Message]) -> Option<String> {
    msgs.iter().find_map(|m| match m {
        Message::Assistant(a) => Some(a.id.clone()),
        _ => None,
    })
}

fn is_assistant(msg: Option<&Message>, id: &str) -> bool {
    matches!(msg, Some(Message::Assistant(a)) if a.id == id)
}

fn turn_first_assistant_id(t: &Transcript, idx: usize) -> Option<String> {
    let from = t.messages[..=idx.min(t.messages.len().saturating_sub(1))]
        .iter()
        .rposition(|m| matches!(m, Message::User { .. } | Message::Note { .. }))
        .map_or(0, |i| i + 1);
    t.messages.get(from..=idx).and_then(first_assistant_id)
}

fn message_id_at(t: &Transcript, idx: usize) -> Option<String> {
    match t.messages.get(idx)? {
        Message::User { id, .. } | Message::Note { id, .. } => Some(id.clone()),
        Message::Assistant(_) => turn_first_assistant_id(t, idx),
        Message::Compaction(c) => Some(c.id.clone()),
        Message::Notice(n) => Some(n.id.clone()),
    }
}

fn row_message_id(
    t: &Transcript,
    rows: &session_view::timeline::Projection,
    idx: usize,
) -> Option<String> {
    for i in (0..=idx).rev() {
        let Some(r) = rows.get(i) else { continue };
        let id = match &r.content {
            RowContent::User { message, .. }
            | RowContent::TurnText { message, .. }
            | RowContent::Error { message, .. } => message_id_at(t, *message),
            RowContent::UserImages { id, .. } | RowContent::Pending { id, .. } => Some(id.clone()),
            RowContent::Turn { start, end, .. } => {
                let (end, _) = rows.turn_bounds(*start, *end, false);
                t.messages.get(*start..end).and_then(first_assistant_id)
            }
            RowContent::ToolImages { start, end, .. } => {
                let (start, end) =
                    (*start as usize, rows.turn_bounds(*start as usize, *end as usize, false).0);
                t.messages.get(start..end).and_then(first_assistant_id)
            }
            RowContent::TurnTail { reply, anchor, .. }
            | RowContent::TurnFooter { reply, anchor, .. } => reply
                .and_then(|m| message_id_at(t, m as usize))
                .or_else(|| message_id_at(t, *anchor as usize)),
            RowContent::TurnDiff { from, .. } => Some((&**from).to_owned()),
            _ => None,
        };
        if id.is_some() {
            return id;
        }
    }
    None
}

fn first_message_id(app: &App, sid: &str) -> Option<String> {
    app.transcripts.get(sid)?.messages.first().map(|m| m.id().to_owned())
}

/// Finds the first projected timeline row key representing `message_id` in session `sid`.
fn find_row_for_message(app: &App, sid: &str, message_id: &str) -> Option<(String, bool)> {
    let t = app.transcripts.get(sid)?;
    let rows = session_view::timeline::rows(app, t);
    for r in rows.iter() {
        match &r.content {
            RowContent::User { message, .. }
                if matches!(t.messages.get(*message), Some(Message::User { id, .. }) if id == message_id) =>
            {
                return Some((r.key.clone(), true));
            }
            RowContent::UserImages { id, .. } if id == message_id => {
                return Some((r.key.clone(), true));
            }
            RowContent::TurnText { message, .. } | RowContent::Error { message, .. }
                if is_assistant(t.messages.get(*message), message_id)
                    || turn_first_assistant_id(t, *message).as_deref() == Some(message_id) =>
            {
                return Some((r.key.clone(), false));
            }
            RowContent::Turn { start, end, .. } => {
                let (end, _) = rows.turn_bounds(*start, *end, false);
                if t.messages
                    .get(*start..end)
                    .is_some_and(|s| s.iter().any(|m| is_assistant(Some(m), message_id)))
                {
                    return Some((r.key.clone(), false));
                }
            }
            RowContent::TurnTail { reply, anchor, .. }
            | RowContent::TurnFooter { reply, anchor, .. }
                if reply.is_some_and(|m| is_assistant(t.messages.get(m as usize), message_id))
                    || is_assistant(t.messages.get(*anchor as usize), message_id) =>
            {
                return Some((r.key.clone(), false));
            }
            _ => {}
        }
    }
    None
}

fn apply_effect(effect: Option<TimelineNavEffect>, tx: &mut Tx) {
    match effect {
        Some(TimelineNavEffect::WakeAt(due)) => tx.wake_at(due),
        Some(TimelineNavEffect::WakeNextFrame) => tx.wake_after(Duration::ZERO),
        None => {}
    }
}

fn step_nav(app: &mut App, event: TimelineNavEvent) -> Option<TimelineNavEffect> {
    step(&mut app.kernel.slots.get_mut(&TIMELINE_NAV).state, event)
}

fn step_nav_tx(app: &mut App, event: TimelineNavEvent, tx: &mut Tx) {
    apply_effect(step_nav(app, event), tx);
}

fn clear_nav(app: &mut App) -> bool {
    let _ = step_nav(app, TimelineNavEvent::Clear);
    true
}

fn pulse_or_clear(app: &mut App, target: RowTarget, highlight: bool, tx: &mut Tx) {
    let event = if highlight {
        TimelineNavEvent::Pulse { target, now: tx.clock() }
    } else {
        TimelineNavEvent::Clear
    };
    step_nav_tx(app, event, tx);
}

/// Executes `Timeline.ScrollToMessage` (switching to `session_id` when known and not active).
pub fn scroll_to_message(
    app: &mut App,
    server: ServerKey,
    session_id: String,
    message_id: String,
    highlight: bool,
    tx: &mut Tx,
) {
    if !same_peer_key(crate::servers::runtime::active(app), &server)
        || matches!(&*app.route, crate::Route::Session { server: rsrv, .. } if !same_peer_key(rsrv, &server))
    {
        return;
    }
    let sid = if session_id.is_empty() {
        let crate::Route::Session { id, .. } = &*app.route else { return };
        id.clone()
    } else {
        session_id
    };
    if !current_server_session(app, &server, &sid) {
        if app.session(&sid).is_none() {
            return;
        }
        app.open(&sid, tx);
        let target = SeekQuery { server, session: sid, message_id, highlight };
        step_nav_tx(app, TimelineNavEvent::BeginOpening { target, now: tx.clock() }, tx);
        return;
    }
    seek_in_active_session(app, SeekQuery { server, session: sid, message_id, highlight }, tx);
}

fn seek_in_active_session(app: &mut App, target: SeekQuery, tx: &mut Tx) {
    if scroll_loaded(app, &target, tx) {
        return;
    }
    if app.live() && session_view::TimelineHost::more_above(app, &target.session) {
        let sid = target.session.clone();
        let first_msg_id = first_message_id(app, &sid);
        step_nav_tx(app, TimelineNavEvent::BeginPaging { target, first_msg_id, now: tx.clock() }, tx);
        app.read_toward_place(&sid, tx);
    } else {
        let _ = step_nav(app, TimelineNavEvent::Clear);
    }
}

fn scroll_loaded(app: &mut App, target: &SeekQuery, tx: &mut Tx) -> bool {
    let Some((row_key, is_user)) = find_row_for_message(app, &target.session, &target.message_id)
    else {
        return false;
    };
    tx.instant();
    let row = RowTarget { server: target.server.clone(), session: target.session.clone(), row_key };
    if is_user && crate::message_nav::jump_to(app, &target.session, &target.message_id, tx) {
        pulse_or_clear(app, row, target.highlight, tx);
        return true;
    }
    // Assistant or non-prompt row: reveal now and place under sticky header on the next frame
    // without polluting `MESSAGE_NAV`'s user-prompt cursor.
    tx.scroll_into_view_in(format!("scroll-{}", row.session), row.row_key.clone());
    step_nav_tx(app, TimelineNavEvent::BeginPlacing { target: row, highlight: target.highlight }, tx);
    true
}

/// Returns the currently pulse-highlighted timeline row key for `session`, if any.
pub fn highlighted_row<'a>(app: &'a App, session: &str) -> Option<&'a str> {
    let server = match &*app.route {
        crate::Route::Session { server, id } if id == session => server,
        _ => crate::servers::runtime::active(app),
    };
    match &app.kernel.slots.get(&TIMELINE_NAV).state {
        TimelineNavState::Pulsing { target, .. }
            if target.session == session && same_peer_key(&target.server, server) =>
        {
            Some(target.row_key.as_str())
        }
        _ => None,
    }
}

type TurnsStamp = (u64, u64, bool);
struct TurnsEntry { session: String, stamp: TurnsStamp, revert: Option<Box<str>>, turns: Rc<[TurnSummary]> }

thread_local! {
    /// Monotonic counter bumped when the visible anchor moves while a running plugin surface
    /// depends on `Dep::TimelineActive`. Keeps anchor scrolling off global `plugin_host::epoch()`.
    static ACTIVE_VERSION: Cell<u64> = const { Cell::new(0) };
    /// Bumped whenever any plugin's `reads`, `titlebar_answers`, or `pill_answers` mutates.
    static READER_CACHE_GEN: Cell<u64> = const { Cell::new(1) };
    /// Bounded UI-thread LRU of `TurnSummary` slices (at most one entry per `(cell, session)`).
    static TURNS_CACHE: RefCell<VecDeque<TurnsEntry>> = const { RefCell::new(VecDeque::new()) };
    static TURNS_REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn lookup_turns(sid: &str, stamp: TurnsStamp, revert: Option<&str>) -> Option<Vec<TurnSummary>> {
    let cached = TURNS_CACHE.with(|slot| {
        let mut cache = slot.try_borrow_mut().ok()?;
        let idx = cache.iter().position(|e| e.stamp == stamp && e.session == sid && e.revert.as_deref() == revert)?;
        if idx + 1 == cache.len() { return Some(Rc::clone(&cache.back()?.turns)); }
        let entry = cache.remove(idx)?;
        let turns = Rc::clone(&entry.turns);
        cache.push_back(entry);
        Some(turns)
    })?;
    let mut out = cached.to_vec();
    for turn in &mut out {
        if turn.role == spec::TurnRole::User { turn.timestamp = opencode_kit::model::user_created(&turn.id).unwrap_or(0) as f64; }
    }
    Some(out)
}

fn store_turns(sid: &str, stamp: TurnsStamp, revert: Option<&str>, out: &[TurnSummary]) {
    if !TURNS_REST_REGISTERED.replace(true) { rune::register_thread_rest_hook(clear_turns_cache); }
    TURNS_CACHE.with(|slot| {
        let Ok(mut cache) = slot.try_borrow_mut() else { return };
        if let Some(idx) = cache.iter().position(|e| e.stamp.0 == stamp.0 && e.session == sid) { cache.remove(idx); }
        else if cache.len() >= MAX_TURNS_CACHE { cache.pop_front(); }
        cache.push_back(TurnsEntry { session: sid.to_owned(), stamp, revert: revert.map(Box::from), turns: Rc::from(out) });
    });
}

fn clear_turns_cache() { let _ = trim_turns_cache(&|_| false, true); }

/// Drops cached `collect_turns` slices for closed sessions, or clears all entries when `clear_all`.
pub(crate) fn trim_turns_cache(keep: &dyn Fn(&str) -> bool, clear_all: bool) -> bool {
    TURNS_CACHE.with(|slot| {
        let Ok(mut cache) = slot.try_borrow_mut() else { return false };
        let before = cache.len();
        if clear_all { cache.clear(); } else { cache.retain(|e| keep(&e.session)); }
        if cache.is_empty() && cache.capacity() > 0 { cache.shrink_to_fit(); }
        cache.len() != before
    })
}

/// Invalidates cached `has_render_reader` answers after `reads` / pill / titlebar cache mutations.
pub(crate) fn invalidate_reader_cache() {
    READER_CACHE_GEN.set(READER_CACHE_GEN.get().wrapping_add(1));
}

/// Current `Dep::TimelineActive` invalidation counter.
pub fn active_version() -> u64 {
    ACTIVE_VERSION.get()
}

/// Whether any running plugin surface, titlebar item, or composer pill currently depends on
/// `Dep::TimelineActive`. Cached per window until reads or plugin lifecycle mutate.
pub fn has_render_reader(app: &App) -> bool {
    let key = (READER_CACHE_GEN.get(), crate::plugin_host::contrib::epoch());
    let slot = app.kernel.slots.untracked(&TIMELINE_NAV);
    if let Some((rg, ce, hit)) = slot.cached_reader.get() && (rg, ce) == key {
        return hit;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let hit = plugins.running().any(|(_, p)| p.half.reads.borrow().values().any(|d| d.contains(&Dep::TimelineActive)))
        || plugins.titlebar_answers.borrow().iter().any(|(_, e)| e.deps.contains(&Dep::TimelineActive))
        || plugins.pill_answers.borrow().iter().any(|(_, e)| e.deps.contains(&Dep::TimelineActive));
    slot.cached_reader.set(Some((key.0, key.1, hit)));
    hit
}

/// Returns `(active_render_anchor, synced)` for `PluginPollState` quiescence:
/// `(0, true)` when no running plugin surface reads `Dep::TimelineActive`, or
/// `(active_anchor_stamp(app), last_render_anchor == stamp)` otherwise.
pub(crate) fn render_anchor_state(app: &App) -> (u64, bool) {
    let Some(slot) = app.kernel.slots.try_untracked(&TIMELINE_NAV) else { return (0, true); };
    if !has_render_reader(app) {
        return (0, true);
    }
    let anchor = active_anchor_stamp(app);
    (anchor, slot.last_render_anchor.get() == anchor)
}

/// Advances opening/paging/placing seeks, expires pulse highlights, and wakes render-only
/// `Timeline.ActiveMessage()` readers when the visible anchor moves. Zero-cost when idle.
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let mut changed = false;
    if has_render_reader(app) {
        let anchor = active_anchor_stamp(app);
        let prev = app.kernel.slots.untracked(&TIMELINE_NAV).last_render_anchor.replace(anchor);
        if prev != anchor {
            ACTIVE_VERSION.set(ACTIVE_VERSION.get().wrapping_add(1));
            changed = true;
        }
    }
    if matches!(app.kernel.slots.untracked(&TIMELINE_NAV).state, TimelineNavState::Idle) {
        return changed;
    }
    let current = app.kernel.slots.untracked(&TIMELINE_NAV).state.clone();
    match current {
        TimelineNavState::Idle => changed,
        TimelineNavState::Placing { target, highlight } => {
            if !current_server_session(app, &target.server, &target.session) {
                return clear_nav(app);
            }
            let top = if app.narrow() {
                0.0
            } else {
                session_view::style::HEADER_H + session_view::style::timeline_top()
            };
            tx.scroll_key_to(target.row_key.clone(), top + 16.0);
            pulse_or_clear(app, target, highlight, tx);
            true
        }
        TimelineNavState::Pulsing { target, until } => {
            if !same_peer_key(crate::servers::runtime::active(app), &target.server) {
                return clear_nav(app);
            }
            if tx.clock() + 1e-3 >= until {
                let _ = step_nav(app, TimelineNavEvent::Tick { now: tx.clock() });
                true
            } else {
                changed
            }
        }
        TimelineNavState::Opening { target, deadline } => {
            if tx.clock() + 1e-3 >= deadline {
                let _ = step_nav(app, TimelineNavEvent::Tick { now: tx.clock() });
                return true;
            }
            if !same_peer_key(crate::servers::runtime::active(app), &target.server)
                && !matches!(&*app.route, crate::Route::Session { server, id } if id == &target.session && same_peer_key(server, &target.server))
            {
                return clear_nav(app);
            }
            if current_server_session(app, &target.server, &target.session)
                && app.transcripts.contains_key(&target.session)
            {
                seek_in_active_session(app, target, tx);
                return true;
            }
            tx.wake_at(deadline);
            changed
        }
        TimelineNavState::Paging { target, pages_loaded, first_msg_id, deadline } => {
            if !current_server_session(app, &target.server, &target.session)
                || !app.live()
                || tx.clock() + 1e-3 >= deadline
            {
                return clear_nav(app);
            }
            if scroll_loaded(app, &target, tx) {
                return true;
            }
            let cur_first = first_message_id(app, &target.session);
            if cur_first != first_msg_id {
                if pages_loaded < MAX_HISTORY_PAGES
                    && session_view::TimelineHost::more_above(app, &target.session)
                {
                    step_nav_tx(
                        app,
                        TimelineNavEvent::AdvancePage { first_msg_id: cur_first, now: tx.clock() },
                        tx,
                    );
                    app.read_toward_place(&target.session, tx);
                    return true;
                }
                return clear_nav(app);
            }
            if !session_view::TimelineHost::more_above(app, &target.session) {
                return clear_nav(app);
            }
            changed
        }
    }
}
