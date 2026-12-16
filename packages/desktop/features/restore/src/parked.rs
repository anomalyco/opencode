//! What a draft holds besides its words, kept per draft key while another draft shows: its
//! pills and caret, images and files, files named by path, context lines and quotes. Its words
//! stay in `Restore::drafts` (synchronously compressed when settled `>= 512 B`), and the shown
//! draft's pieces live in the composer, attachments, and quotes on the host.
//!
//! All of it outlives a relaunch, in the draft's document (`draft_doc`): images and files by
//! content hash, their bytes stored once. Restored and maintenance-trimmed parked attachments keep
//! only their [`DehydratedFile`] stubs inside a single ordered `Vec<ParkedFile>` until the tab is
//! shown in the composer, preserving exact attachment order and only dehydrating blobs confirmed
//! durable on SQLite disk. While another draft shows, the composer's own editor is kept too
//! (`Restore::edits`), so its undo history is there when it shows again.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

const MAX_PARKED_UPLOAD_SLOTS: usize = 64;

thread_local! {
    /// Server-qualified remote uploads parked off the active composer, keyed by
    /// `(window_id, ServerKey, draft_key)` so remote paths from Server A can never restore onto
    /// Server B under the same draft key and never pollute persisted `Restore::parked` keys.
    static PARKED_UPLOADS: RefCell<HashMap<(String, opencode_kit::servers::ServerKey, String), Vec<PathAttachment>>> =
        RefCell::new(HashMap::new());
    /// Server-qualified async inline attachments parked off the active composer while another
    /// draft is shown, keyed identically by `(window_id, ServerKey, draft_key)`.
    static PARKED_INLINE_FILES: RefCell<HashMap<(String, opencode_kit::servers::ServerKey, String), Vec<Attachment>>> =
        RefCell::new(HashMap::new());
}

fn push_parked_upload(window_id: &str, server: &opencode_kit::servers::ServerKey, draft: &str, r: PathAttachment) {
    PARKED_UPLOADS.with(|map| {
        let mut map = map.borrow_mut();
        if map.len() >= MAX_PARKED_UPLOAD_SLOTS {
            map.retain(|_, paths| !paths.is_empty());
        }
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        let paths = map.entry(key).or_default();
        if !paths.iter().any(|x| x.path == r.path) {
            paths.push(r);
        }
    });
}

fn take_parked_uploads(window_id: &str, server: &opencode_kit::servers::ServerKey, draft: &str) -> Vec<PathAttachment> {
    PARKED_UPLOADS.with(|map| {
        let mut map = map.borrow_mut();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.remove(&key).unwrap_or_default()
    })
}

fn clone_parked_uploads(window_id: &str, server: &opencode_kit::servers::ServerKey, draft: &str) -> Vec<PathAttachment> {
    PARKED_UPLOADS.with(|map| {
        let map = map.borrow();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.get(&key).cloned().unwrap_or_default()
    })
}

fn has_parked_uploads(window_id: &str, server: &opencode_kit::servers::ServerKey, draft: &str) -> bool {
    PARKED_UPLOADS.with(|map| {
        let map = map.borrow();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.get(&key).is_some_and(|v| !v.is_empty())
    })
}

fn push_parked_inline(window_id: &str, server: &opencode_kit::servers::ServerKey, draft: &str, file: Attachment) {
    PARKED_INLINE_FILES.with(|map| {
        let mut map = map.borrow_mut();
        if map.len() >= MAX_PARKED_UPLOAD_SLOTS {
            map.retain(|_, files| !files.is_empty());
        }
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        let files = map.entry(key).or_default();
        if !files.iter().any(|x| x.bytes == file.bytes && x.media == file.media) {
            files.push(file);
        }
    });
}

fn take_parked_inlines(window_id: &str, server: &opencode_kit::servers::ServerKey, draft: &str) -> Vec<Attachment> {
    PARKED_INLINE_FILES.with(|map| {
        let mut map = map.borrow_mut();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.remove(&key).unwrap_or_default()
    })
}

fn clone_parked_inlines(window_id: &str, server: &opencode_kit::servers::ServerKey, draft: &str) -> Vec<Attachment> {
    PARKED_INLINE_FILES.with(|map| {
        let map = map.borrow();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.get(&key).cloned().unwrap_or_default()
    })
}

fn has_parked_inlines(window_id: &str, server: &opencode_kit::servers::ServerKey, draft: &str) -> bool {
    PARKED_INLINE_FILES.with(|map| {
        let map = map.borrow();
        let key = (window_id.to_owned(), server.clone(), draft.to_owned());
        map.get(&key).is_some_and(|v| !v.is_empty())
    })
}

pub(crate) fn parked_attachment_keys(window_id: &str) -> Vec<(opencode_kit::servers::ServerKey, String)> {
    let mut keys = Vec::new();
    PARKED_UPLOADS.with(|m| {
        for ((w, s, k), v) in m.borrow().iter() {
            if w == window_id && !v.is_empty() { keys.push((s.clone(), k.clone())); }
        }
    });
    PARKED_INLINE_FILES.with(|m| {
        for ((w, s, k), v) in m.borrow().iter() {
            if w == window_id && !v.is_empty() && !keys.iter().any(|(ps, pk)| ps == s && pk == k) {
                keys.push((s.clone(), k.clone()));
            }
        }
    });
    keys
}

pub(crate) fn all_parked_inlines(window_id: &str) -> Vec<Attachment> {
    PARKED_INLINE_FILES.with(|m| {
        m.borrow().iter().filter(|((w, _, _), _)| w == window_id).flat_map(|(_, f)| f.iter().cloned()).collect()
    })
}

pub(crate) fn owner_server_for_draft(host: &dyn RestoreHost, key: &str) -> opencode_kit::servers::ServerKey {
    if let Some(opencode_kit::servers::TabKey::Session { server, .. }) = host.tab_key_by_id(key) { return server; }
    host.tabs().into_iter().find(|t| t.id == key).map_or_else(|| host.active_server(), |t| t.server)
}

fn merge_parked_attachments(mut p: Parked, uploads: Vec<PathAttachment>, inlines: Vec<Attachment>) -> Parked {
    for r in uploads {
        if !p.paths.iter().any(|x| x.path == r.path) { p.paths.push(r); }
    }
    for f in inlines {
        if !p.files.iter().any(|x| x.as_loaded().is_some_and(|a| a.bytes == f.bytes && a.media == f.media)) {
            p.files.push(ParkedFile::loaded(f));
        }
    }
    p
}

/// Returns a merged [`Parked`] view for inactive draft `key` on `server` when background uploads
/// or async inline files landed for `(window_id, server, key)`, or `None` on the fast path.
pub(crate) fn merged_inactive_parked(
    host: &dyn RestoreHost,
    server: &opencode_kit::servers::ServerKey,
    key: &str,
) -> Option<Parked> {
    let w = host.window_id();
    let (uploads, inlines) = (clone_parked_uploads(w, server, key), clone_parked_inlines(w, server, key));
    if uploads.is_empty() && inlines.is_empty() { return None; }
    let base = host.restore().parked.get(key).cloned().unwrap_or_default();
    Some(merge_parked_attachments(base, uploads, inlines))
}

/// Builds a server-isolated [`Parked`] containing only completed background attachments for
/// `(window_id, server, key)` (without reading `Restore::parked` belonging to another server).
pub(crate) fn parked_attachments_only(
    window_id: &str,
    server: &opencode_kit::servers::ServerKey,
    key: &str,
) -> Option<Parked> {
    let (uploads, inlines) = (clone_parked_uploads(window_id, server, key), clone_parked_inlines(window_id, server, key));
    if uploads.is_empty() && inlines.is_empty() { return None; }
    Some(merge_parked_attachments(Parked::default(), uploads, inlines))
}

/// Delivers background uploads and async inline files that completed for `key` while another draft
/// was shown. Called in [`crate::show_draft`] after [`RestoreHost::resume_queue_edit`] so files
/// picked during a parked queue edit land onto the resumed edit rather than being stashed away.
pub(crate) fn deliver_parked_attachments(host: &mut dyn RestoreHost, key: &str) {
    let window_id = host.window_id().to_owned();
    let server = host.active_server();
    for f in take_parked_inlines(&window_id, &server, key) {
        let _ = host.add_attach_file(f);
    }
    for r in take_parked_uploads(&window_id, &server, key) {
        host.add_attach_path(r);
    }
}

use opencode_kit::client::{Mention, PathAttachment};
use opencode_kit::model::{Attachment, PromptComment};
use opencode_runtime::SavedDraft;
use rune::{Mark, MarkRange, TextEdit};

use crate::RestoreHost;
use crate::state::{DraftText, shrink_vec_2x, vec_has_slack};

pub use opencode_runtime::{ContextFile, DehydratedFile};

/// One parked attachment in its original order: either resident in memory (carrying
/// `confirmed_blob_id: Some(id)` only when its bytes were read back from durable SQLite storage,
/// never from a speculative `put_blob` enqueue) or dehydrated to its durable SQLite `blob` stub.
#[derive(Clone, Debug, PartialEq)]
pub enum ParkedFile {
    Loaded { attachment: Attachment, confirmed_blob_id: Option<String> },
    Dehydrated(DehydratedFile),
}

impl ParkedFile {
    #[inline]
    pub fn loaded(attachment: Attachment) -> Self {
        Self::Loaded { attachment, confirmed_blob_id: None }
    }

    #[inline]
    pub fn loaded_confirmed(attachment: Attachment, confirmed_blob_id: Option<String>) -> Self {
        Self::Loaded { attachment, confirmed_blob_id }
    }

    #[inline]
    pub fn as_loaded(&self) -> Option<&Attachment> {
        match self {
            Self::Loaded { attachment, .. } => Some(attachment),
            Self::Dehydrated(_) => None,
        }
    }

    #[inline]
    pub(crate) fn can_dehydrate(&self) -> bool {
        matches!(
            self,
            Self::Loaded { attachment, confirmed_blob_id: Some(_) }
                if attachment.media.is_none() && !attachment.bytes.is_empty()
        )
    }

    /// Replaces a disk-confirmed loaded blob attachment in place with its [`DehydratedFile`] stub,
    /// preserving exact attachment order and releasing its `Arc<[u8]>` buffer.
    pub(crate) fn dehydrate_in_place(&mut self) -> bool {
        if !self.can_dehydrate() {
            return false;
        }
        let placeholder = Self::Dehydrated(DehydratedFile {
            name: String::new(),
            mime: String::new(),
            size: 0,
            blob_id: String::new(),
        });
        if let Self::Loaded { attachment, confirmed_blob_id: Some(blob_id) } =
            std::mem::replace(self, placeholder)
        {
            *self = Self::Dehydrated(DehydratedFile {
                name: attachment.name,
                mime: attachment.mime,
                size: attachment.bytes.len(),
                blob_id,
            });
            return true;
        }
        false
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parked {
    pub pills: Vec<(Range<usize>, String)>,
    pub caret: Option<usize>,
    pub files: Vec<ParkedFile>,
    pub paths: Vec<PathAttachment>,
    pub context: Vec<ContextFile>,
    pub quotes: Vec<PromptComment>,
}

impl Parked {
    /// Nothing worth keeping once its words are gone: no attachment, context or quote.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.paths.is_empty() && self.context.is_empty() && self.quotes.is_empty()
    }

    /// Whether to keep it beside `text`: pills and a caret only mean something with words.
    pub fn worth_keeping(&self, text: &str) -> bool {
        !self.is_empty()
            || (!text.trim().is_empty() && (!self.pills.is_empty() || self.caret.is_some_and(|c| c != text.len())))
    }

    /// Builds a [`Parked`] snapshot from a headless [`SavedDraft`].
    pub fn of(draft: &SavedDraft) -> Parked {
        Parked {
            pills: draft.entry.pills.clone(),
            caret: Some(draft.caret),
            files: draft.files.iter().cloned().map(ParkedFile::loaded).collect(),
            paths: draft.paths.clone(),
            context: Vec::new(),
            quotes: draft.quotes.clone(),
        }
    }

    /// Builds a [`Parked`] snapshot from individual composer parts.
    pub fn from_parts(
        pills: Vec<(Range<usize>, String)>,
        caret: Option<usize>,
        files: Vec<Attachment>,
        paths: Vec<PathAttachment>,
        context: Vec<ContextFile>,
        quotes: Vec<PromptComment>,
    ) -> Parked {
        Parked {
            pills,
            caret,
            files: files.into_iter().map(ParkedFile::loaded).collect(),
            paths,
            context,
            quotes,
        }
    }

    /// Builds a [`Parked`] snapshot interleaving loaded attachments and slotted dehydrated stubs
    /// back into their original attachment order.
    pub fn from_parts_with_dehydrated(
        pills: Vec<(Range<usize>, String)>,
        caret: Option<usize>,
        files: Vec<Attachment>,
        mut dehydrated: Vec<(usize, DehydratedFile)>,
        paths: Vec<PathAttachment>,
        context: Vec<ContextFile>,
        quotes: Vec<PromptComment>,
    ) -> Parked {
        let mut out: Vec<ParkedFile> = files.into_iter().map(ParkedFile::loaded).collect();
        dehydrated.sort_by_key(|(slot, _)| *slot);
        for (slot, stub) in dehydrated {
            let idx = slot.min(out.len());
            out.insert(idx, ParkedFile::Dehydrated(stub));
        }
        Parked { pills, caret, files: out, paths, context, quotes }
    }

    pub(crate) fn has_dehydratable(&self) -> bool {
        self.files.iter().any(ParkedFile::can_dehydrate)
    }

    /// Dehydrates all disk-confirmed loaded blobs in place, preserving attachment ordering.
    pub(crate) fn dehydrate_confirmed(&mut self) -> bool {
        let mut changed = false;
        for f in &mut self.files {
            changed |= f.dehydrate_in_place();
        }
        changed
    }

    pub(crate) fn has_vec_slack(&self) -> bool {
        vec_has_slack(&self.files)
    }

    pub(crate) fn shrink_slack(&mut self) -> bool {
        shrink_vec_2x(&mut self.files)
    }

    /// A composer on `text` with these pills and caret, where they still fit it (its words may
    /// have changed while it was away, as a queued prompt's merge does).
    pub fn edit(&self, text: &str) -> TextEdit {
        let mut edit = TextEdit::new(text);
        let fits = |r: &Range<usize>| text.get(r.clone()).is_some_and(|s| !s.is_empty());
        edit.set_marks(
            self.pills
                .iter()
                .filter(|(r, _)| fits(r))
                .map(|(r, id)| MarkRange::new(r.clone(), Mark::Pill(id.clone())))
                .collect(),
        );
        if let Some(c) = self.caret.filter(|&c| text.is_char_boundary(c)) {
            edit.set_caret(c);
        }
        edit
    }

    /// Approximate heap bytes retained by this parked draft's pills, attachments, paths, context
    /// lines, and quotes.
    pub fn estimated_bytes(&self) -> usize {
        self.estimated_bytes_with(|f| f.bytes.len())
    }

    /// Like [`Self::estimated_bytes`], deduplicating shared `Attachment::bytes` (`Arc<[u8]>`)
    /// payloads against `seen_bytes` so attachments shared with transcripts, inboxes, or media
    /// caches are never double-counted.
    pub fn estimated_bytes_dedup(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        self.estimated_bytes_with(|f| {
            if !f.bytes.is_empty() && seen_bytes.insert(Arc::as_ptr(&f.bytes).cast::<()>().addr()) {
                f.bytes.len()
            } else {
                0
            }
        })
    }

    fn estimated_bytes_with(&self, mut file_bytes: impl FnMut(&Attachment) -> usize) -> usize {
        let mut total = self
            .pills
            .capacity()
            .saturating_mul(size_of::<(Range<usize>, String)>())
            .saturating_add(self.files.capacity().saturating_mul(size_of::<ParkedFile>()))
            .saturating_add(self.paths.capacity().saturating_mul(size_of::<PathAttachment>()))
            .saturating_add(self.context.capacity().saturating_mul(size_of::<ContextFile>()))
            .saturating_add(self.quotes.capacity().saturating_mul(size_of::<PromptComment>()));
        for (_, id) in &self.pills {
            total = total.saturating_add(id.capacity());
        }
        for pf in &self.files {
            match pf {
                ParkedFile::Loaded { attachment: f, confirmed_blob_id } => {
                    total = total
                        .saturating_add(f.mime.capacity())
                        .saturating_add(f.name.capacity())
                        .saturating_add(f.media.as_ref().map_or(0, String::capacity))
                        .saturating_add(confirmed_blob_id.as_ref().map_or(0, String::capacity))
                        .saturating_add(file_bytes(f));
                }
                ParkedFile::Dehydrated(d) => {
                    total = total.saturating_add(d.estimated_bytes());
                }
            }
        }
        for p in &self.paths {
            total = total
                .saturating_add(p.name.capacity())
                .saturating_add(p.mime.capacity())
                .saturating_add(p.path.capacity())
                .saturating_add(p.mentions.capacity().saturating_mul(size_of::<Mention>()));
            for m in &p.mentions {
                total = total.saturating_add(m.text.capacity());
            }
        }
        for c in &self.context {
            total = total.saturating_add(c.path.capacity());
        }
        for q in &self.quotes {
            total = total.saturating_add(prompt_comment_bytes(q));
        }
        total
    }
}

fn prompt_comment_bytes(comment: &PromptComment) -> usize {
    match comment {
        PromptComment::Quote(q) => q
            .text
            .capacity()
            .saturating_add(q.comment.as_ref().map_or(0, String::capacity)),
        PromptComment::File(f) => f
            .path
            .capacity()
            .saturating_add(f.comment.capacity())
            .saturating_add(f.preview.as_ref().map_or(0, String::capacity))
            .saturating_add(f.id.as_ref().map_or(0, String::capacity)),
        PromptComment::Note(n) => n
            .origin
            .capacity()
            .saturating_add(n.label.capacity())
            .saturating_add(n.title.as_ref().map_or(0, String::capacity))
            .saturating_add(n.subtitle.as_ref().map_or(0, String::capacity))
            .saturating_add(n.icon.as_ref().map_or(0, String::capacity))
            .saturating_add(n.subject.capacity())
            .saturating_add(n.comment.capacity())
            .saturating_add(n.href.as_ref().map_or(0, String::capacity))
            .saturating_add(n.live_subject.as_ref().map_or(0, String::capacity))
            .saturating_add(n.live_href.as_ref().map_or(0, String::capacity)),
    }
}

/// Whether the composer holds `key`'s draft: the shown one, or, before any draft showed (a
/// story), the open page's.
pub fn composer_holds(host: &dyn RestoreHost, key: &str) -> bool {
    match &host.restore().shown {
        Some(shown) => shown == key,
        None => crate::draft_key(&host.route()).as_deref() == Some(key),
    }
}

/// The composer's pieces besides its words, left as they are.
pub fn composer_parked(host: &dyn RestoreHost) -> Parked {
    let composer = host.composer();
    let blobs = &host.restore().blobs;
    let files = host
        .attach_files()
        .iter()
        .map(|f| ParkedFile::loaded_confirmed(f.clone(), blobs.confirmed_id(&f.bytes).map(str::to_owned)))
        .collect();
    Parked {
        pills: composer.pills().map(|(r, id)| (r, id.to_owned())).collect(),
        caret: Some(composer.range().1.min(composer.text.len())),
        files,
        paths: host.attach_paths().to_vec(),
        context: host.attach_context().to_vec(),
        quotes: host.quote_comments().into_iter().cloned().collect(),
    }
}

/// The shown draft's pieces as they stand in the composer, borrowed (`draft_doc`).
pub(crate) fn composer_parts(host: &dyn RestoreHost) -> Option<crate::draft_doc::Parts<'_>> {
    let composer = host.composer();
    let caret = composer.range().1.min(composer.text.len());
    let files = host.attach_files();
    let paths = host.attach_paths();
    let context = host.attach_context();
    // Words typed at their end, nothing else: the common keystroke builds nothing more.
    if caret == composer.text.len()
        && files.is_empty()
        && paths.is_empty()
        && context.is_empty()
        && !host.quote_any()
        && composer.pills().next().is_none()
    {
        return None;
    }
    Some(crate::draft_doc::Parts {
        pills: composer.pills().map(|(r, id)| (r.start, r.end, id)).collect(),
        caret: Some(caret),
        files: crate::draft_doc::PartsFiles::Loaded(files),
        paths,
        context,
        quotes: host.quote_comments(),
    })
}

/// Borrowed `draft_doc::Parts` from an active queue-edit `stash` plus the composer's `context`.
pub(crate) fn stash_parts<'a>(
    stash: &'a SavedDraft,
    context: &'a [ContextFile],
) -> Option<crate::draft_doc::Parts<'a>> {
    let caret = stash.caret.min(stash.entry.text.len());
    if caret == stash.entry.text.len()
        && stash.files.is_empty()
        && stash.paths.is_empty()
        && context.is_empty()
        && stash.quotes.is_empty()
        && stash.entry.pills.is_empty()
    {
        return None;
    }
    Some(crate::draft_doc::Parts {
        pills: stash.entry.pills.iter().map(|(r, id)| (r.start, r.end, id.as_str())).collect(),
        caret: Some(caret),
        files: crate::draft_doc::PartsFiles::Loaded(&stash.files),
        paths: &stash.paths,
        context,
        quotes: stash.quotes.iter().collect(),
    })
}

/// Draft `key`'s pieces besides its words (the composer's when it holds them), or `None`.
pub fn draft_parked(host: &dyn RestoreHost, key: &str) -> Option<Parked> {
    let mut p = if let Some((stash, context, _)) = host.active_queue_edit_stash(key) {
        let mut p = Parked::of(&stash);
        p.context = context;
        p
    } else if composer_holds(host, key) {
        composer_parked(host)
    } else {
        host.restore().parked.get(key).cloned().unwrap_or_default()
    };
    for r in clone_parked_uploads(host.window_id(), &host.active_server(), key) {
        if !p.paths.iter().any(|x| x.path == r.path) {
            p.paths.push(r);
        }
    }
    for f in clone_parked_inlines(host.window_id(), &host.active_server(), key) {
        if !p.files.iter().any(|x| x.as_loaded().is_some_and(|a| a.bytes == f.bytes && a.media == f.media)) {
            p.files.push(ParkedFile::loaded(f));
        }
    }
    for (slot, stub) in host.restore().blobs.all_stub_files_slotted(key) {
        let idx = slot.min(p.files.len());
        p.files.insert(idx, ParkedFile::Dehydrated(stub));
    }
    (!p.is_empty()).then_some(p)
}

/// Keeps `text` and `parked` as draft `key`'s while another shows.
pub fn park_draft(host: &mut dyn RestoreHost, key: String, text: String, parked: Parked) {
    let blank = text.trim().is_empty();
    let owner = (!blank && !key.starts_with("draft_") && host.restore().draft_owner(&key).is_none()).then(|| owner_server_for_draft(host, &key));
    let r = host.restore_mut();
    r.edits.remove(&key);
    if parked.worth_keeping(&text) { r.parked.insert(key.clone(), parked); } else { r.parked.remove(&key); }
    if blank {
        r.drafts.remove(&key);
        r.draft_owners.remove(&key);
    } else {
        if let Some(srv) = owner { r.draft_owners.insert(key.clone(), srv); }
        r.drafts.insert(key, DraftText::live(text));
    }
}

/// Soft cap on in-memory parked editors (`Restore::edits`); entries for the just-parked key,
/// active unsent drafts, and currently open tabs (session or draft) are always retained, while
/// undo-only editors for closed empty tabs are pruned past this threshold.
const MAX_KEPT_EDITS: usize = 32;

/// Clones `composer` only when it holds text or undo history worth preserving across switches.
pub(crate) fn snapshot_edit(composer: &TextEdit) -> Option<TextEdit> {
    (!composer.text.is_empty() || composer.history_len() != (0, 0)).then(|| composer.clone())
}

/// Stores or removes a parked editor and prunes closed empty-draft undo entries past [`MAX_KEPT_EDITS`].
pub(crate) fn keep_edit(host: &mut dyn RestoreHost, key: String, edit: Option<TextEdit>) {
    match edit {
        Some(e) => {
            let over = {
                let r = host.restore_mut();
                r.edits.insert(key.clone(), e);
                r.edits.len() > MAX_KEPT_EDITS
            };
            if over {
                let open: HashSet<String> = host.tabs().into_iter().map(|t| t.id).collect();
                let r = host.restore_mut();
                r.edits.retain(|k, _| k == &key || r.drafts.contains_key(k) || open.contains(k));
            }
        }
        None => {
            if host.restore().edits.contains_key(&key) {
                host.restore_mut().edits.remove(&key);
            }
        }
    }
}

/// Takes the shown draft out of the composer: its words and the rest, tagging any disk-confirmed
/// attachments and folding any unhydrated stubs back into `parked.files`.
pub(crate) fn take_composer_draft(host: &mut dyn RestoreHost, key: Option<&str>) -> (String, Parked) {
    let (pills, caret) = {
        let c = host.composer();
        (c.pills().map(|(r, id)| (r, id.to_owned())).collect(), Some(c.range().1.min(c.text.len())))
    };
    let raw_files = host.take_attach_files();
    let mut files: Vec<ParkedFile> = {
        let blobs = &host.restore().blobs;
        raw_files
            .into_iter()
            .map(|f| {
                let confirmed = blobs.confirmed_id(&f.bytes).map(str::to_owned);
                ParkedFile::loaded_confirmed(f, confirmed)
            })
            .collect()
    };
    if let Some(k) = key {
        let has_unhydrated = host.restore().blobs.unhydrated_for(k).is_some();
        if has_unhydrated {
            let mut stubs = host.restore_mut().blobs.take_unhydrated(k);
            stubs.sort_by_key(|(slot, _)| *slot);
            for (slot, stub) in stubs {
                let idx = slot.min(files.len());
                files.insert(idx, ParkedFile::Dehydrated(stub));
            }
        }
    }
    let parked = Parked {
        pills,
        caret,
        files,
        paths: host.take_attach_paths(),
        context: host.take_attach_context(),
        quotes: host.take_quotes(),
    };
    (std::mem::take(&mut host.composer_mut().text), parked)
}

/// Puts draft `key`'s words and pieces in the composer, keeping its focus, and starts async blob
/// hydration for any [`ParkedFile::Dehydrated`] attachments.
pub(crate) fn put_composer_draft(host: &mut dyn RestoreHost, key: Option<&str>) {
    let text = key.and_then(|k| host.restore().draft_text_owned(k)).unwrap_or_default();
    let (parked, kept) = match key {
        Some(k) if host.restore().parked.contains_key(k) || host.restore().edits.contains_key(k) => {
            let r = host.restore_mut();
            let parked = r.parked.remove(k).unwrap_or_default();
            // Its own editor, undo history and all, when its words are as it left them.
            let kept = r.edits.remove(k).filter(|e| e.text == text);
            (parked, kept)
        }
        _ => (Parked::default(), None),
    };
    let edit = kept.unwrap_or_else(|| parked.edit(&text));
    let mut loaded = Vec::new();
    let mut dehydrated = Vec::new();
    for (slot, pf) in parked.files.into_iter().enumerate() {
        match pf {
            ParkedFile::Loaded { attachment, .. } => loaded.push(attachment),
            ParkedFile::Dehydrated(d) => dehydrated.push((slot, d)),
        }
    }
    let composer = host.composer_mut();
    let focused = composer.focused;
    *composer = edit;
    composer.focused = focused;
    host.set_attach_files(loaded);
    host.set_attach_paths(parked.paths);
    host.set_attach_context(parked.context);
    for q in parked.quotes {
        host.push_quote(q);
    }
    if let Some(k) = key
        && !dehydrated.is_empty()
    {
        crate::draft_doc::hydrate_draft_files(host, k, dehydrated);
    }
}

/// Whether draft `key` holds anything worth reopening: words, files, context or cards.
pub fn draft_has_content(host: &dyn RestoreHost, key: &str) -> bool {
    if composer_holds(host, key) {
        return !host.composer().text.trim().is_empty()
            || !host.attach_files().is_empty()
            || !host.attach_paths().is_empty()
            || !host.attach_context().is_empty()
            || host.quote_any()
            || host.restore().blobs.has_any_for(key);
    }
    let r = host.restore();
    r.drafts.contains_key(key)
        || r.parked.get(key).is_some_and(|p| !p.is_empty())
        || r.blobs.has_any_for(key)
        || has_parked_uploads(host.window_id(), &host.active_server(), key)
        || has_parked_inlines(host.window_id(), &host.active_server(), key)
}

/// The shown draft's tab closed but the draft stays (it can be reopened): it's parked as a
/// tab switch parks it, its field's undo history with it, and the composer holds no draft.
pub fn park_shown_draft(host: &mut dyn RestoreHost) {
    if host.restore().shown.is_none() {
        return;
    }
    let Some(key) = host.restore_mut().shown.take() else { return };
    host.swap_composer_mode_draft(Some(key.as_str()), None);
    let edit = snapshot_edit(host.composer());
    let (text, parked) = take_composer_draft(host, Some(key.as_str()));
    park_draft(host, key.clone(), text, parked);
    keep_edit(host, key, edit);
    let composer = host.composer_mut();
    let focused = composer.focused;
    *composer = TextEdit::new("");
    composer.focused = focused;
}

/// The shown draft is gone (its tab closed or moved to another window): the composer empties
/// and holds no draft until the next shows.
pub fn drop_shown_draft(host: &mut dyn RestoreHost) {
    let dropped = if host.restore().shown.is_some() { host.restore_mut().shown.take() } else { None };
    if let Some(key) = dropped {
        let _ = take_parked_uploads(host.window_id(), &host.active_server(), &key);
        let _ = take_parked_inlines(host.window_id(), &host.active_server(), &key);
        if host.restore().blobs.has_any_for(&key) {
            host.restore_mut().blobs.clear_draft(&key);
        }
    }
    let _ = take_composer_draft(host, None);
    let composer = host.composer_mut();
    let focused = composer.focused;
    *composer = TextEdit::new("");
    composer.focused = focused;
}

/// A finished upload lands in the draft that started it on `server`, shown or not.
/// Parks off-composer uploads under `(window_id, server, draft_key)` so remote paths from
/// Server A can never restore onto Server B under the same draft key.
pub fn land_upload(host: &mut dyn RestoreHost, server: &opencode_kit::servers::ServerKey, key: Option<&str>, r: PathAttachment) {
    let same_server = host.active_server() == *server;
    match key {
        Some(k) if same_server && composer_holds(host, k) => host.add_attach_path(r),
        Some(k) if same_server || host.tabs().iter().any(|t| t.id == k && t.server == *server) => {
            push_parked_upload(host.window_id(), server, k, r);
            host.restore().note_parked_drafts_changed();
        }
        Some(_) => {}
        None if same_server => host.add_attach_path(r),
        None => {}
    }
}

/// A finished async inline file lands in the draft that started it on `server`, shown or not.
/// Parks off-composer inline files under `(window_id, server, draft_key)` so files from Server A
/// can never restore onto Server B under the same draft key. Returns `false` only when the active
/// composer already held an identical inline attachment.
pub fn land_inline(
    host: &mut dyn RestoreHost,
    server: &opencode_kit::servers::ServerKey,
    key: Option<&str>,
    file: Attachment,
) -> bool {
    let same_server = host.active_server() == *server;
    match key {
        Some(k) if same_server && composer_holds(host, k) => host.add_attach_file(file),
        Some(k) if same_server || host.tabs().iter().any(|t| t.id == k && t.server == *server) => {
            push_parked_inline(host.window_id(), server, k, file);
            host.restore().note_parked_drafts_changed();
            true
        }
        Some(_) => true,
        None if same_server => host.add_attach_file(file),
        None => true,
    }
}
