//! A draft's document: all of it, not only its words. Its text (a plain string when that's all
//! it holds, as before), shell mode, `@` pills, files named by path, context lines,
//! quotes and comment cards, and its images and files by content hash: their bytes go once into
//! the database's `blob` table (hashed on the storage thread, never the UI's) and the document
//! names them as Desktop's drafts do (`{ blob: { id } }`, which the blob sweep counts as
//! referenced). Desktop keeps the same pieces in its `ComposerStore`; Rune kept only the words.
//!
//! Volatile `caret` positions stay in memory only (`Parked::caret` / `Restore::edits`) and are
//! omitted when encoding so arrow-key and click moves never append to the mmap draft journal;
//! legacy stored `"caret"` fields are still read by [`decode`].
//!
//! Restored and maintenance-trimmed parked drafts keep only durable [`DehydratedFile`] stubs in
//! their original attachment order until the draft is activated in the composer; only then are
//! its bytes read on the storage thread and inserted back at their original slots, while
//! in-flight and unhydrated stubs continue to encode verbatim so saves never drop attachments.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use opencode_kit::client::PathAttachment;
use opencode_kit::model::{Attachment, PromptComment};
use serde::Deserialize;
use serde_json::Value;

use crate::state::{map_has_slack, set_has_slack, shrink_map_2x, shrink_set_2x};
use crate::{ContextFile, DehydratedFile, Parked, ParkedFile, RestoreHost};

/// Why a durable attachment stub is currently retained in `Blobs::unhydrated`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnhydratedKind {
    /// `get_blob` returned `None`; `retried` records whether Send already retried once.
    ReadMiss { retried: bool },
    /// Arrived while a queued-prompt edit owned the composer; re-hydrates automatically on exit.
    DeferredForQueueEdit,
}

/// An in-flight or retained-unhydrated attachment stub tagged with its original attachment slot
/// index so out-of-order SQLite blob arrivals reinsert at their exact original positions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobStub {
    pub slot: usize,
    pub meta: DehydratedFile,
    pub(crate) kind: UnhydratedKind,
}

impl BlobStub {
    pub(crate) fn estimated_bytes(&self) -> usize {
        self.meta.estimated_bytes()
    }
}

/// Which blob holds which attachment's bytes, as far as this run knows.
#[derive(Default)]
pub struct Blobs {
    /// By the bytes' address: `(weak, blob_id, confirmed_on_disk)`.
    /// `confirmed_on_disk` is `true` ONLY when those bytes were read back from durable SQLite
    /// storage (`Arrival::Read`), never from a speculative `put_blob` enqueue (`Arrival::Stored`).
    ids: HashMap<usize, (Weak<[u8]>, String, bool)>,
    /// Bytes sent to be stored and hashed, not yet answered.
    asked: HashSet<usize>,
    /// Answers from the storage thread, for the next poll.
    arrived: Arc<Mutex<Vec<Arrival>>>,
    /// Lock-free flag set after pushing into `arrived` so idle polls skip locking the mutex.
    has_arrived: Arc<AtomicBool>,
    /// Active-tab files whose bytes are currently being hydrated from SQLite, by draft key.
    pending: HashMap<String, Vec<BlobStub>>,
    /// Active-tab durable stubs retained after a read miss or deferred while editing a queued
    /// prompt: kept verbatim in saves and folded back into `Parked::files` on park.
    unhydrated: HashMap<String, Vec<BlobStub>>,
    /// Promoted draft keys (`from` -> `to`) with in-flight SQLite blob reads.
    promoted: HashMap<String, String>,
    /// Grows when what the drafts' documents name changes (an id known, a file in).
    pub revision: u64,
}

enum Arrival {
    Stored { at: usize, bytes: Weak<[u8]>, id: String },
    Read { draft: String, slot: usize, meta: DehydratedFile, retried: bool, bytes: Option<Vec<u8>> },
}

fn address(bytes: &Arc<[u8]>) -> usize {
    Arc::as_ptr(bytes).cast::<u8>().addr()
}

impl Blobs {
    /// Content hash for `bytes` (whether newly stored or confirmed on disk).
    pub fn id(&self, bytes: &Arc<[u8]>) -> Option<&str> {
        let (weak, id, _) = self.ids.get(&address(bytes))?;
        weak.upgrade().is_some_and(|b| Arc::ptr_eq(&b, bytes)).then_some(id.as_str())
    }

    /// Content hash for `bytes` ONLY when confirmed durable on SQLite disk (read back via
    /// `Arrival::Read`). Never returns `Some` for a speculative `put_blob` enqueue alone.
    pub(crate) fn confirmed_id(&self, bytes: &Arc<[u8]>) -> Option<&str> {
        let (weak, id, confirmed) = self.ids.get(&address(bytes))?;
        (*confirmed && weak.upgrade().is_some_and(|b| Arc::ptr_eq(&b, bytes))).then_some(id.as_str())
    }

    /// Draft `key`'s files currently hydrating from SQLite.
    pub fn pending_for(&self, key: &str) -> Option<&[BlobStub]> {
        self.pending.get(key).map(Vec::as_slice)
    }

    /// Draft `key`'s durable stubs retained after a read miss or queue-edit defer.
    pub fn unhydrated_for(&self, key: &str) -> Option<&[BlobStub]> {
        self.unhydrated.get(key).map(Vec::as_slice)
    }

    /// Whether draft `key` has in-flight SQLite blob reads.
    pub fn has_pending_for(&self, key: &str) -> bool {
        self.pending.get(key).is_some_and(|v| !v.is_empty())
    }

    /// Whether draft `key` has retained unhydrated stubs eligible for retry or re-hydration.
    pub fn has_retryable_unhydrated(&self, key: &str) -> bool {
        self.unhydrated.get(key).is_some_and(|v| {
            v.iter().any(|s| matches!(s.kind, UnhydratedKind::ReadMiss { retried: false } | UnhydratedKind::DeferredForQueueEdit))
        })
    }

    /// Whether any draft holds stubs deferred while a queued-prompt edit owned the composer.
    pub(crate) fn has_deferred_queue_edit(&self) -> bool {
        self.unhydrated
            .values()
            .any(|v| v.iter().any(|s| s.kind == UnhydratedKind::DeferredForQueueEdit))
    }

    pub(crate) fn has_deferred_queue_edit_for(&self, key: &str) -> bool {
        self.unhydrated
            .get(key)
            .is_some_and(|v| v.iter().any(|s| s.kind == UnhydratedKind::DeferredForQueueEdit))
    }

    /// Whether draft `key` has either in-flight blob reads or retained unhydrated stubs.
    pub fn has_any_for(&self, key: &str) -> bool {
        self.has_pending_for(key) || self.unhydrated.get(key).is_some_and(|v| !v.is_empty())
    }

    /// All in-flight and retained unhydrated `(slot, stub)` entries for `key`, sorted by slot.
    pub fn all_stub_files_slotted(&self, key: &str) -> Vec<(usize, DehydratedFile)> {
        let mut out: Vec<(usize, DehydratedFile)> = self
            .pending_for(key)
            .into_iter()
            .flatten()
            .chain(self.unhydrated_for(key).into_iter().flatten())
            .map(|s| (s.slot, s.meta.clone()))
            .collect();
        out.sort_by_key(|(slot, _)| *slot);
        out
    }

    /// Draft keys whose files are hydrating or retained as unhydrated stubs.
    pub fn pending_or_unhydrated_keys(&self) -> impl Iterator<Item = &String> + '_ {
        self.pending.keys().chain(self.unhydrated.keys())
    }

    /// Count of still-missing (`pending` + `unhydrated`) stubs positioned before `slot`.
    pub(crate) fn count_earlier_stubs(&self, key: &str, slot: usize) -> usize {
        self.pending_for(key)
            .into_iter()
            .flatten()
            .chain(self.unhydrated_for(key).into_iter().flatten())
            .filter(|s| s.slot < slot)
            .count()
    }

    /// Removes and returns all pending and unhydrated `(slot, meta)` stubs for `key`, sorted by slot.
    pub(crate) fn take_all_stubs(&mut self, key: &str) -> Vec<(usize, DehydratedFile)> {
        let mut taken: Vec<_> = self.pending.remove(key).into_iter().flatten().chain(self.unhydrated.remove(key).into_iter().flatten()).map(|s| (s.slot, s.meta)).collect();
        self.promoted.retain(|_, v| v.as_str() != key);
        taken.sort_by_key(|(slot, _)| *slot);
        if !taken.is_empty() { self.revision += 1; }
        taken
    }

    fn take_unhydrated_where(
        &mut self,
        key: &str,
        pred: impl Fn(UnhydratedKind) -> bool,
    ) -> Vec<(usize, DehydratedFile)> {
        let Some(list) = self.unhydrated.get_mut(key) else { return Vec::new() };
        let (mut taken, mut keep) = (Vec::new(), Vec::new());
        for stub in std::mem::take(list) {
            if pred(stub.kind) { taken.push((stub.slot, stub.meta)); } else { keep.push(stub); }
        }
        if keep.is_empty() { self.unhydrated.remove(key); } else { *list = keep; }
        if !taken.is_empty() { self.revision += 1; }
        taken
    }

    pub(crate) fn take_retryable_unhydrated(&mut self, key: &str) -> Vec<(usize, DehydratedFile)> {
        self.take_unhydrated_where(key, |k| {
            matches!(k, UnhydratedKind::ReadMiss { retried: false } | UnhydratedKind::DeferredForQueueEdit)
        })
    }

    pub(crate) fn take_deferred_queue_edit(&mut self, key: &str) -> Vec<(usize, DehydratedFile)> {
        self.take_unhydrated_where(key, |k| k == UnhydratedKind::DeferredForQueueEdit)
    }

    /// Moves pending and unhydrated stubs from `from` to `to` and forwards in-flight arrivals.
    pub(crate) fn promote_draft(&mut self, from: &str, to: &str) {
        if from == to { return; }
        for target in self.promoted.values_mut() { if target.as_str() == from { to.clone_into(target); } }
        self.promoted.remove(to);
        let mut moved = false;
        if let Some(s) = self.pending.remove(from) && !s.is_empty() {
            self.pending.entry(to.to_owned()).or_default().extend(s);
            self.promoted.insert(from.to_owned(), to.to_owned());
            moved = true;
        }
        if let Some(s) = self.unhydrated.remove(from) && !s.is_empty() {
            self.unhydrated.entry(to.to_owned()).or_default().extend(s);
            moved = true;
        }
        if moved { self.revision += 1; }
    }

    /// Lock-free check whether storage answers are queued (avoids atomic writes on idle frames).
    pub(crate) fn has_arrived(&self) -> bool {
        self.has_arrived.load(Ordering::Acquire)
    }

    /// Cancels only in-flight reads for `key`, preserving any retained `unhydrated` stubs so
    /// Send after an exhausted retry never silently wipes durable attachment metadata.
    pub(crate) fn clear_pending(&mut self, key: &str) -> bool {
        let changed = self.pending.remove(key).is_some();
        if changed { self.promoted.retain(|_, v| v.as_str() != key); self.revision += 1; }
        changed
    }

    /// Cancels in-flight reads and clears retained unhydrated stubs for `key` (on discard or tear).
    pub(crate) fn clear_draft(&mut self, key: &str) -> bool {
        let changed = self.pending.remove(key).is_some() | self.unhydrated.remove(key).is_some();
        self.promoted.retain(|k, v| k.as_str() != key && v.as_str() != key);
        if changed { self.revision += 1; }
        changed
    }

    pub(crate) fn has_trimmable(&self) -> bool {
        self.ids.values().any(|(w, _, _)| w.strong_count() == 0)
            || map_has_slack(&self.ids) || set_has_slack(&self.asked)
            || map_has_slack(&self.pending) || map_has_slack(&self.unhydrated)
            || map_has_slack(&self.promoted) || self.promoted.values().any(|v| !self.pending.contains_key(v.as_str()))
    }

    pub(crate) fn trim_slack(&mut self) -> bool {
        let before = self.ids.len() + self.promoted.len();
        self.ids.retain(|_, (w, _, _)| w.strong_count() > 0);
        self.promoted.retain(|_, v| self.pending.contains_key(v.as_str()));
        (self.ids.len() + self.promoted.len() != before) | shrink_map_2x(&mut self.ids) | shrink_set_2x(&mut self.asked)
            | shrink_map_2x(&mut self.pending) | shrink_map_2x(&mut self.unhydrated) | shrink_map_2x(&mut self.promoted)
    }

    /// Approximate heap bytes retained by blob id tracking and stub metadata.
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .ids
            .capacity()
            .saturating_mul(size_of::<usize>() + size_of::<(Weak<[u8]>, String, bool)>() + 1)
            .saturating_add(self.asked.capacity().saturating_mul(size_of::<usize>() + 1))
            .saturating_add(
                self.pending
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<Vec<BlobStub>>() + 1),
            )
            .saturating_add(
                self.unhydrated
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<Vec<BlobStub>>() + 1),
            );
        for (_, id, _) in self.ids.values() {
            total = total.saturating_add(id.capacity());
        }
        for (k, list) in self.pending.iter().chain(&self.unhydrated) {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(list.capacity().saturating_mul(size_of::<BlobStub>()));
            for s in list {
                total = total.saturating_add(s.estimated_bytes());
            }
        }
        let arrived = self.arrived.try_lock();
        if let Ok(arrived) = arrived {
            total = total.saturating_add(arrived.capacity().saturating_mul(size_of::<Arrival>()));
            for item in arrived.iter() {
                match item {
                    Arrival::Stored { id, .. } => total = total.saturating_add(id.capacity()),
                    Arrival::Read { draft, meta, bytes, .. } => {
                        total = total
                            .saturating_add(draft.capacity())
                            .saturating_add(meta.estimated_bytes())
                            .saturating_add(bytes.as_ref().map_or(0, Vec::capacity));
                    }
                }
            }
        }
        total
    }

    fn insert_id(&mut self, at: usize, weak: Weak<[u8]>, id: String, confirmed: bool) {
        if self.ids.len() >= 64 {
            self.ids.retain(|_, (w, _, _)| w.strong_count() > 0);
        }
        let keep_confirmed =
            confirmed || self.ids.get(&at).is_some_and(|(w, _, c)| *c && w.strong_count() > 0);
        self.ids.insert(at, (weak, id, keep_confirmed));
    }
}

/// Borrowed attachment slice for [`Parts`]: either live composer [`Attachment`]s or parked
/// ordered [`ParkedFile`] entries.
#[derive(Clone, Copy)]
pub enum PartsFiles<'a> {
    Loaded(&'a [Attachment]),
    Parked(&'a [ParkedFile]),
}

impl Default for PartsFiles<'_> {
    fn default() -> Self {
        Self::Loaded(&[])
    }
}

impl PartsFiles<'_> {
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::Loaded(f) => f.is_empty(),
            Self::Parked(f) => f.is_empty(),
        }
    }
}

/// A draft's pieces besides its words, borrowed where they live (the composer's own for the
/// shown draft, [`Parked`] for the rest): a keystroke builds no copy of them.
#[derive(Default)]
pub struct Parts<'a> {
    pub pills: Vec<(usize, usize, &'a str)>,
    pub caret: Option<usize>,
    pub files: PartsFiles<'a>,
    pub paths: &'a [PathAttachment],
    pub context: &'a [ContextFile],
    pub quotes: Vec<&'a PromptComment>,
}

impl<'a> Parts<'a> {
    pub fn of(p: &'a Parked) -> Parts<'a> {
        Parts {
            pills: p.pills.iter().map(|(r, id)| (r.start, r.end, id.as_str())).collect(),
            caret: p.caret,
            files: PartsFiles::Parked(&p.files),
            paths: &p.paths,
            context: &p.context,
            quotes: p.quotes.iter().collect(),
        }
    }

    /// Anything to keep beside `text`: pills only mean something with words.
    /// Volatile `caret` is excluded from persisted draft documents so arrow-key and click
    /// moves never append to the mmap draft journal or wake FTS5; in-memory `Parked::caret`
    /// and `Restore::edits` still preserve caret position across tab switches.
    pub fn any(&self, text: &str) -> bool {
        !self.files.is_empty()
            || !self.paths.is_empty()
            || !self.context.is_empty()
            || !self.quotes.is_empty()
            || (!text.trim().is_empty() && !self.pills.is_empty())
    }
}

#[derive(serde::Serialize)]
struct ShellDoc<'a> {
    text: &'a str,
    mode: &'static str,
}

#[derive(serde::Serialize)]
struct ContextDoc<'a> {
    path: &'a str,
    start: u32,
    end: u32,
}

#[derive(serde::Serialize)]
struct BlobRef<'a> {
    id: &'a str,
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum FileDoc<'a> {
    Media { name: &'a str, mime: &'a str, media: &'a str },
    Blob { name: &'a str, mime: &'a str, size: usize, blob: BlobRef<'a> },
}

/// The document as it's written, keys in this order, empty ones left out.
#[derive(serde::Serialize)]
struct Doc<'a> {
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<&'static str>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pills: &'a [(usize, usize, &'a str)],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    paths: &'a [PathAttachment],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    context: Vec<ContextDoc<'a>>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    quotes: &'a [&'a PromptComment],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files: Vec<FileDoc<'a>>,
}

fn push_loaded_file<'a>(
    out: &mut Vec<FileDoc<'a>>,
    f: &'a Attachment,
    confirmed: Option<&'a str>,
    blobs: &'a Blobs,
) {
    match (&f.media, confirmed.or_else(|| blobs.id(&f.bytes))) {
        (Some(media), _) => out.push(FileDoc::Media { name: &f.name, mime: &f.mime, media }),
        // Its size, for what a kept closed window holds (`windows::reopen`).
        (None, Some(id)) => out.push(FileDoc::Blob {
            name: &f.name,
            mime: &f.mime,
            size: f.bytes.len(),
            blob: BlobRef { id },
        }),
        // Its bytes are still being stored: it joins the document once they are.
        (None, None) => {}
    }
}

/// The document for a draft: `None` when there's nothing to keep.
pub fn encode(
    text: &str,
    shell: bool,
    parts: Option<Parts<'_>>,
    blobs: &Blobs,
    pending: Option<&[BlobStub]>,
    unhydrated: Option<&[BlobStub]>,
) -> Option<String> {
    let rich = parts.filter(|p| p.any(text));
    let has_stubs = !pending.is_none_or(<[_]>::is_empty) || !unhydrated.is_none_or(<[_]>::is_empty);
    if rich.is_none() && !has_stubs {
        return match (shell, text.trim().is_empty()) {
            (true, _) => serde_json::to_string(&ShellDoc { text, mode: "shell" }).ok(),
            (false, true) => None,
            (false, false) => serde_json::to_string(text).ok(),
        };
    }
    let p = rich.unwrap_or_default();
    let mut files: Vec<FileDoc<'_>> = Vec::new();
    match p.files {
        PartsFiles::Loaded(list) => {
            for f in list {
                push_loaded_file(&mut files, f, None, blobs);
            }
        }
        PartsFiles::Parked(list) => {
            for pf in list {
                match pf {
                    ParkedFile::Loaded { attachment, confirmed_blob_id } => {
                        push_loaded_file(&mut files, attachment, confirmed_blob_id.as_deref(), blobs);
                    }
                    ParkedFile::Dehydrated(d) => files.push(FileDoc::Blob {
                        name: &d.name,
                        mime: &d.mime,
                        size: d.size,
                        blob: BlobRef { id: &d.blob_id },
                    }),
                }
            }
        }
    }
    let mut stubs: Vec<&BlobStub> = pending
        .into_iter()
        .flatten()
        .chain(unhydrated.into_iter().flatten())
        .collect();
    stubs.sort_by_key(|s| s.slot);
    for stub in stubs {
        let d = &stub.meta;
        let idx = stub.slot.min(files.len());
        files.insert(
            idx,
            FileDoc::Blob {
                name: &d.name,
                mime: &d.mime,
                size: d.size,
                blob: BlobRef { id: &d.blob_id },
            },
        );
    }
    let doc = Doc {
        text,
        mode: shell.then_some("shell"),
        pills: &p.pills,
        paths: p.paths,
        context: p
            .context
            .iter()
            .map(|c| ContextDoc { path: &c.path, start: c.start, end: c.end })
            .collect(),
        quotes: &p.quotes,
        files,
    };
    serde_json::to_string(&doc).ok()
}

/// A stored draft: its words, shell mode, and the rest (including durable dehydrated blob stubs
/// in their original attachment order).
pub struct Decoded {
    pub text: String,
    pub shell: bool,
    pub parked: Parked,
}

pub fn decode(d: &Value) -> Decoded {
    let text = d.as_str().or(d["text"].as_str()).unwrap_or_default().to_owned();
    let pills = d["pills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p[0].as_u64()? as usize..p[1].as_u64()? as usize, p[2].as_str()?.to_owned())))
        .filter(|(r, _): &(Range<usize>, String)| r.start < r.end)
        .collect();
    let context = d["context"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some(ContextFile {
                path: c["path"].as_str()?.to_owned(),
                start: c["start"].as_u64()? as u32,
                end: c["end"].as_u64()? as u32,
            })
        })
        .collect();
    let mut files = Vec::new();
    if let Some(entries) = d["files"].as_array() {
        for f in entries {
            if let (Some(id), Some(mime), Some(name)) =
                (f["blob"]["id"].as_str(), f["mime"].as_str(), f["name"].as_str())
            {
                files.push(ParkedFile::Dehydrated(DehydratedFile {
                    name: name.to_owned(),
                    mime: mime.to_owned(),
                    size: f["size"].as_u64().unwrap_or(0) as usize,
                    blob_id: id.to_owned(),
                }));
            } else if let (Some(mime), Some(name), Some(media)) =
                (f["mime"].as_str(), f["name"].as_str(), f["media"].as_str())
            {
                files.push(ParkedFile::loaded(Attachment {
                    mime: mime.to_owned(),
                    name: name.to_owned(),
                    bytes: Arc::from(&[][..]),
                    media: Some(media.to_owned()),
                }));
            }
        }
    }
    let parked = Parked {
        pills,
        caret: d["caret"].as_u64().map(|c| c as usize),
        files,
        paths: Vec::<PathAttachment>::deserialize(&d["paths"]).unwrap_or_default(),
        context,
        quotes: Vec::<PromptComment>::deserialize(&d["quotes"]).unwrap_or_default(),
    };
    Decoded { text, shell: d["mode"].as_str() == Some("shell"), parked }
}

fn dispatch_blob_reads(
    host: &mut dyn RestoreHost,
    key: &str,
    files: Vec<(usize, DehydratedFile)>,
    retried: bool,
) {
    if files.is_empty() {
        return;
    }
    let (arrived, has_arrived) = {
        let blobs = &mut host.restore_mut().blobs;
        blobs.promoted.remove(key);
        blobs.pending.entry(key.to_owned()).or_default().extend(
            files.iter().map(|(slot, meta)| BlobStub {
                slot: *slot,
                meta: meta.clone(),
                kind: UnhydratedKind::ReadMiss { retried },
            }),
        );
        blobs.revision += 1;
        (blobs.arrived.clone(), blobs.has_arrived.clone())
    };
    let wake = host.waker();
    let key = key.to_owned();
    host.with_storage(Box::new(move |s| {
        for (slot, meta) in files {
            let (arrived, has_arrived, wake, draft) =
                (arrived.clone(), has_arrived.clone(), wake.clone(), key.clone());
            let id = meta.blob_id.clone();
            s.documents().get_blob(
                &id,
                Box::new(move |bytes| {
                    arrived
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(Arrival::Read { draft, slot, meta, retried, bytes });
                    has_arrived.store(true, Ordering::Release);
                    if let Some(w) = wake {
                        w();
                    }
                }),
            );
        }
    }));
}

/// Starts async SQLite blob reads for `files` at their original attachment slots.
pub fn hydrate_draft_files(host: &mut dyn RestoreHost, key: &str, files: Vec<(usize, DehydratedFile)>) {
    dispatch_blob_reads(host, key, files, false);
}

/// Re-queues any non-retried retained `unhydrated` stubs for `key` into `pending` (used on Send
/// to retry transient read misses once, or on leaving a queue edit to hydrate deferred stubs).
/// Returns `true` when at least one blob read was queued.
pub fn retry_unhydrated_draft_files(
    host: &mut dyn RestoreHost,
    key: &str,
    mark_retried: bool,
) -> bool {
    if !host.restore().blobs.has_retryable_unhydrated(key) {
        return false;
    }
    let files = host.restore_mut().blobs.take_retryable_unhydrated(key);
    if files.is_empty() {
        return false;
    }
    dispatch_blob_reads(host, key, files, mark_retried);
    true
}

fn park_dehydrated_at(host: &mut dyn RestoreHost, draft: String, slot: usize, meta: DehydratedFile) {
    let r = host.restore_mut();
    let files = &mut r.parked.entry(draft).or_default().files;
    let idx = slot.min(files.len());
    files.insert(idx, ParkedFile::Dehydrated(meta));
    r.note_parked_drafts_changed();
}

/// Every poll: drafts' new files go to be stored (and hashed) off the UI thread, and what the
/// storage thread answered lands. True when a draft on screen changed.
pub fn poll_draft_files(host: &mut dyn RestoreHost) -> bool {
    let mut fresh: Vec<Arc<[u8]>> = Vec::new();
    {
        let r = host.restore();
        let mut push = |f: &Attachment| {
            if f.media.is_none() && !f.bytes.is_empty() && r.blobs.id(&f.bytes).is_none()
                && !r.blobs.asked.contains(&address(&f.bytes)) { fresh.push(Arc::clone(&f.bytes)); }
        };
        for f in host.attach_files() { push(f); }
        for f in r.parked.values().flat_map(|p| p.files.iter().filter_map(ParkedFile::as_loaded)) { push(f); }
        crate::parked::all_parked_inlines(host.window_id(), push);
    }
    if !fresh.is_empty() {
        let wake = host.waker();
        for bytes in fresh {
            let (arrived, has_arrived) = {
                let blobs = &mut host.restore_mut().blobs;
                if blobs.asked.insert(address(&bytes)) { blobs.revision += 1; }
                (blobs.arrived.clone(), blobs.has_arrived.clone())
            };
            let wake = wake.clone();
            host.with_storage(Box::new(move |s| {
                let (at, weak) = (address(&bytes), Arc::downgrade(&bytes));
                let id = s.documents().put_blob(bytes);
                arrived
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(Arrival::Stored { at, bytes: weak, id });
                has_arrived.store(true, Ordering::Release);
                if let Some(w) = wake {
                    w();
                }
            }));
        }
    }
    // Automatically re-hydrate stubs deferred while a queued-prompt edit owned the composer
    // once the edit ends (confirm, cancel, Escape, server-delivered, or leave_edit).
    let r = host.restore();
    let shown_key = r.blobs.has_deferred_queue_edit().then_some(r.shown.as_deref()).flatten()
        .filter(|&k| r.blobs.has_deferred_queue_edit_for(k) && host.active_queue_edit_stash(k).is_none()).map(str::to_owned);
    if let Some(shown_key) = shown_key {
        let deferred = host.restore_mut().blobs.take_deferred_queue_edit(&shown_key);
        dispatch_blob_reads(host, &shown_key, deferred, false);
    }
    if !host.restore().blobs.has_arrived() || !host.restore().blobs.has_arrived.swap(false, Ordering::AcqRel) {
        return false;
    }
    let arrived = std::mem::take(
        &mut *host.restore().blobs.arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    if arrived.is_empty() {
        return false;
    }
    let mut shown = false;
    for a in arrived {
        host.restore_mut().blobs.revision += 1;
        match a {
            Arrival::Stored { at, bytes, id } => {
                let blobs = &mut host.restore_mut().blobs;
                blobs.asked.remove(&at);
                // Speculative `put_blob` enqueue is NOT confirmed durable on disk (`confirmed = false`).
                blobs.insert_id(at, bytes, id, false);
            }
            Arrival::Read { mut draft, slot, mut meta, retried, bytes } => {
                let still_pending = {
                    let blobs = &mut host.restore_mut().blobs;
                    if let Some(mapped) = blobs.promoted.get(&draft).cloned() { draft = mapped; }
                    let matched = if let Some(list) = blobs.pending.get_mut(&draft)
                        && let Some(pos) = list.iter().position(|e| e.slot == slot && e.meta == meta)
                    {
                        list.remove(pos);
                        if list.is_empty() { blobs.pending.remove(&draft); }
                        true
                    } else { false };
                    if !blobs.promoted.is_empty() { blobs.promoted.retain(|_, v| blobs.pending.contains_key(v.as_str())); }
                    matched
                };
                if !still_pending {
                    continue;
                }
                let holds = crate::parked::composer_holds(host, &draft);
                let queue_editing = holds && host.active_queue_edit_stash(&draft).is_some();
                match bytes {
                    Some(b) if holds && !queue_editing => {
                        let earlier = host.restore().blobs.count_earlier_stubs(&draft, slot);
                        let insert_at = slot.saturating_sub(earlier);
                        let file = Attachment {
                            mime: meta.mime,
                            name: meta.name,
                            bytes: Arc::from(b),
                            media: None,
                        };
                        // Confirmed durable on SQLite disk (`confirmed = true`).
                        host.restore_mut().blobs.insert_id(
                            address(&file.bytes),
                            Arc::downgrade(&file.bytes),
                            meta.blob_id,
                            true,
                        );
                        host.insert_attach_file_at(insert_at, file);
                        shown = true;
                    }
                    Some(b) if holds => {
                        // A queued prompt edit owns the composer right now: never attach a draft's
                        // hydrating blob to the queued prompt; hold as unhydrated until edit ends.
                        if meta.size == 0 {
                            meta.size = b.len();
                        }
                        host.restore_mut().blobs.unhydrated.entry(draft).or_default().push(BlobStub {
                            slot,
                            meta,
                            kind: UnhydratedKind::DeferredForQueueEdit,
                        });
                    }
                    Some(b) => {
                        // User switched away while reading: keep dehydrated at original slot.
                        if meta.size == 0 {
                            meta.size = b.len();
                        }
                        park_dehydrated_at(host, draft, slot, meta);
                    }
                    None => {
                        // Never drop durable attachment metadata on a read miss/failure: preserve
                        // the stub so saves keep `{ blob: { id } }` intact and future opens/sends retry.
                        if holds {
                            host.restore_mut().blobs.unhydrated.entry(draft).or_default().push(BlobStub {
                                slot,
                                meta,
                                kind: UnhydratedKind::ReadMiss { retried },
                            });
                        } else {
                            park_dehydrated_at(host, draft, slot, meta);
                        }
                    }
                }
            }
        }
    }
    shown
}
