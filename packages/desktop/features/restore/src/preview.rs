//! The shown session's first screen, kept in the app's database so the next launch paints it
//! from the boot packet before any server answers (`opencode_kit::model::preview`, a compact
//! binary form decoded without parsing JSON). It's the session's last two turns (what a window
//! opened at the bottom shows, and one scroll step up), at most [`BYTES`]; read up from its end,
//! it's the turn of the place the window keeps ([`crate::places`]) and what follows it, up to
//! [`PLACE_BYTES`], so the next launch draws the place in its first frame. When that stops short
//! of the end, the latest page lands under it with a gap between, which history fills first
//! (`session_pages`: `State::gap`).
//!
//! It's written when it would change what a launch shows: when the shown session settles (its
//! reply finished, a message came or went), when the window's place moves to another turn and
//! holds still ([`preview_place`], as the place is written), and, streaming or not, as the
//! window hides, closes or quits. A streamed token or a scroll step never writes it.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use opencode_kit::model::{CompactionStatus, Message, Part, ToolStatus, Transcript, preview};
use opencode_kit::servers::ServerKey;

use crate::state::{PreviewDebounceEffect, PreviewDebounceEvent, PreviewPollStamp, PreviewRouteDebounce};
use crate::{RestoreHost, RestoreRoute, RestoreVersions};

mod previews;

pub use previews::{Previews, save_departed_session};
use previews::{EncodeGuard, EncodedPreview, KeptOlder, KeptPreview, PreviewEncodeEffect, PreviewEncodeEvent, WorkerOutcome};

/// A preview stays inside the boot record's first read (64 KiB pages).
const BYTES: usize = 48 * 1024;
/// A place's preview: its turn and a few screens under it, not the whole way to the end.
const PLACE_BYTES: usize = 12 * 1024;

/// Maximum open session tabs stashed from the boot packet for synchronous Frame-0 tab switches.
const MAX_BOOT_PREVIEWS: usize = 16;
/// Post-launch window (seconds) after which unconsumed boot-packet previews are dropped so tabs
/// opened later fall back to on-demand SQLite copies instead of pinning boot buffers indefinitely.
pub const BOOT_PREVIEW_TTL_SECS: f64 = 30.0;

/// Content signature `(byte_len, hash)` scoped by `server` for skipping byte-identical writes.
pub(crate) fn payload_sig(server: &str, bytes: &[u8]) -> (usize, u64) {
    let mut h = DefaultHasher::new();
    server.hash(&mut h);
    bytes.hash(&mut h);
    (bytes.len(), h.finish())
}

/// What a session's preview depends on, cheap to take every poll: its transcript's version,
/// which moves on any edit (a message that isn't the last one included), and its messages' stamp.
pub fn stamp(messages: &[Message], version: Option<u64>) -> u64 {
    let mut h = DefaultHasher::new();
    version.hash(&mut h);
    messages.len().hash(&mut h);
    if let Some(last) = messages.last() {
        last.id().hash(&mut h);
        match last {
            Message::Assistant(a) => (a.completed, a.parts.len(), a.has_error()).hash(&mut h),
            Message::Note { failed, step, .. } => (failed, step.completed).hash(&mut h),
            _ => {}
        }
    }
    h.finish()
}

/// The first message of the turn message `at` is in.
fn turn_of(messages: &[Message], at: usize) -> usize {
    if messages.is_empty() {
        return 0;
    }
    messages[..=at.min(messages.len() - 1)].iter().rposition(|m| matches!(m, Message::User { .. })).unwrap_or(0)
}

/// Upper bound on messages cloned per anchor (`place` prefix or transcript tail) onto the
/// background preview worker so scrolling near message 0 of a multi-thousand-message transcript
/// never clones thousands of messages on the UI thread.
const MAX_ASYNC_PREVIEW_CLONE_MESSAGES: usize = 128;

type PreviewPrefix = (Arc<[Message]>, Range<usize>, usize);

/// Returns the bounded `place` prefix range `(base, end, min_count)` (when `turn` precedes the
/// last two turns and its own turn fits within [`MAX_ASYNC_PREVIEW_CLONE_MESSAGES`]) plus the
/// bounded trailing `tail_start` index.
fn bounded_async_preview_ranges(messages: &[Message], turn: Option<usize>) -> (Option<(usize, usize, usize)>, usize) {
    let start = messages
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(i, m)| matches!(m, Message::User { .. }).then_some(i))
        .nth(1)
        .unwrap_or(0);
    let tail_start = messages.len().saturating_sub(MAX_ASYNC_PREVIEW_CLONE_MESSAGES).max(start);
    let prefix = turn.filter(|&t| t < start).and_then(|place| {
        let base = messages[..place].iter().rposition(|m| matches!(m, Message::User { .. })).unwrap_or(place);
        let own = messages[place + 1..].iter().position(|m| matches!(m, Message::User { .. })).map_or(messages.len(), |off| place + 1 + off);
        let min_count = own - base;
        (min_count <= MAX_ASYNC_PREVIEW_CLONE_MESSAGES)
            .then(|| (base, base.saturating_add(MAX_ASYNC_PREVIEW_CLONE_MESSAGES).min(messages.len()), min_count))
    });
    (prefix, tail_start)
}

/// Clones bounded `Arc<[Message]>` slice(s) for [`write_preview_async`], reusing `shared_suffix`
/// (a trailing suffix of `messages`, e.g. from an offline copy scheduled on the same tick) and
/// merging overlapping `prefix`/`tail` ranges without cloning disjoint middle messages.
fn shared_async_preview_slices(
    messages: &[Message],
    turn: Option<usize>,
    shared_suffix: Option<&Arc<[Message]>>,
) -> (Option<PreviewPrefix>, (Arc<[Message]>, usize)) {
    let (prefix_range, tail_start) = bounded_async_preview_ranges(messages, turn);
    let len = messages.len();
    let (tail_arc, tail_base) =
        match shared_suffix.and_then(|s| len.checked_sub(s.len()).filter(|&b| tail_start >= b).map(|b| (s, b))) {
            Some((s, b)) => (Arc::clone(s), b),
            None => {
                let start = prefix_range.filter(|&(_, end, _)| end >= tail_start).map_or(tail_start, |(base, _, _)| base);
                (Arc::from(&messages[start..]), start)
            }
        };
    let prefix = prefix_range.map(|(base, end, min_count)| {
        if base >= tail_base {
            (Arc::clone(&tail_arc), (base - tail_base)..(end - tail_base), min_count)
        } else {
            (Arc::from(&messages[base..end]), 0..(end - base), min_count)
        }
    });
    (prefix, (tail_arc, tail_start - tail_base))
}

/// Serializes the preview's uncompressed wire payload directly from borrowed `messages` (zero
/// message-tree cloning, skipping `> 4 KiB` inline blobs immediately); call
/// [`preview::RawEncoded::finish`] (synchronously or off-UI) to compress.
fn encode_raw(messages: &[Message], turn: Option<usize>) -> preview::RawEncoded {
    let start = messages
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(i, m)| matches!(m, Message::User { .. }).then_some(i))
        .nth(1)
        .unwrap_or(0);
    if let Some(place) = turn.filter(|&t| t < start) {
        // From the turn before the place's, so the place isn't the transcript's first row, which
        // the history's loading look above it would move. The place's turn ends at the next
        // prompt.
        let turn = messages[..place].iter().rposition(|m| matches!(m, Message::User { .. })).unwrap_or(place);
        let own = messages[place + 1..]
            .iter()
            .position(|m| matches!(m, Message::User { .. }))
            .map_or(messages.len(), |off| place + 1 + off);
        if let Some(raw) = preview::encode_prefix_raw_within(&messages[turn..], own - turn, PLACE_BYTES, BYTES) {
            return raw;
        }
    }
    preview::encode_suffix_raw_within(&messages[start..], BYTES)
}

/// Finalizes a serialized preview into `v7` wire bytes: `zstd -1` on native, or uncompressed
/// `CODEC_RAW` on `wasm32` when within `BYTES` (compressing or capping to an empty `v7` payload
/// if a single oversized final message exceeds `BYTES`; previously written `CODEC_DEFLATE` rows
/// remain 100% readable by `preview::decode`).
fn finish_preview(raw: preview::RawEncoded) -> Vec<u8> {
    #[cfg(target_arch = "wasm32")]
    {
        raw.finish_raw_or_compress_within(BYTES)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        raw.finish()
    }
}

/// The preview's bytes: from the start of the turn before the last, trimmed from the front to fit.
/// From `turn`, the place's, instead when that's further up: its turn and the messages after it
/// up to [`PLACE_BYTES`] (the place's turn whole if it alone is more, up to [`BYTES`]).
pub fn encode(messages: &[Message], turn: Option<usize>) -> Vec<u8> {
    finish_preview(encode_raw(messages, turn))
}

/// Retains `id`'s boot-packet preview bytes in memory before stage B drops the boot packet.
pub(crate) fn stash_boot_preview(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    if id.is_empty() || host.has_transcript_on(server, id) || host.restore().boot_previews.len() >= MAX_BOOT_PREVIEWS {
        return;
    }
    let norm = host.normalize_peer_key(server);
    let key = (norm.clone(), id.to_owned());
    if host.restore().boot_previews.contains_key(&key) {
        return;
    }
    let found = host.storage_boot_preview(server.as_str(), id)
        .or_else(|| (norm != *server).then(|| host.storage_boot_preview(norm.as_str(), id)).flatten());
    if let Some((_, bytes)) = found {
        host.restore_mut().boot_previews.insert(key, bytes);
    }
}

fn remove_boot_preview(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) -> Option<(ServerKey, Vec<u8>)> {
    let matched = {
        let bp = &host.restore().boot_previews;
        if bp.is_empty() { return None; }
        bp.keys()
            .find(|(s, i)| i.as_str() == id && s == server)
            .or_else(|| bp.keys().find(|(s, i)| i.as_str() == id && host.same_peer_key(s, server)))
            .cloned()?
    };
    let bp = &mut host.restore_mut().boot_previews;
    let removed = bp.remove(&matched);
    if bp.is_empty() && bp.capacity() > 0 { bp.shrink_to_fit(); }
    removed.map(|bytes| (matched.0, bytes))
}

/// The boot packet's preview of `id`, decoded into its transcript so Frame 0 draws immediately.
/// Returns the normalized server key whose preview was loaded so callers query [`older_on`] directly.
pub(crate) fn take_boot_preview(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) -> Option<ServerKey> {
    let norm = host.normalize_peer_key(server);
    let (stored_server, bytes) = remove_boot_preview(host, &norm, id)
        .or_else(|| host.storage_boot_preview(server.as_str(), id).map(|(_, b)| (norm.clone(), b)))
        .or_else(|| (norm != *server).then(|| host.storage_boot_preview(norm.as_str(), id).map(|(_, b)| (norm.clone(), b))).flatten())?;
    let messages = preview::decode(&bytes)?;
    if messages.is_empty() { return None; }
    let stored_server = host.normalize_peer_key(&stored_server);
    clear_boot_preview(host, &stored_server, id);
    // Only seed `bytes_sig` for current-version rows so legacy v2..=v6 previews upgrade to
    // compressed v7 on their first settled rewrite.
    let bytes_sig = (bytes.first() == Some(&preview::VERSION)).then(|| payload_sig(stored_server.as_str(), &bytes));
    rune::marks::mark("state.preview");
    host.insert_transcript(id.to_owned(), Transcript::new(id.to_owned(), messages));
    let msg_stamp = host.transcript(id).map(|t| stamp(&t.messages, host.transcript_version(id))).unwrap_or_default();
    host.restore().previews.insert_kept(
        host,
        stored_server.as_str(),
        id.to_owned(),
        KeptPreview { stamp: msg_stamp, turn: None, bytes_sig, older: KeptOlder::Unknown },
    );
    Some(stored_server)
}

/// Synchronously decodes any stashed boot preview for `id` on the active server so clicking an
/// open tab paints Frame 0 without waiting on storage or HTTP.
pub fn hydrate_boot_preview(host: &mut dyn RestoreHost, id: &str) -> bool {
    if host.has_transcript(id) { return false; }
    let server = host.active_server();
    let Some(used) = take_boot_preview(host, &server, id) else { return false };
    let older = older_on(host, &used, id);
    host.set_cold_transcript(crate::ColdTranscript { id: id.to_owned(), older });
    true
}

/// Drops any unconsumed boot preview for `(server, id)` once live server messages land.
pub fn clear_boot_preview(host: &mut dyn RestoreHost, server: &ServerKey, id: &str) {
    while remove_boot_preview(host, server, id).is_some() {}
}

/// Drops unconsumed boot previews whose owning server is live/online (`can_drop(server)`) and
/// frees map capacity when empty, preserving offline tabs' sole Frame-0 previews.
pub fn clear_stale_boot_previews(
    host: &mut dyn RestoreHost,
    can_drop: &dyn Fn(&ServerKey) -> bool,
) -> bool {
    let bp = &host.restore().boot_previews;
    let has_any = bp.keys().any(|(srv, _)| can_drop(srv)) || (bp.is_empty() && bp.capacity() > 0);
    if !has_any {
        return false;
    }
    let bp = &mut host.restore_mut().boot_previews;
    let before = bp.len();
    bp.retain(|(srv, _), _| !can_drop(srv));
    if bp.is_empty() && bp.capacity() > 0 {
        bp.shrink_to_fit();
    }
    bp.len() != before
}

/// The turn the shown session's place stands in, when it's read up from its end.
fn place_turn(host: &dyn RestoreHost, id: &str, messages: &[Message]) -> Option<usize> {
    let (row, _) = host.timeline_place(id)?;
    host.timeline_row_message(id, &row).map(|at| turn_of(messages, at))
}

/// Per-server flag (`{ "<server>\n<session>": bool }` for every server, including `sidecar`) for
/// whether a session's preview starts after its first message, in the boot record: [`older_on`].
const OLDER: &str = "rune.preview.older";

/// Whether session `id` on `server` has messages before its preview's first, as the run that wrote
/// the preview saw it. A profile from before this was kept says yes. Explicit scoped `false` rows
/// are returned directly; pre-upgrade bare-`id` rows are read only when the scoped key is missing
/// and no other distinct live server shares that exact `id`.
pub(crate) fn older_on(host: &dyn RestoreHost, server: &ServerKey, id: &str) -> bool {
    let norm = host.normalize_peer_key(server);
    let key = previews::older_entry_key(&norm, id);
    host.storage_json(crate::GLOBAL, OLDER).is_none_or(|v| {
        if let Some(b) = v.get(key.as_str()).and_then(serde_json::Value::as_bool) { return b; }
        v.get(id).and_then(serde_json::Value::as_bool) == Some(true)
            && !host.tabs().iter().any(|t| !t.is_draft && t.id.as_str() == id && !host.same_peer_key(&t.server, &norm))
    })
}

/// Commits an encoded preview to storage and updates `Previews` via `RefCell` (zero `RESTORE`
/// slot bumps), skipping storage writes when the encoded bytes are identical while still restoring
/// `rune.preview.older` if pruned while closed.
fn commit_preview(host: &mut dyn RestoreHost, ep: EncodedPreview) {
    let EncodedPreview { server, id, stamp: msg_stamp, turn, updated, bytes, sig, older } = ep;
    let server_key = previews::normalize_server(host, &server);
    let sig = if server_key.as_str() == server { sig } else { payload_sig(server_key.as_str(), &bytes) };
    let server = server_key.as_str();
    let prev = host.restore().previews.get(host, server, &id);
    let bytes_changed = prev.and_then(|p| p.bytes_sig) != Some(sig);
    let older_changed = match prev.map(|p| p.older) {
        // Re-add if another window or an earlier prune removed `(server, id)` from the global `OLDER` map.
        Some(KeptOlder::Persisted(kept)) if kept == older => {
            !bytes_changed && host.storage_json(crate::GLOBAL, OLDER).is_none_or(|v| v[previews::older_entry_key(&server_key, &id).as_str()].as_bool() != Some(older))
        }
        _ => true,
    };
    if bytes_changed { host.storage_set_preview(server, &id, Some((updated, Arc::from(bytes)))); }
    host.restore().previews.insert_kept(
        host,
        server,
        id.clone(),
        KeptPreview { stamp: msg_stamp, turn, bytes_sig: Some(sig), older: KeptOlder::Persisted(older) },
    );
    // Kept for the sessions that have a tab: a closed one's preview goes with it.
    previews::prune_after_commit(host, server, &id, older, bytes_changed || older_changed, OLDER);
}

/// Drains finished or aborted off-UI preview worker outcomes through
/// [`PreviewEncodeState`](previews::PreviewEncodeState). Returns `true` if any outcome was drained.
fn flush_encoded_previews(host: &mut dyn RestoreHost) -> bool {
    let has_outcomes = &host.restore().previews.has_outcomes;
    if !has_outcomes.load(Ordering::Acquire) || !has_outcomes.swap(false, Ordering::AcqRel) { return false; }
    let ready = std::mem::take(
        &mut *host.restore().previews.outcomes.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let drained = !ready.is_empty();
    for outcome in ready {
        match outcome {
            WorkerOutcome::Finished(ep, token) => {
                if host.restore().previews.step_outcome(host, &ep.server, &ep.id, PreviewEncodeEvent::Finished { token }) == PreviewEncodeEffect::Accept {
                    commit_preview(host, ep);
                }
            }
            WorkerOutcome::Aborted { server, id, token } => {
                host.restore().previews.step_outcome(host, &server, &id, PreviewEncodeEvent::Aborted { token });
            }
        }
    }
    drained
}

/// Synchronously encodes and writes the session's preview (used on window close and app quit,
/// when `now == true`, so shutdown never drops pending previews; window hide uses the async path).
fn write_preview_sync(host: &mut dyn RestoreHost, server: &str, id: &str, msg_stamp: u64, turn: Option<usize>) {
    let norm = previews::normalize_server(host, server);
    if host.restore().previews.get(host, norm.as_str(), id).is_some_and(|p| p.matches(msg_stamp, turn)) {
        host.restore().previews.cancel_pending(host, server, id);
        return;
    }
    let server = norm.as_str();
    let (bytes, older) = {
        let Some(t) = host.transcript(id) else { return };
        let raw = encode_raw(&t.messages, turn);
        // Before the preview's first message: what the transcript holds, or what its server still does.
        let older = raw.count() < t.messages.len() || host.more_above(id);
        (finish_preview(raw), older)
    };
    let sig = payload_sig(server, &bytes);
    let updated = host.session_updated(id).unwrap_or(0);
    commit_preview(host, EncodedPreview { server: server.to_owned(), id: id.to_owned(), stamp: msg_stamp, turn, updated, bytes, sig, older });
}

/// Clones the minimal `Arc`-backed `Message` slice on the UI thread (zero UI-thread `ColdStr`
/// zstd decompression or raw wire encoding) and runs `encode_raw`, finalization (`zstd -1` native
/// reusing the worker's thread-local context, uncompressed `v7` `CODEC_RAW` on `wasm32`), and
/// `payload_sig` off the UI thread on `host.run_background` (used on settled turns, scroll-place
/// dwell, and window hide when `now == false`). Synchronous `encode_raw` stays strictly in
/// [`write_preview_sync`] for close/quit durability.
fn write_preview_async(host: &mut dyn RestoreHost, server: &str, id: &str, msg_stamp: u64, turn: Option<usize>, shared_suffix: Option<&Arc<[Message]>>) {
    let norm = previews::normalize_server(host, server);
    if host.restore().previews.get(host, norm.as_str(), id).is_some_and(|p| p.matches(msg_stamp, turn)) {
        host.restore().previews.cancel_pending(host, server, id);
        return;
    }
    let server = norm.as_str();
    if host.restore().previews.is_encoding(host, server, id, msg_stamp, turn) {
        return;
    }
    let (prefix, tail, total_messages, more_above, updated) = {
        let Some(t) = host.transcript(id) else { return };
        let (prefix, tail) = shared_async_preview_slices(&t.messages, turn, shared_suffix);
        let more_above = host.more_above(id);
        (prefix, tail, t.messages.len(), more_above, host.session_updated(id).unwrap_or(0))
    };
    let wake = host.waker();
    let (server_owned, id_owned) = (server.to_owned(), id.to_owned());
    let (token, outcomes, has_outcomes) = host.restore().previews.start_encode(host, &server_owned, &id_owned, msg_stamp, turn);
    let guard = EncodeGuard { server: server_owned.clone(), id: id_owned.clone(), token, completed: false, outcomes, has_outcomes, wake };
    host.run_background(Box::new(move || {
        let raw = prefix
            .and_then(|(msgs, range, min_count)| preview::encode_prefix_raw_within(&msgs[range], min_count, PLACE_BYTES, BYTES))
            .unwrap_or_else(|| preview::encode_suffix_raw_within(&tail.0[tail.1..], BYTES));
        let older = raw.count() < total_messages || more_above;
        let bytes = finish_preview(raw);
        let sig = payload_sig(&server_owned, &bytes);
        guard.finish(EncodedPreview { server: server_owned, id: id_owned, stamp: msg_stamp, turn, updated, bytes, sig, older });
    }));
}

/// Whether session `id` is still actively running (between agent steps, running tools,
/// streaming, or compacting): skips intermediate preview/copy rewrites until the turn settles.
fn is_busy(host: &dyn RestoreHost, id: &str, messages: &[Message]) -> bool {
    if host.is_session_busy(id) {
        return true;
    }
    match messages.last() {
        Some(Message::Assistant(a)) => {
            (a.completed.is_none() && !a.has_error())
                || a.parts.iter().any(|p| matches!(p, Part::Tool(t) if matches!(t.status, ToolStatus::Pending | ToolStatus::Running)))
        }
        Some(Message::Note { step, .. }) => {
            step.completed.is_none()
                || step.parts.iter().any(|p| matches!(p, Part::Tool(t) if matches!(t.status, ToolStatus::Pending | ToolStatus::Running)))
        }
        Some(Message::Compaction(c)) => c.status == CompactionStatus::Running,
        _ => false,
    }
}

/// The shown session's place moved and held still (`places`): its preview runs from the
/// place's turn now. Not while busy/streaming, and not while the transcript is still the boot
/// record's.
pub fn preview_place(host: &mut dyn RestoreHost) {
    if host.active_session_id().is_none_or(|id| host.transcript(id).is_none()) { return; }
    let RestoreRoute::Session { server, id } = host.route() else { return };
    let (msg_stamp, turn) = {
        let Some(t) = host.transcript(&id) else { return };
        // Nor while history fills the gap under a place's preview: the transcript has a hole.
        if is_busy(host, &id, &t.messages) || t.messages.is_empty() || host.is_cold_transcript(&id) || host.has_pages_gap(&id) {
            return;
        }
        let msg_stamp = stamp(&t.messages, host.transcript_version(&id));
        let turn = place_turn(host, &id, &t.messages);
        if host.restore().previews.get(host, server.as_str(), &id).is_some_and(|p| p.matches(msg_stamp, turn)) {
            host.restore().previews.cancel_pending(host, server.as_str(), &id);
            return;
        }
        (msg_stamp, turn)
    };
    write_preview_async(host, server.as_str(), &id, msg_stamp, turn, None);
}

enum CopyWork {
    Sync(Vec<u8>),
    Async(Arc<[Message]>),
}

fn flush_open_tab_previews(host: &mut dyn RestoreHost, skip: Option<(&ServerKey, &str)>) {
    let active_server = host.active_server();
    for tab in host.tabs() {
        if tab.is_draft
            || !host.same_peer_key(&tab.server, &active_server)
            || skip.is_some_and(|(s, id)| id == tab.id.as_str() && host.same_peer_key(s, &tab.server))
        { continue; }
        let next = {
            let Some(t) = host.transcript(&tab.id) else { continue };
            if t.messages.is_empty() || host.is_cold_transcript(&tab.id) || host.has_pages_gap(&tab.id) { continue; }
            let msg_stamp = stamp(&t.messages, host.transcript_version(&tab.id));
            let turn = place_turn(host, &tab.id, &t.messages);
            if host.restore().previews.get(host, tab.server.as_str(), &tab.id).is_some_and(|p| p.matches(msg_stamp, turn)) {
                host.restore().previews.cancel_pending(host, tab.server.as_str(), &tab.id);
                None
            } else {
                Some((msg_stamp, turn))
            }
        };
        if let Some((msg_stamp, turn)) = next {
            write_preview_sync(host, tab.server.as_str(), &tab.id, msg_stamp, turn);
        }
    }
}

/// Cheap O(1) check whether a live settled session has an unpersisted copy waiting to encode.
fn live_copy_due(host: &dyn RestoreHost, server: &ServerKey, id: &str) -> bool {
    if !host.same_peer_key(server, &host.active_server()) { return false; }
    let Some(t) = host.transcript(id) else { return false };
    if t.messages.is_empty() || host.has_pages_gap(id) || is_busy(host, id, &t.messages) { return false; }
    let cold = host.is_cold_transcript(id) || (t.has_cold() && t.messages.len() < crate::copies_ops::MESSAGES);
    if cold { return false; }
    let msg_stamp = stamp(&t.messages, host.transcript_version(id));
    crate::copies_ops::copy_due(host, server, id, msg_stamp, false)
}

/// Encodes and stores/queues a live settled session when leaving it on the exact tick it settled
/// (before a worker populated `deferred`) or when flushing an unlanded worker on close/quit.
fn flush_live_session_copy(host: &mut dyn RestoreHost, server: &ServerKey, id: &str, sync: bool) {
    if !host.same_peer_key(server, &host.active_server()) { return; }
    let work = {
        let Some(t) = host.transcript(id) else { return };
        if t.messages.is_empty() || host.has_pages_gap(id) || is_busy(host, id, &t.messages) { return; }
        let cold = host.is_cold_transcript(id) || (t.has_cold() && t.messages.len() < crate::copies_ops::MESSAGES);
        if cold { return; }
        let msg_stamp = stamp(&t.messages, host.transcript_version(id));
        if !crate::copies_ops::copy_due(host, server, id, msg_stamp, sync) { return; }
        if sync {
            rune::marks::mark("state.copy.encode");
            let bytes = crate::copies_ops::encode(&t.messages);
            rune::marks::mark("state.copy.encoded");
            (msg_stamp, CopyWork::Sync(bytes))
        } else {
            (msg_stamp, CopyWork::Async(Arc::from(crate::copies_ops::encode_slice(&t.messages))))
        }
    };
    match work.1 {
        CopyWork::Sync(bytes) => crate::copies_ops::store_or_defer(host, server, id, work.0, bytes, true),
        CopyWork::Async(messages) => crate::copies_ops::queue_encode(host, server.clone(), id.to_owned(), work.0, messages),
    }
}

/// Returns the active `(server, id)` when `poll_preview(..., true)` is about to synchronously
/// encode a strictly newer stamp than its buffered `deferred` copy (avoiding a double write on
/// quit/close).
fn active_superseding_deferred<'a>(
    host: &dyn RestoreHost,
    current_route: Option<&'a (ServerKey, String)>,
) -> Option<(&'a ServerKey, &'a str)> {
    let (server, id) = current_route?;
    if host.active_session_id() != Some(id.as_str()) { return None; }
    let deferred_stamp = host.restore().copies.deferred_stamp(host, server, id)?;
    let t = host.transcript(id)?;
    if t.messages.is_empty() || host.has_pages_gap(id) || is_busy(host, id, &t.messages) { return None; }
    let cold = host.is_cold_transcript(id) || (t.has_cold() && t.messages.len() < crate::copies_ops::MESSAGES);
    if cold { return None; }
    let msg_stamp = stamp(&t.messages, host.transcript_version(id));
    (msg_stamp != deferred_stamp && crate::copies_ops::copy_due(host, server, id, msg_stamp, true)).then_some((server, id.as_str()))
}

fn active_preview_work(
    host: &dyn RestoreHost,
    current_route: Option<&(ServerKey, String)>,
    now: bool,
) -> Option<(u64, Option<usize>, bool, Option<CopyWork>)> {
    let id = host.active_session_id()?;
    let t = host.transcript(id)?;
    let busy = is_busy(host, id, &t.messages);
    // A transcript with a gap under a place's preview keeps the preview and copy it came from.
    if (busy && !now) || t.messages.is_empty() || host.has_pages_gap(id) {
        return None;
    }
    let msg_stamp = stamp(&t.messages, host.transcript_version(id));
    // The session's copy for reading it later (`copies`), once it has settled.
    // A transcript that's still the boot record's two turns would overwrite a fuller copy.
    let cold = host.is_cold_transcript(id) || (t.has_cold() && t.messages.len() < crate::copies_ops::MESSAGES);
    let route_server = current_route.filter(|(_, rid)| rid == id).map(|(s, _)| s);
    // The place is read as the messages change and as the window hides, closes or quits; as
    // it moves, `preview_place` keeps up.
    let kept = route_server.and_then(|srv| host.restore().previews.get(host, srv.as_str(), id));
    let turn = if now || kept.is_none_or(|k| k.stamp != msg_stamp) {
        place_turn(host, id, &t.messages)
    } else {
        kept.and_then(|k| k.turn)
    };
    let matches_kept = kept.is_some_and(|k| k.matches(msg_stamp, turn));
    if matches_kept && let Some(srv) = route_server {
        host.restore().previews.cancel_pending(host, srv.as_str(), id);
    }
    let pending = !now
        && !matches_kept
        && route_server.is_some_and(|srv| host.restore().previews.is_encoding(host, srv.as_str(), id, msg_stamp, turn));
    let needs_preview = route_server.is_some() && !matches_kept && !pending;
    let copy = (!busy
        && !cold
        && route_server.is_some_and(|srv| crate::copies_ops::copy_due(host, srv, id, msg_stamp, now)))
    .then(|| {
        if now {
            rune::marks::mark("state.copy.encode");
            let bytes = crate::copies_ops::encode(&t.messages);
            rune::marks::mark("state.copy.encoded");
            CopyWork::Sync(bytes)
        } else {
            let slice = if needs_preview {
                let copy_start = t.messages.len().saturating_sub(crate::copies_ops::MESSAGES);
                let start = bounded_async_preview_ranges(&t.messages, turn)
                    .0
                    .filter(|&(_, end, _)| end >= copy_start)
                    .map_or(copy_start, |(base, _, _)| base.min(copy_start));
                &t.messages[start..]
            } else {
                crate::copies_ops::encode_slice(&t.messages)
            };
            CopyWork::Async(Arc::from(slice))
        }
    });
    if !needs_preview && copy.is_none() {
        return None;
    }
    Some((msg_stamp, turn, needs_preview, copy))
}

/// Computes a steady-state poll stamp only when the active session has a tracked
/// `transcript_version` (`Some`), so hosts without transcript version tracking or unloaded
/// transcripts never short-circuit on `None`. When `liveness_unchanged` is `true` and
/// `(v.route, v.checkout, transcript_ver)` match the cached `preview_poll_stamp`, returns the
/// cached stamp directly without calling `host.is_session_busy(id)`.
fn compute_preview_poll_stamp(
    host: &dyn RestoreHost,
    v: RestoreVersions,
    liveness_unchanged: bool,
) -> Option<PreviewPollStamp> {
    let id = host.active_session_id()?;
    let transcript_ver = host.transcript_version(id)?;
    if liveness_unchanged
        && let Some(prev) = host.restore().preview_poll_stamp.get()
        && prev.route_ver == v.route
        && prev.checkout_ver == v.checkout
        && prev.transcript_ver == transcript_ver
    {
        return Some(prev);
    }
    Some(PreviewPollStamp {
        route_ver: v.route,
        checkout_ver: v.checkout,
        transcript_ver,
        busy: host.is_session_busy(id),
        cold: host.is_cold_transcript(id),
        has_gap: host.has_pages_gap(id),
    })
}

/// Keeps the shown session's preview current: when it settles, or (`now`) whatever it's doing,
/// as the window hides, closes or quits. Also manages offline `rune.copy` writes: encodes `v7`
/// compressed bytes on settle, defers repeat SQLite writes for 120 s per session, and flushes
/// buffered bytes directly on tab switch/close, cross-server switch, or `now`.
pub fn poll_preview(host: &mut dyn RestoreHost, now: bool) {
    let versions = host.restore_versions();
    poll_preview_with(host, now, versions);
}

/// Like [`poll_preview`], using [`crate::persist::RestoreSideHost`]'s liveness version tuple to
/// skip `is_session_busy(id)` when route, checkout, transcript, and liveness versions hold.
pub fn poll_preview_side(host: &mut dyn crate::persist::RestoreSideHost, now: bool) {
    let versions = host.restore_versions();
    poll_preview_with_side(host, now, versions);
}

pub(crate) fn poll_preview_with(
    host: &mut dyn RestoreHost,
    now: bool,
    versions: Option<RestoreVersions>,
) {
    let _ = poll_preview_inner(host, now, versions, None);
}

enum LivenessUpdate {
    Unchanged,
    Set(Option<[u64; 9]>),
}

pub(crate) fn poll_preview_with_side(
    host: &mut dyn crate::persist::RestoreSideHost,
    now: bool,
    versions: Option<RestoreVersions>,
) {
    if now {
        host.set_cached_preview_liveness_ver(None);
        let _ = poll_preview_inner(host.as_restore_host_mut(), true, versions, None);
        return;
    }
    let liveness = host
        .preview_liveness_ver()
        .map(|cur| (cur, host.cached_preview_liveness_ver()));
    if let LivenessUpdate::Set(next_liveness) =
        poll_preview_inner(host.as_restore_host_mut(), false, versions, liveness)
    {
        host.set_cached_preview_liveness_ver(next_liveness);
    }
}

fn poll_preview_inner(
    host: &mut dyn RestoreHost,
    now: bool,
    versions: Option<RestoreVersions>,
    liveness: Option<([u64; 9], Option<[u64; 9]>)>,
) -> LivenessUpdate {
    if flush_encoded_previews(host) {
        host.restore().preview_poll_stamp.set(None);
    }
    crate::copies_ops::flush_encoded(host, now);
    let route_ver = versions.map(|v| v.route);
    let mut steady_stamp = None;
    let is_deferred_clean = |h: &dyn RestoreHost| {
        !h.restore().copies.has_deferred()
            || h.active_session_id().is_some_and(|id| {
                let srv = h.active_server();
                !h.restore().copies.has_trimmable_deferred(Some((&srv, id)), h.clock(), false, |a, b| h.same_peer_key(a, b))
            })
    };
    let deferred_clean = is_deferred_clean(host);
    let liveness_unchanged = liveness.is_some_and(|(cur, cached)| cached == Some(cur));
    if !now
        && let Some(v) = versions
        && deferred_clean
        && matches!(host.restore().preview_debounce.get(), PreviewRouteDebounce::Settled { route_ver } if route_ver == v.route)
        && let Some(poll_stamp) = compute_preview_poll_stamp(host, v, liveness_unchanged)
    {
        if host.restore().preview_poll_stamp.get() == Some(poll_stamp) {
            return match liveness {
                Some((cur, cached)) if cached != Some(cur) => LivenessUpdate::Set(Some(cur)),
                _ => LivenessUpdate::Unchanged,
            };
        }
        steady_stamp = Some(poll_stamp);
    } else if now {
        host.restore().preview_poll_stamp.set(None);
    }
    let clock = host.clock();
    let mut pd = host.restore().preview_debounce.get();
    let effect = pd.step(PreviewDebounceEvent::Poll { route_ver, now: clock, force: now });
    host.restore().preview_debounce.set(pd);
    let current_route = match host.route() {
        RestoreRoute::Session { server, id } => Some((server, id)),
        _ => None,
    };
    let (defer_incoming, flush_departed_live) = match effect {
        PreviewDebounceEffect::Run { flush_departed_live } => (false, flush_departed_live),
        PreviewDebounceEffect::DeferIncoming { flush_departed_live } => (true, flush_departed_live),
    };
    if let Some((prev_server, prev_id)) = crate::copies_ops::track_shown(host, current_route.as_ref()) {
        // Flush any pre-encoded `v7` copy directly (survives tab-close eviction & server swap).
        if host.restore().copies.has_deferred() {
            crate::copies_ops::flush_deferred_session(host, &prev_server, &prev_id);
        }
        // Catch a turn that settled on the exact tick of switching away (if transcript is live).
        // During rapid tab switching (`!flush_departed_live`), record dirty departed sessions
        // without cloning messages so they encode once the route settles or on urgent close/quit.
        if flush_departed_live {
            flush_live_session_copy(host, &prev_server, &prev_id, now);
        } else if live_copy_due(host, &prev_server, &prev_id) {
            host.restore().copies.note_dirty_departed(host, prev_server, prev_id);
        }
    }
    let skip = if now { active_superseding_deferred(host, current_route.as_ref()) } else { None };
    crate::copies_ops::flush_due_deferred(host, current_route.as_ref(), now, skip);
    if defer_incoming {
        host.restore().preview_poll_stamp.set(None);
        return LivenessUpdate::Set(None);
    }
    for (srv, id) in host.restore().copies.take_dirty_departed() {
        if current_route.as_ref().is_none_or(|(cs, ci)| !host.same_peer_key(cs, &srv) || *ci != id) {
            flush_live_session_copy(host, &srv, &id, now);
        }
    }
    if now {
        let active = current_route.as_ref().map(|(s, i)| (s, i.as_str()));
        if host.restore().copies.has_pending() {
            let pending: Vec<(ServerKey, String)> = host
                .restore()
                .copies
                .pending_iter()
                .filter(|(id, srv)| active.is_none_or(|(s, a)| a != *id || !host.same_peer_key(s, *srv)))
                .map(|(id, srv)| (srv.clone(), id.to_owned()))
                .collect();
            for (srv, id) in pending {
                flush_live_session_copy(host, &srv, &id, true);
            }
        }
        flush_open_tab_previews(host, active);
    }

    let active_work = active_preview_work(host, current_route.as_ref(), now);
    if let Some((msg_stamp, turn, needs_preview, copy)) = active_work
        && let RestoreRoute::Session { server, id } = host.route()
    {
        if needs_preview {
            if now {
                write_preview_sync(host, server.as_str(), &id, msg_stamp, turn);
            } else {
                let shared = match &copy { Some(CopyWork::Async(m)) => Some(m), _ => None };
                write_preview_async(host, server.as_str(), &id, msg_stamp, turn, shared);
            }
        }
        match copy {
            Some(CopyWork::Sync(bytes)) => crate::copies_ops::store_or_defer(host, &server, &id, msg_stamp, bytes, true),
            Some(CopyWork::Async(messages)) => crate::copies_ops::queue_encode(host, server, id, msg_stamp, messages),
            None => {}
        }
    }
    if !now
        && let Some(v) = versions
        && is_deferred_clean(host)
        && matches!(host.restore().preview_debounce.get(), PreviewRouteDebounce::Settled { route_ver } if route_ver == v.route)
    {
        let next_stamp = steady_stamp.or_else(|| compute_preview_poll_stamp(host, v, false));
        host.restore().preview_poll_stamp.set(next_stamp);
        return LivenessUpdate::Set(next_stamp.and_then(|_| liveness.map(|(cur, _)| cur)));
    }
    LivenessUpdate::Unchanged
}
