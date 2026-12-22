//! Non-blocking [`SyntaxSessionPool`](rune_kit::syntax::SyntaxSessionPool)-backed
//! [`DiffHighlightProvider`] and byte-budgeted `Arc<str>` attached full-text LRU for [`DiffDocState`].

mod sources;

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use rune_kit::diff::{
    DiffHighlightProvider, FileDiff, Line, LineRef, ProvidedHighlights, SharedFileDiffs, Side,
};

pub(crate) use sources::{SharedLines, SourceLru};
use sources::{attach_source, trim_inactive_sources};

use crate::highlight::{
    ChunkQuery, DiffDocGuard, PendingFlag, RefreshOutcome, SessionKey, has_any_diff_job,
    has_job_for, next_content_id, prewarm_diff_chunk, queue_has_capacity, remove_diff_doc,
    remove_if_content, remove_session, request_recovery, request_settle, settled_epoch,
    try_refresh_chunk, ui_chunk, worker_available,
};
#[cfg(target_arch = "wasm32")]
use crate::core_ops::lang_for_path;
#[cfg(not(target_arch = "wasm32"))]
use crate::lang_for_path;
use crate::{CHUNK_LINES, ChunkMap, HighlightChunk};

#[cfg(not(target_arch = "wasm32"))]
pub const MAX_FULL_TEXT_BYTES: usize = 8 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
pub const MAX_FULL_TEXT_BYTES: usize = 2 * 1024 * 1024;
/// Tighter active full-text byte budget enforced in single-file wide Review preview
/// (`only == Some(_)`), keeping the currently viewed file resident while evicting inactive
/// files' attached/deferred full texts and highlight chunks.
#[cfg(not(target_arch = "wasm32"))]
pub const ACTIVE_FULL_TEXT_BYTES: usize = 4 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
pub const ACTIVE_FULL_TEXT_BYTES: usize = MAX_FULL_TEXT_BYTES;
/// Default cap on unindexed non-active `Side::New` texts kept in `deferred` for live working-tree
/// single-file diffs (`ChangeMode::Git` with `only.is_some()`). `PreparedDiff::strip_sources()`
/// strips `FileDiff` source bodies, so switching to an uncached live Git file falls back to an
/// on-demand `/api/fs/read` fetch (`request_missing_file_texts`); historical `Turn`/`Branch`
/// diffs pass `MAX_FULL_TEXT_BYTES` to preserve revision-exact snapshots.
pub const MAX_DEFERRED_FULL_TEXT_BYTES: usize = 256 * 1024;
const MAX_SPARSE_DIFF_LINES: u32 = 16_384;
const SMALL_SET_MAX: usize = 16;
type ChunkKey = (u32, Side, u32);

/// Small-size linear set (0 B heap for `<= SMALL_SET_MAX` entries) promoting to a `HashSet` above it.
enum SeenChunks {
    Inline { buf: [ChunkKey; SMALL_SET_MAX], len: usize },
    Heap(HashSet<ChunkKey>),
}

impl SeenChunks {
    fn new() -> Self {
        Self::Inline { buf: [(0, Side::Old, 0); SMALL_SET_MAX], len: 0 }
    }

    fn insert(&mut self, key: ChunkKey) -> bool {
        match self {
            Self::Inline { buf, len } => {
                if buf[..*len].contains(&key) {
                    return false;
                }
                if *len < SMALL_SET_MAX {
                    buf[*len] = key;
                    *len += 1;
                    return true;
                }
                let mut set = HashSet::with_capacity(SMALL_SET_MAX * 2);
                set.extend(buf.iter().copied());
                let inserted = set.insert(key);
                *self = Self::Heap(set);
                inserted
            }
            Self::Heap(set) => set.insert(key),
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) fn attach_pending_source(d: &mut DiffSyntaxData, f: usize, src: SharedLines, ea: &mut Vec<(usize, SharedLines)>, ed: &mut Vec<Arc<str>>) {
    let (a, b) = attach_source(&mut d.attached, &mut d.deferred, f, src, None, MAX_FULL_TEXT_BYTES);
    ea.extend(a); ed.extend(b);
}

pub(super) fn source_fingerprint(text: &str) -> (u64, usize) {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    (h.finish(), text.len())
}

pub(crate) fn empty_shared_files() -> SharedFileDiffs {
    thread_local! { static E: SharedFileDiffs = Rc::new(Vec::new()); }
    E.with(Rc::clone)
}

#[inline]
const fn side_slot(side: Side) -> usize {
    match side { Side::Old => 0, Side::New => 1 }
}

pub(crate) struct DiffSyntaxData {
    doc: DiffDocGuard,
    content_id: u64,
    has_pending: PendingFlag,
    last_hl_epoch: u64,
    last_web_gen: u64,
    chunks: ChunkMap<(u32, Side, u32)>,
    recent: [Option<((u32, u32), Arc<HighlightChunk>)>; 2],
    pub(crate) attached: SourceLru<SharedLines>,
    /// Unindexed `Side::New` texts kept for non-active files in single-file `only == Some(_)`
    /// diffs so switching files attaches text lazily without eager dual line tables.
    pub(crate) deferred: SourceLru<Arc<str>>,
    /// Sorted per-file `(file_idx, hash, len)` fingerprints of every `Side::New` full text seen at
    /// preparation or attach time so `attached_matches` never skips a refresh when an uncached
    /// non-active file's out-of-hunk context changed.
    pub(super) source_fingerprints: Vec<(usize, u64, usize)>,
    #[cfg(target_arch = "wasm32")] pub(super) pending_texts: Vec<(usize, Arc<str>)>,
    #[cfg(target_arch = "wasm32")] pub(super) pending_deferred: Vec<(usize, Arc<str>)>,
}

impl DiffSyntaxData {
    pub(crate) fn empty() -> Self {
        Self { doc: DiffDocGuard::new(), content_id: next_content_id(), has_pending: PendingFlag::default(), last_hl_epoch: 0, last_web_gen: rune_kit::syntax::web_ready_generation(), chunks: HashMap::new(), recent: [None, None], attached: SourceLru::new(), deferred: SourceLru::new(), source_fingerprints: Vec::new(), #[cfg(target_arch = "wasm32")] pending_texts: Vec::new(), #[cfg(target_arch = "wasm32")] pending_deferred: Vec::new() }
    }

    fn has_fallback_auto_chunks(&self) -> bool {
        self.chunks.values().any(|ch| ch.is_fallback_auto())
    }

    fn sync_web_syntax_gen(&mut self) -> bool {
        let ready_gen = rune_kit::syntax::web_ready_generation();
        if self.last_web_gen == ready_gen {
            return false;
        }
        self.last_web_gen = ready_gen;
        self.recent = [None, None];
        let mut stale_sessions: Vec<(u32, Side)> = Vec::new();
        let before = self.chunks.len();
        self.chunks.retain(|&(file, side, _), ch| {
            if ch.is_fallback_auto() {
                if !stale_sessions.contains(&(file, side)) {
                    stale_sessions.push((file, side));
                }
                false
            } else {
                true
            }
        });
        if self.chunks.len() == before {
            return false;
        }
        let doc = self.doc.id();
        for (file, side) in stale_sessions {
            remove_session(SessionKey::Diff { doc, file, side });
        }
        self.has_pending
            .set(self.chunks.values().any(|ch| ch.is_pending()));
        true
    }

    pub(crate) fn attached_src(&self, f: usize) -> Option<&SharedLines> { self.attached.get(f) }
    #[cfg(target_arch = "wasm32")] pub(crate) fn source_text(&self, f: usize) -> Option<&Arc<str>> { super::split_bridge::data_source_text(self, f) }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn source_text(&self, f: usize) -> Option<&Arc<str>> { self.source_text_impl(f) }
    pub(super) fn source_text_impl(&self, f: usize) -> Option<&Arc<str>> { self.attached.get(f).map(|s| &s.text).or_else(|| self.deferred.get(f)) }
    pub(crate) fn deferred_bytes(&self) -> usize { self.deferred.bytes() }
    #[cfg(target_arch = "wasm32")] pub(crate) fn attached_bytes(&self) -> usize { super::split_bridge::data_attached_bytes(self) }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn attached_bytes(&self) -> usize { self.attached_bytes_impl() }
    pub(super) fn attached_bytes_impl(&self) -> usize { self.attached.bytes().saturating_add(self.deferred.bytes()) }

    /// Extracts shared `Side::New` texts: when `only == Some(idx)` (single-file Review preview),
    /// builds `SharedLines` (and dual `u32` line-start tables) only for `idx` and retains remaining
    /// files as unindexed raw `Arc<str>`s in `deferred` within `deferred_cap` (keeping
    /// `MAX_FULL_TEXT_BYTES` intact when `only.is_none()`).
    #[cfg(target_arch = "wasm32")] pub(crate) fn extract_sources(&mut self, files: &[FileDiff], only: Option<usize>, deferred_cap: usize) { super::split_bridge::data_extract_sources(self, files, only, deferred_cap); }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn extract_sources(&mut self, files: &[FileDiff], only: Option<usize>, deferred_cap: usize) { self.extract_sources_impl(files, only, deferred_cap); }
    pub(super) fn extract_sources_impl(&mut self, files: &[FileDiff], only: Option<usize>, deferred_cap: usize) {
        #[cfg(target_arch = "wasm32")] { self.pending_texts.clear(); self.pending_deferred.clear(); }
        self.source_fingerprints.clear();
        for f in only.into_iter().chain((0..files.len()).filter(|&f| Some(f) != only)) {
            let Some(text) = files[f].text(Side::New) else { continue };
            let (hash, len) = source_fingerprint(text);
            self.source_fingerprints.push((f, hash, len));
            let total = self.attached_bytes_impl();
            if only.is_none() || only == Some(f) {
                let src = SharedLines::new(Arc::from(text));
                let bytes = src.bytes();
                if !self.attached.is_empty() && total.saturating_add(bytes) > MAX_FULL_TEXT_BYTES { continue; }
                self.attached.insert(f, src, bytes);
                continue;
            }
            if self.deferred_bytes().saturating_add(len) > deferred_cap
                || total.saturating_add(len) > MAX_FULL_TEXT_BYTES
            {
                continue;
            }
            self.deferred.insert(f, Arc::from(text), len);
        }
        self.source_fingerprints.sort_unstable_by_key(|&(f, _, _)| f);
        self.source_fingerprints.shrink_to_fit();
    }

    /// Attaches one already-allocated `Side::New` `Arc<str>` to file `0` of a single-file
    /// prepared diff (sharing the buffer with the main review `DiffSyntaxData` instead of
    /// allocating a duplicate copy).
    #[cfg(target_arch = "wasm32")] pub(crate) fn attach_prepared_single(&mut self, text: Arc<str>) { super::split_bridge::data_attach_prepared_single(self, text); }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn attach_prepared_single(&mut self, text: Arc<str>) { self.attach_prepared_single_impl(text); }
    pub(super) fn attach_prepared_single_impl(&mut self, text: Arc<str>) {
        #[cfg(target_arch = "wasm32")] { self.pending_texts.clear(); self.pending_deferred.clear(); }
        let (hash, len) = source_fingerprint(&text);
        self.source_fingerprints.clear();
        self.source_fingerprints.push((0, hash, len));
        self.source_fingerprints.shrink_to_fit();
        let src = SharedLines::new(text);
        let bytes = src.bytes();
        self.attached.insert(0, src, bytes);
    }

    #[cfg(target_arch = "wasm32")] pub(crate) fn prewarm(&mut self, files: &[FileDiff], only: Option<usize>) { super::split_bridge::data_prewarm(self, files, only); }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn prewarm(&mut self, files: &[FileDiff], only: Option<usize>) { self.prewarm_impl(files, only); }
    pub(super) fn prewarm_impl(&mut self, files: &[FileDiff], only: Option<usize>) {
        #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_pending_impl(self);
        self.recent = [None, None];
        let (doc_id, cid, epoch) = (self.doc.id(), self.content_id, settled_epoch());
        let (mut seen, mut pending, mut budget) = (SeenChunks::new(), Vec::new(), 96usize);
        for f in only.map_or(0..files.len(), |f| f..f.saturating_add(1).min(files.len())) {
            if budget == 0 { break; }
            let Some(lang) = lang_for_path(files[f].path()) else { continue };
            let mut cached_src = None;
            for l in files[f].hunks.iter().flat_map(|h| &h.lines) {
                if budget == 0 { break; }
                budget -= 1;
                for side in [Side::Old, Side::New] {
                    let Some(n) = l.number(side) else { continue };
                    let (c, key) = (n.saturating_sub(1) / CHUNK_LINES, (f as u32, side, n.saturating_sub(1) / CHUNK_LINES));
                    if !seen.insert(key) { continue; }
                    let src = *cached_src.get_or_insert_with(|| self.attached.get(f));
                    let (ch, pend) = fetch_chunk(doc_id, cid, f, &files[f], src, lang, side, c, None, true);
                    if let Some((base, cap)) = pend {
                        let skey = SessionKey::Diff { doc: doc_id, file: f as u32, side };
                        match pending.iter_mut().find(|t: &&mut (SessionKey, &'static str, u32, u32)| t.0 == skey) {
                            Some(s) => s.3 = s.3.max(cap),
                            None => pending.push((skey, lang, base, cap)),
                        }
                    }
                    self.chunks.insert(key, ch);
                }
            }
        }
        if !pending.is_empty() {
            self.last_hl_epoch = epoch;
            self.has_pending.set(true);
            for (skey, lang, base, last) in pending { request_settle(skey, lang, cid, base, None, last); }
        }
    }
}

pub(crate) struct DiffSyntax(pub(super) RefCell<(SharedFileDiffs, DiffSyntaxData)>);

impl DiffSyntax {
    pub(crate) fn from_data(files: SharedFileDiffs, mut data: DiffSyntaxData) -> Rc<Self> {
        data.recent = [None, None];
        let syntax = Rc::new(Self(RefCell::new((files, data))));
        #[cfg(target_arch = "wasm32")] super::split_bridge::syntax_materialize(&syntax);
        syntax
    }
    pub(crate) fn clear_files(&self) { let mut g = self.0.borrow_mut(); g.0 = empty_shared_files(); g.1.recent = [None, None]; }
    pub(crate) fn set_files(&self, files: SharedFileDiffs) { let mut g = self.0.borrow_mut(); g.0 = files; g.1.recent = [None, None]; }
    pub(crate) fn attached_bytes(&self) -> usize { self.0.borrow().1.attached_bytes() }
    #[cfg(target_arch = "wasm32")] pub(crate) fn has_pending(&self) -> bool { super::split_bridge::syntax_has_pending(self) }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn has_pending(&self) -> bool { self.has_pending_impl() }
    pub(super) fn has_pending_impl(&self) -> bool {
        let d = &self.0.borrow().1;
        d.has_pending.get() || (d.last_web_gen != rune_kit::syntax::web_ready_generation() && d.has_fallback_auto_chunks())
    }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn set_attached(&self, a: SourceLru<SharedLines>) -> SourceLru<SharedLines> { std::mem::replace(&mut self.0.borrow_mut().1.attached, a) }

    pub(crate) fn take_data(&self) -> DiffSyntaxData {
        let mut g = self.0.borrow_mut();
        g.0 = empty_shared_files();
        g.1.recent = [None, None];
        std::mem::replace(&mut g.1, DiffSyntaxData::empty())
    }

    #[cfg(target_arch = "wasm32")] pub(crate) fn reset(&self, floor: usize) { super::split_bridge::syntax_reset(self, floor); }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn reset(&self, floor: usize) { self.reset_impl(floor); }
    pub(super) fn reset_impl(&self, floor: usize) {
        let d = &mut self.0.borrow_mut().1;
        d.last_web_gen = rune_kit::syntax::web_ready_generation();
        d.has_pending.set(false);
        remove_diff_doc(d.doc.id());
        d.content_id = next_content_id();
        crate::clear_shrink_map(&mut d.chunks, floor);
        d.recent = [None, None];
    }

    pub(crate) fn invalidate_for_files(&self, changed: usize, evicted: &[usize]) {
        let d = &mut self.0.borrow_mut().1; #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_pending_impl(d);
        remove_diff_doc(d.doc.id());
        d.content_id = next_content_id();
        d.recent = [None, None];
        let evicted_set = (!d.chunks.is_empty() && evicted.len() > SMALL_SET_MAX)
            .then(|| evicted.iter().copied().collect::<HashSet<usize>>());
        let mut any = false;
        for (&(f, _, _), ch) in d.chunks.iter_mut() {
            let fi = f as usize;
            let hit = fi == changed
                || evicted_set
                    .as_ref()
                    .map_or_else(|| evicted.contains(&fi), |set| set.contains(&fi));
            if hit {
                if !ch.is_pending() { *ch = ch.as_pending(); }
                any = true;
            } else { any |= ch.is_pending(); }
        }
        if any { d.last_hl_epoch = settled_epoch().wrapping_sub(1); }
        d.has_pending.set(any);
    }

    pub(crate) fn touch_attached(&self, file: usize) -> bool { let d = &mut self.0.borrow_mut().1; #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_pending_impl(d); d.attached.touch(file) }

    pub(crate) fn take_deferred(&self, file: usize) -> Option<Arc<str>> {
        let d = &mut self.0.borrow_mut().1; #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_pending_impl(d);
        let def = &mut d.deferred;
        let text = def.remove(file)?;
        def.shrink_if_empty();
        Some(text)
    }

    pub(crate) fn take_all_deferred(&self) -> Vec<(usize, Arc<str>)> {
        let d = &mut self.0.borrow_mut().1; #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_pending_impl(d);
        std::mem::take(&mut d.deferred).into_vec()
    }

    pub(crate) fn attach(
        &self,
        file: usize,
        text: Arc<str>,
        active: Option<usize>,
        max_bytes: usize,
    ) -> Option<(Vec<(usize, SharedLines)>, Vec<Arc<str>>)> {
        let (src, d) = (SharedLines::new(text), &mut self.0.borrow_mut().1); #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_pending_impl(d);
        if let Some(act) = active.filter(|&a| a != file)
            && d.attached_src(act).map_or(0, SharedLines::bytes).saturating_add(src.bytes()) > max_bytes
        { return None; }
        if let Ok(pos) = d.source_fingerprints.binary_search_by_key(&file, |&(f, _, _)| f) {
            let (hash, len) = source_fingerprint(&src.text);
            d.source_fingerprints[pos] = (file, hash, len);
        }
        Some(attach_source(&mut d.attached, &mut d.deferred, file, src, active, max_bytes))
    }

    /// Trims non-active caches for single-file preview while always preserving `active`.
    ///
    /// - When `strip_sources` is `true` (live, reloadable working-tree review), evicts non-active
    ///   deferred and attached full-file texts above `max_bytes` (oldest first), drops non-active
    ///   highlight chunks, and cancels pooled syntax sessions for evicted files.
    /// - When `strip_sources` is `false` (historical Turn/Branch snapshots or offline/fixture
    ///   reviews), never drops unrecoverable source text: demotes non-active `attached` entries
    ///   back to raw `deferred` `Arc<str>`s (freeing dual `u32` line-start tables), drops
    ///   non-active highlight chunks, and cancels their pooled syntax sessions.
    pub(crate) fn trim_inactive(
        &self,
        active: usize,
        max_bytes: usize,
        strip_sources: bool,
    ) -> (Vec<(usize, SharedLines)>, Vec<Arc<str>>, Vec<Arc<HighlightChunk>>) {
        let (doc_id, cid, detached, evicted_deferred, evicted_chunks) = {
            let d = &mut self.0.borrow_mut().1; #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_pending_impl(d);
            let (detached, evicted_deferred) =
                trim_inactive_sources(&mut d.attached, &mut d.deferred, active, max_bytes, strip_sources);
            let active_u32 = active as u32;
            let mut evicted_chunks = Vec::new();
            if d.chunks.keys().any(|&(f, _, _)| f != active_u32) {
                d.recent = [None, None];
                let mut still_pending = false;
                let prev = std::mem::take(&mut d.chunks);
                for (k, ch) in prev {
                    if k.0 == active_u32 {
                        still_pending |= ch.is_pending();
                        d.chunks.insert(k, ch);
                    } else {
                        evicted_chunks.push(ch);
                    }
                }
                crate::shrink_map_slack(&mut d.chunks, 16);
                d.has_pending.set(still_pending);
            }
            (d.doc.id(), d.content_id, detached, evicted_deferred, evicted_chunks)
        };
        for (ev, _) in &detached {
            for side in [Side::Old, Side::New] {
                remove_if_content(SessionKey::Diff { doc: doc_id, file: *ev as u32, side }, cid);
            }
        }
        (detached, evicted_deferred, evicted_chunks)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn clear_attached(&self) -> (Vec<SharedLines>, Vec<Arc<str>>) {
        let d = &mut self.0.borrow_mut().1;
        let out = std::mem::take(&mut d.attached).into_values();
        let def = std::mem::take(&mut d.deferred).into_values();
        d.source_fingerprints.clear();
        d.source_fingerprints.shrink_to_fit();
        (out, def)
    }

    #[cfg(target_arch = "wasm32")] pub(crate) fn attached_matches(&self, other: &DiffSyntaxData, only: Option<usize>, reloadable: bool) -> bool { super::split_bridge::syntax_attached_matches(self, other, only, reloadable) }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn attached_matches(&self, other: &DiffSyntaxData, only: Option<usize>, reloadable: bool) -> bool { self.attached_matches_impl(other, only, reloadable) }
    pub(super) fn attached_matches_impl(&self, other: &DiffSyntaxData, only: Option<usize>, reloadable: bool) -> bool {
        #[cfg(target_arch = "wasm32")] { super::split_bridge::materialize_self_impl(self); if !other.pending_texts.is_empty() || !other.pending_deferred.is_empty() { return false; } }
        let d = &self.0.borrow().1;
        if !other.source_fingerprints.is_empty() && d.source_fingerprints != other.source_fingerprints {
            return false;
        }
        let other_any = !other.attached.is_empty() || !other.deferred.is_empty();
        let cur_any = !d.attached.is_empty() || !d.deferred.is_empty();
        if other_any && !cur_any {
            return false;
        }
        let cur_bytes = d.attached_bytes_impl();
        let budget = if reloadable && only.is_some() { ACTIVE_FULL_TEXT_BYTES } else { MAX_FULL_TEXT_BYTES };
        let check = |f: usize, want: &Arc<str>, want_bytes: usize, deferred: bool| -> bool {
            if only == Some(f) {
                return d.attached_src(f).is_some_and(|c| c.text == *want);
            }
            match d.source_text_impl(f) {
                Some(cur) => *cur == *want,
                None => deferred || cur_bytes.saturating_add(want_bytes) > budget,
            }
        };
        other.attached.iter().all(|(f, s)| check(*f, &s.text, s.bytes(), false))
            && other.deferred.iter().all(|(f, t)| check(*f, t, t.len(), true))
    }

    #[cfg(target_arch = "wasm32")] pub(crate) fn chunk_of(&self, f: usize, side: Side, n: u32) -> Option<Arc<HighlightChunk>> { super::split_bridge::syntax_chunk_of(self, f, side, n) }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn chunk_of(&self, f: usize, side: Side, n: u32) -> Option<Arc<HighlightChunk>> { self.chunk_of_impl(f, side, n) }
    pub(super) fn chunk_of_impl(&self, f: usize, side: Side, n: u32) -> Option<Arc<HighlightChunk>> {
        let mut g = self.0.borrow_mut(); let (files, d) = &mut *g; #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_pending_impl(d);
        let _ = d.sync_web_syntax_gen();
        let (file, c, epoch) = (files.get(f)?, n.saturating_sub(1) / CHUNK_LINES, settled_epoch());
        let (slot, fc) = (side_slot(side), (f as u32, c));
        if let Some((cached_fc, ch)) = &d.recent[slot]
            && *cached_fc == fc
            && !ch.is_pending()
        {
            return Some(Arc::clone(ch));
        }
        let (lang, key) = (lang_for_path(file.path())?, (f as u32, side, c));
        let prev = match d.chunks.get(&key) {
            Some(ch) if !ch.is_pending() || d.last_hl_epoch == epoch => {
                let hit = Arc::clone(ch);
                d.recent[slot] = (!hit.is_pending()).then(|| (fc, Arc::clone(&hit)));
                return Some(hit);
            }
            other => other.cloned(),
        };
        let (built, _) = fetch_chunk(d.doc.id(), d.content_id, f, file, d.attached_src(f), lang, side, c, prev.as_ref(), false);
        if built.is_pending() { d.last_hl_epoch = epoch; d.has_pending.set(true); }
        let trimmed = d.chunks.len() >= crate::MAX_HIGHLIGHT_CHUNKS;
        crate::insert_chunk(&mut d.chunks, key, Arc::clone(&built), |&(kf, _, kc)| kf == f as u32 && kc.abs_diff(c) <= crate::KEEP_CHUNK_RADIUS);
        if trimmed { d.recent = [None, None]; }
        d.recent[slot] = (!built.is_pending()).then(|| (fc, Arc::clone(&built)));
        if !built.is_pending() && d.has_pending.get() { d.has_pending.set(d.chunks.values().any(|ch| ch.is_pending())); }
        Some(built)
    }

    #[inline]
    pub(crate) fn poll(&self, mut near: impl FnMut(u32, u32) -> bool) -> bool {
        self.poll_inner(&mut near)
    }

    #[inline(never)]
    fn poll_inner(&self, near: &mut dyn FnMut(u32, u32) -> bool) -> bool {
        let mut g = self.0.borrow_mut(); let (files, d) = &mut *g; #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_pending_impl(d);
        if d.sync_web_syntax_gen() { return true; }
        if !d.has_pending.get() { return false; }
        let (doc_id, cid, epoch) = (d.doc.id(), d.content_id, settled_epoch());
        if epoch == d.last_hl_epoch && (has_any_diff_job(doc_id, cid) || !queue_has_capacity()) { return false; }
        let keys: Vec<_> = d.chunks.iter().filter_map(|(&k, ch)| ch.is_pending().then_some(k)).collect();
        if keys.is_empty() { d.has_pending.set(false); d.last_hl_epoch = epoch; return false; }
        let (mut changed, mut still, mut busy) = (false, false, false);
        let mut recover: Vec<(usize, Side, &'static str, u32, u32, u32)> = Vec::new();
        for key @ (f, side, c) in keys {
            let fi = f as usize;
            let Some((lang, base, end)) = files.get(fi).and_then(|file| {
                let (lang, (b, e, full)) = (lang_for_path(file.path())?, side_bounds(file, d.attached_src(fi), side)?);
                (full || e - b <= MAX_SPARSE_DIFF_LINES).then_some((lang, b, e))
            }) else { d.chunks.remove(&key); d.recent = [None, None]; continue; };
            let first = c * CHUNK_LINES + 1;
            if first > end {
                d.chunks.remove(&key);
                d.recent = [None, None];
                continue;
            }
            let (last, skey) = (((c + 1) * CHUNK_LINES).min(end), SessionKey::Diff { doc: doc_id, file: f, side });
            let live = has_job_for(skey, cid);
            match try_refresh_chunk(skey, lang, cid, base, first, last, d.chunks.get(&key).map(Arc::as_ref)) {
                RefreshOutcome::Chunk(fresh) if !fresh.is_pending() || live => { still |= fresh.is_pending(); changed |= replace_chunk(d, key, fresh); }
                RefreshOutcome::Chunk(fresh) if near(f, c) && worker_available() => { changed |= replace_chunk(d, key, fresh); push_recover(&mut recover, (fi, side, lang, base, end, last)); still = true; }
                RefreshOutcome::Busy => (busy, still) = (true, true),
                RefreshOutcome::Evicted if live => still = true,
                RefreshOutcome::Evicted if near(f, c) && worker_available() => { push_recover(&mut recover, (fi, side, lang, base, end, last)); still = true; }
                RefreshOutcome::Chunk(_) | RefreshOutcome::Evicted => { d.chunks.remove(&key); d.recent = [None, None]; }
            }
        }
        if !busy { d.last_hl_epoch = epoch; }
        for (fi, side, lang, base, end, cap) in recover {
            if !queue_has_capacity() { break; }
            request_recovery(SessionKey::Diff { doc: doc_id, file: fi as u32, side }, lang, cid, base, Some(build_source(&files[fi], d.attached_src(fi), side, base, end)), cap);
        }
        d.has_pending.set(still);
        changed
    }

    #[cfg(target_arch = "wasm32")] pub(crate) fn chunks_bytes(&self) -> usize { super::split_bridge::syntax_chunks_bytes(self) }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn chunks_bytes(&self) -> usize { self.chunks_bytes_impl() }
    pub(super) fn chunks_bytes_impl(&self) -> usize {
        #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_self_impl(self);
        let Ok(g) = self.0.try_borrow() else { return 0 };
        g.1.chunks.values().fold(g.1.chunks.capacity() * size_of::<((u32, Side, u32), Arc<HighlightChunk>)>(), |a, ch| a.saturating_add(ch.estimated_bytes()))
    }
    #[cfg(target_arch = "wasm32")] pub(crate) fn source_fingerprints_bytes(&self) -> usize { super::split_bridge::syntax_fingerprints_bytes(self) }
    #[cfg(not(target_arch = "wasm32"))] pub(crate) fn source_fingerprints_bytes(&self) -> usize { self.source_fingerprints_bytes_impl() }
    pub(super) fn source_fingerprints_bytes_impl(&self) -> usize {
        #[cfg(target_arch = "wasm32")] super::split_bridge::materialize_self_impl(self);
        let Ok(g) = self.0.try_borrow() else { return 0 };
        g.1.source_fingerprints.capacity().saturating_mul(size_of::<(usize, u64, usize)>())
    }
}

impl DiffHighlightProvider for DiffSyntax {
    fn line_version(&self, file: usize, at: LineRef) -> u64 {
        self.chunk_of(file, at.side, at.line).map_or(0, |ch| ch.line_hash((at.line.saturating_sub(1) % CHUNK_LINES) as usize))
    }

    fn line_highlights(&self, file: usize, at: LineRef, _text: &str) -> ProvidedHighlights {
        self.chunk_of(file, at.side, at.line).map_or_else(ProvidedHighlights::default, |ch| ProvidedHighlights {
            runs: ch.line_highlights((at.line.saturating_sub(1) % CHUNK_LINES) as usize),
            pending: ch.is_pending(),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn fetch_chunk(
    doc_id: u64, cid: u64, f: usize, file: &FileDiff, src: Option<&SharedLines>,
    lang: &'static str, side: Side, c: u32, fallback: Option<&Arc<HighlightChunk>>, prewarm: bool,
) -> (Arc<HighlightChunk>, Option<(u32, u32)>) {
    let (first, raw_last) = (c * CHUNK_LINES + 1, (c + 1) * CHUNK_LINES);
    match side_bounds(file, src, side) {
        None => (HighlightChunk::empty(CHUNK_LINES as usize, false), None),
        Some((b, e, full)) if !full && e - b > MAX_SPARSE_DIFF_LINES => (
            HighlightChunk::from_source(Some(lang), &build_source(file, src, side, first, raw_last), 1, raw_last - first + 1),
            None,
        ),
        Some((base, end, _)) => {
            let last = raw_last.min(end);
            let (skey, make) = (SessionKey::Diff { doc: doc_id, file: f as u32, side }, || build_source(file, src, side, base, end));
            if prewarm {
                let ch = prewarm_diff_chunk(skey, lang, cid, base, first, last, make);
                let pend = ch.is_pending().then_some((base, last));
                (ch, pend)
            } else {
                (ui_chunk(ChunkQuery { key: skey, lang, content_id: cid, base_line: base, first, last, source_bytes_hint: src.map_or(0, |s| s.text.len()), fallback }, make), None)
            }
        }
    }
}

fn replace_chunk(d: &mut DiffSyntaxData, key: (u32, Side, u32), fresh: Arc<HighlightChunk>) -> bool {
    match d.chunks.entry(key) {
        Entry::Occupied(mut e) => {
            let o = e.get();
            let diff = !o.same_hashes(&fresh)
                || o.is_pending() != fresh.is_pending()
                || o.is_fallback_auto() != fresh.is_fallback_auto();
            if diff {
                e.insert(fresh);
                d.recent = [None, None];
            }
            diff
        }
        Entry::Vacant(v) => {
            v.insert(fresh);
            d.recent = [None, None];
            true
        }
    }
}

fn push_recover(list: &mut Vec<(usize, Side, &'static str, u32, u32, u32)>, item: (usize, Side, &'static str, u32, u32, u32)) {
    if !queue_has_capacity() { return; }
    match list.iter_mut().find(|r| r.0 == item.0 && r.1 == item.1) { Some(s) => s.5 = s.5.max(item.5), None => list.push(item) }
}

fn side_bounds(file: &FileDiff, full: Option<&SharedLines>, side: Side) -> Option<(u32, u32, bool)> {
    let has_full = full.is_some() || file.expandable();
    let non_empty = |h: &&rune_kit::diff::Hunk| if side == Side::Old { h.old_count > 0 } else { h.new_count > 0 };
    let (first, last_h) = (file.hunks.iter().find(non_empty).map(|h| h.first(side)), file.hunks.iter().rev().find(non_empty).map(|h| h.end_u64(side).saturating_sub(1) as u32));
    let last_f = full.map(|src| {
        let (go, gn) = file.hunks.last().map_or((1, 1), |h| (h.end_u64(Side::Old) as u32, h.end_u64(Side::New) as u32));
        (if side == Side::Old { go } else { gn }).saturating_add(src.len().saturating_add(1).saturating_sub(gn)).saturating_sub(1)
    }).or_else(|| if side == Side::Old { file.old_len() } else { file.new_len() });
    let (end, base) = (last_h.unwrap_or(0).max(last_f.unwrap_or(0)), if has_full { 1 } else { first.unwrap_or(1).max(1) });
    (end > 0 && base <= end).then_some((base, end, has_full))
}

fn build_source(file: &FileDiff, full: Option<&SharedLines>, side: Side, base: u32, end: u32) -> Arc<str> {
    // Zero-copy fast path: when highlighting the full `Side::New` text from line 1 and `full`
    // holds an `Arc<str>` covering `1..=end` whose lines match every `Side::New` hunk line (no
    // out-of-range hunks and no stale working-tree divergence), reuse it with zero allocations
    // (chunk callers clamp `last` to `end` so any trailing `\n` is ignored).
    if side == Side::New
        && base == 1
        && !file.expandable()
        && let Some(src) = full
        && end == src.len()
        && file.hunks.iter().all(|hk| {
            (hk.new_count == 0
                || (hk.first_u64(Side::New) >= 1 && hk.end_u64(Side::New) <= u64::from(end) + 1))
                && hk.lines.iter().all(|l| {
                    l.number(Side::New)
                        .is_none_or(|n| src.line(n) == Some(l.text.as_str()))
                })
        })
    {
        return Arc::clone(&src.text);
    }
    // A capacity hint, so a large range doesn't regrow by doubling (too small only regrows).
    // The range times the attached text's (else the hunks') mean line length, never more than
    // every byte its lines can come from plus their `\n`s (one long minified line skews the
    // mean; gap lines without a text are only `\n`), nor `MAX_FULL_TEXT_BYTES`.
    let (hunk_bytes, hunk_lines) = file
        .hunks
        .iter()
        .flat_map(|h| &h.lines)
        .fold((0usize, 0usize), |(b, c), l| {
            (b.saturating_add(l.text.len()), c + 1)
        });
    let full_bytes = full.map_or(0, |s| s.text.len());
    let (bytes, count) = full.map_or((hunk_bytes, hunk_lines), |s| (full_bytes, s.len() as usize));
    let lines = (end as usize)
        .saturating_sub(base as usize)
        .saturating_add(1);
    let mean = lines.saturating_mul(bytes / count.max(1) + 1);
    let bound = hunk_bytes.saturating_add(full_bytes).saturating_add(lines);
    let mut buf = String::with_capacity(mean.min(bound).min(MAX_FULL_TEXT_BYTES));
    let hunks_ordered = file
        .hunks
        .windows(2)
        .all(|w| w[0].end_u64(side) <= w[1].first_u64(side));
    if hunks_ordered {
        let mut hunk_idx = file
            .hunks
            .partition_point(|hk| hk.end_u64(side) <= u64::from(base));
        let (mut go, mut gn) = hunk_idx
            .checked_sub(1)
            .and_then(|i| file.hunks.get(i))
            .map_or((1, 1), |p| {
                (p.end_u64(Side::Old) as u32, p.end_u64(Side::New) as u32)
            });
        let mut line_idx = 0usize;
        for m in base..=end {
            if m > base {
                buf.push('\n');
            }
            let m64 = u64::from(m);
            while let Some(hk) = file.hunks.get(hunk_idx)
                && hk.end_u64(side) <= m64
            {
                go = hk.end_u64(Side::Old) as u32;
                gn = hk.end_u64(Side::New) as u32;
                hunk_idx += 1;
                line_idx = 0;
            }
            let line = file.side_text_line(side, m).or_else(|| {
                if let Some(hk) = file.hunks.get(hunk_idx)
                    && hk.first_u64(side) <= m64
                {
                    while let Some(l) = hk.lines.get(line_idx) {
                        match l.number(side).map(|ln| ln.cmp(&m)) {
                            None | Some(std::cmp::Ordering::Less) => line_idx += 1,
                            Some(std::cmp::Ordering::Equal) => {
                                line_idx += 1;
                                return Some(l.text.as_str());
                            }
                            Some(std::cmp::Ordering::Greater) => break,
                        }
                    }
                }
                let anchor = if side == Side::Old { go } else { gn };
                full?.line(gn.saturating_add(m.checked_sub(anchor)?))
            });
            if let Some(line) = line {
                buf.push_str(line);
            }
        }
    } else {
        for m in base..=end {
            if m > base {
                buf.push('\n');
            }
            if let Some(line) = file_side_line(file, full, side, m) {
                buf.push_str(line);
            }
        }
    }
    Arc::from(buf)
}

fn binary_search_side(lines: &[Line], side: Side, n: u32) -> Option<&str> {
    let (mut lo, mut hi) = (0usize, lines.len());
    let mut found = None;
    while lo < hi {
        let mid = lo.midpoint(hi);
        let Some((pos, v, line)) = lines[lo..=mid]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(off, l)| l.number(side).map(|v| (lo + off, v, l)))
        else {
            lo = mid + 1;
            continue;
        };
        match v.cmp(&n) {
            Ordering::Less => lo = mid + 1,
            Ordering::Equal => {
                found = Some(line.text.as_str());
                hi = pos;
            }
            Ordering::Greater => hi = pos,
        }
    }
    found
}

fn file_side_line<'a>(file: &'a FileDiff, full: Option<&'a SharedLines>, side: Side, n: u32) -> Option<&'a str> {
    if let Some(s) = file.side_text_line(side, n) { return Some(s); }
    let (n64, h) = (u64::from(n), file.hunks.partition_point(|hk| hk.end_u64(side) <= u64::from(n)));
    let in_hk = |hk: &'a rune_kit::diff::Hunk| binary_search_side(&hk.lines, side, n);
    if let Some(s) = file.hunks.get(h).filter(|hk| hk.first_u64(side) <= n64).and_then(in_hk) { return Some(s); }
    if let Some(s) = file.hunks.iter().filter(|hk| hk.first_u64(side) <= n64 && n64 < hk.end_u64(side)).find_map(in_hk) { return Some(s); }
    let (go, gn) = h.checked_sub(1).and_then(|i| file.hunks.get(i)).map_or((1, 1), |p| (p.end_u64(Side::Old) as u32, p.end_u64(Side::New) as u32));
    full?.line(gn.saturating_add(n.checked_sub(if side == Side::Old { go } else { gn })?))
}