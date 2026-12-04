//! Built-in list of the server's automations for the current directory's project, behind the `automations`
//! experiment.

use opencode_api::client::Client;
use opencode_api::generated::{AutomationInfo, ExperimentalAutomationListInput};
use opencode_plugin::abi::{self, Action, Command, Dialog, Host, PanelSize, RequestId, Select, SelectOption, Span};
use opencode_util::time::{self, Zone};

use super::fetch::{data, fetch_of};

use crate::prelude::*;

pub mod format;

use format::Tone;

pub const ID: &str = "opencode.automations";
/// The experiment that shows `/automations`.
pub const EXPERIMENT: &str = "automations";
const OPEN: &str = "automations.list";
/// The host tells the plugin whether the experiment is on, with `on` or `off` as the input.
const FOLLOW: &str = "opencode.automations.experiment";
const PICK: &str = "opencode.automations.pick";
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
}

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    let state = Rc::new(State::default());
    let command = Command::new(OPEN).title("Automations").group("System").slash("automations").palette().disabled();
    let opened = state.clone();
    setup.command(command, move |host, _| {
        *opened.directory.borrow_mut() = host.info().location.directory;
        opened.list.replace(None);
        host.dialog(Dialog::Select(list(&opened)));
        opened.fetch(host);
    });
    setup.command(Command::new(FOLLOW), |host, input| host.set_enabled(OPEN, input == Some("on")));
    // Picking a row does nothing yet: the list is read-only.
    setup.command(Command::new(PICK), |_, _| {});
    setup.on_reply(move |host, id, reply| {
        if state.asked.get() != Some(id) {
            return;
        }
        state.asked.set(None);
        state.list.replace(Some(data::<Vec<AutomationInfo>>(reply)));
        if host.dialog_open(LIST) {
            host.dialog(Dialog::Select(list(&state)));
        }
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
        Some(Err(error)) => Span::new(format!("Could not load automations: {}", error.lines().next().unwrap_or("")))
            .fg("text.feedback.error.base"),
    };
    let options = rows.iter().map(|automation| option(automation, now, zone)).collect();
    Select::new("Automations", options, Action::Command { name: PICK.to_owned(), input: None })
        .key(LIST)
        .size(PanelSize::Large)
        .empty(empty)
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
