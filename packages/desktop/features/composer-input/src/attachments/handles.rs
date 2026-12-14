//! Platform-neutral [`rune::FileHandle`] attachment routing for web, mobile, and desktop pickers.
//!
//! Path-backed handles (desktop native pickers and headless path fixtures) delegate synchronously to
//! [`attach_path`]. Pathless handles (browser `<input type="file">` and Android SAF `content://`
//! documents) execute sequentially inside one [`rune::task::spawn`] worker so mixed inline and
//! uploaded selections complete in strict selection order without blocking the UI thread.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;

use opencode_kit::client::Server;
use opencode_kit::model::Attachment;
use rune::Waker;
use rune::machine::Attempt;
use session_view::composer::attachments::audio;

use super::transfer::{
    PreparedUpload, UploadSource, attach_path, execute_upload, fail_prepared_upload, prepare_upload,
};
use super::{
    AttachmentsHost, Copied, FailKind, Failed, MAX_BYTES, mime_for, native_mime, native_mime_for,
};

/// Normalizes a picked handle's display name to a safe basename, falling back to `"file"`.
pub(crate) fn normalized_handle_name(raw: &str) -> String {
    let trimmed = raw.trim_end_matches(['/', '\\']);
    match trimmed.rsplit(['/', '\\']).next() {
        Some("" | "." | "..") | None => "file".to_owned(),
        Some(name) => name.to_owned(),
    }
}

/// Strips MIME parameters (`;...`), trims whitespace, and ASCII-lowercases non-empty values.
fn normalized_mime(raw: &str) -> Option<String> {
    let base = raw.split(';').next().unwrap_or_default().trim();
    (!base.is_empty()).then(|| base.to_ascii_lowercase())
}

/// Maps a raw MIME string (possibly with `;...` parameters or common aliases) to a canonical
/// native-modality MIME type supported by OpenCode's inline attachment pipeline.
fn canonical_native_mime(raw: &str) -> Option<&'static str> {
    let base = raw.split(';').next().unwrap_or_default().trim();
    if base.eq_ignore_ascii_case("image/png") {
        Some("image/png")
    } else if base.eq_ignore_ascii_case("image/jpeg") || base.eq_ignore_ascii_case("image/jpg") {
        Some("image/jpeg")
    } else if base.eq_ignore_ascii_case("image/gif") {
        Some("image/gif")
    } else if base.eq_ignore_ascii_case("image/webp") {
        Some("image/webp")
    } else if base.eq_ignore_ascii_case("application/pdf") {
        Some("application/pdf")
    } else if base.eq_ignore_ascii_case("audio/wav")
        || base.eq_ignore_ascii_case("audio/x-wav")
        || base.eq_ignore_ascii_case("audio/wave")
    {
        Some("audio/wav")
    } else if base.eq_ignore_ascii_case("audio/flac") || base.eq_ignore_ascii_case("audio/x-flac") {
        Some("audio/flac")
    } else if base.eq_ignore_ascii_case("audio/aiff") || base.eq_ignore_ascii_case("audio/x-aiff") {
        Some("audio/aiff")
    } else if base.eq_ignore_ascii_case("audio/mp4")
        || base.eq_ignore_ascii_case("audio/m4a")
        || base.eq_ignore_ascii_case("audio/x-m4a")
    {
        Some("audio/mp4")
    } else if base.eq_ignore_ascii_case("audio/mpeg") || base.eq_ignore_ascii_case("audio/mp3") {
        Some("audio/mpeg")
    } else if base.eq_ignore_ascii_case("audio/ogg") || base.eq_ignore_ascii_case("audio/opus") {
        Some("audio/ogg")
    } else if base.eq_ignore_ascii_case("audio/aac") || base.eq_ignore_ascii_case("audio/x-aac") {
        Some("audio/aac")
    } else {
        None
    }
}

/// Resolves the inline native-modality MIME for `handle` against the selected model's `input`:
/// checks extension first via [`native_mime_for`], then falls back to `handle.mime()` for
/// extensionless providers such as Android `content://` documents.
fn native_mime_for_handle(
    name: &str,
    handle: &rune::FileHandle,
    input: session_view::pickers::AttachmentInput,
) -> Option<&'static str> {
    if let Some(mime) = native_mime_for(Path::new(name), input) {
        return Some(mime);
    }
    let mime = canonical_native_mime(handle.mime()?)?;
    match mime {
        "application/pdf" if input.pdf => Some("application/pdf"),
        m if m.starts_with("image/") && input.image => Some(m),
        m if m.starts_with("audio/") && input.audio => Some(m),
        _ => None,
    }
}

/// Resolves a known MIME type for a server-uploaded handle without blocking I/O:
/// prefers extension-derived [`native_mime`], then normalized `handle.mime()`.
/// Returns `None` when the upload worker should sniff the first 4 KB via [`mime_for`].
pub(crate) fn known_upload_mime(name: &str, handle: &rune::FileHandle) -> Option<String> {
    native_mime(Path::new(name)).map(str::to_owned).or_else(|| {
        handle.mime().and_then(|raw| {
            canonical_native_mime(raw)
                .map(str::to_owned)
                .or_else(|| normalized_mime(raw))
        })
    })
}

enum PickedJob {
    InlineCandidate {
        handle: rune::FileHandle,
        name: String,
        mime: &'static str,
        fallback_attempt: Attempt,
    },
    Upload(PreparedUpload),
    UploadUnavailable,
}

/// Drop guard ensuring `UploadRunner::pending_reads` and pre-registered upload attempts never leak
/// if the worker unwinds before settling every queued item.
struct PendingReadGuard {
    remaining: usize,
    pending_attempts: Vec<Attempt>,
    out: Sender<Copied>,
    wake: Option<Waker>,
}

impl PendingReadGuard {
    fn new(
        remaining: usize,
        pending_attempts: Vec<Attempt>,
        out: Sender<Copied>,
        wake: Option<Waker>,
    ) -> Self {
        Self { remaining, pending_attempts, out, wake }
    }

    fn send(&self, event: Copied) {
        self.out.send(event).ok();
        if let Some(w) = &self.wake {
            w();
        }
    }

    fn track_attempt(&mut self, attempt: Attempt) {
        self.pending_attempts.push(attempt);
    }

    fn mark_attempt_done(&mut self, attempt: Attempt) {
        if let Some(pos) = self.pending_attempts.iter().position(|&a| a == attempt) {
            self.pending_attempts.swap_remove(pos);
        }
    }

    fn settle_one(&mut self, event: Copied) {
        self.remaining = self.remaining.saturating_sub(1);
        self.send(event);
    }
}

impl Drop for PendingReadGuard {
    fn drop(&mut self) {
        let had_work = !self.pending_attempts.is_empty() || self.remaining > 0;
        for attempt in self.pending_attempts.drain(..) {
            let done = Err(Some(Failed {
                error: "Attachment upload interrupted".to_owned(),
                kind: FailKind::Other,
            }));
            self.out.send(Copied::Done(attempt, done)).ok();
        }
        if self.remaining > 0 {
            self.out.send(Copied::BatchSettled(self.remaining)).ok();
            self.remaining = 0;
        }
        if had_work && let Some(w) = &self.wake {
            w();
        }
    }
}

/// Attaches a multi-select batch of picked [`rune::FileHandle`]s, preserving desktop fast paths
/// for path-backed handles and executing all pathless handles (inline and uploaded) sequentially
/// in one worker so mixed selections complete in strict selection order.
pub(crate) fn attach_handles(host: &mut dyn AttachmentsHost, handles: Vec<rune::FileHandle>) {
    let input = host.attachment_input();
    let live_server = host.live_server();
    let mut jobs = Vec::new();
    for handle in handles {
        if let Some(path) = handle.path() {
            attach_path(host, path);
            continue;
        }
        let name = normalized_handle_name(handle.name());
        if let Some(mime) = native_mime_for_handle(&name, &handle, input)
            && handle.size().is_none_or(|n| n <= MAX_BYTES as u64)
        {
            let fallback_attempt = host.attach_mut().runner.seq.next();
            jobs.push(PickedJob::InlineCandidate { handle, name, mime, fallback_attempt });
        } else if live_server.is_some() {
            host.on_draft_edited();
            let known_mime = known_upload_mime(&name, &handle);
            let initial_mime = known_mime
                .clone()
                .unwrap_or_else(|| "application/octet-stream".to_owned());
            let size = handle.size().unwrap_or(0);
            if let Some(prepared) = prepare_upload(
                host,
                name,
                initial_mime,
                size,
                UploadSource::Handle { handle, known_mime },
            ) {
                jobs.push(PickedJob::Upload(prepared));
            }
        } else {
            jobs.push(PickedJob::UploadUnavailable);
        }
    }
    if !jobs.is_empty() {
        spawn_handle_batch(host, live_server, jobs);
    }
}

fn spawn_handle_batch(
    host: &mut dyn AttachmentsHost,
    live_server: Option<Server>,
    jobs: Vec<PickedJob>,
) {
    let count = jobs.len();
    let pre_registered: Vec<(Attempt, String)> = jobs
        .iter()
        .filter_map(|job| match job {
            PickedJob::Upload(p) => Some((p.attempt, p.name.clone())),
            PickedJob::InlineCandidate { .. } | PickedJob::UploadUnavailable => None,
        })
        .collect();
    let pending_attempts: Vec<Attempt> = pre_registered.iter().map(|&(a, _)| a).collect();
    let server_key = host.active_server();
    let draft = host.draft_key();
    let directory = host.composer_directory();
    let (out, wake) = {
        let a = host.attach_mut();
        a.runner.pending_reads = a.runner.pending_reads.saturating_add(count);
        (a.runner.uploads_tx.clone(), a.store.waker.clone())
    };
    let spawned = rune::task::spawn("attachment-read", move || {
        let mut guard = PendingReadGuard::new(count, pending_attempts, out, wake);
        for job in jobs {
            match job {
                PickedJob::InlineCandidate { handle, name, mime, fallback_attempt } => {
                    match handle.read_range_bytes(0, MAX_BYTES + 1) {
                        Ok(bytes) => {
                            let inline_ok = bytes.len() <= MAX_BYTES
                                && (!mime.starts_with("audio/") || audio::has_magic(mime, &bytes));
                            if inline_ok {
                                guard.settle_one(Copied::InlineReady {
                                    server: server_key.clone(),
                                    draft: draft.clone(),
                                    attachment: Attachment {
                                        mime: mime.to_owned(),
                                        name,
                                        bytes: bytes.into(),
                                        media: None,
                                    },
                                });
                            } else if let Some(ref server) = live_server {
                                let (fallback_mime, size, source) = if bytes.len() <= MAX_BYTES {
                                    let fallback_mime = known_upload_mime(&name, &handle)
                                        .unwrap_or_else(|| {
                                            let head_len = bytes.len().min(4096);
                                            mime_for(Path::new(&name), &bytes[..head_len]).to_owned()
                                        });
                                    let size = bytes.len() as u64;
                                    (fallback_mime, size, Arc::new(UploadSource::Clipboard(bytes)))
                                } else {
                                    let fallback_mime = known_upload_mime(&name, &handle)
                                        .unwrap_or_else(|| mime.to_owned());
                                    let size = handle.size().unwrap_or(0);
                                    let source = Arc::new(UploadSource::Handle {
                                        handle,
                                        known_mime: Some(fallback_mime.clone()),
                                    });
                                    (fallback_mime, size, source)
                                };
                                let id = opencode_kit::client::message_id();
                                let tag = format!("upload:{id}");
                                let stop = Arc::new(AtomicBool::new(false));
                                guard.track_attempt(fallback_attempt);
                                guard.send(Copied::BeginUpload {
                                    attempt: fallback_attempt,
                                    id,
                                    name: name.clone(),
                                    mime: fallback_mime.clone(),
                                    size,
                                    stop: stop.clone(),
                                    tag: tag.clone(),
                                    server: server_key.clone(),
                                    draft: draft.clone(),
                                });
                                let prepared = PreparedUpload {
                                    attempt: fallback_attempt,
                                    name,
                                    mime: fallback_mime,
                                    size,
                                    source,
                                    stop,
                                    tag,
                                };
                                execute_upload(server, &directory, prepared, &guard.out, &guard.wake);
                                guard.mark_attempt_done(fallback_attempt);
                                guard.settle_one(Copied::BatchSettled(1));
                            } else {
                                guard.settle_one(Copied::UploadUnavailable);
                            }
                        }
                        Err(err) => {
                            guard.settle_one(Copied::ReadFailed {
                                name,
                                error: err.to_string(),
                            });
                        }
                    }
                }
                PickedJob::Upload(prepared) => {
                    let attempt = prepared.attempt;
                    if let Some(ref server) = live_server {
                        execute_upload(server, &directory, prepared, &guard.out, &guard.wake);
                        guard.mark_attempt_done(attempt);
                        guard.settle_one(Copied::BatchSettled(1));
                    } else {
                        guard.mark_attempt_done(attempt);
                        guard.settle_one(Copied::UploadUnavailable);
                    }
                }
                PickedJob::UploadUnavailable => {
                    guard.settle_one(Copied::UploadUnavailable);
                }
            }
        }
    });
    if let Err(err) = spawned {
        let pending = &mut host.attach_mut().runner.pending_reads;
        *pending = pending.saturating_sub(count);
        let had_non_upload = pre_registered.len() < count;
        for (attempt, name) in pre_registered {
            fail_prepared_upload(host, attempt, format!("{name}: {err}"));
        }
        if had_non_upload {
            host.toast_fail(
                opencode_i18n::t!("rune.attach.failed").into(),
                opencode_ui::toast::plain(&err.to_string()),
            );
        }
    }
}
