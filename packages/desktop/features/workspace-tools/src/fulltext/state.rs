//! One surface's full-text state machine: [`State::step`] over typed queries and landed answers.

use std::sync::Arc;

use super::{MIN_CHARS, Row, Shown};

/// Which archived states a full-text query includes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchivedMode {
    #[default]
    ActiveOnly,
    ArchivedOnly,
    IncludeArchived,
}

impl ArchivedMode {
    /// Whether storage must return archived rows alongside active ones.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn include_archived(self) -> bool {
        !matches!(self, Self::ActiveOnly)
    }

    /// Whether a session with archived state `archived` matches this mode.
    pub(super) fn matches(self, archived: bool) -> bool {
        match self {
            Self::ActiveOnly => !archived,
            Self::ArchivedOnly => archived,
            Self::IncludeArchived => true,
        }
    }
}

/// Surface-level search filter scope paired with each full-text query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryScope {
    pub server: String,
    pub archived: ArchivedMode,
    pub project: Option<String>,
    pub project_dir: Option<String>,
}

/// Borrowed view of a [`QueryScope`] for allocation-free matching during polls.
#[derive(Clone, Copy)]
pub(super) struct ScopeRef<'a> {
    pub(super) server: &'a str,
    pub(super) archived: ArchivedMode,
    pub(super) project: Option<&'a str>,
    pub(super) project_dir: Option<&'a str>,
}

impl QueryScope {
    pub(super) fn matches(&self, other: ScopeRef<'_>) -> bool {
        self.server == other.server
            && self.archived == other.archived
            && self.project.as_deref() == other.project
            && self.project_dir.as_deref() == other.project_dir
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Coverage {
    Partial,
    Complete,
}

/// One surface's full text: nothing asked (no query, or under [`MIN_CHARS`]); a question out,
/// showing what the last one found meanwhile; answered; or off (the profile has no tables).
#[derive(Default)]
pub(super) enum State {
    #[default]
    Idle,
    Asking { query: String, scope: QueryScope, shown: Last },
    Answered { query: String, scope: QueryScope, rows: Arc<[Row]>, coverage: Coverage },
    Off { query: String, scope: QueryScope },
}

/// What the last answer was, shown while the next question is out so a key doesn't blink.
#[derive(Default)]
pub(super) enum Last {
    #[default]
    Nothing,
    Rows(Arc<[Row]>, Coverage),
    Off,
}

pub(super) enum Event {
    Typed { query: String, scope: QueryScope },
    /// An answer for `(query, scope)`: its rows ranked, or the reason there are none.
    Landed { query: String, scope: QueryScope, rows: Result<(Coverage, Vec<Row>), String> },
}

pub(super) enum Effect {
    Ask { query: String, scope: QueryScope },
    Cancel,
}

pub(super) fn too_short(q: &str) -> bool {
    q.len() < MIN_CHARS || q.chars().take(MIN_CHARS).count() < MIN_CHARS
}

impl State {
    pub(super) fn query(&self) -> &str {
        match self {
            State::Idle => "",
            State::Asking { query, .. } | State::Answered { query, .. } | State::Off { query, .. } => query,
        }
    }

    fn matches(&self, q: &str, scope: &QueryScope) -> bool {
        match self {
            State::Idle => false,
            State::Asking { query, scope: cur, .. }
            | State::Answered { query, scope: cur, .. }
            | State::Off { query, scope: cur } => query == q && cur == scope,
        }
    }

    /// Returns `true` iff `step(Event::Typed { query: q, scope })` would change state or return an effect.
    pub(super) fn needs_typed(&self, q: &str, want: ScopeRef<'_>) -> bool {
        match self {
            State::Idle => !too_short(q),
            State::Asking { query, scope, .. }
            | State::Answered { query, scope, .. }
            | State::Off { query, scope } => q != query || !scope.matches(want),
        }
    }

    pub(super) fn step(&mut self, event: Event) -> Option<Effect> {
        match (std::mem::take(self), event) {
            (state, Event::Typed { query: q, scope }) if state.matches(&q, &scope) => {
                *self = state;
                None
            }
            // Too short to ask: a question out is cancelled once, and an idle surface stays idle
            // (no effect, so the poll asks for no frame).
            (state, Event::Typed { query: q, .. }) if too_short(&q) => {
                (!matches!(state, State::Idle)).then_some(Effect::Cancel)
            }
            (state, Event::Typed { query: q, scope }) => {
                let shown = match state {
                    State::Idle => Last::Nothing,
                    State::Asking { scope: prev, shown, .. } if prev == scope => shown,
                    State::Answered { scope: prev, rows, coverage, .. } if prev == scope => Last::Rows(rows, coverage),
                    State::Off { scope: prev, .. } if prev == scope => Last::Off,
                    State::Asking { .. } | State::Answered { .. } | State::Off { .. } => Last::Nothing,
                };
                *self = State::Asking { query: q.clone(), scope: scope.clone(), shown };
                Some(Effect::Ask { query: q, scope })
            }
            (
                State::Asking { query, scope, .. }
                | State::Answered { query, scope, coverage: Coverage::Partial, .. },
                Event::Landed { query: answered, scope: answered_scope, rows: Ok((coverage, rows)) },
            ) if answered == query && answered_scope == scope => {
                *self = State::Answered { query, scope, rows: Arc::from(rows), coverage };
                None
            }
            (
                State::Answered { query, scope, coverage: Coverage::Partial, .. },
                Event::Landed { query: answered, scope: answered_scope, rows: Err(_) },
            ) if answered == query && answered_scope == scope => {
                *self = State::Off { query, scope };
                None
            }
            (
                State::Asking { query, scope, shown },
                Event::Landed { query: answered, scope: answered_scope, rows: Err(why) },
            ) if answered == query && answered_scope == scope => {
                // Said once, when it turns off, not on every question.
                if !matches!(shown, Last::Off) {
                    opencode_kernel::diag_eprintln!("opencode-rune: message text isn't searched: {why}");
                }
                *self = State::Off { query, scope };
                None
            }
            (state, Event::Landed { .. }) => {
                *self = state;
                None
            }
        }
    }

    pub(super) fn shown(&self) -> Shown {
        match self {
            State::Idle => Shown::Nothing,
            State::Asking { shown: Last::Nothing, .. } => Shown::Nothing,
            State::Asking { shown: Last::Rows(rows, _), .. } | State::Answered { rows, .. } => Shown::Rows(rows.clone()),
            State::Asking { shown: Last::Off, .. } | State::Off { .. } => Shown::Off,
        }
    }
}
