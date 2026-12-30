//! Find's explicit state machine: Desktop's `TimelineSearchState`
//! (`session/timeline/search-machine.ts:30-33`).

use std::hash::DefaultHasher;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::machine::Effects;

use crate::preview::{self, Preview, PreviewEffect, PreviewEvent};
use crate::transcript_index::{Index, Results, Source};

/// Delay (s) between deferred empty-query open warmup checks while `view_runs()` has not advanced.
pub(crate) const OPEN_DEFER_DELAY: f64 = 0.016;
/// Maximum wait (s) before flushing a deferred open warmup if `view_runs()` never advances.
pub(crate) const OPEN_DEFER_MAX_WAIT: f64 = 0.05;

static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

/// Match state: none, waiting for the index, provisional on-screen hits, or complete.
#[derive(Default)]
pub(crate) enum Answer {
    #[default] None,
    Waiting { query: String },
    Partial { query: String, results: Arc<Results> },
    Complete { query: String, shape: u64, results: Arc<Results> },
}

/// Transcript copy cache key: `(source_id, session, version << 3 | flags, shown)`.
pub(crate) type CopyKey = (u64, String, u64, usize);
pub(crate) struct CopyHashes { pub(crate) hash: DefaultHasher, pub(crate) extras_gen: u64, pub(crate) fp: Option<DefaultHasher> }

/// Incremental copy of the open transcript's searchable rows.
#[derive(Default)]
pub(crate) enum Copying {
    #[default] Idle,
    Running {
        source_id: u64, session: String, flags: u8, structural_rev: u64,
        first_id: Option<String>, last_copied_id: Option<String>, last_prompt: Option<u32>,
        next: Source, done: usize, hashes: Box<CopyHashes>,
    },
    Done(Source),
}

/// Background index/match worker phases (keys never restart an in-flight build for the same shape).
#[derive(Default, PartialEq)]
pub(crate) enum Indexing { #[default] Idle, Running { shape: u64 } }
#[derive(Default, PartialEq)]
pub(crate) enum Matching { #[default] Idle, Running { shape: u64, query: String } }

/// Explicit opening-frame deferral state for empty-query `Find` opens.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum OpenWarmup {
    Pending { view_run: u64 },
    Armed { view_run: u64, due: f64, wake_at: f64 },
    NeedsPrepare,
    #[default] Ready,
}

impl OpenWarmup {
    #[inline]
    pub(crate) fn is_deferred(self) -> bool { matches!(self, Self::Pending { .. } | Self::Armed { .. }) }

    pub(crate) fn cancel_to(&mut self, next: Self, effects: &mut Effects<Effect>) {
        if self.is_deferred() { effects.push(Effect::Wake(WakeEffect::CancelOpenDefer)); }
        *self = next;
    }

    /// Advances a deferred warmup on `poll`; returns `(still_deferred, wake_effect)`.
    pub(crate) fn poll(&mut self, view_run: u64, now: f64, paused: bool) -> (bool, Option<WakeEffect>) {
        let (opened, due, wake_at) = match *self {
            Self::Ready | Self::NeedsPrepare => return (false, None),
            Self::Pending { .. } | Self::Armed { .. } if paused => {
                *self = Self::NeedsPrepare;
                return (true, Some(WakeEffect::CancelOpenDefer));
            }
            Self::Pending { view_run: opened } => (opened, now + OPEN_DEFER_MAX_WAIT, None),
            Self::Armed { view_run: opened, due, wake_at } => (opened, due, Some(wake_at)),
        };
        if view_run != opened || !now.is_finite() || !due.is_finite() || now + 1e-9 >= due {
            *self = Self::NeedsPrepare;
            return (false, Some(WakeEffect::CancelOpenDefer));
        }
        if wake_at.is_some_and(|w| now + 1e-9 < w) { return (true, None); }
        let next_wake = (now + OPEN_DEFER_DELAY).min(due);
        *self = Self::Armed { view_run: opened, due, wake_at: next_wake };
        (true, Some(WakeEffect::ArmOpenDeferAt(next_wake)))
    }
}

/// Whether `FIND_COPY_WAKE_KEY` has an armed next-frame continuation wake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CopyWake { #[default] Idle, Armed }

/// Keyed timer wake/cancel effects for deferred empty-query open warmup and copy slicing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WakeEffect { ArmOpenDeferNow, ArmOpenDeferAt(f64), CancelOpenDefer, ArmCopyNow, CancelCopy }

/// Explicit anchoring state for an open Find session (replaces `Target` + `reveal_on_land`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Anchor {
    #[default]
    Settled,
    /// Typed/refined query waiting for `Answer::Complete` before probing viewport geometry.
    /// Hold arrow moves until we know the global count and starting occurrence.
    Query(i32),
    /// Post-layout highlight probe `ticket` in flight for `Answer::Complete`.
    Probing { ticket: u64, steps: i32 },
    /// Off-screen match chosen by probe; committed on next frame's post-input poll.
    PendingReveal,
    /// Pre-input poll deferred `PendingReveal` until same-frame input handlers finish.
    RevealAfterInput,
    /// Opened from search results targeting `message`.
    Message(String),
}

impl Anchor {
    fn steps(&self) -> i32 {
        match *self {
            Self::Query(steps) | Self::Probing { steps, .. } => steps,
            _ => 0,
        }
    }
}

/// Pipeline state owned by an open Find session; dropped structurally when Find closes.
pub struct OpenFind {
    pub source_id: u64,
    pub session: String,
    pub active: usize,
    /// The open session's transcript as last checked, and its shape.
    pub(crate) checked: Option<(CopyKey, u64)>,
    pub(crate) copying: Copying,
    /// Its rows, copied when its shape changes while Find is open, and their index.
    pub(crate) source: Option<Arc<Source>>,
    pub(crate) index: Option<Arc<Index>>,
    pub(crate) answer: Answer,
    pub(crate) indexing: Indexing,
    pub(crate) matching: Matching,
    pub anchor: Anchor,
    pub(crate) preview: Preview,
    pub(crate) warmup: OpenWarmup,
    pub(crate) copy_wake: CopyWake,
}

impl OpenFind {
    pub(crate) fn new(source_id: u64, session: String) -> Self {
        Self {
            source_id,
            session,
            active: 0,
            checked: None,
            copying: Copying::Idle,
            source: None,
            index: None,
            answer: Answer::None,
            indexing: Indexing::Idle,
            matching: Matching::Idle,
            anchor: Anchor::Settled,
            preview: Preview::Closed,
            warmup: OpenWarmup::NeedsPrepare,
            copy_wake: CopyWake::Idle,
        }
    }
}

/// Find's state: Desktop's `TimelineSearchState` (`session/timeline/search-machine.ts:30-33`).
/// Its query is the bar's field (`input`), and its open variant owns the incremental indexing and
/// matching pipeline so closing drops it structurally; `seeking` has no counterpart, as Rune
/// scrolls to a row that isn't built yet in the frame it asks.
#[derive(Default)]
pub enum State {
    #[default]
    Closed,
    /// Open on a session's matches, owning its search pipeline until closed.
    Open(Box<OpenFind>),
}

/// `TimelineSearchEvent`, less the seek's.
#[derive(Clone, Debug, PartialEq)]
pub enum Event<'a> {
    /// `open`: Find opens on `session`, or focuses and selects its query when it is open.
    Open { source_id: u64, session: &'a str },
    Close,
    /// `query.changed`: typed/refined query (`empty` clears without scrolling).
    QueryChanged { empty: bool },
    ClearTarget,
    TargetMessage { message: &'a str },
    /// `move`: the lit match steps by `delta` of `count`, wrapping.
    Move { delta: i32, count: usize },
    /// Explicitly commits match `index` from the match preview UI (`defer` waits for reindex).
    JumpTo { index: usize, count: usize, defer: bool },
    /// `session.changed`: another session's timeline shows; Find stays open on its matches.
    SessionChanged { source_id: u64, session: &'a str },
    /// `matches.synced`: the matches changed; `kept` is where the lit one is among them now.
    MatchesSynced { kept: Option<usize> },
    StartProbe { preselect: usize },
    DeferViewport { ticket: Option<u64> },
    AnchorResolved { ticket: u64, active: usize, scroll: bool },
    DeferReveal,
    CommitReveal,
    AnchorSettled { active: usize, scroll: bool },
    /// `disposed`: no session's timeline shows (Home), so Find closes.
    Left,
}

#[allow(dead_code)]
struct RetiredPipeline {
    copying: Copying,
    source: Option<Arc<Source>>,
    index: Option<Arc<Index>>,
    answer: Answer,
}

/// Superseded session pipeline data to drop off-thread via [`crate::retire`].
pub struct RetiredAnswer(#[allow(dead_code)] Box<RetiredPipeline>);

pub enum Effect {
    FocusInput,
    BlurInput,
    /// Bring the lit match into view.
    Reveal,
    /// Request a same-frame post-input follow-up poll before committing a deferred reveal.
    RequestPoll,
    /// Cancel workers, clear input, and drop the closed pipeline off-thread.
    Release(Box<OpenFind>),
    /// Drop superseded session pipeline data off-thread.
    RetireAnswer(RetiredAnswer),
    /// Run a timer wake/cancel effect emitted by the match preview state machine.
    Preview(PreviewEffect),
    /// Run a keyed wake/cancel effect for Find's deferred open warmup or copy slice continuation.
    Wake(WakeEffect),
}

impl State {
    /// `transitionTimelineSearch`: pure transition over [`State`].
    pub fn step(&mut self, event: Event<'_>) -> Effects<Effect> {
        transition(self, event)
    }
}

fn push_preview(open: &mut OpenFind, event: PreviewEvent, effects: &mut Effects<Effect>) {
    for effect in preview::step(&mut open.preview, event) {
        effects.push(Effect::Preview(effect));
    }
}

fn cancel_wakes(open: &mut OpenFind, next_warmup: OpenWarmup, effects: &mut Effects<Effect>) {
    open.warmup.cancel_to(next_warmup, effects);
    if open.copy_wake == CopyWake::Armed {
        open.copy_wake = CopyWake::Idle;
        effects.push(Effect::Wake(WakeEffect::CancelCopy));
    }
}

fn reset_for_session(open: &mut OpenFind, source_id: u64, next: &str, effects: &mut Effects<Effect>) {
    if (open.source_id, open.session.as_str()) == (source_id, next) {
        return;
    }
    open.source_id = source_id;
    next.clone_into(&mut open.session);
    open.active = 0;
    open.checked = None;
    open.anchor = Anchor::Settled;
    open.indexing = Indexing::Idle;
    open.matching = Matching::Idle;
    cancel_wakes(open, OpenWarmup::NeedsPrepare, effects);
    push_preview(open, PreviewEvent::Close, effects);
    let copying = std::mem::take(&mut open.copying);
    let source = std::mem::take(&mut open.source);
    let index = std::mem::take(&mut open.index);
    let answer = std::mem::take(&mut open.answer);
    if !matches!(copying, Copying::Idle)
        || source.is_some()
        || index.is_some()
        || !matches!(answer, Answer::None)
    {
        effects.push(Effect::RetireAnswer(RetiredAnswer(Box::new(RetiredPipeline {
            copying,
            source,
            index,
            answer,
        }))));
    }
}

/// `transitionTimelineSearch`.
pub fn transition(state: &mut State, event: Event<'_>) -> Effects<Effect> {
    match (&mut *state, event) {
        (State::Closed, Event::Open { source_id, session }) => {
            *state = State::Open(Box::new(OpenFind::new(source_id, session.to_owned())));
            Effects::one(Effect::FocusInput)
        }
        (State::Closed, _) => Effects::none(),
        // Already open: focus and select its query again, dropping stale state if the session changed.
        (State::Open(open), Event::Open { source_id, session }) => {
            let mut effects = Effects::one(Effect::FocusInput);
            reset_for_session(open, source_id, session, &mut effects);
            effects
        }
        (State::Open(_), ev @ (Event::Close | Event::Left)) => {
            let State::Open(mut open) = std::mem::replace(state, State::Closed) else { unreachable!() };
            let mut effects = Effects::none();
            cancel_wakes(&mut open, OpenWarmup::Ready, &mut effects);
            push_preview(&mut open, PreviewEvent::Close, &mut effects);
            effects.push(Effect::Release(open));
            if matches!(ev, Event::Close) { effects.push(Effect::BlurInput); }
            effects
        }
        (State::Open(open), Event::QueryChanged { empty }) => {
            let mut effects = Effects::none();
            if empty {
                open.active = 0;
                open.anchor = Anchor::Settled;
                push_preview(open, PreviewEvent::Close, &mut effects);
            } else {
                if open.warmup.is_deferred() { open.warmup.cancel_to(OpenWarmup::NeedsPrepare, &mut effects); }
                open.anchor = Anchor::Query(0);
            }
            effects
        }
        (State::Open(open), Event::ClearTarget) => {
            if matches!(open.anchor, Anchor::Message(_)) {
                open.anchor = Anchor::Settled;
            }
            Effects::none()
        }
        (State::Open(open), Event::TargetMessage { message }) => {
            let mut effects = Effects::none();
            if open.warmup.is_deferred() { open.warmup.cancel_to(OpenWarmup::NeedsPrepare, &mut effects); }
            open.active = 0;
            open.anchor = Anchor::Message(message.to_owned());
            effects
        }
        (State::Open(open), Event::Move { delta, count }) => {
            // Provisional matches include only mounted rows. Never wrap within that subset.
            match &mut open.anchor {
                Anchor::Query(steps) | Anchor::Probing { steps, .. } => {
                    *steps = steps.saturating_add(delta);
                    return Effects::none();
                }
                _ if !matches!(open.answer, Answer::Complete { .. }) => return Effects::none(),
                _ => {}
            }
            if delta == 0 || count == 0 {
                return Effects::none();
            }
            open.active = (open.active as i64 + i64::from(delta)).rem_euclid(count as i64) as usize;
            open.anchor = Anchor::Settled;
            let mut effects = Effects::one(Effect::Reveal);
            let event = PreviewEvent::Sync { index: open.active, total: count };
            push_preview(open, event, &mut effects);
            effects
        }
        (State::Open(open), Event::JumpTo { index, count, defer }) => {
            let mut effects = Effects::none();
            push_preview(open, PreviewEvent::Close, &mut effects);
            if count == 0 || !matches!(open.answer, Answer::Complete { .. }) {
                return effects;
            }
            open.active = index.min(count - 1);
            open.anchor = if defer { Anchor::PendingReveal } else { Anchor::Settled };
            if !defer {
                effects.push(Effect::Reveal);
            }
            effects
        }
        (State::Open(open), Event::SessionChanged { source_id, session: next }) => {
            let mut effects = Effects::none();
            reset_for_session(open, source_id, next, &mut effects);
            effects
        }
        // The lit match keeps its place by identity, so a list that shrinks and grows again
        // never brings an old index back.
        (State::Open(open), Event::MatchesSynced { kept }) => {
            open.active = kept.unwrap_or(0);
            if kept.is_none() && matches!(open.anchor, Anchor::PendingReveal | Anchor::RevealAfterInput) {
                open.anchor = Anchor::Query(0);
            }
            Effects::none()
        }
        (State::Open(open), Event::StartProbe { preselect }) => {
            open.active = preselect;
            open.anchor = Anchor::Probing {
                ticket: NEXT_TICKET.fetch_add(1, Ordering::Relaxed),
                steps: open.anchor.steps(),
            };
            Effects::none()
        }
        (State::Open(open), Event::DeferViewport { ticket }) => {
            let matches_pending = ticket.map_or(
                matches!(open.anchor, Anchor::Probing { .. } | Anchor::PendingReveal | Anchor::RevealAfterInput),
                |t| matches!(open.anchor, Anchor::Probing { ticket, .. } if ticket == t),
            );
            if matches_pending {
                open.anchor = Anchor::Query(open.anchor.steps());
            }
            Effects::none()
        }
        (State::Open(open), Event::AnchorResolved { ticket, active, scroll }) => {
            if !matches!(open.anchor, Anchor::Probing { ticket: id, .. } if id == ticket) {
                return Effects::none();
            }
            let steps = open.anchor.steps();
            let Answer::Complete { results, .. } = &open.answer else { return Effects::none() };
            if results.total == 0 {
                open.anchor = Anchor::Settled;
                return Effects::none();
            }
            let prev_active = open.active;
            let total = results.total;
            open.active = (active as i64 + i64::from(steps)).rem_euclid(total as i64) as usize;
            open.anchor = if scroll || steps != 0 { Anchor::PendingReveal } else { Anchor::Settled };
            let mut effects = Effects::none();
            if open.preview.index() == Some(prev_active) {
                let event = PreviewEvent::Sync { index: open.active, total };
                push_preview(open, event, &mut effects);
            }
            effects
        }
        (State::Open(open), Event::DeferReveal) => {
            if matches!(open.anchor, Anchor::PendingReveal) {
                open.anchor = Anchor::RevealAfterInput;
                return Effects::one(Effect::RequestPoll);
            }
            Effects::none()
        }
        (State::Open(open), Event::CommitReveal) => {
            if matches!(open.anchor, Anchor::PendingReveal | Anchor::RevealAfterInput) {
                open.anchor = Anchor::Settled;
                return Effects::one(Effect::Reveal);
            }
            Effects::none()
        }
        (State::Open(open), Event::AnchorSettled { active, scroll }) => {
            open.active = active;
            open.anchor = Anchor::Settled;
            if scroll { Effects::one(Effect::Reveal) } else { Effects::none() }
        }
    }
}
