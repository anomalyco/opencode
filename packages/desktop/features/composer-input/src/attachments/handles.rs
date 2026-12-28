//! Platform-neutral [`rune::FileHandle`] attachment routing for web, mobile, and desktop pickers.
//!
//! Path-backed handles (desktop native pickers and headless path fixtures) delegate synchronously to
//! [`attach_path`]. Pathless handles (browser `<input type="file">` and Android SAF `content://`
//! documents) are tracked per `(server, draft)` in [`PendingHandles`] and execute sequentially
//! inside one [`rune::task::spawn`] worker so mixed inline and uploaded selections complete in
//! strict selection order without blocking the UI thread or unrelated drafts.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;

use opencode_kit::async_task::spawn_async;
use opencode_kit::client::Server;
use opencode_kit::model::Attachment;
use opencode_kit::servers::ServerKey;
use rune::Waker;
use rune::machine::Attempt;
use session_view::composer::attachments::audio;

use super::transfer::{
    PreparedUpload, UploadSource, execute_upload, fail_prepared_upload, prepare_upload,
};
#[cfg(not(target_arch = "wasm32"))]
use super::transfer::attach_path;
use super::{
    AttachmentsHost, Copied, FailKind, Failed, MAX_BYTES, mime_for, native_mime, native_mime_for,
};

/// Explicit lifecycle phase of one picked pathless file handle in an in-flight batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingHandlePhase {
    /// Queued in the sequential batch worker awaiting its turn.
    Queued,
    /// Reading bounded bytes off the UI thread.
    Reading,
    /// Uploading to the remote server.
    Uploading,
}

/// One in-flight picked pathless handle, scoped to the `(server, draft)` where it was picked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingHandleEntry {
    pub id: Attempt,
    pub server: ServerKey,
    pub draft: Option<String>,
    pub name: String,
    pub phase: PendingHandlePhase,
}

/// Explicit state machine tracking all in-flight picked pathless file handles per `(server, draft)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingHandles {
    entries: Vec<PendingHandleEntry>,
}

impl PendingHandles {
    /// Registers a newly queued handle for `(server, draft)`.
    pub fn queue(
        &mut self,
        id: Attempt,
        server: ServerKey,
        draft: Option<String>,
        name: String,
        phase: PendingHandlePhase,
    ) {
        self.entries.push(PendingHandleEntry { id, server, draft, name, phase });
    }

    /// Transitions an existing entry's lifecycle phase (no-op if already settled).
    pub fn set_phase(&mut self, id: Attempt, phase: PendingHandlePhase) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.phase = phase;
        }
    }

    /// Settles and removes one entry by its unique handle [`Attempt`] ID.
    pub fn settle(&mut self, id: Attempt) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            self.entries.remove(pos);
            true
        } else {
            false
        }
    }

    /// Settles and removes every listed handle ID (used on spawn failure or worker unwind).
    pub fn settle_all(&mut self, ids: &[Attempt]) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| !ids.contains(&e.id));
        self.entries.len() != before
    }

    /// Whether any handle across all drafts is still in flight.
    pub fn has_any(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Whether any handle picked for `(server, draft)` is still in flight.
    pub fn has_for(&self, server: &ServerKey, draft: Option<&str>) -> bool {
        self.entries
            .iter()
            .any(|e| e.server == *server && e.draft.as_deref() == draft)
    }

    /// Read-only view of currently pending handle entries.
    pub fn entries(&self) -> &[PendingHandleEntry] {
        &self.entries
    }
}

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

/// Resolves the inline native-modality MIME for a pathless file against the selected model's
/// `input`: checks extension first via [`native_mime_for`], then falls back to `raw_mime` for
/// extensionless providers such as Android `content://` documents.
fn native_mime_for_handle(
    name: &str,
    raw_mime: Option<&str>,
    input: opencode_kit::model::AttachmentInput,
) -> Option<&'static str> {
    if let Some(mime) = native_mime_for(Path::new(name), input) {
        return Some(mime);
    }
    let mime = canonical_native_mime(raw_mime?)?;
    match mime {
        "application/pdf" if input.pdf => Some("application/pdf"),
        m if m.starts_with("image/") && input.image => Some(m),
        m if m.starts_with("audio/") && input.audio => Some(m),
        _ => None,
    }
}

/// Resolves a known MIME type for a server-uploaded pathless file without blocking I/O:
/// prefers extension-derived [`native_mime`], then normalized `raw_mime`.
/// Returns `None` when the upload worker should sniff the first 4 KB via [`mime_for`].
fn known_upload_mime(name: &str, raw_mime: Option<&str>) -> Option<String> {
    native_mime(Path::new(name)).map(str::to_owned).or_else(|| {
        raw_mime.and_then(|raw| {
            canonical_native_mime(raw)
                .map(str::to_owned)
                .or_else(|| normalized_mime(raw))
        })
    })
}

enum PathlessFile {
    Handle(rune::FileHandle),
    #[cfg(target_arch = "wasm32")]
    Web(rune::WebFile),
}

impl PathlessFile {
    fn name(&self) -> &str {
        match self {
            Self::Handle(h) => h.name(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(f) => f.name(),
        }
    }

    fn mime(&self) -> Option<&str> {
        match self {
            Self::Handle(h) => h.mime(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(f) => (!f.mime().is_empty()).then(|| f.mime()),
        }
    }

    fn size(&self) -> Option<u64> {
        match self {
            Self::Handle(h) => h.size(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(f) => Some(f.size()),
        }
    }

    async fn read_inline(&self) -> std::io::Result<Vec<u8>> {
        match self {
            Self::Handle(h) => h.read_range(0, MAX_BYTES + 1).await,
            #[cfg(target_arch = "wasm32")]
            Self::Web(f) => f
                .read(MAX_BYTES + 1)
                .await
                .ok_or_else(|| std::io::Error::other("could not read pasted file")),
        }
    }

    fn into_upload_source(self, known_mime: Option<String>) -> UploadSource {
        match self {
            Self::Handle(handle) => UploadSource::Handle { handle, known_mime },
            #[cfg(target_arch = "wasm32")]
            Self::Web(file) => UploadSource::WebFile { file, known_mime },
        }
    }
}

enum PickedJob {
    InlineCandidate {
        read_id: Attempt,
        handle: PathlessFile,
        name: String,
        mime: &'static str,
        fallback_attempt: Attempt,
    },
    Upload {
        read_id: Attempt,
        prepared: PreparedUpload,
    },
    UploadUnavailable {
        read_id: Attempt,
        name: String,
    },
}

impl PickedJob {
    fn read_id(&self) -> Attempt {
        match self {
            Self::InlineCandidate { read_id, .. }
            | Self::Upload { read_id, .. }
            | Self::UploadUnavailable { read_id, .. } => *read_id,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::InlineCandidate { name, .. } | Self::UploadUnavailable { name, .. } => name,
            Self::Upload { prepared, .. } => &prepared.name,
        }
    }
}

/// Drop guard ensuring [`PendingHandles`] entries and pre-registered upload attempts never leak
/// if the worker unwinds before settling every queued item.
struct PendingReadGuard {
    remaining_ids: Vec<Attempt>,
    pending_attempts: Vec<Attempt>,
    out: Sender<Copied>,
    wake: Option<Waker>,
}

impl PendingReadGuard {
    fn new(
        remaining_ids: Vec<Attempt>,
        pending_attempts: Vec<Attempt>,
        out: Sender<Copied>,
        wake: Option<Waker>,
    ) -> Self {
        Self { remaining_ids, pending_attempts, out, wake }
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

    fn settle_one(&mut self, read_id: Attempt, event: Copied) {
        if let Some(pos) = self.remaining_ids.iter().position(|&id| id == read_id) {
            self.remaining_ids.swap_remove(pos);
        }
        self.send(event);
    }
}

impl Drop for PendingReadGuard {
    fn drop(&mut self) {
        let had_work = !self.pending_attempts.is_empty() || !self.remaining_ids.is_empty();
        for attempt in self.pending_attempts.drain(..) {
            let done = Err(Some(Failed {
                error: "Attachment upload interrupted".to_owned(),
                kind: FailKind::Other,
            }));
            self.out.send(Copied::Done(attempt, done)).ok();
        }
        if !self.remaining_ids.is_empty() {
            let ids = std::mem::take(&mut self.remaining_ids);
            self.out.send(Copied::BatchSettled(ids)).ok();
        }
        if had_work && let Some(w) = &self.wake {
            w();
        }
    }
}

/// Attaches a multi-select batch of picked or dropped [`rune::FileHandle`]s, preserving desktop
/// fast paths for path-backed handles and executing all pathless handles (inline and uploaded)
/// sequentially in one worker so mixed selections complete in strict selection order.
pub fn attach_handles(host: &mut dyn AttachmentsHost, handles: Vec<rune::FileHandle>) {
    let mut pathless = Vec::new();
    for handle in handles {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = handle.path() {
            attach_path(host, path);
            continue;
        }
        pathless.push(PathlessFile::Handle(handle));
    }
    attach_pathless(host, pathless);
}

/// Attaches browser clipboard [`rune::WebFile`]s through the same sequential inline/upload
/// pipeline as picked and dropped [`rune::FileHandle`]s.
#[cfg(target_arch = "wasm32")]
pub fn attach_web_files(host: &mut dyn AttachmentsHost, files: Vec<rune::WebFile>) {
    attach_pathless(host, files.into_iter().map(PathlessFile::Web).collect());
}

fn attach_pathless(host: &mut dyn AttachmentsHost, files: Vec<PathlessFile>) {
    if files.is_empty() {
        return;
    }
    let input = host.attachment_input();
    let live_server = host.live_server();
    let mut jobs = Vec::new();
    for handle in files {
        let name = normalized_handle_name(handle.name());
        let raw_mime = handle.mime();
        if let Some(mime) = native_mime_for_handle(&name, raw_mime, input)
            && handle.size().is_none_or(|n| n <= MAX_BYTES as u64)
        {
            let (read_id, fallback_attempt) = {
                let seq = &mut host.attach_mut().runner.seq;
                (seq.next(), seq.next())
            };
            jobs.push(PickedJob::InlineCandidate { read_id, handle, name, mime, fallback_attempt });
        } else if live_server.is_some() {
            host.on_draft_edited();
            let known_mime = known_upload_mime(&name, raw_mime);
            let initial_mime = known_mime
                .clone()
                .unwrap_or_else(|| "application/octet-stream".to_owned());
            let size = handle.size().unwrap_or(0);
            if let Some(prepared) = prepare_upload(
                host,
                name,
                initial_mime,
                size,
                handle.into_upload_source(known_mime),
            ) {
                let read_id = host.attach_mut().runner.seq.next();
                jobs.push(PickedJob::Upload { read_id, prepared });
            }
        } else {
            let read_id = host.attach_mut().runner.seq.next();
            jobs.push(PickedJob::UploadUnavailable { read_id, name });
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
    let all_read_ids: Vec<Attempt> = jobs.iter().map(PickedJob::read_id).collect();
    let pre_registered: Vec<(Attempt, String)> = jobs
        .iter()
        .filter_map(|job| match job {
            PickedJob::Upload { prepared, .. } => Some((prepared.attempt, prepared.name.clone())),
            PickedJob::InlineCandidate { .. } | PickedJob::UploadUnavailable { .. } => None,
        })
        .collect();
    let pending_attempts: Vec<Attempt> = pre_registered.iter().map(|&(a, _)| a).collect();
    let server_key = host.active_server();
    let draft = host.draft_key();
    let directory = host.composer_directory();
    let (out, wake) = {
        let a = host.attach_mut();
        for job in &jobs {
            a.runner.pending_handles.queue(
                job.read_id(),
                server_key.clone(),
                draft.clone(),
                job.name().to_owned(),
                PendingHandlePhase::Queued,
            );
        }
        (a.runner.uploads_tx.clone(), a.store.waker.clone())
    };
    let remaining_ids = all_read_ids.clone();
    let spawned = spawn_async("attachment-read", async move {
        let mut guard = PendingReadGuard::new(remaining_ids, pending_attempts, out, wake);
        for job in jobs {
            match job {
                PickedJob::InlineCandidate { read_id, handle, name, mime, fallback_attempt } => {
                    guard.send(Copied::HandlePhase(read_id, PendingHandlePhase::Reading));
                    match handle.read_inline().await {
                        Ok(bytes) => {
                            let inline_ok = bytes.len() <= MAX_BYTES
                                && (!mime.starts_with("audio/") || audio::has_magic(mime, &bytes));
                            if inline_ok {
                                guard.settle_one(
                                    read_id,
                                    Copied::InlineReady {
                                        read_id,
                                        server: server_key.clone(),
                                        draft: draft.clone(),
                                        attachment: Attachment {
                                            mime: mime.to_owned(),
                                            name,
                                            bytes: bytes.into(),
                                            media: None,
                                        },
                                    },
                                );
                            } else if let Some(ref server) = live_server {
                                let (fallback_mime, size, source) = if bytes.len() <= MAX_BYTES {
                                    let fallback_mime = known_upload_mime(&name, handle.mime())
                                        .unwrap_or_else(|| {
                                            let head_len = bytes.len().min(4096);
                                            mime_for(Path::new(&name), &bytes[..head_len]).to_owned()
                                        });
                                    let size = bytes.len() as u64;
                                    (fallback_mime, size, Arc::new(UploadSource::Clipboard(bytes)))
                                } else {
                                    let fallback_mime = known_upload_mime(&name, handle.mime())
                                        .unwrap_or_else(|| mime.to_owned());
                                    let size = handle.size().unwrap_or(0);
                                    let source = Arc::new(handle.into_upload_source(Some(fallback_mime.clone())));
                                    (fallback_mime, size, source)
                                };
                                let id = opencode_kit::client::message_id();
                                let tag = format!("upload:{id}");
                                let stop = Arc::new(AtomicBool::new(false));
                                guard.track_attempt(fallback_attempt);
                                guard.send(Copied::HandlePhase(read_id, PendingHandlePhase::Uploading));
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
                                execute_upload(server, &directory, prepared, guard.out.clone(), guard.wake.clone()).await;
                                guard.mark_attempt_done(fallback_attempt);
                                guard.settle_one(read_id, Copied::BatchSettled(vec![read_id]));
                            } else {
                                guard.settle_one(read_id, Copied::UploadUnavailable { read_id });
                            }
                        }
                        Err(err) => {
                            guard.settle_one(
                                read_id,
                                Copied::ReadFailed {
                                    read_id,
                                    name,
                                    error: err.to_string(),
                                },
                            );
                        }
                    }
                }
                PickedJob::Upload { read_id, prepared } => {
                    let attempt = prepared.attempt;
                    if let Some(ref server) = live_server {
                        guard.send(Copied::HandlePhase(read_id, PendingHandlePhase::Uploading));
                        execute_upload(server, &directory, prepared, guard.out.clone(), guard.wake.clone()).await;
                        guard.mark_attempt_done(attempt);
                        guard.settle_one(read_id, Copied::BatchSettled(vec![read_id]));
                    } else {
                        guard.mark_attempt_done(attempt);
                        guard.settle_one(read_id, Copied::UploadUnavailable { read_id });
                    }
                }
                PickedJob::UploadUnavailable { read_id, .. } => {
                    guard.settle_one(read_id, Copied::UploadUnavailable { read_id });
                }
            }
        }
    });
    if let Err(err) = spawned {
        host.attach_mut().runner.pending_handles.settle_all(&all_read_ids);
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
