//! The attachment's calls that run off the UI thread and answer through `WorkerMsg`: the held
//! `attach`, the plugin list a Location the server has only just started is asked for before the
//! browser attaches (`packages/gui-plugins/src/browser/pane.ts` `loaded`, opencode#65720), and
//! command fetches (`experimental.browser/command`).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{LazyLock, Mutex, PoisonError};

static CONNECTED_BASES: LazyLock<Mutex<BTreeSet<String>>> =
    LazyLock::new(|| Mutex::new(BTreeSet::new()));
static CONNECTED_BASES_VER: AtomicU64 = AtomicU64::new(0);

pub(super) fn mark_base_connected(base: &str) {
    if CONNECTED_BASES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(base.to_owned())
    {
        CONNECTED_BASES_VER.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) fn clear_base_connected(base: &str) {
    if CONNECTED_BASES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(base)
    {
        CONNECTED_BASES_VER.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) fn is_base_connected(base: &str) -> bool {
    CONNECTED_BASES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(base)
}

pub(super) fn connected_bases_version() -> u64 {
    CONNECTED_BASES_VER.load(Ordering::Relaxed)
}

use opencode_kit::browser_rpc::{AbortHandle, AttachOutcome, RpcCallError};
use opencode_kit::client::PluginEndpoint;
use opencode_kit::model::PluginState;
use rune::Waker;

use super::WorkerMsg;
use super::session::SessionAttachment;

/// Stack reservation for each held `browser-rpc-attach` blocking HTTP thread.
/// Rust's `std::thread` defaults to `2 MiB` on Windows when no size is given; `1 MiB` in release
/// halves per-attachment virtual address space (zero resident RAM for untouched stack pages) while
/// keeping safe headroom for `ureq` + `rustls` / `webpki` peer-chain verification. Debug keeps
/// `2 MiB` for unoptimized (`opt-level = 0`) frames.
#[cfg(debug_assertions)]
const ATTACH_STACK_BYTES: usize = 2 * 1024 * 1024;
#[cfg(not(debug_assertions))]
const ATTACH_STACK_BYTES: usize = 1024 * 1024;

/// Starts the held `attach` call for `attempt`, ending any earlier one.
///
/// Keeps [`AbortHandle`] creation synchronous on the UI thread while offloading OS thread
/// creation (`std::thread::Builder::spawn`) onto `rune::task::spawn`, skipping thread launch
/// completely if aborted before the launcher runs.
pub(super) fn attach(att: &mut SessionAttachment, attempt: u64, connection_id: String, tx: Sender<WorkerMsg>, wake: Option<Waker>) {
    if let Some((_, prev_abort)) = att.attach_abort.take() {
        prev_abort.abort();
    }
    let abort = AbortHandle::new();
    att.attach_abort = Some((attempt, abort.clone()));
    let generation = att.generation;
    let server = att.server.clone();
    let location = att.location.clone();
    let session_id = att.session_id.clone();
    let server_key = att.server_key.clone();
    let tx_err = tx.clone();
    let wake_err = wake.clone();
    if let Err(err) = rune::task::spawn("browser-rpc-attach-launch", move || {
        if abort.is_aborted() {
            return;
        }
        let tx_spawn_err = tx.clone();
        let wake_spawn_err = wake.clone();
        let server_key_err = server_key.clone();
        let session_id_err = session_id.clone();
        if let Err(spawn_err) = std::thread::Builder::new()
            .name("browser-rpc-attach".into())
            .stack_size(ATTACH_STACK_BYTES)
            .spawn(move || {
                procwatch::alloc::tag_thread("desktop.browser");
                let outcome = server.browser_rpc_attach(&location, &session_id, &connection_id, &abort);
                drop(tx.send(WorkerMsg::AttachEnded {
                    server_key,
                    session_id,
                    generation,
                    attempt,
                    outcome,
                }));
                if let Some(w) = wake {
                    w();
                }
            })
        {
            drop(tx_spawn_err.send(WorkerMsg::AttachEnded {
                server_key: server_key_err,
                session_id: session_id_err,
                generation,
                attempt,
                outcome: AttachOutcome::Transport(format!("Failed to spawn browser-rpc-attach thread: {spawn_err}")),
            }));
            if let Some(w) = wake_spawn_err {
                w();
            }
        }
    }) {
        att.attach_abort = None;
        drop(tx_err.send(WorkerMsg::AttachEnded {
            server_key: att.server_key.clone(),
            session_id: att.session_id.clone(),
            generation,
            attempt,
            outcome: AttachOutcome::Transport(format!("Failed to spawn browser-rpc-attach-launch task: {err}")),
        }));
        if let Some(w) = wake_err {
            w();
        }
    }
}

const BROWSER_PLUGIN_ID: &str = "opencode.browser";

/// Asks the session's Location for its plugins and answers the attach machine with
/// `WorkerMsg::PluginsListed`: a failed request or task spawn lists none.
pub(super) fn list_plugins(att: &SessionAttachment, attempt: u64, tx: Sender<WorkerMsg>, wake: Option<Waker>) {
    let generation = att.generation;
    let server = att.server.clone();
    let directory = att.location.directory.clone();
    let session_id = att.session_id.clone();
    let server_key = att.server_key.clone();
    let tx_err = tx.clone();
    let wake_err = wake.clone();
    if rune::task::spawn("browser-rpc-plugins", move || {
        let (any, browser_active) =
            match opencode_kit::async_task::block_on_fast(server.list_plugins(Some(&directory))) {
                Ok(PluginEndpoint::Supported(plugins)) => (
                    !plugins.is_empty(),
                    plugins.iter().any(|p| {
                        p.id.as_deref() == Some(BROWSER_PLUGIN_ID)
                            && matches!(p.state, PluginState::Active)
                    }),
                ),
                _ => (false, false),
            };
        drop(tx.send(WorkerMsg::PluginsListed {
            server_key,
            session_id,
            generation,
            attempt,
            any,
            browser_active,
        }));
        if let Some(w) = wake {
            w();
        }
    })
    .is_err()
    {
        drop(tx_err.send(WorkerMsg::PluginsListed {
            server_key: att.server_key.clone(),
            session_id: att.session_id.clone(),
            generation,
            attempt,
            any: false,
            browser_active: false,
        }));
        if let Some(w) = wake_err {
            w();
        }
    }
}

/// Fetches one command payload (`experimental.browser/command`) off the UI thread.
pub(super) fn fetch_command(
    att: &mut SessionAttachment,
    connection_id: String,
    request_id: String,
    tx: Sender<WorkerMsg>,
    wake: Option<Waker>,
) {
    let abort = AbortHandle::new();
    let conn_err = connection_id.clone();
    let req_err = request_id.clone();
    att.fetch_aborts.insert(req_err.clone(), abort.clone());
    let server = att.server.clone();
    let location = att.location.clone();
    let sid = att.session_id.clone();
    let skey = att.server_key.clone();
    let tx_err = tx.clone();
    let wake_err = wake.clone();
    if let Err(err) = rune::task::spawn("browser-rpc-cmd", move || {
        let result = server.browser_rpc_command_abortable(&location, &sid, &connection_id, &request_id, &abort);
        drop(tx.send(WorkerMsg::CommandFetched {
            server_key: skey,
            session_id: sid,
            connection_id,
            request_id,
            result,
        }));
        if let Some(w) = wake {
            w();
        }
    }) {
        att.fetch_aborts.remove(&req_err);
        drop(tx_err.send(WorkerMsg::CommandFetched {
            server_key: att.server_key.clone(),
            session_id: att.session_id.clone(),
            connection_id: conn_err,
            request_id: req_err,
            result: Err(RpcCallError::internal(format!("Failed to spawn browser-rpc-cmd task: {err}"))),
        }));
        if let Some(w) = wake_err {
            w();
        }
    }
}
