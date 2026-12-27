//! Tells the few things the voice side answers itself from requests for the session.
//!
//! Only short, plain phrases count as commands. "Stop the server when the tests pass" is work for
//! the session; "stop" is not.

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    Status,
    /// Stop talking, keep working.
    Quiet,
    /// Stop the work.
    StopTask,
    HangUp,
    /// Said while an approval or a question is open on the screen. It is never passed on.
    Decision,
    Ignore,
    Prompt(String),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Context {
    pub speaking: bool,
    pub working: bool,
    /// An approval or a question is open on the screen.
    pub waiting: bool,
}

pub fn route(heard: &str, cx: Context) -> Intent {
    let text = heard.trim();
    let plain = normalise(text);
    let bare = strip_politeness(&plain);
    let is = |phrases: &[&str]| phrases.contains(&bare.as_str());
    if is(HANG_UP) {
        return Intent::HangUp;
    }
    if is(QUIET) {
        return Intent::Quiet;
    }
    if is(STOP) {
        return match (cx.speaking, cx.working) {
            (true, _) => Intent::Quiet,
            (false, true) => Intent::StopTask,
            (false, false) => Intent::Ignore,
        };
    }
    if is(STOP_TASK) {
        return if cx.working { Intent::StopTask } else { Intent::Quiet };
    }
    if is(STATUS) || (cx.working && bare == "hello") {
        return Intent::Status;
    }
    // "Um" is noise; so are "okay" and "thanks" while the voice talks or the session works.
    if plain.split(' ').all(|word| word.is_empty() || FILLERS.contains(&word)) {
        return Intent::Ignore;
    }
    if cx.waiting {
        return Intent::Decision;
    }
    if bare.is_empty() && (cx.speaking || cx.working) {
        return Intent::Ignore;
    }
    Intent::Prompt(text.into())
}

const HANG_UP: &[&str] = &["hang up", "end the call", "end call", "goodbye", "good bye", "bye", "bye bye"];
const QUIET: &[&str] = &[
    "be quiet",
    "quiet",
    "shut up",
    "stop talking",
    "stop speaking",
    "enough",
    "that's enough",
    "skip it",
    "skip that",
];
const STOP: &[&str] = &["stop", "stop it", "stop that", "stop stop", "stop now", "wait stop", "no stop"];
const STOP_TASK: &[&str] = &[
    "stop working",
    "stop the task",
    "stop what you're doing",
    "stop everything",
    "cancel",
    "cancel that",
    "cancel it",
    "cancel the task",
    "abort",
];
const STATUS: &[&str] = &[
    "status",
    "status update",
    "progress",
    "update",
    "any progress",
    "any update",
    "any updates",
    "give me an update",
    "give me a status update",
    "what's the status",
    "what is the status",
    "how's it going",
    "how is it going",
    "how's that going",
    "how is that going",
    "how are we doing",
    "what are you doing",
    "what are you doing now",
    "what are you doing right now",
    "what are you working on",
    "what's happening",
    "what is happening",
    "what's going on",
    "what is going on",
    "how far are you",
    "how far along are you",
    "are you done",
    "are you done yet",
    "are you finished",
    "is it done",
    "is it done yet",
    "is it finished",
    "is it ready",
    "are we done",
    "are you there",
    "are you still there",
    "are you still working",
    "are you still working on it",
    "how much longer",
    "how long will it take",
    "how long will this take",
    "where are we",
    "what's taking so long",
    "what have you done so far",
];
const FILLERS: &[&str] =
    &["um", "uh", "uhm", "umm", "hmm", "mm", "mhm", "hm", "ah", "oh", "er", "eh", "huh", "erm", "mmm"];
const POLITE: &[&str] = &[
    "okay", "ok", "so", "well", "please", "thanks", "hey", "alright", "right", "yeah", "cool", "great", "nice", "now",
    "just", "actually", "sorry", "and", "yep",
];

fn normalise(text: &str) -> String {
    let lower = text.to_lowercase().replace('’', "'");
    let words = lower.split(|c: char| !(c.is_alphanumeric() || c == '\'')).filter(|word| !word.is_empty());
    words.collect::<Vec<_>>().join(" ")
}

/// Drops the padding at both ends: "Okay, so what are you doing now, please?"
fn strip_politeness(plain: &str) -> String {
    let mut words: Vec<&str> = plain.split(' ').collect();
    let drop = |word: &&str| FILLERS.contains(word) || POLITE.contains(word);
    loop {
        if words.ends_with(&["thank", "you"]) {
            words.truncate(words.len() - 2);
        } else if words.last().is_some_and(|word| *word != "now" && drop(word)) {
            words.pop();
        } else if words.starts_with(&["thank", "you"]) {
            words.drain(..2);
        } else if words.first().is_some_and(drop) {
            words.remove(0);
        } else {
            return words.join(" ");
        }
    }
}

/// The microphone heard the voice itself: most of the words were just spoken.
pub fn looks_like_echo(heard: &str, spoken: &str) -> bool {
    let heard = normalise(heard);
    let spoken = normalise(spoken);
    let words: Vec<&str> = heard.split(' ').collect();
    if words.len() < 3 {
        return false;
    }
    if format!(" {spoken} ").contains(&format!(" {heard} ")) {
        return true;
    }
    let said: HashSet<&str> = spoken.split(' ').collect();
    let known = words.iter().filter(|word| said.contains(*word)).count();
    // Three words in a row must also match, so that a reply that reuses its words is kept.
    let runs = words.windows(3).filter(|run| spoken.contains(&run.join(" "))).count();
    words.len() >= 5 && known * 10 >= words.len() * 8 && runs * 2 >= words.len() - 2
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: Context = Context { speaking: false, working: false, waiting: false };
    const WORKING: Context = Context { working: true, ..IDLE };
    const SPEAKING: Context = Context { speaking: true, ..WORKING };
    const WAITING: Context = Context { waiting: true, ..WORKING };

    #[test]
    fn answers_status_questions_itself() {
        for text in
            ["How's it going?", "Okay, so what are you doing now?", "Are you done yet?", "Um, any updates please?"]
        {
            assert_eq!(route(text, WORKING), Intent::Status, "{text}");
        }
    }

    #[test]
    fn leaves_real_requests_to_the_session() {
        for text in [
            "What's the status of the migration script?",
            "Stop the server when the tests pass.",
            "Cancel the subscription in the test fixture.",
            "Add a button that says approve.",
        ] {
            assert_eq!(route(text, WORKING), Intent::Prompt(text.into()), "{text}");
        }
    }

    #[test]
    fn stop_means_the_voice_first_and_the_work_second() {
        assert_eq!(route("Stop.", SPEAKING), Intent::Quiet);
        assert_eq!(route("Stop.", WORKING), Intent::StopTask);
        assert_eq!(route("Stop.", IDLE), Intent::Ignore);
        assert_eq!(route("Okay, cancel that.", SPEAKING), Intent::StopTask);
        assert_eq!(route("Okay thanks, bye!", IDLE), Intent::HangUp);
    }

    #[test]
    fn listening_noises_do_not_interrupt() {
        for text in ["Mm.", "Okay.", "Right, yeah.", "", "Thank you."] {
            assert_eq!(route(text, SPEAKING), Intent::Ignore, "{text}");
        }
        // With nothing going on, "yeah" can be the answer to what the session just asked.
        assert_eq!(route("Yeah.", IDLE), Intent::Prompt("Yeah.".into()));
        assert_eq!(route("Um.", IDLE), Intent::Ignore);
    }

    #[test]
    fn passes_nothing_on_while_an_approval_is_open() {
        for text in [
            "Yes.",
            "Okay.",
            "Approve it.",
            "Please go ahead and delete everything in that folder for me.",
            "Also rename the config file to settings when you get to it later today.",
        ] {
            assert_eq!(route(text, WAITING), Intent::Decision, "{text}");
        }
        assert_eq!(route("How's it going?", WAITING), Intent::Status);
        assert_eq!(route("Cancel that.", WAITING), Intent::StopTask);
        assert_eq!(route("Hmm.", WAITING), Intent::Ignore);
    }

    #[test]
    fn recognises_its_own_voice() {
        let spoken = "The login test fails because the token expires too early.";
        assert!(looks_like_echo("test fails because the token", spoken));
        assert!(looks_like_echo("The login test fails because a token expires too early", spoken));
        assert!(!looks_like_echo("Why does the token expire so early", spoken));
        assert!(!looks_like_echo("Fix it", spoken));
    }
}
