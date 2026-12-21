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
    background_cancel_row_handoff as cancel_row_handoff,
    background_has_due_timer as has_due_timer, background_hint as hint,
    background_hint_version as hint_version, background_key as key, background_poll as poll,
};
use super::host::{AppearanceHost, BackgroundFocusOrigin, BackgroundHandoff};

/// The hint's accessible label: "Press ⌃B to move running work to the background".
pub fn hint_label() -> String {
    opencode_i18n::t!("session.background.moveInline", keybind = Bind::Background.label())
}
const HINT_KEY: &str = "background-hint";
const HINT_H: f32 = 24.0;
/// How long the latest blocking call runs before the hint shows, counted from when the call
/// started, so a quick command never flashes it and one already running shows it at once.
/// Official waits 300 (`message-timeline.tsx`'s `started + 300 - Date.now()`); here the hint
/// fades in over [`FADE_IN`], and a call that ends between 300 and 1000 would flash it for a
/// frame or two half drawn, so it waits 1000.
const HINT_DELAY_MS: i64 = 1000;
const HINT_WAKE: rune::WakeKey = rune::WakeKey::new(0x6267_5f68_696e_7473);
const ROW_HANDOFF_WAKE: rune::WakeKey = rune::WakeKey::new(0x6267_5f72_6f77_686f);
const ROW_HANDOFF_TIMEOUT_MS: i64 = 10_000;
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
    row_handoff: RowHandoff,
    row_wake: Cell<Option<(i64, f64)>>,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            awaiting: HashSet::default(),
            fixture_moves: Vec::new(),
            hint: Hint::default(),
            opacity: rune::Live::new(0.0),
            armed_wake: Cell::new(None),
            row_handoff: RowHandoff::default(),
            row_wake: Cell::new(None),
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
    let bg = host.background_untracked();
    bg.hint.deadline().is_some_and(|at| at <= now_ms)
        || bg.row_handoff.deadline().is_some_and(|at| at <= now_ms)
}

fn sync_wake(key: rune::WakeKey, armed: &Cell<Option<(i64, f64)>>, now_ms: i64, target_ms: Option<i64>, tx: &mut Tx) {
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
            tx.wake_at_key(key, due_clock);
        } else {
            armed.set(Some((until, f64::NAN)));
            tx.wake_after_key(key, std::time::Duration::from_millis(wait_ms));
        }
        return;
    }
    if armed.take().is_some() {
        tx.cancel_wake(key);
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
    sync_wake(HINT_WAKE, &bg.armed_wake, now_ms, target_ms, tx);
    if let Some((to, other)) = fx.opacity {
        let opacity = &host.background().opacity;
        let _ = if other || host.reduced_motion() { opacity.snap(to) } else { opacity.set(to) };
    }
    if let Some(hint) = next {
        host.background_mut().hint = hint;
    }
    let frame = tx.frame_id();
    let blur_rescued = match &host.background_untracked().row_handoff {
        RowHandoff::RescuedPressed { frame: pressed_frame, rescued_path, set_composer, set_dock_text } => {
            let same_frame = frame != 0 && frame == *pressed_frame;
            let blur = same_frame && tx.focused_path() == Some(rescued_path.as_str());
            Some((blur, same_frame && *set_composer, same_frame && *set_dock_text))
        }
        _ => None,
    };
    if let Some((blur, set_composer, set_dock_text)) = blur_rescued {
        host.background_mut().row_handoff = RowHandoff::Idle;
        if blur {
            tx.blur();
            host.revert_background_rescue(set_composer, set_dock_text);
        } else if set_composer || set_dock_text {
            host.revert_background_rescue(set_composer && tx.focused() != Some("prompt"), set_dock_text);
        }
    }
    let (next_row, row_focus) = if matches!(host.background_untracked().row_handoff, RowHandoff::Idle) {
        (None, None)
    } else {
        let bg = host.background_untracked();
        let input = RowPoll {
            active: host.active_session_route(),
            focused: tx.focused(),
            in_timeline: tx.focus_within("timeline"),
            focus_visible: tx.focus_visible(),
            frame,
            now_ms,
        };
        step_row_handoff(&bg.row_handoff, input, |sid, part_id| {
            blocking_step(host, sid).is_some_and(|(_, reply)| {
                reply.parts.iter().filter_map(is_blocking_execute).any(|id| id == part_id)
            })
        })
    };
    if let Some(row) = next_row {
        host.background_mut().row_handoff = row;
    }
    {
        let bg = host.background_untracked();
        sync_wake(
            ROW_HANDOFF_WAKE,
            &bg.row_wake,
            now_ms,
            bg.row_handoff.wake_target(tx.window_visible()),
            tx,
        );
    }
    if let Some(session) = handoff_session {
        host.handoff_background_focus(&session, BackgroundFocusOrigin::Hint, tx);
    } else if let Some(focus) = row_focus
        && let BackgroundHandoff::Applied { set_composer, set_dock_text } =
            host.handoff_background_focus(&focus.session, focus.origin, tx)
        && frame != 0
    {
        host.background_mut().row_handoff = RowHandoff::Rescued {
            frame,
            session: focus.session,
            set_composer,
            set_dock_text,
        };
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

#[derive(Clone, PartialEq, Eq)]
struct RowWatch {
    session: String,
    parts: Vec<String>,
    origin_key: String,
    was_screen_reader: bool,
    was_focus_visible: bool,
    ring: bool,
    deadline_ms: i64,
}

impl RowWatch {
    fn prune_running(&self, still_running: &impl Fn(&str, &str) -> bool) -> Option<Self> {
        if self.parts.iter().all(|id| still_running(&self.session, id)) {
            return None;
        }
        let mut next = self.clone();
        next.parts.retain(|id| still_running(&self.session, id));
        Some(next)
    }

    fn focus(&self) -> RowFocus {
        RowFocus {
            session: self.session.clone(),
            origin: BackgroundFocusOrigin::Timeline {
                was_screen_reader: self.was_screen_reader,
                ring: self.ring,
            },
        }
    }
}

/// Watches a focused timeline control across an accepted move-to-background of running `execute`
/// parts, rescuing focus only if it actually drops to `None` or `scroll-{session}` after a watched
/// part stops blocking and commits.
#[derive(Clone, Default, PartialEq, Eq)]
enum RowHandoff {
    #[default]
    Idle,
    /// Dispatched from the command palette; waiting through its close commit for `origin_key`.
    AwaitingPaletteCommit { watch: RowWatch, since_frame: u64 },
    /// First post-dispatch frame still saw the palette; waits one more frame for restored focus.
    AwaitingPaletteReturn { watch: RowWatch, since_frame: u64 },
    /// Focus sits on `origin_key` inside `"timeline"` while watched `execute` parts still block.
    Waiting(RowWatch),
    /// At least one watched `execute` part stopped blocking; waiting for its unmount commit.
    Settling { watch: RowWatch, since_frame: u64 },
    /// Post-unmount commit kept `origin_key`; checks one final frame for any deferred unmount.
    Checking { watch: RowWatch, since_frame: u64 },
    /// Handed focus off on `frame`; passively retained until the next frame (zero wake) so a
    /// same-frame pointer press drained into `.on_any_press` after `poll` can cancel it.
    Rescued { frame: u64, session: String, set_composer: bool, set_dock_text: bool },
    /// A same-frame pointer press arrived after a mid-frame `split` commit had already applied the
    /// rescue; resolved in the same-frame follow-up `poll` (via `tx.request_poll()`) once the
    /// press's own `Action::FocusControl` / `Action::Focus` / `Action::Blur` has run.
    RescuedPressed { frame: u64, rescued_path: String, set_composer: bool, set_dock_text: bool },
}

impl RowHandoff {
    fn watch(&self) -> Option<&RowWatch> {
        match self {
            RowHandoff::Idle | RowHandoff::Rescued { .. } | RowHandoff::RescuedPressed { .. } => None,
            RowHandoff::AwaitingPaletteCommit { watch, .. }
            | RowHandoff::AwaitingPaletteReturn { watch, .. }
            | RowHandoff::Waiting(watch)
            | RowHandoff::Settling { watch, .. }
            | RowHandoff::Checking { watch, .. } => Some(watch),
        }
    }

    fn deadline(&self) -> Option<i64> {
        match self {
            RowHandoff::Idle | RowHandoff::Rescued { .. } => None,
            RowHandoff::Waiting(w) => Some(w.deadline_ms),
            RowHandoff::AwaitingPaletteCommit { .. }
            | RowHandoff::AwaitingPaletteReturn { .. }
            | RowHandoff::Settling { .. }
            | RowHandoff::Checking { .. }
            | RowHandoff::RescuedPressed { .. } => Some(i64::MIN),
        }
    }

    /// Keeps immediate next-frame wakes on visible windows (including `app_wake`/`resting_wake`
    /// polls where `frame_id() == 0`), and keeps only the timeout wake while the window is hidden.
    fn wake_target(&self, window_visible: bool) -> Option<i64> {
        if window_visible { self.deadline() } else { self.watch().map(|w| w.deadline_ms) }
    }
}

struct RowPoll<'a> {
    active: Option<&'a str>,
    focused: Option<&'a str>,
    in_timeline: bool,
    focus_visible: bool,
    frame: u64,
    now_ms: i64,
}

struct RowFocus {
    session: String,
    origin: BackgroundFocusOrigin,
}

fn step_row_handoff(
    state: &RowHandoff,
    input: RowPoll<'_>,
    still_running: impl Fn(&str, &str) -> bool,
) -> (Option<RowHandoff>, Option<RowFocus>) {
    let frame = input.frame;
    if let RowHandoff::Rescued { frame: rescued_frame, .. } = state {
        return ((frame != *rescued_frame).then_some(RowHandoff::Idle), None);
    }
    let Some(watch) = state.watch() else { return (None, None) };
    let dropped = focus_dropped(input.focused, &watch.session);
    if input.active != Some(watch.session.as_str())
        || (watch.was_focus_visible && !input.focus_visible)
    {
        return (Some(RowHandoff::Idle), None);
    }
    if input.now_ms >= watch.deadline_ms {
        let rescue = matches!(
            state,
            RowHandoff::Settling { since_frame, .. }
                | RowHandoff::Checking { since_frame, .. }
                if dropped && frame != 0 && frame != *since_frame
        );
        return (Some(RowHandoff::Idle), rescue.then(|| watch.focus()));
    }
    let on_origin = input.focused == Some(watch.origin_key.as_str());
    match state {
        RowHandoff::Idle | RowHandoff::Rescued { .. } | RowHandoff::RescuedPressed { .. } => (None, None),
        RowHandoff::AwaitingPaletteCommit { since_frame, .. }
        | RowHandoff::AwaitingPaletteReturn { since_frame, .. } => {
            if frame == 0 || frame == *since_frame {
                return (None, None);
            }
            if on_origin {
                if !input.in_timeline {
                    return (Some(RowHandoff::Idle), None);
                }
                let next = match watch.prune_running(&still_running) {
                    Some(pruned) => RowHandoff::Settling { watch: pruned, since_frame: frame },
                    None => RowHandoff::Waiting(watch.clone()),
                };
                return (Some(next), None);
            }
            if let Some(pruned) = watch.prune_running(&still_running) {
                return (Some(RowHandoff::Settling { watch: pruned, since_frame: frame }), None);
            }
            if matches!(state, RowHandoff::AwaitingPaletteCommit { .. }) {
                (Some(RowHandoff::AwaitingPaletteReturn { watch: watch.clone(), since_frame: frame }), None)
            } else {
                (Some(RowHandoff::Idle), None)
            }
        }
        RowHandoff::Waiting(_) => {
            if !on_origin || !input.in_timeline {
                return (Some(RowHandoff::Idle), None);
            }
            match watch.prune_running(&still_running) {
                Some(pruned) => (Some(RowHandoff::Settling { watch: pruned, since_frame: frame }), None),
                None => (None, None),
            }
        }
        RowHandoff::Settling { since_frame, .. } => {
            if frame == 0 || frame == *since_frame {
                return (None, None);
            }
            if dropped {
                return (Some(RowHandoff::Idle), Some(watch.focus()));
            }
            if !on_origin || !input.in_timeline {
                return (Some(RowHandoff::Idle), None);
            }
            if let Some(pruned) = watch.prune_running(&still_running) {
                return (Some(RowHandoff::Settling { watch: pruned, since_frame: frame }), None);
            }
            let next = if watch.parts.is_empty() {
                RowHandoff::Checking { watch: watch.clone(), since_frame: frame }
            } else {
                RowHandoff::Waiting(watch.clone())
            };
            (Some(next), None)
        }
        RowHandoff::Checking { since_frame, .. } => {
            if frame == 0 || frame == *since_frame {
                return (None, None);
            }
            if dropped {
                return (Some(RowHandoff::Idle), Some(watch.focus()));
            }
            if on_origin
                && input.in_timeline
                && let Some(pruned) = watch.prune_running(&still_running)
            {
                return (Some(RowHandoff::Settling { watch: pruned, since_frame: frame }), None);
            }
            (Some(RowHandoff::Idle), None)
        }
    }
}

fn hint_focused(tx: &Tx) -> bool {
    tx.focused() == Some(HINT_KEY) || tx.focus_within(HINT_KEY)
}

fn is_scroll_key(key: &str, session: &str) -> bool {
    key.strip_prefix("scroll-") == Some(session)
}

fn focus_dropped(focused: Option<&str>, session: &str) -> bool {
    focused.is_none_or(|k| is_scroll_key(k, session))
}

fn is_blocking_execute(p: &Part) -> Option<&str> {
    let Part::Tool(t) = p else { return None };
    (t.status == ToolStatus::Running
        && t.name == "execute"
        && t.payload.summary().meta_background == Some(true)
        && !t.id.is_empty())
        .then_some(&*t.id)
}

fn blocking_execute_parts(host: &dyn AppearanceHost, session: &str) -> Vec<String> {
    let Some((_, reply)) = blocking_step(host, session) else { return Vec::new() };
    reply.parts.iter().filter_map(is_blocking_execute).map(str::to_owned).collect()
}

fn arm_row_handoff(
    host: &dyn AppearanceHost,
    session: &str,
    restore: Option<String>,
    tx: &Tx,
) -> RowHandoff {
    let valid_key = |k: &str| k != "timeline" && k != HINT_KEY && !is_scroll_key(k, session);
    let make_watch = |origin_key: String, parts: Vec<String>| RowWatch {
        session: session.to_owned(),
        parts,
        origin_key,
        was_screen_reader: tx.system_screen_reader(),
        was_focus_visible: tx.focus_visible(),
        ring: tx.by_keys() || tx.focus_visible(),
        deadline_ms: host.now_ms().saturating_add(ROW_HANDOFF_TIMEOUT_MS),
    };
    if let Some(key) = restore.filter(|k| valid_key(k)) {
        let parts = blocking_execute_parts(host, session);
        if !parts.is_empty() {
            return RowHandoff::AwaitingPaletteCommit {
                watch: make_watch(key, parts),
                since_frame: tx.frame_id(),
            };
        }
    } else if tx.focus_within("timeline")
        && let Some(key) = tx.focused().filter(|k| valid_key(k))
    {
        let parts = blocking_execute_parts(host, session);
        if !parts.is_empty() {
            return RowHandoff::Waiting(make_watch(key.to_owned(), parts));
        }
    }
    RowHandoff::Idle
}

/// Cancels any pending post-move row-focus watch on a pointer press (including blank-space clicks
/// when focus originated from a pointer). Returns true when a watch was cleared.
pub(super) fn cancel_row_handoff_host(host: &mut dyn AppearanceHost, tx: &mut Tx) -> bool {
    let rescued = match &host.background_untracked().row_handoff {
        RowHandoff::Idle => return false,
        RowHandoff::RescuedPressed { frame, .. } if *frame != 0 && tx.frame_id() == *frame => {
            return false;
        }
        RowHandoff::Rescued { frame, session, set_composer, set_dock_text } => {
            Some((*frame, session.clone(), *set_composer, *set_dock_text))
        }
        _ => None,
    };
    let mut next_state = RowHandoff::Idle;
    if let Some((frame, session, set_composer, set_dock_text)) = rescued
        && frame != 0
        && tx.frame_id() == frame
    {
        if focus_dropped(tx.focused(), &session) {
            // `poll` has not committed yet: `queue::merge` folds `tx.blur` with `|=` without
            // clearing `tx.cold.focus_to`, and `latch_focus` applies `focus_to` after `blur`.
            // Step `blur()` (clearing stale `handoff` on `Focus::None`) and replace `focus_to`
            // with an empty-scope `FocusAsk::Focus` (rejected by `in_focus_scope` / `link_target`,
            // never arming `focus_owed`, and never clobbering a following `Action::FocusControl`
            // or `Action::Focus` from this press).
            tx.blur();
            tx.focus_in("", "", false);
            host.revert_background_rescue(set_composer, set_dock_text);
        } else if let Some(path) = tx.focused_path()
            && tx.focused().is_none_or(|k| !tx.is_hovered(k))
        {
            // A mid-frame `split` commit already applied the rescue before `Action::AnyPress`.
            // `set_focus` does not clear `tx.blur` / `FocusRequest::Blur`, so calling `tx.blur()`
            // here would blur a subsequent `Action::FocusControl` / `Action::Focus` from this
            // press. Defer the blur to the same-frame follow-up `poll` after the press finishes
            // (skipping when the pointer is already over the rescued control itself).
            next_state = RowHandoff::RescuedPressed {
                frame,
                rescued_path: path.to_owned(),
                set_composer,
                set_dock_text,
            };
            tx.request_poll();
        }
    }
    host.background_mut().row_handoff = next_state;
    let bg = host.background_untracked();
    sync_wake(ROW_HANDOFF_WAKE, &bg.row_wake, host.now_ms(), None, tx);
    true
}

/// ⌃B and the hint: moves the open session's blocking work, reporting a failure.
pub(super) fn move_to_background_host(host: &mut dyn AppearanceHost, tx: &mut Tx) -> bool {
    let Some(id) = host.active_session_route().map(str::to_owned) else { return false };
    let restore = host.dispatching_restore_focus();
    let on_hint = hint_focused(tx) || restore.as_deref() == Some(HINT_KEY);
    let next_state = if on_hint { RowHandoff::Idle } else { arm_row_handoff(host, &id, restore, tx) };
    if !move_blocking(host, &id, false) { return false; }
    let now_ms = host.now_ms();
    let target_ms = next_state.wake_target(tx.window_visible());
    if !matches!(host.background_untracked().row_handoff, RowHandoff::Idle)
        || !matches!(next_state, RowHandoff::Idle)
    {
        host.background_mut().row_handoff = next_state;
    }
    sync_wake(ROW_HANDOFF_WAKE, &host.background_untracked().row_wake, now_ms, target_ms, tx);
    if on_hint {
        host.handoff_background_focus(&id, BackgroundFocusOrigin::Hint, tx);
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
        .key(HINT_KEY)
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
