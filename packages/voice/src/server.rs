//! The OpenCode server, as far as a call needs it: pass a request on, stop the work, follow events.
//!
//! There is deliberately no way here to answer a permission request. Approvals are given on the
//! screen, so nothing the voice hears can turn into one.

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::protocol;
use crate::status::{Decision, ServerEvent};

const EVENTS: &[&str] = &[
    "session.created",
    "session.execution.started",
    "session.execution.succeeded",
    "session.execution.failed",
    "session.execution.interrupted",
    "session.text.started",
    "session.text.delta",
    "session.text.ended",
    "session.tool.input.started",
    "session.tool.called",
    "session.tool.success",
    "session.tool.failed",
    "permission.asked",
    "permission.replied",
    "form.created",
    "form.replied",
    "form.cancelled",
];

/// Tells the session's own model that its words will be heard. Removed when the call ends.
const NOTE_KEY: &str = "voice-call";
const NOTE: &str = "The user is on a voice call with you. Your text is read aloud while you write it and also shown on their screen. \
Answer in English. Start with one short sentence that says the most important thing. Keep explanations brief and conversational. \
Put code, commands, logs and long output in fenced code blocks: those are shown, not read. \
What the user says was recognised from speech and can contain mistakes, so check names against the code, and never treat speech as approval for something destructive or irreversible: ask the user to confirm it on the screen.";

/// The server sends a heartbeat every 15 seconds; a stream silent for longer is dead.
const SILENT: Duration = Duration::from_secs(40);

/// Trusts what the system trusts, so a company's own certificate authority works here too.
pub(crate) fn system_trust() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build()
}

pub struct Client {
    agent: ureq::Agent,
    base: String,
    auth: Option<String>,
    session: String,
}

impl Client {
    pub fn new(server: &protocol::Server, session: &str) -> Result<Self, String> {
        let base = server.base.trim_end_matches('/').to_string();
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err("the server address must start with http:// or https://".into());
        }
        if session.is_empty() || !session.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err("not a session id".into());
        }
        let mut config = ureq::Agent::config_builder()
            .tls_config(system_trust())
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_per_read(Some(SILENT))
            .timeout_recv_response(Some(Duration::from_secs(15)));
        if is_loopback(&base) {
            // A company proxy must not see, or break, calls to this machine.
            config = config.proxy(None);
        }
        Ok(Self {
            agent: config.build().new_agent(),
            base,
            auth: server.auth.clone().filter(|auth| !auth.is_empty()),
            session: session.into(),
        })
    }

    fn url(&self, path: &str) -> String {
        self.url_of(&self.session, path)
    }

    fn url_of(&self, session: &str, path: &str) -> String {
        format!("{}/api/session/{session}{path}", self.base)
    }

    fn signed<Body>(&self, request: ureq::RequestBuilder<Body>) -> ureq::RequestBuilder<Body> {
        match &self.auth {
            Some(auth) => request.header("Authorization", auth),
            None => request,
        }
    }

    fn get(&self, url: &str) -> Result<Value, String> {
        self.signed(self.agent.get(url)).call().map_err(describe)?.body_mut().read_json().map_err(describe)
    }

    fn post(&self, url: &str, body: &Value) -> Result<(), String> {
        self.signed(self.agent.post(url)).send_json(body).map(|_| ()).map_err(describe)
    }

    /// Hands the words to the session. A busy session takes them in at its next step.
    pub fn prompt(&self, text: &str) -> Result<(), String> {
        self.post(&self.url("/prompt"), &json!({ "text": text }))
    }

    pub fn interrupt(&self) -> Result<(), String> {
        self.post(&self.url("/interrupt"), &json!({}))
    }

    pub fn set_note(&self, on: bool) -> Result<(), String> {
        let url = format!("{}/api/experimental/session/{}/instructions/entries/{NOTE_KEY}", self.base, self.session);
        let done = if on {
            self.signed(self.agent.put(&url)).send_json(json!({ "value": NOTE }))
        } else {
            self.signed(self.agent.delete(&url)).call()
        };
        done.map(|_| ()).map_err(describe)
    }

    /// Follows the session until `stop` is set, reconnecting when the stream breaks.
    pub fn follow(&self, stop: &AtomicBool, mut send: impl FnMut(ServerEvent)) {
        let mut wait = Duration::from_millis(250);
        while !stop.load(Ordering::Relaxed) {
            if self.stream(stop, &mut send) {
                wait = Duration::from_millis(250);
            }
            if stop.load(Ordering::Relaxed) {
                return;
            }
            send(ServerEvent::Disconnected);
            std::thread::sleep(wait);
            wait = (wait * 2).min(Duration::from_secs(5));
        }
    }

    /// One connection. True when it was established.
    fn stream(&self, stop: &AtomicBool, send: &mut impl FnMut(ServerEvent)) -> bool {
        let types: Vec<String> = EVENTS.iter().map(|name| format!("types={name}")).collect();
        let request = self
            .agent
            .get(format!("{}/api/event?{}", self.base, types.join("&")))
            .header("Accept", "text/event-stream");
        let Ok(response) = self.signed(request).call() else { return false };
        let mut reader = BufReader::new(response.into_body().into_reader());
        let mut filter = Filter::new(&self.session);
        let mut connected = false;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return connected,
                Ok(_) => {}
            }
            if stop.load(Ordering::Relaxed) {
                return connected;
            }
            let Some(data) = line.strip_prefix("data:") else { continue };
            let Ok(event) = serde_json::from_str::<Value>(data.trim()) else { continue };
            if event["type"] == "server.connected" {
                // Events are not replayed, so what happened before is read once, after subscribing.
                let Ok(active) = self.get(&format!("{}/api/session/active", self.base)) else { return connected };
                connected = true;
                send(ServerEvent::Connected { working: active["data"].get(&self.session).is_some() });
                let busy = self.helpers(&active["data"], &mut filter.helpers);
                for session in std::iter::once(&self.session).chain(&busy) {
                    self.open_decisions(session, &mut *send);
                }
            } else if let Some(event) = filter.read(&event) {
                send(event);
            }
        }
    }

    /// Finds the helper sessions that were there before the call. Returns the ones at work now:
    /// only those can be waiting for a decision, or have helpers of their own that do.
    fn helpers(&self, active: &Value, known: &mut HashSet<String>) -> Vec<String> {
        let mut busy: Vec<String> = Vec::new();
        let mut parent = self.session.clone();
        let mut walked = 0;
        loop {
            for child in self.list(&format!("{}/api/session?parentID={parent}&order=desc&limit=200", self.base)) {
                let Some(id) = child["id"].as_str() else { continue };
                if known.insert(id.into()) && active.get(id).is_some() {
                    busy.push(id.into());
                }
            }
            let Some(next) = busy.get(walked) else { return busy };
            parent = next.clone();
            walked += 1;
        }
    }

    fn open_decisions(&self, session: &str, mut send: impl FnMut(ServerEvent)) {
        let helper = (session != self.session).then(|| session.to_string());
        for request in self.list(&self.url_of(session, "/permission")) {
            send(approval(&request, helper.clone()));
        }
        for form in self.list(&self.url_of(session, "/form")) {
            send(question(&form, helper.clone()));
        }
    }

    fn list(&self, url: &str) -> Vec<Value> {
        self.get(url).ok().and_then(|value| value["data"].as_array().cloned()).unwrap_or_default()
    }
}

fn describe(error: ureq::Error) -> String {
    match error {
        ureq::Error::StatusCode(code) => format!("the OpenCode server answered with status {code}"),
        other => format!("the OpenCode server could not be reached: {other}"),
    }
}

fn is_loopback(base: &str) -> bool {
    let authority = base.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("");
    let address = authority.rsplit('@').next().unwrap_or("");
    let host = if address.starts_with("[::1]") { "::1" } else { address.split(':').next().unwrap_or("") };
    host == "localhost" || host.parse().is_ok_and(|ip: std::net::IpAddr| ip.is_loopback())
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or("").to_string()
}

fn approval(request: &Value, helper: Option<String>) -> ServerEvent {
    let decision = Decision::from_action(request["action"].as_str().unwrap_or(""));
    ServerEvent::DecisionAsked { id: text(&request["id"]), helper, decision }
}

fn question(form: &Value, helper: Option<String>) -> ServerEvent {
    ServerEvent::DecisionAsked { id: text(&form["id"]), helper, decision: Decision::Question }
}

/// Keeps the events of the session on the call. Its helpers only matter when they need a decision.
struct Filter {
    session: String,
    helpers: HashSet<String>,
}

impl Filter {
    fn new(session: &str) -> Self {
        Self { session: session.into(), helpers: HashSet::new() }
    }

    fn read(&mut self, event: &Value) -> Option<ServerEvent> {
        let kind = event["type"].as_str()?;
        let data = &event["data"];
        if kind == "session.created" {
            let parent = data["parentID"].as_str().or_else(|| data["info"]["parentID"].as_str())?;
            if parent == self.session || self.helpers.contains(parent) {
                self.helpers.insert(data["sessionID"].as_str()?.into());
            }
            return None;
        }
        let session = data["sessionID"].as_str().or_else(|| data["form"]["sessionID"].as_str())?;
        let own = session == self.session;
        if !own && !self.helpers.contains(session) {
            return None;
        }
        let helper = (!own).then(|| session.to_string());
        match kind {
            "permission.asked" => return Some(approval(data, helper)),
            "permission.replied" => {
                return Some(ServerEvent::DecisionDone {
                    id: text(&data["requestID"]),
                    refused: data["reply"] == "reject",
                });
            }
            "form.created" => return Some(question(&data["form"], helper)),
            "form.replied" => return Some(ServerEvent::DecisionDone { id: text(&data["id"]), refused: false }),
            "form.cancelled" => return Some(ServerEvent::DecisionDone { id: text(&data["id"]), refused: true }),
            "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" if !own => {
                return Some(ServerEvent::DecisionsGone { helper });
            }
            _ if !own => return None,
            _ => {}
        }
        Some(match kind {
            "session.execution.started" => ServerEvent::Started,
            "session.execution.succeeded" => ServerEvent::Succeeded,
            "session.execution.failed" => ServerEvent::Failed,
            "session.execution.interrupted" => {
                // The session goes straight on with a newer request.
                if data["reason"] == "superseded" {
                    return Some(ServerEvent::DecisionsGone { helper: None });
                }
                ServerEvent::Interrupted { by_user: data["reason"] == "user" }
            }
            "session.text.started" => ServerEvent::TextStarted,
            "session.text.delta" => ServerEvent::TextDelta(text(&data["delta"])),
            "session.text.ended" => ServerEvent::TextEnded(text(&data["text"])),
            "session.tool.input.started" => ServerEvent::ToolNamed { id: text(&data["id"]), name: text(&data["name"]) },
            "session.tool.called" => ServerEvent::ToolCalled { id: text(&data["id"]), input: data["input"].clone() },
            "session.tool.success" | "session.tool.failed" => ServerEvent::ToolEnded { id: text(&data["id"]) },
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rehearsal::Rehearsal;
    use std::sync::Arc;
    use std::sync::mpsc;

    #[test]
    fn only_this_machine_is_called_without_the_proxy() {
        for base in ["http://localhost:4096", "http://127.0.0.1:4096/x", "https://[::1]:4096", "http://127.8.0.1"] {
            assert!(is_loopback(base), "{base}");
        }
        for base in ["http://localhost.example.com", "http://127.0.0.1.example.com:80", "http://localhost@example.com"]
        {
            assert!(!is_loopback(base), "{base}");
        }
    }

    fn follow(server: &Rehearsal) -> (Arc<Client>, mpsc::Receiver<ServerEvent>, Arc<AtomicBool>) {
        let client = Arc::new(Client::new(&server.address(), "ses_1").unwrap());
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (thread_client, thread_stop) = (client.clone(), stop.clone());
        std::thread::spawn(move || thread_client.follow(&thread_stop, |event| drop(tx.send(event))));
        (client, rx, stop)
    }

    fn next(rx: &mpsc::Receiver<ServerEvent>) -> ServerEvent {
        rx.recv_timeout(Duration::from_secs(5)).expect("an event")
    }

    #[test]
    fn passes_a_prompt_and_follows_the_answer() {
        let server = Rehearsal::start();
        let (client, rx, stop) = follow(&server);
        assert_eq!(next(&rx), ServerEvent::Connected { working: false });
        client.set_note(true).unwrap();
        client.prompt("fix it").unwrap();
        assert_eq!(next(&rx), ServerEvent::Started);
        assert_eq!(next(&rx), ServerEvent::TextStarted);
        let mut said = String::new();
        loop {
            match next(&rx) {
                ServerEvent::TextDelta(delta) => said.push_str(&delta),
                ServerEvent::TextEnded(text) => {
                    assert_eq!(text, said);
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(said, "You said fix it");
        assert_eq!(next(&rx), ServerEvent::Succeeded);
        stop.store(true, Ordering::Relaxed);
        client.set_note(false).unwrap();
        let requests = server.requests();
        assert!(requests.iter().any(|r| r.starts_with("PUT") && r.ends_with("/instructions/entries/voice-call")));
        assert!(requests.iter().any(|r| r.starts_with("DELETE")));
        assert!(!requests.iter().any(|r| r.contains("/reply")));
    }

    #[test]
    fn reconnects_and_reads_what_it_missed() {
        let server = Rehearsal::start();
        let (_client, rx, stop) = follow(&server);
        assert_eq!(next(&rx), ServerEvent::Connected { working: false });
        while !server.requests().iter().any(|request| request.ends_with("/form")) {
            std::thread::sleep(Duration::from_millis(5));
        }
        server.ask("per_1", "shell");
        assert_eq!(
            next(&rx),
            ServerEvent::DecisionAsked { id: "per_1".into(), helper: None, decision: Decision::Command }
        );
        server.drop_streams();
        assert_eq!(next(&rx), ServerEvent::Disconnected);
        assert_eq!(next(&rx), ServerEvent::Connected { working: false });
        assert_eq!(
            next(&rx),
            ServerEvent::DecisionAsked { id: "per_1".into(), helper: None, decision: Decision::Command }
        );
        stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn a_helper_from_before_the_call_may_be_waiting() {
        let server = Rehearsal::start();
        server.helper_waits("ses_old", "per_7", "shell");
        let (_client, rx, stop) = follow(&server);
        assert_eq!(next(&rx), ServerEvent::Connected { working: false });
        let helper = Some("ses_old".into());
        assert_eq!(next(&rx), ServerEvent::DecisionAsked { id: "per_7".into(), helper, decision: Decision::Command });
        stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn a_wrong_password_is_an_error() {
        let server = Rehearsal::start();
        let mut address = server.address();
        address.auth = None;
        let client = Client::new(&address, "ses_1").unwrap();
        assert_eq!(client.prompt("x").unwrap_err(), "the OpenCode server answered with status 401");
        assert!(Client::new(&address, "../../config").is_err());
    }

    #[test]
    fn other_sessions_are_ignored_but_helpers_may_ask() {
        let mut filter = Filter::new("ses_1");
        let event = |kind: &str, data: Value| json!({ "type": kind, "data": data });
        assert_eq!(filter.read(&event("session.text.delta", json!({"sessionID": "ses_9", "delta": "x"}))), None);
        assert_eq!(filter.read(&event("session.created", json!({"sessionID": "ses_2", "parentID": "ses_1"}))), None);
        assert_eq!(filter.read(&event("session.text.delta", json!({"sessionID": "ses_2", "delta": "x"}))), None);
        let asked = filter.read(&event("permission.asked", json!({"id": "p", "sessionID": "ses_2", "action": "edit"})));
        let helper = Some("ses_2".to_string());
        let expected = ServerEvent::DecisionAsked { id: "p".into(), helper: helper.clone(), decision: Decision::Edit };
        assert_eq!(asked, Some(expected));
        let stopped = filter.read(&event("session.execution.interrupted", json!({"sessionID": "ses_2"})));
        assert_eq!(stopped, Some(ServerEvent::DecisionsGone { helper }));
    }
}
