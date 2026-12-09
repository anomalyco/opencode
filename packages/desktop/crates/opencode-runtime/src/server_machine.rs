//! The Add server and Edit server form (Desktop's `servers/connect/machine.ts`, the dialog's
//! surface): a pairing link or an address and password, and an optional name, checked against the
//! server before it's saved. `Submitting` carries the attempt its results must match; `Closed`
//! keeps the draft so the dialog shows its values as it goes, and ignores every later event, so
//! the form closes at most once. Desktop has no camera, so the scanner never shows.

use std::fmt;
use std::ops::Deref;

use rune::edit::Wiped;

use crate::pairing;

/// A backstop for a check that never answers: above the slowest real path (redeeming a link, then
/// two 30 s health checks).
pub const CONNECT_TIMEOUT_MS: u64 = 75_000;

/// A heap-allocated password or pairing token whose full capacity is overwritten with volatile
/// zeros on drop via `rune::edit::Wiped` and redacted in `Debug` output.
#[derive(Clone, Default)]
pub struct Secret(Wiped);

impl Secret {
    /// Wraps `value` so its allocation (including spare capacity) is wiped on drop.
    pub fn new(value: impl Into<String>) -> Self {
        Self(Wiped(value.into()))
    }

    pub fn as_str(&self) -> &str {
        self.0.0.as_str()
    }

    /// Transfers the underlying `String` to a non-zeroizing boundary without cloning a second copy.
    pub fn into_unprotected_string(mut self) -> String {
        std::mem::take(&mut self.0.0)
    }
}

impl Deref for Secret {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for Secret {}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Overwrites every byte (including spare capacity) of `s` with volatile zeros and empties it.
pub fn wipe_string(s: &mut String) {
    drop(Wiped(std::mem::take(s)));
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
#[derive(Clone, PartialEq, Eq)]
pub struct Original {
    pub url: String,
    pub name: Option<String>,
    pub password: Option<Secret>,
    pub unauthorized: bool,
}

impl fmt::Debug for Original {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Original")
            .field("url", &self.url)
            .field("name", &self.name)
            .field("password", &self.password)
            .field("unauthorized", &self.unauthorized)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Add,
    Edit(Original),
}

/// Non-secret form fields; the password stays solely in the host's secure `TextEdit` until submit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub link: String,
    pub url: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    LinkInvalid,
    LinkLegacy,
    AddressInvalid,
    /// Already worded: why the link didn't redeem.
    Redeem(String),
    ConnectionFailed,
}

/// Where a server lives.
#[derive(Clone, PartialEq, Eq)]
pub struct Http {
    pub url: String,
    pub password: Option<Secret>,
}

impl fmt::Debug for Http {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Http")
            .field("url", &self.url)
            .field("password", &self.password)
            .finish()
    }
}

/// A saved server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub http: Http,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Save {
    Add(Saved),
    /// The edit moved the server to another address.
    Replace { original: String, server: Saved },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Editing { error: Option<Error> },
    Submitting { attempt: u64 },
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub attempt: u64,
    pub target: Target,
    pub method: Method,
    pub draft: Draft,
    pub status: Status,
}

pub enum Event {
    MethodChanged(Method),
    FieldChanged(Field, String),
    /// The host's secure password field was edited; clears any error without cloning the secret.
    PasswordChanged,
    SubmitSucceeded { attempt: u64, http: Http },
    SubmitFailed { attempt: u64, error: Error },
    SubmitTimedOut { attempt: u64 },
    /// The edited server as the list has it now; None once it's removed.
    OriginalSynced(Option<Original>),
    Disposed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// password. Reads `password` by borrow and allocates a zeroizing `Secret` only when actually
    /// starting an HTTP check.
    pub fn submit(&mut self, password: &str) -> Vec<Effect> {
        if self.status == Status::Closed || matches!(self.status, Status::Submitting { .. }) {
            return Vec::new();
        }
        let value = if self.method == Method::Link { self.draft.link.clone() } else { self.draft.url.clone() };
        let attempt = self.attempt + 1;
        if pairing::pairing_link(&value).is_some() {
            let preferred = match &self.target {
                Target::Edit(o) => Some(o.url.clone()),
                Target::Add => None,
            };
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
        let Some(url) = pairing::server_address(&value) else {
            self.status = Status::Editing { error: Some(Error::AddressInvalid) };
            return Vec::new();
        };
        let password = (!password.is_empty()).then_some(password);
        let name = Some(self.draft.name.trim().to_owned()).filter(|n| !n.is_empty());
        // Nothing changed: close, unless the server rejects these credentials, so saving checks them.
        if let Target::Edit(o) = &self.target
            && !o.unauthorized
            && url == o.url
            && name == o.name
            && password == o.password.as_deref()
        {
            self.close();
            return vec![Effect::Close { saved: false }];
        }
        self.attempt = attempt;
        self.status = Status::Submitting { attempt };
        vec![Effect::ConnectHttp { attempt, http: Http { url, password: password.map(Secret::new) } }, Effect::TimerStart { attempt }]
    }

    fn saved(&mut self, http: Http) -> Vec<Effect> {
        let value = if self.method == Method::Link { &self.draft.link } else { &self.draft.url };
        let name = Some(self.draft.name.trim().to_owned())
            .filter(|n| !n.is_empty())
            .or_else(|| pairing::pairing_link(value).and_then(|link| link.name));
        let server = Saved { http, name };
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
