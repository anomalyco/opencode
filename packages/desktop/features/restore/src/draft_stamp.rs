//! Canonical 128-bit draft stamp over active and parked composer drafts, matching
//! `draft_doc::encode` so route switches and unrelated `RESTORE` bumps skip `sync_all_drafts`.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use opencode_kit::client::PathAttachment;
use opencode_kit::model::{Attachment, PromptComment};
use opencode_kit::servers::{ServerKey, TabKey};
use opencode_runtime::composer_mode::Mode;
use serde_json::Value;

use crate::{ContextFile, Parked, RestoreHost, RestoreRoute, draft_doc};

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
    serde_json::to_writer(HashWriter(h), v).ok()
}

fn hash_draft_tab_key(
    host: &dyn RestoreHost,
    key: &str,
    route: &mut Option<RestoreRoute>,
    server: &mut Option<ServerKey>,
    h: &mut impl Hasher,
) {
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
    let r = route.get_or_insert_with(|| host.route());
    let srv = match r {
        RestoreRoute::Session { server: s, id } if id == key => s,
        _ => server.get_or_insert_with(|| host.current_server()),
    };
    (1u8, srv, key).hash(h);
}

struct DraftEntry<'a, P, Q> {
    key: &'a str,
    text: &'a str,
    shell: bool,
    has_rich: bool,
    caret: Option<usize>,
    pills: P,
    files: &'a [Attachment],
    paths: &'a [PathAttachment],
    context: &'a [ContextFile],
    quotes: Q,
    blobs: &'a draft_doc::Blobs,
    pending: Option<&'a Vec<Value>>,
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
    /// the composer (`shown`) or parked. Returns `None` on a `serde_json` write error to force a
    /// full `sync_all_drafts` fallback.
    fn push<'a, 'p, 'q, P, Q>(&mut self, host: &dyn RestoreHost, entry: DraftEntry<'a, P, Q>) -> Option<()>
    where
        P: Iterator<Item = (Range<usize>, &'p str)>,
        Q: Iterator<Item = &'q PromptComment>,
    {
        let pending_slice = entry.pending.map_or(&[][..], Vec::as_slice);
        let has_pending = !pending_slice.is_empty();
        if !entry.has_rich && !has_pending && !entry.shell && entry.text.trim().is_empty() {
            return Some(());
        }
        let mut eh = DefaultHasher::new();
        hash_draft_tab_key(host, entry.key, &mut self.route, &mut self.server, &mut eh);
        entry.text.hash(&mut eh);
        entry.shell.hash(&mut eh);
        let rich_or_pending = entry.has_rich || has_pending;
        rich_or_pending.hash(&mut eh);
        if rich_or_pending {
            if entry.has_rich {
                entry.caret.filter(|&c| c != entry.text.len()).hash(&mut eh);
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
                let mut file_count = 0usize;
                for f in entry.files {
                    let Attachment { mime, name, bytes, media } = f;
                    match (media, entry.blobs.id(bytes)) {
                        (Some(media), _) => {
                            file_count += 1;
                            (1u8, name, mime, media).hash(&mut eh);
                        }
                        (None, Some(id)) => {
                            file_count += 1;
                            (2u8, name, mime, bytes.len(), id).hash(&mut eh);
                        }
                        (None, None) => {}
                    }
                }
                file_count.hash(&mut eh);
            } else {
                // Matches `draft_doc::encode`'s `rich.unwrap_or_default()` when only pending blobs exist.
                (Option::<usize>::None, 0usize, 0usize, 0usize, 0usize, 0usize).hash(&mut eh);
            }
            pending_slice.len().hash(&mut eh);
            for v in pending_slice {
                hash_json(v, &mut eh)?;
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
        let mut out = DefaultHasher::new();
        (self.count, self.sum_a, self.sum_b, self.xor_a, self.xor_b).hash(&mut out);
        let lo = out.finish();
        1u8.hash(&mut out);
        let hi = out.finish();
        (lo, hi)
    }
}

/// Deterministic 128-bit stamp over every input to [`drafts_now`] (`r.drafts`, `r.parked`,
/// `r.blobs` pending + resolved ids, `parked_composer_modes`, active composer/`shown`, and each
/// non-empty draft's resolved [`draft_tab_key`]). Canonical across park/unpark swaps so route
/// switches and unrelated `RESTORE` bumps skip `sync_all_drafts` without missing any change.
pub(crate) fn drafts_stamp(host: &dyn RestoreHost) -> Option<(u64, u64)> {
    let r = host.restore();
    let shown = r.shown.as_deref();
    let parked_modes = host.parked_composer_modes();
    let is_parked_shell = |k: &str| {
        parked_modes.iter().rev().find(|(mk, _)| mk.as_str() == k).is_some_and(|(_, m)| *m == Mode::Shell)
    };
    let mut acc = DraftStampAcc::new();
    let mut push_parked = |k: &str, text: &str| -> Option<()> {
        let (has_rich, caret, pills, files, paths, context, quotes) = match r.parked.get(k) {
            Some(Parked { pills, caret, files, paths, context, quotes }) => {
                let rich = !files.is_empty()
                    || !paths.is_empty()
                    || !context.is_empty()
                    || !quotes.is_empty()
                    || (!text.trim().is_empty()
                        && (!pills.is_empty() || caret.is_some_and(|c| c != text.len())));
                (rich, *caret, pills.as_slice(), files.as_slice(), paths.as_slice(), context.as_slice(), quotes.as_slice())
            }
            None => (false, None, &[][..], &[][..], &[][..], &[][..], &[][..]),
        };
        acc.push(
            host,
            DraftEntry {
                key: k,
                text,
                shell: is_parked_shell(k),
                has_rich,
                caret,
                pills: pills.iter().map(|(range, id)| (range.clone(), id.as_str())),
                files,
                paths,
                context,
                quotes: quotes.iter(),
                blobs: &r.blobs,
                pending: r.blobs.pending_for(k),
            },
        )
    };
    for (k, text) in &r.drafts {
        if shown != Some(k.as_str()) {
            push_parked(k, text)?;
        }
    }
    for k in r.parked.keys() {
        if shown != Some(k.as_str()) && !r.drafts.contains_key(k) {
            push_parked(k, "")?;
        }
    }
    for k in r.blobs_pending() {
        if shown != Some(k.as_str()) && !r.drafts.contains_key(k) && !r.parked.contains_key(k) {
            push_parked(k, "")?;
        }
    }
    for (i, (k, _)) in parked_modes.iter().enumerate() {
        if shown != Some(k.as_str())
            && !r.drafts.contains_key(k)
            && !r.parked.contains_key(k)
            && r.blobs.pending_for(k).is_none()
            && !parked_modes[..i].iter().any(|(pk, _)| pk == k)
        {
            push_parked(k, "")?;
        }
    }
    if let Some(k) = shown {
        if let Some((stash, context, mode)) = host.active_queue_edit_stash(k) {
            let text = stash.entry.text.as_str();
            let shell = mode == Mode::Shell;
            let caret = stash.caret.min(text.len());
            let has_rich = !stash.files.is_empty()
                || !stash.paths.is_empty()
                || !context.is_empty()
                || !stash.quotes.is_empty()
                || (!text.trim().is_empty() && (!stash.entry.pills.is_empty() || caret != text.len()));
            acc.push(
                host,
                DraftEntry {
                    key: k,
                    text,
                    shell,
                    has_rich,
                    caret: Some(caret),
                    pills: stash.entry.pills.iter().map(|(r, id)| (r.clone(), id.as_str())),
                    files: &stash.files,
                    paths: &stash.paths,
                    context: &context,
                    quotes: stash.quotes.iter(),
                    blobs: &r.blobs,
                    pending: r.blobs.pending_for(k),
                },
            )?;
        } else {
            let composer = host.composer();
            let text = composer.text.as_str();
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
                || (!text.trim().is_empty() && (composer.pills().next().is_some() || caret != text.len()));
            let quotes = if has_quotes { host.quote_comments() } else { Vec::new() };
            acc.push(
                host,
                DraftEntry {
                    key: k,
                    text,
                    shell,
                    has_rich,
                    caret: Some(caret),
                    pills: composer.pills(),
                    files,
                    paths,
                    context,
                    quotes: quotes.into_iter(),
                    blobs: &r.blobs,
                    pending: r.blobs.pending_for(k),
                },
            )?;
        }
    }
    Some(acc.finish())
}
