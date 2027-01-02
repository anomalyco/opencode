//! What a long shell wait is waiting on: the running command and how long it has run, beside
//! "Waiting for shell" in the turn's status line (`timeline::tail`). [`poll`] owns the state and
//! wakes once a second while the note shows, as `turn_errors::poll` does for a retry countdown.

use std::hash::{Hash, Hasher};

use opencode_kit::model::{Part, ToolStatus, Transcript, one_line_prefix};
use rune::{El, Tx, row, text};

use crate::TimelineHost;
use crate::line_reveal::wake::{WakeCell, WakeEvent, apply_wake};
use crate::palette::Pal;
use crate::run_state::{LiveActivity, current_step};
use crate::style::UI;
use crate::working::Working;

/// Most commands end well before this, so their note would only flash.
const SHOW_AFTER_MS: i64 = 3_000;
const COMMAND_CHARS: usize = 120;
const COMMAND_MAX_W: f32 = 320.0;

/// The note as drawn.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Note {
    command: String,
    more: usize,
    secs: i64,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    /// A command runs, too briefly to name yet.
    Waiting,
    Shown { key: u64, session: String, note: Note },
}

#[derive(Default)]
pub(crate) struct ShellWait {
    state: State,
    wake: WakeCell,
}

enum Event {
    Gone,
    Seen { key: u64, elapsed: i64 },
}

enum Next {
    Idle,
    Waiting,
    Show { key: u64, secs: i64 },
    Tick { secs: i64 },
}

/// The running command the note names.
struct Wait<'a> {
    command: &'a str,
    more: usize,
    started: i64,
}

impl ShellWait {
    pub(crate) fn note(&self, session: &str) -> Option<&Note> {
        match &self.state {
            State::Shown { session: s, note, .. } if s == session => Some(note),
            _ => None,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        match &self.state {
            State::Shown { session, note, .. } => session.capacity() + note.bytes(),
            _ => 0,
        }
    }
}

impl Note {
    pub(crate) fn bytes(&self) -> usize { self.command.capacity() }
}

/// The state to move to, if any, and the ms until it may next change.
fn step(state: &State, event: Event) -> (Option<Next>, Option<i64>) {
    let Event::Seen { key, elapsed } = event else {
        return ((!matches!(state, State::Idle)).then_some(Next::Idle), None);
    };
    if elapsed < SHOW_AFTER_MS {
        return ((!matches!(state, State::Waiting)).then_some(Next::Waiting), Some(SHOW_AFTER_MS - elapsed));
    }
    // Past an hour the label counts minutes.
    let unit = if elapsed >= 3_600_000 { 60_000 } else { 1_000 };
    let secs = (elapsed - elapsed % unit) / 1_000;
    let next = match state {
        State::Shown { key: k, note, .. } if *k == key => (note.secs != secs).then_some(Next::Tick { secs }),
        _ => Some(Next::Show { key, secs }),
    };
    (next, Some(unit - elapsed % unit))
}

/// The first running command of the current step, with how many more run beside it.
fn find<'a>(t: &'a Transcript, revert: Option<&str>, started: &dyn Fn(&str, &str) -> Option<i64>) -> Option<Wait<'a>> {
    let (_, step) = current_step(t, revert)?;
    let mut first: Option<(i64, &str)> = None;
    let mut count = 0usize;
    for part in &step.parts {
        let Part::Tool(tool) = part else { continue };
        if tool.status != ToolStatus::Running { continue; }
        let sum = tool.payload.summary();
        let Some(ran) = sum.ran() else { continue };
        let mut see = |command: &'a str| {
            let at = started(&tool.id, command).unwrap_or(ran);
            count += 1;
            // Commands started together keep their call order.
            if first.is_none_or(|(best, _)| at + 1_000 <= best) { first = Some((at, command)); }
        };
        match crate::activity::rules::current_name(&tool.name) {
            "shell" => if let Some(command) = sum.command() { see(command) },
            "execute" => {
                for command in sum.execute().map_or(&[][..], |e| &e.running_shell_commands[..]) { see(command) }
            }
            _ => {}
        }
    }
    let (started, command) = first?;
    Some(Wait { command, more: count - 1, started })
}

/// One line naming what `command` does, past the setup lines scripts open with.
fn summarize(command: &str) -> String {
    let mut rest = command.trim();
    loop {
        let (line, tail) = rest.split_once('\n').unwrap_or((rest, ""));
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || is_setup(line) {
            if tail.trim().is_empty() { break; }
            rest = tail.trim_start();
            continue;
        }
        let cut = ["&&", ";"].iter().filter_map(|sep| line.find(sep).map(|i| (i, sep.len()))).min();
        match cut {
            Some((i, len)) if is_setup(line[..i].trim()) && !rest[i + len..].trim().is_empty() => {
                rest = rest[i + len..].trim_start();
            }
            _ => break,
        }
    }
    one_line_prefix(rest, COMMAND_CHARS).0
}

fn is_setup(part: &str) -> bool {
    if part.contains(['|', '&', ';']) { return false; }
    if ["cd ", "set -", "export ", "source "].iter().any(|p| part.starts_with(p)) { return true; }
    // A bare `NAME=value`.
    part.split_once('=').is_some_and(|(name, value)| {
        !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !value.contains(char::is_whitespace)
    })
}

/// What one poll saw, before any text is built.
struct Seen {
    key: u64,
    elapsed: i64,
}

trait WaitOps {
    fn working(&self) -> &Working;
    fn working_mut(&mut self) -> &mut Working;
    fn seen(&self) -> Option<Seen>;
    fn describe(&self) -> Option<(String, String, usize)>;
}

fn with_wait<S: TimelineHost, R>(s: &S, f: impl FnOnce(&str, Wait<'_>) -> R) -> Option<R> {
    let id = s.active_session_id()?;
    if !s.is_timeline_visible() || !s.is_session_executing(id) { return None; }
    let revert = s.session_revert(id);
    s.with_transcript(id, |t| find(t, revert, &|call, command| s.shell_started(id, call, command)).map(|w| f(id, w)))?
}

impl<S: TimelineHost> WaitOps for S {
    fn working(&self) -> &Working { self.working_state() }
    fn working_mut(&mut self) -> &mut Working { self.working_state_mut() }
    fn seen(&self) -> Option<Seen> {
        let now = self.now_ms_untracked();
        let id = self.active_session_id()?;
        let seen = with_wait(self, |id, w| {
            let mut h = std::hash::DefaultHasher::new();
            (id, w.command, w.more, w.started).hash(&mut h);
            Seen { key: h.finish(), elapsed: (now - w.started).max(0) }
        })?;
        (self.run_state(id).activity() == Some(LiveActivity::WaitingShell)).then_some(seen)
    }
    fn describe(&self) -> Option<(String, String, usize)> {
        with_wait(self, |id, w| (id.to_owned(), summarize(w.command), w.more))
    }
}

/// Advances the open session's note. True when what it draws changed.
#[inline]
pub fn poll<S: TimelineHost>(s: &mut S, tx: &mut Tx) -> bool { poll_ops(s, tx) }

#[inline(never)]
fn poll_ops(s: &mut dyn WaitOps, tx: &mut Tx) -> bool {
    let seen = if tx.window_visible() { s.seen() } else { None };
    let event = match seen {
        Some(Seen { key, elapsed }) => Event::Seen { key, elapsed },
        None => Event::Gone,
    };
    let (next, wait) = step(&s.working().shell_wait.state, event);
    let mut changed = false;
    if let Some(next) = next {
        let state = match next {
            Next::Idle => State::Idle,
            Next::Waiting => State::Waiting,
            Next::Tick { secs } => match &s.working().shell_wait.state {
                State::Shown { key, session, note } => State::Shown { key: *key, session: session.clone(), note: Note { secs, ..note.clone() } },
                _ => State::Idle,
            },
            Next::Show { key, secs } => match s.describe() {
                Some((session, command, more)) => State::Shown { key, session, note: Note { command, more, secs } },
                None => State::Idle,
            },
        };
        changed = matches!(state, State::Shown { .. }) || matches!(s.working().shell_wait.state, State::Shown { .. });
        s.working_mut().shell_wait.state = state;
    }
    let wake = match wait {
        Some(ms) => WakeEvent::Arm { now: tx.clock(), wait: ms.max(1) as f64 / 1000.0 },
        None => WakeEvent::Disarm,
    };
    apply_wake(&s.working().shell_wait.wake, wake, tx);
    changed
}

/// `cargo build +1 · 3m 12s`, faint, the command cut to fit.
pub(crate) fn view(p: &Pal, note: &Note) -> El {
    let digits = UI.features("\"tnum\"");
    row().key("shell-wait").h(crate::working::H).gap(4.0).center_y().shrink().min_w(0.0)
        .child(text(note.command.as_str()).key("command").font(UI).color(p.faint).max_w(COMMAND_MAX_W).shrink().min_w(0.0).truncate_fade())
        .children((note.more > 0).then(|| text(format!("+{}", note.more)).key("more").font(digits).color(p.faint)))
        .child(text("\u{00b7}").key("sep").font(UI).color(p.faint))
        .child(crate::subagent_card::run_time("time", note.secs * 1_000, UI, p.faint))
}
