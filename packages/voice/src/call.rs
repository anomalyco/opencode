//! The call itself as a state machine: every event goes in with a time, effects come out.
//!
//! Nothing here touches audio, threads or the network, so the rules of the conversation can be
//! tested without any of them. The session keeps doing the thinking; this decides what is said when.

use std::collections::VecDeque;

use crate::intent::{self, Context, Intent};
use crate::protocol::{Out, Phase, Who};
use crate::speech::Chunker;
use crate::status::{ServerEvent, Tracker};

/// Sentences handed to the voice ahead of time: the one playing and the one being made.
const AHEAD: usize = 2;
/// Older narration waiting beyond this is dropped when the session moves on. It stays on screen.
const BACKLOG: usize = 2;
/// A silent line sounds like a dropped call: first a remark after this long, then now and then.
const FIRST_REMARK: u64 = 8_000;
const NEXT_REMARK: u64 = 25_000;
const LONG_TASK: u64 = 20_000;
/// Two halves of one sentence, split by a pause, need only one "okay".
const ACK_GAP: u64 = 4_000;
const GOODBYE_LIMIT: u64 = 2_500;
/// What the voice said this recently can come back through the microphone.
const ECHO_LINES: usize = 4;

const APPROVAL_REFUSAL: &str = "I can't take that by voice. Please use the buttons on your screen.";

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// The models are loaded and the microphone is open.
    Ready,
    SpeechStarted,
    Partial(String),
    Final(String),
    /// The sound that started was not speech.
    NoSpeech,
    PlayStarted(u64),
    PlayDone(u64),
    Mute(bool),
    Quiet,
    HangUp,
    Server(ServerEvent),
    PromptFailed,
    InterruptFailed,
    VoiceFailed(String),
    Tick,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Speak {
        id: u64,
        text: String,
    },
    Pause,
    Resume,
    /// Drop everything that was handed over to be spoken.
    StopSpeaking,
    Prompt(String),
    Interrupt,
    Emit(Out),
    End,
}

#[derive(Debug, Clone, PartialEq)]
struct Line {
    id: u64,
    text: String,
    /// Part of the session's own answer, not a remark of the voice.
    reply: bool,
}

#[derive(Default)]
pub struct Call {
    now: u64,
    ready: bool,
    muted: bool,
    last_id: u64,
    tracker: Tracker,
    chunker: Chunker,
    part_len: usize,
    /// The user talked over this answer: the rest of it is only on the screen.
    silenced: bool,
    queue: VecDeque<Line>,
    ahead: VecDeque<Line>,
    playing: bool,
    user_talking: bool,
    recent: VecDeque<String>,
    /// A request was sent and the session has not begun on it.
    awaiting: bool,
    prompted_at: Option<u64>,
    /// Since the last request: the answer was heard, a remark filled the silence, the next is due.
    answered: bool,
    remarked: bool,
    next_remark: u64,
    lost: bool,
    ending: Option<u64>,
    user_caption: Option<u64>,
    phase: Option<(Phase, bool)>,
    out: Vec<Effect>,
}

impl Call {
    pub fn step(&mut self, input: Input, now: u64) -> Vec<Effect> {
        self.now = now;
        match input {
            Input::Ready => {
                self.ready = true;
                self.say(if self.tracker.working() {
                    "Hi. I'm in the middle of something, but go ahead."
                } else {
                    "Hi. What are we working on?"
                });
            }
            Input::SpeechStarted => {
                self.user_talking = true;
                self.out.push(Effect::Pause);
            }
            Input::NoSpeech => self.listen_on(),
            Input::Partial(text) => self.user_caption(&text, false),
            Input::Final(text) => self.heard(&text),
            Input::PlayStarted(id) => self.play_started(id),
            Input::PlayDone(id) => {
                self.ahead.retain(|line| line.id != id);
                self.playing = false;
                self.put_off_remark();
            }
            Input::Mute(on) => self.muted = on,
            Input::Quiet => self.cut(),
            Input::HangUp => self.out.push(Effect::End),
            Input::Server(event) => self.server(event),
            Input::PromptFailed => {
                self.awaiting = false;
                self.say("I couldn't pass that on to the session. Please try again.");
            }
            Input::InterruptFailed => self.say("I couldn't stop the session. Please stop it on your screen."),
            Input::VoiceFailed(message) => {
                self.out.push(Effect::Emit(Out::Error { message }));
                self.out.push(Effect::End);
            }
            Input::Tick => self.tick(),
        }
        if self.ending.is_some_and(|at| !self.speaking() || now >= at) {
            self.ending = None;
            self.out.push(Effect::End);
        }
        self.pump();
        self.report_phase();
        std::mem::take(&mut self.out)
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    fn speaking(&self) -> bool {
        self.playing || !self.ahead.is_empty() || !self.queue.is_empty()
    }

    fn working(&self) -> bool {
        self.tracker.working() || self.awaiting
    }

    fn id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    // ---- what the user says

    fn heard(&mut self, text: &str) {
        let cx = Context { speaking: self.speaking(), working: self.working(), waiting: self.tracker.waiting() };
        let spoken = self.recent.iter().map(String::as_str).collect::<Vec<_>>().join(" ");
        let echo = cx.speaking && intent::looks_like_echo(text, &spoken);
        let intent = if echo { Intent::Ignore } else { intent::route(text, cx) };
        if intent == Intent::Ignore {
            // Take back the caption of what turned out to be noise or the voice itself.
            if let Some(id) = self.user_caption.take() {
                self.out.push(Effect::Emit(Out::Caption { id, who: Who::User, text: String::new() }));
            }
            return self.listen_on();
        }
        self.user_caption(text, true);
        self.cut();
        self.listen_on();
        match intent {
            // What was known before the connection broke may be long out of date.
            Intent::Status if self.lost => self.say("I've lost the connection to OpenCode, so I can't tell right now."),
            Intent::Status => self.say(&self.tracker.answer(self.now)),
            Intent::Quiet | Intent::Ignore => {}
            Intent::StopTask => self.out.push(Effect::Interrupt),
            Intent::HangUp => {
                self.say("Bye.");
                self.ending = Some(self.now + GOODBYE_LIMIT);
            }
            Intent::Decision => self.say(APPROVAL_REFUSAL),
            Intent::Prompt(text) => self.prompt(text),
        }
    }

    fn prompt(&mut self, text: String) {
        let busy = self.working();
        let recent = self.prompted_at.is_some_and(|at| self.now.saturating_sub(at) < ACK_GAP);
        self.prompted_at = Some(self.now);
        self.awaiting = true;
        self.begin_run();
        self.out.push(Effect::Prompt(text));
        if !recent {
            const ACKS: [&str; 4] = ["Will do.", "On it.", "Sure.", "Got it."];
            self.say(if busy { "Okay, passing that on." } else { ACKS[self.last_id as usize % ACKS.len()] });
        }
    }

    fn cut(&mut self) {
        self.ahead.clear();
        self.queue.clear();
        self.silenced = true;
        self.playing = false;
        self.out.push(Effect::StopSpeaking);
    }

    fn listen_on(&mut self) {
        self.user_talking = false;
        self.put_off_remark();
        self.out.push(Effect::Resume);
    }

    // ---- what the session does

    fn server(&mut self, event: ServerEvent) {
        let worked = self.tracker.worked_ms(self.now);
        let was_working = self.tracker.working();
        let was_waiting = self.tracker.waiting();
        let known = matches!(&event, ServerEvent::DecisionAsked { id, .. } if self.tracker.asked(id));
        self.tracker.apply(&event, self.now);
        match event {
            ServerEvent::Connected { working } => {
                let was_lost = std::mem::take(&mut self.lost);
                if was_lost {
                    self.notice("");
                }
                if was_lost && !working && (was_working || self.awaiting) {
                    // Events are not replayed, so an answer given in the gap would never be heard.
                    self.awaiting = false;
                    self.say("I lost the connection for a moment and may have missed the answer. It's on your screen.");
                }
            }
            ServerEvent::Disconnected => {
                if !std::mem::replace(&mut self.lost, true) {
                    self.notice("Lost the connection to OpenCode. Trying again.");
                }
            }
            ServerEvent::Started => {
                if !was_working && !std::mem::take(&mut self.awaiting) {
                    self.begin_run();
                }
            }
            ServerEvent::TextStarted => {
                self.silenced = false;
                self.chunker = Chunker::default();
                self.part_len = 0;
                if self.queue.iter().filter(|line| line.reply).count() > BACKLOG {
                    self.drop_replies();
                }
            }
            ServerEvent::TextDelta(delta) => {
                self.part_len += delta.len();
                let lines = self.chunker.push(&delta);
                self.reply(lines);
            }
            ServerEvent::TextEnded(text) => {
                // After a reconnect the deltas are gone, but the whole text still arrives here.
                if self.part_len == 0 {
                    let lines = self.chunker.push(&text);
                    self.reply(lines);
                }
                let lines = self.chunker.finish();
                self.reply(lines);
                self.chunker = Chunker::default();
                self.part_len = 0;
            }
            ServerEvent::Succeeded => {
                self.awaiting = false;
                if !self.answered {
                    self.say("Done.");
                } else if worked > LONG_TASK {
                    self.say("That's finished.");
                }
            }
            ServerEvent::Failed => {
                self.awaiting = false;
                self.drop_replies();
                self.say("Something went wrong and I had to stop. The details are on your screen.");
            }
            ServerEvent::Interrupted { by_user } => {
                self.awaiting = false;
                self.drop_replies();
                self.silenced = true;
                if by_user {
                    self.say("Stopped.");
                }
            }
            // Asked again while the open ones were being listed.
            ServerEvent::DecisionAsked { .. } if known => {}
            ServerEvent::DecisionAsked { decision, .. } => {
                // It blocks the work, so it goes before any narration still waiting.
                let text = format!("{} Please use the buttons on your screen.", decision.ask());
                let line = Line { id: self.id(), text, reply: false };
                self.queue.push_front(line);
            }
            ServerEvent::DecisionDone { refused, .. } => {
                if was_waiting && !self.tracker.waiting() {
                    self.say(if refused { "Okay, I won't do that." } else { "Thanks, carrying on." });
                }
            }
            ServerEvent::ToolNamed { .. }
            | ServerEvent::ToolCalled { .. }
            | ServerEvent::ToolEnded { .. }
            | ServerEvent::DecisionsGone { .. } => {}
        }
        if was_waiting != self.tracker.waiting() {
            self.out.push(Effect::Emit(Out::NeedsDecision { waiting: self.tracker.waiting() }));
        }
    }

    fn begin_run(&mut self) {
        self.answered = false;
        self.remarked = false;
        self.next_remark = self.now + FIRST_REMARK;
    }

    fn drop_replies(&mut self) {
        self.queue.retain(|line| !line.reply);
    }

    // ---- speaking

    fn reply(&mut self, lines: Vec<String>) {
        if self.silenced {
            return;
        }
        for text in lines {
            self.answered = true;
            let line = Line { id: self.id(), text, reply: true };
            self.queue.push_back(line);
        }
    }

    fn say(&mut self, text: &str) {
        let line = Line { id: self.id(), text: text.into(), reply: false };
        self.queue.push_back(line);
    }

    fn pump(&mut self) {
        if !self.ready || self.user_talking {
            return;
        }
        while self.ahead.len() < AHEAD
            && let Some(line) = self.queue.pop_front()
        {
            self.out.push(Effect::Speak { id: line.id, text: line.text.clone() });
            self.ahead.push_back(line);
        }
    }

    fn play_started(&mut self, id: u64) {
        self.playing = true;
        let Some(line) = self.ahead.iter().find(|line| line.id == id) else { return };
        let text = line.text.clone();
        self.recent.push_back(text.clone());
        if self.recent.len() > ECHO_LINES {
            self.recent.pop_front();
        }
        self.out.push(Effect::Emit(Out::Caption { id, who: Who::Agent, text }));
    }

    fn user_caption(&mut self, text: &str, done: bool) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let id = self.user_caption.unwrap_or_else(|| self.id());
        self.user_caption = (!done).then_some(id);
        self.out.push(Effect::Emit(Out::Caption { id, who: Who::User, text: text.into() }));
    }

    /// An empty text takes the last notice back.
    fn notice(&mut self, text: &str) {
        self.out.push(Effect::Emit(Out::Notice { text: text.into() }));
    }

    // ---- time

    fn put_off_remark(&mut self) {
        let quiet = if self.answered || self.remarked { NEXT_REMARK } else { FIRST_REMARK };
        self.next_remark = self.now + quiet;
    }

    fn tick(&mut self) {
        let quiet = self.ready && !self.speaking() && !self.user_talking;
        if !quiet || !self.working() || self.tracker.waiting() || self.now < self.next_remark {
            return;
        }
        let progress = self.tracker.progress();
        if let Some(remark) = progress.or_else(|| (!self.answered && !self.remarked).then(|| "Still thinking.".into()))
        {
            self.say(&remark);
        }
        self.remarked = true;
        self.put_off_remark();
    }

    fn report_phase(&mut self) {
        let phase = if !self.ready {
            Phase::Connecting
        } else if self.playing && !self.user_talking {
            Phase::Speaking
        } else if self.working() {
            Phase::Thinking
        } else {
            Phase::Listening
        };
        if self.phase != Some((phase, self.muted)) {
            self.phase = Some((phase, self.muted));
            self.out.push(Effect::Emit(Out::State { phase, muted: self.muted }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::Decision;

    /// Plays whatever is handed over at once, unless `hold` is set.
    struct Rig {
        call: Call,
        now: u64,
        hold: bool,
        log: Vec<Effect>,
    }

    impl Rig {
        fn new() -> Self {
            let mut rig = Self { call: Call::default(), now: 0, hold: false, log: Vec::new() };
            rig.server(ServerEvent::Connected { working: false });
            rig.send(Input::Ready);
            assert_eq!(rig.said(), ["Hi. What are we working on?"]);
            rig.log.clear();
            rig
        }

        fn working() -> Self {
            let mut rig = Self::new();
            rig.server(ServerEvent::Started);
            rig
        }

        fn send(&mut self, input: Input) {
            self.now += 10;
            let effects = self.call.step(input, self.now);
            self.log.extend(effects.clone());
            for effect in &effects {
                if let Effect::Speak { id, .. } = effect
                    && !self.hold
                {
                    self.send(Input::PlayStarted(*id));
                    self.now += 500;
                    self.send(Input::PlayDone(*id));
                }
            }
        }

        fn user(&mut self, text: &str) {
            self.send(Input::SpeechStarted);
            self.send(Input::Final(text.into()));
        }

        fn server(&mut self, event: ServerEvent) {
            self.send(Input::Server(event));
        }

        fn tool(&mut self, name: &str, input: serde_json::Value) {
            self.server(ServerEvent::ToolNamed { id: "t".into(), name: name.into() });
            self.server(ServerEvent::ToolCalled { id: "t".into(), input });
        }

        fn reply(&mut self, text: &str) {
            self.server(ServerEvent::TextStarted);
            self.server(ServerEvent::TextDelta(text.into()));
            self.server(ServerEvent::TextEnded(text.into()));
        }

        fn wait(&mut self, ms: u64) {
            for _ in 0..ms / 100 {
                self.now += 90;
                self.send(Input::Tick);
            }
        }

        /// What was handed to the voice since the last call.
        fn said(&mut self) -> Vec<String> {
            let mut said = Vec::new();
            self.log.retain(|effect| match effect {
                Effect::Speak { text, .. } => {
                    said.push(text.clone());
                    false
                }
                _ => true,
            });
            said
        }

        fn prompts(&self) -> Vec<&str> {
            let prompts = self.log.iter().filter_map(|effect| match effect {
                Effect::Prompt(text) => Some(text.as_str()),
                _ => None,
            });
            prompts.collect()
        }

        fn has(&self, effect: &Effect) -> bool {
            self.log.contains(effect)
        }
    }

    fn asked(action: &str) -> ServerEvent {
        ServerEvent::DecisionAsked { id: "p".into(), helper: None, decision: Decision::from_action(action) }
    }

    #[test]
    fn passes_a_request_on_and_speaks_while_the_reply_is_written() {
        let mut rig = Rig::new();
        rig.user("What failed?");
        assert_eq!(rig.prompts(), ["What failed?"]);
        assert_eq!(rig.said().len(), 1);
        rig.server(ServerEvent::Started);
        rig.server(ServerEvent::TextStarted);
        rig.server(ServerEvent::TextDelta("The login test failed. It".into()));
        assert_eq!(rig.said(), ["The login test failed."]);
    }

    #[test]
    fn talking_over_the_voice_silences_that_answer_only() {
        let mut rig = Rig::working();
        rig.hold = true;
        rig.server(ServerEvent::TextStarted);
        rig.server(ServerEvent::TextDelta("One is said. ".into()));
        rig.server(ServerEvent::TextDelta("Two waits. Three waits. Four".into()));
        rig.said();
        rig.send(Input::SpeechStarted);
        assert!(rig.has(&Effect::Pause));
        rig.send(Input::Final("Also check the docs.".into()));
        assert!(rig.has(&Effect::StopSpeaking));
        assert_eq!(rig.prompts(), ["Also check the docs."]);
        rig.server(ServerEvent::TextDelta(" is not. Five is not. ".into()));
        assert_eq!(rig.said(), ["Okay, passing that on."]);
        rig.hold = false;
        rig.reply("Now the docs.");
        assert_eq!(rig.said(), ["Now the docs."]);
    }

    #[test]
    fn the_first_stop_quiets_the_voice_and_the_second_stops_the_work() {
        let mut rig = Rig::working();
        rig.hold = true;
        rig.reply("First sentence here. Second sentence here.");
        rig.user("Stop.");
        assert!(rig.has(&Effect::StopSpeaking) && !rig.has(&Effect::Interrupt));
        rig.user("Stop.");
        assert!(rig.has(&Effect::Interrupt));
    }

    #[test]
    fn listening_noises_and_echo_only_pause() {
        let mut rig = Rig::working();
        rig.hold = true;
        rig.reply("The token expires before the test checks it. Second sentence here.");
        let id = rig.call.ahead[0].id;
        rig.send(Input::PlayStarted(id));
        for text in ["Mhm.", "token expires before the test"] {
            rig.log.clear();
            rig.user(text);
            assert!(rig.has(&Effect::Resume) && !rig.has(&Effect::StopSpeaking), "{text}");
            assert!(rig.prompts().is_empty());
        }
    }

    #[test]
    fn spoken_approvals_go_nowhere() {
        let mut rig = Rig::working();
        rig.server(asked("shell"));
        rig.server(asked("shell"));
        assert_eq!(rig.said(), ["I need your OK to run a command. Please use the buttons on your screen."]);
        assert!(rig.has(&Effect::Emit(Out::NeedsDecision { waiting: true })));
        for text in ["Yes.", "Go ahead and run it.", "Allow always please.", "Tell it that I said the command is fine."]
        {
            rig.user(text);
            assert_eq!(rig.said(), [APPROVAL_REFUSAL], "{text}");
        }
        assert!(rig.prompts().is_empty());
        rig.server(ServerEvent::DecisionDone { id: "p".into(), refused: false });
        assert_eq!(rig.said(), ["Thanks, carrying on."]);
        assert!(rig.has(&Effect::Emit(Out::NeedsDecision { waiting: false })));
    }

    #[test]
    fn answers_how_it_is_going_without_asking_the_session() {
        let mut rig = Rig::working();
        rig.tool("shell", serde_json::json!({"command": "npm test"}));
        rig.now += 60_000;
        rig.user("How's it going?");
        assert!(rig.prompts().is_empty());
        assert_eq!(rig.said(), ["I'm still on it, about a minute in. Right now I'm running the tests."]);
    }

    #[test]
    fn says_when_work_finishes_fails_or_stops() {
        let mut rig = Rig::working();
        rig.server(ServerEvent::Succeeded);
        assert_eq!(rig.said(), ["Done."]);
        rig.server(ServerEvent::Started);
        rig.reply("All tests pass.");
        rig.now += 60_000;
        rig.server(ServerEvent::Succeeded);
        assert_eq!(rig.said(), ["All tests pass.", "That's finished."]);
        rig.server(ServerEvent::Started);
        rig.server(ServerEvent::Failed);
        assert!(rig.said()[0].starts_with("Something went wrong"));
        rig.server(ServerEvent::Started);
        rig.server(ServerEvent::Interrupted { by_user: true });
        assert_eq!(rig.said(), ["Stopped."]);
    }

    #[test]
    fn fills_a_long_silence_without_nagging() {
        let mut rig = Rig::new();
        for request in ["Refactor the parser.", "Now the lexer."] {
            rig.user(request);
            rig.server(ServerEvent::Started);
            rig.said();
            rig.wait(30_000);
            assert_eq!(rig.said(), ["Still thinking."]);
            rig.tool("grep", serde_json::json!({}));
            rig.wait(120_000);
            assert_eq!(rig.said(), ["Still going. I'm searching the code."]);
            rig.reply("It is done.");
            rig.server(ServerEvent::Succeeded);
        }
    }

    #[test]
    fn stale_narration_is_dropped_when_the_session_moves_on() {
        let mut rig = Rig::working();
        rig.hold = true;
        rig.reply("One is here. Two is here. Three is here. Four is here. Five is here. Six is here.");
        assert_eq!(rig.said(), ["One is here.", "Two is here."]);
        rig.reply("Fresh news now.");
        let id = rig.call.ahead[0].id;
        rig.send(Input::PlayDone(id));
        assert_eq!(rig.said(), ["Fresh news now."]);
    }

    #[test]
    fn hanging_up_by_voice_says_goodbye_first() {
        let mut rig = Rig::new();
        rig.hold = true;
        rig.user("Okay, hang up.");
        assert_eq!(rig.said(), ["Bye."]);
        assert!(!rig.has(&Effect::End));
        rig.wait(3_000);
        assert!(rig.has(&Effect::End));
    }

    #[test]
    fn an_answer_lost_with_the_connection_is_not_waited_for() {
        let mut rig = Rig::new();
        rig.user("Fix the parser.");
        rig.server(ServerEvent::Disconnected);
        rig.said();
        rig.server(ServerEvent::Connected { working: false });
        assert!(rig.said()[0].contains("may have missed the answer"));
        rig.wait(60_000);
        assert!(rig.said().is_empty());

        // Still at work: the rest of the answer arrives as usual.
        rig.user("And the lexer.");
        rig.server(ServerEvent::Disconnected);
        rig.said();
        rig.server(ServerEvent::Connected { working: true });
        assert!(rig.said().is_empty());
    }

    #[test]
    fn a_lost_connection_is_shown_and_admitted() {
        let mut rig = Rig::working();
        rig.server(ServerEvent::Disconnected);
        rig.server(ServerEvent::Disconnected);
        let notices = |rig: &Rig| rig.log.iter().filter(|e| matches!(e, Effect::Emit(Out::Notice { .. }))).count();
        assert_eq!(notices(&rig), 1);
        rig.user("How's it going?");
        assert!(rig.said()[0].contains("lost the connection"));
        rig.server(ServerEvent::Connected { working: true });
        assert!(rig.has(&Effect::Emit(Out::Notice { text: String::new() })));
        rig.user("How's it going?");
        assert!(!rig.said()[0].contains("lost the connection"));
    }
}
