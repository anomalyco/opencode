//! Lossless tiered cold-chunk compression for older off-viewport [`Transcript`] messages.
//!
//! Open tabs keep their hot tail (`Transcript::messages`) uncompressed in RAM for `0.00 ms`
//! instant tab switching. Older **complete turns** (cut strictly on `Message::User` boundaries)
//! transition explicitly via [`Packing`] into `~64 KiB` compressed [`ColdChunk`]s (`zstd -1` on
//! native, `flate2` fast deflate on `wasm32`, falling back to uncompressed bytes when a chunk does
//! not shrink).
//!
//! Unlike [`super::preview`] (which truncates inline attachments > 4 KiB and omits
//! `Assistant::text_phases`, `Parts::gens`, and explicit `NoticeKind::Job::required`), this codec
//! preserves **every** field of `Message` bit-for-bit using exhaustive destructuring so adding a
//! new model field produces a compile error until handled here.
//!
//! Global per-user stores (`USER_FILES`, `user_created`, `user_mentions`, `user_path_attachments`,
//! `user_comments`, `inbox_payloads`) stay untouched while a `Message::User` is cold-packed: every
//! live [`ColdChunk`] registers its `user_ids` in a process-global refcounted map and removes them
//! on `Drop`, so both `retain_user_messages` and `retain_user_files_grace_detached` never evict attachments
//! for cold-packed user messages and never leak once a transcript is evicted.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::preview::{
    INLINE_MAX, R, W, compress_smaller, outcome_byte, read_files, read_legacy_tool_payload,
    read_model, read_outcome, read_tokens, write_files, write_model, write_tokens,
};
use super::{
    Assistant, AssistantCold, Compaction, CompactionStatus, Finished, Message, Notice, NoticeKind,
    OptTimestamp, Outcome, PackedTokens, Part, Parts, ReasoningText, Retry, StepError, TextPhase, ToolPart,
    ToolPayload, ToolStatus, Transcript, intern_agent, intern_tool_name,
};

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
    let mut total = map.capacity().saturating_mul(size_of::<Box<str>>() + size_of::<usize>() + 1);
    for id in map.keys() {
        total = total.saturating_add(id.len());
    }
    total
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
    /// Single allocation holding every message ID in this chunk prefixed by varint byte length.
    ids_packed: Box<[u8]>,
    /// User message IDs in this chunk (`< 200 B` typical), registered in `LIVE_COLD_USERS` for
    /// the lifetime of this `Arc<ColdChunkInner>`.
    user_ids: Box<[Box<str>]>,
    msg_count: u16,
    raw_len: u32,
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
    #[inline] pub fn msg_count(&self) -> usize { usize::from(self.0.msg_count) }
    #[inline] pub fn raw_len(&self) -> usize { self.0.raw_len as usize }
    #[inline] pub fn stored_bytes(&self) -> usize { self.0.payload.len() }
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

    fn decode(&self) -> Option<Vec<Message>> {
        match &self.0.payload {
            ChunkPayload::Raw(bytes) => decode_messages(bytes),
            ChunkPayload::Compressed(bytes) => decode_messages(&decompress(bytes, self.0.raw_len as usize)?),
        }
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
    Tiered { cold: Vec<ColdChunk> },
}

/// Events accepted by [`Packing::step`].
pub enum PackEvent { PushChunk(ColdChunk), PopLatest, TakeFrom(usize), TakeAll, Clear }

/// Effects returned by [`Packing::step`].
pub enum PackEffect { None, Released(Vec<ColdChunk>) }

impl Packing {
    /// Pure state transition maintaining the non-empty invariant of [`Packing::Tiered`].
    pub fn step(&mut self, event: PackEvent) -> PackEffect {
        match event {
            PackEvent::PushChunk(chunk) => {
                match self {
                    Self::Hot => *self = Self::Tiered { cold: vec![chunk] },
                    Self::Tiered { cold } => cold.push(chunk),
                }
                PackEffect::None
            }
            PackEvent::PopLatest => match self {
                Self::Hot => PackEffect::None,
                Self::Tiered { cold } => {
                    let Some(chunk) = cold.pop() else { *self = Self::Hot; return PackEffect::None; };
                    if cold.is_empty() {
                        *self = Self::Hot;
                    } else if cold.capacity() > cold.len().saturating_mul(2).saturating_add(8) {
                        cold.shrink_to(cold.len().saturating_add(4));
                    }
                    PackEffect::Released(vec![chunk])
                }
            },
            PackEvent::TakeFrom(idx) => match self {
                Self::Hot => PackEffect::None,
                Self::Tiered { cold } if idx >= cold.len() => PackEffect::None,
                Self::Tiered { cold } if idx == 0 => {
                    let taken = std::mem::take(cold);
                    *self = Self::Hot;
                    PackEffect::Released(taken)
                }
                Self::Tiered { cold } => {
                    let taken: Vec<ColdChunk> = cold.drain(idx..).collect();
                    if cold.is_empty() {
                        *self = Self::Hot;
                    } else if cold.capacity() > cold.len().saturating_mul(2).saturating_add(8) {
                        cold.shrink_to(cold.len().saturating_add(4));
                    }
                    PackEffect::Released(taken)
                }
            },
            PackEvent::TakeAll => match std::mem::take(self) {
                Self::Hot => PackEffect::None,
                Self::Tiered { cold } => PackEffect::Released(cold),
            },
            PackEvent::Clear => { *self = Self::Hot; PackEffect::None }
        }
    }

    #[inline]
    pub fn chunks(&self) -> &[ColdChunk] {
        match self { Self::Hot => &[], Self::Tiered { cold } => cold }
    }

    #[inline] pub fn is_tiered(&self) -> bool { matches!(self, Self::Tiered { .. }) }
    pub fn chunk_index_of(&self, id: &str) -> Option<usize> { self.chunks().iter().rposition(|c| c.contains_id(id)) }
    pub fn contains_id(&self, id: &str) -> bool { self.chunk_index_of(id).is_some() }
}

impl Transcript {
    /// Creates a hot transcript with no cold chunks.
    pub fn new(session: String, messages: Vec<Message>) -> Self { Self { session, messages, cold: Packing::Hot, append_proofs: super::transcript::TextAppendTracker::Empty } }
    #[inline] pub fn has_cold(&self) -> bool { self.cold.is_tiered() }
    #[inline] pub fn cold_chunks(&self) -> &[ColdChunk] { self.cold.chunks() }
    pub fn cold_bytes(&self) -> usize { self.cold.chunks().iter().map(ColdChunk::stored_bytes).sum() }
    pub fn cold_message_count(&self) -> usize { self.cold.chunks().iter().map(ColdChunk::msg_count).sum() }
    pub fn total_message_count(&self) -> usize { self.cold_message_count().saturating_add(self.messages.len()) }

    pub fn oldest_id(&self) -> Option<&str> {
        self.cold.chunks().first().map(ColdChunk::first_id).or_else(|| self.messages.first().map(Message::id))
    }

    /// Exact ID membership across hot `self.messages` and all cold chunks (zero decompression).
    pub fn contains_id(&self, id: &str) -> bool {
        self.messages.iter().any(|m| m.id() == id) || self.cold.contains_id(id)
    }

    /// Whether this transcript holds at least one `Message::User` (hot or cold, zero decompression).
    pub fn has_user_message(&self) -> bool {
        self.messages.iter().any(|m| matches!(m, Message::User { .. }))
            || self.cold.chunks().iter().any(|c| !c.user_ids().is_empty())
    }

    /// All `Message::User` IDs across cold chunks and hot `self.messages` (oldest first).
    pub fn user_message_ids(&self) -> Vec<&str> {
        let mut out = Vec::new();
        for c in self.cold.chunks() { out.extend(c.user_ids().iter().map(Box::as_ref)); }
        for m in &self.messages {
            if let Message::User { id, .. } = m { out.push(id.as_str()); }
        }
        out
    }

    /// `Message::User` IDs visible before a staged revert at `boundary` (oldest first).
    /// Matches `boundary` by position in the transcript first, falling back to ID order only
    /// when `boundary` is not currently loaded (`opencode#68219`).
    pub fn visible_user_message_ids(&self, boundary: Option<&str>) -> Vec<&str> {
        let Some(b) = boundary else { return self.user_message_ids() };
        if let Some(pos) = self.messages.iter().position(|m| m.id() == b) {
            let mut out = Vec::new();
            for c in self.cold.chunks() { out.extend(c.user_ids().iter().map(Box::as_ref)); }
            for m in &self.messages[..pos] {
                if let Message::User { id, .. } = m { out.push(id.as_str()); }
            }
            return out;
        }
        let mut out = Vec::new();
        let in_cold = self.cold.contains_id(b);
        for c in self.cold.chunks() {
            let hit = in_cold && c.contains_id(b);
            for id in c.user_ids() {
                if id.as_ref() == b { return out; }
                if !in_cold && id.as_ref() >= b { continue; }
                out.push(id.as_ref());
            }
            if hit { return out; }
        }
        if in_cold { return out; }
        for m in &self.messages[..self.visible_len(Some(b))] {
            if let Message::User { id, .. } = m { out.push(id.as_str()); }
        }
        out
    }

    /// Returns the largest `Message::User`-aligned prefix end `avail` in `1..=raw_avail` leaving
    /// at least `keep_tail.max(1)` hot messages uncompressed at the tail.
    pub fn packable_turn_prefix(&self, keep_tail: usize) -> Option<usize> {
        let raw_avail = self.messages.len().saturating_sub(keep_tail.max(1)).min(usize::from(u16::MAX));
        (1..=raw_avail).rev().find(|&i| matches!(self.messages[i], Message::User { .. }))
    }

    /// Packs **at most one** `~64 KiB` chunk of **complete turns** from the oldest end of
    /// `self.messages`, snapping every cut strictly to a `Message::User` boundary so a turn is
    /// never split across cold/hot and the entire newest turn plus at least `keep_tail` hot
    /// messages remain uncompressed for `0.00 ms` instant tab switching.
    ///
    /// Returns `true` if a chunk was packed (shifting `self.messages` indices from `0`).
    pub fn pack_older_one_chunk(&mut self, keep_tail: usize) -> bool {
        self.pack_older_one_chunk_with_cushion(keep_tail, 0)
    }

    /// Like [`Self::pack_older_one_chunk`], keeping `slack_cushion` spare slots in `self.messages`
    /// when shrinking post-pack capacity (`0` for idle background tabs, small cushion for active).
    pub fn pack_older_one_chunk_with_cushion(&mut self, keep_tail: usize, slack_cushion: usize) -> bool {
        let Some(avail) = self.packable_turn_prefix(keep_tail) else {
            return false;
        };
        let (count, raw) = encode_turns_prefix(&self.messages[..avail]);
        if count == 0 { return false; }
        let Ok(raw_len) = u32::try_from(raw.len()) else { return false; };
        let slice = &self.messages[..count];
        let first_id: Box<str> = slice[0].id().into();
        let last_id: Box<str> = slice[count - 1].id().into();
        let (mut min_s, mut max_s) = (slice[0].id(), slice[0].id());
        let mut ids_w = W::with_capacity(count.saturating_mul(32));
        let mut user_ids = Vec::new();
        for m in slice {
            let id = m.id();
            if id < min_s { min_s = id; }
            if id > max_s { max_s = id; }
            ids_w.s(id);
            if let Message::User { id, .. } = m { user_ids.push(id.as_str().into()); }
        }
        // Allocate every owned buffer BEFORE registering user IDs so registration is immediately
        // paired with `ColdChunkInner` ownership (no leak if anything above returns early).
        let min_id: Box<str> = min_s.into();
        let max_id: Box<str> = max_s.into();
        let ids_packed: Box<[u8]> = ids_w.into_inner().into_boxed_slice();
        let user_ids: Box<[Box<str>]> = user_ids.into_boxed_slice();
        let payload = compress_or_raw(raw);
        register_user_ids(&user_ids);
        let chunk = ColdChunk(Arc::new(ColdChunkInner {
            first_id, last_id, min_id, max_id, ids_packed,
            user_ids, msg_count: count as u16, raw_len, payload,
        }));
        self.cold.step(PackEvent::PushChunk(chunk));
        self.append_proofs.step(super::transcript::AppendEvent::InvalidateMessages(&self.messages[..count]));
        self.messages.drain(..count);
        super::transcript::shrink_messages_slack(&mut self.messages, slack_cushion);
        true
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

    /// Unpacks chunks `idx..` back into `self.messages`. Leaves `self.cold` intact on decode error.
    pub fn unpack_from(&mut self, idx: usize) -> usize {
        self.unpack_suffix(idx, PackEvent::TakeFrom(idx))
    }

    /// Unpacks every cold chunk (Ctrl+F, Jump to message, Fork, Rewind, older HTTP history page).
    pub fn unpack_all(&mut self) -> usize {
        self.unpack_suffix(0, PackEvent::TakeAll)
    }

    /// Drops all cold chunks (used when a bridge replacement discards strictly older history).
    pub fn clear_cold(&mut self) { self.cold.step(PackEvent::Clear); }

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

    /// Unpacks only the cold suffix that intersects or follows any message in `fresh`.
    /// Normal newest-page refreshes (all IDs `>= self.messages[0].id()`) do zero decompression.
    pub(super) fn unpack_for_merge(&mut self, fresh: &[Message]) -> usize {
        let chunks = self.cold.chunks();
        if chunks.is_empty() || fresh.is_empty() { return 0; }
        let first_hot = self.messages.first().map(Message::id);
        let mut earliest: Option<usize> = None;
        for m in fresh {
            let id = m.id();
            if let Some(idx) = chunks.iter().rposition(|c| c.contains_id(id)) {
                earliest = Some(earliest.map_or(idx, |e| e.min(idx)));
            } else if first_hot.is_none_or(|h| id < h) {
                let idx = chunks.iter().position(|c| id <= c.max_id()).unwrap_or(chunks.len() - 1);
                earliest = Some(earliest.map_or(idx, |e| e.min(idx)));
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
        for c in target {
            let Some(msgs) = c.decode() else { return 0; };
            restored.extend(msgs);
        }
        let added = restored.len();
        if added == 0 { return 0; }
        restored.append(&mut self.messages);
        self.messages = restored;
        // Release chunks AFTER `self.messages` holds the restored `Message::User` entries.
        let released = self.cold.step(event);
        drop(released);
        added
    }
}

fn compress_or_raw(raw: Vec<u8>) -> ChunkPayload {
    match compress_smaller(&raw) {
        Some((_, c)) => ChunkPayload::Compressed(c.into_boxed_slice()),
        None => ChunkPayload::Raw(raw.into_boxed_slice()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn decompress(bytes: &[u8], raw_len: usize) -> Option<Vec<u8>> {
    zstd::bulk::decompress(bytes, raw_len).ok().filter(|out| out.len() == raw_len)
}

#[cfg(target_arch = "wasm32")]
fn decompress(bytes: &[u8], raw_len: usize) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut out = Vec::with_capacity(raw_len);
    flate2::read::DeflateDecoder::new(bytes).take(raw_len as u64 + 1).read_to_end(&mut out).ok()?;
    (out.len() == raw_len).then_some(out)
}

/// Encodes one or more **complete turns** from `messages` directly into a single buffer with a
/// 3-byte fixed header (`[COLD_VERSION, count_lo, count_hi]`, zero double copy).
/// Caller guarantees `messages.len() <= u16::MAX` and `messages` ends on a turn boundary.
fn encode_turns_prefix(messages: &[Message]) -> (usize, Vec<u8>) {
    if messages.is_empty() { return (0, Vec::new()); }
    let mut out = W::with_capacity(COLD_CHUNK_TARGET_BYTES.min(8192));
    out.push(COLD_VERSION);
    out.push(0);
    out.push(0);
    let mut count = 0usize;
    while count < messages.len() {
        if count > 0 && out.len() >= COLD_CHUNK_TARGET_BYTES { break; }
        let turn_end = (count + 1..messages.len())
            .find(|&i| matches!(messages[i], Message::User { .. }))
            .unwrap_or(messages.len());
        let mark = out.len();
        for m in &messages[count..turn_end] { write_message(&mut out, m); }
        if count > 0 && out.len() > COLD_CHUNK_MAX_MULTI_BYTES {
            out.truncate(mark);
            break;
        }
        count = turn_end;
    }
    let mut buf = out.into_inner();
    let [lo, hi] = (count as u16).to_le_bytes();
    buf[1] = lo;
    buf[2] = hi;
    (count, buf)
}

fn decode_messages(bytes: &[u8]) -> Option<Vec<Message>> {
    let mut r = R::new(bytes);
    if r.u8()? != COLD_VERSION { return None; }
    let n = usize::from(u16::from_le_bytes([r.u8()?, r.u8()?]));
    let mut out = Vec::with_capacity(n.min(4096));
    for _ in 0..n { out.push(read_message(&mut r)?); }
    r.is_eof().then_some(out)
}

fn write_message(w: &mut W, m: &Message) {
    match m {
        Message::User { id, text } => { w.push(0); w.s(id); w.s(text); }
        Message::Assistant(a) => { w.push(1); write_assistant_core(w, a, true); }
        Message::Note { id, text, failed, step } => { w.push(2); w.s(id); w.s(text); w.b(*failed); write_assistant_core(w, step, true); }
        Message::Compaction(c) => { w.push(3); write_compaction(w, c); }
        Message::Notice(n) => { w.push(4); write_notice_core(w, n, true); }
    }
}

fn read_message(r: &mut R<'_>) -> Option<Message> {
    Some(match r.u8()? {
        0 => Message::User { id: r.s()?, text: r.s()? },
        1 => Message::Assistant(read_assistant_core(r, None, true)?),
        2 => Message::Note { id: r.s()?, text: r.s()?, failed: r.b()?, step: Box::new(read_assistant_core(r, None, true)?) },
        3 => Message::Compaction(read_compaction(r, true)?),
        4 => Message::Notice(read_notice_core(r, true)?),
        _ => return None,
    })
}

pub(super) fn write_compaction(w: &mut W, Compaction { id, status, manual, summary, tokens, native, error, created }: &Compaction) {
    w.s(id);
    w.push(match status { CompactionStatus::Running => 0, CompactionStatus::Completed => 1, CompactionStatus::Failed => 2 });
    w.b(*manual); w.s(summary); write_tokens(w, tokens.as_ref()); w.b(*native);
    w.b(error.is_some());
    if let Some((kind, msg)) = error { w.s(kind); w.s(msg); }
    w.i(*created);
}

pub(super) fn read_compaction(r: &mut R<'_>, strict: bool) -> Option<Compaction> {
    Some(Compaction {
        id: r.s()?,
        status: match r.u8()? {
            0 => CompactionStatus::Running,
            1 => CompactionStatus::Completed,
            2 => CompactionStatus::Failed,
            _ if !strict => CompactionStatus::Failed,
            _ => return None,
        },
        manual: r.b()?, summary: r.s()?, tokens: read_tokens(r)?, native: r.b()?,
        error: if r.b()? { Some((r.s()?, r.s()?)) } else { None },
        created: r.i()?,
    })
}

pub(super) fn write_assistant_core(w: &mut W, a: &Assistant, lossless_cold: bool) {
    let Assistant { id, completed, parts, cost, tokens, created, first_token, streamed, model, agent, cold } = a;
    let empty_cold;
    let AssistantCold { text_phases, error, failure, retry, changed, tokens_overflow: _ } = match cold.as_deref() {
        Some(c) => c,
        None => { empty_cold = AssistantCold::default(); &empty_cold }
    };
    let full_tokens = tokens.get(cold.as_deref());
    w.s(id); w.oi(completed.get());
    w.n(parts.len()); for p in parts { write_part_core(w, p, lossless_cold); }
    if lossless_cold {
        let gens = parts.gens();
        w.n(gens.len()); for &g in gens { w.u64(g); }
        w.n(text_phases.len());
        for &(idx, phase) in text_phases {
            w.n(idx); w.push(match phase { TextPhase::Commentary => 0, TextPhase::FinalAnswer => 1 });
        }
    }
    w.f(*cost); write_tokens(w, full_tokens.as_ref()); w.os(error.as_deref());
    w.b(failure.is_some());
    if let Some(StepError { kind, message, status, retry_after_ms, body }) = failure {
        w.s(kind); w.s(message); w.oi(status.map(i64::from)); w.oi(*retry_after_ms); w.os(body.as_deref());
    }
    w.b(retry.is_some());
    if let Some(Retry { attempt, at, message }) = retry { w.u64(u64::from(*attempt)); w.i(*at); w.s(message); }
    w.i(*created); w.oi(first_token.get()); w.oi(streamed.get());
    write_model(w, model.as_deref()); w.os(agent.as_deref());
    w.n(changed.len()); for c in changed { w.s(c); }
}

pub(super) fn read_assistant_core(
    r: &mut R<'_>,
    preview_version: Option<u8>,
    compress_settled: bool,
) -> Option<Assistant> {
    let (id, completed) = (r.s()?, OptTimestamp::from_option(r.oi()?));
    let mut items = (0..r.n()?).map(|_| read_part_core(r, preview_version, compress_settled)).collect::<Option<Vec<_>>>()?;
    if compress_settled && completed.is_some() {
        for p in &mut items {
            if let Part::Reasoning { text, .. } = p { text.settle(); }
        }
    }
    let (parts, text_phases) = if preview_version.is_none() {
        let gens = (0..r.n()?).map(|_| r.u64()).collect::<Option<Vec<_>>>()?;
        if gens.len() != items.len() { return None; }
        let phases = (0..r.n()?).map(|_| {
            let idx = r.n()?;
            let phase = match r.u8()? { 0 => TextPhase::Commentary, 1 => TextPhase::FinalAnswer, _ => return None };
            Some((idx, phase))
        }).collect::<Option<Vec<_>>>()?;
        (Parts::from_raw(items, gens), phases)
    } else {
        (Parts::from_vec(items), Vec::new())
    };
    let cost = r.f()?;
    let raw_tokens = read_tokens(r)?;
    if preview_version == Some(3) { r.oi()?; }
    let error = r.os()?;
    let failure = if r.b()? {
        let (kind, message, raw_status) = (r.s()?, r.s()?, r.oi()?);
        let status = match raw_status {
            Some(s) => match u16::try_from(s).ok() {
                Some(v) => Some(v),
                None if preview_version.is_some() => None,
                None => return None,
            },
            None => None,
        };
        Some(StepError { kind, message, status, retry_after_ms: r.oi()?, body: r.os()? })
    } else { None };
    let retry = if r.b()? {
        Some(Retry { attempt: u32::try_from(r.u64()?).ok()?, at: r.i()?, message: r.s()? })
    } else { None };
    let (created, first_token, streamed, model, agent) = (
        r.i()?, OptTimestamp::from_option(r.oi()?), OptTimestamp::from_option(r.oi()?),
        read_model(r)?, r.os()?.map(|s| intern_agent(&s)),
    );
    let changed = (0..r.n()?).map(|_| r.s()).collect::<Option<Vec<_>>>()?;
    let mut cold = AssistantCold { text_phases, error, failure, retry, changed, tokens_overflow: None };
    let tokens = PackedTokens::pack_with_cold(raw_tokens, &mut cold);
    Some(Assistant { id, completed, parts, cost, tokens, created, first_token, streamed, model, agent, cold: Assistant::box_cold(cold) })
}

fn write_part_core(w: &mut W, p: &Part, lossless_cold: bool) {
    match p {
        Part::Text { text } => { w.push(0); w.s(text); }
        Part::Reasoning { text, started, completed } => { w.push(1); w.s(&text.as_cow()); w.i(*started); w.oi(completed.get()); }
        Part::Tool(tool) => {
            let ToolPart { id, name, payload, files, status } = &**tool;
            w.push(2); w.s(id); w.s(name);
            w.push(match status { ToolStatus::Pending => 0, ToolStatus::Running => 1, ToolStatus::Completed => 2, ToolStatus::Error => 3 });
            if !lossless_cold { w.s(&tool.title()); }
            write_files(w, files.as_deref().unwrap_or(&[]), (!lossless_cold).then_some(INLINE_MAX));
            payload.write_preview(w);
        }
    }
}

fn read_part_core(
    r: &mut R<'_>,
    preview_version: Option<u8>,
    compress_settled: bool,
) -> Option<Part> {
    Some(match r.u8()? {
        0 => Part::Text { text: r.s()? },
        1 => {
            let raw = r.str_slice()?;
            let started = r.i()?;
            let completed = OptTimestamp::from_option(r.oi()?);
            let text = if compress_settled && completed.is_some() {
                ReasoningText::settled(raw)
            } else {
                ReasoningText::live(raw.to_owned())
            };
            Part::Reasoning { text, started, completed }
        }
        2 => {
            let id: Box<str> = r.str_slice()?.into();
            let name = intern_tool_name(r.str_slice()?);
            let status = match r.u8()? {
                0 => ToolStatus::Pending, 1 => ToolStatus::Running, 2 => ToolStatus::Completed, 3 => ToolStatus::Error,
                _ if preview_version.is_some() => ToolStatus::Error,
                _ => return None,
            };
            let settled = compress_settled && matches!(status, ToolStatus::Completed | ToolStatus::Error);
            if let Some(version) = preview_version {
                let _title = r.str_slice()?;
                if version < 6 {
                    let (files, mut payload) = read_legacy_tool_payload(r, &name)?;
                    if settled { payload.compress_settled(); }
                    let files = (!files.is_empty()).then(|| files.into_boxed_slice());
                    return Some(Part::Tool(Box::new(ToolPart { id, name, payload, files, status })));
                }
            }
            let files = read_files(r)?;
            let (in_raw, meta_raw) = (r.str_slice()?, r.str_slice()?);
            let (content_out, meta_out, err, ran) = (
                r.os()?.map(String::into_boxed_str), r.os()?.map(String::into_boxed_str),
                r.os()?.map(String::into_boxed_str), r.oi()?,
            );
            let payload = ToolPayload::from_preview_settled(&name, in_raw, meta_raw, content_out, meta_out, err, ran, settled);
            let files = (!files.is_empty()).then(|| files.into_boxed_slice());
            Part::Tool(Box::new(ToolPart { id, name, payload, files, status }))
        }
        _ => return None,
    })
}

pub(super) fn write_notice_core(w: &mut W, Notice { id, kind }: &Notice, lossless_cold: bool) {
    w.s(id);
    match kind {
        NoticeKind::Agent { agent, previous } => { w.push(0); w.s(agent); w.os(previous.as_deref()); }
        NoticeKind::Model { model, previous } => { w.push(1); write_model(w, Some(model)); write_model(w, previous.as_deref()); }
        NoticeKind::Moved { directory, previous } if lossless_cold => { w.push(2); w.s(directory); w.os(previous.as_deref()); }
        NoticeKind::Moved { directory, previous: None } => { w.push(2); w.s(directory); }
        NoticeKind::Moved { directory, previous: Some(prev) } => { w.push(11); w.s(directory); w.s(prev); }
        NoticeKind::Instructions { sources } => { w.push(3); w.n(sources.len()); for s in sources { w.s(s); } }
        NoticeKind::Restart => w.push(4),
        NoticeKind::Finished(Finished { agent, subagent, outcome, data, required, shell, child }) => {
            w.push(5); w.os(agent.as_deref()); w.b(*subagent); w.push(outcome_byte(*outcome));
            w.os(data.as_deref()); w.b(*required); w.os(shell.as_deref()); w.os(child.as_deref());
        }
        NoticeKind::Text(t) => { w.push(6); w.s(t); }
        NoticeKind::Idle => w.push(7),
        NoticeKind::Job { id, description, script, required, body } if lossless_cold => {
            w.push(8); w.s(id); w.s(description);
            w.push(match script {
                None => 0, Some(Outcome::Completed) => 1,
                Some(Outcome::Error) => 2, Some(Outcome::Cancelled) => 3,
            });
            w.b(*required); w.os(body.as_deref());
        }
        NoticeKind::Job { id, description, script: None, required, .. } => {
            w.push(if *required { 10 } else { 8 }); w.s(id); w.s(description);
        }
        NoticeKind::Job { id, description, script: Some(outcome), body, .. } => {
            w.push(if body.is_some() { 12 } else { 9 });
            w.s(id); w.s(description); w.push(outcome_byte(*outcome));
            if let Some(body) = body {
                let cap = body.len().min(INLINE_MAX);
                w.s(&body[..body.floor_char_boundary(cap)]);
            }
        }
    }
}

pub(super) fn read_notice_core(r: &mut R<'_>, lossless_cold: bool) -> Option<Notice> {
    let id = r.s()?;
    let kind = match r.u8()? {
        0 => NoticeKind::Agent { agent: r.s()?, previous: r.os()? },
        1 => NoticeKind::Model { model: read_model(r)??, previous: read_model(r)? },
        2 if lossless_cold => NoticeKind::Moved { directory: r.s()?, previous: r.os()? },
        2 => NoticeKind::Moved { directory: r.s()?, previous: None },
        11 if !lossless_cold => NoticeKind::Moved { directory: r.s()?, previous: Some(r.s()?) },
        3 => NoticeKind::Instructions { sources: (0..r.n()?).map(|_| r.s()).collect::<Option<Vec<_>>>()? },
        4 => NoticeKind::Restart,
        5 => NoticeKind::Finished(Finished {
            agent: r.os()?, subagent: r.b()?, outcome: read_outcome(r, lossless_cold)?,
            data: r.os()?, required: r.b()?, shell: r.os()?, child: r.os()?,
        }),
        6 => NoticeKind::Text(r.s()?),
        7 => NoticeKind::Idle,
        8 if lossless_cold => {
            let (id, description) = (r.s()?, r.s()?);
            let script = match r.u8()? {
                0 => None, 1 => Some(Outcome::Completed), 2 => Some(Outcome::Error), 3 => Some(Outcome::Cancelled),
                _ => return None,
            };
            let required = r.b()?;
            let body = if r.b()? { super::notice::cap_job_body(r.str_slice()?) } else { None };
            NoticeKind::Job { id, description, script, required, body }
        }
        tag @ (8 | 10) if !lossless_cold => NoticeKind::Job {
            id: r.s()?, description: r.s()?, script: None, required: tag == 10, body: None,
        },
        tag @ (9 | 12) if !lossless_cold => {
            let (id, description, outcome) = (r.s()?, r.s()?, read_outcome(r, false)?);
            let body = if tag == 12 { super::notice::cap_job_body(r.str_slice()?) } else { None };
            NoticeKind::Job { id, description, script: Some(outcome), required: outcome == Outcome::Error, body }
        }
        _ => return None,
    };
    Some(Notice { id, kind })
}
