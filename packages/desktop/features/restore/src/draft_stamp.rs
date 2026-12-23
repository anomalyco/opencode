//! Canonical 128-bit draft stamp over active and parked composer drafts, matching
//! `draft_doc::encode` so route switches, text compression, blob dehydration, and unrelated
//! `RESTORE` bumps skip `sync_all_drafts`.

use std::hash::{Hash, Hasher};
use std::ops::Range;

use opencode_kit::client::PathAttachment;
use opencode_kit::model::{Attachment, PromptComment};
use opencode_kit::servers::{ServerKey, TabKey};
use opencode_runtime::composer_mode::Mode;
use rustc_hash::{FxHashSet, FxHasher};

use crate::draft_doc::{BlobStub, PartsFiles};
use crate::state::DraftText;
use opencode_kit::model::content_hash_bytes;
use crate::{ContextFile, Parked, ParkedFile, RestoreHost, RestoreRoute, draft_doc};

struct HashWriter<'a, H>(&'a mut H);

impl<H: Hasher> std::io::Write for HashWriter<'_, H> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hash_json<T: serde::Serialize + ?Sized>(v: &T, h: &mut impl Hasher) -> Option<()> {
    0u8.hash(h);
    opencode_kit::json::to_writer_dyn(&mut HashWriter(h), v).ok()
}

fn hash_draft_tab_key(
    host: &dyn RestoreHost,
    key: &str,
    explicit_server: Option<&ServerKey>,
    route: &mut Option<RestoreRoute>,
    server: &mut Option<ServerKey>,
    h: &mut impl Hasher,
) {
    if let Some(srv) = explicit_server {
        if key.starts_with("draft_") {
            (0u8, key).hash(h);
        } else {
            (1u8, srv, key).hash(h);
        }
        return;
    }
    if let Some(tab_key) = host.tab_key_by_id(key) {
        match &tab_key {
            TabKey::Draft(id) => (0u8, id).hash(h),
            TabKey::Session { server: s, session_id } => (1u8, s, session_id).hash(h),
        }
        return;
    }
    if key.starts_with("draft_") {
        (0u8, key).hash(h);
        return;
    }
    let r = &*route.get_or_insert_with(|| host.route());
    if let RestoreRoute::Session { server: s, id } = r && id.as_str() == key {
        (1u8, s, key).hash(h);
        return;
    }
    let restore = host.restore();
    if let Some(s) = restore.draft_owner(key) {
        (1u8, s, key).hash(h);
        return;
    }
    if restore.shown.as_deref() == Some(key) && let Some(s) = restore.shown_server() {
        (1u8, s, key).hash(h);
        return;
    }
    let srv = server.get_or_insert_with(|| host.active_server());
    (1u8, srv, key).hash(h);
}

enum FileHash<'a> {
    Media(&'a str, &'a str, &'a str),
    Blob(&'a str, &'a str, usize, &'a str),
}

impl FileHash<'_> {
    fn feed(&self, eh: &mut impl Hasher) {
        match *self {
            Self::Media(name, mime, media) => (1u8, name, mime, media).hash(eh),
            Self::Blob(name, mime, size, id) => (2u8, name, mime, size, id).hash(eh),
        }
    }
}

fn loaded_file_hash<'a>(
    f: &'a Attachment,
    confirmed: Option<&'a str>,
    blobs: &'a draft_doc::Blobs,
) -> Option<FileHash<'a>> {
    match (&f.media, confirmed.or_else(|| blobs.id(&f.bytes))) {
        (Some(media), _) => Some(FileHash::Media(&f.name, &f.mime, media)),
        (None, Some(id)) => Some(FileHash::Blob(&f.name, &f.mime, f.bytes.len(), id)),
        (None, None) => None,
    }
}

struct DraftEntry<'a, 'b, 'p, 'q> {
    key: &'a str,
    explicit_server: Option<&'a ServerKey>,
    text_len: usize,
    text_blank: bool,
    text_hash: u64,
    shell: bool,
    has_rich: bool,
    caret: Option<usize>,
    pills: &'b mut dyn Iterator<Item = (Range<usize>, &'p str)>,
    files: PartsFiles<'a>,
    paths: &'a [PathAttachment],
    context: &'a [ContextFile],
    quotes: &'b mut dyn Iterator<Item = &'q PromptComment>,
    blobs: &'a draft_doc::Blobs,
    pending: Option<&'a [BlobStub]>,
    unhydrated: Option<&'a [BlobStub]>,
}

struct DraftStampAcc {
    count: usize,
    sum_a: u64,
    sum_b: u64,
    xor_a: u64,
    xor_b: u64,
    route: Option<RestoreRoute>,
    server: Option<ServerKey>,
}

impl DraftStampAcc {
    fn new() -> Self {
        Self { count: 0, sum_a: 0, sum_b: 0, xor_a: 0, xor_b: 0, route: None, server: None }
    }

    /// Feeds one canonical draft entry matching `draft_doc::encode` identically whether live in
    /// the composer (`shown`), parked uncompressed, parked zstd-compressed, parked dehydrated,
    /// or hydrating. Returns `None` on a `serde_json` write error to force a full `sync_all_drafts`.
    #[inline(never)]
    fn push(&mut self, host: &dyn RestoreHost, entry: DraftEntry<'_, '_, '_, '_>) -> Option<()> {
        let pending_slice = entry.pending.unwrap_or(&[]);
        let unhydrated_slice = entry.unhydrated.unwrap_or(&[]);
        let has_stubs = !pending_slice.is_empty() || !unhydrated_slice.is_empty();
        if !entry.has_rich && !has_stubs && !entry.shell && entry.text_blank {
            return Some(());
        }
        let mut eh = FxHasher::default();
        hash_draft_tab_key(host, entry.key, entry.explicit_server, &mut self.route, &mut self.server, &mut eh);
        (entry.text_len, entry.text_hash).hash(&mut eh);
        entry.shell.hash(&mut eh);
        let rich_or_stubs = entry.has_rich || has_stubs;
        rich_or_stubs.hash(&mut eh);
        if rich_or_stubs {
            if entry.has_rich {
                entry.caret.filter(|&c| c != entry.text_len).hash(&mut eh);
                let mut pill_count = 0usize;
                for (r, id) in entry.pills {
                    pill_count += 1;
                    (r.start, r.end, id).hash(&mut eh);
                }
                pill_count.hash(&mut eh);
                entry.paths.len().hash(&mut eh);
                for p in entry.paths {
                    hash_json(p, &mut eh)?;
                }
                entry.context.len().hash(&mut eh);
                for c in entry.context {
                    let ContextFile { path, start, end } = c;
                    (path, start, end).hash(&mut eh);
                }
                let mut quote_count = 0usize;
                for q in entry.quotes {
                    quote_count += 1;
                    hash_json(q, &mut eh)?;
                }
                quote_count.hash(&mut eh);
                if !has_stubs {
                    let mut file_count = 0usize;
                    match entry.files {
                        PartsFiles::Loaded(list) => {
                            for f in list {
                                if let Some(fh) = loaded_file_hash(f, None, entry.blobs) {
                                    file_count += 1;
                                    fh.feed(&mut eh);
                                }
                            }
                        }
                        PartsFiles::Parked(list) => {
                            for pf in list {
                                match pf {
                                    ParkedFile::Loaded { attachment, confirmed_blob_id } => {
                                        if let Some(fh) =
                                            loaded_file_hash(attachment, confirmed_blob_id.as_deref(), entry.blobs)
                                        {
                                            file_count += 1;
                                            fh.feed(&mut eh);
                                        }
                                    }
                                    ParkedFile::Dehydrated(d) => {
                                        file_count += 1;
                                        FileHash::Blob(&d.name, &d.mime, d.size, &d.blob_id).feed(&mut eh);
                                    }
                                }
                            }
                        }
                    }
                    file_count.hash(&mut eh);
                } else {
                    let mut ordered: Vec<FileHash<'_>> = Vec::new();
                    match entry.files {
                        PartsFiles::Loaded(list) => {
                            ordered.extend(list.iter().filter_map(|f| loaded_file_hash(f, None, entry.blobs)));
                        }
                        PartsFiles::Parked(list) => {
                            for pf in list {
                                match pf {
                                    ParkedFile::Loaded { attachment, confirmed_blob_id } => {
                                        if let Some(fh) =
                                            loaded_file_hash(attachment, confirmed_blob_id.as_deref(), entry.blobs)
                                        {
                                            ordered.push(fh);
                                        }
                                    }
                                    ParkedFile::Dehydrated(d) => {
                                        ordered.push(FileHash::Blob(&d.name, &d.mime, d.size, &d.blob_id));
                                    }
                                }
                            }
                        }
                    }
                    let mut stubs: Vec<&BlobStub> = pending_slice.iter().chain(unhydrated_slice).collect();
                    stubs.sort_by_key(|s| s.slot);
                    for stub in stubs {
                        let d = &stub.meta;
                        let idx = stub.slot.min(ordered.len());
                        ordered.insert(idx, FileHash::Blob(&d.name, &d.mime, d.size, &d.blob_id));
                    }
                    for fh in &ordered {
                        fh.feed(&mut eh);
                    }
                    ordered.len().hash(&mut eh);
                }
            } else {
                // Matches `draft_doc::encode`'s `rich.unwrap_or_default()` when only stubs exist.
                (Option::<usize>::None, 0usize, 0usize, 0usize, 0usize).hash(&mut eh);
                let mut stubs: Vec<&BlobStub> = pending_slice.iter().chain(unhydrated_slice).collect();
                stubs.sort_by_key(|s| s.slot);
                for stub in &stubs {
                    let d = &stub.meta;
                    FileHash::Blob(&d.name, &d.mime, d.size, &d.blob_id).feed(&mut eh);
                }
                stubs.len().hash(&mut eh);
            }
        }
        let a = eh.finish();
        1u8.hash(&mut eh);
        let b = eh.finish();
        self.count += 1;
        self.sum_a = self.sum_a.wrapping_add(a);
        self.sum_b = self.sum_b.wrapping_add(b);
        self.xor_a ^= a;
        self.xor_b ^= b;
        Some(())
    }

    fn finish(self) -> (u64, u64) {
        let mut out = FxHasher::default();
        (self.count, self.sum_a, self.sum_b, self.xor_a, self.xor_b).hash(&mut out);
        let lo = out.finish();
        1u8.hash(&mut out);
        let hi = out.finish();
        (lo, hi)
    }
}

/// Deterministic 128-bit stamp over every input to [`drafts_now`] (`r.drafts`, `r.parked`,
/// `r.blobs` pending + unhydrated + resolved ids, `parked_composer_modes`, active composer/`shown`,
/// and each non-empty draft's resolved [`draft_tab_key`]). Canonical across park/unpark, text
/// compression, and in-place blob dehydrate/hydrate transitions so maintenance trims skip
/// `sync_all_drafts` without decompressing parked drafts or missing any change.
pub(crate) fn drafts_stamp(host: &dyn RestoreHost) -> Option<(u64, u64)> {
    let r = host.restore();
    let shown = r.shown.as_deref();
    let parked_modes = host.parked_composer_modes();
    let is_parked_shell = |k: &str| {
        parked_modes.iter().rev().find(|(mk, _)| mk.as_str() == k).is_some_and(|(_, m)| *m == Mode::Shell)
    };
    let mut acc = DraftStampAcc::new();
    let empty_hash = content_hash_bytes(&[]);
    let active_server = host.active_server();
    let staged_keys = crate::parked::parked_attachment_keys(host.window_id());
    let staged_ids: FxHashSet<&str> = staged_keys.iter().map(|(_, k)| k.as_str()).collect();
    let mut covered: FxHashSet<(ServerKey, String)> = FxHashSet::default();
    let mut push_parked = |k: &str, draft: Option<&DraftText>| -> Option<()> {
        let (text_len, text_blank, text_hash) =
            draft.map_or((0, true, empty_hash), |d| (d.len(), d.is_blank(), d.content_hash()));
        let owner = crate::parked::owner_server_for_draft(host, k);
        let has_staged = staged_ids.contains(k);
        if has_staged {
            covered.insert((owner.clone(), k.to_owned()));
        }
        let merged = has_staged.then(|| crate::parked::merged_inactive_parked(host, &owner, k)).flatten();
        let (has_rich, caret, pills, files, paths, context, quotes) = match merged.as_ref().or_else(|| r.parked.get(k)) {
            Some(Parked { pills, caret, files, paths, context, quotes }) => {
                let rich = !files.is_empty()
                    || !paths.is_empty()
                    || !context.is_empty()
                    || !quotes.is_empty()
                    || (!text_blank
                        && (!pills.is_empty() || caret.is_some_and(|c| c != text_len)));
                (
                    rich,
                    *caret,
                    pills.as_slice(),
                    PartsFiles::Parked(files.as_slice()),
                    paths.as_slice(),
                    context.as_slice(),
                    quotes.as_slice(),
                )
            }
            None => (false, None, &[][..], PartsFiles::Loaded(&[]), &[][..], &[][..], &[][..]),
        };
        acc.push(
            host,
            DraftEntry {
                key: k,
                explicit_server: Some(&owner),
                text_len,
                text_blank,
                text_hash,
                shell: is_parked_shell(k),
                has_rich,
                caret,
                pills: &mut pills.iter().map(|(range, id)| (range.clone(), id.as_str())),
                files,
                paths,
                context,
                quotes: &mut quotes.iter(),
                blobs: &r.blobs,
                pending: r.blobs.pending_for(k),
                unhydrated: r.blobs.unhydrated_for(k),
            },
        )
    };
    for (k, text) in &r.drafts {
        if shown != Some(k.as_str()) {
            push_parked(k, Some(text))?;
        }
    }
    for k in r.parked.keys() {
        if shown != Some(k.as_str()) && !r.drafts.contains_key(k) {
            push_parked(k, None)?;
        }
    }
    let mut seen_blob_keys: FxHashSet<&str> = FxHashSet::default();
    for k in r.blobs_pending() {
        if shown != Some(k.as_str())
            && !r.drafts.contains_key(k)
            && !r.parked.contains_key(k)
            && seen_blob_keys.insert(k.as_str())
        {
            push_parked(k, None)?;
        }
    }
    for (i, (k, _)) in parked_modes.iter().enumerate() {
        if shown != Some(k.as_str())
            && !r.drafts.contains_key(k)
            && !r.parked.contains_key(k)
            && !r.blobs.has_any_for(k)
            && !parked_modes[..i].iter().any(|(pk, _)| pk == k)
        {
            push_parked(k, None)?;
        }
    }
    for pair in &staged_keys {
        if (shown == Some(pair.1.as_str()) && pair.0 == active_server) || covered.contains(pair) {
            continue;
        }
        let (srv, k) = pair;
        let Some(Parked { pills, caret, files, paths, context, quotes }) =
            crate::parked::parked_attachments_only(host.window_id(), srv, k)
        else {
            continue;
        };
        let rich = !files.is_empty() || !paths.is_empty() || !context.is_empty() || !quotes.is_empty();
        acc.push(
            host,
            DraftEntry {
                key: k,
                explicit_server: Some(srv),
                text_len: 0,
                text_blank: true,
                text_hash: empty_hash,
                shell: false,
                has_rich: rich,
                caret,
                pills: &mut pills.iter().map(|(range, id)| (range.clone(), id.as_str())),
                files: PartsFiles::Parked(files.as_slice()),
                paths: paths.as_slice(),
                context: context.as_slice(),
                quotes: &mut quotes.iter(),
                blobs: &r.blobs,
                pending: None,
                unhydrated: None,
            },
        )?;
    }
    if let Some(k) = shown {
        if let Some((stash, context, mode)) = host.active_queue_edit_stash(k) {
            let text = stash.entry.text.as_str();
            let text_blank = text.trim().is_empty();
            let shell = mode == Mode::Shell;
            let caret = stash.caret.min(text.len());
            let has_rich = !stash.files.is_empty()
                || !stash.paths.is_empty()
                || !context.is_empty()
                || !stash.quotes.is_empty()
                || (!text_blank && (!stash.entry.pills.is_empty() || caret != text.len()));
            acc.push(
                host,
                DraftEntry {
                    key: k,
                    explicit_server: Some(&active_server),
                    text_len: text.len(),
                    text_blank,
                    text_hash: content_hash_bytes(text.as_bytes()),
                    shell,
                    has_rich,
                    caret: Some(caret),
                    pills: &mut stash.entry.pills.iter().map(|(r, id)| (r.clone(), id.as_str())),
                    files: PartsFiles::Loaded(&stash.files),
                    paths: &stash.paths,
                    context: &context,
                    quotes: &mut stash.quotes.iter(),
                    blobs: &r.blobs,
                    pending: r.blobs.pending_for(k),
                    unhydrated: r.blobs.unhydrated_for(k),
                },
            )?;
        } else {
            let composer = host.composer();
            let text = composer.text.as_str();
            let text_blank = text.trim().is_empty();
            let shell = host.composer_mode() == Mode::Shell;
            let caret = composer.range().1.min(text.len());
            let files = host.attach_files();
            let paths = host.attach_paths();
            let context = host.attach_context();
            let has_quotes = host.quote_any();
            let has_rich = !files.is_empty()
                || !paths.is_empty()
                || !context.is_empty()
                || has_quotes
                || (!text_blank && (composer.pills().next().is_some() || caret != text.len()));
            let quotes = if has_quotes { host.quote_comments() } else { Vec::new() };
            acc.push(
                host,
                DraftEntry {
                    key: k,
                    explicit_server: Some(&active_server),
                    text_len: text.len(),
                    text_blank,
                    text_hash: content_hash_bytes(text.as_bytes()),
                    shell,
                    has_rich,
                    caret: Some(caret),
                    pills: &mut composer.pills(),
                    files: PartsFiles::Loaded(files),
                    paths,
                    context,
                    quotes: &mut quotes.into_iter(),
                    blobs: &r.blobs,
                    pending: r.blobs.pending_for(k),
                    unhydrated: r.blobs.unhydrated_for(k),
                },
            )?;
        }
    }
    Some(acc.finish())
}
