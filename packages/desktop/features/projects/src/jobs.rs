//! Off-thread server jobs scheduled by `opencode-feature-projects` (`ProjectsJob`,
//! `RemoteRequest`, `ProjectsReply`) and applied back on the UI thread via [`apply_reply`].

use std::sync::Arc;

use opencode_kit::client::Server;
use opencode_kit::model::{SessionInfo, parse_session};
use opencode_kit::wire_error::WireError;
use rune::Tx;
use rune::machine::Attempt;
use serde_json::{Map, Value};

use crate::host::ProjectsHost;
use crate::import;
use crate::remote_picker::{self, Dir};

/// Background server request dispatched by [`ProjectsHost::spawn_job`].
#[derive(Clone, Debug)]
pub enum ProjectsJob {
    /// `POST /api/experimental/session/import` against the window's active live server.
    /// `token` stays alive through the worker and queued reply until [`apply_reply`] completes,
    /// so [`crate::import::poll`] detects dropped jobs, failed spawns, and worker panics.
    ImportSession {
        attempt: Attempt,
        payload: Map<String, Value>,
        token: Arc<()>,
    },
    /// Request against an explicit [`Server`] connection (the remote folder picker may browse
    /// a server other than the window's checked-out one).
    Remote {
        server: Server,
        request: RemoteRequest,
    },
    /// Local filesystem directory listing fallback (used on Linux when `xdg-desktop-portal` is
    /// unavailable and no live local server handle is connected).
    #[cfg(not(target_arch = "wasm32"))]
    Local {
        home: String,
        start: String,
        request: RemoteRequest,
    },
    /// `git clone -- <url> <target>` for the Add project dialog.
    #[cfg(not(target_arch = "wasm32"))]
    Clone {
        attempt: Attempt,
        url: String,
        target: String,
        control: Arc<crate::add_project::CloneControl>,
    },
}

/// Off-thread request for the remote directory picker dialog.
#[derive(Clone, Debug)]
pub enum RemoteRequest {
    /// `GET /api/location` to infer the server's home and initial directory.
    Locate { attempt: Attempt },
    /// `GET /api/fs/list` for subdirectories under `dir`, scoped to the picker's fixed server `location`.
    ListDirs { location: Option<String>, dir: String, attempt: Attempt, fresh: bool },
}

/// Result of a [`ProjectsJob`], applied on the UI thread by [`apply_reply`].
#[derive(Clone, Debug)]
pub enum ProjectsReply {
    SessionImported {
        attempt: Attempt,
        result: Box<Result<SessionInfo, WireError>>,
        token: Arc<()>,
    },
    RemoteLocated {
        attempt: Attempt,
        home: Option<String>,
        location: Option<String>,
    },
    RemoteDirsListed {
        dir: String,
        attempt: Attempt,
        dirs: Option<Vec<Dir>>,
    },
    #[cfg(not(target_arch = "wasm32"))]
    Cloned {
        attempt: Attempt,
        result: Result<(), crate::add_project::Error>,
    },
}

/// Executes a session-import upload off the UI thread against `srv`, carrying `token` into the
/// returned reply so [`crate::import::poll`] treats the import as live until [`apply_reply`] runs.
pub async fn execute_import(srv: &Server, attempt: Attempt, payload: Map<String, Value>, token: Arc<()>) -> ProjectsReply {
    let result = srv
        .write("POST", "/api/experimental/session/import", Some(Value::Object(payload)))
        .await
        .map(|v| parse_session(v.get("data").unwrap_or(&v)));
    ProjectsReply::SessionImported { attempt, result: Box::new(result), token }
}

/// Executes a remote directory picker request off the UI thread against `srv`.
pub async fn execute_remote(srv: &Server, request: RemoteRequest) -> ProjectsReply {
    match request {
        RemoteRequest::Locate { attempt } => {
            // `bootstrapGlobal`: the home is inferred from the server's location or its project's.
            let (location, project_dir) = srv
                .get_json_with("/api/location", opencode_kit::project::parse_location_dirs_bytes)
                .await
                .ok()
                .unwrap_or((None, None));
            let home = [location.as_deref(), project_dir.as_deref()]
                .into_iter()
                .flatten()
                .map(remote_picker::infer_home)
                .find(|h| !h.is_empty());
            ProjectsReply::RemoteLocated { attempt, home, location }
        }
        RemoteRequest::ListDirs { location, dir, attempt, fresh } => {
            let dirs = remote_picker::read_dirs(srv, location.as_deref(), &dir, fresh).await;
            ProjectsReply::RemoteDirsListed { dir, attempt, dirs }
        }
    }
}

/// Executes a local-filesystem directory picker request off the UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub fn execute_local(home: String, start: String, request: RemoteRequest) -> ProjectsReply {
    match request {
        RemoteRequest::Locate { attempt } => {
            let home = (!home.is_empty()).then_some(home);
            let location = (!start.is_empty()).then_some(start);
            ProjectsReply::RemoteLocated { attempt, home, location }
        }
        RemoteRequest::ListDirs { dir, attempt, .. } => {
            let dirs = remote_picker::read_local_dirs(&dir);
            ProjectsReply::RemoteDirsListed { dir, attempt, dirs }
        }
    }
}

/// Executes a local `git clone` off the UI thread for the Add project dialog.
#[cfg(not(target_arch = "wasm32"))]
pub fn execute_clone(
    attempt: Attempt,
    url: String,
    target: String,
    control: Arc<crate::add_project::CloneControl>,
    env: Option<std::collections::BTreeMap<String, String>>,
) -> ProjectsReply {
    ProjectsReply::Cloned { attempt, result: crate::git_clone::clone_repo(&url, &target, &control, env.as_ref()) }
}

/// Executes any [`ProjectsJob`] off the UI thread, returning `None` if an active-server job has no
/// live server handle.
pub async fn execute_job(active_server: Option<&Server>, job: ProjectsJob) -> Option<ProjectsReply> {
    match job {
        ProjectsJob::ImportSession { attempt, payload, token } => Some(execute_import(active_server?, attempt, payload, token).await),
        ProjectsJob::Remote { server, request } => Some(execute_remote(&server, request).await),
        #[cfg(not(target_arch = "wasm32"))]
        ProjectsJob::Local { home, start, request } => Some(execute_local(home, start, request)),
        #[cfg(not(target_arch = "wasm32"))]
        ProjectsJob::Clone { attempt, url, target, control } => Some(execute_clone(attempt, url, target, control, None)),
    }
}

/// Applies a [`ProjectsReply::SessionImported`] result back onto `host` on the UI thread.
///
/// Split callers that only spawn [`ProjectsJob::ImportSession`] use this instead of
/// [`apply_reply`] so they do not reference `remote_picker` reply handlers.
pub fn apply_import_reply(host: &mut dyn ProjectsHost, reply: ProjectsReply, tx: &mut Tx) {
    if let ProjectsReply::SessionImported { attempt, result, token } = reply {
        import::apply_uploaded(host, attempt, *result, tx);
        drop(token);
    } else {
        debug_assert!(
            matches!(reply, ProjectsReply::SessionImported { .. }),
            "unexpected ProjectsReply in apply_import_reply",
        );
    }
}

/// Applies a [`ProjectsReply::RemoteLocated`] or [`ProjectsReply::RemoteDirsListed`] result back
/// onto `host` on the UI thread.
///
/// Split callers that only spawn [`ProjectsJob::Remote`] or (natively) `ProjectsJob::Local` use this instead
/// of [`apply_reply`] so they do not reference `import` reply handlers.
pub fn apply_remote_reply(host: &mut dyn ProjectsHost, reply: ProjectsReply, tx: &mut Tx) {
    match reply {
        ProjectsReply::RemoteLocated { attempt, home, location } => remote_picker::apply_located(host, attempt, home, location, tx),
        ProjectsReply::RemoteDirsListed { dir, attempt, dirs } => remote_picker::apply_listed(host, dir, attempt, dirs, tx),
        other => {
            debug_assert!(
                matches!(other, ProjectsReply::RemoteLocated { .. } | ProjectsReply::RemoteDirsListed { .. }),
                "unexpected ProjectsReply in apply_remote_reply",
            );
        }
    }
}

/// Applies a completed [`ProjectsReply`] back onto `host` on the UI thread.
pub fn apply_reply(host: &mut dyn ProjectsHost, reply: ProjectsReply, tx: &mut Tx) {
    match reply {
        reply @ ProjectsReply::SessionImported { .. } => apply_import_reply(host, reply, tx),
        reply @ (ProjectsReply::RemoteLocated { .. } | ProjectsReply::RemoteDirsListed { .. }) => {
            apply_remote_reply(host, reply, tx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        ProjectsReply::Cloned { attempt, result } => crate::add_project::apply_cloned(host, attempt, result, tx),
    }
}
