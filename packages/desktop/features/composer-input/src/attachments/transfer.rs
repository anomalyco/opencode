//! Attach local paths and run remote file transfers for the composer.

use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use opencode_kit::async_task::spawn_async;
use opencode_kit::client::{PathAttachment, Server, UploadError};
use opencode_kit::model::Attachment;
use rune::{Tx, WakeKey};
use rune::machine::{Attempt, Effects};
#[cfg(not(target_arch = "wasm32"))]
use session_view::composer::attachments::audio;

use super::{AttachmentsHost, Copied, FailKind, Failed, UploadRun, mime_for, uploads};
#[cfg(not(target_arch = "wasm32"))]
use super::{MAX_BYTES, from_path, head, name_of, native_mime_for};

/// How often a moving body's progress reaches the window.
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(50);
/// Unique even ASCII `WakeKey` (`b"attc_xfr"`, LSB `0`) for active upload stall-timeout wakes.
const ATTACH_TRANSFER_WAKE_KEY: WakeKey = WakeKey::new(0x6174_7463_5f78_6672);

fn sync_wake(had_stall: bool, next_stall: Option<f64>, tx: &mut Tx) {
    if tx.clock().is_finite()
        && let Some(at) = next_stall.filter(|d| d.is_finite())
    {
        tx.wake_at_key(ATTACH_TRANSFER_WAKE_KEY, at);
    } else if had_stall {
        tx.cancel_wake(ATTACH_TRANSFER_WAKE_KEY);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn push_path_attachment(host: &mut dyn AttachmentsHost, attachment: PathAttachment) {
    if !host.attach_mut().add_path(attachment) {
        host.toast_say(opencode_i18n::t!("prompt.toast.attachmentDuplicate.title").into(), String::new());
    }
}

/// Attaches a file or directory from disk: directories attach by path on local servers
/// (`application/x-directory`, `opencode#68426`) and are rejected on remote servers that require
/// file uploads; files go inline when the model reads them natively and they fit, else by path,
/// uploading a copy first when the server is on another machine.
#[cfg(not(target_arch = "wasm32"))]
pub fn attach_path(host: &mut dyn AttachmentsHost, path: &Path) {
    host.on_draft_edited();
    let name = name_of(path);
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            host.toast_fail(
                opencode_i18n::t!("rune.attach.failed").into(),
                format!("{name}: {}", opencode_ui::toast::plain(&e.to_string())),
            );
            return;
        }
    };
    if meta.is_dir() {
        // Collapse trailing/duplicate separators so `/dir` and `/dir/` deduplicate cleanly
        // without resolving symlinks or stripping root prefixes (`/` or `C:\`).
        let normalized: PathBuf = path.components().collect();
        let path_str = normalized.to_string_lossy().into_owned();
        let dir_name = normalized
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path_str.clone());
        if host.live_server().is_some_and(|s| !s.is_local()) {
            host.toast_say(
                opencode_i18n::t!("rune.attach.failed").into(),
                opencode_i18n::t!("rune.attach.folder", name = dir_name),
            );
            return;
        }
        push_path_attachment(
            host,
            PathAttachment {
                name: dir_name,
                mime: opencode_kit::prompt::DIRECTORY_MIME.to_owned(),
                path: path_str,
                mentions: Vec::new(),
            },
        );
        return;
    }
    if !meta.is_file() {
        host.toast_fail(
            opencode_i18n::t!("rune.attach.failed").into(),
            format!("{name}: {}", opencode_i18n::t!("common.requestFailed")),
        );
        return;
    }
    let size = meta.len() as usize;
    if native_mime_for(path, host.attachment_input()).is_some() && size <= MAX_BYTES {
        match from_path(path) {
            // A mislabeled recording is still a file, not audio input for the model.
            Ok(a) if a.mime.starts_with("audio/") && !audio::has_magic(&a.mime, &a.bytes) => {}
            Ok(a) => {
                if !host.attach_mut().add(a) {
                    host.toast_say(opencode_i18n::t!("prompt.toast.attachmentDuplicate.title").into(), String::new());
                }
                return;
            }
            Err(e) => {
                host.toast_fail(opencode_i18n::t!("rune.attach.failed").into(), opencode_ui::toast::plain(&e));
                return;
            }
        }
    }
    let mime = match head(path) {
        Ok(h) => mime_for(path, &h).to_owned(),
        Err(e) => {
            host.toast_fail(opencode_i18n::t!("rune.attach.failed").into(), opencode_ui::toast::plain(&e));
            return;
        }
    };
    let Some(server) = host.live_server().filter(|s| !s.is_local()) else {
        push_path_attachment(
            host,
            PathAttachment {
                name,
                mime,
                path: path.to_string_lossy().into_owned(),
                mentions: Vec::new(),
            },
        );
        return;
    };
    upload(host, server, name, mime, size as u64, UploadSource::File(path.to_owned()));
}

/// No-op on `wasm32`, where `rune::FileHandle::path()` is always `None` and path-based file
/// dialogs are refused.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn attach_path(_host: &mut dyn AttachmentsHost, _path: &Path) {}

/// A pasteboard payload has no source path even with a local server. Stage it exactly like
/// a remote file (`packages/app/src/composer/attachments/attachments.ts` `add` / `stage`).
/// Pasted text exists nowhere else in the app, so it attaches inline if its upload fails.
pub fn upload_clipboard(host: &mut dyn AttachmentsHost, name: String, mime: &str, bytes: Vec<u8>) {
    let Some(server) = host.live_server() else {
        host.toast_fail(opencode_i18n::t!("rune.attach.failed").into(), opencode_i18n::t!("common.requestFailed").into());
        return;
    };
    host.on_draft_edited();
    let size = bytes.len() as u64;
    let source = if mime == "text/plain" {
        UploadSource::PastedText(Attachment { mime: mime.to_owned(), name: name.clone(), bytes: bytes.into(), media: None })
    } else {
        UploadSource::Clipboard(bytes)
    };
    upload(host, server, name, mime.to_owned(), size, source);
}

/// A picker change can leave native audio in a draft whose new model cannot read it.
/// Keep the original through cancellation/failure. Submission checks again for restored drafts.
pub fn stage_incompatible_audio(host: &mut dyn AttachmentsHost) -> bool {
    let a = host.attach_ref();
    let mut clips = a.files.iter().filter(|f| f.mime.starts_with("audio/") && f.media.is_none() && !f.bytes.is_empty()).peekable();
    if clips.peek().is_none() || host.attachment_input().audio {
        return false;
    }
    let Some(server) = host.live_server() else { return false };
    let pending: Vec<_> = clips.filter(|f| {
        !a.runner.runs.values().any(|run| matches!(&*run.source, UploadSource::Inline(bytes) if Arc::ptr_eq(bytes, &f.bytes)))
    }).cloned().collect();
    for clip in pending {
        // A restored attachment may have a display name supplied by the server, not a basename.
        let name = match clip.name.rsplit(['/', '\\']).next() {
            Some("" | "." | "..") | None => "recording",
            Some(name) => name,
        };
        upload(host, server.clone(), name.to_owned(), clip.mime, clip.bytes.len() as u64, UploadSource::Inline(clip.bytes));
    }
    true
}

pub(super) enum UploadSource {
    #[cfg(not(target_arch = "wasm32"))]
    File(PathBuf),
    Clipboard(Vec<u8>),
    /// The attachment to land inline when the upload fails.
    PastedText(Attachment),
    Inline(Arc<[u8]>),
    Handle {
        handle: rune::FileHandle,
        /// `Some` when MIME was already resolved from extension or `handle.mime()`;
        /// `None` when the upload worker should sniff the first 4 KB via `mime_for`.
        known_mime: Option<String>,
    },
    #[cfg(target_arch = "wasm32")]
    WebFile {
        file: rune::WebFile,
        /// `Some` when MIME was already resolved from extension or `file.mime()`;
        /// `None` when the upload worker should sniff the first 4 KB via `mime_for`.
        known_mime: Option<String>,
    },
}

pub(super) struct PreparedUpload {
    pub(super) attempt: Attempt,
    pub(super) name: String,
    pub(super) mime: String,
    pub(super) size: u64,
    pub(super) source: Arc<UploadSource>,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) tag: String,
}

pub(super) fn prepare_upload(
    host: &mut dyn AttachmentsHost,
    name: String,
    mime: String,
    size: u64,
    source: UploadSource,
) -> Option<PreparedUpload> {
    // Each upload is its own (`attachments.ts:132`, a fresh id), so the same file twice
    // copies twice and lands once (`add_path` keeps one per path).
    let id = opencode_kit::client::message_id();
    let attempt = {
        let a = host.attach_mut();
        uploads::step(
            &mut a.runner.seq,
            a.uploads,
            uploads::Event::Started { id: &id, name: &name, mime: &mime, size },
        )
        .into_iter()
        .find_map(|e| match e {
            uploads::Effect::Run(attempt) => Some(attempt),
            _ => None,
        })
    }?;
    // The upload toast comes up with the first upload (`UploadToast`).
    host.on_uploads_shown();
    let server_key = host.active_server();
    let draft = host.draft_key();
    let stop = Arc::new(AtomicBool::new(false));
    let tag = format!("upload:{id}");
    let source = Arc::new(source);
    host.attach_mut().runner.runs.insert(
        attempt,
        UploadRun {
            source: source.clone(),
            stop: stop.clone(),
            tag: tag.clone(),
            server: server_key,
            draft,
        },
    );
    Some(PreparedUpload { attempt, name, mime, size, source, stop, tag })
}

pub(super) fn fail_prepared_upload(host: &mut dyn AttachmentsHost, attempt: Attempt, error: String) {
    let done = Err(Some(Failed { error, kind: FailKind::Other }));
    let effects = {
        let a = host.attach_mut();
        uploads::step(&mut a.runner.seq, a.uploads, uploads::Event::Failed { attempt })
    };
    let mut tx = Tx::default();
    upload_effects(host, effects, Some(done), &mut tx);
}

fn notify_waker(wake: Option<&rune::Waker>) {
    if let Some(w) = wake {
        w();
    }
}

#[cold]
#[inline(never)]
fn upload_io_error(name: &str, err: std::io::Error) -> UploadError {
    UploadError::failed(format!("{name}: {err}"))
}

enum UploadBody<'a> {
    #[cfg(not(target_arch = "wasm32"))]
    File(std::fs::File),
    Slice(&'a [u8]),
    Owned(std::io::Cursor<Vec<u8>>),
    #[cfg(not(target_arch = "wasm32"))]
    Reader(Box<dyn std::io::Read + Send>),
}

struct ResolvedHandle {
    body: UploadBody<'static>,
    total: u64,
    mime: Option<String>,
    announce_total: bool,
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
async fn resolve_handle_body(
    handle: &rune::FileHandle,
    name: &str,
    has_known_mime: bool,
    stop: &AtomicBool,
) -> Result<ResolvedHandle, UploadError> {
    if stop.load(Ordering::Relaxed) {
        return Err(UploadError::Aborted);
    }
    let known_size = handle.size();
    let mut mime = None;
    if known_size.is_some() {
        if !has_known_mime {
            let head_bytes = handle.read_range(0, 4096).await.map_err(|e| upload_io_error(name, e))?;
            mime = Some(mime_for(Path::new(name), &head_bytes).to_owned());
        }
        if stop.load(Ordering::Relaxed) {
            return Err(UploadError::Aborted);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(total) = known_size {
            let reader = handle.reader().map_err(|e| upload_io_error(name, e))?;
            return Ok(ResolvedHandle { body: UploadBody::Reader(reader), total, mime, announce_total: false });
        }
    }
    let bytes = handle.read().await.map_err(|e| upload_io_error(name, e))?;
    if known_size.is_none() && !has_known_mime {
        let head_len = bytes.len().min(4096);
        mime = Some(mime_for(Path::new(name), &bytes[..head_len]).to_owned());
    }
    if stop.load(Ordering::Relaxed) {
        return Err(UploadError::Aborted);
    }
    let total = bytes.len() as u64;
    Ok(ResolvedHandle {
        body: UploadBody::Owned(std::io::Cursor::new(bytes)),
        total,
        mime,
        announce_total: known_size.is_none() && total > 0,
    })
}

#[cfg(target_arch = "wasm32")]
#[inline(never)]
async fn resolve_web_file_body(
    file: &rune::WebFile,
    name: &str,
    has_known_mime: bool,
    stop: &AtomicBool,
) -> Result<ResolvedHandle, UploadError> {
    if stop.load(Ordering::Relaxed) {
        return Err(UploadError::Aborted);
    }
    let bytes = file
        .read(usize::MAX)
        .await
        .ok_or_else(|| upload_io_error(name, std::io::Error::other("could not read pasted file")))?;
    if stop.load(Ordering::Relaxed) {
        return Err(UploadError::Aborted);
    }
    let mime = (!has_known_mime).then(|| {
        let head_len = bytes.len().min(4096);
        mime_for(Path::new(name), &bytes[..head_len]).to_owned()
    });
    let total = bytes.len() as u64;
    Ok(ResolvedHandle {
        body: UploadBody::Owned(std::io::Cursor::new(bytes)),
        total,
        mime,
        announce_total: false,
    })
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_upload(name: String, mime: String, copied: Result<String, UploadError>) -> Result<PathAttachment, Option<Failed>> {
    match copied {
        Ok(at) => Ok(PathAttachment { name, mime, path: at, mentions: Vec::new() }),
        Err(UploadError::Aborted) => Err(None),
        Err(UploadError::Unauthorized(status)) => Err(Some(Failed {
            error: format!("Upload failed with status {status}"),
            kind: FailKind::Unauthorized(status),
        })),
        Err(UploadError::Redirected(status)) => Err(Some(Failed {
            error: format!("Upload interrupted by sign-in redirect ({status})"),
            kind: FailKind::Redirected(status),
        })),
        Err(UploadError::Failed(error)) => Err(Some(Failed { error: *error, kind: FailKind::Other })),
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_body(
    server: &Server,
    tag: &str,
    directory: &str,
    name: &str,
    attempt: Attempt,
    stop: &AtomicBool,
    out: std::sync::mpsc::Sender<Copied>,
    wake: Option<rune::Waker>,
    body: &mut (dyn std::io::Read + Send),
    total: u64,
) -> Result<String, UploadError> {
    // The body's progress reaches the window about as often as an XHR's does (every 50 ms
    // while it moves), and once all of it has gone.
    let mut last: Option<rune::time::Instant> = None;
    let mut sent = move |n: u64| {
        if last.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) || n >= total {
            last = Some(rune::time::Instant::now());
            out.send(Copied::Progress(attempt, n, total)).ok();
            notify_waker(wake.as_ref());
        }
        !stop.load(Ordering::Relaxed)
    };
    server.upload_tagged(tag, directory, name, body, total, &mut sent).await
}

pub(super) async fn execute_upload(
    server: &Server,
    directory: &str,
    prepared: PreparedUpload,
    out: std::sync::mpsc::Sender<Copied>,
    wake: Option<rune::Waker>,
) {
    let PreparedUpload { attempt, name, mime, size, source, stop, tag } = prepared;
    let mut final_mime = mime;
    let body = match &*source {
        #[cfg(not(target_arch = "wasm32"))]
        UploadSource::File(path) => {
            std::fs::File::open(path).map(|file| (UploadBody::File(file), size)).map_err(|e| upload_io_error(&name, e))
        }
        UploadSource::Clipboard(bytes) => Ok((UploadBody::Slice(bytes.as_slice()), size)),
        UploadSource::PastedText(text) => Ok((UploadBody::Slice(text.bytes.as_ref()), size)),
        UploadSource::Inline(bytes) => Ok((UploadBody::Slice(bytes.as_ref()), size)),
        UploadSource::Handle { handle, known_mime } => {
            resolve_handle_body(handle, &name, known_mime.is_some(), &stop).await.map(|resolved| {
                if let Some(resolved_mime) = resolved.mime {
                    final_mime = resolved_mime;
                }
                if resolved.announce_total {
                    out.send(Copied::Progress(attempt, 0, resolved.total)).ok();
                    notify_waker(wake.as_ref());
                }
                (resolved.body, resolved.total)
            })
        }
        #[cfg(target_arch = "wasm32")]
        UploadSource::WebFile { file, known_mime } => {
            resolve_web_file_body(file, &name, known_mime.is_some(), &stop).await.map(|resolved| {
                if let Some(resolved_mime) = resolved.mime {
                    final_mime = resolved_mime;
                }
                (resolved.body, resolved.total)
            })
        }
    };
    let copied = match body {
        Ok((mut body, total)) => {
            let reader: &mut (dyn std::io::Read + Send) = match &mut body {
                #[cfg(not(target_arch = "wasm32"))]
                UploadBody::File(file) => file,
                UploadBody::Slice(bytes) => bytes,
                UploadBody::Owned(cursor) => cursor,
                #[cfg(not(target_arch = "wasm32"))]
                UploadBody::Reader(reader) => reader,
            };
            send_body(server, &tag, directory, &name, attempt, &stop, out.clone(), wake.clone(), reader, total).await
        }
        Err(err) => Err(err),
    };
    out.send(Copied::Done(attempt, finish_upload(name, final_mime, copied))).ok();
    notify_waker(wake.as_ref());
}

fn upload(host: &mut dyn AttachmentsHost, server: Server, name: String, mime: String, size: u64, source: UploadSource) {
    let Some(prepared) = prepare_upload(host, name, mime, size, source) else {
        return;
    };
    let attempt = prepared.attempt;
    let spawn_name = prepared.name.clone();
    let directory = host.composer_directory();
    let (out, wake) = {
        let a = host.attach_ref();
        (a.runner.uploads_tx.clone(), a.store.waker.clone())
    };
    let spawned = spawn_async("attachment-upload", async move {
        execute_upload(&server, &directory, prepared, out, wake).await;
    });
    if let Err(err) = spawned {
        fail_prepared_upload(host, attempt, format!("{spawn_name}: {err}"));
    }
}

/// Takes in the uploads' progress and answers, and stalls that came due; an upload cancelled
/// or stalled since lands nowhere.
pub fn poll_uploads(host: &mut dyn AttachmentsHost, tx: &mut Tx) -> bool {
    let now = tx.clock();
    let (events, next_stall) = {
        let a = host.attach_ref();
        let mut events = Vec::new();
        while let Ok(copied) = a.runner.uploads_rx.try_recv() {
            events.push(copied);
        }
        (events, a.uploads.next_stall())
    };
    let had_stall = next_stall.is_some();
    let stall_due = next_stall.is_some_and(|due| now + 1e-9 >= due);
    if events.is_empty() && !stall_due {
        if had_stall {
            sync_wake(true, next_stall, tx);
        }
        return false;
    }
    let mut changed = false;
    for copied in events {
        match copied {
            Copied::HandlePhase(read_id, phase) => {
                host.attach_mut().runner.pending_handles.set_phase(read_id, phase);
            }
            Copied::InlineReady { read_id, server, draft, attachment } => {
                host.attach_mut().runner.pending_handles.settle(read_id);
                if host.land_inline(&server, draft.as_deref(), attachment) {
                    tx.animated();
                    tx.follow_edge();
                }
                changed = true;
            }
            Copied::BeginUpload { attempt, id, name, mime, size, stop, tag, server, draft } => {
                let same_draft = host.active_server() == server && host.draft_key() == draft;
                if same_draft {
                    host.on_draft_edited();
                }
                let registered = {
                    let a = host.attach_mut();
                    uploads::step(
                        &mut a.runner.seq,
                        a.uploads,
                        uploads::Event::StartedWithAttempt {
                            attempt,
                            id: &id,
                            name: &name,
                            mime: &mime,
                            size,
                        },
                    )
                    .into_iter()
                    .any(|e| matches!(e, uploads::Effect::Run(_)))
                };
                if registered {
                    host.on_uploads_shown();
                    host.attach_mut().runner.runs.insert(
                        attempt,
                        UploadRun {
                            source: Arc::new(UploadSource::Clipboard(Vec::new())),
                            stop,
                            tag,
                            server,
                            draft,
                        },
                    );
                    if same_draft {
                        tx.animated();
                        tx.follow_edge();
                    }
                }
                changed = true;
            }
            Copied::UploadUnavailable { read_id } => {
                host.attach_mut().runner.pending_handles.settle(read_id);
                host.toast_fail(
                    opencode_i18n::t!("rune.attach.failed").into(),
                    opencode_i18n::t!("common.requestFailed").into(),
                );
                changed = true;
            }
            Copied::ReadFailed { read_id, name, error } => {
                host.attach_mut().runner.pending_handles.settle(read_id);
                host.toast_fail(
                    opencode_i18n::t!("rune.attach.failed").into(),
                    format!("{name}: {}", opencode_ui::toast::plain(&error)),
                );
                changed = true;
            }
            Copied::BatchSettled(ids) => {
                host.attach_mut().runner.pending_handles.settle_all(&ids);
                changed = true;
            }
            Copied::Progress(attempt, loaded, total) => {
                let event = uploads::Event::Progress { attempt, loaded, total, now };
                let (effects, step_changed) = {
                    let a = host.attach_mut();
                    // `uploads::progress` can mutate `size`/`loaded` while returning `Effects::none()`
                    // when an already-`Sent` zero-size upload reports its final byte count, so
                    // compare the single matching entry's mutable fields instead of cloning all.
                    let before = a.uploads.list().iter().enumerate().find_map(|(i, u)| {
                        (u.attempt == attempt).then_some((i, u.size, u.loaded, u.transfer))
                    });
                    let effects = uploads::step(&mut a.runner.seq, a.uploads, event);
                    let step_changed = before.is_some_and(|(i, size, loaded, transfer)| {
                        a.uploads
                            .list()
                            .get(i)
                            .is_some_and(|u| (u.size, u.loaded, u.transfer) != (size, loaded, transfer))
                    });
                    (effects, step_changed)
                };
                changed |= step_changed;
                upload_effects(host, effects, None, tx);
            }
            Copied::Done(attempt, done) => {
                let event = if done.is_ok() {
                    uploads::Event::Succeeded { attempt }
                } else {
                    uploads::Event::Failed { attempt }
                };
                let (effects, step_changed) = {
                    let a = host.attach_mut();
                    let before = a.uploads.clone();
                    let effects = uploads::step(&mut a.runner.seq, a.uploads, event);
                    (effects, *a.uploads != before)
                };
                changed |= step_changed;
                upload_effects(host, effects, Some(done), tx);
            }
        }
    }
    if host.attach_ref().uploads.next_stall().is_some_and(|due| now + 1e-9 >= due) {
        let effects = {
            let a = host.attach_mut();
            uploads::step(&mut a.runner.seq, a.uploads, uploads::Event::Tick { now })
        };
        changed |= !effects.is_empty();
        upload_effects(host, effects, None, tx);
    }
    sync_wake(had_stall, host.attach_ref().uploads.next_stall(), tx);
    changed
}

/// The attempt's run, whether it is still listed or a timeout's Abort just took it.
fn take_run(host: &mut dyn AttachmentsHost, attempt: Attempt, aborted: &mut Vec<(Attempt, UploadRun)>) -> Option<UploadRun> {
    host.attach_mut().runner.runs.remove(&attempt).or_else(|| {
        let i = aborted.iter().position(|(a, _)| *a == attempt)?;
        Some(aborted.swap_remove(i).1)
    })
}

fn is_same_draft(host: &dyn AttachmentsHost, run: Option<&UploadRun>) -> bool {
    run.is_some_and(|r| host.active_server() == r.server && host.draft_key() == r.draft)
}

fn upload_effects(
    host: &mut dyn AttachmentsHost,
    effects: Effects<uploads::Effect>,
    mut done: Option<Result<PathAttachment, Option<Failed>>>,
    tx: &mut Tx,
) {
    // Timeouts emit Abort right before Reject for the same attempt; keep each aborted run so
    // Reject does not lose its draft or its pasted text once removed.
    let mut aborted: Vec<(Attempt, UploadRun)> = Vec::new();
    for effect in effects {
        match effect {
            uploads::Effect::Run(_) | uploads::Effect::WakeAt(_) => {}
            uploads::Effect::Abort(attempt) => {
                let run = host.attach_mut().runner.runs.remove(&attempt);
                if let Some(run) = run {
                    run.stop.store(true, Ordering::Relaxed);
                    opencode_kit::client::Server::abort_upload(&run.tag);
                    aborted.push((attempt, run));
                }
            }
            uploads::Effect::Resolve(attempt) => {
                let run = take_run(host, attempt, &mut aborted);
                let same_draft = is_same_draft(host, run.as_ref());
                if let (Some(run), Some(Ok(r))) = (run, done.take()) {
                    if let UploadSource::Inline(bytes) = &*run.source {
                        // A switch back, removal or tab change wins over the outstanding copy.
                        if host.active_server() != run.server || host.draft_key() != run.draft || host.attachment_input().audio {
                            continue;
                        }
                        let Some(i) = host.attach_ref().files.iter().position(|f| Arc::ptr_eq(&f.bytes, bytes)) else { continue };
                        let file = host.attach_mut().files.remove(i);
                        host.on_attachment_replaced(&file, &r.path);
                    }
                    host.land_upload(&run.server, run.draft.as_deref(), r);
                }
                // The upload card gives way to the landed chip: only this commit, not the
                // 20 Hz progress ticks above, needs the composer's grow and the lane's lift.
                if same_draft {
                    tx.animated();
                    tx.follow_edge();
                }
            }
            uploads::Effect::Reject(attempt, why) => {
                let run = take_run(host, attempt, &mut aborted);
                let same_draft = is_same_draft(host, run.as_ref());
                let failed = match done.take() {
                    Some(Err(Some(f))) => Some(f),
                    _ => None,
                };
                if let (Some(run), Some(f)) = (&run, &failed) {
                    match f.kind {
                        FailKind::Unauthorized(status) => host.on_upload_auth_failed(&run.server, status, false),
                        FailKind::Redirected(status) => host.on_upload_auth_failed(&run.server, status, true),
                        FailKind::Other => {}
                    }
                }
                let line = match (why, &failed) {
                    (uploads::Reject::Failed, Some(f)) => opencode_ui::toast::plain(&f.error),
                    _ => opencode_i18n::t!("common.requestFailed").to_owned(),
                };
                // Desktop's `onUploadError` toast: no action, gone after the region's 5 s.
                host.toast_say(opencode_i18n::t!("prompt.toast.uploadFailed.title").into(), line);
                // Inline text goes to the model whole rather than by path, but the paste isn't lost.
                if let Some(run) = &run
                    && let UploadSource::PastedText(text) = &*run.source
                {
                    host.land_inline(&run.server, run.draft.as_deref(), text.clone());
                }
                tx.animated();
                if same_draft {
                    tx.follow_edge();
                }
            }
        }
    }
}

/// The upload card's cancel (`upload.cancelled`): it leaves the composer, its copy stops,
/// and what the copy answers later is dropped.
pub fn cancel_upload(host: &mut dyn AttachmentsHost, id: &str) {
    let effects = {
        let a = host.attach_mut();
        uploads::step(&mut a.runner.seq, a.uploads, uploads::Event::Cancelled { id })
    };
    for effect in effects {
        if let uploads::Effect::Abort(attempt) = effect
            && let Some(run) = host.attach_mut().runner.runs.remove(&attempt)
        {
            run.stop.store(true, Ordering::Relaxed);
            opencode_kit::client::Server::abort_upload(&run.tag);
        }
    }
}
