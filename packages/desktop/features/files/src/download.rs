//! Byte-preserving file downloads from the artifact preview `...` menu.
//!
//! Cached text/PDF buffers, confinement-verified local files, and remote `/api/fs/read/...` or
//! `/api/experimental/machine/file/read` files are saved off the UI thread on native (via atomic
//! `.part` files with ` (1)` collision suffixes in the Downloads folder) and downloaded as
//! `application/octet-stream` `Blob`s on `wasm32`.

use std::cell::Cell;
use std::sync::mpsc::{Receiver, Sender, channel};

#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::client::copy_file_to_downloads;
use opencode_kit::client::{DownloadError, MAX_DOWNLOAD_BYTES, Server, save_download_bytes};
use opencode_kit::wire_error::{WireError, WireKind};
use rune::{Tx, Waker};

use crate::FilesHost;

type DownloadOutcome = Result<String, DownloadError>;

/// Tracks in-flight background file downloads and delivers their outcomes to `poll_files`.
pub(crate) struct FileDownloads {
    tx: Sender<DownloadOutcome>,
    rx: Receiver<DownloadOutcome>,
    pending: Cell<usize>,
}

impl Default for FileDownloads {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            pending: Cell::new(0),
        }
    }
}

impl FileDownloads {
    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.get() > 0
    }

    fn take(&self) -> Option<DownloadOutcome> {
        let outcome = self.rx.try_recv().ok()?;
        self.pending.set(self.pending.get().saturating_sub(1));
        Some(outcome)
    }
}

struct DownloadGuard {
    tx: Sender<DownloadOutcome>,
    waker: Option<Waker>,
    done: bool,
}

impl DownloadGuard {
    fn new(tx: Sender<DownloadOutcome>, waker: Option<Waker>) -> Self {
        Self {
            tx,
            waker,
            done: false,
        }
    }

    fn finish(mut self, outcome: DownloadOutcome) {
        self.done = true;
        self.tx.send(outcome).ok();
        if let Some(w) = self.waker.take() {
            w();
        }
    }
}

impl Drop for DownloadGuard {
    fn drop(&mut self) {
        if !self.done {
            self.tx
                .send(Err(DownloadError::Local(
                    "Download was interrupted".to_owned(),
                )))
                .ok();
            if let Some(w) = self.waker.take() {
                w();
            }
        }
    }
}

fn live_source(host: &dyn FilesHost, sid: &str, path: &str) -> Option<(Server, String)> {
    let server = host.live_server()?;
    if server.base.trim_end_matches('/').is_empty() {
        return None;
    }
    let directory = if crate::data::is_machine_file(path) {
        host.session_directory(sid).unwrap_or("").to_owned()
    } else {
        crate::data::read_directory(host, sid, path)?
    };
    Some((server.clone(), directory))
}

/// Whether `path` can be downloaded even when it is not an in-memory text document (cached PDF
/// bytes, a verified local file, or a live remote/machine/skill file).
pub(crate) fn can_download(host: &dyn FilesHost, sid: &str, path: &str) -> bool {
    if host
        .files()
        .sessions
        .get(sid)
        .and_then(|w| w.pdfs.get(path))
        .is_some_and(crate::pdf::FilePdf::has_bytes)
    {
        return true;
    }
    let Some((server, directory)) = live_source(host, sid, path) else {
        return false;
    };
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(
        crate::pdf::check_local_pdf(host, &server, sid, &directory, path),
        crate::pdf::LocalPdfCheck::Refused
    ) {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (server, directory);
    true
}

/// Starts a byte-preserving download for `path` (saved as a sanitized `name`) without blocking
/// the UI thread on large writes or network transfers.
pub(crate) fn start(
    host: &mut dyn FilesHost,
    sid: &str,
    path: &str,
    name: &str,
    source: bool,
    tx: &mut Tx,
) {
    let save_name = browser_policy::sanitize_download_name(name);
    let cached_text = if source {
        host.files()
            .sessions
            .get(sid)
            .and_then(|w| w.docs.get(path))
            .filter(|d| d.content().is_text())
            .map(|d| d.text().to_owned())
    } else {
        None
    };
    if let Some(text) = cached_text {
        save_bytes(host, save_name, text.into_bytes(), tx);
        return;
    }
    let cached_pdf = host
        .files()
        .sessions
        .get(sid)
        .and_then(|w| w.pdfs.get(path))
        .and_then(|p| p.bytes.clone());
    if let Some(bytes) = cached_pdf {
        save_bytes(host, save_name, bytes, tx);
        return;
    }
    let Some((server, directory)) = live_source(host, sid, path) else {
        return;
    };
    let path_owned = path.to_owned();
    #[cfg(not(target_arch = "wasm32"))]
    match crate::pdf::check_local_pdf(host, &server, sid, &directory, path) {
        crate::pdf::LocalPdfCheck::Refused => {
            report(
                host,
                Err(DownloadError::Local("File is unavailable".to_owned())),
                tx,
            );
        }
        crate::pdf::LocalPdfCheck::Verified(local_path) => {
            spawn_native(host, tx, move || {
                copy_file_to_downloads(&local_path, &save_name, MAX_DOWNLOAD_BYTES)
            });
        }
        crate::pdf::LocalPdfCheck::Remote => {
            if crate::data::is_virtual_skill(path) {
                spawn_native(host, tx, move || {
                    let bytes = opencode_kit::async_task::block_on_fast(fetch_skill_download(
                        &server,
                        &directory,
                        &path_owned,
                    ))?;
                    save_download_bytes(&save_name, &bytes).map_err(DownloadError::Local)
                });
            } else {
                let (route, _) = crate::video::remote_read_request(&directory, path);
                spawn_native(host, tx, move || {
                    server.download_file(&route, &save_name, MAX_DOWNLOAD_BYTES)
                });
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    spawn_wasm(host, server, directory, path_owned, save_name, tx);
}

fn save_bytes<B: AsRef<[u8]> + Send + 'static>(
    host: &mut dyn FilesHost,
    save_name: String,
    bytes: B,
    tx: &mut Tx,
) {
    #[cfg(target_arch = "wasm32")]
    {
        let res = save_download_bytes(&save_name, bytes.as_ref()).map_err(DownloadError::Local);
        report(host, res, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    spawn_native(host, tx, move || {
        save_download_bytes(&save_name, bytes.as_ref()).map_err(DownloadError::Local)
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_native(
    host: &mut dyn FilesHost,
    tx: &mut Tx,
    work: impl FnOnce() -> DownloadOutcome + Send + 'static,
) {
    let (sender, waker) = {
        let pane = host.files_untracked();
        pane.downloads.pending.set(pane.downloads.pending.get() + 1);
        (pane.downloads.tx.clone(), pane.waker.clone())
    };
    let spawned = std::thread::Builder::new()
        .name("opencode-file-download".into())
        .spawn(move || {
            let guard = DownloadGuard::new(sender, waker);
            guard.finish(work());
        });
    if let Err(err) = spawned {
        let pending = &host.files_untracked().downloads.pending;
        pending.set(pending.get().saturating_sub(1));
        report(host, Err(DownloadError::Local(err.to_string())), tx);
    }
}

#[cfg(target_arch = "wasm32")]
fn spawn_wasm(
    host: &mut dyn FilesHost,
    server: Server,
    directory: String,
    path: String,
    save_name: String,
    tx: &mut Tx,
) {
    let (sender, waker) = {
        let pane = host.files_untracked();
        pane.downloads.pending.set(pane.downloads.pending.get() + 1);
        (pane.downloads.tx.clone(), pane.waker.clone())
    };
    let spawned = opencode_kit::async_task::spawn_async("file-download", async move {
        let guard = DownloadGuard::new(sender, waker);
        let bytes = if crate::data::is_virtual_skill(&path) {
            fetch_skill_download(&server, &directory, &path).await
        } else {
            let (route, _) = crate::video::remote_read_request(&directory, &path);
            server
                .get_bytes_with_limit(&route, MAX_DOWNLOAD_BYTES)
                .await
                .map_err(DownloadError::Wire)
        };
        let outcome = bytes
            .and_then(|data| save_download_bytes(&save_name, &data).map_err(DownloadError::Local));
        guard.finish(outcome);
    });
    if let Err(err) = spawned {
        let pending = &host.files_untracked().downloads.pending;
        pending.set(pending.get().saturating_sub(1));
        report(host, Err(DownloadError::Local(err.to_string())), tx);
    }
}

async fn fetch_skill_download(
    server: &Server,
    directory: &str,
    path: &str,
) -> Result<Vec<u8>, DownloadError> {
    match crate::data::fetch_skill_bytes(server, directory, path).await {
        Ok(Some(bytes)) => Ok(bytes),
        Ok(None) => Err(DownloadError::Wire(WireError::new(
            "GET",
            path,
            WireKind::Status {
                status: 404,
                tag: None,
                message: None,
            },
        ))),
        Err(err) => Err(DownloadError::Wire(err)),
    }
}

/// Drains completed background file downloads and shows their toast feedback.
pub(crate) fn poll(host: &mut dyn FilesHost, tx: &mut Tx) -> bool {
    let mut changed = false;
    while let Some(outcome) = host.files_untracked().downloads.take() {
        report(host, outcome, tx);
        changed = true;
    }
    changed
}

fn report(host: &mut dyn FilesHost, outcome: DownloadOutcome, tx: &mut Tx) {
    tx.instant();
    match outcome {
        Ok(saved) => {
            let label = opencode_kit::path::basename(&saved);
            let desc = if label.is_empty() {
                saved
            } else {
                label.to_owned()
            };
            host.toast_succeed(opencode_i18n::t!("rune.mediaTool.saved").to_owned(), desc);
        }
        Err(DownloadError::Wire(err)) => {
            let what = opencode_i18n::t!("common.requestFailed").to_owned();
            let why = host.format_wire_error(&what, &err);
            host.toast_fail(what, why);
        }
        Err(DownloadError::Local(msg)) => {
            host.toast_fail(
                opencode_i18n::t!("common.requestFailed").to_owned(),
                plain_error(&msg),
            );
        }
    }
}

#[cold]
#[inline(never)]
fn plain_error(raw: &str) -> String {
    let e = raw.trim();
    let e = match e.rfind(" (os error ") {
        Some(i) if e.ends_with(')') => &e[..i],
        _ => e,
    };
    opencode_kit::plain_error::plain_error(e)
}
