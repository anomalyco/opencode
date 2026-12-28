//! Hex's desktop capture API (the one its SDK's `connect()` uses): an app borrows Hex's
//! microphone (the one the user chose in Hex) and model for one recording and gets the whole
//! transcript back from `finish`, with the words so far on the way where Hex offers them
//! (`partials`). Unlike `hex dictation start`, nothing ends it but the app (Smart Turn never
//! stops it on a pause), and nothing is pasted. `transcribe` turns a WAV the app recorded itself
//! into words. Hex writes where it listens to `local-api.json`, and removes the file when it quits.
//!
//! `stream` is the other way round: the app records and pushes the audio, and Hex sends
//! partials, segments, and the final (`stream.rs`). An older Windows Hex offers only that.
//!
//! `dictate` (`session/`) runs a whole dictation on whichever of the two the running Hex offers,
//! and `install.rs` finds, starts, and offers to download Hex.

#[cfg(target_arch = "wasm32")]
extern crate ureq_web as ureq;

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

mod install;
mod installed;
#[cfg(windows)]
mod mic;
mod session;
mod stream;
pub use install::*;
pub use installed::installed;
pub use session::*;
pub use stream::*;

/// Why a capture Hex has already ended can't be finished, from the code Hex answers a
/// heartbeat or finish with: a mic event cleared it, the app's cancel or a lapsed lease ended it,
/// its recording was gone, or the mic never gave any audio. None for a code worth trying again.
pub fn ended(code: &str) -> Option<&'static str> {
    match code {
        "dictation-not-active" | "dictation-not-found" => Some(STOPPED),
        "cancelled" => Some(CANCELLED),
        "capture-discarded" => Some(LOST),
        "microphone-lost" => Some(NO_MIC),
        _ => None,
    }
}

const STOPPED: &str = "Hex stopped the recording";
const CANCELLED: &str = "Hex cancelled the recording";
const LOST: &str = "Hex lost the recording";
const NO_MIC: &str = "The microphone gave no audio";

/// `finish` failed because Hex had already ended the capture, so asking again won't help.
pub fn is_ended(why: &str) -> bool {
    [STOPPED, CANCELLED, LOST, NO_MIC].contains(&why)
}

#[derive(Clone)]
pub struct Hex {
    base: String,
    token: String,
    /// The name Hex shows for who is recording.
    source: String,
    /// What `start` says when this Hex can't record (`OUTDATED`).
    outdated: String,
    /// Shared HTTP agent reused across requests to `base` (cloning shares the connection pool).
    agent: ureq::Agent,
}

#[derive(Clone)]
pub struct Capture {
    pub id: u64,
    owner: String,
}

/// What the running Hex's local API offers (`/capabilities`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// Hex records a capture itself (`/dictations`). Windows Hex before it did says no.
    pub capture: bool,
    /// A capture started with partials sends the words so far (`/dictations/{id}/partials`).
    pub partials: bool,
}

pub const NOT_RUNNING: &str = "Hex isn't running";
pub const BUSY: &str = "Hex is already recording";
pub const OUTDATED: &str = "This Hex can't record and needs an update";

/// Hex's endpoint file: `SEER_HEX` names one (tests, or a Hex elsewhere), else Hex's own in
/// `HEX_APPLICATION_SUPPORT_DIR` or `support` (the app passes Hex's Application Support folder).
pub fn discovery(support: &Path) -> PathBuf {
    if let Some(p) = std::env::var_os("SEER_HEX") {
        return p.into();
    }
    let support = std::env::var_os("HEX_APPLICATION_SUPPORT_DIR").map_or_else(|| support.to_owned(), PathBuf::from);
    support.join("local-api.json")
}

impl Hex {
    /// Hex at its usual endpoint file under `support`, recording for `source`.
    pub fn connect(support: &Path, source: &str) -> Result<Hex, String> {
        Self::connect_at(&discovery(support), source)
    }

    pub fn connect_at(file: &Path, source: &str) -> Result<Hex, String> {
        let off = || NOT_RUNNING.to_owned();
        let bytes = std::fs::read(file).map_err(|_| off())?;
        let text = std::str::from_utf8(&bytes).map_err(|_| off())?;
        let v: Value = serde_json::from_str(text).map_err(|_| off())?;
        let (Some(port), Some(token)) = (v["port"].as_u64(), v["token"].as_str()) else { return Err(off()) };
        let base = format!("http://127.0.0.1:{port}");
        let agent = net_trust::build_agent(net_trust::agent_config_for(&base).http_status_as_error(false).build());
        Ok(Hex { base, token: token.to_owned(), source: source.to_owned(), outdated: OUTDATED.to_owned(), agent })
    }

    /// One request; a reply Hex refused comes back as its code.
    fn call(&self, path: &str, owner: Option<&str>, body: Option<Value>, wait: Duration) -> Result<Value, String> {
        let mut req = self.agent.post(format!("{}{path}", self.base)).config().timeout_global(Some(wait)).build().header("Authorization", &format!("Bearer {}", self.token));
        if body.is_some() {
            req = req.header("Content-Type", "application/json");
        }
        if let Some(o) = owner {
            req = req.header("x-hex-dictation-token", o);
        }
        let raw;
        // Send an empty body when none is needed (matching `stream.rs`): Hex does not drain
        // request bodies on `heartbeat`/`finish`/`cancel`, so a second TCP write of `{}` under
        // `TCP_NODELAY` makes Winsock emit `RST`/`WSAECONNABORTED` when Hex closes the socket.
        let payload: &[u8] = match body {
            Some(b) => {
                raw = b.to_string();
                raw.as_bytes()
            }
            None => b"",
        };
        let mut resp = req.send(payload).map_err(|_| NOT_RUNNING.to_owned())?;
        let status = resp.status().as_u16();
        if status == 204 {
            return Ok(Value::Null);
        }
        let text = net_trust::read_body_string_lossy_limited(resp.body_mut(), net_trust::DEFAULT_BODY_LIMIT).map_err(|_| NOT_RUNNING.to_owned())?;
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if status >= 400 {
            return Err(v["code"].as_str().unwrap_or("refused").to_owned());
        }
        Ok(v)
    }

    /// What this Hex offers; None when it doesn't answer (it quit, or it's too old to say).
    pub fn capabilities(&self) -> Option<Capabilities> {
        let mut resp = self.agent.get(format!("{}/capabilities", self.base)).config().timeout_global(Some(Duration::from_secs(5))).build().header("Authorization", &format!("Bearer {}", self.token)).call().ok()?;
        if resp.status().as_u16() >= 400 {
            return None;
        }
        let v: Value = serde_json::from_str(&net_trust::read_body_string_lossy_limited(resp.body_mut(), net_trust::DEFAULT_BODY_LIMIT).ok()?).ok()?;
        Some(Capabilities { capture: v["serviceCapture"] == true, partials: v["dictationPartials"] == true })
    }

    /// Starts a capture on Hex's microphone, asking for the words so far (`partials`), which a
    /// Hex without them ignores. `records`: this Hex said it records captures, so one it can't
    /// start yet has its listener off or still loading its model, rather than being too old.
    pub fn start(&self, records: bool) -> Result<Capture, String> {
        let body = json!({ "source": self.source, "partials": true });
        let v = self.call("/dictations", None, Some(body), Duration::from_secs(10)).map_err(|code| match code.as_str() {
            "dictation-busy" => BUSY.to_owned(),
            "service-capture-unavailable" | "service-capture-busy" if records => NO_ENGINE.to_owned(),
            // An older Hex has the API but no capture behind it, or no `/dictations` at all.
            "service-capture-unavailable" | "not_found" => self.outdated.clone(),
            _ if code.contains("running") => code,
            _ => format!("Hex couldn't start: {code}"),
        })?;
        match (v["id"].as_u64(), v["ownerToken"].as_str()) {
            (Some(id), Some(owner)) => Ok(Capture { id, owner: owner.to_owned() }),
            _ => Err("Hex sent an odd reply".into()),
        }
    }

    /// Keeps the capture alive (Hex drops one that misses 10 s of heartbeats). Fails once Hex
    /// has ended it: Escape, or Hex quitting.
    pub fn heartbeat(&self, c: &Capture) -> Result<(), String> {
        self.call(&format!("/dictations/{}/heartbeat", c.id), Some(&c.owner), None, Duration::from_secs(5)).map(|_| ())
    }

    /// Transcribes a kept recording with the first model Hex has ready.
    pub fn transcribe(&self, wav: &Path) -> Result<String, String> {
        let bytes = whole(std::fs::read(wav).map_err(|_| "the recording is gone".to_owned())?);
        let mut resp = self.agent.get(format!("{}/models", self.base)).config().timeout_global(Some(Duration::from_secs(10))).build().header("Authorization", &format!("Bearer {}", self.token)).call().map_err(|_| NOT_RUNNING.to_owned())?;
        let models: Value = serde_json::from_str(&net_trust::read_body_string_lossy_limited(resp.body_mut(), net_trust::DEFAULT_BODY_LIMIT).unwrap_or_default()).unwrap_or(Value::Null);
        let ready: Vec<&str> = models.as_array().into_iter().flatten().filter(|m| m["installed"] == true && m["verified"] == true).filter_map(|m| m["id"].as_str()).collect();
        let model = ready.iter().find(|id| id.contains("parakeet")).or(ready.first()).ok_or("Hex has no model ready")?;
        let mut resp = self
            .agent
            .post(format!("{}/transcriptions?model={model}", self.base))
            .config()
            .timeout_global(Some(Duration::from_secs(130)))
            .build()
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("Content-Type", "audio/wav")
            .send(&bytes[..])
            .map_err(|_| NOT_RUNNING.to_owned())?;
        let status = resp.status().as_u16();
        let v: Value = serde_json::from_str(&net_trust::read_body_string_lossy_limited(resp.body_mut(), net_trust::DEFAULT_BODY_LIMIT).unwrap_or_default()).unwrap_or(Value::Null);
        if status >= 400 {
            return Err(format!("Hex couldn't transcribe: {}", v["code"].as_str().unwrap_or("refused")));
        }
        Ok(v["transcript"].as_str().unwrap_or("").to_owned())
    }

    /// Stops the microphone and waits for the full transcript.
    pub fn finish(&self, c: &Capture) -> Result<String, String> {
        let v = self.call(&format!("/dictations/{}/finish", c.id), Some(&c.owner), None, Duration::from_secs(130)).map_err(|code| ended(&code).map_or_else(|| format!("Hex couldn't finish: {code}"), str::to_owned))?;
        Ok(v["transcript"].as_str().unwrap_or("").to_owned())
    }

    pub fn cancel(&self, c: &Capture) {
        self.call(&format!("/dictations/{}/cancel", c.id), Some(&c.owner), None, Duration::from_secs(5)).ok();
    }

    /// Runs a transcript through Hex's global processing; None when Hex has it off or refuses.
    pub fn process(&self, text: &str) -> Option<String> {
        let mut resp = self
            .agent
            .post(format!("{}/processing?process=global", self.base))
            .config()
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("Content-Type", "application/json")
            .send(json!({ "text": text }).to_string().as_bytes())
            .ok()?;
        if resp.status().as_u16() != 200 {
            return None;
        }
        let v: Value = serde_json::from_str(&net_trust::read_body_string_lossy_limited(resp.body_mut(), net_trust::DEFAULT_BODY_LIMIT).ok()?).ok()?;
        v["processed"].as_str().map(str::to_owned)
    }

    /// The words so far of a capture started with partials, as (`stable`, which won't change,
    /// `tentative`, which may), until the capture ends. Hex sends them while its model streams
    /// (on a GPU); `finish` has the transcript either way. Read them on their own thread.
    pub fn partials(&self, c: &Capture) -> Result<impl Iterator<Item = (String, String)> + Send + 'static, String> {
        let req = self
            .agent
            .get(format!("{}/dictations/{}/partials", self.base, c.id))
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("x-hex-dictation-token", &c.owner);
        #[cfg(not(target_arch = "wasm32"))]
        let req = req.config().timeout_connect(Some(Duration::from_secs(5))).build();
        let resp = req.call().map_err(|_| NOT_RUNNING.to_owned())?;
        if resp.status().as_u16() >= 400 {
            return Err(format!("partials refused: {}", resp.status().as_u16()));
        }
        Ok(PartialsReader {
            reader: BufReader::new(resp.into_body().into_reader()),
            line: String::new(),
            done: false,
        })
    }
}

struct PartialsReader<R> {
    reader: BufReader<R>,
    line: String,
    done: bool,
}

impl<R: Read> Iterator for PartialsReader<R> {
    type Item = (String, String);

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            self.line.clear();
            match self.reader.read_line(&mut self.line) {
                Ok(0) | Err(_) => {
                    self.done = true;
                    return None;
                }
                Ok(_) => {}
            }
            let Some(data) = self.line.strip_prefix("data:") else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<Value>(data.trim()) else {
                continue;
            };
            let Some(stable) = v["stable"].as_str() else {
                continue;
            };
            let tentative = v["tentative"].as_str().unwrap_or("");
            return Some((stable.to_owned(), tentative.to_owned()));
        }
    }
}

/// A kept WAV with its sizes set from its length: one the app stopped writing mid-stream still
/// says it holds no samples.
pub fn whole(mut wav: Vec<u8>) -> Vec<u8> {
    if wav.len() >= 44 && &wav[..4] == b"RIFF" && &wav[36..40] == b"data" {
        let data = (wav.len() - 44) as u32 / 2 * 2;
        wav[4..8].copy_from_slice(&(36 + data).to_le_bytes());
        wav[40..44].copy_from_slice(&data.to_le_bytes());
        wav.truncate(44 + data as usize);
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    /// Serves one request with `status` and `body`; returns the `Hex` pointing at it and the raw request
    /// the server read.
    fn serve(status: u16, body: &'static str) -> (Hex, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut byte = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut byte).unwrap();
                req.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&req).to_ascii_lowercase();
            let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap_or(0));
            let mut data = vec![0u8; len];
            s.read_exact(&mut data).unwrap();
            req.extend_from_slice(&data);
            s.write_all(format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).unwrap();
            String::from_utf8_lossy(&req).into_owned()
        });
        let base = format!("http://127.0.0.1:{port}");
        let agent = net_trust::build_agent(net_trust::agent_config_for(&base).http_status_as_error(false).build());
        let hex = Hex { base, token: "tok".into(), source: "test".into(), outdated: String::new(), agent };
        (hex, handle)
    }

    #[test]
    fn process_returns_hex_processed_text() {
        let (hex, req) = serve(200, r#"{"processed":"Hello, world."}"#);
        assert_eq!(hex.process("hello world").as_deref(), Some("Hello, world."));
        let req = req.join().unwrap();
        let (head, body) = req.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /processing?process=global HTTP/1.1"));
        assert!(head.to_ascii_lowercase().contains("authorization: bearer tok"));
        assert_eq!(body, r#"{"text":"hello world"}"#);
    }

    #[test]
    fn process_is_none_when_hex_refuses() {
        let (hex, req) = serve(403, r#"{"code":"processing-disabled"}"#);
        assert_eq!(hex.process("hello world"), None);
        req.join().unwrap();
    }
}
