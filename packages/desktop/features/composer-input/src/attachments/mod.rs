//! Images and files on prompts: upload/drop glue over
//! [`session_view::composer::attachments`] and [`session_view::images`].

mod handles;
pub mod reply_image;
pub mod toast;
mod transfer;
pub mod uploads;

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};

use opencode_kit::client::{PathAttachment, Server};
use opencode_kit::model::{Attachment, Transcript};
use opencode_kit::servers::ServerKey;
use rune::machine::{Attempt, Seq};
use rune::{Tracked, Tx, Waker};

pub use opencode_runtime::ContextFile;
pub use reply_image::add_reply_image;
pub use session_view::composer::attachments::{
    MAX_BYTES, inputs, mime_for, name_of, native_mime, native_mime_for, path_lines, push_unique,
    reconcile, remove_button,
};
#[cfg(not(target_arch = "wasm32"))]
pub use session_view::composer::attachments::{from_path, head};
pub use session_view::images::{
    MediaStore, PreparedImage, identity, inline_images, prepare_images, view_image, viewer,
};
pub use handles::{PendingHandleEntry, PendingHandlePhase, PendingHandles, attach_handles};
#[cfg(target_arch = "wasm32")]
pub use handles::attach_web_files;
pub use transfer::{attach_path, cancel_upload, poll_uploads, stage_incompatible_audio, upload_clipboard};

/// Active metadata for one in-flight remote upload, scoped to the [`ServerKey`] it started on so
/// a server switch never lands Server A's upload path into Server B's composer.
pub(crate) struct UploadRun {
    source: Arc<transfer::UploadSource>,
    pub(crate) stop: Arc<AtomicBool>,
    pub(crate) tag: String,
    pub(crate) server: ServerKey,
    pub(crate) draft: Option<String>,
}

/// Running remote upload tasks, pending async file-handle reads, and channel bridge owned by
/// [`Attach`].
pub(crate) struct UploadRunner {
    pub(crate) seq: Seq,
    pub(crate) uploads_tx: Sender<Copied>,
    pub(crate) uploads_rx: Receiver<Copied>,
    /// Each running upload's stop flag (Desktop's `runs`, its `AbortController`), owning server,
    /// and target draft key.
    pub(crate) runs: HashMap<Attempt, UploadRun>,
    /// Explicit per-`(server, draft)` state machine for picked pathless file handles in flight.
    pub(crate) pending_handles: PendingHandles,
}

impl Default for UploadRunner {
    fn default() -> Self {
        let (uploads_tx, uploads_rx) = channel();
        Self {
            seq: Seq::default(),
            uploads_tx,
            uploads_rx,
            runs: HashMap::new(),
            pending_handles: PendingHandles::default(),
        }
    }
}

/// Window-scoped composer attachment queue, remote upload runner, dropzone, and prompt echoes.
pub struct AttachQueue<C = ContextFile> {
    /// Waiting in the composer for the next send, inline.
    pub files: Vec<Attachment>,
    /// Waiting in the composer for the next send, by path on the server.
    pub paths: Vec<PathAttachment>,
    /// Files' selected lines waiting for the next send as context (Add selection to context).
    pub context: Vec<C>,
    /// Uploads still copying to a remote server; sending waits for them.
    pub uploads: uploads::Uploads,
    pub(crate) runner: UploadRunner,
    /// A file drag over the page, which shows the drop overlay.
    pub drop: crate::dropzone::Dropzone,
    /// Prompts shown before the server's copy: (session, local id, text).
    pub echoes: Vec<(String, String, String)>,
}

impl<C> Default for AttachQueue<C> {
    fn default() -> Self {
        AttachQueue {
            files: Vec::new(),
            paths: Vec::new(),
            context: Vec::new(),
            uploads: uploads::Uploads::default(),
            runner: UploadRunner::default(),
            drop: Default::default(),
            echoes: Vec::new(),
        }
    }
}

/// Composer attachment queue and per-server [`MediaStore`], split into two [`Tracked`] cells so
/// per-server checkout swaps trade [`Self::store`] with `std::mem::swap` without bumping queue state.
///
/// Defaults `C` to the canonical [`ContextFile`] (`opencode_runtime::ContextFile`) shared with
/// `opencode-feature-restore`.
pub struct Attach<C = ContextFile> {
    state: Tracked<AttachQueue<C>>,
    /// Shared image cache, `media:` ref fetcher, and active viewer state.
    pub store: Tracked<MediaStore>,
}

impl<C> Default for Attach<C> {
    fn default() -> Self {
        Attach { state: Tracked::new(AttachQueue::default()), store: Tracked::default() }
    }
}

impl<C> Deref for Attach<C> {
    type Target = AttachQueue<C>;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl<C> DerefMut for Attach<C> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

/// Non-generic read-only projection of [`Attach<C>`] for object-safe [`AttachmentsHost`] access.
pub struct AttachRef<'a> {
    pub files: &'a [Attachment],
    pub paths: &'a [PathAttachment],
    pub uploads: &'a uploads::Uploads,
    pub drop: crate::dropzone::Dropzone,
    pub store: &'a MediaStore,
    pub(crate) runner: &'a UploadRunner,
}

/// Non-generic mutable projection of [`Attach<C>`] for object-safe [`AttachmentsHost`] access.
pub struct AttachMut<'a> {
    pub files: &'a mut Vec<Attachment>,
    pub paths: &'a mut Vec<PathAttachment>,
    pub uploads: &'a mut uploads::Uploads,
    pub drop: &'a mut crate::dropzone::Dropzone,
    pub echoes: &'a mut Vec<(String, String, String)>,
    pub store: &'a mut MediaStore,
    pub(crate) runner: &'a mut UploadRunner,
}

impl AttachMut<'_> {
    pub fn add(&mut self, a: Attachment) -> bool {
        push_unique(self.files, a)
    }

    pub fn add_path(&mut self, r: PathAttachment) -> bool {
        if self.paths.iter().any(|x| x.path == r.path) {
            return false;
        }
        self.paths.push(r);
        true
    }
}

impl<C> AttachQueue<C> {
    /// Non-inline upload cards currently in flight for `(server, draft)`.
    pub fn upload_cards_for<'a>(
        &'a self,
        server: &'a ServerKey,
        draft: Option<&'a str>,
    ) -> impl Iterator<Item = &'a uploads::Upload> + 'a {
        self.uploads.list().iter().filter(move |u| {
            self.runner.runs.get(&u.attempt).is_some_and(|r| {
                !matches!(&*r.source, transfer::UploadSource::Inline(_))
                    && r.server == *server
                    && r.draft.as_deref() == draft
            })
        })
    }
}

impl<C> Attach<C> {
    /// An inline recording being staged already has a chip. The upload toast tracks its progress.
    pub fn upload_cards(&self) -> impl Iterator<Item = &uploads::Upload> {
        self.uploads.list().iter().filter(|u| {
            !self.runner.runs.get(&u.attempt).is_some_and(|r| matches!(&*r.source, transfer::UploadSource::Inline(_)))
        })
    }

    /// Something to send besides text.
    pub fn any(&self) -> bool {
        !self.files.is_empty() || !self.paths.is_empty()
    }

    /// Whether any picked pathless file handles across all drafts are still in flight.
    pub fn has_pending_reads(&self) -> bool {
        self.runner.pending_handles.has_any()
    }

    /// Whether any picked pathless file handles are still in flight for `(server, draft)`.
    pub fn has_pending_reads_for(&self, server: &ServerKey, draft: Option<&str>) -> bool {
        self.runner.pending_handles.has_for(server, draft)
    }

    /// Whether any remote uploads are still in flight for `(server, draft)`.
    pub fn has_pending_uploads_for(&self, server: &ServerKey, draft: Option<&str>) -> bool {
        self.uploads.list().iter().any(|u| {
            self.runner
                .runs
                .get(&u.attempt)
                .is_none_or(|run| run.server == *server && run.draft.as_deref() == draft)
        })
    }

    pub fn add_path(&mut self, r: PathAttachment) -> bool {
        if self.paths.iter().any(|x| x.path == r.path) {
            return false;
        }
        self.paths.push(r);
        true
    }

    pub fn add(&mut self, a: Attachment) -> bool {
        push_unique(&mut self.files, a)
    }

    /// Underlying reactive cell for the window-scoped composer queue fields.
    #[inline]
    pub fn queue_tracked(&self) -> &Tracked<AttachQueue<C>> {
        &self.state
    }

    /// Forwards [`MediaStore::set_waker`] to [`Self::store`].
    pub fn set_waker(&mut self, waker: Waker) {
        self.store.set_waker(waker);
    }

    /// Forwards [`MediaStore::set_fetch`] to [`Self::store`].
    pub fn set_fetch(&mut self, fetch: session_view::images::Fetch) {
        self.store.set_fetch(fetch);
    }

    /// Forwards [`MediaStore::poll`] to [`Self::store`].
    pub fn poll(&self) -> bool {
        self.store.poll()
    }

    /// Forwards [`MediaStore::fixture_media`] to [`Self::store`].
    pub fn fixture_media(&self, hash: &str, bytes: Option<Vec<u8>>) {
        self.store.fixture_media(hash, bytes);
    }

    /// Forwards [`MediaStore::transcript_ready`] to [`Self::store`].
    pub fn transcript_ready(&self, t: &Transcript) -> bool {
        self.store.transcript_ready(t)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_transcript_layout(&self, t: &Transcript) -> bool {
        self.store.poll_transcript_layout(t)
    }

    /// Forwards [`MediaStore::adopt`] to [`Self::store`].
    pub fn adopt(&self, prepared: &[PreparedImage]) {
        self.store.adopt(prepared);
    }

    /// Read-only non-generic projection for [`AttachmentsHost::attach_ref`].
    pub fn as_ref_parts(&self) -> AttachRef<'_> {
        let q = &*self.state;
        AttachRef {
            files: &q.files,
            paths: &q.paths,
            uploads: &q.uploads,
            drop: q.drop,
            store: &self.store,
            runner: &q.runner,
        }
    }

    /// Mutable non-generic projection for [`AttachmentsHost::attach_mut`].
    pub fn as_mut_parts(&mut self) -> AttachMut<'_> {
        let q = &mut *self.state;
        AttachMut {
            files: &mut q.files,
            paths: &mut q.paths,
            uploads: &mut q.uploads,
            drop: &mut q.drop,
            echoes: &mut q.echoes,
            store: &mut self.store,
            runner: &mut q.runner,
        }
    }
}

/// What an upload's copy or async file-handle batch reports to the window: upload progress/answer
/// (`Err(None)` when stopped), inline read completion, dynamic upload registration, or read error.
pub enum Copied {
    Progress(Attempt, u64, u64),
    Done(Attempt, Result<PathAttachment, Option<Failed>>),
    /// Updates one pending handle's explicit lifecycle phase (`Queued` -> `Reading` / `Uploading`).
    HandlePhase(Attempt, PendingHandlePhase),
    /// An async pathless handle read finished with an inline attachment ready for `(server, draft)`.
    InlineReady {
        read_id: Attempt,
        server: ServerKey,
        draft: Option<String>,
        attachment: Attachment,
    },
    /// Registers an upload entry started mid-batch (oversized unknown-size or mislabeled audio).
    BeginUpload {
        attempt: Attempt,
        id: String,
        name: String,
        mime: String,
        size: u64,
        stop: Arc<AtomicBool>,
        tag: String,
        server: ServerKey,
        draft: Option<String>,
    },
    /// An async pathless handle required server upload while no live server was connected.
    UploadUnavailable {
        read_id: Attempt,
    },
    /// An async pathless handle read failed before attaching.
    ReadFailed {
        read_id: Attempt,
        name: String,
        error: String,
    },
    /// Settles one or more queued pathless batch entries by ID (upload completion or worker unwind).
    BatchSettled(Vec<Attempt>),
}

/// Structured classification for an upload failure so auth/SSO refusals trigger server recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailKind {
    Other,
    Unauthorized(u16),
    Redirected(u16),
}

/// An upload that didn't reach the server, and why.
pub struct Failed {
    pub error: String,
    pub kind: FailKind,
}

/// Object-safe host boundary for attaching files from disk, running/polling/cancelling remote
/// uploads, the upload progress toast, and the system file picker.
pub trait AttachmentsHost: opencode_kernel::AppFeedback {
    /// Read-only projection of the window's [`Attach`] state (must not dirty `Tracked` cells).
    fn attach_ref(&self) -> AttachRef<'_>;
    /// Mutable projection of the window's [`Attach`] state.
    fn attach_mut(&mut self) -> AttachMut<'_>;

    /// Directory of the active session or draft where uploads and file pickers open.
    fn composer_directory(&self) -> String;
    /// Local user home directory used as a safe fallback for the native file picker.
    fn home_directory(&self) -> Option<&str> {
        None
    }
    /// Active draft key so remote uploads land in the draft they started from.
    fn draft_key(&self) -> Option<String> {
        None
    }
    /// Active server key the window is currently checked out on.
    fn active_server(&self) -> ServerKey {
        ServerKey::sidecar()
    }
    /// Live OpenCode server connection, when connected (remote servers trigger uploads).
    fn live_server(&self) -> Option<Server> {
        None
    }

    /// What the selected model reads natively besides text (images, PDFs, audio; `attachments.ts:75`).
    fn attachment_input(&self) -> opencode_kit::model::AttachmentInput {
        opencode_kit::model::AttachmentInput { image: true, pdf: true, audio: false }
    }
    /// Notifies the host that the draft changed (for example, ending prompt-history recall).
    fn on_draft_edited(&mut self) {}
    /// Notifies the host that a new attachment was added (for example, invalidating mention caches).
    fn on_attachment_added(&mut self) {}
    /// Retarget any mentions when the same attachment moves from inline bytes to a path.
    fn on_attachment_replaced(&mut self, _file: &Attachment, _path: &str) {}
    /// Ensures the persistent upload progress toast is visible in the toast stack.
    fn on_uploads_shown(&mut self) {}
    /// Notifies the host that an upload to `server` hit an auth (`401`/`403`) or SSO redirect.
    fn on_upload_auth_failed(&mut self, _server: &ServerKey, _status: u16, _redirected: bool) {}
    /// Lands a completed remote upload from `server` in `draft` (or the shown composer when both
    /// the server and draft match).
    fn land_upload(&mut self, server: &ServerKey, draft: Option<&str>, attachment: PathAttachment) {
        let _ = draft;
        if self.active_server() != *server {
            return;
        }
        if !self.attach_mut().add_path(attachment) {
            self.toast_say(opencode_i18n::t!("prompt.toast.attachmentDuplicate.title").into(), String::new());
        }
    }
    /// Lands a completed async inline attachment from `server` in `draft` (parking it for
    /// restoration when another draft is currently shown). Returns `true` when landed directly
    /// into the currently shown composer.
    fn land_inline(&mut self, server: &ServerKey, draft: Option<&str>, attachment: Attachment) -> bool {
        if self.active_server() != *server || self.draft_key().as_deref() != draft {
            return false;
        }
        self.on_draft_edited();
        if self.attach_mut().add(attachment) {
            self.on_attachment_added();
        } else {
            self.toast_say(opencode_i18n::t!("prompt.toast.attachmentDuplicate.title").into(), String::new());
        }
        true
    }

    /// Whether picking a file from the dialog should focus the composer.
    fn auto_focus_composer(&self, tx: &Tx) -> bool {
        !session_view::style::touch_controls() || tx.by_keys()
    }
    /// Moves keyboard focus into the composer editor.
    fn focus_composer(&mut self) {}
}

/// Returns an existing local directory for the native attachment picker, falling back to home or
/// `None` so remote/missing paths never trigger OS dialog errors.
pub fn picker_start_dir(host: &dyn AttachmentsHost) -> Option<PathBuf> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = host;
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if host.live_server().is_none_or(|s| s.is_local()) {
            let dir = host.composer_directory();
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                let candidate = PathBuf::from(trimmed);
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
        host.home_directory()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
    }
}

/// Builds the system file picker options for attaching files to the composer.
pub fn pick_attachment_options(host: &dyn AttachmentsHost) -> rune::FileDialogOptions {
    rune::FileDialogOptions {
        title: opencode_i18n::t!("rune.attach.pickerTitle").into(),
        directory: picker_start_dir(host),
        ..Default::default()
    }
}

/// Handles the multi-select result of the system file picker opened by [`pick_attachment`].
pub fn handle_picked_attachments(
    host: &mut dyn AttachmentsHost,
    result: Result<Option<Vec<PathBuf>>, String>,
    tx: &mut Tx,
) {
    match result {
        Ok(Some(paths)) if !paths.is_empty() => {
            tx.animated();
            tx.follow_edge();
            for path in &paths {
                attach_path(host, path);
            }
            if host.auto_focus_composer(tx) {
                host.focus_composer();
            }
        }
        Ok(Some(_) | None) => {
            if host.auto_focus_composer(tx) {
                tx.instant();
                host.focus_composer();
            }
        }
        Err(e) => host.toast_fail(opencode_i18n::t!("rune.status.filePickerFailed").into(), e),
    }
}

/// Handles a single-file picker result by delegating to [`handle_picked_attachments`].
pub fn handle_picked_attachment(host: &mut dyn AttachmentsHost, result: Result<Option<PathBuf>, String>, tx: &mut Tx) {
    handle_picked_attachments(host, result.map(|opt| opt.map(|p| vec![p])), tx);
}

/// Handles the multi-select handle result of the system file picker opened by [`pick_attachment`].
pub fn handle_picked_file_handles(
    host: &mut dyn AttachmentsHost,
    result: Result<Option<Vec<rune::FileHandle>>, String>,
    tx: &mut Tx,
) {
    match result {
        Ok(Some(handles)) if !handles.is_empty() => {
            tx.animated();
            tx.follow_edge();
            handles::attach_handles(host, handles);
            if host.auto_focus_composer(tx) {
                host.focus_composer();
            }
        }
        Ok(Some(_) | None) => {
            if host.auto_focus_composer(tx) {
                tx.instant();
                host.focus_composer();
            }
        }
        Err(e) => host.toast_fail(opencode_i18n::t!("rune.status.filePickerFailed").into(), e),
    }
}

/// ⌘U and the + menu's first item: the system's multi-select file picker, then the chosen files.
pub fn pick_attachment<H: AttachmentsHost + 'static>(host: &mut H, tx: &mut Tx) {
    let options = pick_attachment_options(host);
    tx.pick_files(options, |s: &mut H, result, tx: &mut Tx| {
        handle_picked_file_handles(s, result.map_err(|e| e.to_string()), tx);
    });
}
