//! Byte-preserving file downloads from the artifact preview `...` menu.
//!
//! Cached text/PDF buffers, confinement-verified local workspace files, and remote
//! `/api/fs/read/...` or `/api/experimental/machine/file/read` files are saved off the UI thread
//! on native (via atomic `.part` files with ` (1)` collision suffixes in the Downloads folder) and
//! downloaded as `application/octet-stream` `Blob`s on `wasm32`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender, channel};

#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::client::save_download_file;
use opencode_kit::client::{DownloadError, MAX_DOWNLOAD_BYTES, Server, save_download_bytes};
use opencode_kit::wire_error::{WireError, WireKind};
use rune::{Tx, Waker};

use crate::FilesHost;

/// Maximum concurrent background file downloads allowed at once.
const MAX_CONCURRENT_DOWNLOADS: usize = 4;
/// Maximum size for the fallback `/api/skill` JSON catalog read (`64 MiB`, matching `inline_limit`).
const MAX_SKILL_LIST_BYTES: u64 = 64 << 20;

type DownloadKey = (String, String);
type DownloadOutcome = Result<String, DownloadError>;
type DownloadMessage = (DownloadKey, DownloadOutcome);

enum Reserve {
    Reserved,
    Duplicate,
    Full,
}

/// Tracks in-flight background file downloads and delivers their outcomes to `poll_files`.
pub(crate) struct FileDownloads {
    tx: Sender<DownloadMessage>,
    rx: Receiver<DownloadMessage>,
    in_flight: RefCell<HashSet<DownloadKey>>,
}

impl Default for FileDownloads {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            in_flight: RefCell::new(HashSet::new()),
        }
    }
}

impl FileDownloads {
    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        !self.in_flight.borrow().is_empty()
    }

    fn try_reserve(&self, key: DownloadKey) -> Reserve {
        let mut set = self.in_flight.borrow_mut();
        if set.contains(&key) {
            return Reserve::Duplicate;
        }
        if set.len() >= MAX_CONCURRENT_DOWNLOADS {
            return Reserve::Full;
        }
        set.insert(key);
        Reserve::Reserved
    }

    fn release(&self, key: &DownloadKey) {
        self.in_flight.borrow_mut().remove(key);
    }

    fn take(&self) -> Option<DownloadOutcome> {
        let (key, outcome) = self.rx.try_recv().ok()?;
        self.in_flight.borrow_mut().remove(&key);
        Some(outcome)
    }
}

/// Delivers the download outcome (or an interrupted error on unwind) exactly once so `poll_files`
/// always frees the reserved `in_flight` slot and wakes the UI.
struct DownloadGuard {
    tx: Sender<DownloadMessage>,
    waker: Option<Waker>,
    key: Option<DownloadKey>,
}

impl DownloadGuard {
    fn new(tx: Sender<DownloadMessage>, waker: Option<Waker>, key: DownloadKey) -> Self {
        Self {
            tx,
            waker,
            key: Some(key),
        }
    }

    fn finish(mut self, outcome: DownloadOutcome) {
        if let Some(key) = self.key.take() {
            self.tx.send((key, outcome)).ok();
        }
        if let Some(w) = self.waker.take() {
            w();
        }
    }
}

impl Drop for DownloadGuard {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.tx
                .send((
                    key,
                    Err(DownloadError::Local("Download was interrupted".to_owned())),
                ))
                .ok();
            if let Some(w) = self.waker.take() {
                w();
            }
        }
    }
}

/// Rejects empty paths, NUL bytes, and unresolved `.` or `..` segments (while permitting literal
/// dotfiles such as `.env` or `..foo`, and leading `/` roots on absolute or paired-machine paths).
fn is_safe_path(path: &str) -> bool {
    if path.is_empty() || path.contains('\0') {
        return false;
    }
    let body = opencode_kit::machine_path::parse(path).map_or(path, |mp| mp.path);
    !body.split(['/', '\\']).any(|seg| seg == "." || seg == "..")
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

fn download_key(host: &dyn FilesHost, sid: &str, path: &str) -> DownloadKey {
    let base = host
        .live_server()
        .map_or("fixture", |s| s.base.trim_end_matches('/'));
    let dir = if crate::data::is_machine_file(path) {
        ""
    } else {
        host.session_directory(sid).unwrap_or("")
    };
    (format!("{base}\0{dir}"), path.to_owned())
}

#[cfg(not(target_arch = "wasm32"))]
fn local_workspace_root(host: &dyn FilesHost, sid: &str, directory: &str) -> Option<String> {
    let root = host
        .session_physical_directory(sid)
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| directory.to_owned());
    (!root.is_empty()).then_some(root)
}

/// Whether `path` can be downloaded even when it is not an in-memory text document (cached PDF
/// bytes, a local file inside the workspace root, or a live remote/machine/skill file).
pub(crate) fn can_download(host: &dyn FilesHost, sid: &str, path: &str) -> bool {
    let Some((server, directory)) = live_source(host, sid, path) else {
        return host
            .files()
            .sessions
            .get(sid)
            .and_then(|w| w.pdfs.get(path))
            .is_some_and(crate::pdf::FilePdf::has_bytes);
    };
    if !is_safe_path(path) {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if server.is_local() && !crate::data::is_virtual(path) {
        let Some(root) = local_workspace_root(host, sid, &directory) else {
            return false;
        };
        if opencode_kit::path::is_absolute(path)
            && opencode_kit::path::strip_dir(path, &root).is_none()
            && opencode_kit::path::strip_dir(path, &directory).is_none()
        {
            return false;
        }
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
    let key = download_key(host, sid, path);
    let live = live_source(host, sid, path);
    // Reuse in-memory text only for fixtures and local non-virtual files (whose reads already
    // enforce exact HTTP 200 in `Answer::bytes`). Remote text, PDFs, and virtual files always run
    // through the hardened exact-200 / `Content-Encoding` / `Content-Length` path when live.
    let use_cached_text = source
        && match &live {
            None => true,
            Some((server, _)) => server.is_local() && !crate::data::is_virtual(path),
        };
    if use_cached_text {
        let cached_text = host
            .files()
            .sessions
            .get(sid)
            .and_then(|w| w.docs.get(path))
            .filter(|d| d.content().is_text())
            .map(|d| d.text().to_owned());
        if let Some(text) = cached_text {
            save_bytes(host, key, save_name, text.into_bytes(), tx);
            return;
        }
    }
    let Some((server, directory)) = live else {
        let cached_pdf = host
            .files()
            .sessions
            .get(sid)
            .and_then(|w| w.pdfs.get(path))
            .and_then(|p| p.bytes.clone());
        if let Some(bytes) = cached_pdf {
            save_bytes(host, key, save_name, bytes, tx);
        }
        return;
    };
    if !is_safe_path(path) {
        report(
            host,
            Err(DownloadError::Local(
                "Refusing unsafe download path".to_owned(),
            )),
            tx,
        );
        return;
    }
    if directory.contains('\0') {
        report(
            host,
            Err(DownloadError::Local(
                "Refusing unsafe download path".to_owned(),
            )),
            tx,
        );
        return;
    }
    let path_owned = path.to_owned();
    #[cfg(not(target_arch = "wasm32"))]
    if server.is_local() && !crate::data::is_virtual(path) {
        let Some(root) = local_workspace_root(host, sid, &directory) else {
            report(
                host,
                Err(DownloadError::Local(
                    "File is outside the workspace".to_owned(),
                )),
                tx,
            );
            return;
        };
        spawn_native(host, key, tx, move || {
            copy_verified_local(&root, &directory, &path_owned, &save_name)
        });
    } else if crate::data::is_virtual_skill(path) {
        spawn_native(host, key, tx, move || {
            download_skill_native(&server, &directory, &path_owned, &save_name)
        });
    } else {
        let (route, _) = crate::video::remote_read_request(&directory, path);
        spawn_native(host, key, tx, move || {
            server.download_file(&route, &save_name, MAX_DOWNLOAD_BYTES)
        });
    }
    #[cfg(target_arch = "wasm32")]
    spawn_wasm(host, key, server, directory, path_owned, save_name, tx);
}

#[cfg(not(target_arch = "wasm32"))]
fn same_regular_file(
    canon_path: &std::path::Path,
    canon_root: &std::path::Path,
    path_meta: &std::fs::Metadata,
    file_meta: &std::fs::Metadata,
) -> bool {
    #[cfg(unix)]
    let identity_ok = {
        use std::os::unix::fs::MetadataExt as _;
        file_meta.dev() == path_meta.dev()
            && file_meta.ino() == path_meta.ino()
            && std::fs::symlink_metadata(canon_path).is_ok_and(|after| {
                after.file_type().is_file()
                    && after.dev() == file_meta.dev()
                    && after.ino() == file_meta.ino()
            })
    };
    #[cfg(not(unix))]
    let identity_ok = file_meta.len() == path_meta.len()
        && file_meta.modified().ok() == path_meta.modified().ok()
        && std::fs::symlink_metadata(canon_path).is_ok_and(|after| {
            after.file_type().is_file()
                && after.len() == file_meta.len()
                && after.modified().ok() == file_meta.modified().ok()
        });
    identity_ok
        && std::fs::canonicalize(canon_path)
            .is_ok_and(|after| after == canon_path && after.starts_with(canon_root))
}

/// Verifies local workspace confinement (blocking symlinks, junctions, UNC/autofs, and paths
/// outside `canon_root`), opens the file once on the worker thread, checks the opened handle's
/// metadata against the verified path, and streams directly from that handle into Downloads.
#[cfg(not(target_arch = "wasm32"))]
fn copy_verified_local(
    root: &str,
    directory: &str,
    path: &str,
    save_name: &str,
) -> DownloadOutcome {
    if !is_safe_path(path) || root.contains('\0') {
        return Err(DownloadError::Local(
            "Refusing unsafe download path".to_owned(),
        ));
    }
    let candidate = if let Some(rel) = opencode_kit::path::strip_dir(path, directory) {
        std::path::Path::new(root).join(rel)
    } else if opencode_kit::path::is_absolute(path) {
        std::path::PathBuf::from(path)
    } else {
        std::path::Path::new(root).join(path)
    };
    let candidate_lex = candidate.to_string_lossy();
    let verified =
        browser_policy::verify_within_root(&candidate_lex, root, true).ok_or_else(|| {
            DownloadError::Local("File is outside the workspace or unavailable".to_owned())
        })?;
    let canon_root = std::fs::canonicalize(root)
        .map_err(|_| DownloadError::Local("File is unavailable".to_owned()))?;
    let canon_path = std::fs::canonicalize(&verified)
        .map_err(|_| DownloadError::Local("File is unavailable".to_owned()))?;
    if !canon_path.starts_with(&canon_root) {
        return Err(DownloadError::Local(
            "File is outside the workspace".to_owned(),
        ));
    }
    let path_meta =
        std::fs::symlink_metadata(&canon_path).map_err(|e| DownloadError::Local(e.to_string()))?;
    if !path_meta.file_type().is_file() {
        return Err(DownloadError::Local("Not a regular file".to_owned()));
    }
    let file = std::fs::File::open(&canon_path).map_err(|e| DownloadError::Local(e.to_string()))?;
    let file_meta = file
        .metadata()
        .map_err(|e| DownloadError::Local(e.to_string()))?;
    if !file_meta.is_file() {
        return Err(DownloadError::Local("Not a regular file".to_owned()));
    }
    if !same_regular_file(&canon_path, &canon_root, &path_meta, &file_meta) {
        return Err(DownloadError::Local(
            "File changed while opening".to_owned(),
        ));
    }
    save_download_file(file, save_name, save_name, MAX_DOWNLOAD_BYTES)
}

fn save_bytes<B: AsRef<[u8]> + Send + 'static>(
    host: &mut dyn FilesHost,
    key: DownloadKey,
    save_name: String,
    bytes: B,
    tx: &mut Tx,
) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = key;
        let res = save_download_bytes(&save_name, bytes.as_ref()).map_err(DownloadError::Local);
        report(host, res, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    spawn_native(host, key, tx, move || {
        save_download_bytes(&save_name, bytes.as_ref()).map_err(DownloadError::Local)
    });
}

fn reserve_slot(
    host: &mut dyn FilesHost,
    key: &DownloadKey,
    tx: &mut Tx,
) -> Option<(Sender<DownloadMessage>, Option<Waker>)> {
    let (reserved, sender, waker) = {
        let pane = host.files_untracked();
        let reserved = pane.downloads.try_reserve(key.clone());
        (reserved, pane.downloads.tx.clone(), pane.waker.clone())
    };
    match reserved {
        Reserve::Reserved => Some((sender, waker)),
        Reserve::Duplicate => None,
        Reserve::Full => {
            tx.instant();
            host.toast_say(
                opencode_i18n::t!("plugin.file.view.download").to_owned(),
                format!(
                    "At most {MAX_CONCURRENT_DOWNLOADS} downloads can run at once. Wait for one to finish."
                ),
            );
            None
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_native(
    host: &mut dyn FilesHost,
    key: DownloadKey,
    tx: &mut Tx,
    work: impl FnOnce() -> DownloadOutcome + Send + 'static,
) {
    let Some((sender, waker)) = reserve_slot(host, &key, tx) else {
        return;
    };
    let guard_key = key.clone();
    let spawned = std::thread::Builder::new()
        .name("opencode-file-download".into())
        .spawn(move || {
            let guard = DownloadGuard::new(sender, waker, guard_key);
            guard.finish(work());
        });
    if let Err(err) = spawned {
        host.files_untracked().downloads.release(&key);
        report(host, Err(DownloadError::Local(err.to_string())), tx);
    }
}

#[cfg(target_arch = "wasm32")]
fn spawn_wasm(
    host: &mut dyn FilesHost,
    key: DownloadKey,
    server: Server,
    directory: String,
    path: String,
    save_name: String,
    tx: &mut Tx,
) {
    let Some((sender, waker)) = reserve_slot(host, &key, tx) else {
        return;
    };
    let guard_key = key.clone();
    let spawned = opencode_kit::async_task::spawn_async("file-download", async move {
        let guard = DownloadGuard::new(sender, waker, guard_key);
        let bytes = if crate::data::is_virtual_skill(&path) {
            fetch_skill_wasm(&server, &directory, &path).await
        } else {
            let (route, _) = crate::video::remote_read_request(&directory, &path);
            server.download_bytes(&route, MAX_DOWNLOAD_BYTES).await
        };
        let outcome = bytes
            .and_then(|data| save_download_bytes(&save_name, &data).map_err(DownloadError::Local));
        guard.finish(outcome);
    });
    if let Err(err) = spawned {
        host.files_untracked().downloads.release(&key);
        report(host, Err(DownloadError::Local(err.to_string())), tx);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn download_skill_native(
    server: &Server,
    directory: &str,
    path: &str,
    save_name: &str,
) -> DownloadOutcome {
    let (direct, list) = crate::data::skill_read_routes(directory, path);
    if let Some(route) = direct {
        match server.download_file(&route, save_name, MAX_DOWNLOAD_BYTES) {
            Err(DownloadError::Wire(err)) if err.status() == Some(404) => {}
            other => return other,
        }
    }
    let bytes = opencode_kit::async_task::block_on_fast(
        server.download_bytes(&list, MAX_SKILL_LIST_BYTES),
    )?;
    let body = opencode_kit::servers::fs::find_skill_content_bytes(&bytes, path)
        .map(String::into_bytes)
        .ok_or_else(|| skill_not_found(path))?;
    save_download_bytes(save_name, &body).map_err(DownloadError::Local)
}

#[cfg(target_arch = "wasm32")]
async fn fetch_skill_wasm(
    server: &Server,
    directory: &str,
    path: &str,
) -> Result<Vec<u8>, DownloadError> {
    let (direct, list) = crate::data::skill_read_routes(directory, path);
    if let Some(route) = direct {
        match server.download_bytes(&route, MAX_DOWNLOAD_BYTES).await {
            Err(DownloadError::Wire(err)) if err.status() == Some(404) => {}
            other => return other,
        }
    }
    let bytes = server.download_bytes(&list, MAX_SKILL_LIST_BYTES).await?;
    opencode_kit::servers::fs::find_skill_content_bytes(&bytes, path)
        .map(String::into_bytes)
        .ok_or_else(|| skill_not_found(path))
}

fn skill_not_found(path: &str) -> DownloadError {
    DownloadError::Wire(WireError::new(
        "GET",
        path,
        WireKind::Status {
            status: 404,
            tag: None,
            message: None,
        },
    ))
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
