//! The `Timeline` window-half service: ordered session turn summaries, active visible message
//! anchor tracking, and programmatic scroll-to-message navigation with cross-session switching,
//! history paging with deadlines, sticky header clearance, and optional pulse highlight.

use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use opencode_kernel::Slot;
use opencode_kit::model::{Message, Part, Transcript};
use opencode_plugin_spec as spec;
use rune::Tx;
use session_view::timeline::RowContent;

use super::{
    HostCtx, JsResult, Val, arg_opt_decode, arg_opt_str, arg_str, lazy_signals, method, record,
    with_app,
};
use crate::App;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::vm::Vmx;

/// Duration of the subtle row pulse highlight after `Timeline.ScrollToMessage({ highlight: true })`.
const PULSE_SECS: f64 = 1.5;
/// Maximum older history pages fetched automatically while searching for an unloaded message.
const MAX_HISTORY_PAGES: usize = 20;
/// Maximum wall-clock seconds to wait for a session open or history page before abandoning seek.
const SEEK_TIMEOUT_SECS: f64 = 8.0;

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TimelineScrollOptions {
    highlight: Option<bool>,
}

/// Ordered turn summary returned by `Timeline.Turns`.
pub struct TurnSummary {
    pub id: String,
    pub message_id: String,
    pub role: spec::TurnRole,
    pub text: String,
    pub timestamp: f64,
    pub steps: i64,
    pub completed: bool,
}

/// Explicit state machine for programmatic timeline scroll-to-message navigation.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum TimelineNavState {
    #[default]
    Idle,
    /// Switched to another session and waiting for its route/transcript to settle.
    Opening {
        session: String,
        message_id: String,
        highlight: bool,
        deadline: f64,
    },
    /// Paging older history above the current top message until `message_id` arrives or timeout.
    Paging {
        session: String,
        message_id: String,
        highlight: bool,
        pages_loaded: usize,
        first_msg_id: Option<String>,
        deadline: f64,
    },
    /// Assistant row revealed via `scroll_into_view_in`; placing below sticky header next frame
    /// without touching `MESSAGE_NAV`'s user-prompt cursor.
    Placing {
        session: String,
        row_key: String,
        highlight: bool,
    },
    /// Briefly highlighting `row_key` after landing.
    Pulsing {
        session: String,
        row_key: String,
        until: f64,
    },
}

pub enum TimelineNavEvent {
    BeginOpening {
        session: String,
        message_id: String,
        highlight: bool,
        now: f64,
    },
    BeginPaging {
        session: String,
        message_id: String,
        highlight: bool,
        first_msg_id: Option<String>,
        now: f64,
    },
    BeginPlacing {
        session: String,
        row_key: String,
        highlight: bool,
    },
    Pulse {
        session: String,
        row_key: String,
        now: f64,
    },
    Tick {
        now: f64,
    },
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimelineNavEffect {
    WakeAt(f64),
    WakeNextFrame,
}

pub fn step(state: &mut TimelineNavState, event: TimelineNavEvent) -> Option<TimelineNavEffect> {
    match event {
        TimelineNavEvent::BeginOpening { session, message_id, highlight, now } => {
            let deadline = now + SEEK_TIMEOUT_SECS;
            *state = TimelineNavState::Opening { session, message_id, highlight, deadline };
            Some(TimelineNavEffect::WakeNextFrame)
        }
        TimelineNavEvent::BeginPaging { session, message_id, highlight, first_msg_id, now } => {
            let deadline = now + SEEK_TIMEOUT_SECS;
            *state = TimelineNavState::Paging {
                session,
                message_id,
                highlight,
                pages_loaded: 1,
                first_msg_id,
                deadline,
            };
            Some(TimelineNavEffect::WakeAt(deadline))
        }
        TimelineNavEvent::BeginPlacing { session, row_key, highlight } => {
            *state = TimelineNavState::Placing { session, row_key, highlight };
            Some(TimelineNavEffect::WakeNextFrame)
        }
        TimelineNavEvent::Pulse { session, row_key, now } => {
            let until = now + PULSE_SECS;
            *state = TimelineNavState::Pulsing { session, row_key, until };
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

/// Builds the `Timeline` JS service object.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "Turns", |ctx, args| {
        let session_id = arg_opt_str(ctx, args, 0)?;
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
        let rows: Vec<Val> = turns
            .into_iter()
            .map(|turn| {
                record(ctx, 7, |r| {
                    r.str("id", &turn.id);
                    r.str("messageId", &turn.message_id);
                    r.str("role", turn.role.as_str());
                    r.str("text", &turn.text);
                    r.num("timestamp", turn.timestamp);
                    r.int("steps", turn.steps);
                    r.bool("completed", turn.completed);
                })
            })
            .collect();
        Ok(ctx.new_array_from(&rows))
    });
    method(ctx, obj, "ActiveMessage", |ctx, _| {
        cx::read(Dep::Routed);
        cx::read(Dep::TimelineActive);
        let active = with_app("Timeline.ActiveMessage", |app| Ok(active_message(app)))?;
        Ok(match active {
            Some(id) => ctx.new_str(&id),
            None => Val::NULL,
        })
    });
    method(ctx, obj, "ScrollToMessage", move |ctx, args| {
        let session_id = arg_str(ctx, args, 0)?;
        let message_id = arg_str(ctx, args, 1)?;
        let opts: TimelineScrollOptions =
            arg_opt_decode(ctx, args, 2, "TimelineScrollOptions")?;
        let highlight = opts.highlight.unwrap_or(false);
        if message_id.is_empty() {
            return Ok(Val::bool(false));
        }
        let ok = with_app("Timeline.ScrollToMessage", |app| {
            let target_sid = if session_id.is_empty() {
                let Some(active) = app.active_session_id() else {
                    return Ok(false);
                };
                active.to_owned()
            } else {
                if app.active_session_id() != Some(session_id.as_str())
                    && app.session(&session_id).is_none()
                {
                    return Ok(false);
                }
                session_id
            };
            cx::ask(
                &plugin,
                Request::ScrollToMessage { session_id: target_sid, message_id, highlight },
            );
            Ok(true)
        })?;
        Ok(Val::bool(ok))
    });
    lazy_signals(ctx, vmx, obj, "Timeline", &["Changed", "ActiveMessageChanged"])
}

/// Ordered user and assistant turn summaries for session `sid`.
pub fn collect_turns(app: &App, sid: &str) -> Vec<TurnSummary> {
    let Some(t) = app.transcripts.get(sid) else {
        return Vec::new();
    };
    let revert = app.session(sid).and_then(|i| i.revert.as_deref());
    let busy = app.busy(sid);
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

    for msg in &t.messages {
        match msg {
            Message::User { id, text } => {
                if revert.is_some_and(|r| id.as_str() >= r) {
                    break;
                }
                flush(&mut cur, &mut out, false);
                let ts = opencode_kit::model::user_created(id).unwrap_or(0) as f64;
                out.push(TurnSummary {
                    id: id.clone(),
                    message_id: id.clone(),
                    role: spec::TurnRole::User,
                    text: text.clone(),
                    timestamp: ts,
                    steps: 1,
                    completed: true,
                });
            }
            Message::Assistant(a) => {
                if revert.is_some_and(|r| a.id.as_str() >= r) {
                    break;
                }
                let entry = cur.get_or_insert_with(|| {
                    let ts = if a.created > 0 { a.created } else { a.completed.unwrap_or(0) };
                    PendingAssistant {
                        id: a.id.clone(),
                        timestamp: ts as f64,
                        steps: 0,
                        all_settled: true,
                        texts: Vec::new(),
                    }
                });
                entry.steps += 1;
                entry.all_settled &= a.completed.is_some() || a.error.is_some();
                if entry.timestamp == 0.0 {
                    let ts = if a.created > 0 { a.created } else { a.completed.unwrap_or(0) };
                    if ts > 0 {
                        entry.timestamp = ts as f64;
                    }
                }
                for part in &a.parts {
                    if let Part::Text { text } = part {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            entry.texts.push(trimmed.to_owned());
                        }
                    }
                }
            }
            Message::Note { id, .. } => {
                if revert.is_some_and(|r| id.as_str() >= r) {
                    break;
                }
                flush(&mut cur, &mut out, false);
            }
            Message::Notice(_) | Message::Compaction(_) => {}
        }
    }
    flush(&mut cur, &mut out, true);
    out
}

/// O(1) version hash for `Dep::TimelineTurns(sid)` and `Timeline.Changed`.
pub fn turns_version_for(app: &App, sid: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    sid.hash(&mut h);
    if !sid.is_empty() {
        (rune::Tracked::id(&app.transcripts), app.own_transcript_version(sid)).hash(&mut h);
        app.session(sid).and_then(|i| i.revert.as_deref()).hash(&mut h);
        app.busy(sid).hash(&mut h);
    }
    h.finish()
}

/// O(1) version hash for `Timeline.Changed` on the active session.
pub fn turns_version(app: &App) -> u64 {
    let sid = app.active_session_id().unwrap_or_default();
    turns_version_for(app, sid)
}

/// Cheap O(1) anchor stamp read by `plugin_watched_stamp` and `surfaces_version` without ever
/// projecting timeline rows on 120 Hz scroll ticks.
pub fn active_anchor_stamp(app: &App) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let Some(sid) = app.active_session_id() else {
        return 0;
    };
    sid.hash(&mut h);
    if let crate::message_nav::Cursor::Selected {
        session,
        prompt,
        seek:
            crate::message_nav::Seek::Revealing
            | crate::message_nav::Seek::Placing
            | crate::message_nav::Seek::Fresh { .. },
        ..
    } = &app.kernel.slots.untracked(&crate::message_nav::MESSAGE_NAV).cursor
        && session == sid
    {
        (1u8, prompt.as_str()).hash(&mut h);
        return h.finish();
    }
    if let Some((row_key, _)) = app.timeline_fx.ends.recall.place(sid) {
        (2u8, row_key).hash(&mut h);
    }
    h.finish()
}

/// Returns the message id currently anchored or visible at the top of the active session timeline.
pub fn active_message(app: &App) -> Option<String> {
    let sid = app.active_session_id()?;
    if let crate::message_nav::Cursor::Selected {
        session,
        prompt,
        seek:
            crate::message_nav::Seek::Revealing
            | crate::message_nav::Seek::Placing
            | crate::message_nav::Seek::Fresh { .. },
        ..
    } = &app.kernel.slots.untracked(&crate::message_nav::MESSAGE_NAV).cursor
        && session == sid
    {
        return Some(prompt.clone());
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

fn turn_first_assistant_id(t: &Transcript, idx: usize) -> Option<String> {
    let from = t.messages[..=idx.min(t.messages.len().saturating_sub(1))]
        .iter()
        .rposition(|m| matches!(m, Message::User { .. } | Message::Note { .. }))
        .map_or(0, |i| i + 1);
    t.messages.get(from..=idx)?.iter().find_map(|m| match m {
        Message::Assistant(a) => Some(a.id.clone()),
        _ => None,
    })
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
            RowContent::User { message, .. } => message_id_at(t, *message),
            RowContent::UserImages { id, .. } | RowContent::Pending { id, .. } => Some(id.clone()),
            RowContent::TurnText { message, .. } | RowContent::Error { message, .. } => {
                message_id_at(t, *message)
            }
            RowContent::Turn { start, end, .. } | RowContent::ToolImages { start, end, .. } => {
                let (end, _) = rows.turn_bounds(*start, *end, false);
                t.messages.get(*start..end).and_then(|slice| {
                    slice.iter().find_map(|m| match m {
                        Message::Assistant(a) => Some(a.id.clone()),
                        _ => None,
                    })
                })
            }
            RowContent::TurnTail { reply, anchor, .. }
            | RowContent::TurnFooter { reply, anchor, .. } => {
                reply.and_then(|m| message_id_at(t, m)).or_else(|| message_id_at(t, *anchor))
            }
            RowContent::TurnDiff { from, .. } => Some(from.clone()),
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
            RowContent::User { message, .. } => {
                if matches!(t.messages.get(*message), Some(Message::User { id, .. }) if id == message_id)
                {
                    return Some((r.key.clone(), true));
                }
            }
            RowContent::UserImages { id, .. } if id == message_id => {
                return Some((r.key.clone(), true));
            }
            RowContent::TurnText { message, .. } | RowContent::Error { message, .. } => {
                if matches!(t.messages.get(*message), Some(Message::Assistant(a)) if a.id == message_id)
                    || turn_first_assistant_id(t, *message).as_deref() == Some(message_id)
                {
                    return Some((r.key.clone(), false));
                }
            }
            RowContent::Turn { start, end, .. } => {
                let (end, _) = rows.turn_bounds(*start, *end, false);
                if t.messages.get(*start..end).is_some_and(|s| {
                    s.iter().any(|m| matches!(m, Message::Assistant(a) if a.id == message_id))
                }) {
                    return Some((r.key.clone(), false));
                }
            }
            RowContent::TurnTail { reply, anchor, .. }
            | RowContent::TurnFooter { reply, anchor, .. } => {
                let hit = reply.is_some_and(|m| {
                    matches!(t.messages.get(m), Some(Message::Assistant(a)) if a.id == message_id)
                }) || matches!(t.messages.get(*anchor), Some(Message::Assistant(a)) if a.id == message_id);
                if hit {
                    return Some((r.key.clone(), false));
                }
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

/// Executes `Timeline.ScrollToMessage` (switching to `session_id` when known and not active).
pub fn scroll_to_message(
    app: &mut App,
    session_id: String,
    message_id: String,
    highlight: bool,
    tx: &mut Tx,
) {
    let sid = if session_id.is_empty() {
        let Some(active) = app.active_session_id().map(str::to_owned) else { return };
        active
    } else {
        session_id
    };
    if app.active_session_id() != Some(sid.as_str()) {
        if app.session(&sid).is_none() {
            return;
        }
        app.open(&sid, tx);
        let now = tx.clock();
        let eff = step(
            &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state,
            TimelineNavEvent::BeginOpening { session: sid, message_id, highlight, now },
        );
        apply_effect(eff, tx);
        return;
    }
    seek_in_active_session(app, &sid, message_id, highlight, tx);
}

fn seek_in_active_session(
    app: &mut App,
    sid: &str,
    message_id: String,
    highlight: bool,
    tx: &mut Tx,
) {
    if scroll_loaded(app, sid, &message_id, highlight, tx) {
        return;
    }
    if app.live() && session_view::TimelineHost::more_above(app, sid) {
        let first_msg_id = first_message_id(app, sid);
        let now = tx.clock();
        let eff = step(
            &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state,
            TimelineNavEvent::BeginPaging {
                session: sid.to_owned(),
                message_id,
                highlight,
                first_msg_id,
                now,
            },
        );
        apply_effect(eff, tx);
        app.read_toward_place(sid, tx);
    } else {
        let _ = step(&mut app.kernel.slots.get_mut(&TIMELINE_NAV).state, TimelineNavEvent::Clear);
    }
}

fn scroll_loaded(app: &mut App, sid: &str, message_id: &str, highlight: bool, tx: &mut Tx) -> bool {
    let Some((row_key, is_user)) = find_row_for_message(app, sid, message_id) else {
        return false;
    };
    tx.instant();
    if is_user && crate::message_nav::jump_to(app, sid, message_id, tx) {
        let now = tx.clock();
        let slot = app.kernel.slots.get_mut(&TIMELINE_NAV);
        let eff = if highlight {
            step(
                &mut slot.state,
                TimelineNavEvent::Pulse { session: sid.to_owned(), row_key, now },
            )
        } else {
            step(&mut slot.state, TimelineNavEvent::Clear)
        };
        apply_effect(eff, tx);
        return true;
    }
    // Assistant or non-prompt row: reveal now and place under sticky header on the next frame
    // without polluting `MESSAGE_NAV`'s user-prompt cursor.
    let scroll = format!("scroll-{sid}");
    tx.scroll_into_view_in(scroll, row_key.clone());
    let eff = step(
        &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state,
        TimelineNavEvent::BeginPlacing { session: sid.to_owned(), row_key, highlight },
    );
    apply_effect(eff, tx);
    true
}

/// Returns the currently pulse-highlighted timeline row key for `session`, if any.
pub fn highlighted_row<'a>(app: &'a App, session: &str) -> Option<&'a str> {
    match &app.kernel.slots.get(&TIMELINE_NAV).state {
        TimelineNavState::Pulsing { session: s, row_key, .. } if s == session => {
            Some(row_key.as_str())
        }
        _ => None,
    }
}

thread_local! {
    /// Monotonic counter bumped when the visible anchor moves while a running plugin surface
    /// depends on `Dep::TimelineActive`. Keeps anchor scrolling off global `plugin_host::epoch()`.
    static ACTIVE_VERSION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Bumped whenever any plugin's `reads`, `titlebar_answers`, or `pill_answers` mutates.
    static READER_CACHE_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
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
    if matches!(app.kernel.slots.untracked(&TIMELINE_NAV).state, TimelineNavState::Idle) { return changed; }
    let current = app.kernel.slots.untracked(&TIMELINE_NAV).state.clone();
    match current {
        TimelineNavState::Idle => changed,
        TimelineNavState::Placing { session, row_key, highlight } => {
            if app.active_session_id() != Some(session.as_str()) {
                let _ = step(
                    &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state,
                    TimelineNavEvent::Clear,
                );
                return true;
            }
            let top = if app.narrow() {
                0.0
            } else {
                session_view::style::HEADER_H + session_view::style::timeline_top()
            };
            tx.scroll_key_to(row_key.clone(), top + 16.0);
            let now = tx.clock();
            let eff = if highlight {
                step(
                    &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state,
                    TimelineNavEvent::Pulse { session, row_key, now },
                )
            } else {
                step(&mut app.kernel.slots.get_mut(&TIMELINE_NAV).state, TimelineNavEvent::Clear)
            };
            apply_effect(eff, tx);
            true
        }
        TimelineNavState::Pulsing { until, .. } => {
            if tx.clock() + 1e-3 >= until {
                let _ = step(
                    &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state,
                    TimelineNavEvent::Tick { now: tx.clock() },
                );
                true
            } else {
                changed
            }
        }
        TimelineNavState::Opening { session, message_id, highlight, deadline } => {
            if tx.clock() + 1e-3 >= deadline {
                let _ = step(
                    &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state,
                    TimelineNavEvent::Tick { now: tx.clock() },
                );
                return true;
            }
            if app.active_session_id() == Some(session.as_str())
                && app.transcripts.contains_key(&session)
            {
                seek_in_active_session(app, &session, message_id, highlight, tx);
                return true;
            }
            tx.wake_at(deadline);
            changed
        }
        TimelineNavState::Paging {
            session,
            message_id,
            highlight,
            pages_loaded,
            first_msg_id,
            deadline,
        } => {
            if app.active_session_id() != Some(session.as_str())
                || !app.live()
                || tx.clock() + 1e-3 >= deadline
            {
                let _ = step(
                    &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state,
                    TimelineNavEvent::Clear,
                );
                return true;
            }
            if scroll_loaded(app, &session, &message_id, highlight, tx) {
                return true;
            }
            let cur_first = first_message_id(app, &session);
            if cur_first != first_msg_id {
                if pages_loaded < MAX_HISTORY_PAGES
                    && session_view::TimelineHost::more_above(app, &session)
                {
                    let next_deadline = tx.clock() + SEEK_TIMEOUT_SECS;
                    if let TimelineNavState::Paging {
                        pages_loaded: p,
                        first_msg_id: f,
                        deadline: d,
                        ..
                    } = &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state
                    {
                        *p += 1;
                        *f = cur_first;
                        *d = next_deadline;
                    }
                    tx.wake_at(next_deadline);
                    app.read_toward_place(&session, tx);
                    return true;
                }
                let _ = step(
                    &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state,
                    TimelineNavEvent::Clear,
                );
                return true;
            }
            if !session_view::TimelineHost::more_above(app, &session) {
                let _ = step(
                    &mut app.kernel.slots.get_mut(&TIMELINE_NAV).state,
                    TimelineNavEvent::Clear,
                );
                return true;
            }
            changed
        }
    }
}
