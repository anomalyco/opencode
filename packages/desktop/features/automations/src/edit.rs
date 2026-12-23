//! Edit automation: the dialog's save machine and the changes it sends
//! (`PATCH /api/experimental/automation/:id`, `Automation.Update`).

mod dialog;
mod schedule;
mod schedule_view;
#[cfg(target_arch = "wasm32")]
pub mod split_bridge;

use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{AutomationAction, AutomationExpiry, AutomationInfo, AutomationTarget, AutomationTrigger, AutomationUpdate};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::AutomationsHost;
#[cfg(not(target_arch = "wasm32"))]
use super::format::instant_input;
use super::source::{self, Entry, ProbeToken};
#[cfg(target_arch = "wasm32")]
use split_bridge::instant_input;

#[cfg(not(target_arch = "wasm32"))]
pub use dialog::view;

/// Renders the edit dialog, or a compact loading/retry modal while the `automations_edit` chunk loads.
#[cfg(target_arch = "wasm32")]
pub fn view<H: AutomationsHost + 'static>(s: &H, p: &opencode_ui::palette::Pal, cx: &rune::Cx<H>) -> Vec<rune::El> {
    split_bridge::view(s, p, cx)
}
pub use schedule::{Fields, fixture_next_run};
use schedule::{Kind, Problem, Unit};

pub const OVERLAY_ID: &str = "automations.edit";

#[derive(Default)]
pub enum Edit {
    #[default]
    Closed,
    Open(Box<Form>),
}

impl Edit {
    pub fn server(&self) -> Option<&ServerKey> {
        match self {
            Edit::Open(form) => Some(&form.server),
            Edit::Closed => None,
        }
    }
}

/// What the schedule part of the dialog edits. A new event trigger or action is authorized only
/// from a tool call in the watch's session (`Automation.update`), so an event watch keeps both.
pub enum Schedule {
    Timer {
        /// The kind the automation has now.
        saved: Kind,
        /// The trigger's own zone, kept on a new trigger.
        tz: Option<String>,
        /// The zone its cron runs in.
        zone: String,
        units: &'static [Unit],
    },
    Event {
        label: Rc<str>,
    },
}

pub enum Phase {
    Editing,
    Saving(ProbeToken),
    /// The server refused the last save, with its reason.
    Rejected(String),
    /// Escape or a press outside asked to close it with changes not saved.
    Discard,
}

pub struct Form {
    pub server: ServerKey,
    pub id: String,
    pub schedule: Schedule,
    pub phase: Phase,
    action: AutomationAction,
    initial: Initial,
}

/// The automation as the fields first wrote it, to send only what changed.
struct Initial {
    name: String,
    body: String,
    trigger: Option<AutomationTrigger>,
    ends: Option<String>,
}

impl Form {
    fn new(entry: &Entry, now: i64) -> (Form, Fields) {
        let row = &entry.row;
        let body = entry.action_body().to_string();
        let fields = Fields::new(row, &body, now);
        let schedule = match &row.trigger {
            AutomationTrigger::Event { .. } => Schedule::Event { label: Rc::clone(&entry.trigger) },
            AutomationTrigger::At { tz, .. } | AutomationTrigger::Every { tz, .. } | AutomationTrigger::Cron { tz, .. } => Schedule::Timer {
                saved: fields.kind,
                tz: tz.clone(),
                zone: row.tz.clone(),
                units: units(row, &fields),
            },
        };
        let trigger = match &schedule {
            Schedule::Timer { tz, .. } => fields.trigger(tz).ok(),
            Schedule::Event { .. } => None,
        };
        let initial = Initial { name: fields.name.text.clone(), body, trigger, ends: ends_text(&fields) };
        let form = Form { server: entry.server.clone(), id: row.id.clone(), schedule, phase: Phase::Editing, action: row.action.clone(), initial };
        (form, fields)
    }

    /// The changes to send (empty when nothing changed), or the first thing that blocks the save.
    pub fn changes(&self, f: &Fields, now: i64) -> Result<AutomationUpdate, Problem> {
        let name = f.name.text.trim();
        if name.is_empty() {
            return Err(Problem::NoName);
        }
        if f.body.text.trim().is_empty() {
            return Err(Problem::NoBody);
        }
        let trigger = self.trigger_change(f, now)?;
        let expires = self.ends_change(f, now)?;
        let action = self.body_changed(f).then(|| self.action_with(f.body.text.clone()));
        Ok(AutomationUpdate { name: (name != self.initial.name).then(|| name.to_owned()), trigger, action, expires })
    }

    /// A new trigger, `None` when the schedule is as it was.
    pub fn trigger_change(&self, f: &Fields, now: i64) -> Result<Option<AutomationTrigger>, Problem> {
        let Schedule::Timer { saved, tz, .. } = &self.schedule else { return Ok(None) };
        let made = match (f.trigger(tz), &self.initial.trigger) {
            (Ok(made), Some(was)) if made == *was => return Ok(None),
            // A one-time trigger whose time can't be read here stays as it is until one is picked.
            (Err(_), None) if f.kind == *saved => return Ok(None),
            (made, _) => made?,
        };
        f.check(now, matches!(self.action, AutomationAction::Code { .. }))?;
        Ok(Some(made))
    }

    /// A new end, `None` when it is as it was.
    pub fn ends_change(&self, f: &Fields, now: i64) -> Result<Option<AutomationExpiry>, Problem> {
        let text = ends_text(f);
        if text == self.initial.ends {
            return Ok(None);
        }
        match (text, f.ends_ms()) {
            (None, _) if !f.ends_on => Ok(Some(AutomationExpiry::Never)),
            (Some(at), Some(ms)) if ms > now => Ok(Some(AutomationExpiry::At(at))),
            (Some(_), Some(_)) => Err(Problem::Past),
            _ => Err(Problem::NoTime),
        }
    }

    pub fn body_changed(&self, f: &Fields) -> bool {
        f.body.text != self.initial.body
    }

    /// Whether a changed body needs approval the dialog can't give: a script, a command, or a
    /// prompt to a subagent, which the server authorizes again.
    pub fn needs_approval(&self) -> bool {
        matches!(
            self.action,
            AutomationAction::Code { .. } | AutomationAction::Shell { .. } | AutomationAction::Prompt { to: AutomationTarget::Subagent { .. }, .. }
        )
    }

    pub fn action(&self) -> &AutomationAction {
        &self.action
    }

    fn dirty(&self, f: &Fields, now: i64) -> bool {
        !matches!(self.changes(f, now), Ok(update) if update.is_empty())
    }

    fn action_with(&self, body: String) -> AutomationAction {
        match &self.action {
            AutomationAction::Prompt { to, .. } => AutomationAction::Prompt { prompt: body, to: to.clone() },
            AutomationAction::Code { args, .. } => AutomationAction::Code { code: body, args: args.clone() },
            AutomationAction::Shell { .. } => AutomationAction::Shell { command: body },
        }
    }
}

/// The dialog's title, for an event watch or a timer.
fn title(event: bool) -> &'static str {
    if event { t!("rune.automations.edit.eventTitle") } else { t!("rune.automations.edit.title") }
}

/// The end as the server reads it, `None` for no end.
fn ends_text(f: &Fields) -> Option<String> {
    f.ends_on.then(|| f.ends_ms().map(instant_input)).flatten()
}

/// The interval units on offer: seconds only for code, which may run every 15 seconds, or an
/// interval that is already in seconds.
fn units(row: &AutomationInfo, f: &Fields) -> &'static [Unit] {
    const ALL: &[Unit] = &[Unit::Seconds, Unit::Minutes, Unit::Hours, Unit::Days];
    let seconds = matches!(row.action, AutomationAction::Code { .. }) || (f.kind == Kind::Interval && f.unit == Unit::Seconds);
    if seconds { ALL } else { &ALL[1..] }
}

pub enum Event {
    Changed,
    Submit(ProbeToken),
    Saved { token: ProbeToken, row: Option<Box<AutomationInfo>> },
    Failed { token: ProbeToken, message: String },
    /// Escape or a press outside the dialog.
    Dismiss,
    KeepEditing,
    /// Cancel, or Discard once asked.
    Close,
}

pub enum Effect {
    None,
    Redraw,
    Send { server: ServerKey, id: String, update: Box<AutomationUpdate>, token: ProbeToken },
    Saved { server: ServerKey, id: String, row: Option<Box<AutomationInfo>> },
    Closed,
}

pub fn step(edit: &mut Edit, fields: &Fields, now: i64, event: Event) -> Effect {
    let Edit::Open(form) = edit else { return Effect::None };
    match event {
        Event::Changed => {
            if matches!(form.phase, Phase::Rejected(_)) {
                form.phase = Phase::Editing;
            }
            Effect::None
        }
        Event::Submit(token) => {
            if !matches!(form.phase, Phase::Editing | Phase::Rejected(_)) {
                return Effect::None;
            }
            let Ok(update) = form.changes(fields, now) else { return Effect::None };
            if update.is_empty() {
                *edit = Edit::Closed;
                return Effect::Closed;
            }
            form.phase = Phase::Saving(token.clone());
            Effect::Send { server: form.server.clone(), id: form.id.clone(), update: Box::new(update), token }
        }
        Event::Saved { token, row } => {
            if !matches!(&form.phase, Phase::Saving(cur) if *cur == token) {
                return Effect::None;
            }
            let (server, id) = (form.server.clone(), form.id.clone());
            *edit = Edit::Closed;
            Effect::Saved { server, id, row }
        }
        Event::Failed { token, message } => {
            if matches!(&form.phase, Phase::Saving(cur) if *cur == token) {
                form.phase = Phase::Rejected(message);
            }
            Effect::None
        }
        Event::Dismiss => match form.phase {
            Phase::Discard => {
                form.phase = Phase::Editing;
                Effect::Redraw
            }
            Phase::Saving(_) => Effect::None,
            Phase::Editing | Phase::Rejected(_) if form.dirty(fields, now) => {
                form.phase = Phase::Discard;
                Effect::Redraw
            }
            Phase::Editing | Phase::Rejected(_) => {
                *edit = Edit::Closed;
                Effect::Closed
            }
        },
        Event::KeepEditing => {
            if matches!(form.phase, Phase::Discard) {
                form.phase = Phase::Editing;
            }
            Effect::Redraw
        }
        Event::Close => {
            *edit = Edit::Closed;
            Effect::Closed
        }
    }
}

#[cfg(target_arch = "wasm32")]
static EDIT_FIELDS: opencode_kernel::Slot<Fields> = opencode_kernel::Slot::new_untracked_mut();

#[cfg(not(target_arch = "wasm32"))]
fn fields_ref(st: &super::State) -> Option<&Fields> {
    Some(&st.edit_fields)
}

#[cfg(target_arch = "wasm32")]
fn fields_ref(st: &super::State) -> Option<&Fields> {
    st.edit_fields.try_untracked(&EDIT_FIELDS)
}

#[cfg(not(target_arch = "wasm32"))]
fn fields_slot_mut(slot: &mut Fields) -> &mut Fields {
    slot
}

#[cfg(target_arch = "wasm32")]
fn fields_slot_mut(slot: &mut opencode_kernel::StateSlots) -> &mut Fields {
    slot.get_or_default_mut_untracked(&EDIT_FIELDS)
}

fn fields_mut_in(st: &mut super::State) -> &mut Fields {
    fields_slot_mut(&mut st.edit_fields)
}

#[cfg(not(target_arch = "wasm32"))]
fn set_fields(slot: &mut Fields, fields: Fields) {
    *slot = fields;
}

#[cfg(target_arch = "wasm32")]
fn set_fields(slot: &mut opencode_kernel::StateSlots, fields: Fields) {
    slot.insert(&EDIT_FIELDS, fields);
}

#[cfg(not(target_arch = "wasm32"))]
fn clear_fields(slot: &mut Fields) {
    *slot = Fields::default();
}

#[cfg(target_arch = "wasm32")]
fn clear_fields(slot: &mut opencode_kernel::StateSlots) {
    slot.clear();
}

pub fn dispatch(s: &mut dyn AutomationsHost, event: Event, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::dispatch(s, event, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    dispatch_impl(s, event, tx);
}

fn dispatch_impl(s: &mut dyn AutomationsHost, event: Event, tx: &mut Tx) {
    let now = s.now_ms();
    let st = s.automations_mut();
    if !matches!(st.edit, Edit::Open(_)) {
        return;
    }
    let effect = step(&mut st.edit, fields_slot_mut(&mut st.edit_fields), now, event);
    if matches!(effect, Effect::Saved { .. } | Effect::Closed) {
        clear_fields(&mut st.edit_fields);
    }
    match effect {
        Effect::None => {}
        Effect::Redraw => tx.instant(),
        Effect::Closed => tx.animated(),
        Effect::Send { server, id, update, token } => {
            if s.automations().fixture_mode {
                let row = source::fixture_edit(s, &server, &id, &update);
                dispatch_impl(s, Event::Saved { token, row }, tx);
                return;
            }
            if !source::send_edit(s, &server, id, *update, token.clone()) {
                let message = opencode_i18n::t!("common.requestFailed").to_owned();
                dispatch_impl(s, Event::Failed { token, message }, tx);
            }
        }
        Effect::Saved { server, id, row } => {
            source::apply_edit(s, &server, &id, row);
            tx.instant();
        }
    }
}

/// Opens the dialog on `entry`, its name focused.
pub fn open(s: &mut dyn AutomationsHost, entry: &Entry) {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::open(s, entry);
    }
    #[cfg(not(target_arch = "wasm32"))]
    open_impl(s, entry);
}

fn open_impl(s: &mut dyn AutomationsHost, entry: &Entry) {
    let (form, fields) = Form::new(entry, s.now_ms());
    let st = s.automations_mut();
    set_fields(&mut st.edit_fields, fields);
    st.edit = Edit::Open(Box::new(form));
}

/// Closes the dialog without asking, as Cancel does.
pub fn close(s: &mut dyn AutomationsHost, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::close(s, tx)
    }
    #[cfg(not(target_arch = "wasm32"))]
    close_impl(s, tx)
}

fn close_impl(s: &mut dyn AutomationsHost, tx: &mut Tx) -> bool {
    let open = matches!(s.automations().edit, Edit::Open(_));
    if open {
        dispatch_impl(s, Event::Close, tx);
    }
    open
}

/// Escape or a press outside: closes it, or asks first when there are changes.
pub fn dismiss(s: &mut dyn AutomationsHost, tx: &mut Tx) {
    dispatch(s, Event::Dismiss, tx);
}

pub fn keep_editing(s: &mut dyn AutomationsHost, tx: &mut Tx) {
    dispatch(s, Event::KeepEditing, tx);
}

pub fn submit(s: &mut dyn AutomationsHost, tx: &mut Tx) {
    dispatch(s, Event::Submit(ProbeToken::new()), tx);
}

pub fn changed(s: &mut dyn AutomationsHost, tx: &mut Tx) {
    dispatch(s, Event::Changed, tx);
}

/// A field changed where its hook has no `Tx`; a change only ever clears a refusal.
pub fn touched(s: &mut dyn AutomationsHost) {
    let now = s.now_ms();
    let st = s.automations_mut();
    if matches!(st.edit, Edit::Open(_)) {
        step(&mut st.edit, fields_slot_mut(&mut st.edit_fields), now, Event::Changed);
    }
}

/// Switches the timer to `Kind::ALL[i]`.
pub fn pick(s: &mut dyn AutomationsHost, i: usize, tx: &mut Tx) {
    let Some(next) = Kind::ALL.get(i).copied() else { return };
    fields_mut(s).switch(next);
    changed(s, tx);
}

/// Switches the interval to the dialog's `i`th unit.
pub fn pick_unit(s: &mut dyn AutomationsHost, i: usize, tx: &mut Tx) {
    let st = s.automations_mut();
    let Edit::Open(form) = &st.edit else { return };
    let Schedule::Timer { units, .. } = &form.schedule else { return };
    let Some(unit) = units.get(i).copied() else { return };
    fields_slot_mut(&mut st.edit_fields).unit = unit;
    changed(s, tx);
}

/// Turns cron weekday `day` (0 is Sunday) on or off.
pub fn toggle_day(s: &mut dyn AutomationsHost, day: usize, tx: &mut Tx) {
    if let Some(on) = fields_mut(s).days.get_mut(day) {
        *on = !*on;
    }
    changed(s, tx);
}

pub fn set_ends(s: &mut dyn AutomationsHost, on: bool, tx: &mut Tx) {
    fields_mut(s).ends_on = on;
    changed(s, tx);
}

pub fn fields_mut(s: &mut dyn AutomationsHost) -> &mut Fields {
    fields_mut_in(s.automations_mut())
}