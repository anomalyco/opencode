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
//! A restored draft's files read their bytes back on the storage thread and land in the draft
//! (shown or parked) when they arrive; until then their entries are written through unchanged,
//! so nothing a write makes in between drops them.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use opencode_kit::client::PathAttachment;
use opencode_kit::model::{Attachment, PromptComment};
use serde::Deserialize;
use serde_json::Value;

use crate::{ContextFile, Parked, RestoreHost};

/// Which blob holds which attachment's bytes, as far as this run knows.
#[derive(Default)]
pub struct Blobs {
    /// By the bytes' address: their blob id, while those bytes live.
    ids: HashMap<usize, (Weak<[u8]>, String)>,
    /// Bytes sent to be stored and hashed, not yet answered.
    asked: HashSet<usize>,
    /// Answers from the storage thread, for the next poll.
    arrived: Arc<Mutex<Vec<Arrival>>>,
    /// Lock-free flag set after pushing into `arrived` so idle polls skip locking the mutex.
    has_arrived: Arc<AtomicBool>,
    /// Restored files whose bytes are still on their way, by draft key: their entries as stored.
    pending: HashMap<String, Vec<Value>>,
    /// Grows when what the drafts' documents name changes (an id known, a file in).
    pub revision: u64,
}

enum Arrival {
    Stored { at: usize, bytes: Weak<[u8]>, id: String },
    Read { draft: String, entry: Value, file: Option<Attachment> },
}

fn address(bytes: &Arc<[u8]>) -> usize {
    Arc::as_ptr(bytes).cast::<u8>() as usize
}

impl Blobs {
    pub fn id(&self, bytes: &Arc<[u8]>) -> Option<&str> {
        let (weak, id) = self.ids.get(&address(bytes))?;
        weak.upgrade().is_some_and(|b| Arc::ptr_eq(&b, bytes)).then_some(id.as_str())
    }

    /// Draft `key`'s files still on their way from the database, as stored.
    pub fn pending_for(&self, key: &str) -> Option<&Vec<Value>> {
        self.pending.get(key)
    }

    /// Draft keys whose files are still on their way.
    pub fn pending_keys(&self) -> impl Iterator<Item = &String> + '_ {
        self.pending.keys()
    }

    /// Lock-free check whether storage answers are queued (avoids atomic writes on idle frames).
    pub(crate) fn has_arrived(&self) -> bool {
        self.has_arrived.load(Ordering::Acquire)
    }

    fn insert_id(&mut self, at: usize, weak: Weak<[u8]>, id: String) {
        if self.ids.len() >= 64 {
            self.ids.retain(|_, (w, _)| w.strong_count() > 0);
        }
        self.ids.insert(at, (weak, id));
    }
}

/// A draft's pieces besides its words, borrowed where they live (the composer's own for the
/// shown draft, [`Parked`] for the rest): a keystroke builds no copy of them.
#[derive(Default)]
pub struct Parts<'a> {
    pub pills: Vec<(usize, usize, &'a str)>,
    pub caret: Option<usize>,
    pub files: &'a [Attachment],
    pub paths: &'a [PathAttachment],
    pub context: &'a [ContextFile],
    pub quotes: Vec<&'a PromptComment>,
}

impl<'a> Parts<'a> {
    pub fn of(p: &'a Parked) -> Parts<'a> {
        Parts {
            pills: p.pills.iter().map(|(r, id)| (r.start, r.end, id.as_str())).collect(),
            caret: p.caret,
            files: &p.files,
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
    Pending(&'a Value),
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

/// The document for a draft: `None` when there's nothing to keep.
pub fn encode(text: &str, shell: bool, parts: Option<Parts<'_>>, blobs: &Blobs, pending: Option<&Vec<Value>>) -> Option<String> {
    let rich = parts.filter(|p| p.any(text));
    if rich.is_none() && pending.is_none_or(Vec::is_empty) {
        return match (shell, text.trim().is_empty()) {
            (true, _) => serde_json::to_string(&ShellDoc { text, mode: "shell" }).ok(),
            (false, true) => None,
            (false, false) => serde_json::to_string(text).ok(),
        };
    }
    let p = rich.unwrap_or_default();
    let mut files: Vec<FileDoc<'_>> = p
        .files
        .iter()
        .filter_map(|f| match (&f.media, blobs.id(&f.bytes)) {
            (Some(media), _) => Some(FileDoc::Media { name: &f.name, mime: &f.mime, media }),
            // Its size, for what a kept closed window holds (`windows::reopen`).
            (None, Some(id)) => Some(FileDoc::Blob {
                name: &f.name,
                mime: &f.mime,
                size: f.bytes.len(),
                blob: BlobRef { id },
            }),
            // Its bytes are still being stored: it joins the document once they are.
            (None, None) => None,
        })
        .collect();
    files.extend(pending.into_iter().flatten().map(FileDoc::Pending));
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

/// A stored draft: its words, shell mode, the rest, and its files whose bytes are in `blob`.
pub struct Decoded {
    pub text: String,
    pub shell: bool,
    pub parked: Parked,
    pub stored: Vec<Value>,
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
        .filter_map(|c| Some(ContextFile { path: c["path"].as_str()?.to_owned(), start: c["start"].as_u64()? as u32, end: c["end"].as_u64()? as u32 }))
        .collect();
    let mut stored = Vec::new();
    let mut files = Vec::new();
    if let Some(entries) = d["files"].as_array() {
        for f in entries {
            if f["blob"]["id"].is_string() {
                stored.push(f.clone());
            } else if let (Some(mime), Some(name), Some(media)) =
                (f["mime"].as_str(), f["name"].as_str(), f["media"].as_str())
            {
                files.push(Attachment {
                    mime: mime.to_owned(),
                    name: name.to_owned(),
                    bytes: Arc::from(&[][..]),
                    media: Some(media.to_owned()),
                });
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
    Decoded { text, shell: d["mode"].as_str() == Some("shell"), parked, stored }
}

/// Draft `key`'s restored files whose bytes are in `blob`: read on the storage thread, they
/// join the draft at a later poll.
pub(crate) fn read_draft_files(host: &mut dyn RestoreHost, key: &str, stored: Vec<Value>) {
    if stored.is_empty() {
        return;
    }
    let (arrived, has_arrived) = {
        let blobs = &mut host.restore_mut().blobs;
        blobs.pending.insert(key.to_owned(), stored.clone());
        (blobs.arrived.clone(), blobs.has_arrived.clone())
    };
    let wake = host.waker();
    let key = key.to_owned();
    host.with_storage(Box::new(move |s| {
        for entry in stored {
            let (arrived, has_arrived, wake, draft) =
                (arrived.clone(), has_arrived.clone(), wake.clone(), key.clone());
            let id = entry["blob"]["id"].as_str().unwrap_or_default().to_owned();
            s.documents().get_blob(
                &id,
                Box::new(move |bytes| {
                    let file = bytes.and_then(|b| {
                        Some(Attachment {
                            mime: entry["mime"].as_str()?.to_owned(),
                            name: entry["name"].as_str()?.to_owned(),
                            bytes: Arc::from(b),
                            media: None,
                        })
                    });
                    arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(Arrival::Read { draft, entry, file });
                    has_arrived.store(true, Ordering::Release);
                    if let Some(w) = wake {
                        w();
                    }
                }),
            );
        }
    }));
}

/// Every poll: drafts' new files go to be stored (and hashed) off the UI thread, and what the
/// storage thread answered lands. True when a draft on screen changed.
pub fn poll_draft_files(host: &mut dyn RestoreHost) -> bool {
    let fresh: Vec<Arc<[u8]>> = {
        let r = host.restore();
        host.attach_files()
            .iter()
            .chain(r.parked.values().flat_map(|p| &p.files))
            .filter(|f| f.media.is_none() && !f.bytes.is_empty())
            .map(|f| f.bytes.clone())
            .filter(|b| r.blobs.id(b).is_none() && !r.blobs.asked.contains(&address(b)))
            .collect()
    };
    if !fresh.is_empty() {
        let wake = host.waker();
        for bytes in fresh {
            let (arrived, has_arrived) = {
                let blobs = &mut host.restore_mut().blobs;
                blobs.asked.insert(address(&bytes));
                (blobs.arrived.clone(), blobs.has_arrived.clone())
            };
            let wake = wake.clone();
            host.with_storage(Box::new(move |s| {
                let (at, weak) = (address(&bytes), Arc::downgrade(&bytes));
                let id = s.documents().put_blob(bytes);
                arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(Arrival::Stored { at, bytes: weak, id });
                has_arrived.store(true, Ordering::Release);
                if let Some(w) = wake {
                    w();
                }
            }));
        }
    }
    if !host.restore().blobs.has_arrived() || !host.restore().blobs.has_arrived.swap(false, Ordering::AcqRel) {
        return false;
    }
    let arrived = std::mem::take(&mut *host.restore().blobs.arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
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
                blobs.insert_id(at, bytes, id);
            }
            Arrival::Read { draft, entry, file } => {
                {
                    let blobs = &mut host.restore_mut().blobs;
                    if let Some(list) = blobs.pending.get_mut(&draft) {
                        list.retain(|e| *e != entry);
                        if list.is_empty() {
                            blobs.pending.remove(&draft);
                        }
                    }
                }
                let Some(file) = file else { continue };
                let id = entry["blob"]["id"].as_str().unwrap_or_default().to_owned();
                host.restore_mut().blobs.insert_id(address(&file.bytes), Arc::downgrade(&file.bytes), id);
                if crate::parked::composer_holds(host, &draft) {
                    host.push_attach_file(file);
                    shown = true;
                } else {
                    host.restore_mut().parked.entry(draft).or_default().files.push(file);
                }
            }
        }
    }
    shown
}
