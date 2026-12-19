//! Lossless tiered cold-chunk compression for older off-viewport [`Transcript`] messages.
//!
//! Open tabs keep their hot tail (`Transcript::messages`) uncompressed in RAM for `0.00 ms`
//! instant tab switching. Older **complete turns** (cut strictly on `Message::User` boundaries)
//! transition explicitly via [`Packing`] into `~64 KiB` compressed [`ColdChunk`]s (`zstd -1` on
//! native, `rune-deflate` fast deflate on `wasm32`, falling back to uncompressed bytes when a chunk does
//! not shrink).
//!
//! Packing splits cleanly into two steps so UI frames never block on encoding or compression:
//! 1. [`Transcript::stage_pack_prefix`] (native async) or [`Transcript::prepare_pack_prefix`]
//!    snapshots one complete-turn prefix on the UI thread using zero-decompression sizing.
//! 2. [`PendingColdPack::encode_and_compress`] / [`PreparedColdPack::compress`] finishes off-UI,
//!    and [`Transcript::apply_compressed_chunk_returning`] validates via zero-decompression hash
//!    and returns drained messages so callers can drop them off the UI thread.
//!
//! Global per-user stores (`USER_FILES`, `user_created`, `user_mentions`, `user_path_attachments`,
//! `user_comments`, `inbox_payloads`) stay untouched while a `Message::User` is cold-packed: every
//! live [`ColdChunk`] registers its `user_ids` in a process-global refcounted map and removes them
//! on `Drop`, so both `retain_user_messages` and `retain_user_files_grace_detached` never evict
//! attachments for cold-packed user messages and never leak once a transcript is evicted.

#![forbid(unsafe_code)]

mod codec;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rustc_hash::{FxHashMap, FxHashSet};

pub(super) use self::codec::{
    read_assistant_core, read_compaction, read_notice_core, write_assistant_core, write_compaction,
    write_notice_core,
};
use self::codec::{decode_messages, encode_exact_prefix, encode_turns_prefix, hash_exact_prefix, plan_turns_prefix};
use super::preview::{R, W, compress_smaller};
use super::{Message, Transcript};

/// Uncompressed payload target per cold chunk (`~38–79 µs` p50 `zstd -1` decompress on native).
pub const COLD_CHUNK_TARGET_BYTES: usize = 64 * 1024;
/// Soft cap when appending a 2nd+ turn so single chunks stay sub-millisecond to unpack.
const COLD_CHUNK_MAX_MULTI_BYTES: usize = COLD_CHUNK_TARGET_BYTES * 2;
const COLD_VERSION: u8 = 1;

static LIVE_COLD_USER_COUNT: AtomicUsize = AtomicUsize::new(0);

static LIVE_COLD_USERS: OnceLock<Mutex<HashMap<Box<str>, usize>>> = OnceLock::new();

fn live_cold_users() -> &'static Mutex<HashMap<Box<str>, usize>> {
    LIVE_COLD_USERS.get_or_init(Default::default)
}

pub(crate) fn store_bytes() -> usize {
    let Some(lock) = LIVE_COLD_USERS.get() else { return 0 };
    let map = lock.lock().unwrap_or_else(PoisonError::into_inner);
    map.keys().fold(map.capacity().saturating_mul(size_of::<Box<str>>() + size_of::<usize>() + 1), |a, id| a.saturating_add(id.len()))
}

fn register_user_ids(ids: &[Box<str>]) {
    if ids.is_empty() { return; }
    let mut map = live_cold_users().lock().unwrap_or_else(PoisonError::into_inner);
    for id in ids {
        if let Some(c) = map.get_mut(id.as_ref()) { *c += 1; } else { map.insert(id.clone(), 1); }
    }
    LIVE_COLD_USER_COUNT.fetch_add(ids.len(), Ordering::Release);
}

fn unregister_user_ids(ids: &[Box<str>]) {
    if ids.is_empty() { return; }
    let mut map = live_cold_users().lock().unwrap_or_else(PoisonError::into_inner);
    for id in ids {
        if let Some(c) = map.get_mut(id.as_ref()) {
            if *c <= 1 { map.remove(id.as_ref()); } else { *c -= 1; }
        }
    }
    if map.capacity() > map.len().saturating_mul(4).saturating_add(64) { map.shrink_to_fit(); }
    LIVE_COLD_USER_COUNT.fetch_sub(ids.len(), Ordering::Release);
}

/// Whether `id` is currently held as a `Message::User` inside any live [`ColdChunk`].
/// Lock ordering: always acquired *after* `user_file_store` (never acquires `user_file_store`).
pub(super) fn is_live_user_id(id: &str) -> bool {
    if LIVE_COLD_USER_COUNT.load(Ordering::Acquire) == 0 { return false; }
    live_cold_users().lock().unwrap_or_else(PoisonError::into_inner).contains_key(id)
}

#[derive(Debug)]
enum ChunkPayload {
    Compressed(Box<[u8]>),
    Raw(Box<[u8]>),
}

impl ChunkPayload {
    fn len(&self) -> usize {
        match self { Self::Compressed(b) | Self::Raw(b) => b.len() }
    }
}

#[derive(Debug)]
struct ColdChunkInner {
    first_id: Box<str>,
    last_id: Box<str>,
    min_id: Box<str>,
    max_id: Box<str>,
    min_created: i64,
    max_created: i64,
    has_untimestamped: bool,
    /// Single allocation holding every message ID in this chunk prefixed by varint byte length.
    ids_packed: Box<[u8]>,
    /// User message IDs in this chunk (`< 200 B` typical), registered in `LIVE_COLD_USERS` for
    /// the lifetime of this `Arc<ColdChunkInner>`.
    user_ids: Box<[Box<str>]>,
    msg_count: u16,
    raw_len: u32,
    raw_hash: u64,
    payload: ChunkPayload,
}

impl Drop for ColdChunkInner {
    fn drop(&mut self) { unregister_user_ids(&self.user_ids); }
}

/// One immutable, refcounted (`O(1)` clone) cold chunk of consecutive older [`Message`]s.
#[derive(Clone, Debug)]
pub struct ColdChunk(Arc<ColdChunkInner>);

impl ColdChunk {
    #[inline] pub fn first_id(&self) -> &str { &self.0.first_id }
    #[inline] pub fn last_id(&self) -> &str { &self.0.last_id }
    #[inline] pub fn min_id(&self) -> &str { &self.0.min_id }
    #[inline] pub fn max_id(&self) -> &str { &self.0.max_id }
    #[inline] pub fn min_created(&self) -> i64 { self.0.min_created }
    #[inline] pub fn max_created(&self) -> i64 { self.0.max_created }
    #[inline] pub fn has_untimestamped(&self) -> bool { self.0.has_untimestamped }
    #[inline] pub fn msg_count(&self) -> usize { usize::from(self.0.msg_count) }
    #[inline] pub fn raw_len(&self) -> usize { self.0.raw_len as usize }
    #[inline] pub fn raw_hash(&self) -> u64 { self.0.raw_hash }
    #[inline] pub fn stored_bytes(&self) -> usize { self.0.payload.len() }
    #[inline] pub fn overhead_bytes(&self) -> usize { size_of::<ColdChunkInner>().saturating_add(self.0.ids_packed.len()) }
    #[inline] pub fn user_ids(&self) -> &[Box<str>] { &self.0.user_ids }
    /// Opaque allocation identity (`Arc::as_ptr`) for export-time deduplication of shared chunks.
    #[inline] pub fn ptr_id(&self) -> usize { Arc::as_ptr(&self.0) as usize }
    /// Whether this chunk's payload is stored compressed (vs uncompressed raw fallback).
    #[inline] pub fn is_compressed(&self) -> bool { matches!(self.0.payload, ChunkPayload::Compressed(_)) }

    /// Exact ID membership check without decompressing the chunk payload.
    pub fn contains_id(&self, id: &str) -> bool {
        if id < &*self.0.min_id || id > &*self.0.max_id { return false; }
        let target = id.as_bytes();
        let mut r = R::new(&self.0.ids_packed);
        while let Some(raw) = r.raw() {
            if raw == target { return true; }
        }
        false
    }

    fn for_each_id(&self, mut f: impl FnMut(&str)) {
        let mut r = R::new(&self.0.ids_packed);
        while let Some(raw) = r.raw() { if let Ok(id) = std::str::from_utf8(raw) { f(id); } }
    }

    fn decode_with(&self, decompressor: &mut ChunkDecompressor) -> Option<Vec<Message>> {
        match &self.0.payload {
            ChunkPayload::Raw(bytes) => decode_messages(bytes),
            ChunkPayload::Compressed(bytes) => decode_messages(&decompress(decompressor, bytes, self.0.raw_len as usize)?),
        }
    }
}

/// Owned binary snapshot of one complete-turn prefix prepared on the UI thread for off-UI
/// compression via [`Self::compress`]. Holds no `LIVE_COLD_USERS` registration until compressed.
#[derive(Debug)]
pub struct PreparedColdPack {
    first_id: Box<str>,
    last_id: Box<str>,
    min_id: Box<str>,
    max_id: Box<str>,
    min_created: i64,
    max_created: i64,
    has_untimestamped: bool,
    ids_packed: Box<[u8]>,
    user_ids: Box<[Box<str>]>,
    msg_count: u16,
    raw_len: u32,
    raw_hash: u64,
    raw: Vec<u8>,
}

impl PreparedColdPack {
    #[inline] pub fn count(&self) -> usize { usize::from(self.msg_count) }
    #[inline] pub fn first_id(&self) -> &str { &self.first_id }
    #[inline] pub fn last_id(&self) -> &str { &self.last_id }
    #[inline] pub fn raw_hash(&self) -> u64 { self.raw_hash }

    /// Pure CPU compression (`zstd -1` on native, `rune-deflate` on `wasm32`) producing a live
    /// [`ColdChunk`]; registers `user_ids` atomically with `ColdChunkInner` ownership.
    pub fn compress(mut self) -> ColdChunk { let p = compress_or_raw(std::mem::take(&mut self.raw)); self.finish(p) }

    /// Stores the encoded payload directly as `ChunkPayload::Raw`, registering `user_ids`.
    fn into_raw_chunk(mut self) -> ColdChunk { let p = ChunkPayload::Raw(std::mem::take(&mut self.raw).into_boxed_slice()); self.finish(p) }

    fn finish(self, payload: ChunkPayload) -> ColdChunk {
        register_user_ids(&self.user_ids);
        let Self { first_id, last_id, min_id, max_id, min_created, max_created, has_untimestamped, ids_packed, user_ids, msg_count, raw_len, raw_hash, .. } = self;
        ColdChunk(Arc::new(ColdChunkInner { first_id, last_id, min_id, max_id, min_created, max_created, has_untimestamped, ids_packed, user_ids, msg_count, raw_len, raw_hash, payload }))
    }
}

/// Cloned complete-turn prefix staged on the UI thread (zero encode/decompression) for off-UI
/// encoding and compression via [`Self::encode_and_compress`].
#[derive(Debug)]
pub struct PendingColdPack { messages: Vec<Message>, measured_len: usize }

impl PendingColdPack {
    #[inline] pub fn count(&self) -> usize { self.messages.len() }
    #[inline] pub fn first_id(&self) -> &str { self.messages.first().map_or("", Message::id) }
    #[inline] pub fn last_id(&self) -> &str { self.messages.last().map_or("", Message::id) }
    /// Encodes, builds metadata, drops cloned messages, and compresses off-UI.
    pub fn encode_and_compress(self) -> Option<ColdChunk> {
        let raw = encode_exact_prefix(&self.messages, self.measured_len);
        let prepared = build_prepared_chunk(&self.messages, raw)?;
        drop(self.messages);
        Some(prepared.compress())
    }
}

/// Explicit packing state machine for older off-viewport messages of a [`Transcript`].
///
/// Invariant: [`Packing::Tiered`] always holds a non-empty `cold` vector (oldest chunk first)
/// whose messages immediately precede `Transcript::messages`.
#[derive(Clone, Debug, Default)]
pub enum Packing {
    #[default]
    Hot,
    Tiered {
        cold: Vec<ColdChunk>,
        /// `O(1)` `message_id -> chunk_idx` directory (highest chunk index wins, matching `rposition`).
        id_index: FxHashMap<Box<str>, usize>,
        /// True if any ID appeared in more than one cold chunk so removals rebuild safely instead
        /// of dropping an earlier chunk's surviving duplicate.
        has_duplicates: bool,
    },
}

/// Events accepted by [`Packing::step`].
pub enum PackEvent { PushChunk(ColdChunk), PrependChunks(Vec<ColdChunk>), PopLatest, TakeFrom(usize), TakeAll, Clear }

/// Effects returned by [`Packing::step`].
pub enum PackEffect { None, Released(Vec<ColdChunk>) }

fn index_cold_chunk(id_index: &mut FxHashMap<Box<str>, usize>, chunk: &ColdChunk, idx: usize) -> bool {
    let mut dup = false;
    chunk.for_each_id(|id| {
        if let Some(slot) = id_index.get_mut(id) { *slot = idx; dup = true; }
        else { id_index.insert(Box::from(id), idx); }
    });
    dup
}

fn rebuild_cold_index(cold: &[ColdChunk], id_index: &mut FxHashMap<Box<str>, usize>) -> bool {
    id_index.clear();
    cold.iter().enumerate().fold(false, |dup, (ci, c)| dup | index_cold_chunk(id_index, c, ci))
}

fn shrink_cold_index(id_index: &mut FxHashMap<Box<str>, usize>) {
    if id_index.capacity() > id_index.len().saturating_mul(2).saturating_add(64) { id_index.shrink_to_fit(); }
}

impl Packing {
    /// Pure state transition maintaining the non-empty invariant of [`Packing::Tiered`] and its
    /// `O(1)` `id_index` directory.
    pub fn step(&mut self, event: PackEvent) -> PackEffect {
        match event {
            PackEvent::PushChunk(chunk) => {
                match self {
                    Self::Hot => {
                        let mut id_index = FxHashMap::with_capacity_and_hasher(chunk.msg_count(), Default::default());
                        let has_duplicates = index_cold_chunk(&mut id_index, &chunk, 0);
                        *self = Self::Tiered { cold: vec![chunk], id_index, has_duplicates };
                    }
                    Self::Tiered { cold, id_index, has_duplicates } => {
                        let idx = cold.len();
                        *has_duplicates |= index_cold_chunk(id_index, &chunk, idx);
                        cold.push(chunk);
                    }
                }
                PackEffect::None
            }
            PackEvent::PrependChunks(mut prefix) => {
                if prefix.is_empty() { return PackEffect::None; }
                match self {
                    Self::Hot => {
                        let cap: usize = prefix.iter().map(ColdChunk::msg_count).sum();
                        let mut id_index = FxHashMap::with_capacity_and_hasher(cap, Default::default());
                        let has_duplicates = rebuild_cold_index(&prefix, &mut id_index);
                        *self = Self::Tiered { cold: prefix, id_index, has_duplicates };
                    }
                    Self::Tiered { cold, id_index, has_duplicates } => {
                        let added = prefix.len();
                        for v in id_index.values_mut() { *v += added; }
                        for (ci, chunk) in prefix.iter().enumerate() {
                            chunk.for_each_id(|id| match id_index.get_mut(id) {
                                Some(slot) => { *has_duplicates = true; if ci > *slot { *slot = ci; } }
                                None => { id_index.insert(Box::from(id), ci); }
                            });
                        }
                        prefix.append(cold);
                        *cold = prefix;
                    }
                }
                PackEffect::None
            }
            PackEvent::PopLatest => match self {
                Self::Hot => PackEffect::None,
                Self::Tiered { cold, id_index, has_duplicates } => {
                    let Some(chunk) = cold.pop() else { *self = Self::Hot; return PackEffect::None; };
                    let popped_idx = cold.len();
                    if cold.is_empty() {
                        *self = Self::Hot;
                    } else {
                        if *has_duplicates {
                            *has_duplicates = rebuild_cold_index(cold, id_index);
                        } else {
                            chunk.for_each_id(|id| {
                                if id_index.get(id) == Some(&popped_idx) { id_index.remove(id); }
                            });
                        }
                        shrink_cold_index(id_index);
                        if cold.capacity() > cold.len().saturating_mul(2).saturating_add(8) {
                            cold.shrink_to(cold.len().saturating_add(4));
                        }
                    }
                    PackEffect::Released(vec![chunk])
                }
            },
            PackEvent::TakeFrom(idx) => match self {
                Self::Hot => PackEffect::None,
                Self::Tiered { cold, .. } if idx >= cold.len() => PackEffect::None,
                Self::Tiered { cold, .. } if idx == 0 => {
                    let taken = std::mem::take(cold);
                    *self = Self::Hot;
                    PackEffect::Released(taken)
                }
                Self::Tiered { cold, id_index, has_duplicates } => {
                    let taken: Vec<ColdChunk> = cold.drain(idx..).collect();
                    if cold.is_empty() {
                        *self = Self::Hot;
                    } else {
                        if *has_duplicates || taken.len() >= cold.len() {
                            *has_duplicates = rebuild_cold_index(cold, id_index);
                        } else {
                            for c in &taken {
                                c.for_each_id(|id| {
                                    if id_index.get(id).is_some_and(|&v| v >= idx) { id_index.remove(id); }
                                });
                            }
                        }
                        shrink_cold_index(id_index);
                        if cold.capacity() > cold.len().saturating_mul(2).saturating_add(8) {
                            cold.shrink_to(cold.len().saturating_add(4));
                        }
                    }
                    PackEffect::Released(taken)
                }
            },
            PackEvent::TakeAll => match std::mem::take(self) {
                Self::Hot => PackEffect::None,
                Self::Tiered { cold, .. } => PackEffect::Released(cold),
            },
            PackEvent::Clear => { *self = Self::Hot; PackEffect::None }
        }
    }

    #[inline]
    pub fn chunks(&self) -> &[ColdChunk] {
        match self { Self::Hot => &[], Self::Tiered { cold, .. } => cold }
    }

    #[inline] pub fn is_tiered(&self) -> bool { matches!(self, Self::Tiered { .. }) }
    #[inline]
    pub fn chunk_index_of(&self, id: &str) -> Option<usize> {
        match self { Self::Hot => None, Self::Tiered { id_index, .. } => id_index.get(id).copied() }
    }
    #[inline] pub fn contains_id(&self, id: &str) -> bool { self.chunk_index_of(id).is_some() }

    /// Owned heap bytes held by the `O(1)` `message_id -> chunk_idx` directory (`0` when `Hot`).
    pub fn id_index_bytes(&self) -> usize {
        match self {
            Self::Hot => 0,
            Self::Tiered { id_index, .. } => id_index
                .capacity()
                .saturating_mul(size_of::<Box<str>>() + size_of::<usize>() + 1)
                .saturating_add(id_index.keys().fold(0usize, |a, k| a.saturating_add(k.len()))),
        }
    }

    #[inline] pub fn vec_bytes(&self) -> usize { match self { Self::Hot => 0, Self::Tiered { cold, .. } => cold.capacity().saturating_mul(size_of::<ColdChunk>()) } }

    /// Total owned heap bytes retained by cold chunks plus the `id_index` directory (`0` when `Hot`).
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Hot => 0,
            Self::Tiered { cold, .. } => {
                let chunks: usize = cold.iter().fold(0usize, |acc, c| {
                    acc.saturating_add(c.overhead_bytes()).saturating_add(c.stored_bytes())
                        .saturating_add(c.0.first_id.len()).saturating_add(c.0.last_id.len())
                        .saturating_add(c.0.min_id.len()).saturating_add(c.0.max_id.len())
                        .saturating_add(c.0.user_ids.len().saturating_mul(size_of::<Box<str>>()))
                        .saturating_add(c.0.user_ids.iter().fold(0usize, |a, u| a.saturating_add(u.len())))
                });
                self.vec_bytes().saturating_add(chunks).saturating_add(self.id_index_bytes())
            }
        }
    }
}

impl Transcript {
    /// Creates a hot transcript with no cold chunks.
    pub fn new(session: String, messages: Vec<Message>) -> Self {
        let structural_rev = super::transcript::next_transcript_rev();
        let index = super::turn::IndexCell::new_for(&messages, structural_rev);
        Self { session, messages, cold: Packing::Hot, append_proofs: super::transcript::TextAppendTracker::Empty, structural_rev, index }
    }
    #[inline] pub fn has_cold(&self) -> bool { self.cold.is_tiered() }
    #[inline] pub fn cold_chunks(&self) -> &[ColdChunk] { self.cold.chunks() }
    pub fn cold_bytes(&self) -> usize { self.cold.chunks().iter().map(ColdChunk::stored_bytes).sum() }
    /// Owned heap bytes held by the cold-chunk `O(1)` ID directory (`0` when hot).
    pub fn cold_index_bytes(&self) -> usize { self.cold.id_index_bytes() }
    pub fn cold_message_count(&self) -> usize { self.cold.chunks().iter().map(ColdChunk::msg_count).sum() }
    pub fn total_message_count(&self) -> usize { self.cold_message_count().saturating_add(self.messages.len()) }

    pub fn oldest_id(&self) -> Option<&str> {
        self.cold.chunks().first().map(ColdChunk::first_id).or_else(|| self.messages.first().map(Message::id))
    }

    /// Exact `O(1)` ID membership across hot `self.messages` and all cold chunks (zero decompression).
    pub fn contains_id(&self, id: &str) -> bool {
        self.contains_hot_id(id) || self.cold.contains_id(id)
    }

    /// Whether this transcript holds at least one `Message::User` (hot or cold, zero decompression).
    pub fn has_user_message(&self) -> bool {
        self.has_hot_user_message() || self.cold.chunks().iter().any(|c| !c.user_ids().is_empty())
    }

    /// All `Message::User` IDs across cold chunks and hot `self.messages` (oldest first).
    pub fn user_message_ids(&self) -> Vec<&str> {
        let mut out = Vec::new();
        for c in self.cold.chunks() { out.extend(c.user_ids().iter().map(Box::as_ref)); }
        self.index.with_synced(&self.messages, self.structural_rev, |idx| {
            for &mi in idx.user_indices() {
                if let Some(Message::User { id, .. }) = self.messages.get(mi) { out.push(id.as_str()); }
            }
        });
        out
    }

    /// `Message::User` IDs visible before a staged revert at `boundary` (oldest first).
    /// Matches `boundary` by position in the transcript first, falling back to ID order only
    /// when `boundary` is not currently loaded (`opencode#68219`).
    pub fn visible_user_message_ids(&self, boundary: Option<&str>) -> Vec<&str> {
        let Some(b) = boundary else { return self.user_message_ids() };
        if let Some(pos) = self.hot_index_of(b) {
            let mut out = Vec::new();
            for c in self.cold.chunks() { out.extend(c.user_ids().iter().map(Box::as_ref)); }
            self.index.with_synced(&self.messages, self.structural_rev, |idx| {
                for &mi in idx.user_indices() {
                    if mi >= pos { break; }
                    if let Some(Message::User { id, .. }) = self.messages.get(mi) { out.push(id.as_str()); }
                }
            });
            return out;
        }
        let mut out = Vec::new();
        let cold_hit = self.cold.chunk_index_of(b);
        let in_cold = cold_hit.is_some();
        let b_ts = (super::transcript::order::synthetic_family(b) == 0)
            .then(|| super::transcript::order::ulid_timestamp_ms(b))
            .flatten();
        for (ci, c) in self.cold.chunks().iter().enumerate() {
            let hit = cold_hit == Some(ci);
            for id in c.user_ids() {
                let id_str = id.as_ref();
                if id_str == b { return out; }
                if !in_cold {
                    let u_ts = super::user_created(id_str)
                        .filter(|&ts| ts > 0)
                        .or_else(|| {
                            (super::transcript::order::synthetic_family(id_str) == 0)
                                .then(|| super::transcript::order::ulid_timestamp_ms(id_str))
                                .flatten()
                        });
                    if super::transcript::order::id_on_or_after_boundary(id_str, u_ts, b, b_ts) {
                        continue;
                    }
                }
                out.push(id_str);
            }
            if hit { return out; }
        }
        if in_cold { return out; }
        let vis = self.visible_len(Some(b));
        self.index.with_synced(&self.messages, self.structural_rev, |idx| {
            for &mi in idx.user_indices() {
                if mi >= vis { break; }
                if let Some(Message::User { id, .. }) = self.messages.get(mi) { out.push(id.as_str()); }
            }
        });
        out
    }

    /// Returns the largest `Message::User`-aligned prefix end `avail` in `1..=raw_avail` leaving
    /// at least `keep_tail.max(1)` hot messages uncompressed at the tail.
    pub fn packable_turn_prefix(&self, keep_tail: usize) -> Option<usize> {
        let raw_avail = self.messages.len().saturating_sub(keep_tail.max(1)).min(usize::from(u16::MAX));
        (1..=raw_avail).rev().find(|&i| matches!(self.messages[i], Message::User { .. }))
    }

    /// Logical wire-byte length and storage-representation hash of `self.messages[..count]`
    /// (`0 B` heap allocation, `0` decompressions) for verifying commits against in-flight edits.
    pub fn prefix_exact_hash(&self, count: usize, _cap_hint: usize) -> Option<(usize, u64)> {
        (count > 0 && count <= self.messages.len() && count <= usize::from(u16::MAX)).then(|| hash_exact_prefix(&self.messages[..count]))
    }

    /// Stages one complete-turn prefix for off-UI encoding and compression (zero decompression).
    pub fn stage_pack_prefix(&self, keep_tail: usize) -> Option<PendingColdPack> {
        let avail = self.packable_turn_prefix(keep_tail)?;
        let (count, measured_len) = plan_turns_prefix(&self.messages[..avail]);
        (count > 0 && u32::try_from(measured_len).is_ok()).then(|| PendingColdPack { messages: self.messages[..count].to_vec(), measured_len })
    }

    /// Plans and binary-encodes one `~64 KiB` complete-turn prefix leaving at least `keep_tail` hot.
    pub fn prepare_pack_prefix(&self, keep_tail: usize) -> Option<PreparedColdPack> {
        let avail = self.packable_turn_prefix(keep_tail)?;
        let (count, raw) = encode_turns_prefix(&self.messages[..avail]);
        if count == 0 { return None; }
        build_prepared_chunk(&self.messages[..count], raw)
    }

    /// Prepends strictly older disjoint history `messages` before `self.cold.chunks()[0]` as raw
    /// cold chunk(s) without decompressing any existing cold chunk on the UI thread. Returns `false`
    /// if incoming IDs are duplicate/empty, overlap any cold/hot message, or fail strict chronological
    /// separation (`ts < earliest_existing`), so callers fall back to ordered merge.
    pub fn prepend_cold_messages(&mut self, messages: &[Message]) -> bool {
        if !self.has_cold() || messages.is_empty() { return false; }
        let mut earliest_ts = i64::MAX;
        for c in self.cold.chunks() {
            if c.has_untimestamped() || c.min_created() <= 0 { return false; }
            earliest_ts = earliest_ts.min(c.min_created());
        }
        for m in &self.messages {
            let Some(ts) = super::transcript::order::own_created(m) else { return false };
            earliest_ts = earliest_ts.min(ts);
        }
        if earliest_ts == i64::MAX || earliest_ts <= 0 { return false; }
        let mut seen = FxHashSet::with_capacity_and_hasher(messages.len(), Default::default());
        for m in messages {
            let id = m.id();
            let Some(ts) = super::transcript::order::own_created(m) else { return false };
            if id.is_empty() || ts >= earliest_ts || !seen.insert(id) || self.contains_id(id) { return false; }
        }
        let mut chunks = Vec::new();
        let mut offset = 0usize;
        while offset < messages.len() {
            let end = offset.saturating_add(usize::from(u16::MAX)).min(messages.len());
            let (count, raw) = encode_turns_prefix(&messages[offset..end]);
            if count == 0 { return false; }
            let Some(prepared) = build_prepared_chunk(&messages[offset..offset + count], raw) else { return false };
            chunks.push(prepared.into_raw_chunk());
            offset += count;
        }
        let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
        self.cold.step(PackEvent::PrependChunks(chunks));
        self.advance_structural_rev();
        self.index.get_mut().on_meta_only(was_synced, &self.messages, self.structural_rev);
        true
    }

    /// Validates and commits `chunk` against `self.messages[..count]`, dropping drained messages inline.
    pub fn apply_compressed_chunk(&mut self, chunk: ColdChunk, first_id: &str, last_id: &str, count: usize, cushion: usize) -> bool {
        self.apply_compressed_chunk_returning(chunk, first_id, last_id, count, cushion).is_some()
    }

    /// Validates `(count, first_id, last_id)`, turn boundary, settled status, and zero-decompression
    /// `(raw_len, raw_hash)`, commits `chunk`, updates `append_proofs`, shrinks excess capacity to
    /// `cushion`, and returns drained messages so callers can drop them off-UI. Discards stale chunks.
    pub fn apply_compressed_chunk_returning(&mut self, chunk: ColdChunk, first_id: &str, last_id: &str, count: usize, cushion: usize) -> Option<Vec<Message>> {
        if count == 0 || count >= self.messages.len() || chunk.msg_count() != count
            || chunk.first_id() != first_id || chunk.last_id() != last_id
            || self.messages[0].id() != first_id || self.messages[count - 1].id() != last_id
            || !matches!(self.messages[count], Message::User { .. }) || self.has_unsettled_work(0..count)
            || self.prefix_exact_hash(count, chunk.raw_len()) != Some((chunk.raw_len(), chunk.raw_hash()))
        { return None; }
        let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
        self.cold.step(PackEvent::PushChunk(chunk));
        self.append_proofs.step(super::transcript::AppendEvent::InvalidateMessages(&self.messages[..count]));
        let drained: Vec<Message> = self.messages.drain(..count).collect();
        self.advance_structural_rev();
        super::transcript::shrink_messages_slack(&mut self.messages, cushion);
        self.index.get_mut().on_drain_prefix(was_synced, count, &self.messages, self.structural_rev);
        Some(drained)
    }

    /// Packs at most one `~64 KiB` complete-turn chunk from the oldest end of `self.messages`,
    /// leaving the newest turn and at least `keep_tail` hot messages uncompressed.
    pub fn pack_older_one_chunk(&mut self, keep_tail: usize) -> bool { self.pack_older_one_chunk_with_cushion(keep_tail, 0) }

    /// Like [`Self::pack_older_one_chunk`], keeping `slack_cushion` spare slots when shrinking.
    pub fn pack_older_one_chunk_with_cushion(&mut self, keep_tail: usize, slack_cushion: usize) -> bool {
        let Some(prepared) = self.prepare_pack_prefix(keep_tail) else { return false };
        let (count, first_id, last_id) = (prepared.count(), prepared.first_id().to_owned(), prepared.last_id().to_owned());
        self.apply_compressed_chunk(prepared.compress(), &first_id, &last_id, count, slack_cushion)
    }

    /// Prepends the newest cold chunk back into `self.messages` (`< 0.5 ms` for `64 KiB`).
    /// Leaves `self.cold` intact and returns `0` if decoding fails.
    pub fn unpack_latest_cold(&mut self) -> usize {
        let len = self.cold.chunks().len();
        if len == 0 { return 0; }
        self.unpack_suffix(len - 1, PackEvent::PopLatest)
    }

    /// Unpacks from the chunk containing `id` through the newest cold chunk (stays contiguous).
    pub fn unpack_to_id(&mut self, id: &str) -> usize {
        let Some(idx) = self.cold.chunk_index_of(id) else { return 0; };
        self.unpack_from(idx)
    }

    /// Targeted cold unpack for a staged or committed revert at `id`: unpacks only from the chunk
    /// containing `id` (or one chunk earlier when `id` sits at that chunk's start so preceding
    /// turns remain visible immediately) through the newest cold chunk, keeping older chunks cold.
    pub fn unpack_to_id_for_revert(&mut self, id: &str) -> usize {
        if !self.has_cold() { return 0; }
        if let Some(pos) = self.hot_index_of(id) { return if pos == 0 { self.unpack_latest_cold() } else { 0 }; }
        match self.cold.chunk_index_of(id) {
            Some(idx) => self.unpack_from(if idx > 0 && self.cold.chunks()[idx].first_id() == id { idx - 1 } else { idx }),
            None => self.unpack_all(),
        }
    }

    /// Unpacks chunks `idx..` back into `self.messages`. Leaves `self.cold` intact on decode error.
    pub fn unpack_from(&mut self, idx: usize) -> usize {
        self.unpack_suffix(idx, PackEvent::TakeFrom(idx))
    }

    /// Unpacks every cold chunk (Ctrl+F, Jump to message, Fork, Rewind, older HTTP history page).
    pub fn unpack_all(&mut self) -> usize {
        self.unpack_suffix(0, PackEvent::TakeAll)
    }

    /// Drops all cold chunks (used when a bridge replacement discards strictly older history).
    pub fn clear_cold(&mut self) {
        let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
        self.cold.step(PackEvent::Clear);
        self.advance_structural_rev();
        self.index.get_mut().on_meta_only(was_synced, &self.messages, self.structural_rev);
    }

    /// Handles `session.compaction.*` against cold chunks:
    /// - For `.started`, reports `(skip = true, unpacked = false)` when already present in cold.
    /// - For `.failed`/`.ended`/`.delta`, unpacks the targeted chunk so the event updates in place
    ///   instead of silently dropping (`(skip = false, unpacked = true)`).
    pub(super) fn prepare_compaction_event(&mut self, ty: &str, d: &serde_json::Value) -> (bool, bool) {
        let matched = self.compaction_cold_id(ty, d);
        let Some(id) = matched else { return (false, false); };
        if ty == "session.compaction.started" {
            return (true, false);
        }
        (false, self.unpack_to_id(&id) > 0)
    }

    fn compaction_cold_id(&self, ty: &str, d: &serde_json::Value) -> Option<String> {
        if matches!(ty, "session.compaction.started" | "session.compaction.failed")
            && let Some(input_id) = d["inputID"].as_str()
            && self.cold.contains_id(input_id)
        {
            return Some(input_id.to_owned());
        }
        d["eventID"].as_str().and_then(|e| {
            let id = format!("msg_{}", e.strip_prefix("evt_").unwrap_or(e));
            self.cold.contains_id(&id).then_some(id)
        })
    }

    /// Unpacks only the cold suffix that intersects or may precede/overlap any message in `fresh`.
    /// Normal newest-page refreshes (zero cold-ID hits and every unanchored message strictly newer
    /// than all timestamped cold chunks or anchored after a stamped hot head) do zero decompression.
    pub(super) fn unpack_for_merge(&mut self, fresh: &[Message]) -> usize {
        use super::transcript::order;
        let chunks = self.cold.chunks();
        if chunks.is_empty() || fresh.is_empty() { return 0; }
        let cold_all_stamped = chunks.iter().all(|c| !c.0.has_untimestamped && c.0.max_created > 0);
        let cold_max_ts = if cold_all_stamped { chunks.iter().map(ColdChunk::max_created).max().unwrap_or(0) } else { 0 };
        let hot_head_stamped = self.messages.first().and_then(order::own_created).is_some();
        let mut anchored_hot = false;
        let mut earliest: Option<usize> = None;
        for m in fresh {
            let id = m.id();
            if let Some(idx) = self.cold.chunk_index_of(id) {
                earliest = Some(earliest.map_or(idx, |e| e.min(idx)));
            } else if self.hot_index_of(id).is_some() {
                anchored_hot |= hot_head_stamped;
            } else if !anchored_hot {
                let m_ts = order::own_created(m);
                if cold_all_stamped && m_ts.is_some_and(|ts| ts > cold_max_ts) {
                    anchored_hot |= hot_head_stamped || self.messages.is_empty();
                } else {
                    let idx = match m_ts {
                        Some(ts) => chunks.iter().position(|c| c.0.has_untimestamped || c.0.max_created == 0 || ts <= c.0.max_created || (c.0.min_created > 0 && ts < c.0.min_created)).unwrap_or(chunks.len() - 1),
                        None => 0,
                    };
                    earliest = Some(earliest.map_or(idx, |e| e.min(idx)));
                }
            }
        }
        earliest.map_or(0, |idx| self.unpack_from(idx))
    }

    /// Decodes `self.cold[from_idx..]` **before** mutating `self.cold` or `self.messages`, so a
    /// decode failure never discards chunks or unregisters `LIVE_COLD_USERS`.
    fn unpack_suffix(&mut self, from_idx: usize, event: PackEvent) -> usize {
        let chunks = self.cold.chunks();
        if from_idx >= chunks.len() { return 0; }
        let target = &chunks[from_idx..];
        let expected: usize = target.iter().map(ColdChunk::msg_count).sum();
        let mut restored = Vec::with_capacity(expected.saturating_add(self.messages.len()));
        let mut decompressor = ChunkDecompressor { #[cfg(not(target_arch = "wasm32"))] inner: None };
        for c in target {
            let Some(msgs) = c.decode_with(&mut decompressor) else { return 0; };
            restored.extend(msgs);
        }
        let added = restored.len();
        if added == 0 { return 0; }
        let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
        restored.append(&mut self.messages);
        self.messages = restored;
        self.advance_structural_rev();
        self.index.get_mut().on_prepend(was_synced, added, &self.messages, self.structural_rev);
        // Release chunks AFTER `self.messages` holds the restored `Message::User` entries.
        let released = self.cold.step(event);
        drop(released);
        added
    }
}

fn build_prepared_chunk(slice: &[Message], raw: Vec<u8>) -> Option<PreparedColdPack> {
    let count = slice.len();
    if count == 0 || count > usize::from(u16::MAX) { return None; }
    let raw_len = u32::try_from(raw.len()).ok()?;
    let raw_hash = hash_exact_prefix(slice).1;
    let (mut min_s, mut max_s) = (slice[0].id(), slice[0].id());
    let (mut min_created, mut max_created, mut has_untimestamped) = (0i64, 0i64, false);
    let mut ids_w = W::with_capacity(count.saturating_mul(32));
    let mut user_ids = Vec::new();
    for m in slice {
        let id = m.id();
        if id < min_s { min_s = id; }
        if id > max_s { max_s = id; }
        if let Some(ts) = super::transcript::order::own_created(m) {
            min_created = if min_created == 0 { ts } else { min_created.min(ts) };
            max_created = max_created.max(ts);
        } else { has_untimestamped = true; }
        ids_w.s(id);
        if let Message::User { id, .. } = m { user_ids.push(id.as_str().into()); }
    }
    Some(PreparedColdPack {
        first_id: slice[0].id().into(), last_id: slice[count - 1].id().into(),
        min_id: min_s.into(), max_id: max_s.into(), min_created, max_created, has_untimestamped,
        ids_packed: ids_w.into_inner().into_boxed_slice(), user_ids: user_ids.into_boxed_slice(),
        msg_count: count as u16, raw_len, raw_hash, raw,
    })
}

fn compress_or_raw(raw: Vec<u8>) -> ChunkPayload {
    match compress_smaller(&raw) {
        Some((_, c)) => ChunkPayload::Compressed(c.into_boxed_slice()),
        None => ChunkPayload::Raw(raw.into_boxed_slice()),
    }
}

/// Reusable per-unpack decompressor state (lazily allocates one `ZSTD_DCtx` on native; empty on `wasm32`).
struct ChunkDecompressor { #[cfg(not(target_arch = "wasm32"))] inner: Option<zstd::bulk::Decompressor<'static>> }

#[cfg(not(target_arch = "wasm32"))]
fn decompress(decompressor: &mut ChunkDecompressor, bytes: &[u8], raw_len: usize) -> Option<Vec<u8>> {
    if decompressor.inner.is_none() { decompressor.inner = Some(zstd::bulk::Decompressor::new().ok()?); }
    decompressor.inner.as_mut()?.decompress(bytes, raw_len).ok().filter(|out| out.len() == raw_len)
}

#[cfg(target_arch = "wasm32")]
fn decompress(_decompressor: &mut ChunkDecompressor, bytes: &[u8], raw_len: usize) -> Option<Vec<u8>> {
    let out = rune_deflate::decompress_raw_limit(bytes, raw_len).ok()?;
    (out.len() == raw_len).then_some(out)
}
