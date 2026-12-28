//! A transcript never skips messages (`packages/client/src/solid/data.ts` `session.message.sync`,
//! opencode#66035; the rules under "Transcript reads" in `packages/app/AGENTS.md`).
//!
//! The newest page is read again on every reconnect of the event stream. When more than a page
//! arrived while its events were missed, that page does not reach the loaded messages: joined to
//! them by id it would leave the messages between out, and nothing would show the reader that
//! they are missing. So it is held, and older pages are read until they meet what is loaded
//! ([`Bridge`]); after a longer absence the loaded messages go and only the newest stay, as on a
//! first read. A loaded message that was still running when its events were missed is read
//! again by itself.

use opencode_kit::model::{CompactionStatus, Message, Part, ToolStatus, Transcript};
use opencode_kit::wire_error::{WireError, WireKind};
use opencode_runtime::machines::pages::{Place, Reach, page_reach};
use rune::time::Instant;

use super::machines::{Bridge, BridgeEffect, BridgeEvent, HistoryEvent};
use super::{Job, Key, OwnedMessages, OwnedPage, Page};
use crate::{App, Route};

/// Which read a page answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ReadOf {
    /// The session's newest messages.
    #[default]
    Newest,
    /// The messages before this cursor.
    Before(String),
    /// One message, read again.
    One,
}

impl ReadOf {
    pub(super) fn of(cursor: Option<&str>, one: bool) -> Self {
        match cursor {
            None => Self::Newest,
            Some(_) if one => Self::One,
            Some(cursor) => Self::Before(cursor.to_owned()),
        }
    }
}

/// A newest page held back while older pages are read toward the loaded messages.
pub(super) struct Held {
    bridge: Bridge,
    /// The newest page as it landed.
    newest: Page,
    /// Every message read so far, oldest first.
    messages: Vec<Message>,
}

impl Held {
    pub(super) fn awaits(&self, cursor: &str) -> bool {
        matches!(&self.bridge, Bridge::Reading { cursor: awaited, .. } if awaited == cursor)
    }

    pub(super) fn user_ids(&self) -> Vec<String> {
        self.messages.iter().filter_map(|m| match m { Message::User { id, .. } => Some(id.clone()), _ => None }).collect()
    }
}

impl super::State {
    pub(super) fn evict_ready_and_bridges(&mut self, keep: impl Fn(&str) -> bool, sync_drop: bool) {
        let mut dropped = Vec::new();
        if let Some(pool) = &self.pool {
            pool.tabs_ver.set(u64::MAX);
            pool.with_queue_mut((), |q| {
                super::ready::evict_unkept(&mut q.ready, &keep, &mut dropped);
                q.protected_tabs.retain(|id| keep(id));
                q.bridge_users.retain(|id, _| keep(id));
            });
        }
        let dropped_bridges: Vec<_> = self.bridges.extract_if(|id, _| !keep(id)).map(|(_, h)| h).collect();
        if sync_drop { drop((dropped, dropped_bridges)); }
        else if !dropped.is_empty() || !dropped_bridges.is_empty() { opencode_ui::drop_off_ui((dropped, dropped_bridges)); }
        self.gaps.retain(|id, _| keep(id));
        self.page_tails.retain(|id, _| keep(id));
        self.cursor_recovered.retain(|id| keep(id));
        self.revert_replace.retain(|id, _| keep(id));
    }

    pub(super) fn insert_bridge(&mut self, id: String, held: Held) {
        let uids = held.user_ids();
        self.bridges.insert(id.clone(), held);
        if let Some(pool) = &self.pool { pool.set_bridge_users(id, uids); }
    }
    pub(super) fn remove_bridge(&mut self, id: &str) -> Option<Held> {
        let removed = self.bridges.remove(id);
        if removed.is_some() && let Some(pool) = &self.pool { pool.remove_bridge_users(id); }
        removed
    }

    /// Disjoint container/metadata heap bytes of held reconnect bridges (excluding message bodies).
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn bridge_overhead_bytes(&self) -> usize {
        let bucket = size_of::<String>() + size_of::<Held>() + 1;
        let mut total = self.bridges.capacity().saturating_mul(bucket);
        for (k, h) in &self.bridges {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(h.newest.key.id.capacity())
                .saturating_add(h.newest.cursor.as_ref().map_or(0, String::capacity))
                .saturating_add(h.newest.stubs.capacity().saturating_mul(size_of::<crate::context_window::Stub>()))
                .saturating_add(h.newest.images.capacity().saturating_mul(size_of::<crate::attachments::PreparedImage>()))
                .saturating_add(h.messages.capacity().saturating_mul(size_of::<Message>()));
        }
        total
    }

    /// Iterates every message currently held back inside active reconnect bridges.
    pub(crate) fn bridge_messages(&self) -> impl Iterator<Item = &Message> {
        self.bridges.values().flat_map(|h| h.messages.iter())
    }
}

/// How many loaded messages that were still running are read again after one read.
const REFRESH: usize = 16;

impl App {
    /// Shows a sole-owner [`OwnedPage`] delivered from the worker or taken from `Pages::ready`,
    /// moving its messages (or worker-prepared `Transcript`) directly with zero `Vec<Message>` clone.
    pub(super) fn show_page_owned(&mut self, owned: OwnedPage, from_cache: bool, tx: &mut rune::Tx) {
        rune::Tracked::untracked(&self.pages).sync_protected_tabs(
            rune::Tracked::version(&self.tabs),
            crate::servers::runtime::active(self),
            rune::Tracked::untracked(&self.tabs),
        );
        let (page, msgs) = owned.into_parts();
        self.show_page_with(&page, Some(msgs), from_cache, tx);
    }

    /// A page landed: into the transcript, unless it has to wait for the pages between it and
    /// the loaded messages.
    pub(super) fn merge_page(&mut self, page: &Page, owned: Option<OwnedMessages>, from_cache: bool, tx: &mut rune::Tx) {
        let id = page.key.id.clone();
        match &page.read_of {
            ReadOf::One => {
                let messages = owned.map_or_else(|| page.messages.clone(), OwnedMessages::into_vec);
                self.transcript_edits.edit(&mut self.transcripts, &id, |t| {
                    let from = t.merge_from(messages);
                    ((from != usize::MAX).then_some(from), ())
                });
            }
            ReadOf::Before(cursor) if self.pages.bridges.get(&id).is_some_and(|h| h.awaits(cursor)) => {
                let Some(held) = self.pages.remove_bridge(&id) else { return };
                let mut messages = owned.map_or_else(|| page.messages.clone(), OwnedMessages::into_vec);
                // The queue coalesces identical cursor reads. Only the raw page belongs
                // to history; decide continuity before history can insert any of its IDs.
                let shared = self.pages.awaits_history(&id, cursor).then(|| messages.clone());
                messages.extend(held.messages);
                let meets = self.newest_page_reach(&id, &messages) == Reach::Joined;
                if let Some(raw) = shared {
                    self.merge_joined_with(page, Some(OwnedMessages::Raw(raw)), from_cache, true, tx);
                }
                self.step_bridge(Some(&held.bridge), held.newest, messages, BridgeEvent::Landed { meets, cursor: page.cursor.clone() }, tx);
            }
            ReadOf::Before(cursor) if self.pages.awaits_history(&id, cursor) => {
                if !self.pages.bridges.contains_key(&id) { self.pages.cursor_recovered.remove(&id); }
                self.merge_joined(page, owned, from_cache, tx);
            }
            ReadOf::Before(_) => {}
            ReadOf::Newest => {
                // A newer read takes the place of one still on its way to the loaded messages.
                self.pages.remove_bridge(&id);
                if page.cursor.is_none() {
                    self.pages.cursor_recovered.remove(&id);
                }
                let cold = self.launch.cold_transcripts.contains_key(&id);
                let cur_epoch = self.pages.pool.as_ref().map_or(0, super::Pages::epoch);
                let stale_cache = !page.explicit_open
                    || (from_cache && (page.epoch != cur_epoch || self.page_key(&id).updated > page.key.updated));
                let revert_stale = if stale_cache { None } else { self.pages.revert_replace.remove(&id) };
                let slice = owned.as_ref().map_or(page.messages.as_slice(), OwnedMessages::as_slice);
                if let Some(drop_ids) = revert_stale {
                    let fresh_ids: std::collections::HashSet<&str> = slice.iter().map(Message::id).collect();
                    self.transcript_edits.edit(&mut self.transcripts, &id, |t| {
                        let had_cold = t.has_cold();
                        t.clear_cold();
                        let before = t.messages.len();
                        t.messages.retain(|m| !drop_ids.contains(m.id()) || fresh_ids.contains(m.id()));
                        ((had_cold || t.messages.len() != before).then_some(0), ())
                    });
                } else if !cold && !stale_cache
                    && self.newest_page_reach(&id, slice).needs_bridge(page.cursor.is_some())
                {
                    let messages = owned.map_or_else(|| page.messages.clone(), OwnedMessages::into_vec);
                    let meta = Page {
                        epoch: page.epoch,
                        explicit_open: page.explicit_open,
                        key: page.key.clone(),
                        messages: Vec::new(),
                        cursor: page.cursor.clone(),
                        stubs: page.stubs.clone(),
                        asked: page.asked,
                        history: page.history,
                        read_of: page.read_of.clone(),
                        images: page.images.clone(),
                        bytes: page.bytes,
                        read: page.read.clone(),
                    };
                    return self.step_bridge(None, meta, messages, BridgeEvent::Apart { cursor: page.cursor.clone() }, tx);
                }
                if !stale_cache && !from_cache { self.pages.cursor_recovered.remove(&id); }
                let first_id = slice.first().map(|m| m.id().to_owned());
                self.merge_joined(page, owned, from_cache, tx);
                self.read_unsettled(&page.key, first_id.as_deref());
            }
        }
    }

    /// Steps the bridge of `newest`'s session; `messages` is every message read for it so far.
    fn step_bridge(&mut self, state: Option<&Bridge>, newest: Page, messages: Vec<Message>, event: BridgeEvent, tx: &mut rune::Tx) {
        let id = newest.key.id.clone();
        // What stays above the pages read, when they replace the loaded messages.
        let above = match &event {
            BridgeEvent::Apart { cursor } | BridgeEvent::Landed { cursor, .. } => cursor.clone(),
        };
        let (next, effects) = Bridge::step(state, event);
        let mut landed = None;
        for effect in effects {
            match effect {
                BridgeEffect::Read { cursor, limit } => {
                    if let Some(pool) = &self.pages.pool { pool.bridge(newest.key.clone(), cursor, limit); }
                }
                BridgeEffect::Join => landed = Some(false),
                BridgeEffect::Replace => landed = Some(true),
            }
        }
        match (next, landed) {
            (Some(bridge), _) => {
                self.pages.insert_bridge(id, Held { bridge, newest, messages });
            }
            (None, Some(replace)) => {
                // Partial success must not re-arm the invalid-cursor retry at each step.
                self.pages.cursor_recovered.remove(&id);
                self.finish_bridge(newest, messages, replace, above, None, tx);
            }
            (None, None) => {}
        }
    }

    fn finish_bridge(
        &mut self,
        newest: Page,
        messages: Vec<Message>,
        replace: bool,
        above: Option<String>,
        failed_at: Option<Instant>,
        tx: &mut rune::Tx,
    ) {
        let id = newest.key.id.clone();
        let anchor = self.transcript_edits.gap_anchor(&id).map(str::to_owned);
        self.transcript_edits.clear_gap_anchor(&id);
        // What is newer than everything read stays (a live delta, a prompt just sent, or any
        // post-gap live SSE arrival including timestamp-less notices); the loaded messages before
        // the pages go when the pages do not reach them.
        if replace && !messages.is_empty() && let Some(t) = self.transcripts.get_mut(&id) {
            let anchor_hot_start = anchor.as_deref().and_then(|anc| {
                t.hot_index_of(anc)
                    .map(|cut| cut + 1)
                    .or_else(|| t.cold.contains_id(anc).then_some(0))
            });
            t.clear_cold();
            let fetched_ids: std::collections::HashSet<&str> = messages.iter().map(Message::id).collect();
            let max_hit = messages.iter().filter_map(|m| t.hot_index_of(m.id())).max();
            let last_ts = messages
                .iter()
                .rev()
                .find_map(message_created_ms)
                .or_else(|| newest.stubs.iter().map(|s| s.created).filter(|&c| c > 0).max());
            let echoes = &self.composer_ext.attach.echoes;
            let mut idx = 0usize;
            t.messages.retain(|m| {
                let i = idx;
                idx += 1;
                fetched_ids.contains(m.id())
                    || echoes.iter().any(|(s, mid, _)| s.as_str() == id.as_str() && mid.as_str() == m.id())
                    || match anchor_hot_start {
                        Some(start) => i >= start,
                        None => match max_hit {
                            Some(cut) => i > cut,
                            None => message_created_ms(m).zip(last_ts).is_some_and(|(mc, lc)| mc > lc),
                        },
                    }
            });
            t.bump_structural_rev();
        }
        if replace {
            // Clear detached/returning scroll state before `merge_joined` so it cannot settle or
            // land against an evicted row.
            let was_far = rune::Tracked::untracked(&self.timeline_fx.ends).is_far_untracked(&id);
            self.timeline_fx.ends.forget(&id);
            if was_far {
                let _ = session_view::TimelineHost::invalidate_jump_controls(self, &id);
            }
        }
        let first_id = messages.first().map(|m| m.id().to_owned());
        self.merge_joined(&newest, Some(OwnedMessages::Raw(messages)), false, tx);
        if replace {
            // Older pages continue above the last one read; the timeline is at its end.
            let event = match (above, failed_at) {
                (Some(cursor), Some(now)) => HistoryEvent::ReplacedFailed { cursor, now },
                (cursor, _) => HistoryEvent::Replaced { cursor },
            };
            self.step_history(&id, event, tx);
            if self.route == Route::here(id.clone()) { session_view::jump::settle(self, tx); }
        }
        self.read_unsettled(&newest.key, first_id.as_deref());
    }

    /// Settles a failed cursor-paginated (`ReadOf::Before`) fetch. When the server rejects the
    /// cursor with `400 InvalidCursorError` (for example after a revert or compaction), discards
    /// the stale cursor and falls back once to a cursor-less newest-page fetch instead of looping
    /// on 400s or leaving the session stuck on "Working".
    pub(super) fn before_page_failed(&mut self, key: Key, cursor: String, error: WireError, tx: &mut rune::Tx) -> bool {
        let invalid_cursor = error.is_invalid_cursor_error()
            || matches!(error.kind, WireKind::Status { status: 400, tag: None, message: None });
        let awaited_bridge = self.pages.bridges.get(&key.id).is_some_and(|h| h.awaits(&cursor));
        let awaited_history = self.pages.history_has_cursor(&key.id, &cursor);
        let held_bridge = if awaited_bridge { self.pages.remove_bridge(&key.id) } else { None };
        // Never publish a failed tail check as a joined page. Keep the original
        // transcript, stream anchor and page tail for the next controlled read.
        // Re-evaluate: the only apparent overlap may have been retracted meanwhile.
        let check_failed = held_bridge.as_ref().is_some_and(|h|
            self.newest_page_reach(&key.id, &h.messages) != Reach::Apart);
        if invalid_cursor {
            if !awaited_bridge && !awaited_history {
                return false;
            }
            return self.recover_invalid_cursor(&key.id, &cursor, held_bridge.filter(|_| !check_failed),
                check_failed && !awaited_history, tx);
        }
        if let Some(held) = held_bridge {
            let now = Instant::now();
            if awaited_history {
                self.step_history(&key.id, HistoryEvent::Failed { sent: &cursor, now }, tx);
            }
            if !check_failed {
                self.finish_bridge(held.newest, held.messages, true, Some(cursor), Some(now), tx);
            }
            if self.route == Route::here(key.id.clone()) {
                if error.transient() {
                    eprintln!("opencode-rune: session read failed: {error}");
                } else {
                    crate::status_toast::failed_wire(self, "Couldn't load this session", &error);
                }
            }
            return true;
        }
        let mut changed = self.step_history(&key.id, HistoryEvent::Failed { sent: &cursor, now: Instant::now() }, tx);
        if self.route == Route::here(key.id.clone()) {
            if error.transient() {
                eprintln!("opencode-rune: session read failed: {error}");
                return changed;
            }
            crate::status_toast::failed_wire(self, "Couldn't load this session", &error);
            changed = true;
        }
        changed
    }

    fn recover_invalid_cursor(&mut self, id: &str, cursor: &str, held_bridge: Option<Held>, keep_history: bool, tx: &mut rune::Tx) -> bool {
        let already_recovered = !self.pages.cursor_recovered.insert(id.to_owned());
        let mut changed = self.step_history(id, HistoryEvent::InvalidCursor { sent: cursor, exhaust: already_recovered }, tx);
        if !keep_history { self.pages.gaps.remove(id); }
        if let Some(pool) = &self.pages.pool {
            // Full invalidation also cancels queued reads of *other* cursors.
            if keep_history { pool.evict_ready(id); } else { pool.invalidate_session(id); }
        }
        if already_recovered {
            if let Some(held) = held_bridge {
                self.finish_bridge(held.newest, held.messages, true, None, None, tx);
                changed = true;
            }
            return changed;
        }
        let server = self.pages.server().to_owned();
        if !keep_history && self.pages.histories.get(&server, id).is_some() {
            self.pages.histories.forget(&server, id);
            changed = true;
        }
        if self.running.contains(id) {
            crate::reconnect::request_active(self, false);
        }
        if self.inboxes.get(id).is_some_and(|i| !i.items.is_empty() || i.compaction.is_some() || i.waiting_notices().next().is_some()) {
            self.send_inbox_request(id);
        }
        self.reload_session(id);
        changed
    }

    /// The loaded messages before `first_id` that were still running: events that changed them may
    /// have been missed, so each is read again (`data.ts` `unsettled`).
    fn read_unsettled(&self, key: &super::Key, first_id: Option<&str>) {
        let (Some(pool), Some(t), Some(first)) = (&self.pages.pool, self.transcripts.get(&key.id), first_id) else { return };
        let cut = t.hot_index_of(first).unwrap_or(0);
        for m in t.messages[..cut].iter().filter(|m| unsettled(m)).take(REFRESH) {
            pool.enqueue(Job::one(key.clone(), m.id().to_owned()));
        }
    }

    fn newest_page_reach(&self, id: &str, fetched: &[Message]) -> Reach {
        let Some(t) = self.transcripts.get(id) else { return Reach::Joined };
        if self.is_apart(id, t, fetched) { return Reach::Apart; }
        // Boot-preview islands have their own insertion point and history machine.
        if fetched.is_empty() || self.pages.gaps.contains_key(id) { return Reach::Joined; }
        let place = |mid: &str| t.hot_index_of(mid).map(Place::Hot)
            .or_else(|| t.cold.chunk_index_of(mid).map(Place::Cold));
        let saved = self.pages.page_tails.get(id);
        let tail = saved.and_then(|s| s.as_deref()).filter(|mid| place(mid).is_some()).or_else(|| {
            // Events alone can build a sparse transcript before the very first read.
            // If the page tail was removed, never use a missing ID as a permanent fence.
            if saved.is_none() && self.pages.sync.live(id) { return None; }
            let echoes = &self.composer_ext.attach.echoes;
            t.cold_chunks().first().map(|chunk| chunk.first_id()).or_else(|| {
                t.messages.iter().map(Message::id).find(|mid| !echoes.iter().any(
                    |(s, eid, _)| s.as_str() == id && eid.as_str() == *mid,
                ))
            })
        });
        page_reach(tail, fetched.iter().map(Message::id), place)
    }

    /// Whether messages lie between the loaded transcript (scoped up to `gap_anchor` when a
    /// stream gap occurred) and a newer read of it, without relying on lexicographic ID ordering.
    fn is_apart(&self, id: &str, loaded: &Transcript, fetched: &[Message]) -> bool {
        if fetched.is_empty() {
            return false;
        }
        let anchor = self.transcript_edits.gap_anchor(id);
        let hot_end = match anchor {
            Some(anc) => match loaded.hot_index_of(anc) {
                Some(cut) => cut + 1,
                None if loaded.cold.contains_id(anc) => 0,
                None => loaded.messages.len(),
            },
            None => loaded.messages.len(),
        };
        let has_cold = loaded.has_cold();
        if !has_cold && hot_end == 0 {
            return false;
        }
        // `hot_index_of` stores the first (minimum) index per ID, so `i < hot_end` matches
        // `loaded.messages[..hot_end].iter().any(|o| o.id() == mid)` even with duplicate IDs.
        if fetched.iter().any(|m| {
            let mid = m.id();
            (has_cold && loaded.cold.contains_id(mid))
                || (hot_end > 0 && loaded.hot_index_of(mid).is_some_and(|i| i < hot_end))
        }) {
            return false;
        }
        if has_cold {
            return true;
        }
        let echoes = &self.composer_ext.attach.echoes;
        let is_echo = |mid: &str| {
            echoes
                .iter()
                .any(|(s, eid, _)| s.as_str() == id && eid.as_str() == mid)
        };
        let pre_gap = &loaded.messages[..hot_end];
        if anchor.is_some() {
            return pre_gap.iter().any(|m| !is_echo(m.id()));
        }
        let mut has_real = false;
        let mut oldest_ts: Option<i64> = None;
        for m in pre_gap {
            if is_echo(m.id()) {
                continue;
            }
            has_real = true;
            if let Some(ts) = message_created_ms(m) {
                oldest_ts = Some(oldest_ts.map_or(ts, |o| o.min(ts)));
            }
        }
        if !has_real {
            return false;
        }
        let first_ts = fetched.iter().find_map(message_created_ms);
        oldest_ts.zip(first_ts).is_none_or(|(o, f)| o <= f)
    }
}

fn message_created_ms(m: &Message) -> Option<i64> {
    let ms = match m {
        Message::User { id, .. } => opencode_kit::model::user_created(id).unwrap_or(0),
        Message::Assistant(a) => a.created,
        Message::Note { step, .. } => step.created,
        Message::Compaction(c) => c.created,
        Message::Notice(_) => 0,
    };
    (ms > 0).then_some(ms)
}

/// A message that later events still change (`data.ts` `unsettled`).
fn unsettled(message: &Message) -> bool {
    match message {
        Message::Assistant(a) => {
            (a.completed.is_none() && !a.has_error()) || a.parts.iter().any(|p| matches!(p, Part::Tool(t) if matches!(t.status, ToolStatus::Pending | ToolStatus::Running)))
        }
        Message::Note { step, .. } => step.parts.iter().any(|p| matches!(p, Part::Tool(t) if t.status == ToolStatus::Running)),
        Message::Compaction(c) => c.status == CompactionStatus::Running,
        Message::User { .. } | Message::Notice(_) => false,
    }
}
