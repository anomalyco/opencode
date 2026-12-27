//! The plugin host's state machines, each an `enum` and a pure `step(state, event) -> (state,
//! effects)`: a plugin's life ([`Life`]), the trust its files have ([`Trust`]), its hot reload
//! ([`Hot`]) and a cached server read ([`Ticket`]). The host carries the effects out; nothing
//! here touches the app.
//!
//! Official Desktop's main-process plugin host keeps a plugin's life in `lifecycle-machine.ts`;
//! trust and hot reload have no Desktop counterpart.

use std::any::Any;
use std::rc::Rc;

use rune_psychoscript::{Metrics, ScriptError};

use crate::hot::Prepared;

/// Object-safe handle to a hosted PsychoScript VM so `Life` and `AppHalf` store VMs without
/// referencing `rune_psychoscript::Script` (or its `Drop` glue) from the initial Wasm module.
pub trait LiveVm: 'static {
    fn as_any(&self) -> &dyn Any;
    fn vm_id(&self) -> Option<u64>;
    fn version(&self) -> u64;
    fn next_deadline(&self) -> Option<f64>;
    fn is_entered(&self) -> bool;
    fn memory(&self) -> usize;
    fn metrics(&self) -> Metrics;
    fn error(&self) -> Option<ScriptError>;
}

// ---- Life ------------------------------------------------------------------------------------

/// Where a plugin is in its life.
///
/// ```text
/// Discovered ─┬─ Refuse ──▶ Refused
///             ├─ NeedTrust ▶ AwaitingTrust ─ Load ─┐
///             ├─ Disable ──▶ Disabled ───── Load ──┤
///             ├─ Doze ─────▶ Dormant ────── Load ──┤
///             └─ Load ─────────────────────────────┴▶ Loading ─ Started ──▶ Running ⇄ Reloading
///                                                       └─ StartFailed ▶ Errored ─ Load ▶ Loading
/// Running / Reloading / Errored / Dormant ─ Disable ▶ Disabled
/// Running / Reloading / Errored ─ NeedTrust ▶ AwaitingTrust (its files changed)
/// ```
///
/// `Loading` also covers the wait for the plugin's stored values: its scripts start once they're
/// in memory. `Dormant` is a plugin that may run but hasn't started: what it contributes is listed
/// from its last start's record (`dormant`), and its first use starts it (`Load`). A running
/// built-in nothing shows goes back to it at rest: `Sleep` stops it (`Running` to `Discovered`),
/// then `Doze`.
pub enum Life {
    Discovered,
    /// Its manifest, platform or id keeps it from loading.
    Refused(String),
    /// A third-party plugin whose files the user hasn't OKed ([`Trust`]).
    AwaitingTrust,
    Disabled,
    /// It may run and isn't started yet: its contributions come from its record until its first use.
    Dormant,
    /// Its window half's script is being started.
    Loading,
    Running(Box<dyn LiveVm>),
    /// A new VM for its new files is being swapped in; the running one keeps serving until then.
    Reloading(Box<dyn LiveVm>),
    /// Its setup failed. When a VM was created, the script stays so surfaces show the error card.
    Errored { error: String, script: Option<Box<dyn LiveVm>> },
}

pub enum LifeEvent {
    Refuse(String),
    NeedTrust,
    Disable,
    /// It may run, and waits for its first use (`Dormant`).
    Doze,
    /// A running built-in nothing shows goes back to waiting for its use (`dormant::sleep_unused`):
    /// its script stops, and `Doze` follows with its record.
    Sleep,
    Load,
    Started(Box<dyn LiveVm>),
    StartFailed(Option<Box<dyn LiveVm>>, String),
    Reload,
    Reloaded(Result<(), String>),
}

pub enum LifeEffect {
    /// Start the window half's script.
    Start,
    /// Stop this script: fire `Disposing`, withdraw what it contributed, reap its processes.
    Stop(Box<dyn LiveVm>),
    /// Write a line to the console.
    Report(String),
}

impl Life {
    pub fn step(self, event: LifeEvent) -> (Life, Vec<LifeEffect>) {
        use Life as L;
        use LifeEffect as F;
        use LifeEvent as E;
        match (self, event) {
            (L::Discovered, E::Refuse(why)) => (L::Refused(why), vec![]),
            (L::Discovered | L::Disabled, E::NeedTrust) => (L::AwaitingTrust, vec![]),
            // Its files changed under it: it stops until the user OKs the new ones.
            (L::Running(s) | L::Reloading(s) | L::Errored { script: Some(s), .. }, E::NeedTrust) => (L::AwaitingTrust, vec![F::Stop(s)]),
            (L::Errored { script: None, .. }, E::NeedTrust) => (L::AwaitingTrust, vec![]),
            (L::Discovered | L::AwaitingTrust | L::Dormant | L::Errored { script: None, .. }, E::Disable) => (L::Disabled, vec![]),
            (L::Discovered | L::Loading, E::Doze) => (L::Dormant, vec![]),
            (L::Running(s), E::Sleep) => (L::Discovered, vec![F::Stop(s)]),
            (L::Running(s) | L::Reloading(s) | L::Errored { script: Some(s), .. }, E::Disable) => (L::Disabled, vec![F::Stop(s)]),
            (L::Discovered | L::AwaitingTrust | L::Disabled | L::Dormant, E::Load) => (L::Loading, vec![F::Start]),
            (L::Errored { script: Some(script), .. }, E::Load | E::Reload) => (L::Loading, vec![F::Stop(script), F::Start]),
            (L::Errored { script: None, .. }, E::Load | E::Reload) => (L::Loading, vec![F::Start]),
            (L::Loading, E::Started(s)) => (L::Running(s), vec![]),
            (L::Loading, E::StartFailed(script, error)) => (L::Errored { error: error.clone(), script }, vec![F::Report(error)]),
            (L::Running(s), E::Reload) => (L::Reloading(s), vec![]),
            (L::Reloading(s), E::Reloaded(Ok(()))) => (L::Running(s), vec![]),
            // A failed reload keeps the running VM; the console says why.
            (L::Reloading(s), E::Reloaded(Err(e))) => (L::Running(s), vec![F::Report(e)]),
            (state, _) => (state, vec![]),
        }
    }

    /// The script, in the states that have one.
    pub fn script(&self) -> Option<&dyn LiveVm> {
        match self {
            Life::Running(s) | Life::Reloading(s) | Life::Errored { script: Some(s), .. } => Some(s.as_ref()),
            _ => None,
        }
    }

    /// Whether its contributions are live: running, or swapping in new files.
    pub fn running(&self) -> bool {
        matches!(self, Life::Running(_) | Life::Reloading(_))
    }

    /// Whether its contributions are listed: running, or dormant (from its record).
    pub fn listed(&self) -> bool {
        self.running() || matches!(self, Life::Dormant)
    }

    /// The word Settings shows.
    pub fn label(&self) -> &str {
        match self {
            Life::Discovered => "Found",
            Life::Refused(_) => "Not loaded",
            Life::AwaitingTrust => "Waiting for your OK",
            Life::Disabled => "Off",
            // On as far as the user can tell: its contributions are there, and it starts at first use.
            Life::Dormant => "On",
            Life::Loading => "Loading",
            Life::Running(_) => "On",
            Life::Reloading(_) => "Reloading",
            Life::Errored { .. } => "Failed",
        }
    }

    /// Why it isn't running, when something stopped it.
    pub fn why(&self) -> Option<&str> {
        match self {
            Life::Refused(why) | Life::Errored { error: why, .. } => Some(why),
            _ => None,
        }
    }
}

// ---- Trust -----------------------------------------------------------------------------------

/// What the user said about a plugin's files, as their SHA-256 (`hash`) names them, and whether
/// that answer is durable. Built-ins and `--plugin-dir` plugins never ask; a third-party plugin
/// asks once, and again when its files change. The OK is a Tier 0 record (`plugin_trust`): the
/// plugin runs only once it's on disk, so a crash can't lose an answer the plugin ran under, and
/// it's for those bytes only (a reload that reads other bytes asks again).
///
/// ```text
/// Unknown ─ Accept ▶ Granting ─ Saved(Ok) ▶ Granted
///                             └ Saved(Err) ▶ GrantedThisRun     Unknown ─ Later ▶ Deferred ─ Ask ▶ Unknown
/// Granting / Granted / GrantedThisRun ─ Revoke ▶ Unknown (forgotten: turned off)
/// any but NotNeeded ─ FilesChanged(h) ▶ Unknown(h)
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trust {
    NotNeeded,
    /// The prompt shows for it.
    Unknown { hash: String },
    /// "Not now": no prompt again this launch unless the user turns it on.
    Deferred { hash: String },
    /// The user said yes; the record is being made durable and the plugin waits for it.
    Granting { hash: String },
    /// The user said yes, and the record is on disk.
    Granted { hash: String },
    /// The user said yes but the record couldn't be saved: it runs this launch and asks again next.
    GrantedThisRun { hash: String },
}

pub enum TrustEvent {
    Accept,
    Later,
    /// The user turned it on again: ask once more.
    Ask,
    /// The grant's record landed (or couldn't).
    Saved(Result<(), String>),
    /// The user turned it off: the OK is forgotten with it.
    Revoke,
    /// Its files were read again and hash to this: an OK for other bytes doesn't hold.
    FilesChanged(String),
}

pub enum TrustEffect {
    /// Write `hash` as trusted for the plugin (and it on) in one durable record; answer `Saved`.
    Save(String),
    /// Write the plugin's record without its trust.
    Forget,
    /// Load the plugin ([`LifeEvent::Load`]).
    Load,
    /// Write a line to the console.
    Report(String),
}

impl Trust {
    /// Its trust at launch: `saved` is the hash the user OKed before, if any.
    pub fn at_launch(needs_trust: bool, hash: &str, saved: Option<&String>) -> Trust {
        match (needs_trust, saved) {
            (false, _) => Trust::NotNeeded,
            (true, Some(s)) if s == hash => Trust::Granted { hash: hash.to_owned() },
            (true, _) => Trust::Unknown { hash: hash.to_owned() },
        }
    }

    pub fn step(self, event: TrustEvent) -> (Trust, Vec<TrustEffect>) {
        use Trust as T;
        use TrustEffect as F;
        use TrustEvent as E;
        match (self, event) {
            (T::Unknown { hash } | T::Deferred { hash }, E::Accept) => (T::Granting { hash: hash.clone() }, vec![F::Save(hash)]),
            (T::Granting { hash }, E::Saved(Ok(()))) => (T::Granted { hash }, vec![F::Load]),
            (T::Granting { hash }, E::Saved(Err(e))) => (
                T::GrantedThisRun { hash },
                vec![
                    F::Load,
                    F::Report(format!("Couldn't save that you enabled this plugin ({e}); it runs now and asks again next launch")),
                ],
            ),
            (T::Unknown { hash }, E::Later) => (T::Deferred { hash }, vec![]),
            (T::Deferred { hash }, E::Ask) => (T::Unknown { hash }, vec![]),
            (T::Granting { hash } | T::Granted { hash } | T::GrantedThisRun { hash }, E::Revoke) => (T::Unknown { hash }, vec![F::Forget]),
            (T::NotNeeded, E::FilesChanged(_)) => (T::NotNeeded, vec![]),
            (T::Granted { hash: old }, E::FilesChanged(hash)) if old == hash => (T::Granted { hash }, vec![]),
            (T::GrantedThisRun { hash: old }, E::FilesChanged(hash)) if old == hash => (T::GrantedThisRun { hash }, vec![]),
            (_, E::FilesChanged(hash)) => (T::Unknown { hash }, vec![]),
            (state, _) => (state, vec![]),
        }
    }

    /// Whether the plugin may run.
    pub fn allows(&self) -> bool {
        matches!(self, Trust::NotNeeded | Trust::Granted { .. } | Trust::GrantedThisRun { .. })
    }
}

// ---- Hot reload ------------------------------------------------------------------------------

/// A plugin folder's save-to-reload: the watcher's thread reads and compiles; meanwhile the UI
/// thread builds the next VM's base, then swaps.
///
/// ```text
/// Idle ─ Changed ▶ Compiling + Prewarm ─ Compiled(Ok) ▶ Idle + Swap
///                            └ Compiled(Err) ▶ Failed + Report ─ Changed ▶ Compiling
/// ```
pub enum Hot {
    Idle,
    Compiling,
    /// The last save didn't compile; the running VM stays until a save that does.
    Failed(String),
}

pub enum HotEvent {
    Changed,
    Compiled(Result<Box<Prepared>, String>),
}

pub enum HotEffect {
    /// Build the next VM's base while the compile runs (`Script::prewarm`).
    Prewarm,
    Swap(Box<Prepared>),
    Report(String),
}

impl Hot {
    pub fn step(self, event: HotEvent) -> (Hot, Vec<HotEffect>) {
        match (self, event) {
            (_, HotEvent::Changed) => (Hot::Compiling, vec![HotEffect::Prewarm]),
            (_, HotEvent::Compiled(Ok(p))) => (Hot::Idle, vec![HotEffect::Swap(p)]),
            (_, HotEvent::Compiled(Err(e))) => (Hot::Failed(e.clone()), vec![HotEffect::Report(e)]),
        }
    }
}

// ---- Tickets: cached server reads --------------------------------------------------------------

/// A read's answer: its text and, once a render asked for it, the JSON value decoded in the VM;
/// or, for a read that asked for them, the items its answer lists, split off the UI thread.
#[derive(Clone)]
pub struct Body {
    pub text: Rc<str>,
    pub items: Option<Rc<Items>>,
    /// Whether this body landed as split `items` (stays `true` after `items` is dropped once
    /// pinned in the adopted plugin VM so cache hits still expose `{ items, json }`).
    pub has_items: bool,
    pub generation: i64,
    /// Generation when this body's `text`/`items` payload landed via `Ok`, preserved when a
    /// subsequent `Err` reload keeps `last` under a newer `generation`.
    pub payload_generation: i64,
}

/// An answer split into the items it lists and the rest of it (its other members).
#[derive(Debug)]
pub struct Items {
    pub list: Vec<Item>,
    pub rest: serde_json::Value,
}

/// One item of an answer that lists them (`{ "data": [...] }` or `[...]`): its `id`, `type` and
/// `time.created`, and its JSON.
#[derive(Clone, Debug)]
pub struct Item {
    pub id: String,
    pub kind: String,
    pub created: Option<f64>,
    pub text: String,
}

/// What a read fetched, on the job thread.
pub struct Fetched {
    pub text: String,
    pub items: Option<Items>,
}

/// One cached server read (`Server:Resource(path, version)`): asked for at a version, answered
/// later. A read asked for at a new version keeps showing the last answer while it loads.
///
/// Each fetch carries a caller-supplied `attempt` token and each landed answer takes a monotonic
/// `generation` floor, so dropping and recreating a ticket (for example via `Server:Invalidate` or
/// idle pruning) never lets an older in-flight fetch land on a new read or reuses an earlier
/// generation number.
///
/// ```text
/// Empty ─ Ask(v, a) ▶ Loading(v, a) ─ Land(a, g, Ok) ▶ Ready(v) ─ Ask(w≠v, b) ▶ Loading(w, b, last)
///                                   └ Land(a, g, Err) ▶ Failed(v)
/// ```
#[derive(Default)]
pub enum Ticket {
    #[default]
    Empty,
    Loading { version: u64, attempt: u64, last: Option<Body> },
    Ready { version: u64, body: Body },
    Failed { version: u64, error: String, last: Option<Body> },
}

pub enum TicketEvent {
    Ask { version: u64, attempt: u64 },
    Land { attempt: u64, generation: i64, answer: Result<Fetched, String> },
}

pub enum TicketEffect {
    Fetch(u64),
}

impl Ticket {
    pub fn step(self, event: TicketEvent) -> (Ticket, Vec<TicketEffect>) {
        use Ticket as T;
        match (self, event) {
            (T::Loading { version, attempt, last }, TicketEvent::Ask { version: v, .. }) if v == version => {
                (T::Loading { version, attempt, last }, vec![])
            }
            (T::Ready { version, body }, TicketEvent::Ask { version: v, .. }) if v == version => (T::Ready { version, body }, vec![]),
            (T::Failed { version, error, last }, TicketEvent::Ask { version: v, .. }) if v == version => {
                (T::Failed { version, error, last }, vec![])
            }
            (state, TicketEvent::Ask { version: v, attempt }) => {
                (T::Loading { version: v, attempt, last: state.body().cloned() }, vec![TicketEffect::Fetch(attempt)])
            }
            (T::Loading { version, attempt, last }, TicketEvent::Land { attempt: a, generation, answer }) if a == attempt => {
                let generation = generation.max(last.as_ref().map_or(0, |b| b.generation) + 1);
                match answer {
                    Ok(f) => {
                        let has_items = f.items.is_some();
                        (
                            T::Ready {
                                version,
                                body: Body {
                                    text: f.text.into(),
                                    items: f.items.map(Rc::new),
                                    has_items,
                                    generation,
                                    payload_generation: generation,
                                },
                            },
                            vec![],
                        )
                    }
                    Err(error) => (
                        T::Failed {
                            version,
                            error,
                            last: last
                                .map(|b| Body { generation, ..b })
                                .or(Some(Body {
                                    text: "".into(),
                                    items: None,
                                    has_items: false,
                                    generation,
                                    payload_generation: generation,
                                })),
                        },
                        vec![],
                    ),
                }
            }
            // An answer for an attempt nobody waits for any more.
            (state, TicketEvent::Land { .. }) => (state, vec![]),
        }
    }

    /// The last answer's body, if any.
    pub fn body(&self) -> Option<&Body> {
        match self {
            Ticket::Empty => None,
            Ticket::Loading { last, .. } | Ticket::Failed { last, .. } => last.as_ref(),
            Ticket::Ready { body, .. } => Some(body),
        }
    }

    /// Mutable access to the last answer's body, if any.
    pub fn body_mut(&mut self) -> Option<&mut Body> {
        match self {
            Ticket::Empty => None,
            Ticket::Loading { last, .. } | Ticket::Failed { last, .. } => last.as_mut(),
            Ticket::Ready { body, .. } => Some(body),
        }
    }

    /// Changes when what a render reads off it does.
    pub fn generation(&self) -> (i64, bool) {
        (self.body().map_or(0, |b| b.generation), matches!(self, Ticket::Loading { .. }))
    }
}

// ---- Project request (Layout:OpenProject) -----------------------------------------------------

/// `PROJECT_REQUEST_TTL_MS` (`runtime/plugin/host-layout-machine.ts`).
pub const PROJECT_REQUEST_TTL_MS: u64 = 30_000;

/// `ProjectRequestState`; the timer's due time rides along while it waits (the app's clock).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ProjectRequest {
    #[default]
    Idle,
    Waiting { attempt: rune::machine::Attempt, server: String, title: String, due: f64 },
}

pub enum ProjectRequestEvent {
    Request { server: String, title: String, listed: bool, now: f64 },
    Listed { server: String },
    Expire { attempt: rune::machine::Attempt },
}

#[derive(Debug, PartialEq)]
pub enum ProjectRequestEffect {
    OpenPicker { server: String, title: String },
    /// The app's clock time the expiry is due.
    ScheduleExpire(f64),
}

impl ProjectRequest {
    fn attempt(&self, last: rune::machine::Attempt) -> rune::machine::Attempt {
        match self {
            ProjectRequest::Idle => last,
            ProjectRequest::Waiting { attempt, .. } => *attempt,
        }
    }

    /// The server a waiting request needs listed (`selectWaitingProjectServer`).
    pub fn waiting(&self) -> Option<&str> {
        match self {
            ProjectRequest::Waiting { server, .. } => Some(server),
            ProjectRequest::Idle => None,
        }
    }
}

/// `transitionProjectRequest`; `last` is the attempt the idle state carries in Desktop's.
pub fn step_project_request(state: &mut ProjectRequest, last: &mut rune::machine::Attempt, event: ProjectRequestEvent) -> Vec<ProjectRequestEffect> {
    match event {
        ProjectRequestEvent::Request { server, title, listed: true, .. } => {
            *last = state.attempt(*last);
            *state = ProjectRequest::Idle;
            vec![ProjectRequestEffect::OpenPicker { server, title }]
        }
        ProjectRequestEvent::Request { server, title, listed: false, now } => {
            let attempt = rune::machine::Attempt(state.attempt(*last).0 + 1);
            *last = attempt;
            let due = now + PROJECT_REQUEST_TTL_MS as f64 / 1000.0;
            *state = ProjectRequest::Waiting { attempt, server, title, due };
            vec![ProjectRequestEffect::ScheduleExpire(due)]
        }
        ProjectRequestEvent::Listed { server } => match std::mem::take(state) {
            ProjectRequest::Waiting { attempt, server: waiting, title, .. } if waiting == server => {
                *last = attempt;
                vec![ProjectRequestEffect::OpenPicker { server, title }]
            }
            other => {
                *state = other;
                Vec::new()
            }
        },
        ProjectRequestEvent::Expire { attempt } => {
            if matches!(state, ProjectRequest::Waiting { attempt: a, .. } if *a == attempt) {
                *last = attempt;
                *state = ProjectRequest::Idle;
            }
            Vec::new()
        }
    }
}
