//! Data types for the per-session prompt queue state machine (`queue-machine.ts`).

use opencode_kit::client::PathAttachment;
use opencode_kit::model::{Attachment, Delivery, PromptComment};
use opencode_kit::wire_error::WireError;
use rune::machine::Attempt;

pub use super::super::edit::{Draft, Edit};
pub use super::super::view::Row;

/// `QUEUE_MUTATION_TIMEOUT_MS`: bounds every change, a steer or removal too, so a reply that
/// never comes can't hold the queue changing for good.
pub const MUTATION_TIMEOUT_SECS: f64 = 60.0;
/// How long a confirmed row stays hidden waiting for the server's event (`queue.ts:181`).
pub const GONE_SECS: f64 = 30.0;
/// How long an undo whose cancel failed waits for the server to say it cancelled the prompt.
pub const UNDO_DOUBT_SECS: f64 = 60.0;

/// Preimage and inbox mutation revision recorded strictly after an attempt's optimistic write is
/// admitted, so failure or timeout restores only that attempt's still-current pose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmittedPose {
    Delivery {
        id: String,
        previous: Delivery,
        mutation_rev: u64,
        revert_steer: bool,
    },
    InsertedSteerEdit {
        moved_id: String,
        mutation_rev: u64,
    },
}

/// An edit confirmed from the composer (`EditOperation`). `moved` maps each inbox id the edit
/// replaces to the id admitted in its place: the original's and, for a queued edit, the prompts
/// after it, re-admitted to keep their order.
#[derive(Clone, Debug, PartialEq)]
pub struct EditOp {
    pub original: String,
    /// Minted replacement inbox id for `original`, fixed once at confirm time.
    pub moved_id: String,
    pub delivery: Delivery,
    /// The composer's content, which a failure hands back.
    pub prompt: Draft,
    /// The replacement's admission, as the server takes it.
    pub admission: serde_json::Value,
    pub text: String,
    pub files: usize,
    pub moved: Vec<(String, String)>,
    /// The server admitted every replacement, so a later failure keeps the edit.
    pub admitted: bool,
}

/// How a queued-prompt reorder chooses the new order.
#[derive(Clone, Debug, PartialEq)]
pub enum ReorderKind {
    /// Drag-to-reorder: explicit full ID order.
    Exact(Vec<String>),
    /// Queue-first (`Alt+Enter`, `#63109`): move `id` ahead of queued prompts, or immediately after
    /// the last still-queued item in `after` when an offline drain queued multiple queue-first
    /// prompts in order.
    First { id: String, after: Vec<String> },
}

/// Words and attachments of a queued prompt returning to the composer via [`Operation::Undo`].
#[derive(Clone, Debug, PartialEq)]
pub struct UndoPayload {
    pub text: String,
    pub pills: Vec<(std::ops::Range<usize>, String)>,
    pub files: Vec<Attachment>,
    pub paths: Vec<PathAttachment>,
    pub quotes: Vec<PromptComment>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Operation {
    /// A queued prompt steers now (Send once the turn stopped).
    Steer { id: String },
    /// A queued prompt goes.
    Remove { id: String },
    /// A queued prompt comes back to the composer, after what's typed there.
    Undo { id: String, payload: Box<UndoPayload> },
    /// A pending steer moves to the queue (its menu's Move to queue).
    Requeue { id: String },
    /// A pending steer goes (its menu's Delete).
    Delete { id: String },
    Edit(Box<EditOp>),
    /// A waiting queue-first request (`first` in `queue-machine.ts`); activates into [`Self::Reorder`].
    First { id: String, after: Vec<String> },
    /// The queue rewritten in `kind`'s order. Its rows keep their keys and order until the whole
    /// rewrite settles, so admissions and cancellations can't grow or shrink the strip.
    Reorder { kind: ReorderKind, rows: Vec<Row>, moved: Vec<(String, String)> },
}

impl Operation {
    pub fn id(&self) -> &str {
        match self {
            Operation::Steer { id }
            | Operation::Remove { id }
            | Operation::Undo { id, .. }
            | Operation::Requeue { id }
            | Operation::Delete { id }
            | Operation::First { id, .. } => id,
            Operation::Edit(e) => &e.original,
            Operation::Reorder { .. } => "",
        }
    }

    /// Removals leave the strip immediately; steers hide only once active (or already admitted) so
    /// a steer waiting in `pending` stays visible in the strip until promoted onto the timeline.
    pub(super) fn hides(&self, active: bool) -> bool {
        match self {
            Operation::Remove { .. } => true,
            Operation::Steer { .. } => active,
            Operation::Edit(e) if e.delivery == Delivery::Steer => active || e.admitted,
            _ => false,
        }
    }

    /// Leaves the composer free, so a row can be edited while it runs (`isConcurrent`).
    pub(super) fn concurrent(&self) -> bool {
        !matches!(self, Operation::Undo { .. } | Operation::First { .. } | Operation::Reorder { .. })
    }

    pub(super) fn moved(&self) -> &[(String, String)] {
        match self {
            Operation::Edit(e) => &e.moved,
            Operation::Reorder { moved, .. } => moved,
            _ => &[],
        }
    }

    pub(super) fn remap(&mut self, moved: &[(String, String)]) {
        let map = |id: &mut String| {
            if let Some((_, next)) = moved.iter().find(|(o, _)| o == id) {
                id.clone_from(next);
            }
        };
        match self {
            Operation::Steer { id }
            | Operation::Remove { id }
            | Operation::Requeue { id }
            | Operation::Delete { id }
            | Operation::Undo { id, .. } => map(id),
            Operation::First { id, after } => {
                map(id);
                after.iter_mut().for_each(map);
            }
            Operation::Edit(e) => {
                map(&mut e.original);
                e.moved.iter_mut().for_each(|(o, _)| map(o));
            }
            Operation::Reorder { .. } => {}
        }
    }
}

/// The change in flight, with its attempt, any admitted optimistic preimage, and its timeout.
#[derive(Clone, Debug, PartialEq)]
pub struct Active {
    pub attempt: Attempt,
    pub operation: Operation,
    pub admitted_pose: Option<AdmittedPose>,
    pub(super) due: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    Editing { edit: Edit },
    Mutating { active: Active, pending: Vec<Operation> },
    /// `active` leaves the composer free ([`Operation::concurrent`]).
    EditingWhileMutating { edit: Edit, active: Active, pending: Vec<Operation> },
}

impl State {
    pub(super) fn into_parts(self) -> (Option<Edit>, Option<(Active, Vec<Operation>)>) {
        match self {
            Self::Idle => (None, None),
            Self::Editing { edit } => (Some(edit), None),
            Self::Mutating { active, pending } => (None, Some((active, pending))),
            Self::EditingWhileMutating { edit, active, pending } => (Some(edit), Some((active, pending))),
        }
    }

    pub(super) fn from_parts(edit: Option<Edit>, mutation: Option<(Active, Vec<Operation>)>) -> Self {
        match (edit, mutation) {
            (None, None) => Self::Idle,
            (Some(edit), None) => Self::Editing { edit },
            (None, Some((active, pending))) => Self::Mutating { active, pending },
            (Some(edit), Some((active, pending))) => Self::EditingWhileMutating { edit, active, pending },
        }
    }

    pub(super) fn parts(&self) -> (Option<&Edit>, Option<(&Active, &[Operation])>) {
        match self {
            Self::Idle => (None, None),
            Self::Editing { edit } => (Some(edit), None),
            Self::Mutating { active, pending } => (None, Some((active, pending))),
            Self::EditingWhileMutating { edit, active, pending } => (Some(edit), Some((active, pending))),
        }
    }

    pub(super) fn mutation_mut(&mut self) -> Option<(&mut Active, &mut Vec<Operation>)> {
        match self {
            Self::Mutating { active, pending } | Self::EditingWhileMutating { active, pending, .. } => Some((active, pending)),
            _ => None,
        }
    }
}

/// How far a timed-out change got (`QueueMutationStage`): `Committed`, a step it can't take back
/// is in flight, so it waits for that; `Settled`, the server holds the whole change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stage {
    #[default]
    Running,
    Committed,
    Settled,
}

/// A queued prompt an undo asked for, with its words.
#[derive(Clone, Debug, PartialEq)]
pub struct Undone {
    pub id: String,
    pub(super) text: String,
    pub(super) pills: Vec<(std::ops::Range<usize>, String)>,
    pub(super) files: Vec<Attachment>,
    pub(super) paths: Vec<PathAttachment>,
    pub(super) quotes: Vec<PromptComment>,
    pub(super) expiry: f64,
}

pub enum Event {
    /// The server's queued prompts, in order (`inbox.synced`); `delivered`: the doubted undo's
    /// prompt reached the transcript; `show`: a prompt the server just confirmed queued.
    Synced { ids: Vec<String>, delivered: bool, show: Option<String> },
    EditStart { id: String, reverted: bool, draft: Draft, loaded: Draft },
    EditPark { draft: Draft },
    EditResume { stash: Draft },
    EditCancel,
    /// `ids`: fresh ids, one per queued prompt, for the replacements an edit admits.
    EditConfirm { delivery: Delivery, reverted: bool, prompt: Draft, admission: serde_json::Value, ids: Vec<String>, now: f64 },
    ReorderRequested { ids: Vec<String>, reverted: bool, rows: Vec<Row>, now: f64 },
    /// Queue-first (`first.requested`, `#63109`).
    FirstRequested { id: String, after: Vec<String>, reverted: bool, force: bool, now: f64 },
    /// Steer the first queued prompt (`steer-first.requested`, `#63111`), only when idle.
    SteerFirstRequested { now: f64 },
    Requested { operation: Operation, now: f64 },
    UndoRequested { id: String, text: String, pills: Vec<(std::ops::Range<usize>, String)>, files: Vec<Attachment>, paths: Vec<PathAttachment>, quotes: Vec<PromptComment>, shell: bool, now: f64 },
    Moved { attempt: Attempt, moved: Vec<(String, String)> },
    Admitted { attempt: Attempt },
    /// Target item already satisfied or gone when a deferred operation reached `Run`.
    NoOp { attempt: Attempt, now: f64 },
    Succeeded { attempt: Attempt, now: f64 },
    /// `hidden`: the inbox ids the failed change already withdrew or cancelled; `why`, the
    /// client's error when it had one.
    Failed { attempt: Attempt, hidden: Vec<String>, why: Option<WireError>, now: f64 },
    /// The clock: expired gone rows show again, and a change past its bound ends as it got.
    Tick { now: f64, stage: Stage, hidden: Vec<String> },
    /// The composer goes to another page: an open edit gives the composer its draft back.
    Leave,
}

#[derive(Debug, PartialEq)]
pub struct RestoreEdit {
    pub stash: Draft,
    pub edited: Draft,
    pub focus: bool,
    pub keep: Option<Draft>,
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    /// The composer takes the queued prompt, in normal mode, with the caret at its end.
    Load(Draft),
    /// Swapping away from this session: put `stash` into the composer before `Restore` parks it.
    Park(Draft),
    /// Swapping back to this session: put the saved `draft` of the open edit into the composer.
    Resume(Draft),
    /// The composer gets its earlier draft back; with `keep`, what was typed into the edit of
    /// that prompt joins it (`edited` when the session was parked).
    Restore(Box<RestoreEdit>),
    /// Words join what the composer holds: an undone prompt's, or a failed edit's.
    Merge { text: String, pills: Vec<(std::ops::Range<usize>, String)>, files: Vec<Attachment>, paths: Vec<PathAttachment>, quotes: Vec<PromptComment> },
    /// Restores an admitted optimistic pose strictly before advancing to the next pending operation.
    Rollback(AdmittedPose),
    Run { attempt: Attempt, operation: Operation },
    /// Stops the change at its next step; a request already sent still finishes.
    Abort { attempt: Attempt },
    /// The change failed: its typed error (`toast_failed_wire`), or none when it was never sent.
    Failed(Option<WireError>),
    /// "Redo the revert before you reorder or edit queued prompts".
    Reverted,
    /// "Leave shell mode before undoing a queued prompt".
    UndoShell,
}

impl Effect {
    pub(super) fn restore(edit: Edit, focus: bool, keep: Option<Draft>) -> Self {
        Self::Restore(Box::new(RestoreEdit { stash: edit.stash, edited: edit.draft, focus, keep }))
    }
}