//! A subagent call's run, as the host tracks it for the background panel above the composer.
//! The timeline draws subagents as events (`activity::event_row`), as Desktop's New timeline
//! does: their titles and progress stay in that panel.

use std::borrow::Cow;

use opencode_kit::model::ToolStatus;
use rune::{Color, El, LiveText, TextStyle, text};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Running,
    Done,
    Stopped,
    Failed,
    /// A later call to the same agent took over while this one's work was under way.
    Steered,
}

/// One call's run, as the host tracks it.
#[derive(Clone, Debug)]
pub struct Run {
    pub state: State,
    /// The latest steps, newest last ("Read backoff.ts"), and how many came before them.
    pub steps: Vec<String>,
    pub taken: usize,
    /// How long it has run, or ran, in ms.
    pub ms: Option<i64>,
    /// Live-updated elapsed label for non-rolling running tiles (`None` when settled, negative
    /// skew, or driven by 1 Hz `polled_ms` rebuilds).
    pub live_time: Option<LiveText>,
    /// Monotonic non-zero identity of `live_time` (`0` when `None`), preventing memoized rows
    /// from staying bound to an evicted or replaced handle in the same width tier.
    pub live_time_id: u64,
    /// Its answer's first line, once done.
    pub result: Option<String>,
    /// What went wrong, once failed.
    pub error: Option<String>,
}

impl PartialEq for Run {
    fn eq(&self, other: &Self) -> bool {
        let same_live = self.live_time_id == other.live_time_id
            && match (&self.live_time, &other.live_time) {
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(&a.source, &b.source),
                (None, None) => true,
                _ => false,
            };
        self.state == other.state
            && self.steps == other.steps
            && self.taken == other.taken
            && self.ms == other.ms
            && same_live
            && self.result == other.result
            && self.error == other.error
    }
}

impl Run {
    pub fn from_status(status: &ToolStatus) -> Self {
        let state = match status {
            ToolStatus::Running | ToolStatus::Pending => State::Running,
            ToolStatus::Error => State::Failed,
            ToolStatus::Completed => State::Done,
        };
        Run { state, steps: Vec::new(), taken: 0, ms: None, live_time: None, live_time_id: 0, result: None, error: None }
    }

    /// The one line that says where it is, borrowed without cloning its step, result, error, or
    /// static status string.
    pub fn line_cow(&self) -> Cow<'_, str> {
        Cow::Borrowed(match self.state {
            State::Running => self.steps.last().map_or_else(|| opencode_i18n::t!("rune.subagent.starting"), String::as_str),
            State::Stopped => opencode_i18n::t!("ui.timeline.event.stopped"),
            State::Done => self.result.as_deref().unwrap_or_else(|| opencode_i18n::t!("session.child.status.succeeded")),
            State::Failed => self.error.as_deref().unwrap_or_else(|| opencode_i18n::t!("session.child.status.failed")),
            State::Steered => opencode_i18n::t!("rune.subagent.steered"),
        })
    }

    /// The one line that says where it is: its step while running, else its result or error.
    pub fn line(&self) -> String {
        self.line_cow().into_owned()
    }
}

/// "12s", "1m 05s", "1h 02m" (`formatElapsed`).
pub fn elapsed(ms: i64) -> String {
    let t = (ms / 1000).max(0);
    match t {
        0..60 => format!("{t}s"),
        60..3600 => format!("{}m {:02}s", t / 60, t % 60),
        _ => format!("{}h {:02}m", t / 3600, t / 60 % 60),
    }
}

/// A run time, "12s", in tabular digits. It changes at once, as Desktop's run times do: a digit
/// that rolls each second smears the number while it's read.
pub fn run_time(key: &str, ms: i64, font: TextStyle, color: Color) -> El {
    text(elapsed(ms)).key(key).font(font.features("\"tnum\"")).color(color)
}
