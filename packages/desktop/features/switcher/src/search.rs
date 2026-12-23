//! One remote source of the palette, as Desktop's search machines run them
//! (`shell/commands/search-machine.ts`): the server's sessions and the folder's files each settle
//! on their own, so a slow or failing one never holds back or hides the other. A typed session
//! search first waits for a pause (`SessionSourceState`'s `debouncing`, 150 ms); every request
//! names its attempt, an answer for another attempt changes nothing, and one that takes longer
//! than 10 s fails (`PALETTE_SEARCH_TIMEOUT_MS`), so the palette never says Loading forever.

use rune::machine::{Attempt, Effects, Seq};

/// `PALETTE_SESSION_DEBOUNCE_MS`.
pub(crate) const DEBOUNCE: f64 = 0.100;
/// `PALETTE_SEARCH_TIMEOUT_MS`.
pub(crate) const TIMEOUT: f64 = 10.0;

/// A source's last answer and the query it answered (`PaletteSearchSettled`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settled<T> {
    pub query: String,
    pub items: Vec<T>,
}

impl<T> Default for Settled<T> {
    fn default() -> Self {
        Settled { query: String::new(), items: Vec::new() }
    }
}

/// `PaletteSourceState`, with the session source's debounce (`SessionSourceState`) folded in.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Source<T> {
    /// Opened, no query seen yet (`uninitialized`): the first one is always new.
    #[default]
    Unasked,
    /// Nothing to ask for this query: it's answered, or it's one the source never asks about.
    Ready { query: String, settled: Settled<T> },
    /// A typed query waiting for the pause before it's sent.
    Debouncing { attempt: Attempt, query: String, due: f64, settled: Settled<T> },
    /// Sent; `due` is when it counts as failed.
    Loading { attempt: Attempt, query: String, due: f64, settled: Settled<T> },
    /// The current query's request failed or timed out.
    Failed { query: String, settled: Settled<T> },
}

pub(crate) enum Event<T> {
    /// The query is now `query`: `ask` is whether the source asks the server about it, `wait`
    /// whether a pause comes first.
    Query { query: String, ask: bool, wait: bool, now: f64 },
    /// `poll` at `now`: a debounce or timeout that came due.
    Tick { now: f64 },
    Answered { attempt: Attempt, items: Vec<T> },
    Failed { attempt: Attempt },
}

#[derive(Debug, PartialEq)]
pub(crate) enum Effect {
    WakeAt(f64),
    /// Ask the server for `query`; its answer carries `attempt`.
    Fetch { attempt: Attempt, query: String },
    /// Drop the request in flight.
    Cancel,
}

impl<T> Source<T> {
    /// The query the source is on.
    pub fn query(&self) -> Option<&str> {
        match self {
            Source::Unasked => None,
            Source::Ready { query, .. } | Source::Debouncing { query, .. } | Source::Loading { query, .. } | Source::Failed { query, .. } => Some(query),
        }
    }

    /// The last answer, for whichever query it was.
    pub fn settled(&self) -> Option<&Settled<T>> {
        match self {
            Source::Unasked => None,
            Source::Ready { settled, .. } | Source::Debouncing { settled, .. } | Source::Loading { settled, .. } | Source::Failed { settled, .. } => Some(settled),
        }
    }

    /// Which state it's in, and for which attempt: what a poll compares to see it move.
    pub fn status(&self) -> (std::mem::Discriminant<Self>, Option<Attempt>) {
        let attempt = match self {
            Source::Debouncing { attempt, .. } | Source::Loading { attempt, .. } => Some(*attempt),
            _ => None,
        };
        (std::mem::discriminant(self), attempt)
    }

    /// The attempt in flight.
    pub fn loading_attempt(&self) -> Option<Attempt> {
        match self {
            Source::Loading { attempt, .. } => Some(*attempt),
            _ => None,
        }
    }

    /// When a pending debounce or timeout comes due, if one is armed.
    pub fn next_due(&self) -> Option<f64> {
        match self {
            Source::Debouncing { due, .. } | Source::Loading { due, .. } => Some(*due),
            Source::Unasked | Source::Ready { .. } | Source::Failed { .. } => None,
        }
    }

    /// Still answering the current query (`selectPaletteSearchLoading`).
    pub fn loading(&self) -> bool {
        matches!(self, Source::Debouncing { .. } | Source::Loading { .. })
    }

    /// The current query failed (`selectPaletteSearchFailed`).
    pub fn failed(&self) -> bool {
        matches!(self, Source::Failed { .. })
    }

    fn take_settled(&mut self) -> Settled<T> {
        match self {
            Source::Unasked => Settled::default(),
            Source::Ready { settled, .. } | Source::Debouncing { settled, .. } | Source::Loading { settled, .. } | Source::Failed { settled, .. } => std::mem::take(settled),
        }
    }
}

enum SourceHead<'a> {
    Unasked,
    Idle(&'a mut String),
    Debouncing { attempt: Attempt, due: f64, query: &'a mut String },
    Loading { attempt: Attempt, due: f64, query: &'a mut String },
}

enum RawEvent {
    Query { query: String, ask: bool, wait: bool, now: f64 },
    Tick { now: f64 },
    Answered { attempt: Attempt },
    Failed { attempt: Attempt },
}

enum NextKind {
    Ready,
    Debouncing { attempt: Attempt, due: f64 },
    Loading { attempt: Attempt, due: f64 },
    Failed,
}

struct NextSource {
    kind: NextKind,
    query: String,
    settled_query: Option<String>,
}

#[inline(never)]
fn step_raw(seq: &mut Seq, head: SourceHead<'_>, event: RawEvent) -> (Option<NextSource>, Effects<Effect>) {
    let busy = matches!(head, SourceHead::Debouncing { .. } | SourceHead::Loading { .. });
    match event {
        RawEvent::Query { query, ask, wait, now } => {
            let current = match &head {
                SourceHead::Unasked => None,
                SourceHead::Idle(q)
                | SourceHead::Debouncing { query: q, .. }
                | SourceHead::Loading { query: q, .. } => Some(q.as_str()),
            };
            if current == Some(query.as_str()) {
                return (None, Effects::none());
            }
            let cancel = busy.then_some(Effect::Cancel);
            if !ask {
                let next = NextSource { kind: NextKind::Ready, query, settled_query: None };
                return (Some(next), cancel.map_or_else(Effects::none, Effects::one));
            }
            let attempt = seq.next();
            if wait {
                let due = now + DEBOUNCE;
                let wake = Effect::WakeAt(due);
                let fx = match cancel {
                    Some(c) => Effects::two(c, wake),
                    None => Effects::one(wake),
                };
                return (Some(NextSource { kind: NextKind::Debouncing { attempt, due }, query, settled_query: None }), fx);
            }
            let due = now + TIMEOUT;
            let fetch = Effect::Fetch { attempt, query: query.clone() };
            let fx = match cancel {
                Some(c) => Effects::Many(vec![c, fetch, Effect::WakeAt(due)]),
                None => Effects::two(fetch, Effect::WakeAt(due)),
            };
            (Some(NextSource { kind: NextKind::Loading { attempt, due }, query, settled_query: None }), fx)
        }
        RawEvent::Tick { now } => match head {
            SourceHead::Debouncing { attempt, due, query } if now + 1e-9 >= due => {
                let query = std::mem::take(query);
                let due = now + TIMEOUT;
                let next_query = query.clone();
                let next = NextSource { kind: NextKind::Loading { attempt, due }, query: next_query, settled_query: None };
                (Some(next), Effects::two(Effect::Fetch { attempt, query }, Effect::WakeAt(due)))
            }
            SourceHead::Loading { due, query, .. } if now + 1e-9 >= due => {
                let query = std::mem::take(query);
                let settled_query = Some(query.clone());
                (Some(NextSource { kind: NextKind::Failed, query, settled_query }), Effects::one(Effect::Cancel))
            }
            _ => (None, Effects::none()),
        },
        RawEvent::Answered { attempt } => match head {
            SourceHead::Loading { attempt: a, query, .. } if a == attempt => {
                let query = std::mem::take(query);
                let settled_query = Some(query.clone());
                (Some(NextSource { kind: NextKind::Ready, query, settled_query }), Effects::none())
            }
            _ => (None, Effects::none()),
        },
        RawEvent::Failed { attempt } => match head {
            SourceHead::Loading { attempt: a, query, .. } if a == attempt => {
                let query = std::mem::take(query);
                let settled_query = Some(query.clone());
                (Some(NextSource { kind: NextKind::Failed, query, settled_query }), Effects::none())
            }
            _ => (None, Effects::none()),
        },
    }
}

pub(crate) fn step<T>(seq: &mut Seq, source: &mut Source<T>, event: Event<T>) -> Effects<Effect> {
    let (raw_event, items) = match event {
        Event::Query { query, ask, wait, now } => (RawEvent::Query { query, ask, wait, now }, Vec::new()),
        Event::Tick { now } => (RawEvent::Tick { now }, Vec::new()),
        Event::Answered { attempt, items } => (RawEvent::Answered { attempt }, items),
        Event::Failed { attempt } => (RawEvent::Failed { attempt }, Vec::new()),
    };
    let head = match source {
        Source::Unasked => SourceHead::Unasked,
        Source::Ready { query, .. } | Source::Failed { query, .. } => SourceHead::Idle(query),
        Source::Debouncing { attempt, query, due, .. } => SourceHead::Debouncing { attempt: *attempt, due: *due, query },
        Source::Loading { attempt, query, due, .. } => SourceHead::Loading { attempt: *attempt, due: *due, query },
    };
    let (next, effects) = step_raw(seq, head, raw_event);
    if let Some(next) = next {
        let settled = match next.settled_query {
            Some(query) => Settled { query, items },
            None => source.take_settled(),
        };
        *source = match next.kind {
            NextKind::Ready => Source::Ready { query: next.query, settled },
            NextKind::Debouncing { attempt, due } => Source::Debouncing { attempt, query: next.query, due, settled },
            NextKind::Loading { attempt, due } => Source::Loading { attempt, query: next.query, due, settled },
            NextKind::Failed => Source::Failed { query: next.query, settled },
        };
    }
    effects
}

impl<T> Source<T> {
    pub(crate) fn estimated_bytes(&self, item_bytes: fn(&T) -> usize) -> usize {
        let (query, settled) = match self {
            Self::Unasked => return 0,
            Self::Ready { query, settled }
            | Self::Debouncing { query, settled, .. }
            | Self::Loading { query, settled, .. }
            | Self::Failed { query, settled } => (query, settled),
        };
        let mut total = query
            .capacity()
            .saturating_add(settled.query.capacity())
            .saturating_add(settled.items.capacity().saturating_mul(size_of::<T>()));
        for item in &settled.items {
            total = total.saturating_add(item_bytes(item));
        }
        total
    }
}
