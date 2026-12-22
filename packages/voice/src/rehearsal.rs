//! A stand-in for the OpenCode server, for tests: the routes and events a call uses, and nothing else.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::protocol::Server;

pub const SESSION: &str = "ses_1";
const AUTH: &str = "Basic cmVoZWFyc2FsOm9ubHk=";

#[derive(Default)]
struct State {
    streams: Vec<TcpStream>,
    requests: Vec<String>,
    /// Open permission requests.
    waiting: Vec<Value>,
    helpers: Vec<String>,
}

pub struct Rehearsal {
    port: u16,
    state: Arc<Mutex<State>>,
}

impl Rehearsal {
    /// Every prompt is echoed: "You said …".
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = shared.clone();
                std::thread::spawn(move || drop(serve(&state, stream)));
            }
        });
        Self { port, state }
    }

    pub fn address(&self) -> Server {
        Server { base: format!("http://127.0.0.1:{}", self.port), auth: Some(AUTH.into()) }
    }

    pub fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn ask(&self, id: &str, action: &str) {
        let request = json!({ "id": id, "sessionID": SESSION, "action": action });
        let mut state = self.state.lock().unwrap();
        state.waiting.push(request.clone());
        state.emit("permission.asked", request);
    }

    /// A helper session that already waits for a decision when the call starts.
    pub fn helper_waits(&self, session: &str, id: &str, action: &str) {
        let mut state = self.state.lock().unwrap();
        state.helpers.push(session.into());
        state.waiting.push(json!({ "id": id, "sessionID": session, "action": action }));
    }

    pub fn drop_streams(&self) {
        for stream in self.state.lock().unwrap().streams.drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

impl State {
    fn emit(&mut self, kind: &str, data: Value) {
        self.streams.retain_mut(|stream| send(stream, kind, &data).is_ok());
    }

    fn answer(&mut self, text: &str) {
        let answer = format!("You said {text}");
        let (first, rest) = answer.split_at(4);
        self.emit("session.execution.started", json!({ "sessionID": SESSION }));
        self.emit("session.text.started", json!({ "sessionID": SESSION }));
        self.emit("session.text.delta", json!({ "sessionID": SESSION, "delta": first }));
        self.emit("session.text.delta", json!({ "sessionID": SESSION, "delta": rest }));
        self.emit("session.text.ended", json!({ "sessionID": SESSION, "text": answer }));
        self.emit("session.execution.succeeded", json!({ "sessionID": SESSION }));
    }

    /// What a GET reads, as the `data` of the response.
    fn read(&self, path: &str, query: &str) -> Option<Value> {
        if path == "/api/session/active" {
            return Some(self.helpers.iter().map(|id| (id.clone(), json!({ "type": "running" }))).collect());
        }
        if path == "/api/session" {
            let own = query.contains(&format!("parentID={SESSION}&"));
            return Some(self.helpers.iter().filter(|_| own).map(|id| json!({ "id": id })).collect());
        }
        let (session, list) = path.strip_prefix("/api/session/")?.split_once('/')?;
        match list {
            "permission" => {
                Some(self.waiting.iter().filter(|request| request["sessionID"] == session).cloned().collect())
            }
            "form" => Some(json!([])),
            _ => None,
        }
    }
}

fn send(stream: &mut TcpStream, kind: &str, data: &Value) -> std::io::Result<()> {
    stream.write_all(format!("data: {}\n\n", json!({ "type": kind, "data": data })).as_bytes())
}

fn respond(stream: &mut TcpStream, status: u16, body: &Value) -> std::io::Result<()> {
    let body = body.to_string();
    write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn serve(state: &Mutex<State>, mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut words = line.split(' ');
        let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let (mut length, mut allowed) = (0, false);
        loop {
            let mut header = String::new();
            reader.read_line(&mut header)?;
            let Some((name, value)) = header.trim().split_once(": ") else { break };
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.parse().unwrap_or(0),
                "authorization" => allowed = value == AUTH,
                _ => {}
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        let mut state = state.lock().unwrap();
        state.requests.push(format!("{method} {path}"));
        if !allowed {
            respond(&mut stream, 401, &json!({}))?;
        } else if path == "/api/event" {
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")?;
            send(&mut stream, "server.connected", &json!({}))?;
            state.streams.push(stream);
            return Ok(());
        } else if method == "GET" {
            match state.read(path, query) {
                Some(data) => respond(&mut stream, 200, &json!({ "data": data }))?,
                None => respond(&mut stream, 404, &json!({}))?,
            }
        } else {
            respond(&mut stream, 200, &json!({}))?;
            if path.ends_with("/prompt") {
                let body: Value = serde_json::from_slice(&body).unwrap_or_default();
                state.answer(body["text"].as_str().unwrap_or(""));
            }
        }
    }
}
