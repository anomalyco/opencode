//! The detail of one automation: its status, schedule, directory, action and last output, with the keys that apply.

use opencode_api::generated::{AutomationInfo, AutomationOutcome};
use opencode_plugin::abi::{Action, Node, Panel, PanelAction, PanelBind, PanelSize, Span};
use opencode_util::time::Zone;

use super::format::{self, Tone};
use super::{DELETE, DELETE_KEY, FIX, RUN, SESSION, TOGGLE};

pub const PANEL: &str = "automation";

/// A key of the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Session,
    Fix,
    Run,
    Pause,
    Resume,
    Delete,
}

/// The keys that apply to `automation`: open the session the last run used, fix a failed run in a new session, and the
/// list's actions the row offers.
pub fn keys(automation: &AutomationInfo) -> Vec<Key> {
    let offered = format::offered(automation);
    [
        (Key::Session, format::run_session(automation).is_some()),
        (Key::Fix, automation.last_outcome == Some(AutomationOutcome::Failed)),
        (Key::Run, offered.run),
        (Key::Pause, offered.pause),
        (Key::Resume, offered.resume),
        (Key::Delete, offered.delete),
    ]
    .into_iter()
    .filter_map(|(key, applies)| applies.then_some(key))
    .collect()
}

/// What the panel shows beside the automation.
pub struct Shown<'a> {
    /// The automation's directory as the user reads it.
    pub directory: String,
    /// Its delete waits for a second press.
    pub armed: bool,
    /// The server's answer to the last action it refused.
    pub refused: Option<&'a str>,
}

/// The goal panel's shape: the status line, the schedule with the next run, the directory, what it does, and the last
/// output, which scrolls with the body.
pub fn panel(automation: &AutomationInfo, now: f64, zone: Zone, shown: Shown) -> Panel {
    let id = automation.id.as_str();
    let (status, tone) = format::status(automation, now, zone);
    let mut lines = vec![
        Node::text([Span::new(status)]).fg(match tone {
            Tone::Muted => "text.muted",
            Tone::Warning => "text.feedback.warning.base",
            Tone::Error => "text.feedback.error.base",
        }),
        Node::text([Span::new(format::schedule_with_next(automation, now, zone))]).fg("text.base"),
        Node::text([Span::new(shown.directory)]).fg("text.muted"),
        Node::text([Span::new(format::action(automation, 300))]).fg("text.base"),
    ];
    if let Some(refused) = shown.refused {
        lines.push(Node::text([Span::new(refused)]).fg("text.feedback.error.base"));
    }
    let mut body = vec![Node::column(lines)];
    match automation.last_output.as_deref().map(str::trim_end).filter(|output| !output.trim().is_empty()) {
        Some(output) => body.push(Node::column(vec![
            Node::text([Span::new("Last output")]).fg("text.muted"),
            Node::text([Span::new(output)]).fg("text.base"),
        ])),
        None if automation.run_count == 0 => body.push(Node::text([Span::new("No runs yet")]).fg("text.muted")),
        None => {}
    }
    let keys: Vec<(&str, String, &str, &str)> = keys(automation)
        .into_iter()
        .map(|key| match key {
            Key::Session => ("o", "open session".to_owned(), "Open the last run's session", SESSION),
            Key::Fix => ("f", "fix in session".to_owned(), "Fix it in a new session", FIX),
            Key::Run => ("ctrl+r", "run now".to_owned(), "Run now", RUN),
            Key::Pause => ("space", "pause".to_owned(), "Pause", TOGGLE),
            Key::Resume => ("space", "resume".to_owned(), "Resume", TOGGLE),
            Key::Delete if shown.armed => (DELETE_KEY, format!("press {DELETE_KEY} again to delete"), "Delete", DELETE),
            Key::Delete => (DELETE_KEY, "delete".to_owned(), "Delete", DELETE),
        })
        .collect();
    let actions = keys.iter().map(|(key, title, _, name)| PanelAction {
        title: title.clone(),
        key: Some((*key).to_owned()),
        color: (*name == DELETE && shown.armed).then_some("text.action.destructive.base".into()),
        close: false,
        action: Action::command(*name).input(id),
    });
    let binds = keys.iter().map(|(key, _, title, name)| PanelBind {
        key: (*key).to_owned(),
        title: (*title).to_owned(),
        action: Action::command(*name).input(id),
    });
    Panel::new(PANEL.to_owned(), vec![Span::new(automation.name.clone())], Node::column(body).gap(1))
        .size(PanelSize::Large)
        .actions(actions)
        .binds(binds)
        .fit_screen()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::automations::format::tests::automation;
    use opencode_api::generated::{AutomationStatus, AutomationTrigger};
    use opencode_util::rng::SplitMix64;

    #[test]
    fn the_panel_binds_exactly_the_keys_that_apply() {
        let mut rng = SplitMix64(17);
        for id in 0..3000 {
            let mut row = automation(&mut rng, id);
            if rng.below(10) == 0 {
                row.status = AutomationStatus::Unknown("archived".into());
            }
            let (active, paused) = (row.status == AutomationStatus::Active, row.status == AutomationStatus::Paused);
            let event = matches!(row.trigger, AutomationTrigger::Event(_));
            let keys = keys(&row);
            let has = |key| keys.contains(&key);
            assert_eq!(has(Key::Run), active && !event, "{:?} {:?}", row.status, row.trigger);
            assert_eq!((has(Key::Pause), has(Key::Resume), has(Key::Delete)), (active, paused, true));
            assert_eq!(has(Key::Session), format::run_session(&row).is_some());
            assert_eq!(has(Key::Fix), row.last_outcome == Some(AutomationOutcome::Failed));
            let shown = Shown { directory: String::new(), armed: rng.below(2) == 0, refused: None };
            let panel = panel(&row, 0.0, Zone::Fixed(0), shown);
            assert_eq!((panel.binds.len(), panel.actions.len()), (keys.len(), keys.len()));
        }
    }
}
