//! The Add server and Edit server form (Desktop's `servers/connect/machine.ts`, the dialog's
//! surface): a pairing link or an address and password, and an optional name, checked against the
//! server before it's saved. `Submitting` carries the attempt its results must match; `Closed`
//! keeps the draft so the dialog shows its values as it goes, and ignores every later event, so
//! the form closes at most once. Desktop has no camera, so the scanner never shows.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

pub use rune::SecretString;

use crate::pairing;

/// A backstop for a check that never answers: above the slowest real path (redeeming a link, then
/// two 30 s health checks).
pub const CONNECT_TIMEOUT_MS: u64 = 75_000;

/// Process-scoped monotonic counter for submission attempts so a late async result from a closed
/// dialog can never collide with a submission started after reopening.
static NEXT_ATTEMPT: AtomicU64 = AtomicU64::new(1);

fn next_attempt() -> u64 {
    NEXT_ATTEMPT.fetch_add(1, Ordering::Relaxed)
}

/// Overwrites every byte (including spare capacity) of `s` with volatile zeros and empties it.
pub fn wipe_string(s: &mut String) {
    drop(SecretString::from(std::mem::take(s)));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Link,
    Password,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Link,
    Url,
    Name,
}

/// The saved server an edit started from, as it is now.
#[derive(PartialEq, Eq)]
pub struct Original {
    pub url: String,
    pub name: Option<String>,
    pub username: Option<String>,
    pub password: Option<SecretString>,
    pub unauthorized: bool,
    pub worker_enabled: Option<bool>,
    pub relays: Option<Vec<String>>,
    pub p2p_device_id: Option<String>,
    pub worker_server_pub: Option<String>,
}

impl fmt::Debug for Original {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Original")
            .field("url", &opencode_kit::servers::redact_url_userinfo(&self.url))
            .field("name", &self.name)
            .field("username", &self.username.as_ref().map(|_| "[REDACTED]"))
            .field("password", &self.password)
            .field("unauthorized", &self.unauthorized)
            .field("worker_enabled", &self.worker_enabled)
            .field("relays", &self.relays)
            .field("p2p_device_id", &self.p2p_device_id)
            .field("worker_server_pub", &self.worker_server_pub)
            .finish()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Add,
    Edit(Original),
}

/// Non-secret form fields; the password stays solely in the host's non-`Clone` `SecretInput` until submit.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub link: String,
    pub url: String,
    pub name: String,
    pub allow_worker: bool,
}

impl fmt::Debug for Draft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Draft")
            .field("link", &if self.link.is_empty() { "" } else { "[REDACTED]" })
            .field("url", &opencode_kit::servers::redact_url_userinfo(&self.url))
            .field("name", &self.name)
            .field("allow_worker", &self.allow_worker)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    LinkInvalid,
    LinkLegacy,
    AddressInvalid,
    /// Already worded: why the link didn't redeem.
    Redeem(String),
    /// The server answered HTTP 401 for the supplied credentials.
    Unauthorized,
    ConnectionFailed,
}

/// Where a server lives (HTTP/HTTPS or `p2p://<64-hex>`).
#[derive(PartialEq, Eq)]
pub struct Http {
    pub url: String,
    pub username: Option<String>,
    pub password: Option<SecretString>,
    pub relays: Option<Vec<String>>,
    pub p2p_device_id: Option<String>,
    pub server_name: Option<String>,
}

impl fmt::Debug for Http {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Http")
            .field("url", &opencode_kit::servers::redact_url_userinfo(&self.url))
            .field("username", &self.username.as_ref().map(|_| "[REDACTED]"))
            .field("password", &self.password)
            .field("relays", &self.relays)
            .field("p2p_device_id", &self.p2p_device_id)
            .field("server_name", &self.server_name)
            .finish()
    }
}

/// A saved server.
#[derive(Debug, PartialEq, Eq)]
pub struct Saved {
    pub http: Http,
    pub name: Option<String>,
    pub worker_enabled: Option<bool>,
}

#[derive(PartialEq, Eq)]
pub enum Save {
    Add(Saved),
    /// The edit moved the server to another address.
    Replace { original: String, server: Saved },
}

impl fmt::Debug for Save {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Add(server) => f.debug_tuple("Add").field(server).finish(),
            Self::Replace { original, server } => f.debug_struct("Replace")
                .field("original", &opencode_kit::servers::redact_url_userinfo(original))
                .field("server", server).finish(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Editing { error: Option<Error> },
    Submitting { attempt: u64 },
    Closed,
}

#[derive(Debug, PartialEq, Eq)]
pub struct State {
    /// Most recent submission attempt started by this form (`0` before its first submit); issued
    /// attempts come from a process-wide monotonic counter starting at `1`.
    pub attempt: u64,
    pub target: Target,
    pub method: Method,
    pub draft: Draft,
    pub status: Status,
}

pub enum Event {
    MethodChanged(Method),
    FieldChanged(Field, String),
    /// Toggle for allowing this server to run tools on this computer.
    WorkerToggled(bool),
    /// The host's secure password field was edited; clears any error without cloning the secret.
    PasswordChanged,
    SubmitSucceeded { attempt: u64, http: Http },
    SubmitFailed { attempt: u64, error: Error },
    SubmitTimedOut { attempt: u64 },
    /// The edited server as the list has it now; None once it's removed.
    OriginalSynced(Option<Original>),
    Disposed,
}

#[derive(PartialEq, Eq)]
pub enum Effect {
    /// Redeem the link, then check the server: the edited address first, since the token works on
    /// every address of its server.
    ConnectLink { attempt: u64, link: String, preferred: Option<String> },
    ConnectHttp { attempt: u64, http: Http },
    TimerStart { attempt: u64 },
    TimerStop,
    Save(Save),
    Close { saved: bool },
}

impl fmt::Debug for Effect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConnectLink { attempt, .. } => f.debug_struct("ConnectLink").field("attempt", attempt).finish_non_exhaustive(),
            Self::ConnectHttp { attempt, http } => f.debug_struct("ConnectHttp").field("attempt", attempt).field("http", http).finish(),
            Self::TimerStart { attempt } => f.debug_struct("TimerStart").field("attempt", attempt).finish(),
            Self::TimerStop => f.write_str("TimerStop"),
            Self::Save(save) => f.debug_tuple("Save").field(save).finish(),
            Self::Close { saved } => f.debug_struct("Close").field("saved", saved).finish(),
        }
    }
}

impl State {
    pub fn new(target: Target) -> State {
        // A signed-out server needs a new pairing link; otherwise editing starts from its address.
        let (method, draft) = match &target {
            Target::Add => (Method::Link, Draft::default()),
            Target::Edit(o) => (
                if o.unauthorized { Method::Link } else { Method::Password },
                Draft {
                    link: String::new(),
                    url: o.url.clone(),
                    name: o.name.clone().unwrap_or_default(),
                    allow_worker: o.worker_enabled.unwrap_or(false),
                },
            ),
        };
        State { attempt: 0, target, method, draft, status: Status::Editing { error: None } }
    }

    fn error(&self) -> Option<&Error> {
        match &self.status {
            Status::Editing { error } => error.as_ref(),
            _ => None,
        }
    }

    fn close(&mut self) {
        if let Target::Edit(o) = &mut self.target {
            o.username = None;
            o.password = None;
        }
        self.status = Status::Closed;
    }

    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        if self.status == Status::Closed {
            return Vec::new();
        }
        match event {
            Event::Disposed => {
                let submitting = matches!(self.status, Status::Submitting { .. });
                self.close();
                if submitting { vec![Effect::TimerStop] } else { Vec::new() }
            }
            Event::OriginalSynced(original) => self.synced(original),
            Event::SubmitSucceeded { attempt, http } if self.status == (Status::Submitting { attempt }) => self.saved(http),
            Event::SubmitFailed { attempt, error } if self.status == (Status::Submitting { attempt }) => {
                self.status = Status::Editing { error: Some(error) };
                vec![Effect::TimerStop]
            }
            Event::SubmitTimedOut { attempt } if self.status == (Status::Submitting { attempt }) => {
                self.status = Status::Editing { error: Some(Error::ConnectionFailed) };
                vec![Effect::TimerStop]
            }
            _ if matches!(self.status, Status::Submitting { .. }) => Vec::new(),
            Event::MethodChanged(method) => {
                if self.method != method || self.error().is_some() {
                    self.method = method;
                    self.status = Status::Editing { error: None };
                }
                Vec::new()
            }
            Event::FieldChanged(field, value) => {
                let errored = self.error().is_some();
                let slot = match field {
                    Field::Link => &mut self.draft.link,
                    Field::Url => &mut self.draft.url,
                    Field::Name => &mut self.draft.name,
                };
                if *slot != value || errored {
                    *slot = value;
                    self.status = Status::Editing { error: None };
                }
                Vec::new()
            }
            Event::WorkerToggled(enabled) => {
                if self.draft.allow_worker != enabled || self.error().is_some() {
                    self.draft.allow_worker = enabled;
                    self.status = Status::Editing { error: None };
                }
                Vec::new()
            }
            Event::PasswordChanged => {
                if self.error().is_some() {
                    self.status = Status::Editing { error: None };
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Where the form points: a pasted pairing link wins, in either field; else the address and
    /// password. Reads `password` by borrow (from `SecretInput::expose_secret`) and allocates a
    /// non-`Clone`, capacity-zeroizing `SecretString` only when starting an HTTP check.
    pub fn submit(&mut self, password: &str) -> Vec<Effect> {
        if self.status == Status::Closed || matches!(self.status, Status::Submitting { .. }) {
            return Vec::new();
        }
        let value = if self.method == Method::Link { self.draft.link.clone() } else { self.draft.url.clone() };
        if pairing::pairing_link(&value).is_some() {
            let preferred = match &self.target {
                Target::Edit(o) => Some(o.url.clone()),
                Target::Add => None,
            };
            let attempt = next_attempt();
            self.attempt = attempt;
            self.status = Status::Submitting { attempt };
            return vec![Effect::ConnectLink { attempt, link: value, preferred }, Effect::TimerStart { attempt }];
        }
        if pairing::legacy_pairing_link(&value) {
            self.status = Status::Editing { error: Some(Error::LinkLegacy) };
            return Vec::new();
        }
        if self.method == Method::Link {
            let Some(address) = pairing::bare_server_address(&value) else {
                self.status = Status::Editing { error: Some(Error::LinkInvalid) };
                return Vec::new();
            };
            // A server address typed here belongs to the password form.
            self.method = Method::Password;
            self.draft.link.clear();
            self.draft.url = address;
            self.status = Status::Editing { error: None };
            return Vec::new();
        }
        let is_p2p = opencode_kit::client::parse_p2p_url(value.trim()).is_some();
        let Some(url) = (if is_p2p { pairing::normalize(&value) } else { pairing::server_address(&value) }) else {
            self.status = Status::Editing { error: Some(Error::AddressInvalid) };
            return Vec::new();
        };
        let password = (!is_p2p && !password.is_empty()).then_some(password);
        let name = Some(self.draft.name.trim().to_owned()).filter(|n| !n.is_empty());
        // Nothing changed: close, unless the server rejects these credentials, so saving checks them.
        if let Target::Edit(o) = &self.target
            && !o.unauthorized
            && url == o.url
            && name == o.name
            && self.draft.allow_worker == o.worker_enabled.unwrap_or(false)
            && match (password, o.password.as_ref()) {
                (None, None) => true,
                (Some(pw), Some(orig)) => orig.ct_eq_str(pw),
                _ => false,
            }
        {
            self.close();
            return vec![Effect::Close { saved: false }];
        }
        let (username, relays, p2p_device_id) = match &self.target {
            Target::Edit(o) if url == o.url => (
                password.is_some().then(|| o.username.clone()).flatten(),
                o.relays.clone(),
                o.p2p_device_id.clone(),
            ),
            _ => (None, None, None),
        };
        let attempt = next_attempt();
        self.attempt = attempt;
        self.status = Status::Submitting { attempt };
        vec![
            Effect::ConnectHttp {
                attempt,
                http: Http {
                    url,
                    username,
                    password: password.map(SecretString::new),
                    relays,
                    p2p_device_id,
                    server_name: None,
                },
            },
            Effect::TimerStart { attempt },
        ]
    }

    /// Whether the current form can submit to a paired device principal (pairing link/code,
    /// `p2p://` server, or an already paired server with a linked worker). Password-only auth
    /// receives HTTP 403 on `/api/experimental/device/self/worker`.
    pub fn supports_worker_handoff(&self) -> bool {
        if self.method == Method::Link {
            return true;
        }
        if pairing::pairing_link(&self.draft.url).is_some()
            || opencode_kit::client::parse_p2p_url(self.draft.url.trim()).is_some()
        {
            return true;
        }
        matches!(
            &self.target,
            Target::Edit(o) if o.worker_enabled == Some(true) || o.worker_server_pub.is_some()
        )
    }

    fn saved(&mut self, http: Http) -> Vec<Effect> {
        let value = if self.method == Method::Link { &self.draft.link } else { &self.draft.url };
        let name = Some(self.draft.name.trim().to_owned())
            .filter(|n| !n.is_empty())
            .or_else(|| http.server_name.clone().filter(|n| !n.trim().is_empty()))
            .or_else(|| pairing::pairing_link(value).and_then(|link| link.name));
        let allow_worker = self.draft.allow_worker && self.supports_worker_handoff();
        let server = Saved { http, name, worker_enabled: Some(allow_worker) };
        let save = match &self.target {
            Target::Edit(o) if o.url != server.http.url => Save::Replace { original: o.url.clone(), server },
            _ => Save::Add(server),
        };
        self.close();
        vec![Effect::TimerStop, Effect::Save(save), Effect::Close { saved: true }]
    }

    fn synced(&mut self, original: Option<Original>) -> Vec<Effect> {
        let Target::Edit(current) = &self.target else { return Vec::new() };
        // The edited server was removed elsewhere: there is nothing left to save to.
        let Some(original) = original else {
            let submitting = matches!(self.status, Status::Submitting { .. });
            self.close();
            let mut out = if submitting { vec![Effect::TimerStop] } else { Vec::new() };
            out.push(Effect::Close { saved: false });
            return out;
        };
        if *current != original {
            self.target = Target::Edit(original);
        }
        Vec::new()
    }
}

/// What the dialog shows (`selectServerConnectView`).
pub struct View {
    pub busy: bool,
    pub disabled: bool,
    pub signed_out: bool,
    pub error: Option<Error>,
}

pub fn view(s: &State) -> View {
    View {
        busy: matches!(s.status, Status::Submitting { .. }),
        disabled: !matches!(s.status, Status::Editing { .. }),
        signed_out: matches!(&s.target, Target::Edit(o) if o.unauthorized),
        error: s.error().cloned(),
    }
}
