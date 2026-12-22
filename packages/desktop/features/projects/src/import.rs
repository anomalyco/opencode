//! Import session: a session export (JSON) picked from disk, imported into a project through
//! `experimental/session/import`: Desktop's `ProjectImportState`
//! (`home/projects/import-machine.ts:15-19`) and its driver (`home/projects/actions.tsx:61-152`).
//! One import at a time; while the transcript uploads, a toast says so; the imported session
//! opens only while the window still shows where the import was asked from.

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use opencode_i18n::t;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::{Route, ServerKey};
use opencode_kit::wire_error::WireError;
#[cfg(not(target_arch = "wasm32"))]
use opencode_servers::health::is_unauthorized;
use rune::machine::{Attempt, Effects, Seq};
use rune::{FileDialogOptions, Tx};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Value, json};

use crate::host::{ProjectsHost, on_server};
#[cfg(not(target_arch = "wasm32"))]
use crate::jobs::ProjectsJob;

/// `ProjectImportTarget`: where the import was asked from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub server: ServerKey,
    pub directory: String,
    pub origin: Route,
}

#[derive(Clone, Debug, Default)]
pub enum State {
    #[default]
    Idle,
    /// The file picker is open.
    Picking { attempt: Attempt, target: Target },
    /// The transcript uploads; `toast` is the pending toast's id. `job` stays live while the
    /// upload worker or queued reply owns the job token; `queue` (when supplied by the host)
    /// stays live until the target server half's job queue is dropped or replaced.
    Importing { attempt: Attempt, target: Target, toast: u64, job: Weak<()>, queue: Option<Weak<()>> },
}

impl PartialEq for State {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Idle, Self::Idle) => true,
            (Self::Picking { attempt: a1, target: t1 }, Self::Picking { attempt: a2, target: t2 }) => {
                a1 == a2 && t1 == t2
            }
            (
                Self::Importing { attempt: a1, target: t1, toast: o1, job: j1, queue: q1 },
                Self::Importing { attempt: a2, target: t2, toast: o2, job: j2, queue: q2 },
            ) => {
                a1 == a2
                    && t1 == t2
                    && o1 == o2
                    && j1.ptr_eq(j2)
                    && match (q1, q2) {
                        (Some(a), Some(b)) => a.ptr_eq(b),
                        (None, None) => true,
                        _ => false,
                    }
            }
            _ => false,
        }
    }
}

#[derive(Default)]
pub struct Import {
    seq: Seq,
    pub state: State,
    /// Armed with [`poll`] while [`State::Importing`] so `home::poll` avoids a static edge.
    pub(crate) poll_fn: Option<fn(&mut dyn ProjectsHost, &mut Tx) -> bool>,
}

#[derive(Debug)]
pub enum Event {
    /// `import.requested`.
    Requested(Target),
    /// `picker.closed`: the file picked, `None` when the picker was cancelled.
    Picked { attempt: Attempt, file: Option<PathBuf> },
    /// `picker.failed`.
    PickerFailed { attempt: Attempt, why: String },
    /// `import.succeeded`; `here` is where the window is now.
    Imported { attempt: Attempt, session: Box<SessionInfo>, here: Route },
    /// `import.failed`.
    Failed { attempt: Attempt, why: String },
}

#[derive(Debug)]
pub enum Effect {
    /// `picker.open`.
    Pick { attempt: Attempt },
    /// `toast.pending.show` and `upload.start`.
    Upload { attempt: Attempt, target: Target, file: PathBuf },
    /// `toast.pending.dismiss`.
    Dismiss(u64),
    /// `toast.failed`.
    Fail(String),
    /// `session.open`.
    Open { target: Target, session: SessionInfo },
    /// `session.remember`: the imported session joins the lists without switching tabs.
    Remember { target: Target, session: SessionInfo },
}

impl Import {
    /// Whether an import is under way (`selectProjectImporting`).
    pub fn importing(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// `transitionProjectImport`.
    pub fn step(&mut self, event: Event) -> Effects<Effect> {
        match (&self.state, event) {
            // A second Import session while the picker is open or a transcript uploads would run two.
            (State::Idle, Event::Requested(target)) => {
                let attempt = self.seq.next();
                self.state = State::Picking { attempt, target };
                Effects::one(Effect::Pick { attempt })
            }
            (State::Picking { attempt, target }, Event::Picked { attempt: a, file }) if *attempt == a => {
                let (attempt, target) = (*attempt, target.clone());
                self.state = State::Idle;
                self.poll_fn = None;
                match file {
                    Some(file) => Effects::one(Effect::Upload { attempt, target, file }),
                    None => Effects::none(),
                }
            }
            (State::Picking { attempt, .. }, Event::PickerFailed { attempt: a, why }) if *attempt == a => {
                self.state = State::Idle;
                self.poll_fn = None;
                Effects::one(Effect::Fail(why))
            }
            (State::Importing { attempt, toast, .. }, Event::Failed { attempt: a, why }) if *attempt == a => {
                let toast = *toast;
                self.state = State::Idle;
                self.poll_fn = None;
                Effects::two(Effect::Dismiss(toast), Effect::Fail(why))
            }
            // The reader moved on while the transcript uploaded: the import doesn't pull them away.
            (State::Importing { attempt, target, toast, .. }, Event::Imported { attempt: a, session, here }) if *attempt == a => {
                let (target, toast) = (target.clone(), *toast);
                self.state = State::Idle;
                self.poll_fn = None;
                let land = if here == target.origin { Effect::Open { target, session: *session } } else { Effect::Remember { target, session: *session } };
                Effects::two(Effect::Dismiss(toast), land)
            }
            _ => Effects::none(),
        }
    }

    /// The upload started with its pending toast and liveness tokens.
    pub fn uploading(&mut self, attempt: Attempt, target: Target, toast: u64, job: Weak<()>, queue: Option<Weak<()>>) {
        self.state = State::Importing { attempt, target, toast, job, queue };
        self.poll_fn = Some(poll);
    }
}

/// Import session into `directory` of the active server (`importSession`).
pub fn import_session(host: &mut dyn ProjectsHost, directory: &str, tx: &mut Tx) {
    let target = Target {
        server: host.active_server(),
        directory: directory.to_owned(),
        origin: host.current_route(),
    };
    step_host(host, Event::Requested(target), tx);
}

/// Steps the import machine on `host` and runs all emitted effects.
pub fn step_host(host: &mut dyn ProjectsHost, event: Event, tx: &mut Tx) {
    let effects = host.project_state_mut().import.step(event);
    for effect in effects {
        match effect {
            Effect::Pick { attempt } => {
                let options = FileDialogOptions { title: t!("command.session.import").into(), ..Default::default() }
                    .filter("JSON", &["json"]);
                host.open_file_dialog(
                    options,
                    tx,
                    Box::new(move |h, result, tx| {
                        let ev = match result {
                            Ok(file) => Event::Picked { attempt, file },
                            Err(why) => Event::PickerFailed { attempt, why },
                        };
                        step_host(h, ev, tx);
                    }),
                );
            }
            #[cfg(not(target_arch = "wasm32"))]
            Effect::Upload { attempt, target, file } => {
                let toast = host.toast_waiting(t!("toast.session.import.pending"));
                let token = Arc::new(());
                host.project_state_mut().import.uploading(attempt, target.clone(), toast, Arc::downgrade(&token), None);
                tx.instant();
                upload_session(host, attempt, target, &file, token, tx);
            }
            #[cfg(target_arch = "wasm32")]
            Effect::Upload { attempt, target, .. } => {
                let toast = host.toast_waiting(t!("toast.session.import.pending"));
                let token = Arc::new(());
                host.project_state_mut().import.uploading(attempt, target, toast, Arc::downgrade(&token), None);
                tx.instant();
                let why = "operation not supported on this platform".to_owned();
                step_host(host, Event::Failed { attempt, why }, tx);
            }
            Effect::Dismiss(toast) => host.toast_dismiss(toast),
            Effect::Fail(why) => host.toast_fail(t!("common.requestFailed"), &why),
            Effect::Open { target, session } => {
                let id = session.id.clone();
                remember_session(host, &target.server, session);
                host.open_session(&target.server, &id, tx);
            }
            Effect::Remember { target, session } => remember_session(host, &target.server, session),
        }
    }
    tx.instant();
}

/// Each poll: fails an in-flight import once its off-thread job/reply is dropped or its target
/// server half's job queue is removed or replaced (for example on server removal, `401` sign-out,
/// or same-key half replacement). Reads `state_untracked()` and weak refcounts only—no
/// `on_server` swap or `snap::snap`.
pub fn poll(host: &mut dyn ProjectsHost, tx: &mut Tx) -> bool {
    let attempt = match &host.project_state().state_untracked().import.state {
        State::Importing { attempt, job, queue, .. } => {
            if job_alive(job, queue.as_ref()) {
                return false;
            }
            *attempt
        }
        State::Idle | State::Picking { .. } => return false,
    };
    step_host(host, Event::Failed { attempt, why: t!("common.requestFailed").to_owned() }, tx);
    true
}

pub(crate) fn apply_uploaded(
    host: &mut dyn ProjectsHost,
    attempt: Attempt,
    result: Result<SessionInfo, WireError>,
    tx: &mut Tx,
) {
    let event = match result {
        Ok(session) => Event::Imported { attempt, session: Box::new(session), here: host.current_route() },
        Err(e) => Event::Failed { attempt, why: host.format_wire_error("", &e) },
    };
    step_host(host, event, tx);
}

#[cfg(not(target_arch = "wasm32"))]
fn target_server_listed(host: &dyn ProjectsHost, server: &ServerKey) -> bool {
    host.server_is_listed_in_runtime(server) || (server.is_sidecar() && host.own_server_base().is_some())
}

fn job_alive(job: &Weak<()>, queue: Option<&Weak<()>>) -> bool {
    job.strong_count() > 0 && queue.is_none_or(|q| q.strong_count() > 0)
}

fn remember_session(host: &mut dyn ProjectsHost, server: &ServerKey, session: SessionInfo) {
    let _ = on_server(host, server, |h| {
        if let Some(sessions) = h.sessions_mut()
            && !sessions.iter().any(|x| x.id == session.id)
        {
            sessions.insert(0, session);
        }
    });
}

/// Reads the export and imports it into `target`'s folder on a worker; what it reads that
/// isn't an export fails the import, as a server rejecting it does.
#[cfg(not(target_arch = "wasm32"))]
fn upload_session(
    host: &mut dyn ProjectsHost,
    attempt: Attempt,
    target: Target,
    path: &Path,
    token: Arc<()>,
    tx: &mut Tx,
) {
    let parsed = std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|e| e.to_string()));
    let mut payload = match parsed {
        Ok(Value::Object(map)) => map,
        Ok(_) => return step_host(host, Event::Failed { attempt, why: t!("rune.home.import.notExport").to_owned() }, tx),
        Err(why) => return step_host(host, Event::Failed { attempt, why }, tx),
    };
    if !host.is_live() {
        return step_host(host, Event::Failed { attempt, why: t!("rune.jobs.readOnly").to_owned() }, tx);
    }
    if !target_server_listed(host, &target.server) || is_unauthorized(host.server_health(&target.server).as_ref()) {
        return step_host(host, Event::Failed { attempt, why: t!("common.requestFailed").to_owned() }, tx);
    }
    payload.insert("location".into(), json!({ "directory": target.directory }));
    let queued = on_server(host, &target.server, |h| match (h.can_write(), h.live_server().is_some()) {
        (true, true) => {
            let queue = h.server_jobs_token();
            h.spawn_job(ProjectsJob::ImportSession { attempt, payload, token });
            Ok(queue)
        }
        (false, true) => Err(t!("rune.jobs.readOnly").to_owned()),
        (_, false) => Err(t!("common.requestFailed").to_owned()),
    });
    match queued {
        Some(Ok(queue)) => {
            let live = match &mut host.project_state_mut().import.state {
                State::Importing { attempt: a, job, queue: slot, .. } if *a == attempt => {
                    *slot = queue;
                    job_alive(job, slot.as_ref())
                }
                _ => true,
            };
            if !live {
                step_host(host, Event::Failed { attempt, why: t!("common.requestFailed").to_owned() }, tx);
            }
        }
        Some(Err(why)) => step_host(host, Event::Failed { attempt, why }, tx),
        None => step_host(host, Event::Failed { attempt, why: t!("common.requestFailed").to_owned() }, tx),
    }
}
