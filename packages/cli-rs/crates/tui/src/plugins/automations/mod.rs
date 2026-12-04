//! Built-in list of the server's automations for the current directory's project, behind the `automations`
//! experiment: pause, resume, run now and delete on a row, and its detail on enter.

use opencode_api::client::{Call, Client};
use opencode_api::generated::{
    AutomationID, AutomationInfo, ExperimentalAutomationDeleteInput, ExperimentalAutomationListInput,
    ExperimentalAutomationPauseInput, ExperimentalAutomationResumeInput, ExperimentalAutomationRunInput,
};
use opencode_plugin::abi::{
    self, Action, Command, ComposerEdit, Dialog, Gutter, Host, PanelSize, RequestId, Route, Select, SelectAction,
    SelectOption, Span,
};
use opencode_util::time::{self, Zone};

use super::fetch::{data, fetch_of};

use crate::prelude::*;

pub mod detail;
pub mod format;

use format::{Offered, Tone};

pub const ID: &str = "opencode.automations";
/// The experiment that shows `/automations`.
pub const EXPERIMENT: &str = "automations";
const OPEN: &str = "automations.list";
/// The host tells the plugin whether the experiment is on, with `on` or `off` as the input.
const FOLLOW: &str = "opencode.automations.experiment";
const PICK: &str = "opencode.automations.pick";
const TOGGLE: &str = "opencode.automations.toggle";
const RUN: &str = "opencode.automations.run";
const DELETE: &str = "opencode.automations.delete";
const DELETE_KEY: &str = "ctrl+d";
const SESSION: &str = "opencode.automations.session";
const FIX: &str = "opencode.automations.fix";
const BACK: &str = "opencode.automations.back";
const LIST: &str = "automations";

pub fn plugin() -> abi::Plugin {
    abi::Plugin { id: ID, setup }
}

/// Tells the plugin whether the experiment is on: a built-in plugin cannot read it, and its command starts disabled.
/// The host calls it as the plugins change, which covers their activation, and as the settings change.
pub fn tell(tui: &Tui) {
    let on = tui.settings.experiment(EXPERIMENT);
    tui.keymap.dispatch(FOLLOW, Some(if on { "on" } else { "off" }));
}

#[derive(Default)]
struct State {
    directory: RefCell<String>,
    /// The newest list request; a reply to an older one is dropped.
    asked: Cell<Option<RequestId>>,
    /// The list, or why the server did not give it; `None` until it answers.
    list: RefCell<Option<Result<Vec<AutomationInfo>, String>>>,
    /// The rows with an action in flight, by request.
    acting: RefCell<HashMap<RequestId, String>>,
    /// The row whose delete waits for a second press.
    armed: RefCell<Option<String>>,
    /// The server's answer to the last action it refused.
    refused: RefCell<Option<String>>,
    /// The automation whose detail shows.
    detail: RefCell<Option<String>>,
}

#[derive(Clone, Copy)]
enum Act {
    Pause,
    Resume,
    Run,
    Delete,
}

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    let state = Rc::new(State::default());
    let command = Command::new(OPEN).title("Automations").group("System").slash("automations").palette().disabled();
    let opened = state.clone();
    setup.command(command, move |host, _| {
        *opened.directory.borrow_mut() = host.info().location.directory;
        opened.list.replace(None);
        opened.armed.replace(None);
        opened.refused.replace(None);
        opened.detail.replace(None);
        host.dialog(Dialog::Select(list(&opened)));
        opened.fetch(host);
    });
    setup.command(Command::new(FOLLOW), |host, input| host.set_enabled(OPEN, input == Some("on")));
    let picked = state.clone();
    setup.command(Command::new(PICK), move |host, key| {
        if let Some(row) = picked.row(host, key) {
            picked.armed.replace(None);
            picked.refused.replace(None);
            picked.detail.replace(Some(row.id.0));
            picked.show(host);
        }
    });
    // Escape on the detail, and nothing else, brings the list back: what leaves the detail for a session clears it first.
    let back = state.clone();
    setup.command(Command::new(BACK), move |host, _| {
        if back.detail.take().is_some() {
            back.armed.replace(None);
            back.refused.replace(None);
            host.dialog(Dialog::Select(list(&back)));
        }
    });
    let session = state.clone();
    setup.command(Command::new(SESSION), move |host, key| {
        if let Some(id) = session.row(host, key).as_ref().and_then(format::run_session) {
            session.leave(host);
            host.navigate(Route::Session { id });
        }
    });
    let fix = state.clone();
    setup.command(Command::new(FIX), move |host, key| {
        if let Some(row) = fix.row(host, key) {
            fix.leave(host);
            host.navigate(Route::Home);
            host.edit_composer(ComposerEdit::Set { text: format::fix_prompt(&row) });
        }
    });
    for (name, act) in [(TOGGLE, None), (RUN, Some(Act::Run)), (DELETE, Some(Act::Delete))] {
        let state = state.clone();
        setup.command(Command::new(name), move |host, key| {
            if let Some(row) = state.row(host, key) {
                state.act(host, &row, act);
            }
        });
    }
    setup.on_reply(move |host, id, reply| {
        if state.asked.get() == Some(id) {
            state.asked.set(None);
            state.list.replace(Some(data::<Vec<AutomationInfo>>(reply)));
        } else if state.acting.borrow_mut().remove(&id).is_some() {
            if let Err(error) = reply {
                state.refused.replace(Some(error));
            }
            state.fetch(host);
        } else {
            return;
        }
        state.show(host);
    });
    Ok(())
}

impl State {
    fn fetch(&self, host: &dyn Host) {
        let input =
            ExperimentalAutomationListInput { session_id: None, directory: Some(self.directory.borrow().clone()) };
        let call = Client::experimental_automation_list_call(&input).expect("the list input encodes");
        match host.try_fetch(fetch_of(call)) {
            Ok(id) => self.asked.set(Some(id)),
            Err(error) => drop(self.list.replace(Some(Err(error)))),
        }
    }

    /// Runs `act` on `row` if the row offers it; `None` pauses an active row and resumes a paused one. A delete runs on
    /// the second press on the same row.
    fn act(&self, host: &dyn Host, row: &AutomationInfo, act: Option<Act>) {
        let offered = format::offered(row);
        let act = match act {
            None if offered.pause => Act::Pause,
            None if offered.resume => Act::Resume,
            Some(Act::Run) if offered.run => Act::Run,
            Some(Act::Delete) if offered.delete => Act::Delete,
            _ => return,
        };
        let id = row.id.as_str().to_owned();
        let busy = self.acting.borrow().values().any(|acting| *acting == id);
        let armed = self.armed.replace(None).is_some_and(|armed| armed == id);
        self.refused.replace(None);
        if busy {
            return self.show(host);
        }
        if matches!(act, Act::Delete) && !armed {
            self.armed.replace(Some(id));
            return self.show(host);
        }
        match host.try_fetch(fetch_of(call(act, row.id.clone()))) {
            Ok(request) => drop(self.acting.borrow_mut().insert(request, id)),
            Err(error) => drop(self.refused.replace(Some(error))),
        }
        self.show(host);
    }

    /// The row `key` names, while the list or its detail shows.
    fn row(&self, host: &dyn Host, key: Option<&str>) -> Option<AutomationInfo> {
        let key = key.filter(|_| host.dialog_open(LIST) || host.dialog_open(detail::PANEL))?;
        let list = self.list.borrow();
        list.as_ref()?.as_ref().ok()?.iter().find(|row| row.id.as_str() == key).cloned()
    }

    /// Closes the detail for somewhere else, without bringing the list back.
    fn leave(&self, host: &dyn Host) {
        self.detail.replace(None);
        host.dialog(Dialog::Close { key: String::new() });
    }

    /// Shows the detail again, or the list once its automation is gone; else the list while it is open, in place, with
    /// its filter and selection.
    fn show(&self, host: &dyn Host) {
        let shown = self.detail.borrow().clone();
        let Some(id) = shown else {
            if host.dialog_open(LIST) {
                host.dialog(Dialog::Select(list(self)));
            }
            return;
        };
        let row = self.list.borrow().iter().flatten().flatten().find(|row| row.id.as_str() == id).cloned();
        let Some(row) = row else {
            self.detail.replace(None);
            return host.dialog(Dialog::Select(list(self)));
        };
        let refused = self.refused.borrow();
        let shown = detail::Shown {
            directory: tilde(&row.directory),
            armed: self.armed.borrow().as_deref() == Some(id.as_str()),
            refused: refused.as_deref().map(first_line),
        };
        let panel = detail::panel(&row, time::now_ms() as f64, Zone::Local, shown);
        host.dialog(Dialog::Dismissable {
            dialog: Box::new(Dialog::Panel(panel)),
            dismissed: Action::Command { name: BACK.to_owned(), input: None },
        });
    }
}

/// `directory` with the home directory as `~`.
fn tilde(directory: &str) -> String {
    let home = std::env::home_dir();
    match home.as_deref().and_then(|home| std::path::Path::new(directory).strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => directory.to_owned(),
    }
}

fn call(act: Act, automation_id: AutomationID) -> Call {
    match act {
        Act::Pause => Client::experimental_automation_pause_call(&ExperimentalAutomationPauseInput { automation_id }),
        Act::Resume => {
            Client::experimental_automation_resume_call(&ExperimentalAutomationResumeInput { automation_id })
        }
        Act::Run => Client::experimental_automation_run_call(&ExperimentalAutomationRunInput { automation_id }),
        Act::Delete => {
            Client::experimental_automation_delete_call(&ExperimentalAutomationDeleteInput { automation_id })
        }
    }
    .expect("the automation inputs encode")
}

fn list(state: &State) -> Select {
    let (now, zone) = (time::now_ms() as f64, Zone::Local);
    let list = state.list.borrow();
    let mut rows: Vec<&AutomationInfo> = list.iter().flatten().flatten().collect();
    rows.sort_by(|a, b| format::order(a, b));
    let empty = match &*list {
        None => Span::new("Loading automations…").fg("text.muted"),
        Some(Ok(_)) => Span::new("No automations in this project").fg("text.muted"),
        // The server turns automations off with a 403 whose message says so.
        Some(Err(error)) if error.contains("Automations are disabled") => {
            Span::new("Automations are turned off on the server").fg("text.muted")
        }
        Some(Err(error)) => {
            Span::new(format!("Could not load automations: {}", first_line(error))).fg("text.feedback.error.base")
        }
    };
    let armed = state.armed.borrow().clone();
    let acting: Vec<String> = state.acting.borrow().values().cloned().collect();
    let options = rows
        .iter()
        .map(|automation| {
            let id = automation.id.as_str();
            let mut option = option(automation, now, zone)
                .maybe(acting.iter().any(|acting| acting == id).then_some(Gutter::Spinner), SelectOption::gutter);
            if armed.as_deref() == Some(id) {
                option.title = format!("Press {DELETE_KEY} again to confirm");
            }
            option
        })
        .collect();
    // Each action shows on the rows that offer it, so the footer lists only the keys of the highlighted row.
    let except = |offers: fn(&Offered) -> bool| -> Vec<String> {
        rows.iter().filter(|row| !offers(&format::offered(row))).map(|row| row.id.as_str().to_owned()).collect()
    };
    let action = |title: &str, key: &str, name: &str, hidden: Vec<String>| SelectAction {
        title: title.to_owned(),
        key: Some(key.to_owned()),
        action: Action::Command { name: name.to_owned(), input: None },
        hidden,
        primary: None,
        rowless: false,
        command: None,
        disabled: false,
        hidden_all: false,
    };
    let actions = vec![
        action("pause", "space", TOGGLE, except(|offered| offered.pause)),
        action("resume", "space", TOGGLE, except(|offered| offered.resume)),
        action("run now", "ctrl+r", RUN, except(|offered| offered.run)),
        action("delete", DELETE_KEY, DELETE, except(|offered| offered.delete)),
    ];
    Select::new("Automations", options, Action::Command { name: PICK.to_owned(), input: None })
        .key(LIST)
        .size(PanelSize::Large)
        .empty(empty)
        .actions(actions)
        .maybe(
            state.refused.borrow().as_deref().map(|error| Span::new(first_line(error)).fg("text.feedback.error.base")),
            Select::note,
        )
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

fn option(automation: &AutomationInfo, now: f64, zone: Zone) -> SelectOption {
    let schedule = format::schedule(automation, zone);
    let note = format::note(automation, now, zone);
    SelectOption::new(automation.name.clone(), automation.id.as_str())
        .category(format::section(&automation.status).1)
        .description(schedule.clone())
        .search_text(schedule)
        .maybe(note.as_ref().map(|(text, _)| text.clone()), SelectOption::footer)
        .maybe(
            note.map(|(_, tone)| match tone {
                Tone::Muted => "text.muted",
                Tone::Warning => "text.feedback.warning.base",
                Tone::Error => "text.feedback.error.base",
            }),
            SelectOption::footer_color,
        )
}
