//! One session's queue, after Desktop's `session/composer/queue-machine.ts`. A queued prompt can
//! open in the composer for an edit (`editing`); changes run one at a time, in the order they
//! were asked for (`active`, then `pending`), each with its attempt, and an edit, steer or
//! removal leaves the composer free, so a row can be edited while one runs
//! (`editing-while-mutating`). A steered or removed row leaves the strip at once and comes back
//! if the server refuses; an edit shows its words, pending, in the original's place; a reorder
//! keeps its rows where they were dropped until the whole rewrite settles; an undone row stays,
//! pending, until the server lets the prompt go, and only then do its words go into the
//! composer. Rows the server confirmed gone stay hidden until its events catch up (`gone`), each
//! for at most `GONE_SECS`.

use opencode_kit::client::PathAttachment;
use opencode_kit::model::{Attachment, Delivery, InboxItem};
use opencode_kit::wire_error::{WireError, WireKind};
use rune::machine::{Attempt, Effects, Seq};
use opencode_ui::prompt_history::Entry;

pub use super::edit::{Draft, Edit, merged_text};
use super::edit::merge;
pub use super::view::Row;
use super::view::RowLabel;

/// `QUEUE_MUTATION_TIMEOUT_MS`: bounds every change, a steer or removal too, so a reply that
/// never comes can't hold the queue changing for good.
pub const MUTATION_TIMEOUT_SECS: f64 = 60.0;
/// How long a confirmed row stays hidden waiting for the server's event (`queue.ts:181`).
pub const GONE_SECS: f64 = 30.0;
/// How long an undo whose cancel failed waits for the server to say it cancelled the prompt.
pub const UNDO_DOUBT_SECS: f64 = 60.0;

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

#[derive(Clone, Debug, PartialEq)]
pub enum Operation {
    /// A queued prompt steers now (Send once the turn stopped).
    Steer { id: String },
    /// A queued prompt goes.
    Remove { id: String },
    /// A queued prompt comes back to the composer, after what's typed there.
    Undo { id: String, text: String, files: Vec<Attachment> },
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
    fn hides(&self, active: bool) -> bool {
        match self {
            Operation::Remove { .. } => true,
            Operation::Steer { .. } => active,
            Operation::Edit(e) if e.delivery == Delivery::Steer => active || e.admitted,
            _ => false,
        }
    }

    /// Leaves the composer free, so a row can be edited while it runs (`isConcurrent`).
    fn concurrent(&self) -> bool {
        !matches!(self, Operation::Undo { .. } | Operation::First { .. } | Operation::Reorder { .. })
    }

    fn moved(&self) -> &[(String, String)] {
        match self {
            Operation::Edit(e) => &e.moved,
            Operation::Reorder { moved, .. } => moved,
            _ => &[],
        }
    }
}

/// The change in flight, with its attempt and when it times out.
#[derive(Clone, Debug, PartialEq)]
pub struct Active {
    pub attempt: Attempt,
    pub operation: Operation,
    due: Option<f64>,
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

/// How far a timed-out change got (`QueueMutationStage`): `Committed`, a step it can't take back
/// is in flight, so it waits for that; `Settled`, the server holds the whole change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stage {
    #[default]
    Running,
    Committed,
    Settled,
}

#[derive(Clone, Debug, Default)]
pub struct Queue {
    pub state: State,
    /// Rows the server confirmed gone, until their expiry.
    gone: Vec<(String, f64)>,
    /// Each inbox id a finished edit or reorder replaced, with the id admitted in its place.
    moved: Vec<(String, String)>,
    /// An undo whose cancel failed, until its expiry: the server may have cancelled the prompt
    /// and lost the answer, and then its words belong in the composer (`Synced`).
    doubt: Option<Undone>,
    seq: Seq,
}

/// A queued prompt an undo asked for, with its words.
#[derive(Clone, Debug, PartialEq)]
pub struct Undone {
    pub id: String,
    text: String,
    files: Vec<Attachment>,
    expiry: f64,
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
    /// Queue-first (`first.requested`, `#63109`): move admitted `id` ahead of queued prompts
    /// (after any still-queued `after` IDs). When `force` is true (e.g. reopened outbox before
    /// inbox sync), always runs against the server's live inbox.
    FirstRequested { id: String, after: Vec<String>, reverted: bool, force: bool, now: f64 },
    /// Steer the first queued prompt (`steer-first.requested`, `#63111`), only when idle.
    SteerFirstRequested { now: f64 },
    Requested { operation: Operation, now: f64 },
    UndoRequested { id: String, text: String, files: Vec<Attachment>, shell: bool, now: f64 },
    Moved { attempt: Attempt, moved: Vec<(String, String)> },
    Admitted { attempt: Attempt },
    Succeeded { attempt: Attempt, now: f64 },
    /// `hidden`: the inbox ids the failed change already withdrew or cancelled; `why`, the
    /// client's error when it had one.
    Failed { attempt: Attempt, hidden: Vec<String>, why: Option<WireError>, now: f64 },
    /// The clock: expired gone rows show again, and a change past its bound ends as it got.
    Tick { now: f64, stage: Stage, hidden: Vec<String> },
    /// The composer goes to another page: an open edit gives the composer its draft back.
    Leave,
}

/// An edit confirmed from the composer, as [`Event::EditConfirm`] carries it.
struct Confirm {
    delivery: Delivery,
    reverted: bool,
    prompt: Draft,
    admission: serde_json::Value,
    ids: Vec<String>,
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
    Merge { text: String, files: Vec<Attachment>, paths: Vec<PathAttachment> },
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
    fn restore(edit: Edit, focus: bool, keep: Option<Draft>) -> Self {
        Self::Restore(Box::new(RestoreEdit { stash: edit.stash, edited: edit.draft, focus, keep }))
    }
}

impl Queue {
    /// Whether a change runs: the strip's actions wait.
    pub fn busy(&self) -> bool {
        self.active().is_some()
    }

    /// The prompt of an undo whose cancel failed, which the server may still have cancelled.
    pub fn doubted(&self) -> Option<&str> {
        self.doubt.as_ref().map(|d| d.id.as_str())
    }

    /// The row open in the composer.
    pub fn editing(&self) -> Option<&str> {
        self.edit().map(|e| e.id.as_str())
    }

    pub fn edit(&self) -> Option<&Edit> {
        match &self.state {
            State::Editing { edit } | State::EditingWhileMutating { edit, .. } => Some(edit),
            _ => None,
        }
    }

    fn edit_mut(&mut self) -> Option<&mut Edit> {
        match &mut self.state {
            State::Editing { edit } | State::EditingWhileMutating { edit, .. } => Some(edit),
            _ => None,
        }
    }

    /// Whether an undo runs, which holds the composer's submit.
    pub fn undoing(&self) -> bool {
        matches!(&self.state, State::Mutating { active: Active { operation: Operation::Undo { .. }, .. }, .. })
    }

    /// Whether `id` has a change running or waiting, which its menu's actions wait for.
    pub fn acting(&self, id: &str) -> bool {
        self.operations().any(|o| o.id() == id)
    }

    fn active(&self) -> Option<&Active> {
        match &self.state {
            State::Mutating { active, .. } | State::EditingWhileMutating { active, .. } => Some(active),
            _ => None,
        }
    }

    /// The change in flight, which `Incoming` results must match.
    pub fn running(&self) -> Option<(Attempt, &Operation)> {
        self.active().map(|a| (a.attempt, &a.operation))
    }

    /// When the next timer is due: a change's bound or a gone row's expiry.
    pub fn due(&self) -> Option<f64> {
        self.gone.iter().map(|(_, e)| *e).chain(self.active().and_then(|a| a.due)).chain(self.doubt.as_ref().map(|d| d.expiry)).reduce(f64::min)
    }

    fn operations(&self) -> impl Iterator<Item = &Operation> {
        let (active, pending) = match &self.state {
            State::Mutating { active, pending } | State::EditingWhileMutating { active, pending, .. } => (Some(&active.operation), pending.as_slice()),
            _ => (None, &[][..]),
        };
        active.into_iter().chain(pending)
    }

    /// Inbox ids replaced by an edit or reorder, finished or in flight, with their replacements.
    pub fn moved(&self) -> Vec<(String, String)> {
        let mut out = self.moved.clone();
        if let Some(a) = self.active() {
            out.extend(a.operation.moved().iter().cloned());
        }
        out
    }

    /// The id a row first had before edits and reorders replaced it, which keys its element.
    pub fn origin(&self, id: &str) -> String {
        let moved = self.moved();
        let mut at = id.to_owned();
        for _ in 0..moved.len() {
            match moved.iter().find(|(_, next)| *next == at) {
                Some((old, _)) => at.clone_from(old),
                None => break,
            }
        }
        at
    }

    /// The strip's rows (`selectQueueRows`): the queued prompts, less those a change took out,
    /// with edits in flight showing their words, pending, and a reorder's rows where they were
    /// dropped.
    pub fn rows(&self, items: &[&InboxItem], label: impl Fn(&InboxItem) -> RowLabel) -> Vec<Row> {
        let operations: Vec<&Operation> = self.operations().collect();
        let has_active = self.active().is_some();
        let hidden: Vec<&str> = self.gone.iter().map(|(g, _)| g.as_str()).chain(operations.iter().enumerate().filter(|(k, o)| o.hides(has_active && *k == 0)).map(|(_, o)| o.id())).collect();
        let edits: Vec<&EditOp> = operations.iter().filter_map(|o| if let Operation::Edit(e) = o { Some(&**e) } else { None }).collect();
        let queued: Vec<&&InboxItem> = items.iter().filter(|i| !hidden.contains(&i.id.as_str())).collect();
        let listed = |id: &str| queued.iter().any(|i| i.id == id);
        let moves: Vec<&(String, String)> = edits.iter().flat_map(|e| e.moved.iter()).collect();
        let rows: Vec<Row> = queued
            .iter()
            .filter_map(|item| {
                let id = item.id.as_str();
                // A re-admitted copy stays hidden while the row it replaces is listed, so the strip
                // keeps its order; an active steered edit's original is hidden by `Operation::hides`.
                if moves.iter().any(|(old, next)| next == id && listed(old)) {
                    return None;
                }
                let edit = edits.iter().rev().find(|e| e.original == id || e.moved.iter().any(|(o, n)| *o == e.original && n == id));
                let l = edit.map_or_else(
                    || label(item),
                    |e| {
                        let base = label(item);
                        let quotes = if e.text.is_empty() { 0 } else { base.quotes + usize::from(base.preview.is_some()) };
                        RowLabel { text: e.text.clone(), preview: None, quotes, files: e.files, comments: base.comments }
                    },
                );
                let pending = moves.iter().any(|(old, next)| old == id || next == id)
                    || operations.iter().any(|o| matches!(o, Operation::Steer { id: sid } if sid == id));
                Some(l.into_row(id.to_owned(), pending))
            })
            .collect();
        match self.active().map(|a| &a.operation) {
            Some(Operation::Undo { id, .. }) => rows.into_iter().map(|r| Row { pending: r.pending || r.id == *id, ..r }).collect(),
            Some(Operation::Reorder { rows: kept, moved, .. }) => {
                // Fresh prompts still appear while the reordered rows keep their places.
                let covered = |id: &str| kept.iter().any(|r| r.id == id) || moved.iter().any(|(_, n)| n == id);
                kept.iter().filter(|r| !hidden.contains(&r.id.as_str())).cloned().chain(rows.into_iter().filter(|r| !covered(&r.id))).collect()
            }
            _ => rows,
        }
    }

    /// The server's queued rows filtered only by `gone` (`queuedPromptRows(items, [], gone)`),
    /// used when activating a queued `First` operation against freshly synced server rows.
    pub fn base_rows(&self, items: &[&InboxItem], label: impl Fn(&InboxItem) -> RowLabel) -> Vec<Row> {
        items
            .iter()
            .filter(|i| !self.gone.iter().any(|(g, _)| g == &i.id))
            .map(|item| label(item).into_row(item.id.clone(), false))
            .collect()
    }

    pub fn step(&mut self, event: Event, rows: &[Row], base_rows: &[Row]) -> Effects<Effect> {
        match event {
            Event::Synced { ids, delivered, show } => {
                let mut effects = self.synced(&ids, show.as_deref());
                // A doubted undo's prompt left the queue without being delivered: the cancel went
                // through, so its words come back.
                if let Some(d) = self.doubt.take_if(|d| !ids.contains(&d.id))
                    && !delivered
                {
                    effects.push(Effect::Merge { text: d.text, files: d.files, paths: Vec::new() });
                }
                effects
            }
            Event::EditStart { id, reverted, draft, loaded } => self.start_edit(id, reverted, draft, loaded, rows),
            Event::EditPark { draft } => match self.edit_mut() {
                Some(edit) => {
                    edit.draft = draft;
                    Effects::one(Effect::Park(edit.stash.clone()))
                }
                None => Effects::none(),
            },
            Event::EditResume { stash } => match self.edit_mut() {
                Some(edit) => {
                    edit.stash = stash;
                    Effects::one(Effect::Resume(edit.draft.clone()))
                }
                None => Effects::none(),
            },
            Event::EditCancel => match self.close_edit() {
                Some(edit) => Effects::one(Effect::restore(edit, true, None)),
                None => Effects::none(),
            },
            Event::Leave => match self.close_edit() {
                Some(edit) => Effects::one(Effect::restore(edit, false, None)),
                None => Effects::none(),
            },
            Event::EditConfirm { delivery, reverted, prompt, admission, ids, now } => self.confirm(Confirm { delivery, reverted, prompt, admission, ids }, rows, base_rows, now),
            Event::ReorderRequested { ids, reverted, rows: current, now } => self.reorder(ids, reverted, current, base_rows, now),
            Event::FirstRequested { id, after, reverted, force, now } => self.first(id, after, reverted, force, rows, base_rows, now),
            Event::SteerFirstRequested { now } => self.steer_first(rows, base_rows, now),
            Event::Requested { operation, now } => self.request(operation, rows, base_rows, now),
            Event::UndoRequested { id, text, files, shell, now } => {
                if !matches!(self.state, State::Idle) || !rows.iter().any(|r| r.id == id && !r.pending) {
                    return Effects::none();
                }
                if shell {
                    return Effects::one(Effect::UndoShell);
                }
                self.enqueue(Operation::Undo { id, text, files }, base_rows, now)
            }
            Event::Moved { attempt, moved } => {
                if let Some(Operation::Edit(e)) = self.current_mut(attempt) {
                    if let Some((_, n)) = moved.iter().find(|(o, _)| *o == e.original) {
                        e.moved_id.clone_from(n);
                    }
                    e.moved = moved;
                } else if let Some(Operation::Reorder { moved: m, .. }) = self.current_mut(attempt) {
                    *m = moved;
                }
                Effects::none()
            }
            Event::Admitted { attempt } => {
                if let Some(Operation::Edit(e)) = self.current_mut(attempt) {
                    e.admitted = true;
                }
                Effects::none()
            }
            Event::Succeeded { attempt, now } => self.succeeded(attempt, base_rows, now),
            Event::Failed { attempt, hidden, why, now } => self.failed(attempt, hidden, why, base_rows, now),
            Event::Tick { now, stage, hidden } => {
                self.gone.retain(|(_, expiry)| *expiry > now);
                self.doubt.take_if(|d| d.expiry <= now);
                let Some(attempt) = self.active().filter(|a| a.due.is_some_and(|d| now + 1e-9 >= d)).map(|a| a.attempt) else { return Effects::none() };
                // A change past its bound ends as it got: one whose irreversible step is in
                // flight waits for that, a finished one succeeds, and anything else fails.
                if stage == Stage::Committed {
                    if let State::Mutating { active, .. } | State::EditingWhileMutating { active, .. } = &mut self.state {
                        active.due = None;
                    }
                    return Effects::none();
                }
                let mut effects = Effects::one(Effect::Abort { attempt });
                effects.extend(if stage == Stage::Settled {
                    self.succeeded(attempt, base_rows, now)
                } else {
                    self.failed(attempt, hidden, Some(WireError::new("", "", WireKind::TimedOut)), base_rows, now)
                });
                effects
            }
        }
    }

    fn current_mut(&mut self, attempt: Attempt) -> Option<&mut Operation> {
        match &mut self.state {
            State::Mutating { active, .. } | State::EditingWhileMutating { active, .. } if active.attempt == attempt => Some(&mut active.operation),
            _ => None,
        }
    }

    fn synced(&mut self, ids: &[String], show: Option<&str>) -> Effects<Effect> {
        self.gone.retain(|(g, _)| ids.contains(g) && show != Some(g.as_str()));
        // A replacement in flight (including an optimistic steer not listed in `queued()`) can
        // continue a finished edit/reorder chain and must stay intact across mid-flight syncs.
        let in_steer = |t: &str| {
            self.operations().any(|op| match op {
                Operation::Steer { id } => id == t,
                Operation::Edit(e) if e.delivery == Delivery::Steer => e.original == t || e.moved_id == t || e.moved.iter().any(|(o, n)| o == t || n == t),
                _ => false,
            })
        };
        let chains = self.moved();
        let reaches = |start: &str| {
            let mut at = start;
            for _ in 0..chains.len() {
                match chains.iter().find(|(o, _)| o == at) {
                    Some((_, next)) if ids.contains(next) || in_steer(next) => return true,
                    Some((_, next)) => at = next,
                    None => return false,
                }
            }
            false
        };
        let kept: Vec<(String, String)> = self.moved.iter().filter(|(_, next)| ids.contains(next) || in_steer(next) || reaches(next)).cloned().collect();
        self.moved = kept;
        let Some(edit) = self.edit().filter(|e| !ids.contains(&e.id)) else { return Effects::none() };
        // The server delivered or cancelled the prompt being edited: the composer gets its
        // earlier draft back, and keeps whatever was typed into the edit.
        let keep = Some(edit.loaded.clone());
        let Some(edit) = self.close_edit() else { return Effects::none() };
        Effects::one(Effect::restore(edit, true, keep))
    }

    fn start_edit(&mut self, id: String, reverted: bool, draft: Draft, loaded: Draft, rows: &[Row]) -> Effects<Effect> {
        // Other rows stay editable while an edit, steer or removal runs; the row it's changing
        // ignores clicks and shows pending until the server catches up.
        if self.active().is_some_and(|a| !a.operation.concurrent()) || !rows.iter().any(|r| r.id == id && !r.pending) { return Effects::none(); }
        // Re-admitting a queued prompt commits a staged revert, dropping prompts after its boundary.
        if reverted { return Effects::one(Effect::Reverted); }
        if self.editing() == Some(id.as_str()) { return Effects::none(); }
        let stash = self.edit().map_or(draft, |e| e.stash.clone());
        let edit = Edit { id, loaded: loaded.clone(), draft: loaded.clone(), stash };
        self.state = match std::mem::take(&mut self.state) {
            State::Idle | State::Editing { .. } => State::Editing { edit },
            State::Mutating { active, pending } | State::EditingWhileMutating { active, pending, .. } => State::EditingWhileMutating { edit, active, pending },
        };
        Effects::one(Effect::Load(loaded))
    }

    fn close_edit(&mut self) -> Option<Edit> {
        let (edit, next) = match std::mem::take(&mut self.state) {
            State::Editing { edit } => (edit, State::Idle),
            State::EditingWhileMutating { edit, active, pending } => (edit, State::Mutating { active, pending }),
            other => { self.state = other; return None; }
        };
        self.state = next;
        Some(edit)
    }

    fn confirm(&mut self, c: Confirm, rows: &[Row], base_rows: &[Row], now: f64) -> Effects<Effect> {
        let Confirm { delivery, reverted, prompt, admission, ids } = c;
        let Some(edit) = self.edit().cloned() else { return Effects::none() };
        if reverted {
            return Effects::one(Effect::Reverted);
        }
        self.close_edit();
        // The composer returns to the draft it held before the edit and the strip shows the
        // edited prompt as pending; a failure hands the edit back.
        let mut effects = Effects::one(Effect::restore(edit.clone(), true, None));
        if prompt.is_empty() {
            return effects;
        }
        fn pills(e: &Entry) -> Vec<(&str, &str)> { e.pills.iter().filter(|(_, id)| id.starts_with("attachment:")).filter_map(|(r, id)| Some((id.as_str(), e.text.get(r.clone())?))).collect() }
        let pristine = prompt.entry.text.trim() == edit.loaded.entry.text.trim() && prompt.files == edit.loaded.files && prompt.paths == edit.loaded.paths && pills(&prompt.entry) == pills(&edit.loaded.entry);
        if pristine && delivery == Delivery::Queue {
            return effects;
        }
        // An unchanged prompt steers in place instead of being replaced.
        if pristine {
            effects.extend(self.enqueue(Operation::Steer { id: edit.id }, base_rows, now));
            return effects;
        }
        // A queued edit re-admits the prompts after it, so they're pending too.
        let position = rows.iter().position(|r| r.id == edit.id);
        let after: Vec<&Row> = match (delivery, position) {
            (Delivery::Queue, Some(at)) => rows[at + 1..].iter().collect(),
            _ => Vec::new(),
        };
        let mut ids = ids.into_iter();
        let moved_id = ids.next().unwrap_or_else(opencode_kit::client::message_id);
        let moved = std::iter::once((edit.id.clone(), moved_id.clone())).chain(after.iter().map(|r| r.id.clone()).zip(ids)).collect();
        let text = prompt.entry.text.trim().to_owned();
        let files = prompt.files.len() + prompt.paths.len();
        let op = EditOp { original: edit.id, moved_id, delivery, prompt, admission, text, files, moved, admitted: false };
        effects.extend(self.enqueue(Operation::Edit(Box::new(op)), base_rows, now));
        effects
    }

    fn reorder(&mut self, ids: Vec<String>, reverted: bool, current: Vec<Row>, base_rows: &[Row], now: f64) -> Effects<Effect> {
        if !matches!(self.state, State::Idle | State::Editing { .. }) {
            return Effects::none();
        }
        if reverted {
            return Effects::one(Effect::Reverted);
        }
        let rows: Vec<Row> = ids.iter().filter_map(|id| current.iter().find(|r| r.id == *id).cloned()).collect();
        if rows.is_empty() {
            return Effects::none();
        }
        self.enqueue(Operation::Reorder { kind: ReorderKind::Exact(ids), rows, moved: Vec::new() }, base_rows, now)
    }

    fn first(&mut self, id: String, after: Vec<String>, reverted: bool, force: bool, rows: &[Row], base_rows: &[Row], now: f64) -> Effects<Effect> {
        if reverted {
            return Effects::one(Effect::Reverted);
        }
        if !force {
            let Some(pos) = rows.iter().position(|r| r.id == id) else { return Effects::none() };
            let target = after_index(rows, &id, &after);
            if pos == target {
                return Effects::none();
            }
        }
        self.enqueue(Operation::First { id, after }, base_rows, now)
    }

    fn steer_first(&mut self, rows: &[Row], base_rows: &[Row], now: f64) -> Effects<Effect> {
        // Only steer the first row when idle so a second Mod+Enter never skips a busy first row (`#63111`).
        if !matches!(self.state, State::Idle) {
            return Effects::none();
        }
        match rows.first().filter(|r| !r.pending) {
            Some(first) => self.request(Operation::Steer { id: first.id.clone() }, rows, base_rows, now),
            None => Effects::none(),
        }
    }

    fn request(&mut self, operation: Operation, rows: &[Row], base_rows: &[Row], now: f64) -> Effects<Effect> {
        // Pending steers (Requeue, Delete) have no row in the strip; a row already changing
        // ignores another press.
        let strip = matches!(operation, Operation::Steer { .. } | Operation::Remove { .. });
        if (strip && (!rows.iter().any(|r| r.id == operation.id() && !r.pending) || self.gone.iter().any(|(g, _)| g == operation.id()))) || self.acting(operation.id()) {
            return Effects::none();
        }
        let mut effects = Effects::none();
        if self.editing() == Some(operation.id())
            && let Some(edit) = self.close_edit()
        {
            effects.push(Effect::restore(edit, true, None));
        }
        effects.extend(self.enqueue(operation, base_rows, now));
        effects
    }

    fn enqueue(&mut self, operation: Operation, base_rows: &[Row], now: f64) -> Effects<Effect> {
        match &mut self.state {
            State::Mutating { pending, .. } | State::EditingWhileMutating { pending, .. } => {
                pending.push(operation);
                Effects::none()
            }
            State::Idle | State::Editing { .. } => self.start(operation, Vec::new(), base_rows, now),
        }
    }

    /// `operation` runs, with `pending` waiting behind it.
    fn start(&mut self, operation: Operation, pending: Vec<Operation>, base_rows: &[Row], now: f64) -> Effects<Effect> {
        let operation = activate(operation, base_rows);
        // A new change to the doubted prompt decides it: its words don't come back on their own.
        self.doubt.take_if(|d| d.id == operation.id());
        let attempt = self.seq.next();
        let due = Some(now + MUTATION_TIMEOUT_SECS);
        let concurrent = operation.concurrent();
        let active = Active { attempt, operation: operation.clone(), due };
        let mut effects = Effects::none();
        // A non-concurrent change (reorder, queue-first, undo) can replace the row being edited,
        // so any open edit closes first and restores its draft (`queue-machine.ts:701-751`).
        self.state = match std::mem::take(&mut self.state) {
            State::Editing { edit } | State::EditingWhileMutating { edit, .. } if concurrent => {
                State::EditingWhileMutating { edit, active, pending }
            }
            State::Editing { edit } | State::EditingWhileMutating { edit, .. } => {
                let keep = Some(edit.loaded.clone());
                effects.push(Effect::restore(edit, true, keep));
                State::Mutating { active, pending }
            }
            State::Idle | State::Mutating { .. } => State::Mutating { active, pending },
        };
        effects.push(Effect::Run { attempt, operation });
        effects
    }

    fn succeeded(&mut self, attempt: Attempt, base_rows: &[Row], now: f64) -> Effects<Effect> {
        let Some(active) = self.active().filter(|a| a.attempt == attempt).cloned() else { return Effects::none() };
        let confirmed: Vec<String> = match &active.operation {
            Operation::Steer { id } | Operation::Remove { id } | Operation::Undo { id, .. } => vec![id.clone()],
            Operation::Edit(e) => e.moved.iter().map(|(o, _)| o.clone()).collect(),
            Operation::Reorder { moved, .. } => moved.iter().map(|(o, _)| o.clone()).collect(),
            Operation::Requeue { id } => { self.gone.retain(|(g, _)| g != id); Vec::new() }
            Operation::Delete { .. } | Operation::First { .. } => Vec::new(),
        };
        self.hide(confirmed, now);
        let moved = active.operation.moved().to_vec();
        self.moved.extend(moved.iter().cloned());
        let mut effects = self.advance(&moved, base_rows, now);
        if let Operation::Undo { text, files, .. } = active.operation {
            effects.push(Effect::Merge { text, files, paths: Vec::new() });
        }
        effects
    }

    fn failed(&mut self, attempt: Attempt, hidden: Vec<String>, why: Option<WireError>, base_rows: &[Row], now: f64) -> Effects<Effect> {
        let Some(active) = self.active().filter(|a| a.attempt == attempt).cloned() else { return Effects::none() };
        self.hide(hidden, now);
        let mut effects = Effects::one(Effect::Failed(why));
        // Nothing typed is lost: an edit that never reached the server returns to the composer,
        // merged into what it holds now, or into the draft an open edit stashed.
        let returned = match active.operation {
            Operation::Edit(e) if !e.admitted => Some(e.prompt),
            Operation::Undo { id, text, files } => {
                self.doubt = Some(Undone { id, text, files, expiry: now + UNDO_DOUBT_SECS });
                None
            }
            _ => None,
        };
        match (returned, &mut self.state) {
            (Some(prompt), State::EditingWhileMutating { edit, .. }) => merge(&mut edit.stash, prompt),
            (Some(prompt), _) => effects.push(Effect::Merge { text: prompt.entry.text, files: prompt.files, paths: prompt.paths }),
            (None, _) => {}
        }
        effects.extend(self.advance(&[], base_rows, now));
        effects
    }

    fn hide(&mut self, ids: Vec<String>, now: f64) {
        self.gone.extend(ids.into_iter().map(|id| (id, now + GONE_SECS)));
    }

    /// The next waiting change starts. Prompts the finished one re-admitted carry over to their
    /// new ids, so a change asked for meanwhile never targets an id the rewrite cancelled.
    fn advance(&mut self, moved: &[(String, String)], base_rows: &[Row], now: f64) -> Effects<Effect> {
        let remap = |id: &mut String| {
            if let Some((_, next)) = moved.iter().find(|(o, _)| o == id) {
                id.clone_from(next);
            }
        };
        let (edit, pending) = match std::mem::take(&mut self.state) {
            State::Mutating { pending, .. } => (None, pending),
            State::EditingWhileMutating { edit, pending, .. } => (Some(edit), pending),
            other => {
                self.state = other;
                return Effects::none();
            }
        };
        let mut rest = pending.into_iter().map(|mut op| {
            match &mut op {
                Operation::Steer { id } | Operation::Remove { id } | Operation::Requeue { id } | Operation::Delete { id } | Operation::Undo { id, .. } => remap(id),
                Operation::First { id, after } => {
                    remap(id);
                    for a in after {
                        remap(a);
                    }
                }
                Operation::Edit(e) => {
                    remap(&mut e.original);
                    for (old, _) in &mut e.moved {
                        remap(old);
                    }
                }
                Operation::Reorder { .. } => {}
            }
            op
        });
        self.state = match &edit {
            Some(edit) => State::Editing { edit: edit.clone() },
            None => State::Idle,
        };
        match rest.next() {
            None => Effects::none(),
            Some(next) => self.start(next, rest.collect(), base_rows, now),
        }
    }
}

/// Target index for moving `id` ahead of queued prompts, immediately after any still-queued `after` IDs.
fn after_index(rows: &[Row], id: &str, after: &[String]) -> usize {
    rows.iter().filter(|r| r.id != id).enumerate().fold(0, |at, (k, r)| if after.iter().any(|a| a == &r.id) { k + 1 } else { at })
}

/// Turns a waiting [`Operation::First`] into an active [`Operation::Reorder`] against `base_rows`.
fn activate(operation: Operation, base_rows: &[Row]) -> Operation {
    let Operation::First { id, after } = operation else { return operation };
    let mut rows: Vec<Row> = base_rows.iter().filter(|r| r.id != id).cloned().collect();
    if let Some(first) = base_rows.iter().find(|r| r.id == id).cloned() {
        let at = after_index(base_rows, &id, &after).min(rows.len());
        rows.insert(at, first);
    }
    Operation::Reorder { kind: ReorderKind::First { id, after }, rows, moved: Vec::new() }
}
