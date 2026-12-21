//! Moving a run's blocking work to the background, as OpenCode Desktop does
//! (`session/requests/steer-background.ts`, `requests/model.ts`, `timeline/message-timeline.tsx`).
//!
//! A steer moves the run's blocking shells and subagents to the background, so the agent reads
//! it at its next step. The move follows admission: the steer already waits in the inbox when
//! the moved work ends the step. It reads the blocking work once admitted, so work that started
//! meanwhile moves too, and makes no call when nothing blocks. Nothing is claimed: the server
//! moves each job once and ignores repeats. A steer's move drops its errors; ⌃B and the "Move
//! to background" hint beside Working report theirs.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::HashSet;

use rune::{El, KeyEvent, Tx, row, text};

use opencode_kit::model::{Assistant, Part, ToolStatus};
use opencode_ui::keymap::{Bind, overrides as keymap_overrides};
use opencode_ui::palette::Pal;
use opencode_ui::style::UI_MED;

pub use super::adapter::{
    background_admitted as admitted, background_blocking as blocking,
    background_has_due_timer as has_due_timer, background_hint as hint,
    background_hint_version as hint_version, background_key as key, background_poll as poll,
};
use super::host::{AppearanceHost, BackgroundFocusOrigin};

/// The hint's accessible label: "Press ⌃B to move running work to the background".
pub fn hint_label() -> String {
    opencode_i18n::t!("session.background.moveInline", keybind = Bind::Background.label())
}
const HINT_H: f32 = 24.0;
/// How long the latest blocking call runs before the hint shows, counted from when the call
/// started, so a quick command never flashes it and one already running shows it at once.
/// Official waits 300 (`message-timeline.tsx`'s `started + 300 - Date.now()`); here the hint
/// fades in over [`FADE_IN`], and a call that ends between 300 and 1000 would flash it for a
/// frame or two half drawn, so it waits 1000.
const HINT_DELAY_MS: i64 = 1000;
const HINT_WAKE: rune::WakeKey = rune::WakeKey::new(0x6267_5f68_696e_7473);
/// The hint's fade in and out, in seconds.
const FADE_IN: f32 = 0.18;
const FADE_OUT_MS: i64 = 140;
const FADE_OUT: f32 = FADE_OUT_MS as f32 / 1000.0;

pub struct Background {
    /// Steers sent while their session worked, by session and inbox id, until the server admits
    /// them.
    awaiting: HashSet<(String, String)>,
    /// The sessions the fixture's server moved work for, in order (`served.rs`).
    pub fixture_moves: Vec<String>,
    hint: Hint,
    /// The hint's opacity: 1 while [`Hint::Shown`]. Its own track eases it, as the call that
    /// shows or hides it lands in a commit no input caused, which mounts and unmounts at once.
    opacity: rune::Live<f32>,
    /// Currently armed keyed wake `(target_ms, due_clock)` (`NaN` when armed via relative fallback).
    armed_wake: Cell<Option<(i64, f64)>>,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            awaiting: HashSet::default(),
            fixture_moves: Vec::new(),
            hint: Hint::default(),
            opacity: rune::Live::new(0.0),
            armed_wake: Cell::new(None),
        }
    }
}

/// Whether the hint shows for the open session's latest blocking call, as Desktop's
/// `settledBlockingPartID` (`message-timeline.tsx`): it waits for the call to have run
/// [`HINT_DELAY_MS`], then shows until another call is the latest or none blocks. It is
/// mounted, unseen, while it waits, so it fades in, and stays mounted while it fades out.
#[derive(Clone, Default, PartialEq)]
enum Hint {
    #[default]
    Hidden,
    Waiting { call: Call, until: i64 },
    Shown(Call),
    Fading { call: Call, until: i64 },
}

#[derive(Clone, PartialEq)]
struct Call {
    session: String,
    turn: String,
    part: String,
}

impl Hint {
    fn call(&self) -> Option<&Call> {
        match self {
            Hint::Hidden => None,
            Hint::Waiting { call, .. } | Hint::Shown(call) | Hint::Fading { call, .. } => Some(call),
        }
    }
    fn deadline(&self) -> Option<i64> {
        match self {
            Hint::Waiting { until, .. } | Hint::Fading { until, .. } => Some(*until),
            _ => None,
        }
    }
    fn opacity(&self) -> f32 {
        if matches!(self, Hint::Shown(_)) { 1.0 } else { 0.0 }
    }
}

struct Blocking<'a> {
    turn: &'a str,
    part: &'a str,
    started: Option<i64>,
}

#[derive(Default)]
struct HintEffects {
    changed: bool,
    /// Snap when ownership changes; the next turn never inherits a partial fade.
    opacity: Option<(f32, bool)>,
}

fn step(state: &Hint, active: Option<&str>, latest: Option<Blocking<'_>>, now: i64) -> (Option<Hint>, HintEffects) {
    let same_session = state.call().filter(|c| Some(c.session.as_str()) == active);
    // Let the previous call finish fading even when its replacement is in this turn.
    let leaving = same_session.is_some_and(|c| latest.as_ref().is_none_or(|b| b.turn != c.turn || b.part != c.part));
    let next = match (state, active.zip(latest)) {
        (Hint::Hidden, None) => return (None, HintEffects::default()),
        (Hint::Shown(call), _) if leaving => Hint::Fading { call: call.clone(), until: now + FADE_OUT_MS },
        (Hint::Fading { until, .. }, _) if leaving && now < *until => {
            return (None, HintEffects::default());
        }
        (_, None) => Hint::Hidden,
        (_, Some(_)) if same_session.is_some() && !leaving && !matches!(state, Hint::Fading { .. }) =>
        {
            let Hint::Waiting { call, until } = state else { return (None, HintEffects::default()) };
            if now < *until {
                return (None, HintEffects::default());
            }
            Hint::Shown(call.clone())
        }
        (_, Some((session, b))) => {
            let until = b.started.unwrap_or(now) + HINT_DELAY_MS;
            let call = Call { session: session.to_owned(), turn: b.turn.to_owned(), part: b.part.to_owned() };
            if now < until { Hint::Waiting { call, until } } else { Hint::Shown(call) }
        }
    };
    fn owner(c: &Call) -> (&str, &str) { (&c.session, &c.turn) }
    let snap = next.call().map(owner) != state.call().map(owner);
    let opacity = (snap || next.opacity() != state.opacity()).then_some((next.opacity(), snap));
    let changed = next != *state;
    (changed.then_some(next), HintEffects { changed, opacity })
}

pub(super) fn has_due_timer_host(host: &dyn AppearanceHost, now_ms: i64) -> bool {
    host.background_untracked().hint.deadline().is_some_and(|at| at <= now_ms)
}

fn sync_hint_wake(armed: &Cell<Option<(i64, f64)>>, now_ms: i64, target_ms: Option<i64>, tx: &mut Tx) {
    if let Some(until) = target_ms {
        let wait_ms = until.saturating_sub(now_ms).max(0) as u64;
        let clock = tx.clock();
        let due_clock = clock + (wait_ms as f64 / 1000.0);
        if clock.is_finite() && due_clock.is_finite() {
            if armed.get().is_some_and(|(armed_target, armed_clock)| {
                armed_target == until && armed_clock > clock && until > now_ms
            }) {
                return;
            }
            armed.set(Some((until, due_clock)));
            tx.wake_at_key(HINT_WAKE, due_clock);
        } else {
            armed.set(Some((until, f64::NAN)));
            tx.wake_after_key(HINT_WAKE, std::time::Duration::from_millis(wait_ms));
        }
        return;
    }
    if armed.take().is_some() {
        tx.cancel_wake(HINT_WAKE);
    }
}

/// After the frame's events: moves the hint's machine on for the open session. True when the
/// hint's visibility changed.
pub(super) fn poll_host(host: &mut dyn AppearanceHost, tx: &mut Tx) -> bool {
    let active = host.active_session_route();
    let latest = active.and_then(|id| last_blocking(host, id));
    let now_ms = host.now_ms();
    let bg = host.background_untracked();
    let (next, fx) = step(&bg.hint, active, latest, now_ms);
    let handoff_session = match (&bg.hint, &next) {
        (Hint::Shown(call), Some(after)) if !matches!(after, Hint::Shown(_)) && hint_focused(tx) => {
            Some(call.session.clone())
        }
        _ => None,
    };
    let target_ms = next.as_ref().unwrap_or(&bg.hint).deadline();
    sync_hint_wake(&bg.armed_wake, now_ms, target_ms, tx);
    if let Some((to, other)) = fx.opacity {
        let opacity = &host.background().opacity;
        let _ = if other || host.reduced_motion() { opacity.snap(to) } else { opacity.set(to) };
    }
    if let Some(hint) = next {
        host.background_mut().hint = hint;
    }
    if let Some(session) = handoff_session {
        host.handoff_background_focus(&session, BackgroundFocusOrigin::Hint, tx);
    }
    fx.changed
}

/// The session's blocking work: the running shell calls and backgroundable Code Mode scripts
/// (`metadata.background == true`) of its latest unfinished reply, by part id
/// (`requests/background.ts`'s `blocking`, anomalyco/opencode#63391, #64790). Subagents always
/// run in the background, and a subagent's own session has no blocking moves.
pub(super) fn blocking_host(host: &dyn AppearanceHost, session: &str) -> Vec<String> {
    let Some((_, reply)) = blocking_step(host, session) else { return Vec::new() };
    reply.parts.iter().filter_map(blocking_part).map(|(id, _)| id.to_owned()).collect()
}

fn blocking_step<'a>(host: &'a dyn AppearanceHost, session: &str) -> Option<(&'a str, &'a Assistant)> {
    if !host.is_root_session(session) || !host.session_executing(session) {
        return None;
    }
    let t = host.transcript_untracked(session)?;
    let revert = host.session_revert(session);
    session_view::run_state::current_step(t, revert).filter(|(_, a)| a.retry().is_none())
}

fn blocking_part(p: &Part) -> Option<(&str, Option<i64>)> {
    let Part::Tool(t) = p else { return None };
    (t.status == ToolStatus::Running
        && (t.name == "shell" || (t.name == "execute" && t.payload.summary().meta_background == Some(true))))
        .then(|| (&*t.id, t.payload.summary().ran()))
}

fn last_blocking<'a>(host: &'a dyn AppearanceHost, session: &str) -> Option<Blocking<'a>> {
    let (turn, reply) = blocking_step(host, session)?;
    let (part, started) = reply.parts.iter().rev().find_map(blocking_part)?;
    Some(Blocking { turn, part, started })
}

/// Steer `id` went to `session` while it worked: once the server admits it, it moves the
/// blocking work. The fixture admits at once.
pub(super) fn steered_host(host: &mut dyn AppearanceHost, session: &str, id: &str) {
    if host.is_fixture() {
        move_blocking(host, session, true);
    } else {
        host.background_mut().awaiting.insert((session.to_owned(), id.to_owned()));
    }
}

pub(super) fn steer_reverted_host(host: &mut dyn AppearanceHost, session: &str, id: &str) {
    host.background_mut().awaiting.remove(&(session.to_owned(), id.to_owned()));
}

fn hint_focused(tx: &Tx) -> bool {
    tx.focused() == Some("background-hint") || tx.focus_within("background-hint")
}

fn is_blocking_execute(p: &Part) -> Option<&str> {
    let Part::Tool(t) = p else { return None };
    (t.status == ToolStatus::Running
        && t.name == "execute"
        && t.payload.summary().meta_background == Some(true)
        && !t.id.is_empty())
        .then_some(&*t.id)
}

fn starts_with_digit(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_digit())
}

fn is_all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_bare_execute_call_key(key: &str) -> bool {
    key == "calls-more" || key.strip_prefix("call-").is_some_and(is_all_digits)
}

fn is_static_tool_key(seg: &str) -> bool {
    matches!(seg, "calls-more" | "files-shown" | "files-tail" | "open-file" | "open-full")
}

fn is_flattened_part_stem(rest: &str, part_id: &str) -> bool {
    rest.strip_prefix(part_id)
        .is_some_and(|tail| tail == ":error" || tail.strip_prefix(":call:").is_some_and(starts_with_digit))
}

fn matches_part_stem(rest: &str, part_id: &str) -> bool {
    rest == part_id || is_flattened_part_stem(rest, part_id)
}

fn matches_change_stem(rest: &str, msg_id: &str, part_id: &str) -> bool {
    rest.strip_prefix(msg_id)
        .and_then(|s| s.strip_prefix('-'))
        .and_then(|s| s.strip_prefix(part_id))
        .and_then(|s| s.strip_prefix("-f"))
        .is_some_and(|tail| {
            starts_with_digit(tail) || tail.strip_prefix("ile-").is_some_and(starts_with_digit)
        })
}

fn matches_any_blocking_execute(reply: &Assistant, pred: impl Fn(&str, &str) -> bool) -> bool {
    let msg_id = reply.id.as_str();
    reply.parts.iter().filter_map(is_blocking_execute).any(|part_id| pred(msg_id, part_id))
}

fn strip_file_actions_row<'a>(key: &'a str, session: &str) -> Option<&'a str> {
    key.strip_prefix("file-actions-")
        .and_then(|s| s.strip_prefix(session))
        .and_then(|s| s.strip_prefix('-'))
        .filter(|row| !row.is_empty())
}

fn key_matches_execute(key: &str, session: &str, msg_id: &str, part_id: &str) -> bool {
    let key = if key.starts_with("file-actions-") {
        let Some(row) = strip_file_actions_row(key, session) else { return false };
        row
    } else {
        key
    };
    if is_static_tool_key(key) {
        return false;
    }
    if let Some(rest) = key
        .strip_prefix("p-")
        .or_else(|| key.strip_prefix("c-ev-"))
        .or_else(|| key.strip_prefix("c-"))
        .or_else(|| key.strip_prefix("tool-"))
        .or_else(|| key.strip_prefix("open-"))
    {
        return matches_part_stem(rest, part_id) || matches_change_stem(rest, msg_id, part_id);
    }
    if let Some(rest) = key
        .strip_prefix("calls-")
        .or_else(|| key.strip_prefix("script-output-"))
        .or_else(|| key.strip_prefix("output-row-"))
    {
        return rest == part_id;
    }
    key.strip_prefix("change-")
        .or_else(|| key.strip_prefix("patch-"))
        .or_else(|| key.strip_prefix("file-"))
        .is_some_and(|rest| matches_change_stem(rest, msg_id, part_id))
}

#[derive(Clone, Copy)]
enum SegOwner<'a> {
    Part(&'a str),
    ExactPart(&'a str),
    Change(&'a str),
    Other,
}

fn step_owner<'a>(seg: &'a str, session: &str) -> Option<SegOwner<'a>> {
    if seg.starts_with("file-actions-") {
        return strip_file_actions_row(seg, session).and_then(step_owner_key);
    }
    step_owner_key(seg)
}

fn step_owner_key(seg: &str) -> Option<SegOwner<'_>> {
    if is_static_tool_key(seg) {
        return None;
    }
    if let Some(rest) = seg
        .strip_prefix("tool-")
        .or_else(|| seg.strip_prefix("open-"))
        .or_else(|| seg.strip_prefix("p-"))
        .or_else(|| seg.strip_prefix("step-images-"))
        .or_else(|| seg.strip_prefix("step-"))
        .or_else(|| seg.strip_prefix("tm-"))
        .or_else(|| seg.strip_prefix("reads-"))
        .or_else(|| seg.strip_prefix("skills-"))
        .or_else(|| seg.strip_prefix("a-"))
    {
        return Some(SegOwner::Part(rest));
    }
    if let Some(rest) = seg
        .strip_prefix("calls-")
        .or_else(|| seg.strip_prefix("script-output-"))
        .or_else(|| seg.strip_prefix("output-row-"))
    {
        return Some(SegOwner::ExactPart(rest));
    }
    if let Some(rest) = seg
        .strip_prefix("change-")
        .or_else(|| seg.strip_prefix("patch-"))
        .or_else(|| seg.strip_prefix("files-"))
        .or_else(|| seg.strip_prefix("run-"))
    {
        return Some(SegOwner::Change(rest));
    }
    if let Some(rest) = seg.strip_prefix("file-") {
        return rest
            .rsplit_once('-')
            .is_some_and(|(base, idx)| !base.is_empty() && is_all_digits(idx))
            .then_some(SegOwner::Change(rest));
    }
    (seg.starts_with("work-")
        || seg.starts_with("r-")
        || seg.starts_with("notice-")
        || seg.starts_with("text-"))
        .then_some(SegOwner::Other)
}

/// Walks `path` innermost-to-outermost so sibling steps inside a shared `c-{part}:call:0` group
/// are judged by their own step key rather than the outer group wrapper, and direct `view-code`
/// buttons stay excluded.
fn path_targets_blocking_execute(path: &str, leaf: &str, session: &str, reply: &Assistant) -> bool {
    let is_view_code = leaf == "view-code";
    for seg in path.split('/').rev() {
        if seg == "timeline" || seg == "steps-box" {
            return false;
        }
        if let Some(owner) = step_owner(seg, session) {
            return matches_any_blocking_execute(reply, |msg_id, part_id| match owner {
                SegOwner::Part(rest) if is_view_code => is_flattened_part_stem(rest, part_id),
                SegOwner::Part(rest) => {
                    matches_part_stem(rest, part_id) || matches_change_stem(rest, msg_id, part_id)
                }
                SegOwner::ExactPart(rest) => !is_view_code && rest == part_id,
                SegOwner::Change(rest) => !is_view_code && matches_change_stem(rest, msg_id, part_id),
                SegOwner::Other => false,
            });
        }
        if !is_view_code
            && let Some(rest) = seg.strip_prefix("c-ev-").or_else(|| seg.strip_prefix("c-"))
            && matches_any_blocking_execute(reply, |msg_id, part_id| {
                matches_part_stem(rest, part_id) || matches_change_stem(rest, msg_id, part_id)
            })
        {
            return true;
        }
    }
    false
}

/// Identifies when focus (or the command palette's pending return target) sits on the hint or an
/// unmounting control of a running backgroundable `execute` part. Running `shell` rows stay mounted.
fn focus_origin(host: &dyn AppearanceHost, session: &str, tx: &Tx) -> Option<BackgroundFocusOrigin> {
    let restore = host.dispatching_restore_focus();
    if hint_focused(tx) || restore.as_deref() == Some("background-hint") {
        return Some(BackgroundFocusOrigin::Hint);
    }
    let (path, leaf) = if tx.focus_within("timeline") {
        (tx.focused_path(), tx.focused())
    } else {
        (None, None)
    };
    if path.is_none() && leaf.is_none() && restore.is_none() {
        return None;
    }
    let (_, reply) = blocking_step(host, session)?;
    if let Some(key) = restore.as_deref() {
        if matches_any_blocking_execute(reply, |msg_id, part_id| {
            key_matches_execute(key, session, msg_id, part_id)
        }) {
            return Some(BackgroundFocusOrigin::BlockingExecuteRow);
        }
        // `Switcher` stores only the bare leaf key (`tx.focused()`), so on palette restore
        // `calls-more` / `call-{n}` cannot distinguish another `execute` row or details sheet.
        if is_bare_execute_call_key(key)
            && reply.parts.iter().any(|p| is_blocking_execute(p).is_some())
        {
            return Some(BackgroundFocusOrigin::BlockingExecuteRow);
        }
    }
    let matched = match (path, leaf) {
        (Some(p), l) => {
            let target = l.or_else(|| p.rsplit('/').next()).unwrap_or("");
            path_targets_blocking_execute(p, target, session, reply)
        }
        (None, Some(l)) => matches_any_blocking_execute(reply, |msg_id, part_id| {
            key_matches_execute(l, session, msg_id, part_id)
        }),
        (None, None) => false,
    };
    matched.then_some(BackgroundFocusOrigin::BlockingExecuteRow)
}

/// ⌃B and the hint: moves the open session's blocking work, reporting a failure.
pub(super) fn move_to_background_host(host: &mut dyn AppearanceHost, tx: &mut Tx) -> bool {
    let Some(id) = host.active_session_route().map(str::to_owned) else { return false };
    let handoff = focus_origin(host, &id, tx);
    if !move_blocking(host, &id, false) { return false; }
    if let Some(origin) = handoff {
        host.handoff_background_focus(&id, origin, tx);
    }
    tx.instant();
    true
}

fn move_blocking(host: &mut dyn AppearanceHost, session: &str, quiet: bool) -> bool {
    let parts = blocking_host(host, session);
    if parts.is_empty() { return false; }
    if host.is_fixture() {
        host.dispatch_background_fixture(session, &parts);
        true
    } else {
        host.dispatch_background_live(session.to_owned(), quiet)
    }
}

/// `session.inbox.*`: the server admitted a steer this app sent (`enqueued`, or a queued prompt
/// turned into a steer), so its move runs now.
pub(super) fn admitted_host(host: &mut dyn AppearanceHost, ty: &str, data: &serde_json::Value, sid: &str) {
    let Some(id) = data["inboxID"].as_str() else { return };
    let key = (sid.to_owned(), id.to_owned());
    match ty {
        "session.inbox.enqueued" | "session.inbox.delivery.changed" if data["delivery"].as_str() != Some("queue") && data["item"]["delivery"].as_str() != Some("queue") => {
            if host.background_mut().awaiting.remove(&key) {
                move_blocking(host, sid, true);
            }
        }
        "session.inbox.delivered" | "session.inbox.cancelled" => {
            host.background_mut().awaiting.remove(&key);
        }
        _ => {}
    }
}

/// ⌃B, Desktop's `session.background` keybind, while the open session has blocking work. With
/// none it passes on, so a text field's ⌃B still moves the caret back.
pub(super) fn key_host(host: &mut dyn AppearanceHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    Bind::Background.matches_tx(ev, tx) && move_to_background_host(host, tx)
}

/// Poll owns the turn throughout the fade, including after the step disappears.
fn hint_mounted<'a>(host: &'a dyn AppearanceHost, session: &str) -> Option<&'a str> {
    let call = host.background().hint.call()?;
    (call.session == session).then_some(call.turn.as_str())
}

pub(super) fn hint_version_host<'a>(host: &'a dyn AppearanceHost, session: &str) -> Option<(&'a str, u64)> {
    use std::hash::{Hash, Hasher};
    let turn = hint_mounted(host, session)?;
    let mut h = std::hash::DefaultHasher::new();
    (matches!(host.background().hint, Hint::Shown(_)), keymap_overrides::version()).hash(&mut h);
    Some((turn, h.finish().max(1)))
}

fn hint_shell(host: &dyn AppearanceHost, p: &Pal, session: &str, turn: &str) -> Option<(El, bool)> {
    let bg = host.background();
    if hint_mounted(host, session)? != turn { return None; }
    let el = row()
        .key("background-hint")
        .role("button")
        .label(hint_label())
        .h(HINT_H)
        .px(9.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .live_opacity(bg.opacity.smooth_with(rune::Curve::tween(FADE_IN, rune::Easing::EASE_OUT)).rest_with(rune::Curve::tween(FADE_OUT, rune::Easing::EASE_IN)));
    Some((el, matches!(bg.hint, Hint::Shown(_))))
}

fn hint_finish(el: El, p: &Pal, shown: bool) -> El {
    let hint = el
        .child(text(opencode_i18n::t!("session.background.moveRunning")).font(UI_MED).color(p.faint))
        .child(opencode_ui::keycap::chord(p, Bind::Background.keycaps(), opencode_ui::keycap::Size::Sm, opencode_ui::keycap::Tone::Row));
    if shown { hint } else { hint.inert().a11y_hidden().focusable(false) }
}

pub(super) fn hint_host<H: AppearanceHost + 'static>(host: &H, p: &Pal, session: &str, turn: &str) -> Option<El> {
    let (el, shown) = hint_shell(host, p, session, turn)?;
    Some(hint_finish(
        el.on_press(|s: &mut H, tx: &mut Tx| {
            move_to_background_host(s, tx);
        }),
        p,
        shown,
    ))
}
