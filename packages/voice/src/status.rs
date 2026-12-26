//! What the session is doing, kept from its event stream so the voice can answer at once.

use std::collections::HashMap;

use serde_json::Value;

use crate::speech::spoken;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Decision {
    Command,
    Edit,
    Other,
    Question,
}

impl Decision {
    pub fn from_action(action: &str) -> Self {
        match action {
            "shell" | "bash" | "execute" => Self::Command,
            "edit" | "write" | "patch" => Self::Edit,
            _ => Self::Other,
        }
    }

    pub fn ask(self) -> &'static str {
        match self {
            Self::Command => "I need your OK to run a command.",
            Self::Edit => "I need your OK to change a file.",
            Self::Other => "I need your OK for the next step.",
            Self::Question => "I have a question for you.",
        }
    }
}

/// What the server says about the session on the call.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerEvent {
    Connected {
        working: bool,
    },
    Disconnected,
    Started,
    Succeeded,
    Failed,
    Interrupted {
        by_user: bool,
    },
    TextStarted,
    TextDelta(String),
    TextEnded(String),
    ToolNamed {
        id: String,
        name: String,
    },
    ToolCalled {
        id: String,
        input: Value,
    },
    ToolEnded {
        id: String,
    },
    /// `helper` is the helper session that asks, when it isn't the session on the call.
    DecisionAsked {
        id: String,
        helper: Option<String>,
        decision: Decision,
    },
    DecisionDone {
        id: String,
        refused: bool,
    },
    /// The run that asked is over. The server doesn't close its open approvals one by one.
    DecisionsGone {
        helper: Option<String>,
    },
}

#[derive(Debug)]
struct Pending {
    id: String,
    helper: Option<String>,
    decision: Decision,
}

#[derive(Debug, Default)]
pub struct Tracker {
    working_since: Option<u64>,
    ended: Option<&'static str>,
    names: HashMap<String, String>,
    running: Vec<(String, String)>,
    last_activity: String,
    edited: Vec<String>,
    pending: Vec<Pending>,
    reported: String,
}

impl Tracker {
    pub fn working(&self) -> bool {
        self.working_since.is_some()
    }

    /// An approval or a question is open on the screen.
    pub fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn asked(&self, id: &str) -> bool {
        self.pending.iter().any(|pending| pending.id == id)
    }

    pub fn worked_ms(&self, now: u64) -> u64 {
        self.working_since.map_or(0, |since| now.saturating_sub(since))
    }

    pub fn apply(&mut self, event: &ServerEvent, now: u64) {
        match event {
            ServerEvent::Connected { working } => {
                self.pending.clear();
                match (working, self.working()) {
                    (true, false) => self.begin(now),
                    (false, true) => self.end("finished"),
                    _ => {}
                }
            }
            ServerEvent::Started if !self.working() => self.begin(now),
            ServerEvent::Succeeded => self.end("finished"),
            ServerEvent::Failed => self.end("ran into an error"),
            ServerEvent::Interrupted { .. } => self.end("was stopped"),
            ServerEvent::ToolNamed { id, name } => {
                self.names.insert(id.clone(), name.clone());
            }
            ServerEvent::ToolCalled { id, input } => {
                let name = self.names.get(id).map_or("", String::as_str);
                if matches!(name, "edit" | "write" | "patch")
                    && let Some(file) = file(input)
                    && !self.edited.contains(&file)
                {
                    self.edited.push(file);
                }
                self.last_activity = describe(name, input);
                self.running.push((id.clone(), self.last_activity.clone()));
            }
            ServerEvent::ToolEnded { id } => {
                self.names.remove(id);
                self.running.retain(|(running, _)| running != id);
            }
            ServerEvent::DecisionAsked { id, helper, decision } if !self.asked(id) => {
                self.pending.push(Pending { id: id.clone(), helper: helper.clone(), decision: *decision })
            }
            ServerEvent::DecisionDone { id, .. } => self.pending.retain(|pending| pending.id != *id),
            ServerEvent::DecisionsGone { helper } => self.pending.retain(|pending| pending.helper != *helper),
            _ => {}
        }
    }

    fn begin(&mut self, now: u64) {
        *self = Self { working_since: Some(now), pending: std::mem::take(&mut self.pending), ..Self::default() };
    }

    /// A helper in the background can outlast the run that started it, and still wait for the user.
    fn end(&mut self, how: &'static str) {
        let mut pending = std::mem::take(&mut self.pending);
        pending.retain(|pending| pending.helper.is_some());
        *self = Self { ended: Some(how), pending, ..Self::default() };
    }

    /// The answer to "how is it going?".
    pub fn answer(&self, now: u64) -> String {
        if let Some(Pending { decision, .. }) = self.pending.first() {
            return format!("I'm waiting for you. {} It's on your screen.", decision.ask());
        }
        if !self.working() {
            return match self.ended {
                Some(how) => format!("I'm not working on anything now. The last task {how}."),
                None => "I'm not working on anything right now. What would you like to do?".into(),
            };
        }
        let mut text = match self.worked_ms(now) / 1_000 {
            0..10 => "I've just started.".to_string(),
            seconds @ 10..55 => format!("I'm still on it, {} seconds in.", seconds / 10 * 10),
            55..90 => "I'm still on it, about a minute in.".into(),
            seconds => format!("I'm still on it, about {} minutes in.", (seconds + 30) / 60),
        };
        if let Some(doing) = self.doing() {
            text.push_str(&format!(" Right now I'm {doing}."));
        }
        match self.edited.as_slice() {
            [] => {}
            [one] => text.push_str(&format!(" So far I've changed {one}.")),
            many => text.push_str(&format!(" So far I've changed {} files.", many.len())),
        }
        text
    }

    /// A short remark for a long silence, or nothing when it would only repeat the last one.
    pub fn progress(&mut self) -> Option<String> {
        let doing = self.doing()?.to_string();
        if doing == self.reported {
            return None;
        }
        self.reported.clone_from(&doing);
        Some(format!("Still going. I'm {doing}."))
    }

    fn doing(&self) -> Option<&str> {
        let doing = self.running.last().map_or(&self.last_activity, |(_, doing)| doing);
        Some(doing.as_str()).filter(|doing| !doing.is_empty())
    }
}

fn file(input: &Value) -> Option<String> {
    let path = ["filePath", "path", "file_path"].iter().find_map(|key| input.get(key)?.as_str())?;
    let name = path.rsplit(['/', '\\']).next()?;
    Some(spoken(name)).filter(|name| !name.is_empty())
}

fn describe(name: &str, input: &Value) -> String {
    let with_file = |verb: &str, bare: &str| file(input).map_or(bare.to_string(), |file| format!("{verb} {file}"));
    match name {
        "shell" | "bash" => command(input.get("command").and_then(Value::as_str).unwrap_or("")).into(),
        "read" => with_file("reading", "reading the code"),
        "edit" | "write" | "patch" => with_file("editing", "editing files"),
        "grep" | "glob" => "searching the code".into(),
        "webfetch" | "websearch" => "looking something up on the web".into(),
        "subagent" | "task" => "waiting for a helper to finish its part".into(),
        _ => "working through the steps".into(),
    }
}

/// Names the kind of command. The command itself is on the screen and is never read out.
fn command(line: &str) -> &'static str {
    let line = line.to_ascii_lowercase();
    let has = |words: &[&str]| line.split(|c: char| !c.is_alphanumeric()).any(|word| words.contains(&word));
    if has(&["rm", "mv"]) {
        "moving or deleting files"
    } else if has(&["test", "tests", "pytest", "jest", "vitest", "nextest"]) {
        "running the tests"
    } else if has(&["install", "add"]) && has(&["npm", "pnpm", "yarn", "bun", "pip", "brew", "apt", "cargo", "uv"]) {
        "installing packages"
    } else if has(&["lint", "clippy", "typecheck", "tsc", "check"]) {
        "checking the code"
    } else if has(&["build", "make"]) {
        "running the build"
    } else {
        "running a command"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(tracker: &mut Tracker, id: &str, name: &str, input: Value, now: u64) {
        tracker.apply(&ServerEvent::ToolNamed { id: id.into(), name: name.into() }, now);
        tracker.apply(&ServerEvent::ToolCalled { id: id.into(), input }, now);
    }

    #[test]
    fn tells_what_it_is_doing_and_what_changed() {
        let mut t = Tracker::default();
        t.apply(&ServerEvent::Started, 1_000);
        assert_eq!(t.answer(2_000), "I've just started.");
        call(&mut t, "a", "edit", json!({"filePath": "/repo/src/login.rs"}), 3_000);
        t.apply(&ServerEvent::ToolEnded { id: "a".into() }, 4_000);
        call(&mut t, "b", "shell", json!({"command": "cargo test --locked"}), 5_000);
        assert_eq!(
            t.answer(125_000),
            "I'm still on it, about 2 minutes in. Right now I'm running the tests. So far I've changed login dot rs."
        );
        t.apply(&ServerEvent::Succeeded, 130_000);
        assert_eq!(t.answer(131_000), "I'm not working on anything now. The last task finished.");
    }

    fn asked(id: &str, helper: Option<&str>) -> ServerEvent {
        ServerEvent::DecisionAsked { id: id.into(), helper: helper.map(Into::into), decision: Decision::Command }
    }

    #[test]
    fn a_helper_still_waits_when_the_run_that_started_it_is_over() {
        let mut t = Tracker::default();
        t.apply(&ServerEvent::Started, 0);
        t.apply(&asked("own", None), 10);
        t.apply(&asked("theirs", Some("ses_2")), 20);
        t.apply(&ServerEvent::Succeeded, 30);
        assert!(!t.asked("own") && t.asked("theirs"));
        t.apply(&ServerEvent::DecisionsGone { helper: Some("ses_3".into()) }, 40);
        assert!(t.waiting());
        t.apply(&ServerEvent::DecisionsGone { helper: Some("ses_2".into()) }, 50);
        assert!(!t.waiting());
    }

    #[test]
    fn a_pending_approval_comes_first() {
        let mut t = Tracker::default();
        t.apply(&ServerEvent::Started, 0);
        t.apply(&asked("p", None), 10);
        assert_eq!(t.answer(20), "I'm waiting for you. I need your OK to run a command. It's on your screen.");
        t.apply(&ServerEvent::DecisionDone { id: "p".into(), refused: false }, 30);
        assert!(!t.waiting());
    }

    #[test]
    fn progress_is_said_once_per_activity() {
        let mut t = Tracker::default();
        t.apply(&ServerEvent::Started, 0);
        assert_eq!(t.progress(), None);
        call(&mut t, "a", "grep", json!({}), 1);
        assert_eq!(t.progress().as_deref(), Some("Still going. I'm searching the code."));
        assert_eq!(t.progress(), None);
    }

    #[test]
    fn commands_are_named_not_read() {
        assert_eq!(command("cd web && npm run test -- --token=abc"), "running the tests");
        assert_eq!(command("pnpm add zod"), "installing packages");
        assert_eq!(command("rm -rf build-cache"), "moving or deleting files");
        assert_eq!(command("curl -H 'x: y' localhost"), "running a command");
    }
}
