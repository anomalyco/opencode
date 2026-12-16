//! A session's undelivered prompts: queued or steering, as the server delivers them.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

mod reads;
use reads::PendingRead;
pub use reads::InboxRead;

const MAX_TOMBSTONES: usize = 64;

static NEXT_INBOX_REVISION: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_inbox_revision() -> u64 {
    NEXT_INBOX_REVISION.fetch_add(1, Ordering::Relaxed)
}

/// How the server delivers a prompt sent while the session is busy: `Steer` joins the running
/// turn at its next step boundary; `Queue` waits for the turn (and every steer) to finish. The
/// server steers when a prompt names neither.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Delivery {
    #[default]
    Steer,
    Queue,
}

impl Delivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Delivery::Steer => "steer",
            Delivery::Queue => "queue",
        }
    }

    pub fn parse(v: &Value) -> Option<Delivery> {
        match v.as_str()? {
            "steer" => Some(Delivery::Steer),
            "queue" => Some(Delivery::Queue),
            _ => None,
        }
    }
}

/// A prompt the server admitted but hasn't delivered yet (`GET /api/session/:id/inbox`). Its id
/// becomes the user message's id once delivered.
#[derive(Clone, Debug, PartialEq)]
pub struct InboxItem {
    pub id: String,
    pub text: String,
    pub delivery: Delivery,
    pub files: Vec<Attachment>,
    /// When the server admitted it (epoch ms), or 0 when unknown.
    pub created: i64,
}

fn raw_inbox_item_id(v: &Value) -> Option<&str> {
    let (id, item) = if v["item"].is_object() { (&v["inboxID"], &v["item"]) } else { (&v["id"], v) };
    (item["type"] == "user").then(|| id.as_str()).flatten().filter(|s| !s.is_empty())
}

/// One user item, from the inbox list (`{id, type, payload, delivery}`) or a
/// `session.inbox.enqueued` event (`{inboxID, item: {type, payload, delivery}}`). Synthetic,
/// compaction and move items are None.
pub fn parse_inbox_item(v: &Value) -> Option<InboxItem> {
    let (id, item) = if v["item"].is_object() { (&v["inboxID"], &v["item"]) } else { (&v["id"], v) };
    if item["type"] != "user" {
        return None;
    }
    let payload = &item["payload"];
    let mut text = payload["metadata"]["displayText"].as_str().filter(|t| !t.is_empty()).map_or_else(|| s(&payload["text"]), str::to_owned);
    // With a presentation (`readPromptPresentation`) it reads as typed, its quotes and the files
    // it names by path showing as cards, even when it holds no words of its own.
    if let Some((display, comments)) = crate::quote::parse_metadata(&payload["metadata"]) {
        let refs = crate::mention::path_attachments(&payload["metadata"]).unwrap_or_default();
        if display.is_empty() && (!refs.is_empty() || !comments.is_empty()) {
            text = display;
        }
        crate::mention::set_user_path_attachments(&s(id), refs);
        set_user_comments(&s(id), comments);
    }
    let secrets = parse_attached_secrets(&payload["metadata"]);
    let delivery = Delivery::parse(&item["delivery"])?;
    let created = if v["item"].is_object() {
        v["eventCreated"].as_i64().or_else(|| v["created"].as_i64()).unwrap_or(0)
    } else {
        v["time"]["created"].as_i64().unwrap_or(0)
    };
    let id = s(id);
    if !secrets.is_empty() {
        set_user_secrets(&id, secrets);
    }
    {
        let mut store = inbox_payload_store().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        store.insert(id.clone(), payload.clone());
        INBOX_PAYLOAD_COUNT.store(store.len(), Ordering::Release);
    }
    let (files, mentions) = attachment::parse_user_attachments(&payload["files"]);
    // The local echo can already be in the transcript when the prompt is delivered.
    if !mentions.is_empty() {
        attachment::store_user_files(&id, files.clone(), mentions);
    }
    let item = InboxItem { id, text, delivery, files, created };
    sync_steer_files(&item);
    Some(item)
}

fn sync_steer_files(item: &InboxItem) {
    if item.delivery == Delivery::Steer && !item.files.is_empty() && user_files(&item.id).is_empty() {
        set_user_files(&item.id, item.files.clone());
    }
}

static INBOX_PAYLOAD_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

static INBOX_PAYLOAD_STORE: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();

/// Undelivered prompts' payloads as the server holds them, by inbox id. `InboxItem` has no field
/// for it, so apps that build one as a literal keep compiling; editing a queued prompt reads it.
fn inbox_payload_store() -> &'static Mutex<HashMap<String, Value>> {
    INBOX_PAYLOAD_STORE.get_or_init(Default::default)
}

pub(crate) fn has_payloads() -> bool {
    INBOX_PAYLOAD_COUNT.load(Ordering::Acquire) > 0
}

pub(crate) fn store_bytes() -> usize {
    let Some(lock) = INBOX_PAYLOAD_STORE.get() else { return 0 };
    let map = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut total = map.capacity().saturating_mul(size_of::<String>() + size_of::<Value>() + 1);
    for (id, val) in map.iter() {
        total = total
            .saturating_add(id.capacity())
            .saturating_add(crate::json::value_heap_bytes(val));
    }
    total
}

/// The payload of inbox item `id`, once listed or admitted.
pub fn inbox_payload(id: &str) -> Option<Value> {
    if INBOX_PAYLOAD_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    inbox_payload_store().lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(id).cloned()
}

/// Drops the raw admission payload once a queued/steered prompt is delivered to the transcript:
/// delivered `Message::User` reuses the inbox item's id, so `retain_user_messages` would otherwise
/// pin its raw JSON (including inline base64 attachments) for the transcript's entire lifetime.
pub fn forget_inbox_payload(id: &str) {
    if INBOX_PAYLOAD_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut store = inbox_payload_store().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if store.remove(id).is_some() {
        INBOX_PAYLOAD_COUNT.store(store.len(), Ordering::Release);
        if store.capacity() > store.len().saturating_mul(2).saturating_add(64) {
            store.shrink_to_fit();
        }
    }
}

pub(crate) fn retain_inbox_payloads(keep: &dyn Fn(&str) -> bool) -> bool {
    if INBOX_PAYLOAD_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let mut store = inbox_payload_store().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = store.len();
    store.retain(|id, _| keep(id));
    INBOX_PAYLOAD_COUNT.store(store.len(), Ordering::Release);
    if store.capacity() > store.len().saturating_mul(2).saturating_add(64) {
        store.shrink_to_fit();
    }
    store.len() != before
}

/// What [`Inbox::apply`] did.
#[derive(Debug, PartialEq)]
pub enum InboxChange {
    None,
    Changed,
    /// The item left the inbox for the transcript.
    Delivered(InboxItem),
}

/// A background shell or subagent's notice on its way to the model (`visibleTimelineMessages`):
/// it waits in the inbox, showing under the running work, until the server delivers it to the
/// transcript, where it keeps its row, or cancels it. A listing without it means it went on.
#[derive(Clone, Debug, PartialEq)]
pub enum NoticeState {
    Waiting(Notice),
    Delivered,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NoticeEvent {
    /// Admitted, or admitted again with a newer payload.
    Admitted(Notice),
    Delivered,
    Cancelled,
}

/// What the transcript does for a notice's step: take it as a message of its own.
#[derive(Clone, Debug, PartialEq)]
pub enum NoticeEffect {
    ToTranscript(Notice),
}

/// One notice's transition.
pub fn step_notice(state: NoticeState, event: NoticeEvent) -> (NoticeState, Option<NoticeEffect>) {
    match (state, event) {
        (NoticeState::Waiting(_), NoticeEvent::Admitted(n)) => (NoticeState::Waiting(n), None),
        (NoticeState::Waiting(n), NoticeEvent::Delivered) => (NoticeState::Delivered, Some(NoticeEffect::ToTranscript(n))),
        (NoticeState::Waiting(_), NoticeEvent::Cancelled) => (NoticeState::Cancelled, None),
        (done, _) => (done, None),
    }
}

/// Whether a session's pending inbox work should keep it busy (Working).
/// Parked `Delivery::Queue` items never count. A steer or compaction admitted at or before
/// `last_idle` while the session is neither running nor starting is stranded: it stays visible
/// and actionable in the inbox without lighting up busy/Working state. A confirmed stop
/// suppresses pending work until a successor starts.
pub fn inbox_active_for(
    inbox: Option<&Inbox>,
    running: bool,
    starting: bool,
    stop_confirmed: bool,
    last_idle: Option<i64>,
) -> bool {
    if stop_confirmed {
        return false;
    }
    let Some(inbox) = inbox else { return false };
    let live = |created: i64| running || starting || last_idle.is_none_or(|idle| created > idle);
    inbox.steering().any(|item| live(item.created))
        || inbox.compaction.as_ref().is_some_and(|_| live(inbox.compaction_created))
}

/// One session's undelivered prompts, in admission order, kept current from
/// `session.inbox.*` events and revision-stamped listings.
#[derive(Clone, Debug)]
pub struct Inbox {
    pub items: Vec<InboxItem>,
    /// True once a full server inbox listing (`replace` / `merge_listed`) has synced this session's inbox.
    pub synced: bool,
    pending_reads: Vec<PendingRead>,
    /// Reject listings dispatched before creation or a connection reset.
    reads_floor_rev: u64,
    /// Start of the newest listing merged, independent of local and streamed mutations.
    last_list_since: u64,
    /// The id of a compaction the server admitted but hasn't started.
    pub compaction: Option<String>,
    /// When that compaction was admitted (epoch ms), or 0 when unknown.
    pub compaction_created: i64,
    /// Background shells and subagents that came back, in admission order: the notices
    /// Desktop shows for them under the running work while they wait ([`NoticeState`]).
    notices: Vec<NoticeState>,
    /// The effects of the notices' steps, for the caller to take ([`Inbox::take_notice_effects`]).
    notice_effects: Vec<NoticeEffect>,
    /// Process-monotonic revision stamped at creation so stale list reads started before a prune
    /// (`since < created_rev`) cannot clobber or resurrect items on a recreated entry.
    created_rev: u64,
    /// Last local or streamed mutation.
    revision: u64,
    compaction_rev: u64,
    item_revs: HashMap<String, u64>,
    notice_revs: HashMap<String, u64>,
    tombstones: Vec<(String, u64)>,
}

impl Default for Inbox {
    fn default() -> Self {
        let rev = next_inbox_revision();
        Self {
            items: Vec::new(),
            synced: false,
            pending_reads: Vec::new(),
            reads_floor_rev: rev,
            last_list_since: 0,
            compaction: None,
            compaction_created: 0,
            notices: Vec::new(),
            notice_effects: Vec::new(),
            created_rev: rev,
            revision: rev,
            compaction_rev: 0,
            item_revs: HashMap::new(),
            notice_revs: HashMap::new(),
            tombstones: Vec::new(),
        }
    }
}

impl Inbox {
    /// Process-monotonic revision at which this `Inbox` instance was created.
    #[inline]
    pub fn created_rev(&self) -> u64 { self.created_rev }

    /// Current monotonic inbox revision.
    #[inline]
    pub fn revision(&self) -> u64 { self.revision }

    /// Last mutation revision of currently present item `id`, if any.
    pub fn item_revision(&self, id: &str) -> Option<u64> { self.item_revs.get(id).copied() }

    /// Revision at which `id` was most recently removed, cancelled, or delivered.
    pub fn tombstone_revision(&self, id: &str) -> Option<u64> {
        self.tombstones.iter().rev().find(|(tid, _)| tid == id).map(|(_, r)| *r)
    }

    /// Heap bytes owned by the revision/tombstone tracking tables (for `inboxes_bytes`).
    pub fn revision_bytes(&self) -> usize {
        let map_bytes = |m: &HashMap<String, u64>| {
            let base = m.capacity().saturating_mul(size_of::<String>() + size_of::<u64>() + 1);
            m.keys().fold(base, |acc, k| acc.saturating_add(k.capacity()))
        };
        let tomb_base = self.tombstones.capacity().saturating_mul(size_of::<(String, u64)>());
        let tomb = self.tombstones.iter().fold(tomb_base, |acc, (k, _)| acc.saturating_add(k.capacity()));
        let reads = self.pending_reads.capacity().saturating_mul(size_of::<PendingRead>());
        reads
            .saturating_add(map_bytes(&self.item_revs))
            .saturating_add(map_bytes(&self.notice_revs))
            .saturating_add(tomb)
    }

    fn bump_revision(&mut self) -> u64 {
        let rev = next_inbox_revision();
        self.revision = rev;
        rev
    }

    fn trim_item_revs(&mut self) {
        if self.item_revs.is_empty() {
            if self.item_revs.capacity() > 0 {
                self.item_revs = HashMap::new();
            }
        } else if self.item_revs.capacity() > self.item_revs.len().saturating_mul(2).saturating_add(16) {
            self.item_revs.shrink_to(self.item_revs.len());
        }
    }

    fn trim_notice_revs(&mut self) {
        if self.notice_revs.is_empty() {
            if self.notice_revs.capacity() > 0 {
                self.notice_revs = HashMap::new();
            }
            return;
        }
        let waiting_len = self.notices.len();
        if self.notice_revs.len() > waiting_len.saturating_add(MAX_TOMBSTONES) {
            let is_waiting = |id: &str, notices: &[NoticeState]| {
                notices.iter().any(|n| matches!(n, NoticeState::Waiting(w) if w.id == id))
            };
            let mut terminal: Vec<u64> = self
                .notice_revs
                .iter()
                .filter_map(|(id, &r)| (!is_waiting(id, &self.notices)).then_some(r))
                .collect();
            terminal.sort_unstable();
            let keep_terminal = MAX_TOMBSTONES / 2;
            let cutoff = if terminal.len() > keep_terminal {
                terminal[terminal.len() - keep_terminal]
            } else {
                0
            };
            let notices = &self.notices;
            self.notice_revs.retain(|id, r| *r >= cutoff || is_waiting(id, notices));
        }
        if self.notice_revs.is_empty() {
            self.notice_revs = HashMap::new();
        } else if self.notice_revs.capacity() > self.notice_revs.len().saturating_mul(2).saturating_add(16) {
            self.notice_revs.shrink_to(self.notice_revs.len());
        }
    }

    fn touch_item(&mut self, id: &str) -> u64 {
        let rev = self.bump_revision();
        self.tombstones.retain(|(tid, _)| tid != id);
        if let Some(slot) = self.item_revs.get_mut(id) {
            *slot = rev;
        } else {
            self.item_revs.insert(id.to_owned(), rev);
        }
        rev
    }

    fn tombstone_at(&mut self, id: String, rev: u64) {
        self.item_revs.remove(&id);
        self.trim_item_revs();
        self.tombstones.retain(|(tid, _)| *tid != id);
        self.tombstones.push((id, rev));
        self.trim_tombstones();
    }

    fn trim_tombstones(&mut self) {
        // Appended in revision order. A late listing still needs every removal
        // newer than its start, including removals of unseen ids.
        let len = self.tombstones.len();
        if len > MAX_TOMBSTONES {
            let since = self.min_pending_since().unwrap_or(u64::MAX);
            let safe = self.tombstones.partition_point(|(_, rev)| *rev <= since);
            self.tombstones.drain(..safe.min(len - MAX_TOMBSTONES));
        }
        if self.tombstones.capacity() > self.tombstones.len().max(MAX_TOMBSTONES) * 2 {
            self.tombstones.shrink_to(MAX_TOMBSTONES);
        }
    }

    /// The notices still waiting, in admission order.
    pub fn waiting_notices(&self) -> impl Iterator<Item = &Notice> {
        self.notices.iter().filter_map(|n| match n {
            NoticeState::Waiting(n) => Some(n),
            _ => None,
        })
    }

    /// The waiting notices `seen` says the transcript already holds were delivered.
    pub fn settle_notices(&mut self, seen: impl Fn(&str) -> bool) {
        let ids: Vec<String> = self.waiting_notices().filter(|n| seen(&n.id)).map(|n| n.id.clone()).collect();
        if ids.is_empty() {
            return;
        }
        let rev = self.bump_revision();
        for id in ids {
            self.notice_revs.insert(id.clone(), rev);
            self.step_notice(&id, NoticeEvent::Delivered);
        }
        self.trim_notice_revs();
    }

    pub fn take_notice_effects(&mut self) -> Vec<NoticeEffect> {
        std::mem::take(&mut self.notice_effects)
    }

    /// True when the inbox holds no undelivered items, compaction, waiting notices, or pending notice effects.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
            && self.compaction.is_none()
            && self.notices.is_empty()
            && self.notice_effects.is_empty()
    }

    /// True when the entry holds no active items/compaction/notices/effects, has no pending list read,
    /// and has never synced a listing.
    pub fn is_prunable(&self) -> bool {
        !self.synced && !self.has_pending_list_read() && self.is_empty()
    }

    /// Steps the waiting notice `id` (or a new one, when admitted), dropping it once it's done.
    fn step_notice(&mut self, id: &str, event: NoticeEvent) {
        let at = self.notices.iter().position(|n| matches!(n, NoticeState::Waiting(w) if w.id == id));
        let state = match (at, event) {
            (Some(at), event) => (self.notices.remove(at), event),
            // Admitted for the first time: it starts out waiting.
            (None, NoticeEvent::Admitted(n)) => return self.notices.push(NoticeState::Waiting(n)),
            (None, _) => return,
        };
        let (state, event) = state;
        let (next, effect) = step_notice(state, event);
        self.notice_effects.extend(effect);
        if matches!(next, NoticeState::Waiting(_)) {
            self.notices.insert(at.unwrap_or(self.notices.len()), next);
        } else if self.notices.is_empty() && self.notices.capacity() > 8 {
            self.notices = Vec::new();
        }
    }

    pub fn queued(&self) -> impl Iterator<Item = &InboxItem> {
        self.items.iter().filter(|i| i.delivery == Delivery::Queue)
    }

    pub fn steering(&self) -> impl Iterator<Item = &InboxItem> {
        self.items.iter().filter(|i| i.delivery == Delivery::Steer)
    }

    /// Adds `item`, or replaces the one with its id in place.
    pub fn upsert(&mut self, item: InboxItem) {
        sync_steer_files(&item);
        let _ = self.touch_item(&item.id);
        match self.items.iter_mut().find(|i| i.id == item.id) {
            Some(slot) => *slot = item,
            None => self.items.push(item),
        }
    }

    /// Inserts `item` at `index` (clamped to `items.len()`), or updates an existing item with the
    /// same id in place, stamping its item revision.
    pub fn insert_at(&mut self, index: usize, item: InboxItem) {
        sync_steer_files(&item);
        let _ = self.touch_item(&item.id);
        match self.items.iter_mut().find(|i| i.id == item.id) {
            Some(slot) => *slot = item,
            None => self.items.insert(index.min(self.items.len()), item),
        }
    }

    pub fn remove(&mut self, id: &str) -> Option<InboxItem> {
        let Some(at) = self.items.iter().position(|i| i.id == id) else {
            // packages/client/src/solid/data.ts: removePending records removals during pending.sync.
            if !id.is_empty() && self.has_pending_list_read() {
                let rev = self.bump_revision();
                self.tombstone_at(id.to_owned(), rev);
            }
            return None;
        };
        let item = self.items.remove(at);
        if self.items.is_empty() && self.items.capacity() > 8 {
            self.items = Vec::new();
        }
        let rev = self.bump_revision();
        self.tombstone_at(item.id.clone(), rev);
        Some(item)
    }

    /// Retains only items satisfying `keep`, recording terminal tombstones for every removed item.
    pub fn retain_items(&mut self, mut keep: impl FnMut(&InboxItem) -> bool) -> bool {
        let mut removed = Vec::new();
        self.items.retain(|item| {
            if keep(item) {
                true
            } else {
                removed.push(item.id.clone());
                false
            }
        });
        if removed.is_empty() {
            return false;
        }
        if self.items.is_empty() && self.items.capacity() > 8 {
            self.items = Vec::new();
        }
        let rev = self.bump_revision();
        for id in removed {
            self.tombstone_at(id, rev);
        }
        true
    }

    /// Remaps item `old` to `next` in place (used by offline fixtures), recording `old`'s tombstone
    /// when `old != next` and stamping `next`'s revision.
    pub fn remap_item(&mut self, old: &str, next: &str, update: impl FnOnce(&mut InboxItem)) {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == old) {
            item.id = next.to_owned();
            update(item);
            sync_steer_files(item);
        }
        let rev = self.bump_revision();
        if old != next {
            self.tombstone_at(old.to_owned(), rev);
        }
        self.tombstones.retain(|(tid, _)| tid != next);
        self.item_revs.insert(next.to_owned(), rev);
    }

    /// Replaces the queued subset in order (used by offline fixture reorders) while stamping a new revision.
    pub fn replace_queued_order(&mut self, ordered: Vec<InboxItem>) {
        let rev = self.bump_revision();
        for item in ordered {
            self.tombstones.retain(|(tid, _)| tid != &item.id);
            self.item_revs.insert(item.id.clone(), rev);
            self.items.push(item);
        }
    }

    pub fn set_delivery(&mut self, id: &str, delivery: Delivery) -> bool {
        let Some(at) = self.items.iter().position(|i| i.id == id) else {
            return false;
        };
        let changed = std::mem::replace(&mut self.items[at].delivery, delivery) != delivery;
        sync_steer_files(&self.items[at]);
        let _ = self.touch_item(id);
        changed
    }

    /// Reconciles the complete inbox returned by the server unconditionally (when no newer local
    /// mutations have occurred since the listing started).
    pub fn replace(&mut self, rows: &[Value]) {
        let _ = self.merge_listed(rows, self.list_since());
    }

    /// An older read still settles, but cannot replace a newer snapshot.
    pub fn accepts_listing(&self, since: u64) -> bool {
        since >= self.last_list_since && (since == 0 || since >= self.reads_floor_rev)
    }

    /// Merges a server inbox listing whose read started at `since`, updating only items, notices,
    /// and compaction state untouched since `since` and respecting terminal tombstones newer than
    /// `since`. Returns items that were present before the merge and dropped by it.
    pub fn merge_listed(&mut self, rows: &[Value], since: u64) -> Vec<InboxItem> {
        if !self.accepts_listing(since) { return Vec::new(); }
        self.last_list_since = since;
        self.synced = true;
        if self.compaction_rev <= since {
            let row = rows.iter().find(|i| i["type"] == "compaction");
            let next_comp = row.map(|i| s(&i["id"]));
            let next_created = row.and_then(|i| i["time"]["created"].as_i64()).unwrap_or(0);
            if next_comp != self.compaction {
                self.compaction = next_comp;
                self.compaction_created = next_created;
                self.compaction_rev = since;
            } else if self.compaction.is_some() && self.compaction_created == 0 && next_created != 0 {
                self.compaction_created = next_created;
                self.compaction_rev = since;
            }
        }
        let listed_notices: Vec<Notice> = rows.iter().filter_map(parse_inbox_notice).collect();
        let gone_notices: Vec<String> = self
            .waiting_notices()
            .filter(|n| {
                !listed_notices.iter().any(|l| l.id == n.id)
                    && self.notice_revs.get(&n.id).copied().unwrap_or(0) <= since
            })
            .map(|n| n.id.clone())
            .collect();
        for id in gone_notices {
            self.notice_revs.insert(id.clone(), since);
            self.step_notice(&id, NoticeEvent::Delivered);
        }
        for notice in listed_notices {
            if self.notice_revs.get(&notice.id).copied().unwrap_or(0) <= since {
                let id = notice.id.clone();
                self.notice_revs.insert(id.clone(), since);
                self.step_notice(&id, NoticeEvent::Admitted(notice));
            }
        }
        self.trim_notice_revs();

        let previous = std::mem::take(&mut self.items);
        let mut next_items = Vec::with_capacity(previous.len());
        for row in rows {
            let Some(id) = raw_inbox_item_id(row) else { continue };
            if self.tombstone_revision(id).is_some_and(|rev| rev > since)
                || next_items.iter().any(|i: &InboxItem| i.id == id)
            {
                continue;
            }
            // Parsing populates the edit payload and attachment caches. Keep a newer
            // item's place in the listing without letting stale data reach those caches.
            if self.item_revision(id).is_some_and(|rev| rev > since) {
                if let Some(cur) = previous.iter().find(|i| i.id == id) {
                    next_items.push(cur.clone());
                }
            } else if let Some(item) = parse_inbox_item(row) {
                self.item_revs.insert(item.id.clone(), since);
                next_items.push(item);
            }
        }
        for cur in &previous {
            if self.item_revision(&cur.id).is_some_and(|rev| rev > since)
                && !next_items.iter().any(|n| n.id == cur.id)
            {
                next_items.push(cur.clone());
            }
        }
        self.item_revs.retain(|id, _| next_items.iter().any(|i| &i.id == id));
        self.trim_item_revs();
        if next_items.is_empty() {
            next_items = Vec::new();
        }
        self.items = next_items;
        previous.into_iter().filter(|o| !self.items.iter().any(|i| i.id == o.id)).collect()
    }

    /// Applies one streamed `session.inbox.*` event.
    pub fn apply(&mut self, ty: &str, d: &Value) -> InboxChange {
        let id = d["inboxID"].as_str().unwrap_or("");
        let compaction = match ty {
            "session.inbox.enqueued" if d["item"]["type"] == "compaction" => Some(id.to_owned()),
            "session.inbox.cancelled" | "session.inbox.delivered" if self.compaction.as_deref() == Some(id) => None,
            _ => self.compaction.clone(),
        };
        let moved = compaction != self.compaction;
        if moved {
            self.compaction_created = if compaction.is_some() {
                d["eventCreated"].as_i64().or_else(|| d["created"].as_i64()).unwrap_or(0)
            } else {
                0
            };
            self.compaction = compaction;
            self.compaction_rev = self.bump_revision();
        }
        let notices = self.notices.clone();
        match ty {
            "session.inbox.enqueued" => {
                if let Some(n) = parse_inbox_notice(d) {
                    let nid = n.id.clone();
                    let rev = self.bump_revision();
                    self.notice_revs.insert(nid.clone(), rev);
                    self.step_notice(&nid, NoticeEvent::Admitted(n));
                }
            }
            "session.inbox.cancelled" if !id.is_empty() => {
                if self.notices.iter().any(|n| matches!(n, NoticeState::Waiting(w) if w.id == id)) {
                    let rev = self.bump_revision();
                    self.notice_revs.insert(id.to_owned(), rev);
                }
                self.step_notice(id, NoticeEvent::Cancelled);
            }
            "session.inbox.delivered" if !id.is_empty() => {
                if self.notices.iter().any(|n| matches!(n, NoticeState::Waiting(w) if w.id == id)) {
                    let rev = self.bump_revision();
                    self.notice_revs.insert(id.to_owned(), rev);
                }
                self.step_notice(id, NoticeEvent::Delivered);
            }
            _ => {}
        }
        if notices != self.notices {
            self.trim_notice_revs();
        }
        let moved = moved || notices != self.notices;
        let changed = match ty {
            "session.inbox.enqueued" => match parse_inbox_item(d) {
                Some(item) => {
                    let same = self.items.contains(&item);
                    self.upsert(item);
                    !same
                }
                None => false,
            },
            "session.inbox.delivery.changed" => Delivery::parse(&d["delivery"]).is_some_and(|to| self.set_delivery(id, to)),
            "session.inbox.cancelled" => self.remove(id).is_some(),
            "session.inbox.delivered" => {
                forget_inbox_payload(id);
                if let Some(item) = self.remove(id) {
                    return InboxChange::Delivered(item);
                }
                false
            }
            _ => false,
        } || moved;
        if changed { InboxChange::Changed } else { InboxChange::None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(id: &str, delivery: Delivery, created: i64) -> InboxItem {
        InboxItem { id: id.into(), text: id.into(), delivery, files: Vec::new(), created }
    }

    fn inbox_with_steer(created: i64, delivery: Delivery) -> Inbox {
        let mut inbox = Inbox::default();
        inbox.upsert(item("msg_steer", delivery, created));
        inbox
    }

    fn inbox_with_compaction(created: i64) -> Inbox {
        let mut inbox = Inbox::default();
        inbox.compaction = Some("msg_compaction".into());
        inbox.compaction_created = created;
        inbox
    }

    #[test]
    fn parse_inbox_item_reads_created_from_listing_and_event() {
        let listed = parse_inbox_item(&json!({
            "id": "msg_listed_created",
            "type": "user",
            "delivery": "steer",
            "time": { "created": 1234 },
            "payload": { "text": "listed" }
        }))
        .unwrap();
        assert_eq!(listed.created, 1234);

        let event = parse_inbox_item(&json!({
            "inboxID": "msg_event_created",
            "eventCreated": 5678,
            "item": { "type": "user", "delivery": "steer", "payload": { "text": "event" } }
        }))
        .unwrap();
        assert_eq!(event.created, 5678);

        let unknown = parse_inbox_item(&json!({
            "inboxID": "msg_event_unknown_created",
            "item": { "type": "user", "delivery": "steer", "payload": { "text": "unknown" } }
        }))
        .unwrap();
        assert_eq!(unknown.created, 0);
    }

    #[test]
    fn stranded_pending_steer_and_compaction_do_not_make_session_busy() {
        let steer = inbox_with_steer(100, Delivery::Steer);
        assert!(!inbox_active_for(Some(&steer), false, false, false, Some(100)));
        let compaction = inbox_with_compaction(100);
        assert!(!inbox_active_for(Some(&compaction), false, false, false, Some(100)));
        assert!(inbox_active_for(Some(&steer), true, false, false, Some(100)));
        assert!(inbox_active_for(Some(&compaction), false, true, false, Some(100)));
    }

    #[test]
    fn fresh_pending_steer_and_compaction_make_session_busy() {
        let steer = inbox_with_steer(101, Delivery::Steer);
        assert!(inbox_active_for(Some(&steer), false, false, false, Some(100)));
        let compaction = inbox_with_compaction(101);
        assert!(inbox_active_for(Some(&compaction), false, false, false, Some(100)));
        let old = inbox_with_steer(100, Delivery::Steer);
        assert!(inbox_active_for(Some(&old), false, false, false, None));
    }

    #[test]
    fn queued_delivery_never_makes_session_busy() {
        let queued = inbox_with_steer(101, Delivery::Queue);
        assert!(!inbox_active_for(Some(&queued), false, false, false, Some(100)));
        assert!(!inbox_active_for(Some(&queued), true, false, false, Some(100)));
    }

    #[test]
    fn confirmed_stop_suppresses_pending_inbox_work() {
        let steer = inbox_with_steer(101, Delivery::Steer);
        assert!(!inbox_active_for(Some(&steer), false, false, true, Some(100)));
        let compaction = inbox_with_compaction(101);
        assert!(!inbox_active_for(Some(&compaction), false, false, true, Some(100)));
    }
}
