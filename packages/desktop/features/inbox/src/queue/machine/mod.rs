//! One session's queue, after Desktop's `session/composer/queue-machine.ts`. A queued prompt can
//! open in the composer for an edit (`editing`); changes run one at a time, in the order they
//! were asked for (`active`, then `pending`), each with its attempt, and an edit, steer or
//! removal leaves the composer free, so a row can be edited while one runs
//! (`editing-while-mutating`).

mod types;

use opencode_kit::model::{Delivery, Inbox, InboxItem};
use opencode_kit::wire_error::{WireError, WireKind};
use opencode_ui::prompt_history::Entry;
use rune::machine::{Attempt, Effects, Seq};

pub use super::edit::{Draft, Edit, merged_text};
use super::edit::merge;
use super::transfer::Descent;
pub use super::view::Row;
use super::view::RowLabel;
pub use types::{
    Active, AdmittedPose, EditOp, Effect, Event, GONE_SECS, MUTATION_TIMEOUT_SECS, Operation,
    ReorderKind, RestoreEdit, Stage, State, UNDO_DOUBT_SECS, Undone,
};

#[derive(Clone, Debug, Default)]
pub struct Queue {
    pub state: State,
    /// Rows the server confirmed gone, until their expiry.
    gone: Vec<(String, f64)>,
    /// Each inbox id a finished edit or reorder replaced, with the id admitted in its place.
    moved: Vec<(String, String)>,
    /// Per-row-origin edit confirmation generations so `Tx::launch` mounts a fresh single target.
    edit_gens: Vec<(String, u64)>,
    /// An undo whose cancel failed, until its expiry: the server may have cancelled the prompt
    /// and lost the answer, and then its words belong in the composer (`Synced`).
    doubt: Option<Undone>,
    /// Pending steers on their way down into the tray (their menu's Move to queue).
    pub(super) descents: Vec<Descent>,
    seq: Seq,
}

/// An edit confirmed from the composer, as [`Event::EditConfirm`] carries it.
struct Confirm {
    delivery: Delivery,
    reverted: bool,
    prompt: Draft,
    admission: serde_json::Value,
    ids: Vec<String>,
}

impl Queue {
    /// Whether a change runs: the strip's actions wait.
    pub fn busy(&self) -> bool { self.active().is_some() }

    /// True when the queue machine holds no open edit, active/queued mutations, timers, moved chains,
    /// edit generations, undo doubt, or active descents.
    pub fn is_prunable(&self) -> bool {
        matches!(self.state, State::Idle)
            && self.gone.is_empty()
            && self.moved.is_empty()
            && self.edit_gens.is_empty()
            && self.doubt.is_none()
            && self.descents.is_empty()
    }

    /// The prompt of an undo whose cancel failed, which the server may still have cancelled.
    pub fn doubted(&self) -> Option<&str> { self.doubt.as_ref().map(|d| d.id.as_str()) }

    /// The row open in the composer.
    pub fn editing(&self) -> Option<&str> { self.edit().map(|e| e.id.as_str()) }

    pub fn edit(&self) -> Option<&Edit> { self.state.parts().0 }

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
    pub fn acting(&self, id: &str) -> bool { self.operations().any(|o| o.id() == id) }

    /// A delivery may beat the server's reply to Remove. The fading row
    /// still has a presented rect, but no longer owns a launch.
    pub fn removing(&self, id: &str) -> bool {
        self.operations().any(|op| matches!(op, Operation::Remove { id: row } if row == id))
            || (self.requeueing() != Some(id) && self.gone.iter().any(|(row, _)| row == id))
    }

    fn active(&self) -> Option<&Active> { self.state.parts().1.map(|(a, _)| a) }

    /// The change in flight, which `Incoming` results must match.
    pub fn running(&self) -> Option<(Attempt, &Operation)> { self.active().map(|a| (a.attempt, &a.operation)) }

    /// Admitted optimistic preimage of the active attempt, if any.
    pub fn admitted_pose(&self) -> Option<(Attempt, &AdmittedPose)> {
        self.active().and_then(|a| a.admitted_pose.as_ref().map(|p| (a.attempt, p)))
    }

    /// Records the optimistic preimage and inbox revision strictly after `attempt` was admitted.
    pub fn note_admitted_pose(&mut self, attempt: Attempt, pose: AdmittedPose) {
        if let Some((active, _)) = self.state.mutation_mut()
            && active.attempt == attempt
        {
            active.admitted_pose = Some(pose);
        }
    }

    /// Updates `attempt`'s tracked mutation revision when an intervening list refresh re-asserts its pose.
    pub fn update_admitted_revision(&mut self, attempt: Attempt, rev: u64) {
        if let Some((active, _)) = self.state.mutation_mut()
            && active.attempt == attempt
            && let Some(pose) = &mut active.admitted_pose
        {
            match pose {
                AdmittedPose::Delivery { mutation_rev, .. }
                | AdmittedPose::InsertedSteerEdit { mutation_rev, .. } => *mutation_rev = rev,
            }
        }
    }

    /// Increments and returns the edit-confirm launch generation for row `id`'s origin.
    pub fn bump_edit_gen(&mut self, id: &str) -> u64 {
        let origin = self.origin(id);
        if let Some((_, g)) = self.edit_gens.iter_mut().find(|(o, _)| *o == origin) {
            *g = g.wrapping_add(1).max(1);
            return *g;
        }
        self.edit_gens.push((origin, 1));
        1
    }

    /// Current edit-confirm launch generation for row `id`'s origin (`0` before any edit confirm).
    pub fn edit_gen(&self, id: &str) -> u64 {
        let origin = self.origin(id);
        self.edit_gens.iter().find(|(o, _)| *o == origin).map_or(0, |(_, g)| *g)
    }

    /// When the next timer is due: a change's bound or a gone row's expiry.
    pub fn due(&self) -> Option<f64> {
        self.gone.iter().map(|(_, e)| *e).chain(self.active().and_then(|a| a.due)).chain(self.doubt.as_ref().map(|d| d.expiry)).reduce(f64::min)
    }

    fn operations(&self) -> impl Iterator<Item = &Operation> {
        let (active, pending) = self.state.parts().1.map_or((None, &[][..]), |(a, p)| (Some(&a.operation), p));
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
    #[inline]
    pub fn rows(&self, items: &[&InboxItem], label: impl Fn(&InboxItem) -> RowLabel) -> Vec<Row> {
        self.rows_dyn(items, &label)
    }

    #[inline(never)]
    fn rows_dyn(&self, items: &[&InboxItem], label: &dyn Fn(&InboxItem) -> RowLabel) -> Vec<Row> {
        let operations: Vec<&Operation> = self.operations().collect();
        let has_active = self.active().is_some();
        let requeueing = self.requeueing();
        let hidden: Vec<&str> = self
            .gone
            .iter()
            .map(|(g, _)| g.as_str())
            .filter(|g| Some(*g) != requeueing)
            .chain(operations.iter().enumerate().filter(|(k, o)| o.hides(has_active && *k == 0)).map(|(_, o)| o.id()))
            .collect();
        let edits: Vec<&EditOp> = operations.iter().filter_map(|o| if let Operation::Edit(e) = o { Some(&**e) } else { None }).collect();
        let queued: Vec<&&InboxItem> = items.iter().filter(|i| !hidden.contains(&i.id.as_str())).collect();
        let listed = |id: &str| queued.iter().any(|i| i.id == id);
        let moves: Vec<&(String, String)> = edits.iter().flat_map(|e| e.moved.iter()).collect();
        let rows: Vec<Row> = queued
            .iter()
            .filter_map(|item| {
                let id = item.id.as_str();
                if moves.iter().any(|(old, next)| next == id && listed(old)) {
                    return None;
                }
                let edit = edits.iter().rev().find(|e| e.original == id || e.moved.iter().any(|(o, n)| *o == e.original && n == id));
                let l = edit.map_or_else(
                    || label(item),
                    |e| {
                        let base = label(item);
                        let quotes = if e.text.is_empty() {
                            0
                        } else {
                            base.quotes + usize::from(matches!(base.preview, Some(super::view::Preview::Quote { .. } | super::view::Preview::Note { .. })))
                        };
                        let file_comments = if e.text.is_empty() {
                            0
                        } else {
                            base.file_comments + usize::from(matches!(base.preview, Some(super::view::Preview::File { .. })))
                        };
                        RowLabel { text: e.text.clone(), preview: None, quotes, file_comments, files: e.files, comments: base.comments }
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
                let covered = |id: &str| kept.iter().any(|r| r.id == id) || moved.iter().any(|(_, n)| n == id);
                kept.iter().filter(|r| !hidden.contains(&r.id.as_str())).cloned().chain(rows.into_iter().filter(|r| !covered(&r.id))).collect()
            }
            _ => rows,
        }
    }

    /// Whether [`Self::rows`] would yield at least one visible row, without allocating or reading labels.
    pub fn has_rows(&self, inbox: Option<&Inbox>) -> bool {
        let Some(active) = self.active() else {
            let Some(inbox) = inbox else { return false };
            if self.gone.is_empty() {
                return inbox.queued().next().is_some();
            }
            return inbox.queued().any(|i| !self.gone.iter().any(|(g, _)| g == &i.id));
        };
        let requeueing = self.requeueing();
        let is_hidden = |id: &str| {
            (Some(id) != requeueing && self.gone.iter().any(|(g, _)| g == id))
                || self.operations().enumerate().any(|(k, o)| o.hides(k == 0) && o.id() == id)
        };
        if let Operation::Reorder { rows: kept, .. } = &active.operation
            && kept.iter().any(|r| !is_hidden(&r.id))
        {
            return true;
        }
        let Some(inbox) = inbox else { return false };
        let is_listed = |id: &str| inbox.queued().any(|i| i.id == id && !is_hidden(&i.id));
        let is_replacement = |id: &str| {
            self.operations().any(|o| {
                matches!(o, Operation::Edit(e) if e.moved.iter().any(|(old, next)| next == id && is_listed(old)))
            })
        };
        if let Operation::Reorder { rows: kept, moved, .. } = &active.operation {
            inbox.queued().any(|i| {
                !is_hidden(&i.id)
                    && !kept.iter().any(|r| r.id == i.id)
                    && !moved.iter().any(|(_, n)| n == &i.id)
                    && !is_replacement(&i.id)
            })
        } else {
            inbox.queued().any(|i| !is_hidden(&i.id) && !is_replacement(&i.id))
        }
    }

    /// The server's queued rows filtered only by `gone` (`queuedPromptRows(items, [], gone)`),
    /// used when activating a queued `First` operation against freshly synced server rows.
    #[inline]
    pub fn base_rows(&self, items: &[&InboxItem], label: impl Fn(&InboxItem) -> RowLabel) -> Vec<Row> {
        self.base_rows_dyn(items, &label)
    }

    #[inline(never)]
    fn base_rows_dyn(&self, items: &[&InboxItem], label: &dyn Fn(&InboxItem) -> RowLabel) -> Vec<Row> {
        let requeueing = self.requeueing();
        items
            .iter()
            .filter(|i| Some(i.id.as_str()) == requeueing || !self.gone.iter().any(|(g, _)| g == &i.id))
            .map(|item| label(item).into_row(item.id.clone(), false))
            .collect()
    }

    pub fn step(&mut self, event: Event, rows: &[Row], base_rows: &[Row]) -> Effects<Effect> {
        match event {
            Event::Synced { ids, delivered, show } => {
                let mut effects = self.synced(&ids, show.as_deref());
                if let Some(d) = self.doubt.take_if(|d| !ids.contains(&d.id))
                    && !delivered
                {
                    effects.push(Effect::Merge { text: d.text, files: d.files, paths: Vec::new() });
                }
                effects
            }
            Event::EditStart { id, reverted, draft, loaded } => self.start_edit(id, reverted, draft, loaded, rows),
            Event::EditPark { draft } => self.edit_mut().map_or_else(Effects::none, |edit| {
                edit.draft = draft;
                Effects::one(Effect::Park(edit.stash.clone()))
            }),
            Event::EditResume { stash } => self.edit_mut().map_or_else(Effects::none, |edit| {
                edit.stash = stash;
                Effects::one(Effect::Resume(edit.draft.clone()))
            }),
            e @ (Event::EditCancel | Event::Leave) => {
                let focus = matches!(e, Event::EditCancel);
                self.close_edit().map_or_else(Effects::none, |edit| Effects::one(Effect::restore(edit, focus, None)))
            }
            Event::EditConfirm { delivery, reverted, prompt, admission, ids, now } => self.confirm(Confirm { delivery, reverted, prompt, admission, ids }, rows, base_rows, now),
            Event::ReorderRequested { ids, reverted, rows: current, now } => self.reorder(ids, reverted, current, base_rows, now),
            Event::FirstRequested { id, after, reverted, force, now } => {
                if reverted { return Effects::one(Effect::Reverted); }
                if !force {
                    let Some(pos) = rows.iter().position(|r| r.id == id) else { return Effects::none() };
                    if pos == after_index(rows, &id, &after) { return Effects::none(); }
                }
                self.enqueue(Operation::First { id, after }, base_rows, now)
            }
            Event::SteerFirstRequested { now } => self.steer_first(rows, base_rows, now),
            Event::Requested { operation, now } => self.request(operation, rows, base_rows, now),
            Event::UndoRequested { id, text, files, shell, now } => {
                if !matches!(self.state, State::Idle) || !row_ready(rows, &id) {
                    return Effects::none();
                }
                if shell { return Effects::one(Effect::UndoShell); }
                self.enqueue(Operation::Undo { id, text, files }, base_rows, now)
            }
            Event::Moved { attempt, moved } => {
                match self.current_mut(attempt) {
                    Some(Operation::Edit(e)) => {
                        if let Some((_, n)) = moved.iter().find(|(o, _)| *o == e.original) { e.moved_id.clone_from(n); }
                        e.moved = moved;
                    }
                    Some(Operation::Reorder { moved: m, .. }) => *m = moved,
                    _ => {}
                }
                Effects::none()
            }
            Event::Admitted { attempt } => {
                if let Some((active, _)) = self.state.mutation_mut()
                    && active.attempt == attempt
                {
                    if let Operation::Edit(e) = &mut active.operation {
                        e.admitted = true;
                    }
                    active.admitted_pose = None;
                }
                Effects::none()
            }
            Event::NoOp { attempt, now } => {
                if !self.active().is_some_and(|a| a.attempt == attempt) {
                    return Effects::none();
                }
                self.advance(&[], base_rows, now)
            }
            Event::Succeeded { attempt, now } => self.succeeded(attempt, base_rows, now),
            Event::Failed { attempt, hidden, why, now } => self.failed(attempt, hidden, why, base_rows, now),
            Event::Tick { now, stage, hidden } => {
                self.gone.retain(|(_, expiry)| *expiry > now);
                self.doubt.take_if(|d| d.expiry <= now);
                let Some(attempt) = self.active().filter(|a| a.due.is_some_and(|d| now + 1e-9 >= d)).map(|a| a.attempt) else { return Effects::none() };
                if stage == Stage::Committed {
                    if let Some((active, _)) = self.state.mutation_mut() { active.due = None; }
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
        self.state.mutation_mut().filter(|(a, _)| a.attempt == attempt).map(|(a, _)| &mut a.operation)
    }

    fn synced(&mut self, ids: &[String], show: Option<&str>) -> Effects<Effect> {
        self.gone.retain(|(g, _)| ids.contains(g) && show != Some(g.as_str()));
        let in_steer = |t: &str| {
            self.operations().any(|op| match op {
                Operation::Steer { id } => id == t,
                Operation::Edit(e) if e.delivery == Delivery::Steer => e.original == t || e.moved_id == t || e.moved.iter().any(|(o, n)| o == t || n == t),
                _ => false,
            })
        };
        let chains = self.moved();
        let optimistic = self.requeueing();
        let live = |next: &str| ids.iter().any(|id| id == next) || in_steer(next) || optimistic == Some(next);
        let reaches = |start: &str| {
            let mut at = start;
            for _ in 0..chains.len() {
                match chains.iter().find(|(o, _)| o == at) {
                    Some((_, next)) if live(next) => return true,
                    Some((_, next)) => at = next,
                    None => return false,
                }
            }
            false
        };
        let kept: Vec<(String, String)> = self.moved.iter().filter(|(_, next)| live(next) || reaches(next)).cloned().collect();
        let live_gens: Vec<String> = self.edit_gens.iter().filter(|(o, _)| live(o)).map(|(o, _)| o.clone()).collect();
        self.moved = kept;
        let origins: Vec<String> = ids.iter().map(|id| self.origin(id)).collect();
        self.edit_gens.retain(|(o, _)| origins.contains(o) || live_gens.contains(o));
        let Some(edit) = self.edit().filter(|e| !ids.contains(&e.id)) else { return Effects::none() };
        let keep = Some(edit.loaded.clone());
        let Some(edit) = self.close_edit() else { return Effects::none() };
        Effects::one(Effect::restore(edit, true, keep))
    }

    fn start_edit(&mut self, id: String, reverted: bool, draft: Draft, loaded: Draft, rows: &[Row]) -> Effects<Effect> {
        if self.active().is_some_and(|a| !a.operation.concurrent()) || !row_ready(rows, &id) || self.acting(&id) { return Effects::none(); }
        if reverted { return Effects::one(Effect::Reverted); }
        if self.editing() == Some(id.as_str()) { return Effects::none(); }
        let stash = self.edit().map_or(draft, |e| e.stash.clone());
        let edit = Edit { id, loaded: loaded.clone(), draft: loaded.clone(), stash };
        let (_, mutation) = std::mem::take(&mut self.state).into_parts();
        self.state = State::from_parts(Some(edit), mutation);
        Effects::one(Effect::Load(loaded))
    }

    fn close_edit(&mut self) -> Option<Edit> {
        let (edit, mutation) = std::mem::take(&mut self.state).into_parts();
        self.state = State::from_parts(None, mutation);
        edit
    }

    fn confirm(&mut self, c: Confirm, rows: &[Row], base_rows: &[Row], now: f64) -> Effects<Effect> {
        let Confirm { delivery, reverted, prompt, admission, ids } = c;
        let Some(edit) = self.edit().cloned() else { return Effects::none() };
        if reverted { return Effects::one(Effect::Reverted); }
        if self.acting(&edit.id) { return Effects::none(); }
        self.close_edit();
        let mut effects = Effects::one(Effect::restore(edit.clone(), true, None));
        if prompt.is_empty() { return effects; }
        fn pills(e: &Entry) -> Vec<(&str, &str)> { e.pills.iter().filter(|(_, id)| id.starts_with("attachment:")).filter_map(|(r, id)| Some((id.as_str(), e.text.get(r.clone())?))).collect() }
        let pristine = prompt.entry.text.trim() == edit.loaded.entry.text.trim() && prompt.files == edit.loaded.files && prompt.paths == edit.loaded.paths && pills(&prompt.entry) == pills(&edit.loaded.entry);
        if pristine && delivery == Delivery::Queue { return effects; }
        if pristine {
            effects.extend(self.enqueue(Operation::Steer { id: edit.id }, base_rows, now));
            return effects;
        }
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
        if self.busy() { return Effects::none(); }
        if reverted { return Effects::one(Effect::Reverted); }
        let rows: Vec<Row> = ids.iter().filter_map(|id| current.iter().find(|r| r.id == *id).cloned()).collect();
        if rows.is_empty() { return Effects::none(); }
        self.enqueue(Operation::Reorder { kind: ReorderKind::Exact(ids), rows, moved: Vec::new() }, base_rows, now)
    }

    fn steer_first(&mut self, rows: &[Row], base_rows: &[Row], now: f64) -> Effects<Effect> {
        if !matches!(self.state, State::Idle) { return Effects::none(); }
        match rows.first().filter(|r| !r.pending) {
            Some(first) => self.request(Operation::Steer { id: first.id.clone() }, rows, base_rows, now),
            None => Effects::none(),
        }
    }

    fn request(&mut self, operation: Operation, rows: &[Row], base_rows: &[Row], now: f64) -> Effects<Effect> {
        let strip = matches!(operation, Operation::Steer { .. } | Operation::Remove { .. });
        if (strip && (!row_ready(rows, operation.id()) || self.gone.iter().any(|(g, _)| g == operation.id()))) || self.acting(operation.id()) {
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
        if let Some((_, pending)) = self.state.mutation_mut() {
            pending.push(operation);
            return Effects::none();
        }
        self.start(operation, Vec::new(), base_rows, now)
    }

    /// `operation` runs, with `pending` waiting behind it.
    fn start(&mut self, operation: Operation, pending: Vec<Operation>, base_rows: &[Row], now: f64) -> Effects<Effect> {
        let operation = activate(operation, base_rows);
        self.doubt.take_if(|d| d.id == operation.id());
        let attempt = self.seq.next();
        let due = Some(now + MUTATION_TIMEOUT_SECS);
        let concurrent = operation.concurrent();
        let active = Active { attempt, operation: operation.clone(), admitted_pose: None, due };
        let mut effects = Effects::none();
        let (edit, _) = std::mem::take(&mut self.state).into_parts();
        let kept_edit = edit.and_then(|edit| {
            if concurrent { return Some(edit); }
            let keep = Some(edit.loaded.clone());
            effects.push(Effect::restore(edit, true, keep));
            None
        });
        self.state = State::from_parts(kept_edit, Some((active, pending)));
        effects.push(Effect::Run { attempt, operation });
        effects
    }

    fn succeeded(&mut self, attempt: Attempt, base_rows: &[Row], now: f64) -> Effects<Effect> {
        let Some(active) = self.active().filter(|a| a.attempt == attempt).cloned() else { return Effects::none() };
        let confirmed: Vec<String> = match &active.operation {
            Operation::Steer { id } | Operation::Remove { id } | Operation::Undo { id, .. } => vec![id.clone()],
            Operation::Edit(_) | Operation::Reorder { .. } => active.operation.moved().iter().map(|(o, _)| o.clone()).collect(),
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
        let mut effects = Effects::none();
        if let Some(pose) = active.admitted_pose
            && !matches!(&active.operation, Operation::Edit(e) if e.admitted)
        {
            effects.push(Effect::Rollback(pose));
        }
        effects.push(Effect::Failed(why));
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
        let (edit, mutation) = std::mem::take(&mut self.state).into_parts();
        self.state = State::from_parts(edit, None);
        let Some((_, pending)) = mutation else { return Effects::none() };
        let mut rest = pending.into_iter().map(|mut op| {
            op.remap(moved);
            op
        });
        match rest.next() {
            None => Effects::none(),
            Some(next) => self.start(next, rest.collect(), base_rows, now),
        }
    }
}

fn row_ready(rows: &[Row], id: &str) -> bool {
    rows.iter().any(|r| r.id == id && !r.pending)
}

/// Target index for moving `id` ahead of queued prompts, immediately after any still-queued `after` IDs.
fn after_index(rows: &[Row], id: &str, after: &[String]) -> usize {
    rows.iter().filter(|r| r.id != id).enumerate().fold(0, |at, (k, r)| if after.iter().any(|a| a == &r.id) { k + 1 } else { at })
}

/// Turns a waiting [`Operation::First`] into an active [`Operation::Reorder`] against `base_rows`.
pub(super) fn activate(operation: Operation, base_rows: &[Row]) -> Operation {
    let Operation::First { id, after } = operation else { return operation };
    let mut rows: Vec<Row> = base_rows.iter().filter(|r| r.id != id).cloned().collect();
    if let Some(first) = base_rows.iter().find(|r| r.id == id).cloned() {
        let at = after_index(base_rows, &id, &after).min(rows.len());
        rows.insert(at, first);
    }
    Operation::Reorder { kind: ReorderKind::First { id, after }, rows, moved: Vec::new() }
}