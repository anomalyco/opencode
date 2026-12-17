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

use opencode_kit::model::{CompactionStatus, HistoryDetails, Message, Part, ToolStatus, Transcript};
use opencode_kit::wire_error::{WireError, WireKind};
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
    One(String),
}

impl ReadOf {
    pub(super) fn of(cursor: Option<&str>, one: bool) -> Self {
        match cursor {
            None => Self::Newest,
            Some(id) if one => Self::One(id.to_owned()),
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
            ReadOf::One(message) => {
                // A revert or eviction may have removed the owner during a slow read.
                if !self.transcripts.get(&id).is_some_and(|t| t.contains_hot_id(message)) { return; }
                let messages = owned.map_or_else(|| page.messages.clone(), OwnedMessages::into_vec);
                if !matches!(messages.as_slice(), [m] if m.id() == message && !matches!(m, Message::Assistant(a) if a.deferred())) {
                    self.detail_failed(&id, message);
                    return;
                }
                self.transcript_edits.edit(&mut self.transcripts, &id, |t| {
                    let from = t.merge_from(messages);
                    ((from != usize::MAX).then_some(from), ())
                });
            }
            ReadOf::Before(cursor) if self.pages.bridges.get(&id).is_some_and(|h| h.awaits(cursor)) => {
                self.pages.cursor_recovered.remove(&id);
                let Some(held) = self.pages.remove_bridge(&id) else { return };
                let mut messages = owned.map_or_else(|| page.messages.clone(), OwnedMessages::into_vec);
                messages.extend(held.messages);
                let meets = self.transcripts.get(&id).is_none_or(|t| !self.is_apart(&id, t, &messages));
                self.step_bridge(Some(&held.bridge), held.newest, messages, BridgeEvent::Landed { meets, cursor: page.cursor.clone() }, tx);
            }
            ReadOf::Before(cursor) if self.pages.awaits_history(&id, cursor) => {
                self.pages.cursor_recovered.remove(&id);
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
                } else if !cold && !stale_cache && self.transcripts.get(&id).is_some_and(|t| self.is_apart(&id, t, slice)) {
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
            (None, Some(replace)) => self.finish_bridge(newest, messages, replace, above, None, tx),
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
        if invalid_cursor {
            if !awaited_bridge && !awaited_history {
                return false;
            }
            return self.recover_invalid_cursor(&key.id, &cursor, held_bridge, tx);
        }
        if let Some(held) = held_bridge {
            self.finish_bridge(held.newest, held.messages, true, Some(cursor), Some(Instant::now()), tx);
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

    fn recover_invalid_cursor(&mut self, id: &str, cursor: &str, held_bridge: Option<Held>, tx: &mut rune::Tx) -> bool {
        let already_recovered = !self.pages.cursor_recovered.insert(id.to_owned());
        let mut changed = self.step_history(id, HistoryEvent::InvalidCursor { sent: cursor, exhaust: already_recovered }, tx);
        self.pages.gaps.remove(id);
        if let Some(pool) = &self.pages.pool {
            pool.invalidate_session(id);
        }
        if already_recovered {
            if let Some(held) = held_bridge {
                self.finish_bridge(held.newest, held.messages, true, None, None, tx);
                changed = true;
            }
            return changed;
        }
        let server = self.pages.server().to_owned();
        if self.pages.histories.get(&server, id).is_some() {
            self.pages.histories.forget(&server, id);
            changed = true;
        }
        if self.running.contains(id) {
            crate::reconnect::request_active(self, false);
        }
        if self.inbox_busy(id) {
            self.send_inbox_request(id);
        }
        self.reload_session(id);
        changed
    }

    // Restored disclosures and cold chunks have no press to trigger their read.
    // Consecutive thoughts share the first thought's disclosure across messages.
    pub(super) fn hydrate_open(&self, key: &Key, messages: &[Message]) {
        use session_view::{detail::Category, disclosure::is_open, turns::with_key};
        let Some(pool) = &self.pages.pool else { return };
        if !messages.iter().any(|m| matches!(m, Message::Assistant(a) if a.deferred())) { return }
        let detail = self.settings.timeline_detail;
        let mut run_open = false;
        for message in messages {
            let Message::Assistant(a) = message else {
                if !matches!(message, Message::Notice(_)) { run_open = false; }
                continue;
            };
            let mut thought = 0;
            let mut open = !self.lazy_history_enabled();
            for part in &a.parts {
                if matches!(part, Part::Reasoning { .. }) {
                    run_open = run_open
                        || with_key(format_args!("r-{}-{thought}", a.id), |k| is_open(self, k, detail.expanded(Category::Thinking)))
                        || with_key(format_args!("th-{}-{thought}", a.id), |k| is_open(self, k, false));
                    thought += 1;
                    open |= run_open;
                    continue;
                }
                // Hidden activity and blank text may sit inside one Thought row.
                if matches!(part, Part::Text { text } if !text.is_blank()) { run_open = false; }
                if let Part::Tool(c) = part && a.deferred() {
                    let shell = matches!(c.name.as_str(), "shell" | "bash") && detail.expanded(Category::Shell);
                    open |= with_key(format_args!("tool:{}", c.id), |k| is_open(self, k, shell))
                        || with_key(format_args!("tool:{}/output", c.id), |k| is_open(self, k, false));
                }
            }
            if !open || !a.deferred() { continue; }
            // merge_from preserves full content and manual retry state on refresh.
            if let Some(t) = self.transcripts.get(&key.id)
                && let Some(Message::Assistant(old)) = t.hot_index_of(&a.id).and_then(|i| t.messages.get(i))
                && old.details() != HistoryDetails::Preview && old.completed.is_some() && old.completed == a.completed
            { continue; }
            let mut job = Job::one(key.clone(), a.id.clone());
            job.lane = super::Lane::Resident;
            pool.enqueue(job);
        }
    }

    pub(super) fn hydrate_loaded(&self, id: &str, count: usize) {
        if let Some(t) = self.transcripts.get(id) {
            self.hydrate_open(&self.page_key(id), &t.messages[..count.min(t.messages.len())]);
        }
    }

    /// Only hot messages have interactive rows: cold chunks thaw before layout.
    /// Keep reads in the page pool so server switches and epochs apply.
    pub(crate) fn disclosure_owner(&self, key: &str) -> Option<(String, String)> {
        if !self.settings.lazy_history { return None; }
        let session = session_view::TimelineHost::displayed_session_id(self)?;
        let t = self.transcripts.get(session)?;
        let owner = if let Some(tool) = key.strip_prefix("tool:") {
            t.messages.iter().rev().find(|m| matches!(m, Message::Assistant(a) if a.deferred()
                && a.parts.iter().any(|p| matches!(p, Part::Tool(c)
                    if tool.strip_prefix(c.id.as_ref()).is_some_and(|tail| tail.is_empty() || tail == "/output")))))?
        } else {
            let (id, _) = key.strip_prefix("r-").or_else(|| key.strip_prefix("th-"))?.rsplit_once('-')?;
            t.messages.get(t.hot_index_of(id)?)?
        };
        let Message::Assistant(a) = owner else { return None };
        a.deferred().then(|| (session.to_owned(), a.id.clone()))
    }

    fn details(&self, session: &str, message: &str) -> HistoryDetails {
        let Some(t) = self.transcripts.get(session) else { return HistoryDetails::Full };
        match t.hot_index_of(message).and_then(|i| t.messages.get(i)) {
            Some(Message::Assistant(a)) => a.details(),
            _ => HistoryDetails::Full,
        }
    }

    pub(super) fn prefetch_detail(&self, session: &str, key: &str) {
        if !self.lazy_history_enabled()
            || session_view::TimelineHost::displayed_session_id(self) != Some(session)
            || session_view::disclosure::is_open(self, key, false)
        { return; }
        let Some(pool) = &self.pages.pool else { return };
        // Leave capacity for paging. Hover never builds a backlog behind a slow read.
        if pool.with_queue(true, |q| q.jobs.iter().any(|j| j.cursor.is_some())
            || q.active.iter().any(|(_, _, cursor, _)| cursor.is_some()))
        { return; }
        if let Some((_, message)) = self.disclosure_owner(key)
            && self.details(session, &message) == HistoryDetails::Preview
        {
            pool.enqueue(Job::one(self.page_key(session), message));
        }
    }

    pub(crate) fn load_detail(&mut self, session: &str, message: &str) {
        if self.pages.pool.is_none() { return; }
        match self.details(session, message) {
            HistoryDetails::Full => return,
            HistoryDetails::Failed => self.set_details(session, message, HistoryDetails::Preview),
            HistoryDetails::Preview => {}
        }
        let Some(pool) = &self.pages.pool else { return };
        let mut job = Job::one(self.page_key(session), message.to_owned());
        job.lane = super::Lane::Foreground;
        pool.enqueue(job);
    }

    pub(super) fn detail_failed(&mut self, session: &str, message: &str) -> bool {
        if self.details(session, message) != HistoryDetails::Preview { return false; }
        self.set_details(session, message, HistoryDetails::Failed);
        true
    }

    fn set_details(&mut self, session: &str, message: &str, details: HistoryDetails) {
        self.transcript_edits.edit(&mut self.transcripts, session, |t| {
            let at = t.hot_index_of(message);
            if let Some(Message::Assistant(a)) = at.and_then(|i| t.messages.get_mut(i))
                && let Some(cold) = a.cold.as_mut()
            {
                cold.details = details;
                a.parts.restamp();
            }
            (at, ())
        });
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
        let echoes = &self.composer_ext.attach.echoes;
        let is_echo = |mid: &str| echoes.iter().any(|(s, eid, _)| s.as_str() == id && eid.as_str() == mid);
        let pre_gap = &loaded.messages[..hot_end];
        if !loaded.has_cold() && !pre_gap.iter().any(|m| !is_echo(m.id())) {
            return false;
        }
        if fetched.iter().any(|m| {
            loaded.cold.contains_id(m.id()) || pre_gap.iter().any(|o| o.id() == m.id())
        }) {
            return false;
        }
        if loaded.has_cold() || anchor.is_some() {
            return true;
        }
        let oldest_ts = pre_gap.iter().filter(|m| !is_echo(m.id())).filter_map(message_created_ms).min();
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
