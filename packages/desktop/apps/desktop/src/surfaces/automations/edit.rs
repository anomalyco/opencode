//! Edit automation: the form, its save machine, and the changes it sends
//! (`PATCH /api/experimental/automation/:id`, `Automation.Update`).

use std::rc::Rc;

use opencode_kit::model::{AutomationAction, AutomationExpiry, AutomationInfo, AutomationTrigger, AutomationUpdate};
use opencode_kit::servers::ServerKey;
use rune::{TextEdit, Tx};

use crate::App;

use super::AUTOMATIONS;
use super::format::{at_trigger_instant, instant_input};
use super::source::{self, Entry, ProbeToken};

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

/// How a timer runs: the segments of the dialog's schedule control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Once,
    Every,
    Cron,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Once, Kind::Every, Kind::Cron];

    pub fn index(self) -> usize {
        self as usize
    }
}

/// The schedule as the dialog edits it. A new event trigger or action is authorized only from a
/// tool call in the watch's session (`Automation.update`), so an event watch keeps both here.
pub enum Schedule {
    Timer {
        kind: Kind,
        /// The kind the automation has now.
        saved: Kind,
        /// The trigger's own zone, kept on a new trigger.
        tz: Option<String>,
        /// The zone its times are read in.
        zone: String,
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
}

pub struct Form {
    pub server: ServerKey,
    pub id: String,
    pub schedule: Schedule,
    pub name: TextEdit,
    /// One field per [`Kind`], so switching kinds keeps what was typed in each.
    pub when: [TextEdit; 3],
    pub body: TextEdit,
    pub ends: TextEdit,
    pub phase: Phase,
    action: AutomationAction,
    initial: Initial,
}

/// The fields as they opened, to send only what changed.
struct Initial {
    name: String,
    when: String,
    body: String,
    ends: String,
}

impl Form {
    fn new(entry: &Entry) -> Form {
        let row = &entry.row;
        let timer = |kind: Kind, tz: &Option<String>| Schedule::Timer { kind, saved: kind, tz: tz.clone(), zone: row.tz.clone() };
        let (schedule, when) = match &row.trigger {
            AutomationTrigger::At { at, tz } => (timer(Kind::Once, tz), at_input(row, at)),
            AutomationTrigger::Every { every, tz } => (timer(Kind::Every, tz), every.clone()),
            AutomationTrigger::Cron { cron, tz } => (timer(Kind::Cron, tz), cron.clone()),
            AutomationTrigger::Event { .. } => (Schedule::Event { label: Rc::clone(&entry.trigger) }, String::new()),
        };
        let mut fields: [TextEdit; 3] = Default::default();
        if let Schedule::Timer { kind, .. } = &schedule {
            fields[kind.index()] = TextEdit::new(&when);
        }
        let initial = Initial {
            name: row.name.trim().to_owned(),
            when,
            body: entry.action_body().to_string(),
            ends: row.expires.map(instant_input).unwrap_or_default(),
        };
        let mut name = TextEdit::new(&initial.name);
        name.focused = true;
        Form {
            server: entry.server.clone(),
            id: row.id.clone(),
            schedule,
            name,
            when: fields,
            body: TextEdit::new(&initial.body),
            ends: TextEdit::new(&initial.ends),
            phase: Phase::Editing,
            action: row.action.clone(),
            initial,
        }
    }

    /// The changes to send (empty when nothing changed), or `None` while a required field is blank.
    pub fn update(&self) -> Option<AutomationUpdate> {
        let name = self.name.text.trim();
        let body = self.body.text.as_str();
        if name.is_empty() || body.trim().is_empty() {
            return None;
        }
        let trigger = match &self.schedule {
            Schedule::Timer { kind, saved, tz, .. } => {
                let value = self.when[kind.index()].text.trim();
                if value.is_empty() {
                    return None;
                }
                let (value, tz) = (value.to_owned(), tz.clone());
                (kind != saved || value != self.initial.when).then(|| match kind {
                    Kind::Once => AutomationTrigger::At { at: value, tz },
                    Kind::Every => AutomationTrigger::Every { every: value, tz },
                    Kind::Cron => AutomationTrigger::Cron { cron: value, tz },
                })
            }
            Schedule::Event { .. } => None,
        };
        let action = (body != self.initial.body).then(|| match &self.action {
            AutomationAction::Prompt { to, .. } => AutomationAction::Prompt { prompt: body.to_owned(), to: to.clone() },
            AutomationAction::Code { args, .. } => AutomationAction::Code { code: body.to_owned(), args: args.clone() },
            AutomationAction::Shell { .. } => AutomationAction::Shell { command: body.to_owned() },
        });
        let ends = self.ends.text.trim();
        Some(AutomationUpdate {
            name: (name != self.initial.name).then(|| name.to_owned()),
            trigger,
            action,
            expires: (ends != self.initial.ends).then(|| match ends {
                "" => AutomationExpiry::Never,
                at => AutomationExpiry::At(at.to_owned()),
            }),
        })
    }

    pub fn action(&self) -> &AutomationAction {
        &self.action
    }
}

/// A one-time trigger the server stored as a UTC instant (it does for "in 10 minutes") reads
/// better in local time with its offset; a wall-clock time stays as written.
fn at_input(row: &AutomationInfo, at: &str) -> String {
    match at_trigger_instant(row) {
        Some(ms) if at.ends_with(['Z', 'z']) => instant_input(ms),
        _ => at.to_owned(),
    }
}

pub enum Event {
    Changed,
    Submit(ProbeToken),
    Saved { token: ProbeToken, row: Option<Box<AutomationInfo>> },
    Failed { token: ProbeToken, message: String },
    Close,
}

pub enum Effect {
    None,
    Send { server: ServerKey, id: String, update: Box<AutomationUpdate>, token: ProbeToken },
    Saved { server: ServerKey, id: String, row: Option<Box<AutomationInfo>> },
    Closed,
}

pub fn step(edit: &mut Edit, event: Event) -> Effect {
    let Edit::Open(form) = edit else { return Effect::None };
    match event {
        Event::Changed => {
            if matches!(form.phase, Phase::Rejected(_)) {
                form.phase = Phase::Editing;
            }
            Effect::None
        }
        Event::Submit(token) => {
            if matches!(form.phase, Phase::Saving(_)) {
                return Effect::None;
            }
            let Some(update) = form.update() else { return Effect::None };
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
        Event::Close => {
            *edit = Edit::Closed;
            Effect::Closed
        }
    }
}

pub fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    match step(&mut s.kernel.slots.get_mut(&AUTOMATIONS).edit, event) {
        Effect::None => {}
        Effect::Send { server, id, update, token } => {
            if s.kernel.slots.get(&AUTOMATIONS).fixture_mode {
                let row = source::fixture_edit(s, &server, &id, &update);
                dispatch(s, Event::Saved { token, row }, tx);
                return;
            }
            if !source::send_edit(s, &server, id, *update, token.clone()) {
                let message = opencode_i18n::t!("common.requestFailed").to_owned();
                dispatch(s, Event::Failed { token, message }, tx);
            }
        }
        Effect::Saved { server, id, row } => {
            source::apply_edit(s, &server, &id, row);
            tx.instant();
        }
        Effect::Closed => tx.instant(),
    }
}

/// Opens the dialog on `entry`, its name focused.
pub fn open(s: &mut App, entry: &Entry) {
    s.kernel.slots.get_mut(&AUTOMATIONS).edit = Edit::Open(Box::new(Form::new(entry)));
}

pub fn close(s: &mut App, tx: &mut Tx) -> bool {
    let open = matches!(s.kernel.slots.get(&AUTOMATIONS).edit, Edit::Open(_));
    if open {
        dispatch(s, Event::Close, tx);
    }
    open
}

pub fn submit(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Submit(ProbeToken::new()), tx);
}

pub fn changed(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Changed, tx);
}

/// Switches the timer to `Kind::ALL[i]`.
pub fn pick(s: &mut App, i: usize, tx: &mut Tx) {
    let Some(next) = Kind::ALL.get(i).copied() else { return };
    if let Some(Form { schedule: Schedule::Timer { kind, .. }, .. }) = form_mut(s) {
        *kind = next;
    }
    dispatch(s, Event::Changed, tx);
}

pub fn form_mut(s: &mut App) -> Option<&mut Form> {
    match &mut s.kernel.slots.get_mut(&AUTOMATIONS).edit {
        Edit::Open(form) => Some(form),
        Edit::Closed => None,
    }
}
