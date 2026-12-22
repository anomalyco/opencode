//! A reading place coming back as its session opens again (`jump::Ends::reopen`): after a
//! relaunch, from the list, from another tab. The timeline holds its loading look until its
//! transcript has the place's row, then lands the place in that commit, so the place is the first
//! thing it draws and nothing moves after it. A session read at its end has no place: it opens on
//! its end and follows it.
//!
//! - `Idle`: no place is coming.
//! - `Due`: the place waits for its timeline; no poll has found its row missing yet.
//! - `Waiting`: a poll found the row missing at `since`. Older pages are read on up to it, a page
//!   at a time; each page that comes without it waits again from the next poll ([`Event::Page`]).
//!   One that hasn't come [`WAIT`] after the last page is given up: the timeline shows its end.
//!
//! Desktop keeps a detached timeline only while the app runs (`session/timeline/cache.ts`) and
//! has no machine for a place that outlives it.

/// How long a place waits for its row after the last page that came without it, in seconds.
pub const PAGE_WAIT: f64 = 1.5;

/// Hard unresettable total cap on how long a returning place holds its loading mask, in seconds.
pub const WAIT: f64 = 3.0;

/// Whether a place is coming back, and which.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Returning {
    #[default]
    Idle,
    /// Session `session`'s row `row`, `at` below the viewport's top.
    Due { session: String, row: String, at: f32, started: Option<f64> },
    Waiting { session: String, row: String, at: f32, since: f64, started: f64 },
}

#[derive(Clone, Copy, Debug)]
pub enum Event<'a> {
    /// Session `session` opens again, read up from its end at `place` (`None`: at its end).
    Reopen { session: &'a str, place: Option<(&'a str, f32)> },
    /// Session `session`'s transcript has the place's row.
    Here { session: &'a str },
    /// A poll at `now` found session `session`'s row missing.
    Missing { session: &'a str, now: f64 },
    /// A page came for session `session` without the row.
    Page { session: &'a str },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Put the row `at` below the viewport's top in this commit.
    Land { row: String, at: f32 },
    /// Read the page above what's loaded, and wake at the active deadline if it does not arrive.
    ReadOn,
    /// The row never came: the session's timeline shows its end and follows it.
    GiveUp,
}

#[inline]
fn waiting_deadline(since: f64, started: f64) -> Option<f64> {
    if !since.is_finite() || !started.is_finite() {
        return None;
    }
    let due = (since + PAGE_WAIT).min(started + WAIT);
    due.is_finite().then_some(due)
}

#[inline]
fn active_deadline(now: f64, since: f64, started: f64) -> Option<f64> {
    let due = waiting_deadline(since, started)?;
    (now.is_finite() && now < due).then_some(due)
}

impl Returning {
    /// The session whose place is coming, and its row.
    pub fn due(&self) -> Option<(&str, &str)> {
        match self {
            Returning::Idle => None,
            Returning::Due { session, row, .. } | Returning::Waiting { session, row, .. } => Some((session, row)),
        }
    }

    /// Exact finite give-up deadline `(since + PAGE_WAIT).min(started + WAIT)` in seconds when
    /// [`Returning::Waiting`], or `None` when `Idle`, `Due`, or holding non-finite timestamps.
    pub fn deadline(&self) -> Option<f64> {
        match self {
            Returning::Waiting { since, started, .. } => waiting_deadline(*since, *started),
            Returning::Idle | Returning::Due { .. } => None,
        }
    }

    /// Read-only probe for [`Event::Missing`] at `now`: returns `Some(Some(deadline))` when
    /// already [`Returning::Waiting`] for `session` strictly before its finite give-up `deadline`,
    /// `Some(None)` when no place is pending for `session` (no transition), and `None` when
    /// [`step`] must mutate `self` (`Due` or expired/non-finite `Waiting`).
    pub fn peek_wait(&self, session: &str, now: f64) -> Option<Option<f64>> {
        match self {
            Returning::Waiting { session: due, since, started, .. } if due.as_str() == session => {
                active_deadline(now, *since, *started).map(Some)
            }
            Returning::Due { session: due, .. } if due.as_str() == session => None,
            Returning::Idle | Returning::Due { .. } | Returning::Waiting { .. } => Some(None),
        }
    }
}

/// One transition. An event for a session whose place isn't the one coming changes nothing.
pub fn step(state: &mut Returning, event: Event) -> Option<Effect> {
    let ours = |s: &str| state.due().is_some_and(|(due, _)| due == s);
    match event {
        Event::Reopen { session, place } => {
            *state = match place {
                Some((row, at)) => Returning::Due {
                    session: session.to_owned(),
                    row: row.to_owned(),
                    at,
                    started: None,
                },
                None => Returning::Idle,
            };
            None
        }
        Event::Here { session } if ours(session) => match std::mem::take(state) {
            Returning::Due { row, at, .. } | Returning::Waiting { row, at, .. } => Some(Effect::Land { row, at }),
            Returning::Idle => None,
        },
        Event::Missing { session, now } if ours(session) => match std::mem::take(state) {
            Returning::Due { session, row, at, started } => {
                let started = started.unwrap_or(now);
                if active_deadline(now, now, started).is_some() {
                    *state = Returning::Waiting { session, row, at, since: now, started };
                    Some(Effect::ReadOn)
                } else {
                    Some(Effect::GiveUp)
                }
            }
            Returning::Waiting { since, started, .. }
                if active_deadline(now, since, started).is_none() =>
            {
                Some(Effect::GiveUp)
            }
            waiting => {
                *state = waiting;
                Some(Effect::ReadOn)
            }
        },
        Event::Page { session } if ours(session) => {
            if let Returning::Waiting { session, row, at, started, .. } = state {
                *state = Returning::Due {
                    session: std::mem::take(session),
                    row: std::mem::take(row),
                    at: *at,
                    started: Some(*started),
                };
            }
            None
        }
        _ => None,
    }
}
