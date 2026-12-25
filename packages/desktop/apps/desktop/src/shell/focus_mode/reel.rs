//! Single-line rolling `Drum` reel for Focus Mode.
//!
//! Mirrors the session timeline's rolling status/thought-heading motion (`opencode_ui::drum::Drum`,
//! `opencode_ui::roll::{SLIDE, HEADING_STAGGER, WORD_PAD, EDGE_X}`, and
//! `session_view::working::shimmer`): only one calm line shows at a time, rolling vertically
//! upward as each step, tool call, or response sentence replaces the previous one, and gliding
//! smoothly to match its text width (strictly capped at the composer's width).

use std::cell::Cell;

use opencode_kit::model::{CollapsedCallStatus, CollapsedCallSummary, Message, Part, ToolPart, ToolStatus};
use opencode_ui::drum;
use rune::{Tracked, Tx, WakeKey};
use session_view::TimelineHost as _;
use session_view::run_state::{LiveActivity, SessionRunState};

use super::FOCUS_MODE;
use super::stream::truncate_chars;
use crate::{App, Route};

const REEL_WAKE_KEY: WakeKey = WakeKey::new(0x6f63_5f66_6f63_7265);
pub(super) const DRUM_VERB_KEY: &str = "focus/reel/verb";
pub(super) const DRUM_DETAIL_KEY: &str = "focus/reel/detail";
const HOLD_DONE_SECS: f64 = 4.5;
const HOLD_ERROR_SECS: f64 = 7.0;

/// Tone of the single rolling line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReelTone {
    #[default]
    Active,
    Done,
    Error,
}

/// Content currently displayed by the two paired `Drum` reels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReelCue {
    pub tone: ReelTone,
    /// Short leading verb (`"Thinking"`, `"Reading"`, `"Editing"`, `"Done"`, or `""` for prose).
    pub verb: String,
    /// Target, thought heading, or live simplified sentence.
    pub detail: String,
    /// Optional `(additions, deletions)` diff counts for edit/write tools.
    pub diff: Option<(u64, u64)>,
    /// Optional trailing metadata badge (for example elapsed duration `"6s"` on completion).
    pub badge: String,
    /// When true, prefix-related `detail` updates glide outward in place instead of rolling.
    pub extend_detail: bool,
}

impl ReelCue {
    pub fn is_empty(&self) -> bool {
        self.verb.is_empty() && self.detail.is_empty()
    }
}

/// Explicit lifecycle of the rolling reel pill.
#[derive(Clone, Debug, Default, PartialEq)]
enum ReelPhase {
    #[default]
    Hidden,
    Live(ReelCue),
    Holding {
        cue: ReelCue,
        due: f64,
        paused_left: Option<f64>,
    },
}

/// Explicit transcript baseline so historical turns do not replay on Focus Mode entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum FeedBaseline {
    #[default]
    Idle,
    Tracking {
        session_id: String,
        from_msg: usize,
        seen_version: u64,
        seen_busy: bool,
    },
}

/// Per-window rolling reel state stored inside [`super::FocusState`].
#[derive(Default)]
pub struct StreamReel {
    feed: FeedBaseline,
    phase: ReelPhase,
    hovered: bool,
    armed_due: Cell<Option<f64>>,
    seeded_scene: bool,
}

impl StreamReel {
    pub fn current_cue(&self) -> Option<&ReelCue> {
        match &self.phase {
            ReelPhase::Hidden => None,
            ReelPhase::Live(c) | ReelPhase::Holding { cue: c, .. } => {
                (!c.is_empty()).then_some(c)
            }
        }
    }

    pub fn clear(&mut self) {
        self.feed = FeedBaseline::Idle;
        self.phase = ReelPhase::Hidden;
        self.hovered = false;
        self.seeded_scene = false;
        forget_drums();
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn seed_for_scene(&mut self, cue: ReelCue) {
        self.clear();
        self.seeded_scene = true;
        self.phase = ReelPhase::Live(cue);
    }

    fn next_due(&self) -> Option<f64> {
        match self.phase {
            ReelPhase::Holding { due, paused_left: None, .. } => Some(due),
            _ => None,
        }
    }

    fn sync_wake(&self, tx: &mut Tx) {
        let due = self.next_due();
        if self.armed_due.get() == due {
            return;
        }
        self.armed_due.set(due);
        match due {
            Some(at) if at.is_finite() => tx.wake_at_key(REEL_WAKE_KEY, at),
            _ => tx.cancel_wake(REEL_WAKE_KEY),
        }
    }
}

fn forget_drums() {
    drum::forget(DRUM_VERB_KEY);
    drum::forget(DRUM_DETAIL_KEY);
}

/// Captures the message baseline when entering Focus Mode (shows nothing if already idle).
pub(super) fn on_enter(s: &mut App, now: f64, tx: Option<&mut Tx>) {
    let Some(sid) = routed_session_id(s) else { return };
    let busy = s.session_busy(&sid);
    let ver = s.own_transcript_version(&sid);
    let from_msg = Tracked::untracked(&s.transcripts).get(&sid).map_or(0, |t| {
        if busy { latest_turn_start(&t.messages) } else { t.messages.len() }
    });
    let reel = &mut s.kernel.slots.get_mut(&FOCUS_MODE).reel;
    reel.clear();
    reel.feed = FeedBaseline::Tracking {
        session_id: sid.clone(),
        from_msg,
        seen_version: if busy { ver.wrapping_sub(1) } else { ver },
        seen_busy: busy,
    };
    if let Some(tx) = tx {
        let _ = poll_inner(s, &sid, now, tx);
    }
}

/// Clears the reel and forgets its drum memory when leaving Focus Mode.
pub(super) fn on_exit(s: &mut App, tx: Option<&mut Tx>) {
    let reel = &mut s.kernel.slots.get_mut(&FOCUS_MODE).reel;
    reel.clear();
    if let Some(tx) = tx {
        reel.sync_wake(tx);
    } else {
        reel.armed_due.set(None);
    }
}

/// Starts tracking the newly submitted prompt and rolls in `"Thinking"` immediately.
pub(super) fn on_prompt_sent(s: &mut App, tx: &mut Tx) {
    let Some(sid) = routed_session_id(s) else { return };
    let ver = s.own_transcript_version(&sid);
    let from_msg = Tracked::untracked(&s.transcripts).get(&sid).map_or(0, |t| {
        if matches!(t.messages.last(), Some(Message::User { .. })) {
            t.messages.len().saturating_sub(1)
        } else {
            t.messages.len()
        }
    });
    let reel = &mut s.kernel.slots.get_mut(&FOCUS_MODE).reel;
    reel.seeded_scene = false;
    reel.feed = FeedBaseline::Tracking {
        session_id: sid,
        from_msg,
        seen_version: ver.wrapping_sub(1),
        seen_busy: true,
    };
    reel.phase = ReelPhase::Live(ReelCue {
        tone: ReelTone::Active,
        verb: opencode_i18n::t!("ui.sessionTurn.status.thinking").to_owned(),
        ..ReelCue::default()
    });
    reel.sync_wake(tx);
}

/// Pauses the post-turn hold timer while the pointer rests on the pill.
pub(super) fn set_hover(s: &mut App, inside: bool, tx: &mut Tx) {
    let now = *s.clock;
    let reel = &mut s.kernel.slots.get_mut(&FOCUS_MODE).reel;
    if reel.hovered == inside {
        return;
    }
    reel.hovered = inside;
    if let ReelPhase::Holding { due, paused_left, .. } = &mut reel.phase {
        if inside {
            *paused_left = Some((*due - now).max(0.0));
        } else if let Some(left) = paused_left.take() {
            *due = now + left;
        }
    }
    reel.sync_wake(tx);
}

/// Advances hold expiry and updates the rolling cue when the active session transcript changes.
pub(super) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let Some(sid) = routed_session_id(s) else { return false };
    if s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| st.reel.seeded_scene) {
        return false;
    }
    poll_inner(s, &sid, now, tx)
}

fn poll_inner(s: &mut App, sid: &str, now: f64, tx: &mut Tx) -> bool {
    let ver = s.own_transcript_version(sid);
    let busy = s.session_busy(sid);
    let (expired, needs_sync, session_changed) = {
        let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) else { return false };
        let due_hit = st.reel.next_due().is_some_and(|d| now + 1e-4 >= d);
        match &st.reel.feed {
            FeedBaseline::Idle => (due_hit, true, true),
            FeedBaseline::Tracking { session_id, seen_version, seen_busy, .. } => {
                let swapped = session_id != sid;
                (due_hit, swapped || *seen_version != ver || *seen_busy != busy, swapped)
            }
        }
    };
    if !expired && !needs_sync {
        return false;
    }
    let mut changed = false;
    if session_changed {
        let from_msg = Tracked::untracked(&s.transcripts)
            .get(sid)
            .map_or(0, |t| if busy { latest_turn_start(&t.messages) } else { t.messages.len() });
        let reel = &mut s.kernel.slots.get_mut(&FOCUS_MODE).reel;
        reel.clear();
        reel.feed = FeedBaseline::Tracking {
            session_id: sid.to_owned(),
            from_msg,
            seen_version: ver,
            seen_busy: busy,
        };
        changed = true;
    }
    let from_msg = match &s.kernel.slots.untracked(&FOCUS_MODE).reel.feed {
        FeedBaseline::Tracking { from_msg, .. } => *from_msg,
        FeedBaseline::Idle => 0,
    };
    let latest_cue = if needs_sync { extract_latest_cue(s, sid, from_msg, busy) } else { None };
    let reel = &mut s.kernel.slots.get_mut(&FOCUS_MODE).reel;
    if needs_sync {
        let next_phase = match latest_cue {
            Some(cue) if cue.tone == ReelTone::Active => ReelPhase::Live(cue),
            Some(cue) => {
                let hold = if cue.tone == ReelTone::Error { HOLD_ERROR_SECS } else { HOLD_DONE_SECS };
                match &reel.phase {
                    ReelPhase::Holding { cue: prev, .. } if *prev == cue => reel.phase.clone(),
                    _ => ReelPhase::Holding {
                        cue,
                        due: now + hold,
                        paused_left: reel.hovered.then_some(hold),
                    },
                }
            }
            None if busy => match &reel.phase {
                ReelPhase::Live(c) => ReelPhase::Live(c.clone()),
                _ => ReelPhase::Live(ReelCue {
                    tone: ReelTone::Active,
                    verb: opencode_i18n::t!("ui.sessionTurn.status.thinking").to_owned(),
                    ..ReelCue::default()
                }),
            },
            None => match &reel.phase {
                ReelPhase::Live(_) => ReelPhase::Hidden,
                other => other.clone(),
            },
        };
        if reel.phase != next_phase {
            if matches!(next_phase, ReelPhase::Hidden) {
                forget_drums();
            }
            reel.phase = next_phase;
            changed = true;
        }
        if let FeedBaseline::Tracking { seen_version, seen_busy, .. } = &mut reel.feed {
            *seen_version = ver;
            *seen_busy = busy;
        }
    }
    if reel.next_due().is_some_and(|d| now + 1e-4 >= d) {
        reel.phase = ReelPhase::Hidden;
        forget_drums();
        changed = true;
    }
    reel.sync_wake(tx);
    changed
}

fn routed_session_id(s: &App) -> Option<String> {
    match Tracked::untracked(&s.route) {
        Route::Session { id, .. } => Some(id.clone()),
        _ => None,
    }
}

fn latest_turn_start(messages: &[Message]) -> usize {
    messages.iter().rposition(|m| matches!(m, Message::User { .. })).unwrap_or(messages.len())
}

fn extract_latest_cue(s: &App, sid: &str, from_msg: usize, busy: bool) -> Option<ReelCue> {
    if let SessionRunState::Running(activity) = s.run_state(sid) {
        match activity {
            LiveActivity::WaitingUser(_) | LiveActivity::Retrying | LiveActivity::Preparing(_) => {
                return Some(ReelCue {
                    tone: ReelTone::Active,
                    verb: activity.words().to_owned(),
                    ..ReelCue::default()
                });
            }
            LiveActivity::WaitingSubagents { .. } => {
                return Some(ReelCue {
                    tone: ReelTone::Active,
                    verb: activity.words().to_owned(),
                    ..ReelCue::default()
                });
            }
            _ => {}
        }
    }
    let transcripts = Tracked::untracked(&s.transcripts);
    let t = transcripts.get(sid)?;
    let slice = t.messages.get(from_msg..)?;
    let last_assistant = slice.iter().rev().find_map(|m| match m {
        Message::Assistant(a) => Some(a),
        _ => None,
    })?;
    if let Some(err) = last_assistant.error() {
        return Some(ReelCue {
            tone: ReelTone::Error,
            verb: "Error".to_owned(),
            detail: truncate_chars(err.trim(), 140),
            ..ReelCue::default()
        });
    }
    let live = busy && last_assistant.completed.is_none();
    let badge = if !live { turn_elapsed_badge(slice, last_assistant.completed.get()) } else { String::new() };
    for part in last_assistant.parts.iter().rev() {
        match part {
            Part::Tool(tool) => {
                let mut cue = tool_cue(tool, live);
                if cue.tone == ReelTone::Done {
                    cue.badge = badge;
                }
                return Some(cue);
            }
            Part::Text { text } => {
                let raw = text.as_cow();
                let line = latest_sentence(&clean_plain(&raw));
                if !line.is_empty() {
                    return Some(ReelCue {
                        tone: if live { ReelTone::Active } else { ReelTone::Done },
                        detail: truncate_chars(&line, 180),
                        badge,
                        extend_detail: live,
                        ..ReelCue::default()
                    });
                }
            }
            Part::Reasoning { text, completed, .. } => {
                let raw = text.as_cow();
                let heading = text
                    .heading()
                    .map(std::borrow::Cow::into_owned)
                    .or_else(|| raw.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(clean_plain))
                    .unwrap_or_default();
                let still = live && completed.is_none();
                return Some(ReelCue {
                    tone: if still { ReelTone::Active } else { ReelTone::Done },
                    verb: if still {
                        opencode_i18n::t!("ui.sessionTurn.status.thinking").to_owned()
                    } else {
                        "Thought".to_owned()
                    },
                    detail: truncate_chars(&heading, 120),
                    badge,
                    extend_detail: still,
                    ..ReelCue::default()
                });
            }
        }
    }
    if live {
        Some(ReelCue {
            tone: ReelTone::Active,
            verb: opencode_i18n::t!("session.timeline.status.working").to_owned(),
            ..ReelCue::default()
        })
    } else {
        None
    }
}

fn turn_elapsed_badge(slice: &[Message], completed: Option<i64>) -> String {
    let Some(end) = completed else { return String::new() };
    let start = slice.iter().find_map(|m| match m {
        Message::User { id, .. } => opencode_kit::model::user_created(id).filter(|&at| at > 0),
        Message::Assistant(a) => (a.created > 0).then_some(a.created),
        _ => None,
    });
    let Some(ms) = start.map(|s| end.saturating_sub(s)).filter(|&ms| ms >= 1000) else {
        return String::new();
    };
    session_view::turns::elapsed(ms)
}

fn tool_diff_counts(tool: &ToolPart) -> Option<(u64, u64)> {
    let (add, del) = tool.payload.summary().files().iter().fold((0u64, 0u64), |(a, d), f| {
        (a.saturating_add(f.additions), d.saturating_add(f.deletions))
    });
    (add > 0 || del > 0).then_some((add, del))
}

fn collapsed_call_cue(call: &CollapsedCallSummary, turn_live: bool, diff: Option<(u64, u64)>) -> ReelCue {
    let running = call.status == CollapsedCallStatus::Running;
    let failed = matches!(call.status, CollapsedCallStatus::Error | CollapsedCallStatus::Interrupted);
    let raw_name = call.tool.as_ref();
    let lower = raw_name.to_ascii_lowercase();
    let (verb, default_detail) = verb_for_tool(&lower, raw_name, running);
    let raw_title = call
        .input_summary
        .file_path()
        .or_else(|| call.input_summary.path())
        .or_else(|| call.input_summary.command())
        .unwrap_or("");
    let target = if matches!(lower.as_str(), "shell" | "bash") {
        raw_title.trim()
    } else {
        raw_title.trim().rsplit('/').next().unwrap_or("")
    };
    let detail = if !target.is_empty() { target } else { default_detail };
    ReelCue {
        tone: if failed { ReelTone::Error } else if running || turn_live { ReelTone::Active } else { ReelTone::Done },
        verb,
        detail: truncate_chars(detail, 140),
        diff,
        ..ReelCue::default()
    }
}

fn verb_for_tool(lower: &str, raw_name: &str, running: bool) -> (String, &'static str) {
    let v = match (lower, running) {
        ("read", true) => ("Reading", ""),
        ("read", false) => ("Read", ""),
        ("list", true) => ("Listing", ""),
        ("list", false) => ("Listed", ""),
        ("edit", true) => ("Editing", ""),
        ("edit", false) => ("Edited", ""),
        ("write", true) => ("Writing", ""),
        ("write", false) => ("Wrote", ""),
        ("patch" | "apply_patch", true) => ("Patching", ""),
        ("patch" | "apply_patch", false) => ("Patched", ""),
        ("shell" | "bash", true) => ("Running", ""),
        ("shell" | "bash", false) => ("Ran", ""),
        ("grep" | "glob", true) => ("Searching", ""),
        ("grep" | "glob", false) => ("Searched", ""),
        ("websearch", true) => ("Searching web", ""),
        ("websearch", false) => ("Searched web", ""),
        ("webfetch", true) => ("Fetching", ""),
        ("webfetch", false) => ("Fetched", ""),
        ("subagent" | "task", true) => ("Delegating", ""),
        ("subagent" | "task", false) => ("Finished agent", ""),
        ("browser.reload", true) => ("Reloading", "page"),
        ("browser.reload", false) => ("Reloaded", "page"),
        ("browser.navigate", true) => ("Opening", "page"),
        ("browser.navigate", false) => ("Opened", "page"),
        ("browser.tabs.open", true) => ("Opening", "tab"),
        ("browser.tabs.open", false) => ("Opened", "tab"),
        ("browser.tabs.focus", true) => ("Focusing", "tab"),
        ("browser.tabs.focus", false) => ("Focused", "tab"),
        ("browser.tabs.list", true) => ("Checking", "tabs"),
        ("browser.tabs.list", false) => ("Checked", "tabs"),
        ("browser.evaluate" | "browser.snapshot", true) => ("Inspecting", "page"),
        ("browser.evaluate" | "browser.snapshot", false) => ("Inspected", "page"),
        ("browser.screenshot", true) => ("Capturing", "page"),
        ("browser.screenshot", false) => ("Captured", "page"),
        ("browser.click" | "browser.type" | "browser.fill", true) => ("Interacting", "with page"),
        ("browser.click" | "browser.type" | "browser.fill", false) => ("Updated", "page"),
        _ if lower.contains("browser") => (if running { "Browsing" } else { "Checked browser" }, ""),
        ("execute", true) => ("Working", ""),
        ("execute", false) => ("Ran", "script"),
        _ => (session_view::turns::tool_title(raw_name), ""),
    };
    (v.0.to_owned(), v.1)
}

fn tool_cue(tool: &ToolPart, turn_live: bool) -> ReelCue {
    let diff = tool_diff_counts(tool);
    let name = tool.name.to_string();
    let lower = name.to_ascii_lowercase();
    let running = matches!(tool.status, ToolStatus::Pending | ToolStatus::Running);
    let failed = matches!(tool.status, ToolStatus::Error);
    if lower == "execute"
        && let Some(collapsed) = tool.payload.summary().execute().and_then(|e| e.collapsed.as_deref())
        && let Some(inner) = collapsed
            .iter()
            .rev()
            .find(|c| c.status == CollapsedCallStatus::Running)
            .or_else(|| collapsed.last())
    {
        return collapsed_call_cue(inner, running || turn_live, diff);
    }
    let raw_title = tool.title();
    let target = if matches!(lower.as_str(), "shell" | "bash") {
        tool.payload.summary().command().map(str::trim).unwrap_or(raw_title.trim()).to_owned()
    } else {
        raw_title.trim().rsplit('/').next().unwrap_or("").to_owned()
    };
    let (verb, default_detail) = verb_for_tool(&lower, &name, running);
    let detail = if failed {
        tool.payload.summary().error().map(str::trim).unwrap_or(&target).to_owned()
    } else if target.is_empty() {
        default_detail.to_owned()
    } else {
        target
    };
    ReelCue {
        tone: if failed { ReelTone::Error } else if running || turn_live { ReelTone::Active } else { ReelTone::Done },
        verb,
        detail: truncate_chars(&detail, 140),
        diff,
        ..ReelCue::default()
    }
}

fn latest_sentence(plain: &str) -> String {
    let trimmed = plain.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let bytes = trimmed.as_bytes();
    let mut start = 0;
    for i in 0..bytes.len().saturating_sub(2) {
        if matches!(bytes[i], b'.' | b'!' | b'?') && bytes[i + 1] == b' ' {
            let next = bytes[i + 2];
            if next.is_ascii_uppercase() || !next.is_ascii() {
                start = i + 2;
            }
        }
    }
    trimmed[start..].trim().to_owned()
}

fn clean_plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(320));
    let mut prev_space = true;
    for ch in s.chars() {
        if matches!(ch, '`' | '*' | '#') {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_owned()
}
