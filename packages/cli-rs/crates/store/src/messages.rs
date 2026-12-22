//! Paged transcripts and streaming message updates.

use indexmap::IndexMap;
use opencode_api::generated::*;
use serde_json::Value;
use std::collections::HashMap;
use std::collections::HashSet;

use crate::changes::Touched;
use crate::core::{Delta, Effect, Head, Ticket};
use crate::driver::Window;
use crate::sessions::{Anchor, SessionKey};
use crate::state::{Error, OVERLAY_LIMIT, State};

/// Sizes of the older pages that a new read of the newest page may read to reach the loaded history
/// (`bridgePageLimits`). They grow: a short gap costs one small page, and the longest gap closed costs three requests.
pub(crate) const BRIDGE_PAGE_LIMITS: [i64; 3] = [20, 40, 140];

/// Messages per page a reader scrolls by, and of the first page `Home` reads.
pub const PAGE_SIZE: i64 = 60;

/// The most messages a reader's window holds before a page it loads drops whole pages at the other end, outside the
/// messages it shows (see [`crate::LoadMore::keep`]).
pub const MAX_MESSAGES: usize = 400;

/// What a head read fetched: the newest page with any bridging older pages (oldest last, as the server returns them),
/// the cursor after the oldest fetched page, and refreshed copies of unsettled kept messages.
pub(crate) struct HeadPages {
    pub(crate) data: Vec<SessionMessageInfo>,
    pub(crate) next: Option<String>,
    /// The cursor to the messages newer than the newest one fetched.
    pub(crate) previous: Option<String>,
    pub(crate) refreshed: HashMap<String, SessionMessageInfo>,
}

/// A message that later events still change (`unsettled`). A client that missed those events holds it as it was.
fn unsettled(message: &SessionMessageInfo) -> bool {
    match message {
        SessionMessageInfo::Assistant(assistant) => {
            assistant.time.completed.is_none()
                || assistant.content.iter().any(|part| {
                    matches!(
                        part,
                        SessionMessageAssistantContentItem::Tool(SessionMessageAssistantTool {
                            state: SessionMessageAssistantToolState::Streaming(_)
                                | SessionMessageAssistantToolState::Running(_),
                            ..
                        })
                    )
                })
        }
        SessionMessageInfo::Shell(shell) => shell.status == SessionMessageShellStatus::Running,
        SessionMessageInfo::Compaction(SessionMessageCompaction::Running(_)) => true,
        _ => false,
    }
}

fn is_idle(message: &SessionMessageInfo) -> bool {
    matches!(message, SessionMessageInfo::Idle(_))
}

/// A message's key in its transcript, never given to another message of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MessageKey(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum StreamPart {
    Text(i64),
    Reasoning(i64),
}

impl StreamPart {
    fn ordinal(self) -> i64 {
        match self {
            Self::Text(ordinal) | Self::Reasoning(ordinal) => ordinal,
        }
    }

    fn key(self) -> PartKey {
        match self {
            Self::Text(ordinal) => PartKey::Text(ordinal),
            Self::Reasoning(ordinal) => PartKey::Reasoning(ordinal),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamState {
    Live,
    Reloaded,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PartKey {
    Text(i64),
    Reasoning(i64),
    Tool(String),
    Unknown(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PartChange {
    Updated,
    Ended,
    Progress,
}

/// One session's loaded messages, oldest first, found by ID or by key.
#[derive(Debug, Clone, Default)]
pub struct Transcript {
    items: Vec<SessionMessageInfo>,
    /// The key of each item.
    keys: Vec<MessageKey>,
    /// The position of each key's item, by key; `u32::MAX` once it left. The next key is its length.
    positions: Vec<u32>,
    index: HashMap<String, usize>,
    /// Parts whose start we saw while their assistant was loaded; untouched parts become `Reloaded` on a head read.
    streaming: HashMap<(MessageKey, StreamPart), StreamState>,
    /// An idle marker was among the items since they were read.
    seen_idle: bool,
    /// The item a trim cut at, whose turn started among the items the trim dropped, and when that turn's prompt was
    /// created if it was among them too.
    front: Option<(MessageKey, Option<f64>)>,
}

impl Transcript {
    pub fn items(&self) -> &[SessionMessageInfo] {
        &self.items
    }

    /// Whether the session's turns end at idle markers: one was loaded since the items were read, even if a trim
    /// dropped it since.
    pub fn seen_idle(&self) -> bool {
        self.seen_idle
    }

    /// When the prompt of the turn the oldest items belong to was created, after a trim dropped it: until an older page
    /// brings the idle marker before them, that turn starts before the items.
    pub fn front_start(&self) -> Option<f64> {
        self.front_turn().flatten()
    }

    /// The oldest items' turn started before them, where a trim cut: `Some`, with when its prompt was created if the
    /// trim dropped it, until an older page brings an idle marker before them.
    fn front_turn(&self) -> Option<Option<f64>> {
        let (key, start) = self.front?;
        let position = self.position(key)?;
        (!self.items[..position].iter().any(is_idle)).then_some(start)
    }

    /// The key of each item.
    pub fn keys(&self) -> &[MessageKey] {
        &self.keys
    }

    pub fn get(&self, id: &str) -> Option<&SessionMessageInfo> {
        self.index.get(id).map(|&position| &self.items[position])
    }

    pub fn contains(&self, id: &str) -> bool {
        self.index.contains_key(id)
    }

    /// The key of message `id`.
    pub fn key(&self, id: &str) -> Option<MessageKey> {
        self.index.get(id).map(|&position| self.keys[position])
    }

    /// Where the message of `key` is.
    pub fn position(&self, key: MessageKey) -> Option<usize> {
        self.positions.get(key.0 as usize).filter(|position| **position != u32::MAX).map(|position| *position as usize)
    }

    pub fn by_key(&self, key: MessageKey) -> Option<&SessionMessageInfo> {
        self.position(key).map(|position| &self.items[position])
    }

    pub(crate) fn get_mut(&mut self, id: &str) -> Option<&mut SessionMessageInfo> {
        let position = *self.index.get(id)?;
        self.items.get_mut(position)
    }

    /// The items to change in place: their number and order stay.
    pub(crate) fn items_mut(&mut self) -> &mut [SessionMessageInfo] {
        &mut self.items
    }

    fn mint(&mut self) -> MessageKey {
        self.positions.push(u32::MAX);
        MessageKey(self.positions.len() as u32 - 1)
    }

    /// Replaces every item. One that was here by ID keeps its key, so its rows stay.
    pub(crate) fn replace(&mut self, items: Vec<SessionMessageInfo>) {
        self.seen_idle |= items.iter().any(is_idle);
        for key in &self.keys {
            self.positions[key.0 as usize] = u32::MAX;
        }
        let mut keys = Vec::with_capacity(items.len());
        for (position, item) in items.iter().enumerate() {
            let kept = self.index.get(item.id()).map(|&old| self.keys[old]);
            let key = match kept.filter(|key| self.positions[key.0 as usize] == u32::MAX) {
                Some(key) => key,
                None => self.mint(),
            };
            self.positions[key.0 as usize] = position as u32;
            keys.push(key);
        }
        (self.items, self.keys) = (items, keys);
        self.index.clear();
        self.reindex(0);
    }

    /// Puts `older` before the items, each under a new key.
    pub(crate) fn prepend(&mut self, mut older: Vec<SessionMessageInfo>) {
        self.seen_idle |= older.iter().any(is_idle);
        let mut keys: Vec<MessageKey> = (0..older.len()).map(|_| self.mint()).collect();
        keys.append(&mut self.keys);
        older.append(&mut self.items);
        (self.items, self.keys) = (older, keys);
        self.reindex(0);
    }

    /// Keeps only the items `keep` accepts, with their keys, and gives back the room of the rest.
    pub(crate) fn retain(&mut self, keep: impl Fn(&SessionMessageInfo) -> bool) {
        for (item, key) in self.items.iter().zip(&self.keys) {
            if !keep(item) {
                self.positions[key.0 as usize] = u32::MAX;
            }
        }
        self.keys.retain(|key| self.positions[key.0 as usize] != u32::MAX);
        self.items.retain(keep);
        self.streaming.retain(|(key, _), _| self.positions[key.0 as usize] != u32::MAX);
        self.index = HashMap::new();
        self.reindex(0);
        self.items.shrink_to_fit();
        self.keys.shrink_to_fit();
        self.forget_turns();
    }

    /// Forgets what the items that left said of the session's turns, after a revert or an eviction.
    fn forget_turns(&mut self) {
        self.seen_idle = self.items.iter().any(is_idle);
        self.front = None;
    }

    /// Appends unless the ID is present; reports whether it did.
    pub(crate) fn append(&mut self, item: SessionMessageInfo) -> bool {
        if self.index.contains_key(item.id()) {
            return false;
        }
        self.seen_idle |= is_idle(&item);
        let key = self.mint();
        self.positions[key.0 as usize] = self.items.len() as u32;
        self.index.insert(item.id().to_owned(), self.items.len());
        self.items.push(item);
        self.keys.push(key);
        true
    }

    /// Replaces the item with the same ID, or appends it.
    pub(crate) fn upsert(&mut self, item: SessionMessageInfo) {
        match self.index.get(item.id()) {
            Some(&position) => {
                self.streaming.retain(|(key, _), _| *key != self.keys[position]);
                self.items[position] = item;
            }
            None => {
                self.append(item);
            }
        }
    }

    /// Removes `id` and returns its former position, if present.
    pub(crate) fn remove(&mut self, id: &str) -> Option<usize> {
        let position = self.index.remove(id)?;
        self.items.remove(position);
        let key = self.keys.remove(position);
        self.streaming.retain(|(stream, _), _| *stream != key);
        self.positions[key.0 as usize] = u32::MAX;
        self.reindex(position);
        Some(position)
    }

    /// Moves the item to the end and returns its former position, if present.
    pub(crate) fn move_last(&mut self, id: &str) -> Option<usize> {
        let position = self.index.get(id).copied()?;
        let item = self.items.remove(position);
        self.items.push(item);
        let key = self.keys.remove(position);
        self.keys.push(key);
        self.reindex(position);
        Some(position)
    }

    /// Drops the first `count` items. When they show where the first kept item's turn started (after an idle marker, or
    /// at the session's first message, `first`), it remembers that, and when the turn's prompt was created if it goes
    /// with them.
    fn drain_front(&mut self, count: usize, first: bool) {
        self.front = self.keys.get(count).copied().zip(self.turn_start(count, first));
        for (item, key) in self.items.drain(..count).zip(self.keys.drain(..count)) {
            self.positions[key.0 as usize] = u32::MAX;
            self.index.remove(item.id());
        }
        self.streaming.retain(|(key, _), _| self.positions[key.0 as usize] != u32::MAX);
        self.reindex(0);
    }

    /// Whether the turn of item `at` started before it, as the items before it or an earlier trim show, with when its
    /// prompt was created if it is before it too. A session without idle markers (legacy) starts a turn at each prompt,
    /// and none is remembered.
    fn turn_start(&self, at: usize, first: bool) -> Option<Option<f64>> {
        let before = &self.items[..at];
        // Past an earlier trim's cut, every item before `at` is of the turn it cut: no idle marker is among them.
        let (from, start) = match before.iter().rposition(is_idle) {
            Some(idle) => (idle + 1, None),
            None if first && self.seen_idle => (0, None),
            None => (0, self.front_turn()?),
        };
        let prompt = before[from..]
            .iter()
            .find(|item| matches!(item, SessionMessageInfo::User(_) | SessionMessageInfo::Synthetic(_)));
        Some(start.or(prompt.map(MessageExt::created)))
    }

    /// Drops every item from `position` on.
    pub(crate) fn truncate(&mut self, position: usize) {
        for key in self.keys.drain(position..) {
            self.positions[key.0 as usize] = u32::MAX;
        }
        self.streaming.retain(|(key, _), _| self.positions[key.0 as usize] != u32::MAX);
        for item in self.items.drain(position..) {
            self.index.remove(item.id());
        }
    }

    fn reindex(&mut self, start: usize) {
        for (position, item) in self.items.iter().enumerate().skip(start) {
            match self.index.get_mut(item.id()) {
                Some(at) => *at = position,
                None => {
                    self.index.insert(item.id().to_owned(), position);
                }
            }
            self.positions[self.keys[position].0 as usize] = position as u32;
        }
    }

    /// The last assistant message that has not completed (`activeAssistant`).
    pub(crate) fn active_assistant(&mut self) -> Option<&mut SessionMessageAssistant> {
        self.items.iter_mut().rev().find_map(|item| match item {
            SessionMessageInfo::Assistant(assistant) if assistant.time.completed.is_none() => Some(assistant),
            _ => None,
        })
    }
}

/// Fields every message member has.
pub trait MessageExt {
    fn created(&self) -> f64;
    fn set_created(&mut self, created: f64);
}

impl MessageExt for SessionMessageInfo {
    fn created(&self) -> f64 {
        self.time_created()
    }

    fn set_created(&mut self, created: f64) {
        match self {
            Self::AgentSwitched(item) => item.time.created = created,
            Self::ModelSwitched(item) => item.time.created = created,
            Self::LocationSwitched(item) => item.time.created = created,
            Self::User(item) => item.time.created = created,
            Self::Synthetic(item) => item.time.created = created,
            Self::System(item) => item.time.created = created,
            Self::Skill(item) => item.time.created = created,
            Self::Shell(item) => item.time.created = created,
            Self::Assistant(item) => item.time.created = created,
            Self::Compaction(SessionMessageCompaction::Running(item)) => item.time.created = created,
            Self::Compaction(SessionMessageCompaction::Completed(item)) => item.time.created = created,
            Self::Compaction(SessionMessageCompaction::Failed(item)) => item.time.created = created,
            Self::Idle(item) => item.time.created = created,
            Self::Compaction(SessionMessageCompaction::Unknown(value)) | Self::Unknown(value) => {
                if let Some(time) = value.get_mut("time").and_then(Value::as_object_mut) {
                    time.insert("created".into(), created.into());
                }
            }
        }
    }
}

/// `SessionMessage.ID.fromEvent`: the projected message of an event shares its ID.
pub(crate) fn from_event(id: &EventID) -> SessionMessageID {
    SessionMessageID(match id.as_str().strip_prefix("evt_") {
        Some(rest) => format!("msg_{rest}"),
        None => id.as_str().to_owned(),
    })
}

/// Empties inline `data:` file payloads, keeping `data:<mime>;base64,` so the item still says
/// what it was (`omitFileData`).
pub(crate) fn omit_file_data(content: &mut [ToolContent]) {
    for item in content {
        let ToolContent::File(file) = item else { continue };
        if file.uri.starts_with("data:") {
            file.uri = format!("data:{};base64,", file.mime);
        }
    }
}

/// A tool file whose `data:` payload [`omit_file_data`] emptied (`isDroppedFile`).
fn is_dropped_file(item: &ToolContent) -> bool {
    let ToolContent::File(file) = item else { return false };
    file.uri.strip_prefix("data:").and_then(|rest| rest.strip_suffix(";base64,")) == Some(file.mime.as_str())
}

fn tool_content(tool: &SessionMessageAssistantTool) -> Option<&[ToolContent]> {
    match &tool.state {
        SessionMessageAssistantToolState::Completed(state) => Some(&state.content),
        SessionMessageAssistantToolState::Error(state) => state.content.as_deref(),
        _ => None,
    }
}

fn has_dropped_file(tool: &SessionMessageAssistantTool) -> bool {
    tool_content(tool).is_some_and(|content| content.iter().any(is_dropped_file))
}

/// `hasDroppedFileData`.
fn has_dropped_file_data(message: &SessionMessageInfo) -> bool {
    let SessionMessageInfo::Assistant(assistant) = message else { return false };
    assistant
        .content
        .iter()
        .any(|part| matches!(part, SessionMessageAssistantContentItem::Tool(tool) if has_dropped_file(tool)))
}

fn omit_message_file_data(message: &mut SessionMessageInfo) {
    let SessionMessageInfo::Assistant(assistant) = message else { return };
    for part in &mut assistant.content {
        let SessionMessageAssistantContentItem::Tool(tool) = part else { continue };
        match &mut tool.state {
            SessionMessageAssistantToolState::Completed(state) => omit_file_data(&mut state.content),
            SessionMessageAssistantToolState::Error(state) => {
                if let Some(content) = &mut state.content {
                    omit_file_data(content);
                }
            }
            _ => {}
        }
    }
}

/// Drops what no reader of the store uses and what it would cost to keep: the provider's replay state (`native`,
/// reasoning signatures among it), the step's snapshots and raw finish reason, and a running tool's durable `data`. Of
/// a compaction's `native` only whether it carries the provider's window stays (`{ "messages": true }`), which its row
/// shows.
fn drop_unread(message: &mut SessionMessageInfo) {
    match message {
        SessionMessageInfo::Assistant(assistant) => {
            (assistant.native, assistant.snapshot, assistant.raw_finish) = (None, None, None);
            for part in &mut assistant.content {
                match part {
                    SessionMessageAssistantContentItem::Text(text) => text.native = None,
                    SessionMessageAssistantContentItem::Reasoning(reasoning) => reasoning.native = None,
                    SessionMessageAssistantContentItem::Tool(tool) => {
                        tool.native = None;
                        if let SessionMessageAssistantToolState::Running(state) = &mut tool.state {
                            state.data = None;
                        }
                    }
                    SessionMessageAssistantContentItem::Unknown(_) => {}
                }
            }
        }
        SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(done)) => {
            done.native = provider_window(done.native.as_ref());
        }
        _ => {}
    }
}

/// `{ "messages": true }` when a compaction's `native` carries the provider's window.
fn provider_window(native: Option<&SessionMessageNative>) -> Option<SessionMessageNative> {
    let messages = native?.get("messages")?;
    let empty = match messages {
        Value::Null => true,
        Value::Bool(value) => !value,
        Value::Number(number) => number.as_f64().is_none_or(|number| number == 0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(_) | Value::Object(_) => false,
    };
    (!empty).then(|| SessionMessageNative::from([("messages".to_owned(), Value::Bool(true))]))
}

impl State {
    pub fn messages(&self, session: &SessionID) -> &[SessionMessageInfo] {
        self.transcript(session).map(Transcript::items).unwrap_or_default()
    }

    pub fn transcript(&self, session: &SessionID) -> Option<&Transcript> {
        self.sessions.get(session)?.transcript.as_ref()
    }

    pub fn message(&self, session: &SessionID, message: &str) -> Option<&SessionMessageInfo> {
        self.transcript(session)?.get(message)
    }

    /// True while older pages remain (`message.more`).
    pub fn has_more_messages(&self, session: &SessionID) -> bool {
        self.sessions.get(session).is_some_and(|session| session.cursor.is_some())
    }

    /// True while the loaded messages stop short of the newest (a reader paged away from the tail): live events then
    /// change the loaded messages but add none, and [`crate::Data::message_latest`] reads the newest page again.
    pub fn has_newer_messages(&self, session: &(impl AsRef<str> + ?Sized)) -> bool {
        self.sessions.get(session.as_ref()).is_some_and(|session| session.newer.is_some() || session.reattaching)
    }

    /// The loaded messages stop short of the newest and no head read replaces them: live events add no rows.
    pub(crate) fn beyond_tail(&self, session: &(impl AsRef<str> + ?Sized)) -> bool {
        self.sessions.get(session.as_ref()).is_some_and(|session| session.newer.is_some())
    }

    /// The newest page of `session` is read, and no invalidation came after.
    pub fn messages_read(&self, session: &SessionID) -> bool {
        let read = crate::reads::Read::Session(session.as_str(), crate::reads::SessionRead::Messages);
        matches!(self.read_state(read), Some(crate::reads::ReadState::Done))
    }

    pub fn messages_loading(&self, session: &SessionID) -> bool {
        self.sessions.get(session).is_some_and(|session| session.loading)
    }

    pub(crate) fn stored(&self, mut message: SessionMessageInfo) -> SessionMessageInfo {
        if self.omit_file_data {
            omit_message_file_data(&mut message);
        }
        drop_unread(&mut message);
        message
    }

    /// The transcript of `session`, created empty when missing (`draft[sessionID] ??= []`).
    pub(crate) fn transcript_mut(&mut self, session: &SessionID) -> &mut Transcript {
        self.sessions.get_or_insert(session).transcript.get_or_insert_default()
    }

    /// Whether live events add rows to `session`'s transcript. Those of a subagent nobody opened or an evicted session
    /// would only hold memory nobody reads, until a read of its newest page follows it again.
    pub(crate) fn follows(&self, session: &SessionID) -> bool {
        self.sessions.get(session).is_none_or(|record| {
            !record.unfollowed
                || record.transcript.is_some()
                || record.head_read.is_some()
                || record.reads[crate::reads::SessionRead::Messages].has()
        })
    }

    /// Appends `item` unless present (`message.insert`); reports whether it inserted the row.
    pub(crate) fn insert_message(&mut self, session: &SessionID, item: SessionMessageInfo) -> bool {
        // A session the store found missing shows nothing, whatever arrives late (model O9). A new row is newer than
        // a window that stops short of the newest.
        if self.is_missing(session) || !self.follows(session) || self.beyond_tail(session) {
            return false;
        }
        let key = self.sessions.entry(session);
        let record = &mut self.sessions[key];
        let transcript = record.transcript.get_or_insert_default();
        if !transcript.append(item) {
            return false;
        }
        if let Some(read) = &mut record.head_read
            && let Some(item) = transcript.items().last()
        {
            read.record_created(self.event_seq, item.id());
        }
        self.touch_key(key, Touched::SHAPE);
        true
    }

    pub(crate) fn upsert_message(&mut self, session: &SessionID, item: SessionMessageInfo) {
        // This client's own submissions show wherever they go.
        if !self.outbox.contains(item.id()) && !self.follows(session) {
            return;
        }
        let id = SessionMessageID(item.id().to_owned());
        // Not even this client's own submission: it would sit after the page the reader looks at.
        let beyond = self.beyond_tail(session);
        let transcript = self.transcript_mut(session);
        if transcript.contains(&id.0) {
            transcript.upsert(item);
            self.message_changed(session, &id);
            return;
        }
        if beyond {
            return;
        }
        transcript.append(item);
        self.touch(session, Touched::SHAPE);
    }

    /// Records a row the current event created, with its `durable.seq`, for the head read in flight.
    pub(crate) fn created(&mut self, session: &SessionID, id: &str) {
        if let Some(read) = self.sessions.get_mut(session).and_then(|session| session.head_read.as_mut()) {
            read.record_created(self.event_seq, id);
        }
    }

    /// Records an existing row edited while a head read is in flight.
    fn mark_row_changed(&mut self, session: &SessionID, id: &SessionMessageID) {
        if let Some(read) = self.sessions.get_mut(session).and_then(|session| session.head_read.as_mut()) {
            read.record_touched(id.as_str());
        }
    }

    /// True when a compaction settlement at `seq` or newer was already processed for a followed `session`.
    pub(crate) fn seen_compaction(&mut self, session: &SessionID, seq: i64) -> bool {
        if self.is_missing(session) || !self.follows(session) {
            return false;
        }
        let record = self.sessions.get_or_insert(session);
        if record.compaction_seq.is_some_and(|last| last >= seq) {
            return true;
        }
        record.compaction_seq = Some(seq);
        false
    }

    /// Marks the active head read for revalidation when a durable assistant event targets a row that is not loaded.
    pub(crate) fn check_missed_assistant(&mut self, event: &V2Event) {
        if self.event_seq.is_none() {
            return;
        }
        let Some((session, message)) = assistant_target(event) else { return };
        let Some(record) = self.sessions.get_mut(session) else { return };
        let Some(read) = &mut record.head_read else { return };
        if !record.transcript.as_ref().is_some_and(|transcript| transcript.contains(message.as_str())) {
            read.missed = true;
        }
    }

    /// Records a durable edit for the head read of its session in flight, to replay onto the page.
    pub(crate) fn record_edit(&mut self, event: &V2Event) {
        let Some(read) = edit_session(event)
            .and_then(|session| self.sessions.get_mut(session))
            .and_then(|session| session.head_read.as_mut())
        else {
            return;
        };
        if read.room() {
            read.edits.push(event.clone());
        }
    }

    /// The head read `head`, while it is still the active read of its transcript window.
    fn live_head(&self, head: &Head) -> Option<&HeadRead> {
        let record = self.sessions.get(&head.session)?;
        if record.incarnation != head.incarnation {
            return None;
        }
        record.head_read.as_ref().filter(|read| read.ticket == head.read)
    }

    /// Where the loaded messages that are where the server placed them are in the transcript, oldest first: none
    /// when the transcript is not anchored or `read` overflowed, and excluding pending/outbox inputs (which sit where
    /// they were admitted until delivered) and rows events created during `read` (which `publish_head` places by
    /// `durable.seq`).
    fn history_for_head(&self, session: &SessionID, read: &HeadRead) -> Vec<usize> {
        let Some(record) = self.sessions.get(session) else { return Vec::new() };
        if read.overflowed {
            return Vec::new();
        }
        let Some(transcript) = &record.transcript else { return Vec::new() };
        let items = match record.anchored {
            Anchor::None => return Vec::new(),
            Anchor::Live => transcript.items(),
            Anchor::Prefix(n) => &transcript.items()[..n.min(transcript.items().len())],
        };
        let pending: HashSet<&str> = self.inputs(session).into_iter().collect();
        let created: HashSet<&str> = read.created.iter().map(|(id, _)| id.as_str()).collect();
        items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                let id = item.id();
                !self.outbox.contains(id) && !pending.contains(id) && !created.contains(id)
            })
            .map(|(position, _)| position)
            .collect()
    }

    /// The oldest loaded history ID when `first` does not fall inside it (`apart`, history half), or `None` when
    /// `head` ended, has no anchored history, or already meets it.
    pub(crate) fn head_gap(&self, head: &Head, first: &str) -> Option<String> {
        let read = self.live_head(head)?;
        let items = self.messages(&head.session);
        let history = self.history_for_head(&head.session, read);
        let oldest = items[*history.first()?].id();
        (!history.iter().any(|&position| items[position].id() == first)).then(|| oldest.to_owned())
    }

    /// Loaded messages older than `first` that are still running and must be read again while `head` is live.
    pub(crate) fn head_unsettled(&self, head: &Head, first: &str) -> Vec<SessionMessageID> {
        let Some(read) = self.live_head(head) else { return Vec::new() };
        let items = self.messages(&head.session);
        let history = self.history_for_head(&head.session, read);
        let Some(at) = history.iter().position(|&position| items[position].id() == first) else { return Vec::new() };
        history[..at]
            .iter()
            .map(|&position| &items[position])
            .filter(|item| unsettled(item))
            .map(|item| SessionMessageID(item.id().to_owned()))
            .collect()
    }

    /// Publishes the head pages of a transcript (models M2); true when the order of what overtook the read is unknown,
    /// so it must read again.
    ///
    /// When the fetched pages start inside the loaded anchored history, the loaded messages before them stay (with
    /// refreshed copies for any that were still running) along with their cursor; otherwise the fetched pages replace
    /// the transcript. A row an event created during the read that the pages lack is placed by its `durable.seq`
    /// against a page row also created during the read: higher means newer than the page, so it is appended; lower
    /// means older than the page, so it is dropped, and an older page brings it back. Without such a page row (and
    /// with older rows on the server) the order is unknown: the transcript is published without it and read again.
    /// Message IDs never decide the order. A page row created during the read keeps its local copy; the durable edits
    /// that overtook the read then replay onto the rest. Each sets a whole value, so a replay the page holds changes
    /// nothing.
    ///
    /// The kept messages stay where they are, or move: a long transcript is never copied to be compared.
    fn publish_head(&mut self, session: &SessionID, mut read: HeadRead, pages: HeadPages) -> bool {
        let cuts = page_cuts(&pages.data, pages.next.clone(), pages.previous.clone(), false);
        let mut seen_fetched = HashSet::new();
        let mut fetched: Vec<_> = pages
            .data
            .into_iter()
            .filter(|item| seen_fetched.insert(item.id().to_owned()))
            .map(|item| self.stored(item))
            .collect();
        fetched.reverse();
        if let Some(fallback) = read.fallback.clone()
            && let Some(SessionMessageInfo::Compaction(settled)) = self.message(session, &fallback).cloned()
        {
            reconcile_compaction_fallback(&mut fetched, &fallback, settled, &mut read);
        }
        let ids: HashSet<String> = fetched.iter().map(|item| item.id().to_owned()).collect();
        let refreshed: HashMap<String, SessionMessageInfo> =
            pages.refreshed.into_iter().map(|(id, item)| (id, self.stored(item))).collect();
        // The pages the reader loaded stay when the fetched messages start inside them: the messages before that point
        // cannot have been removed, since a revert removes from its boundary to the end. `prefix` holds their
        // positions in the transcript, ascending.
        let prefix: Option<Vec<usize>> = fetched.first().and_then(|first| {
            let items = self.messages(session);
            let mut history = self.history_for_head(session, &read);
            let at = history.iter().position(|&position| items[position].id() == first.id())?;
            if history[..at].iter().any(|&position| ids.contains(items[position].id())) {
                return None;
            }
            history.truncate(at);
            Some(history)
        });
        // Kept pages keep the cursor to the page before them. When `fetched` starts at the first loaded message
        // (`prefix` is empty) and the server reports no older pages, drop the old cursor too.
        let kept_cursor = match (&prefix, &pages.next) {
            (Some(_), Some(_)) => true,
            (Some(kept), None) => !kept.is_empty(),
            _ => false,
        };
        let next = match kept_cursor {
            true => self.sessions.get(session).and_then(|record| record.cursor.clone()),
            false => pages.next,
        };
        let prefix = prefix.unwrap_or_default();
        let transcript = self.transcript(session);
        let in_prefix = |id: &str| {
            let position = transcript.and_then(|transcript| transcript.index.get(id));
            position.is_some_and(|position| prefix.binary_search(position).is_ok())
        };
        let mut kept = ids.clone();
        let anchor = fetched
            .iter()
            .filter_map(|item| read.created.iter().find(|(created, _)| created == item.id()).map(|(_, seq)| *seq))
            .min();
        let mut streamed: Vec<&(String, i64)> =
            read.created.iter().filter(|(id, _)| !kept.contains(id) && !in_prefix(id)).collect();
        let unknown = read.overflowed || (next.is_some() && anchor.is_none() && !streamed.is_empty());
        streamed.sort_by_key(|(_, seq)| *seq);
        let streamed: Vec<_> = streamed
            .into_iter()
            .filter(|(id, seq)| {
                !unknown && (next.is_none() || Some(*seq) > anchor) && !in_prefix(id) && kept.insert(id.clone())
            })
            .filter_map(|(id, _)| self.message(session, id).cloned())
            .collect();
        // Merge live row updates into fetched and refreshed copies; unmerged server copies still replay `read.edits`.
        let mut server_only = HashSet::new();
        let mut missed = read.missed;
        let created_ids: HashSet<&str> = read.created.iter().map(|(id, _)| id.as_str()).collect();
        let mut merge = |item: SessionMessageInfo| {
            let live = !read.overflowed && (read.touched.contains(item.id()) || created_ids.contains(item.id()));
            match live.then(|| self.message(session, item.id())).flatten() {
                Some(current) => {
                    let (merged, did_merge) = merge_row(item, current, &read.parts, &mut missed);
                    if !did_merge {
                        server_only.insert(merged.id().to_owned());
                    }
                    merged
                }
                None => {
                    server_only.insert(item.id().to_owned());
                    item
                }
            }
        };
        let mut refreshed: HashMap<String, SessionMessageInfo> =
            refreshed.into_iter().filter(|(id, _)| in_prefix(id)).map(|(id, item)| (id, merge(item))).collect();
        let fetched: Vec<_> = fetched.into_iter().map(&mut merge).collect();
        // A read racing an admission must not wipe its local transcript row.
        let admitted: HashSet<&str> = self
            .pending(session)
            .iter()
            .filter(|item| matches!(item, SessionInboxInfo::User(_) | SessionInboxInfo::Synthetic(_)))
            .map(|item| item.id())
            .collect();
        let mut local: Vec<_> = self
            .messages(session)
            .iter()
            .filter(|item| {
                (self.outbox.contains(item.id()) || admitted.contains(item.id()))
                    && !in_prefix(item.id())
                    && kept.insert(item.id().to_owned())
            })
            .cloned()
            .collect();
        // A window short of the tail dropped the rows of the inbox: they show again with the tail.
        let unshown =
            self.pending(session).iter().filter(|item| !in_prefix(item.id()) && kept.insert(item.id().to_owned()));
        local.extend(unshown.filter_map(crate::inbox::row));
        // The transcript only holds delivered input, so a pending row it contains missed its
        // inbox.delivered event (and maybe its enqueued echo) while the event stream was down.
        let delivered: Vec<String> =
            admitted.iter().filter(|id| ids.contains(**id)).map(|id| (*id).to_owned()).collect();
        let mut rest = fetched;
        rest.extend(streamed);
        rest.extend(local);
        for id in &delivered {
            self.outbox.remove(id);
            self.remove_pending(session, id);
        }
        let key = self.sessions.entry(session);
        let record = &mut self.sessions[key];
        record.anchored = if unknown { Anchor::Prefix(prefix.len() + rest.len()) } else { Anchor::Live };
        let paged = record.cursor.is_some() == next.is_some() && record.transcript.is_some();
        record.cursor = next;
        record.cursor_asc &= kept_cursor;
        record.reattaching = false;
        let transcript = record.transcript.get_or_insert_default();
        // Like TS `reconcile`: the same IDs in the same order only update the changed messages.
        let same = paged
            && transcript.items.len() == prefix.len() + rest.len()
            && prefix.iter().enumerate().all(|(at, position)| at == *position)
            && transcript.items[prefix.len()..]
                .iter()
                .map(SessionMessageInfo::id)
                .eq(rest.iter().map(SessionMessageInfo::id));
        if same {
            let mut changed = false;
            let fresh = prefix
                .iter()
                .filter_map(|&position| Some((position, refreshed.remove(transcript.items[position].id())?)));
            let rest = rest.into_iter().enumerate().map(|(offset, message)| (prefix.len() + offset, message));
            for (position, message) in fresh.collect::<Vec<_>>().into_iter().chain(rest) {
                if transcript.items[position] != message {
                    self.log.message(key, transcript.keys[position]);
                    transcript.items[position] = message;
                    changed = true;
                }
            }
            if changed {
                self.touch_key(key, Touched::CONTENT);
            }
        } else {
            let mut wanted = prefix.iter().copied().peekable();
            let mut messages: Vec<_> = std::mem::take(&mut transcript.items)
                .into_iter()
                .enumerate()
                .filter(|(position, _)| wanted.next_if_eq(position).is_some())
                .map(|(_, item)| refreshed.remove(item.id()).unwrap_or(item))
                .collect();
            messages.extend(rest);
            transcript.replace(messages);
            self.touch_key(key, Touched::SHAPE);
        }
        // A replayed edit already asked for what it reads when it arrived.
        let mut ignored = Vec::new();
        for event in &read.edits {
            if should_replay(self, session, event, &server_only) {
                self.apply(event, &mut ignored);
            }
        }
        // Reloaded streams wait for full values. Streams updated during the read retain their live status.
        let transcript = self.transcript_mut(session);
        let (items, positions) = (&transcript.items, &transcript.positions);
        transcript.streaming.retain(|&(msg_key, part), state| {
            let Some(&pos) = positions.get(msg_key.0 as usize).filter(|pos| **pos != u32::MAX) else {
                return false;
            };
            let SessionMessageInfo::Assistant(assistant) = &items[pos as usize] else { return false };
            if assistant.time.completed.is_some() {
                return false;
            }
            if !read.parts.get(assistant.id.as_str()).is_some_and(|parts| parts.contains_key(&part.key())) {
                *state = StreamState::Reloaded;
            }
            true
        });
        self.add_cuts(key, cuts);
        unknown || missed
    }

    /// Edits one loaded assistant message; drops the edit when it is not loaded (`editAssistant`).
    pub(crate) fn edit_assistant(
        &mut self,
        session: &(impl AsRef<str> + ?Sized),
        message: &(impl AsRef<str> + ?Sized),
        f: impl FnOnce(&mut SessionMessageAssistant),
    ) {
        self.edit_parts(session, message, |assistant, _, _, _| {
            f(assistant);
            true
        });
    }

    fn edit_parts(
        &mut self,
        session: &(impl AsRef<str> + ?Sized),
        message: &(impl AsRef<str> + ?Sized),
        f: impl FnOnce(
            &mut SessionMessageAssistant,
            MessageKey,
            &mut HashMap<(MessageKey, StreamPart), StreamState>,
            Option<&mut HeadRead>,
        ) -> bool,
    ) {
        let Some((key, position)) = self.edited(session.as_ref(), message.as_ref()) else { return };
        let record = &mut self.sessions[key];
        let Some(transcript) = &mut record.transcript else { return };
        let SessionMessageInfo::Assistant(assistant) = &mut transcript.items[position] else { return };
        let message = transcript.keys[position];
        if !f(assistant, message, &mut transcript.streaming, record.head_read.as_mut()) {
            return;
        }
        if let Some(read) = &mut record.head_read {
            read.record_touched(assistant.id.as_str());
        }
        self.touch_message(key, message);
    }

    /// Where `message` of `session` is. A run of deltas edits one message, so the last place found is checked first:
    /// two ID comparisons in place of two hashes.
    fn edited(&mut self, session: &str, message: &str) -> Option<(SessionKey, usize)> {
        if let Some((key, position)) = self.last_edited
            && let Some(record) = self.sessions.live(key)
            && record.id.as_str() == session
            && record.transcript.as_ref()?.items().get(position).is_some_and(|item| item.id() == message)
        {
            return Some((key, position));
        }
        let key = self.sessions.key(session)?;
        let transcript = self.sessions[key].transcript.as_ref()?;
        let position = transcript.position(transcript.key(message)?)?;
        self.last_edited = Some((key, position));
        Some((key, position))
    }

    /// Edits the latest tool part with `tool` (`editTool`).
    fn edit_tool(
        &mut self,
        session: &(impl AsRef<str> + ?Sized),
        message: &(impl AsRef<str> + ?Sized),
        tool: &str,
        durable: bool,
        f: impl FnOnce(&mut SessionMessageAssistantTool, Option<&mut HeadRead>) -> Option<PartChange>,
    ) {
        self.edit_parts(session, message, |assistant, _, _, mut read| {
            let part = assistant.content.iter_mut().rev().find_map(|part| match part {
                SessionMessageAssistantContentItem::Tool(part) if part.id == tool => Some(part),
                _ => None,
            });
            let Some(part) = part else {
                if durable && let Some(read) = read {
                    read.missed = true;
                }
                return false;
            };
            let Some(change) = f(part, read.as_deref_mut()) else { return false };
            if let Some(read) = read {
                read.record_part(assistant.id.as_str(), PartKey::Tool(tool.to_owned()), change);
            }
            true
        });
    }

    pub(crate) fn on_step_started(&mut self, event: &SessionStepStarted) {
        let data = &event.data;
        let session = &data.session_id;
        let started = data.started as f64;
        if self.is_missing(session) || !self.follows(session) {
            return;
        }
        let transcript = self.transcript_mut(session);
        if let Some(SessionMessageInfo::Assistant(existing)) = transcript.get_mut(&data.assistant_message_id.0) {
            if existing.time.completed.is_some() || started <= existing.time.created {
                return;
            }
            existing.agent = data.agent.clone();
            existing.model = data.model.clone();
            existing.credential_id = data.credential_id.clone();
            existing.retry = None;
            existing.error = None;
            existing.finish = None;
            existing.time.created = started;
            existing.time.first_token = None;
            existing.time.streamed = None;
            existing.time.completed = None;
            self.mark_row_changed(session, &data.assistant_message_id);
            self.message_changed(session, &data.assistant_message_id);
            return;
        }
        if let Some(current) = transcript.active_assistant() {
            current.time.completed = Some(event.created);
            let id = current.id.clone();
            self.mark_row_changed(session, &id);
            self.message_changed(session, &id);
        }
        self.clear_retry(session);
        let assistant = SessionMessageAssistant {
            id: data.assistant_message_id.clone(),
            r#type: tag::Assistant,
            agent: data.agent.clone(),
            model: data.model.clone(),
            credential_id: data.credential_id.clone(),
            metadata: event.metadata.clone(),
            time: SessionMessageAssistantTime { created: started, ..Default::default() },
            ..Default::default()
        };
        self.insert_message(session, SessionMessageInfo::Assistant(assistant));
    }

    pub(crate) fn on_step_first_token(&mut self, event: &SessionStepFirstToken) {
        let created = event.created;
        self.edit_assistant(&event.data.session_id, &event.data.assistant_message_id, |assistant| {
            assistant.time.first_token = Some(created)
        });
    }

    pub(crate) fn on_step_streamed(&mut self, event: &SessionStepStreamed) {
        let created = event.created;
        self.edit_assistant(&event.data.session_id, &event.data.assistant_message_id, |assistant| {
            assistant.time.streamed = Some(created)
        });
    }

    pub(crate) fn on_step_ended(&mut self, event: &SessionStepEnded) {
        let data = &event.data;
        self.edit_assistant(&data.session_id, &data.assistant_message_id, |assistant| {
            assistant.time.completed = Some(event.created);
            assistant.finish = Some(data.finish.clone());
            assistant.cost = Some(data.cost);
            assistant.tokens = Some(data.tokens.clone());
        });
    }

    pub(crate) fn on_step_failed(&mut self, event: &SessionStepFailed) {
        let data = &event.data;
        self.edit_assistant(&data.session_id, &data.assistant_message_id, |assistant| {
            assistant.time.completed = Some(event.created);
            assistant.finish = Some(SessionMessageAssistantFinish::from(data.finish.as_deref().unwrap_or("error")));
            assistant.error = Some(data.error.clone());
            assistant.retry = None;
            if let (Some(cost), Some(tokens)) = (data.cost, &data.tokens) {
                assistant.cost = Some(cost);
                assistant.tokens = Some(tokens.clone());
            }
        });
    }

    fn edit_fragment(
        &mut self,
        session: &(impl AsRef<str> + ?Sized),
        message: &(impl AsRef<str> + ?Sized),
        part: StreamPart,
        created: f64,
        update: FragmentUpdate<'_>,
    ) {
        self.edit_parts(session, message, |assistant, key, streaming, read| {
            let Ok(ordinal) = usize::try_from(part.ordinal()) else { return false };
            let is_text = matches!(part, StreamPart::Text(_));
            let count = assistant
                .content
                .iter()
                .filter(|item| match item {
                    SessionMessageAssistantContentItem::Text(_) => is_text,
                    SessionMessageAssistantContentItem::Reasoning(_) => !is_text,
                    _ => false,
                })
                .count();
            if matches!(update, FragmentUpdate::Started) {
                if ordinal < count {
                    return false;
                }
                if ordinal > count {
                    if let Some(read) = read {
                        read.missed = true;
                    }
                    return false;
                }
                streaming.insert((key, part), StreamState::Live);
                if let Some(read) = read {
                    read.record_part(assistant.id.as_str(), part.key(), PartChange::Updated);
                }
                let item = match part {
                    StreamPart::Text(_) => SessionMessageAssistantContentItem::Text(SessionMessageAssistantText {
                        r#type: tag::Text,
                        ..Default::default()
                    }),
                    StreamPart::Reasoning(_) => {
                        SessionMessageAssistantContentItem::Reasoning(SessionMessageAssistantReasoning {
                            r#type: tag::Reasoning,
                            text: String::new(),
                            native: None,
                            time: Some(SessionMessageShellTime { created, completed: None }),
                        })
                    }
                };
                assistant.content.push(item);
                return true;
            }
            let target = assistant
                .content
                .iter_mut()
                .filter(|item| match item {
                    SessionMessageAssistantContentItem::Text(_) => is_text,
                    SessionMessageAssistantContentItem::Reasoning(_) => !is_text,
                    _ => false,
                })
                .nth(ordinal);
            if matches!(
                target,
                Some(SessionMessageAssistantContentItem::Reasoning(reasoning))
                    if reasoning.time.as_ref().is_some_and(|time| time.completed.is_some())
            ) {
                return false;
            }
            match update {
                FragmentUpdate::Started => unreachable!(),
                FragmentUpdate::Delta(delta) => {
                    let Some(target) = target else { return false };
                    if assistant.time.completed.is_some() || ordinal + 1 != count {
                        return false;
                    }
                    let text = match target {
                        SessionMessageAssistantContentItem::Text(part) => &mut part.text,
                        SessionMessageAssistantContentItem::Reasoning(part) => &mut part.text,
                        _ => return false,
                    };
                    if streaming.get(&(key, part)) != Some(&StreamState::Live) && text.is_empty() {
                        return false;
                    }
                    text.push_str(delta);
                    if let Some(read) = read {
                        read.record_part(assistant.id.as_str(), part.key(), PartChange::Updated);
                    }
                    true
                }
                FragmentUpdate::Ended(full) => {
                    let reloaded = streaming.remove(&(key, part)) == Some(StreamState::Reloaded);
                    let Some(target) = target else {
                        if let Some(read) = read {
                            read.missed = true;
                            return false;
                        }
                        // A reload can replace a stream we saw start with just its empty placeholder.
                        if reloaded
                            && is_text
                            && let Some(last) = last_text(assistant).filter(|p| p.text.is_empty())
                        {
                            last.text = full.to_owned();
                            return true;
                        }
                        return false;
                    };
                    match target {
                        SessionMessageAssistantContentItem::Text(part) => part.text = full.to_owned(),
                        SessionMessageAssistantContentItem::Reasoning(part) => {
                            part.text = full.to_owned();
                            part.time = Some(SessionMessageShellTime {
                                created: part.time.as_ref().map_or(created, |time| time.created),
                                completed: Some(created),
                            });
                        }
                        _ => return false,
                    }
                    if let Some(read) = read {
                        read.record_part(assistant.id.as_str(), part.key(), PartChange::Ended);
                    }
                    true
                }
            }
        });
    }

    pub(crate) fn on_text_started(&mut self, session: &SessionID, message: &SessionMessageID, ordinal: i64) {
        self.edit_fragment(session, message, StreamPart::Text(ordinal), 0.0, FragmentUpdate::Started);
    }

    pub(crate) fn on_text_ended(&mut self, data: &SessionTextEndedData) {
        let part = StreamPart::Text(data.ordinal);
        self.edit_fragment(&data.session_id, &data.assistant_message_id, part, 0.0, FragmentUpdate::Ended(&data.text));
    }

    pub(crate) fn on_reasoning_started(&mut self, event: &SessionReasoningStarted) {
        let data = &event.data;
        let part = StreamPart::Reasoning(data.ordinal);
        self.edit_fragment(&data.session_id, &data.assistant_message_id, part, event.created, FragmentUpdate::Started);
    }

    pub(crate) fn on_reasoning_ended(&mut self, event: &SessionReasoningEnded) {
        let data = &event.data;
        let part = StreamPart::Reasoning(data.ordinal);
        let update = FragmentUpdate::Ended(&data.text);
        self.edit_fragment(&data.session_id, &data.assistant_message_id, part, event.created, update);
    }

    pub(crate) fn on_tool_input_started(&mut self, event: &SessionToolInputStarted) {
        let data = &event.data;
        self.edit_parts(&data.session_id, &data.assistant_message_id, |assistant, _, _, read| {
            if assistant
                .content
                .iter()
                .any(|part| matches!(part, SessionMessageAssistantContentItem::Tool(tool) if tool.id == data.id))
            {
                return false;
            }
            if let Some(read) = read {
                read.record_part(assistant.id.as_str(), PartKey::Tool(data.id.clone()), PartChange::Updated);
            }
            assistant.content.push(SessionMessageAssistantContentItem::Tool(SessionMessageAssistantTool {
                r#type: tag::Tool,
                id: data.id.clone(),
                name: data.name.clone(),
                executed: None,
                native: None,
                time: SessionMessageAssistantToolTime { created: event.created, ..Default::default() },
                state: SessionMessageAssistantToolState::Streaming(SessionMessageToolStateStreaming {
                    status: tag::Streaming,
                    input: String::new(),
                }),
            }));
            true
        });
    }

    pub(crate) fn on_tool_input_ended(&mut self, data: &SessionToolInputEndedData) {
        self.edit_tool(&data.session_id, &data.assistant_message_id, &data.id, true, |tool, _| {
            let SessionMessageAssistantToolState::Streaming(state) = &mut tool.state else { return None };
            state.input.clone_from(&data.text);
            Some(PartChange::Ended)
        });
    }

    pub(crate) fn on_tool_called(&mut self, event: &SessionToolCalled) {
        let data = &event.data;
        self.edit_tool(&data.session_id, &data.assistant_message_id, &data.id, true, |tool, _| {
            if !matches!(tool.state, SessionMessageAssistantToolState::Streaming(_)) {
                return None;
            }
            tool.time.ran = Some(event.created);
            tool.executed = Some(data.executed);
            tool.state = SessionMessageAssistantToolState::Running(SessionMessageToolStateRunning {
                status: tag::Running,
                input: data.input.clone(),
                metadata: Default::default(),
                data: None,
            });
            Some(PartChange::Updated)
        });
    }

    pub(crate) fn on_tool_progress(&mut self, data: &SessionToolProgressData) {
        self.edit_tool(&data.session_id, &data.assistant_message_id, &data.id, false, |tool, _| {
            let SessionMessageAssistantToolState::Running(state) = &mut tool.state else { return None };
            state.metadata.clone_from(&data.metadata);
            Some(PartChange::Progress)
        });
    }

    pub(crate) fn on_tool_success(&mut self, event: &SessionToolSuccess) {
        let data = &event.data;
        let omit = self.omit_file_data;
        self.edit_tool(&data.session_id, &data.assistant_message_id, &data.id, true, |tool, read| {
            let SessionMessageAssistantToolState::Running(state) = &tool.state else {
                if matches!(tool.state, SessionMessageAssistantToolState::Streaming(_))
                    && let Some(read) = read
                {
                    read.missed = true;
                }
                return None;
            };
            let mut content = data.content.clone();
            if omit {
                omit_file_data(&mut content);
            }
            tool.state = SessionMessageAssistantToolState::Completed(SessionMessageToolStateCompleted {
                status: tag::Completed,
                input: state.input.clone(),
                metadata: data.metadata.clone(),
                content,
            });
            tool.executed = Some(data.executed || tool.executed == Some(true));
            tool.time.completed = Some(event.created);
            Some(PartChange::Ended)
        });
    }

    pub(crate) fn on_tool_failed(&mut self, event: &SessionToolFailed) {
        let data = &event.data;
        let omit = self.omit_file_data;
        self.edit_tool(&data.session_id, &data.assistant_message_id, &data.id, true, |tool, _| {
            let input = match &tool.state {
                SessionMessageAssistantToolState::Streaming(_) => Default::default(),
                SessionMessageAssistantToolState::Running(state) => state.input.clone(),
                _ => return None,
            };
            let mut content = data.content.clone();
            if omit && let Some(content) = &mut content {
                omit_file_data(content);
            }
            tool.state = SessionMessageAssistantToolState::Error(SessionMessageToolStateError {
                status: tag::Error,
                error: data.error.clone(),
                input,
                metadata: data.metadata.clone(),
                content,
            });
            tool.executed = Some(data.executed || tool.executed == Some(true));
            tool.time.completed = Some(event.created);
            Some(PartChange::Ended)
        });
    }

    pub(crate) fn on_retry_scheduled(&mut self, data: &SessionRetryScheduledData) {
        self.edit_assistant(&data.session_id, &data.assistant_message_id, |assistant| {
            assistant.retry = Some(SessionMessageAssistantRetry {
                attempt: data.attempt,
                at: data.at as f64,
                error: data.error.clone(),
            });
        });
    }

    /// A failed stream can retry after its assistant message has already completed.
    pub(crate) fn clear_retry(&mut self, session: &SessionID) {
        let transcript = self.sessions.get_mut(session).and_then(|session| session.transcript.as_mut());
        let Some(current) = transcript.and_then(|transcript| {
            transcript.items.iter_mut().rev().find_map(|message| match message {
                SessionMessageInfo::Assistant(assistant) => Some(assistant),
                _ => None,
            })
        }) else {
            return;
        };
        if current.retry.take().is_some() {
            let id = current.id.clone();
            self.mark_row_changed(session, &id);
            self.message_changed(session, &id);
        }
    }

    /// True when a loaded assistant message still has a streaming or running tool.
    pub(crate) fn has_live_tool(&self, session: &SessionID) -> bool {
        self.messages(session).iter().any(|item| {
            let SessionMessageInfo::Assistant(assistant) = item else { return false };
            assistant.content.iter().any(|part| {
                matches!(
                    part,
                    SessionMessageAssistantContentItem::Tool(SessionMessageAssistantTool {
                        state: SessionMessageAssistantToolState::Streaming(_)
                            | SessionMessageAssistantToolState::Running(_),
                        ..
                    })
                )
            })
        })
    }

    pub(crate) fn on_shell_started(&mut self, event: &SessionShellStarted) {
        let shell = &event.data.shell;
        let mut metadata = event.metadata.clone();
        if shell.metadata.get("background") == Some(&Value::Bool(true)) {
            metadata.get_or_insert_default().insert("background".into(), Value::Bool(true));
        }
        let message = SessionMessageShell {
            id: from_event(&event.id),
            r#type: tag::Shell,
            shell_id: shell.id.clone(),
            command: shell.command.clone(),
            status: shell.status.clone(),
            exit: shell.exit.map(SessionMessageShellExit::Number),
            metadata,
            output: None,
            time: SessionMessageShellTime { created: event.created, completed: None },
        };
        self.insert_message(&event.data.session_id, SessionMessageInfo::Shell(message));
    }

    pub(crate) fn on_shell_ended(&mut self, event: &SessionShellEnded) {
        let session = &event.data.session_id;
        let Some(transcript) = self.sessions.get_mut(session).and_then(|session| session.transcript.as_mut()) else {
            return;
        };
        let Some(shell) = transcript.items_mut().iter_mut().rev().find_map(|item| match item {
            SessionMessageInfo::Shell(shell) if shell.shell_id == event.data.shell.id => Some(shell),
            _ => None,
        }) else {
            return;
        };
        shell.status = event.data.shell.status.clone();
        shell.exit = event.data.shell.exit.map(SessionMessageShellExit::Number);
        shell.output = Some(event.data.output.clone());
        shell.time.completed = Some(event.created);
        let id = shell.id.clone();
        self.message_changed(session, &id);
    }

    /// `session.revert.committed`: drops messages at or after the boundary.
    pub(crate) fn revert_messages(&mut self, session: &SessionID, to: &SessionMessageID, effects: &mut Vec<Effect>) {
        let Some(key) = self.sessions.key(session) else { return };
        let record = &mut self.sessions[key];
        let Some(transcript) = record.transcript.as_mut() else { return };
        // Message IDs do not sort in time order (queued prompts keep their admission ID, automation prompts are
        // `msg_aut_*`), so find the boundary itself.
        let Some(position) = transcript.items().iter().position(|item| item.id() == to.as_str()) else {
            if transcript.items().is_empty() {
                return;
            }
            // The boundary isn't loaded, so where the revert cut is unknown: unanchored, the next head read replaces
            // what is loaded.
            (record.anchored, record.cursor, record.cursor_asc) = (Anchor::None, None, false);
            self.invalidate(crate::reads::Read::Session(session.as_str(), crate::reads::SessionRead::Messages));
            effects.push(Effect::Messages(session.clone()));
            self.touch_key(key, Touched::SHAPE);
            return;
        };
        transcript.truncate(position);
        transcript.forget_turns();
        if let Anchor::Prefix(n) = &mut record.anchored {
            *n = (*n).min(position);
        }
        // Short of the tail, the newer cursor names a message the revert removed: what is left reaches the new tail,
        // or nothing is left and the newest page replaces it. A revert past every loaded message also removed the one
        // the older cursor names, so the newest page replaces them too.
        if record.newer.is_some() || (position == 0 && record.cursor.is_some()) {
            record.anchored = Anchor::Prefix(position);
            if position == 0 {
                (record.anchored, record.cursor, record.cursor_asc) = (Anchor::None, None, false);
            }
            self.add_cuts(key, Vec::new());
            self.follow_tail(key, effects);
        }
        self.touch_key(key, Touched::SHAPE);
    }

    /// Applies a streaming delta: it appends to the part it names.
    pub(crate) fn apply_delta(&mut self, delta: Delta<'_>) {
        self.event_seq = None;
        match delta {
            Delta::Fragment { session, message, part, delta } => {
                self.edit_fragment(session, message, part, 0.0, FragmentUpdate::Delta(delta));
            }
            Delta::ToolInput { session, message, tool, delta } => {
                self.edit_tool(session, message, tool, false, |tool, _| {
                    let SessionMessageAssistantToolState::Streaming(state) = &mut tool.state else { return None };
                    state.input.push_str(delta);
                    Some(PartChange::Updated)
                });
            }
            Delta::Compaction { session, text } => self.on_compaction_delta(session, text),
        }
    }

    fn on_compaction_delta(&mut self, session: &str, text: &str) {
        let Some(transcript) = self.sessions.get_mut(session).and_then(|session| session.transcript.as_mut()) else {
            return;
        };
        let Some(running) = running_compaction(transcript) else { return };
        let SessionMessageInfo::Compaction(SessionMessageCompaction::Running(current)) =
            &mut transcript.items_mut()[running]
        else {
            return;
        };
        current.summary.push_str(text);
        let id = current.id.clone();
        self.message_changed(session, &id);
    }

    pub(crate) fn on_compaction_ended(&mut self, event: &SessionCompactionEnded) {
        let data = &event.data;
        let session = &data.session_id;
        if self.is_missing(session) || !self.follows(session) {
            return;
        }
        let transcript = self.transcript_mut(session);
        let completed = |id: SessionMessageID, metadata, time| {
            SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(SessionMessageCompactionCompleted {
                r#type: tag::Compaction,
                id,
                metadata,
                time,
                status: tag::Completed,
                reason: data.reason.clone(),
                model: data.model.clone(),
                credential_id: data.credential_id.clone(),
                native: provider_window(data.native.as_ref()),
                summary: data.text.clone(),
                cost: data.cost,
                tokens: data.tokens.clone(),
            }))
        };
        if let Some(position) = running_compaction(transcript) {
            let SessionMessageInfo::Compaction(SessionMessageCompaction::Running(current)) =
                &transcript.items()[position]
            else {
                return;
            };
            let id = current.id.clone();
            let next = completed(id.clone(), current.metadata.clone(), current.time.clone());
            transcript.items_mut()[position] = next;
            self.mark_row_changed(session, &id);
            self.message_changed(session, &id);
            return;
        }
        let id = from_event(&event.id);
        let item = completed(id.clone(), None, SessionInboxUserTime { created: event.created });
        if self.insert_message(session, item)
            && let Some(read) = self.sessions.get_mut(session).and_then(|record| record.head_read.as_mut())
        {
            read.fallback.get_or_insert(id.0);
        }
    }

    pub(crate) fn on_compaction_failed(&mut self, event: &SessionCompactionFailed) {
        let data = &event.data;
        let session = &data.session_id;
        if self.is_missing(session) || !self.follows(session) {
            return;
        }
        let transcript = self.transcript_mut(session);
        let running = running_compaction(transcript).and_then(|position| match &transcript.items()[position] {
            SessionMessageInfo::Compaction(SessionMessageCompaction::Running(current)) => {
                Some((position, current.clone()))
            }
            _ => None,
        });
        let failed = |id, metadata, time| {
            SessionMessageInfo::Compaction(SessionMessageCompaction::Failed(SessionMessageCompactionFailed {
                r#type: tag::Compaction,
                id,
                metadata,
                time,
                status: tag::Failed,
                reason: data.reason.clone(),
                error: data.error.clone(),
                cost: data.cost,
                tokens: data.tokens.clone(),
            }))
        };
        if let Some((position, current)) = running {
            transcript.items_mut()[position] = failed(current.id.clone(), current.metadata, current.time);
            self.mark_row_changed(session, &current.id);
            self.message_changed(session, &current.id);
            return;
        }
        let id = data.input_id.clone().unwrap_or_else(|| from_event(&event.id));
        let item = failed(id.clone(), event.metadata.clone(), SessionInboxUserTime { created: event.created });
        if self.insert_message(session, item)
            && data.input_id.is_none()
            && let Some(read) = self.sessions.get_mut(session).and_then(|record| record.head_read.as_mut())
        {
            read.fallback.get_or_insert(id.0);
        }
    }
}

fn running_compaction(transcript: &Transcript) -> Option<usize> {
    transcript
        .items()
        .iter()
        .rposition(|item| matches!(item, SessionMessageInfo::Compaction(SessionMessageCompaction::Running(_))))
}

fn last_text(assistant: &mut SessionMessageAssistant) -> Option<&mut SessionMessageAssistantText> {
    assistant.content.iter_mut().rev().find_map(|part| match part {
        SessionMessageAssistantContentItem::Text(part) => Some(part),
        _ => None,
    })
}

enum FragmentUpdate<'a> {
    Started,
    Delta(&'a str),
    Ended(&'a str),
}

type PartChanges = HashMap<String, HashMap<PartKey, PartChange>>;

/// What overtook one head read of a transcript (models M2): the rows events created, each with its event's
/// `durable.seq`, the durable edits in arrival order, and the rows and parts edited in place. Past
/// [`OVERLAY_LIMIT`] records it overflows: the read then publishes its page alone and reads again.
#[derive(Default)]
pub(crate) struct HeadRead {
    ticket: u64,
    created: Vec<(String, i64)>,
    edits: Vec<V2Event>,
    touched: HashSet<String>,
    parts: PartChanges,
    parts_len: usize,
    /// Fallback row ID appended when a compaction settlement arrived before its running row was indexed.
    fallback: Option<String>,
    /// A durable event could not be applied against the loaded state; re-read once after this read settles.
    missed: bool,
    overflowed: bool,
}

impl HeadRead {
    /// Ends the read `ticket` of `session`: its records, while that read is still the current one.
    fn take(state: &mut State, session: &SessionID, ticket: u64) -> Option<Self> {
        state.sessions.get_mut(session)?.head_read.take_if(|read| read.ticket == ticket)
    }

    /// Records a row the event being applied created, with its `durable.seq`.
    fn record_created(&mut self, seq: Option<i64>, id: &str) {
        let Some(seq) = seq else { return };
        if self.room() {
            self.created.push((id.to_owned(), seq));
        }
    }

    /// Records a row edited in place while this read is in flight.
    fn record_touched(&mut self, id: &str) {
        if self.overflowed || self.touched.contains(id) {
            return;
        }
        if self.room() {
            self.touched.insert(id.to_owned());
        }
    }

    /// Records the latest change to one part of `message` while this read is in flight.
    fn record_part(&mut self, message: &str, key: PartKey, change: PartChange) {
        if self.overflowed {
            return;
        }
        if let Some(parts) = self.parts.get_mut(message)
            && let Some(existing) = parts.get_mut(&key)
        {
            *existing = change;
            return;
        }
        if self.room() {
            let entry = self.parts.entry(message.to_owned()).or_default();
            if entry.insert(key, change).is_none() {
                self.parts_len += 1;
            }
        }
    }

    /// False once overflowed; it then records nothing more.
    fn room(&mut self) -> bool {
        let used = self.created.len() + self.edits.len() + self.touched.len() + self.parts_len;
        if !self.overflowed && used >= OVERLAY_LIMIT {
            self.overflowed = true;
            self.created = Vec::new();
            self.edits = Vec::new();
            self.touched = HashSet::new();
            self.parts = HashMap::new();
            self.parts_len = 0;
            self.fallback = None;
        }
        !self.overflowed
    }
}

fn part_key(part: &SessionMessageAssistantContentItem, text: &mut i64, reasoning: &mut i64, index: usize) -> PartKey {
    match part {
        SessionMessageAssistantContentItem::Text(_) => {
            let ordinal = *text;
            *text += 1;
            PartKey::Text(ordinal)
        }
        SessionMessageAssistantContentItem::Reasoning(_) => {
            let ordinal = *reasoning;
            *reasoning += 1;
            PartKey::Reasoning(ordinal)
        }
        SessionMessageAssistantContentItem::Tool(tool) => PartKey::Tool(tool.id.clone()),
        SessionMessageAssistantContentItem::Unknown(_) => PartKey::Unknown(index),
    }
}

/// A read can miss a live transition and still know more about a sibling part. Match the same
/// identities as the stream: a tool call ID, or a zero-based ordinal within text or reasoning.
fn merge_assistant(
    mut server: SessionMessageAssistant,
    current: &SessionMessageAssistant,
    changes: Option<&HashMap<PartKey, PartChange>>,
) -> SessionMessageAssistant {
    let mut content: IndexMap<PartKey, SessionMessageAssistantContentItem> = IndexMap::new();
    let (mut text, mut reasoning) = (0, 0);
    for (index, part) in std::mem::take(&mut server.content).into_iter().enumerate() {
        content.insert(part_key(&part, &mut text, &mut reasoning, index), part);
    }
    if let Some(changes) = changes {
        let (mut text, mut reasoning) = (0, 0);
        for (index, part) in current.content.iter().enumerate() {
            let key = part_key(part, &mut text, &mut reasoning, index);
            let Some(&change) = changes.get(&key) else { continue };
            let Some(read) = content.get_mut(&key) else {
                content.insert(key, part.clone());
                continue;
            };
            match (read, part) {
                (
                    read @ SessionMessageAssistantContentItem::Tool(_),
                    SessionMessageAssistantContentItem::Tool(part_tool),
                ) => {
                    let SessionMessageAssistantContentItem::Tool(read_tool) = read else { unreachable!() };
                    match (&mut read_tool.state, &part_tool.state) {
                        (
                            SessionMessageAssistantToolState::Completed(_) | SessionMessageAssistantToolState::Error(_),
                            _,
                        ) => {}
                        (
                            SessionMessageAssistantToolState::Running(_),
                            SessionMessageAssistantToolState::Streaming(_),
                        ) => {}
                        (
                            SessionMessageAssistantToolState::Streaming(read_state),
                            SessionMessageAssistantToolState::Streaming(part_state),
                        ) if read_state.input.len() > part_state.input.len() => {}
                        (
                            SessionMessageAssistantToolState::Running(read_state),
                            SessionMessageAssistantToolState::Running(part_state),
                        ) => {
                            if change == PartChange::Progress {
                                read_state.metadata.clone_from(&part_state.metadata);
                            }
                        }
                        _ => *read = part.clone(),
                    }
                }
                (SessionMessageAssistantContentItem::Tool(_), _)
                | (_, SessionMessageAssistantContentItem::Tool(_))
                | (SessionMessageAssistantContentItem::Unknown(_), _)
                | (_, SessionMessageAssistantContentItem::Unknown(_)) => {}
                (SessionMessageAssistantContentItem::Reasoning(read_part), _)
                    if read_part.time.as_ref().is_some_and(|time| time.completed.is_some()) => {}
                _ if server.time.completed.is_some() => {}
                (
                    SessionMessageAssistantContentItem::Text(read_part),
                    SessionMessageAssistantContentItem::Text(live),
                ) => {
                    if change == PartChange::Ended || live.text.len() > read_part.text.len() {
                        *read_part = live.clone();
                    }
                }
                (
                    SessionMessageAssistantContentItem::Reasoning(read_part),
                    SessionMessageAssistantContentItem::Reasoning(live),
                ) if change == PartChange::Ended || live.text.len() > read_part.text.len() => {
                    *read_part = live.clone();
                }
                _ => {}
            }
        }
    }
    let first_token = server.time.first_token.or(current.time.first_token);
    let streamed = server.time.streamed.or(current.time.streamed);
    let retry = current.time.completed.is_some().then(|| current.retry.clone());
    let mut latest = if server.time.completed.is_none() { current.clone() } else { server };
    // A retry can be scheduled or cleared after the failed step has already settled.
    if let Some(retry) = retry {
        latest.retry = retry;
    }
    latest.time.first_token = first_token;
    latest.time.streamed = streamed;
    latest.content = content.into_values().collect();
    latest
}

/// Merges a server row with a locally touched row of the same ID; returns whether `current` was merged in.
fn merge_row(
    server: SessionMessageInfo,
    current: &SessionMessageInfo,
    parts: &PartChanges,
    missed: &mut bool,
) -> (SessionMessageInfo, bool) {
    match (server, current) {
        (SessionMessageInfo::Assistant(server), SessionMessageInfo::Assistant(current)) => {
            // A missed retry start means the live events may belong to a newer attempt.
            // Revalidate once instead of merging content across attempts.
            if server.time.created > current.time.created {
                *missed = true;
                // Keep an answer that already settled on screen until the fresh read arrives.
                let row = if server.time.completed.is_none() && current.time.completed.is_some() {
                    current.clone()
                } else {
                    server
                };
                return (SessionMessageInfo::Assistant(row), true);
            }
            if server.time.created < current.time.created {
                return (SessionMessageInfo::Assistant(current.clone()), true);
            }
            let merged = merge_assistant(server, current, parts.get(current.id.as_str()));
            (SessionMessageInfo::Assistant(merged), true)
        }
        (
            SessionMessageInfo::Compaction(SessionMessageCompaction::Running(_)),
            SessionMessageInfo::Compaction(current),
        ) => (SessionMessageInfo::Compaction(current.clone()), true),
        (server, _) => (server, false),
    }
}

/// A late join can see a compaction settlement before its running row is indexed.
/// Keep the start's identity and position, or drop the fallback and revalidate when the outcome already matches.
fn reconcile_compaction_fallback(
    fetched: &mut [SessionMessageInfo],
    fallback: &str,
    settled: SessionMessageCompaction,
    read: &mut HeadRead,
) {
    let Some(at) = fetched.iter().rposition(|item| matches!(item, SessionMessageInfo::Compaction(_))) else {
        return;
    };
    match (&fetched[at], settled) {
        (
            SessionMessageInfo::Compaction(SessionMessageCompaction::Running(row)),
            SessionMessageCompaction::Completed(mut done),
        ) => {
            done.id = row.id.clone();
            done.time = row.time.clone();
            done.metadata = row.metadata.clone().or(done.metadata);
            fetched[at] = SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(done));
            read.created.retain(|(id, _)| id != fallback);
        }
        (
            SessionMessageInfo::Compaction(SessionMessageCompaction::Running(row)),
            SessionMessageCompaction::Failed(mut failed),
        ) => {
            failed.id = row.id.clone();
            failed.time = row.time.clone();
            failed.metadata = row.metadata.clone().or(failed.metadata);
            fetched[at] = SessionMessageInfo::Compaction(SessionMessageCompaction::Failed(failed));
            read.created.retain(|(id, _)| id != fallback);
        }
        (SessionMessageInfo::Compaction(row), settled) if same_compaction_outcome(row, &settled) => {
            // A previous compaction can have the same outcome. Let a fresh page resolve the identity.
            read.created.retain(|(id, _)| id != fallback);
            read.missed = true;
        }
        _ => {}
    }
}

fn same_compaction_outcome(row: &SessionMessageCompaction, settled: &SessionMessageCompaction) -> bool {
    match (row, settled) {
        (SessionMessageCompaction::Completed(a), SessionMessageCompaction::Completed(b)) => {
            a.id != b.id && a.reason == b.reason && a.summary == b.summary
        }
        (SessionMessageCompaction::Failed(a), SessionMessageCompaction::Failed(b)) => {
            a.id != b.id && a.reason == b.reason && a.error.r#type == b.error.r#type
        }
        _ => false,
    }
}

/// The session and assistant message ID of a durable assistant edit event (excluding `session.step.started`).
fn assistant_target(event: &V2Event) -> Option<(&SessionID, &SessionMessageID)> {
    Some(match event {
        V2Event::SessionStepFirstToken(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionStepStreamed(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionStepEnded(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionStepFailed(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionTextStarted(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionTextEnded(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionReasoningStarted(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionReasoningEnded(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionToolInputStarted(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionToolInputEnded(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionToolCalled(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionToolDurable(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionToolSuccess(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionToolFailed(event) => (&event.data.session_id, &event.data.assistant_message_id),
        V2Event::SessionRetryScheduled(event) => (&event.data.session_id, &event.data.assistant_message_id),
        _ => return None,
    })
}

/// Whether a recorded durable edit should replay onto an unmerged row returned by the head read.
fn should_replay(state: &State, session: &SessionID, event: &V2Event, server_only: &HashSet<String>) -> bool {
    if let V2Event::SessionShellEnded(event) = event {
        return state.messages(session).iter().any(|item| {
            matches!(item, SessionMessageInfo::Shell(shell) if shell.shell_id == event.data.shell.id)
                && server_only.contains(item.id())
        });
    }
    let Some((_, message)) = assistant_target(event) else { return false };
    if !server_only.contains(message.as_str()) {
        return false;
    }
    let Some(SessionMessageInfo::Assistant(assistant)) = state.message(session, message.as_str()) else {
        return false;
    };
    assistant.time.completed.is_none()
        || matches!(
            event,
            V2Event::SessionRetryScheduled(_) | V2Event::SessionToolSuccess(_) | V2Event::SessionToolFailed(_)
        )
}

/// The session of a durable edit that only changes rows by ID, so replaying it onto a page is safe.
fn edit_session(event: &V2Event) -> Option<&SessionID> {
    if let V2Event::SessionShellEnded(event) = event {
        return Some(&event.data.session_id);
    }
    if matches!(event, V2Event::SessionToolDurable(_)) {
        return None;
    }
    assistant_target(event).map(|(session, _)| session)
}

impl State {
    /// Begins a read of the newest transcript page of the session of `ticket`, opening a log of what overtakes it.
    pub(crate) fn begin_messages(&mut self, ticket: Ticket) -> Head {
        let read = self.token();
        let record = &mut self.sessions[ticket.session()];
        record.head_read = Some(HeadRead { ticket: read, ..HeadRead::default() });
        Head { ticket, session: record.id.clone(), read, incarnation: record.incarnation }
    }

    /// Publishes the newest transcript page read `read` fetched, unless deletion or eviction dropped the read. A
    /// revert ends the window under it, and an order [`State::publish_head`] cannot know, read it again.
    pub(crate) fn complete_messages(
        &mut self,
        head: Head,
        result: Result<HeadPages, Error>,
        effects: &mut Vec<Effect>,
    ) {
        let session = &head.session;
        let read = HeadRead::take(self, session, head.read);
        let pages = match result {
            Ok(pages) => pages,
            Err(error) => {
                if read.is_some() {
                    self.abandon_reattach(session);
                }
                return self.evict_missing(&error);
            }
        };
        let Some(read) = read else { return };
        let reread = self.incarnation(session) != head.incarnation || self.publish_head(session, read, pages);
        if reread {
            self.invalidate_key(head.ticket.key);
            effects.push(Effect::Messages(head.session));
        }
    }

    /// After a failed read of the newest page that `End` started, the page it was to replace is not the tail: it goes,
    /// keeping this client's unsent submissions, and the next read starts over.
    fn abandon_reattach(&mut self, session: &SessionID) {
        let outbox = &self.outbox;
        let Some(record) = self.sessions.get_mut(session).filter(|record| record.reattaching) else { return };
        record.reattaching = false;
        if let Some(transcript) = &mut record.transcript {
            transcript.retain(|item| outbox.contains(item.id()));
        }
        self.touch(session, Touched::SHAPE);
    }

    /// Upserts one projected message (the `session.model.selected` read), unless a head read dropped the row as older
    /// than its page or the transcript window it was asked in ended (deviation O6-held-message-read).
    pub(crate) fn complete_message(&mut self, session: &SessionID, incarnation: u64, item: SessionMessageInfo) {
        if self.incarnation(session) != incarnation || self.message(session, item.id()).is_none() {
            return;
        }
        let item = self.stored(item);
        self.upsert_message(session, item);
    }

    /// The loaded messages whose tool file data was dropped, by session, for a client that starts showing tool files.
    pub(crate) fn dropped_files(&self) -> Vec<(SessionID, Vec<SessionMessageID>)> {
        self.sessions
            .iter()
            .filter_map(|session| {
                let ids: Vec<_> = session
                    .transcript
                    .as_ref()?
                    .items()
                    .iter()
                    .filter(|message| has_dropped_file_data(message))
                    .map(|message| SessionMessageID(message.id().to_owned()))
                    .collect();
                (!ids.is_empty()).then(|| (session.id.clone(), ids))
            })
            .collect()
    }

    /// Copies back only the emptied tool files of a message read again: live events may have moved the message on
    /// since the server read it.
    pub(crate) fn restore_files(&mut self, session: &SessionID, message: &SessionMessageID, item: SessionMessageInfo) {
        let SessionMessageInfo::Assistant(fetched) = item else { return };
        if self.omit_file_data {
            return;
        }
        self.edit_assistant(session, message, |assistant| {
            for part in &mut assistant.content {
                let SessionMessageAssistantContentItem::Tool(tool) = part else { continue };
                if !has_dropped_file(tool) {
                    continue;
                }
                let content = fetched.content.iter().rev().find_map(|other| match other {
                    SessionMessageAssistantContentItem::Tool(other) if other.id == tool.id => Some(other),
                    _ => None,
                });
                let Some(content) = content.and_then(tool_content) else { continue };
                match &mut tool.state {
                    SessionMessageAssistantToolState::Completed(state) => state.content = content.to_vec(),
                    SessionMessageAssistantToolState::Error(state) => state.content = Some(content.to_vec()),
                    _ => {}
                }
            }
        });
    }

    /// Begins an older-page load of `session` from its cursor, if any, registering it for joiners.
    pub(crate) fn begin_older(&mut self, session: &SessionID) -> Option<(u64, Page)> {
        let key = self.sessions.key(session)?;
        let cursor = self.sessions[key].cursor.clone()?;
        let token = self.token();
        let record = &mut self.sessions[key];
        // No view reads `messages_loading` (the transcript keeps its own flag), so it logs no change.
        record.loading = true;
        record.message_load = Some(token);
        Some((token, Page { token, cursor, asc: record.cursor_asc, incarnation: record.incarnation }))
    }

    /// True while `token` is still the active older-page load of `session`.
    pub(crate) fn owns_older(&self, session: &SessionID, token: u64) -> bool {
        self.sessions.get(session).is_some_and(|session| session.message_load == Some(token))
    }

    /// Where a load that read from `page` goes on: `None` while `page` is current, so its pages publish; else from
    /// the cursor a refresh left, `Some(None)` when retired or no cursor is left.
    pub(crate) fn page_moved(&self, session: &SessionID, page: &Page) -> Option<Option<Page>> {
        let Some(record) = self.sessions.get(session) else { return Some(None) };
        if record.message_load != Some(page.token) {
            return Some(None);
        }
        let current = record.cursor.as_ref();
        let incarnation = self.incarnation(session);
        if current == Some(&page.cursor) && incarnation == page.incarnation {
            return None;
        }
        let asc = record.cursor_asc;
        Some(current.map(|cursor| Page { token: page.token, cursor: cursor.clone(), asc, incarnation }))
    }

    /// Publishes older pages read from `page`, oldest last in `fetched`, while `page` is current; with `keep`, then
    /// drops the newest pages past it (see [`State::trim`]).
    pub(crate) fn complete_older(&mut self, session: &SessionID, page: &Page, older: Older) {
        if self.page_moved(session, page).is_none() {
            self.prepend_older(session, older);
        }
    }

    fn prepend_older(&mut self, session: &SessionID, older: Older) {
        let fetched: Vec<_> = older.fetched.into_iter().map(|item| self.stored(item)).collect();
        let key = self.sessions.entry(session);
        let record = &mut self.sessions[key];
        let transcript = record.transcript.get_or_insert_default();
        let prepended: Vec<_> = fetched.into_iter().rev().filter(|item| !transcript.contains(item.id())).collect();
        let added = prepended.len();
        transcript.prepend(prepended);
        if let Anchor::Prefix(n) = &mut record.anchored {
            *n += added;
        }
        record.cursor = older.next;
        self.add_cuts(key, older.cuts);
        if let Some(keep) = &older.keep {
            self.trim(key, keep, false);
        }
        self.touch_key(key, Touched::SHAPE);
    }

    /// Ends the older-page load `token` of `session`, clearing `loading` only if it still owns the slot.
    pub(crate) fn end_older(&mut self, session: &SessionID, token: u64) {
        let Some(session) = self.sessions.get_mut(session) else { return };
        if session.message_load.take_if(|current| *current == token).is_some() {
            session.loading = false;
        }
    }
}

/// Where an older-page load reads from: its load token, a cursor of the transcript window it began in, and whether its
/// pages list oldest first.
#[derive(Debug, Clone)]
pub(crate) struct Page {
    pub(crate) token: u64,
    pub(crate) cursor: String,
    pub(crate) asc: bool,
    pub(crate) incarnation: u64,
}

/// Older pages an older-page load read, oldest last, with their edges, the cursor past the oldest, and the messages the
/// reader shows.
pub(crate) struct Older {
    pub(crate) fetched: Vec<SessionMessageInfo>,
    pub(crate) cuts: Vec<Cut>,
    pub(crate) next: Option<String>,
    pub(crate) keep: Option<Keep>,
}

/// The messages a reader shows, oldest and newest, by ID: a page a load adds drops pages at the other end of the loaded
/// messages only past these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keep {
    pub oldest: String,
    pub newest: String,
}

/// The edge of a page the server listed: a message, and the server's cursor to the messages past it, older or newer.
/// The loaded messages are cut only at these, so the cursor of the cut end lists exactly what was dropped.
#[derive(Debug, Clone)]
pub(crate) struct Cut {
    id: String,
    cursor: String,
    /// The cursor's pages list oldest first.
    asc: bool,
    /// The cursor lists the older messages.
    older: bool,
}

/// The two edges of a page, newest first in `data`, with the cursors past its oldest and its newest message.
pub(crate) fn page_cuts(
    data: &[SessionMessageInfo],
    older: Option<String>,
    newer: Option<String>,
    asc: bool,
) -> Vec<Cut> {
    let oldest = data.last().zip(older).map(|(item, cursor)| (item, cursor, true));
    let newest = data.first().zip(newer).map(|(item, cursor)| (item, cursor, false));
    oldest
        .into_iter()
        .chain(newest)
        .map(|(item, cursor, older)| Cut { id: item.id().to_owned(), cursor, asc, older })
        .collect()
}

/// A read that moves a session's loaded messages away from the tail (see [`crate::driver::Window`]).
#[derive(Debug, Clone)]
pub(crate) struct WindowRead {
    pub(crate) session: SessionID,
    pub(crate) incarnation: u64,
    /// The session's `window_read` while this read is current.
    pub(crate) token: u64,
    /// The newer cursor it reads from, and whether its pages list oldest first; `None` reads a page that replaces the
    /// loaded messages.
    pub(crate) cursor: Option<(String, bool)>,
    /// It reads newest-first pages until one holds a message.
    pub(crate) around: bool,
    pub(crate) keep: Option<Keep>,
}

/// Cuts a session keeps; a long session read many times over holds no more.
const CUT_LIMIT: usize = 64;

impl State {
    /// Remembers the edges of pages just published, keeping those of loaded messages only.
    fn add_cuts(&mut self, key: SessionKey, cuts: Vec<Cut>) {
        let record = &mut self.sessions[key];
        let Some(transcript) = &record.transcript else { return record.cuts.clear() };
        record.cuts.extend(cuts);
        record.cuts.retain(|cut| transcript.contains(&cut.id));
        let over = record.cuts.len().saturating_sub(CUT_LIMIT);
        record.cuts.drain(..over);
    }

    /// Drops whole pages from one end of the loaded messages while they hold more than [`MAX_MESSAGES`], keeping a
    /// page past what the reader shows (`keep`) so a move back does not read it again: the oldest pages (`older`), or
    /// the newest, which stops the window short of the tail. It drops the fewest pages that bring the messages back to
    /// [`MAX_MESSAGES`], or else as many as `keep` allows.
    fn trim(&mut self, key: SessionKey, keep: &Keep, older: bool) {
        let record = &mut self.sessions[key];
        let Some(transcript) = &mut record.transcript else { return };
        let (Some(&first), Some(&last)) = (transcript.index.get(&keep.oldest), transcript.index.get(&keep.newest))
        else {
            return;
        };
        let (len, margin) = (transcript.items.len(), PAGE_SIZE as usize);
        if len <= MAX_MESSAGES {
            return;
        }
        let kept = |at: usize| if older { len - at } else { at + 1 };
        // The latest cut at a message wins a tie.
        let cut = record
            .cuts
            .iter()
            .rev()
            .filter(|cut| cut.older == older)
            .filter_map(|cut| Some((*transcript.index.get(&cut.id)?, cut)))
            .filter(
                |(at, _)| if older { *at > 0 && at + margin <= first } else { *at >= last + margin && at + 1 < len },
            )
            .min_by_key(|(at, _)| (kept(*at) > MAX_MESSAGES, kept(*at).abs_diff(MAX_MESSAGES)));
        let Some((at, cut)) = cut else { return };
        let cursor = Some(cut.cursor.clone());
        if older {
            transcript.drain_front(at, record.cursor.is_none());
            (record.cursor, record.cursor_asc) = (cursor, cut.asc);
            if let Anchor::Prefix(n) = &mut record.anchored {
                *n = n.saturating_sub(at);
            }
        } else {
            transcript.truncate(at + 1);
            record.newer = cursor.map(|cursor| (cursor, cut.asc));
            // A head read in flight would bring the tail back.
            record.head_read = None;
            if let Anchor::Prefix(n) = &mut record.anchored {
                *n = (*n).min(at + 1);
            }
        }
        self.last_edited = None;
        self.add_cuts(key, Vec::new());
    }

    /// Begins a read that moves the window of `session`: the first page, or the next newer one while the window stops
    /// short of the tail. `None` when there is no newer page to read.
    pub(crate) fn begin_window(
        &mut self,
        session: &SessionID,
        window: &Window,
        keep: Option<Keep>,
    ) -> Option<WindowRead> {
        let cursor = match window {
            Window::Newer => Some(self.sessions.get(session)?.newer.clone()?),
            _ => None,
        };
        let token = self.token();
        let record = self.sessions.get_mut(session)?;
        record.window_read = token;
        let around = matches!(window, Window::Around(_));
        Some(WindowRead { session: session.clone(), incarnation: record.incarnation, token, cursor, around, keep })
    }

    /// Whether the window read `token` of `session` is still current: `End`, a later window read or a cancel ends it.
    pub(crate) fn window_current(&self, session: &SessionID, token: u64) -> bool {
        self.sessions.get(session).is_some_and(|record| record.window_read == token)
    }

    /// Whether a page of the window read `read` publishes: `End`, a later window read, a cancel or a newer page that
    /// moved the window since ends it.
    pub(crate) fn window_applies(&self, read: &WindowRead) -> bool {
        self.sessions.get(&read.session).is_some_and(|record| {
            record.incarnation == read.incarnation
                && record.window_read == read.token
                && read.cursor.as_ref().is_none_or(|cursor| record.newer.as_ref() == Some(cursor))
        })
    }

    /// Ends the window read of `session` in flight, if any: it publishes nothing.
    pub(crate) fn cancel_window(&mut self, session: &SessionID) {
        if let Some(record) = self.sessions.get_mut(session) {
            record.window_read = 0;
        }
    }

    /// Publishes a page `read` fetched, unless the window moved meanwhile. The first page replaces the loaded messages,
    /// unless it holds the whole session; a newer page joins the window and drops its oldest pages past `keep`. A
    /// short page reaches the newest message: the window follows the tail again from a head read, which also brings
    /// what live events added meanwhile.
    pub(crate) fn complete_window(
        &mut self,
        read: WindowRead,
        page: SessionMessagesResponse,
        effects: &mut Vec<Effect>,
    ) {
        let session = &read.session;
        let Some(key) = self.sessions.key(session).filter(|_| self.window_applies(&read)) else { return };
        let record = &mut self.sessions[key];
        record.window_read = 0;
        let asc = !read.around && read.cursor.as_ref().is_none_or(|(_, asc)| *asc);
        let (older, newer) = (page.cursor.previous.flatten(), page.cursor.next.flatten());
        let (older, newer) = if asc { (older, newer) } else { (newer, older) };
        // The page around a message keeps the window short of the tail even when it is the newest page: a newer read
        // then finds nothing and reads the tail again, with what live events added meanwhile.
        let full = read.around || page.data.len() >= PAGE_SIZE as usize;
        let mut data: Vec<_> = page.data.into_iter().map(|item| self.stored(item)).collect();
        if asc {
            data.reverse();
        }
        let cuts = page_cuts(&data, older.clone(), newer.clone(), asc);
        if read.cursor.is_none() && !full {
            // The page is the whole session: what it holds before the loaded messages is their older history.
            return self.prepend_older(session, Older { fetched: data, cuts, next: None, keep: None });
        }
        let record = &mut self.sessions[key];
        let transcript = record.transcript.get_or_insert_default();
        data.reverse();
        if read.cursor.is_none() {
            transcript.replace(data);
            transcript.streaming.clear();
            // The first page has nothing older; the page around a message keeps the cursor past its oldest.
            let cursor = older.filter(|_| read.around);
            (record.cursor, record.cursor_asc, record.anchored, record.head_read) = (cursor, false, Anchor::Live, None);
            record.cuts.clear();
        } else {
            for item in data {
                transcript.append(item);
            }
        }
        record.newer = newer.filter(|_| full).map(|cursor| (cursor, asc));
        self.last_edited = None;
        self.add_cuts(key, cuts);
        if let Some(keep) = &read.keep {
            self.trim(key, keep, true);
        }
        if self.sessions[key].newer.is_none() {
            // What the window holds is where the server placed it; rows events add from now on follow a gap the head
            // read closes.
            let record = &mut self.sessions[key];
            record.anchored =
                Anchor::Prefix(record.transcript.as_ref().map_or(0, |transcript| transcript.items().len()));
            self.follow_tail(key, effects);
        }
        self.touch_key(key, Touched::SHAPE);
    }

    /// Reads the newest page of `key`'s session again, now that its window follows the tail: the read adds what the
    /// window missed while it stopped short of it.
    fn follow_tail(&mut self, key: SessionKey, effects: &mut Vec<Effect>) {
        let record = &mut self.sessions[key];
        record.newer = None;
        record.reads[crate::reads::SessionRead::Messages].invalidate();
        effects.push(Effect::Messages(record.id.clone()));
    }

    /// Returns a window that stops short of the tail to the newest page (`End`), from one head read that replaces it.
    /// A window read still in flight (`Home`, the Timeline's page) ends too, so it cannot land after.
    pub(crate) fn reattach(&mut self, session: &SessionID, effects: &mut Vec<Effect>) {
        let Some(key) = self.sessions.key(session) else { return };
        let record = &mut self.sessions[key];
        record.window_read = 0;
        if record.newer.is_none() && !record.reattaching {
            return;
        }
        (record.anchored, record.cursor, record.cursor_asc, record.reattaching) = (Anchor::None, None, false, true);
        record.cuts.clear();
        self.follow_tail(key, effects);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `End` ends a `Home` still in flight, and a revert that removes the page a window stops at returns it to the
    /// tail, from a head read.
    #[test]
    fn end_and_a_revert_return_a_window_to_the_tail() {
        let (mut state, session) = (State::default(), SessionID::from("ses_a"));
        state.transcript_mut(&session).append(message("tail"));
        let page = |ids: &mut dyn Iterator<Item = usize>| -> SessionMessagesResponse {
            let data: Vec<_> = ids.map(|n| message(&format!("m{n:03}"))).collect();
            SessionMessagesResponse {
                data,
                cursor: SessionMessagesResponseCursor { next: Some(Some("c".into())), previous: None },
            }
        };
        let home = state.begin_window(&session, &Window::First, None).unwrap();
        state.reattach(&session, &mut Vec::new());
        state.complete_window(home, page(&mut (0..60)), &mut Vec::new());
        assert!(state.message(&session, "tail").is_some() && !state.has_newer_messages(&session));
        let home = state.begin_window(&session, &Window::First, None).unwrap();
        state.complete_window(home, page(&mut (0..60)), &mut Vec::new());
        assert!(state.beyond_tail(&session));
        let mut effects = Vec::new();
        state.revert_messages(&session, &SessionMessageID("m030".into()), &mut effects);
        assert!(!state.beyond_tail(&session) && matches!(effects[..], [Effect::Messages(_)]));
        assert_eq!(state.messages(&session).len(), 30);
    }

    /// A revert past every loaded message at the tail also removed the one the older cursor names: the tail is read again.
    #[test]
    fn a_revert_past_the_loaded_messages_drops_the_older_cursor() {
        let (mut state, session, mut effects) = (State::default(), SessionID::from("ses_a"), Vec::new());
        state.transcript_mut(&session).append(message("m050"));
        state.sessions.get_mut(&session).unwrap().cursor = Some("c".into());
        state.revert_messages(&session, &SessionMessageID("m040".into()), &mut effects);
        assert!(!state.has_more_messages(&session) && matches!(effects[..], [Effect::Messages(_)]));
    }

    fn message(id: &str) -> SessionMessageInfo {
        item(id, "user", 1)
    }

    fn item(id: &str, kind: &str, created: u64) -> SessionMessageInfo {
        let item = serde_json::json!({
            "id": id, "type": kind, "text": "", "outcome": "succeeded", "time": { "created": created },
        });
        serde_json::from_value(item).unwrap()
    }

    /// A page past [`MAX_MESSAGES`] drops the fewest pages at the other end that bring the window back to it, else as
    /// many as the reader's rows allow, and keeps the cursor of the cut.
    #[test]
    fn a_trim_drops_the_fewest_pages() {
        let ids: Vec<String> = (0..460).map(|n| format!("m{n:03}")).collect();
        // Whether the oldest pages drop, the reader's oldest and newest rows, and the messages kept.
        for (older, (oldest, newest), kept) in
            [(true, (300, 320), 400), (true, (100, 120), 420), (false, (100, 140), 400), (false, (300, 350), 420)]
        {
            let (mut state, session) = (State::default(), SessionID::from("ses_a"));
            state.transcript_mut(&session).replace(ids.iter().map(|id| message(id)).collect());
            let key = state.sessions.key(&session).unwrap();
            // Pages of 20, cut at their oldest message toward the older pages, or at their newest toward the newer.
            let edge = |page: usize| if older { page * 20 } else { page * 20 + 19 };
            let cut = |page| Cut { id: ids[edge(page)].clone(), cursor: format!("c{page}"), asc: false, older };
            state.sessions[key].cuts = (0..23).map(cut).collect();
            state.trim(key, &Keep { oldest: ids[oldest].clone(), newest: ids[newest].clone() }, older);
            let (record, messages) = (&state.sessions[key], state.messages(&session));
            let (at, end, cursor) = match older {
                true => (460 - kept, messages.first(), record.cursor.clone()),
                false => (kept - 1, messages.last(), record.newer.clone().map(|(cursor, _)| cursor)),
            };
            let cut = (messages.len(), end.map(SessionMessageInfo::id), cursor);
            assert_eq!(cut, (kept, Some(ids[at].as_str()), Some(format!("c{}", at / 20))), "{older} {oldest}");
        }
    }

    /// A trim that drops a turn's idle marker and prompt remembers when the turn started and that the session marks
    /// turns with idle markers, until an older page brings the marker back or a revert rewrites the turn. A legacy
    /// session's turns start at each prompt, and a window that may start mid-turn says nothing.
    #[test]
    fn a_trim_remembers_the_turn_it_cuts() {
        let turn = [
            item("i0", "idle", 1),
            item("p", "user", 1000),
            item("s", "user", 5000),
            item("a1", "system", 6000),
            item("a2", "system", 7000),
            item("i1", "idle", 8000),
        ];
        let trimmed = |items: &[SessionMessageInfo], count, first| {
            let mut transcript = Transcript::default();
            transcript.replace(items.to_vec());
            transcript.drain_front(count, first);
            transcript
        };
        let seen = |transcript: &Transcript| (transcript.seen_idle(), transcript.front_start());
        assert_eq!(seen(&trimmed(&turn, 3, false)), (true, Some(1000.0)));
        assert_eq!(seen(&trimmed(&turn[1..], 2, true)), (true, Some(1000.0)));
        assert_eq!(seen(&trimmed(&turn[1..], 2, false)), (true, None));
        assert_eq!(seen(&trimmed(&turn[1..5], 2, true)), (false, None));
        let mut transcript = trimmed(&turn, 3, false);
        transcript.drain_front(1, false);
        assert_eq!(seen(&transcript), (true, Some(1000.0)));
        transcript.prepend(vec![item("i2", "idle", 1)]);
        assert_eq!(seen(&transcript), (true, None));
        // A trim that ends at the idle marker leaves the prompt to the next one, which still knows the turn started.
        let mut transcript = trimmed(&turn, 1, false);
        transcript.drain_front(2, false);
        assert_eq!(seen(&transcript), (true, Some(1000.0)));
        // An older page with an idle marker after a prompt shows that prompt is of an earlier turn.
        let mut transcript = trimmed(&turn, 1, false);
        transcript.prepend(vec![item("z", "user", 50), item("i2", "idle", 60)]);
        transcript.drain_front(1, false);
        assert_eq!(seen(&transcript), (true, None));

        let (mut state, session) = (State::default(), SessionID::from("ses_a"));
        *state.transcript_mut(&session) = trimmed(&turn, 3, false);
        state.revert_messages(&session, &SessionMessageID("i1".into()), &mut Vec::new());
        assert_eq!(state.transcript(&session).map(seen), Some((false, None)));
    }

    /// A message keeps its key while it stays, also through a reload of its page, so its rows stay; a key that left
    /// is never given to another message.
    #[test]
    fn keys_follow_their_messages() {
        let mut transcript = Transcript::default();
        for id in ["a", "b", "c"] {
            transcript.append(message(id));
        }
        let [a, b, c] = ["a", "b", "c"].map(|id| transcript.key(id).unwrap());
        transcript.remove("a");
        transcript.prepend(vec![message("z")]);
        let z = transcript.key("z").unwrap();
        transcript.replace(vec![message("b"), message("d"), message("c")]);
        assert_eq!((transcript.key("b"), transcript.key("c")), (Some(b), Some(c)));
        let d = transcript.key("d").unwrap();
        assert!(![a, b, c, z].contains(&d));
        assert_eq!((transcript.position(a), transcript.position(z)), (None, None));
        for (position, key) in transcript.keys().iter().enumerate() {
            assert_eq!(transcript.position(*key), Some(position));
        }
    }

    use crate::reads::{Read::Session, SessionRead};
    use serde_json::json;
    #[derive(Default)]
    struct Fx(State, i64);
    impl Fx {
        fn send(&mut self, kind: &str, mut b: Value) -> V2Event {
            self.1 += 1;
            let (o, s) = (b.as_object_mut().unwrap(), self.1);
            o.entry("sessionID").or_insert("s".into());
            o.entry("assistantMessageID").or_insert("a".into());
            let ver = 1 + i32::from(kind == "session.tool.success");
            let d = (!kind.ends_with(".delta")).then(|| json!({"aggregateID":"s","seq":s,"version":ver}));
            let raw = json!({"id":format!("e{s}"),"created":s,"type":kind,"durable":d,"data":b});
            let ev: V2Event = serde_json::from_value(raw).unwrap();
            self.0.apply(&ev, &mut vec![]);
            ev
        }
        fn start(&mut self, id: &str, at: u64) -> V2Event {
            let b = json!({"assistantMessageID":id,"started":at,"agent":"b","model":{"providerID":"d","id":"m"}});
            self.send("session.step.started", b)
        }
        fn frag(&mut self, k: &str, op: &str, o: i64, t: &str) -> V2Event {
            let f = if op == "delta" { "delta" } else { "text" };
            let b = if op == "started" { json!({"ordinal":o}) } else { json!({"ordinal":o,f:t}) };
            self.send(&format!("session.{k}.{op}"), b)
        }
        fn head<R>(&mut self, data: Vec<Value>, f: impl FnOnce(&mut Self) -> R) -> bool {
            let tk = Ticket { key: self.0.read_key(Session("s", SessionRead::Messages)), token: self.0.token() };
            let h = self.0.begin_messages(tk);
            f(self);
            let data = data.into_iter().map(|v| serde_json::from_value(v).unwrap()).collect();
            let (mut out, p) = (vec![], HeadPages { data, next: None, previous: None, refreshed: HashMap::new() });
            self.0.complete_messages(h, Ok(p), &mut out);
            matches!(out[..], [Effect::Messages(_)])
        }
        fn row(&self, id: &str) -> Value {
            serde_json::to_value(self.0.message(&SessionID::from("s"), id).unwrap()).unwrap()
        }
    }
    #[test]
    fn session_moved_survives_session_read() {
        let (mut x, t) = (Fx::default(), json!({"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}}));
        let old: SessionInfo = serde_json::from_value(json!({"id":"s","parentID":null,"projectID":"p","cost":0,"subpath":"o","tokens":t,"time":{"created":0,"updated":0},"location":{"directory":"/old"}})).unwrap();
        x.0.remember(old.clone());
        let tk = Ticket { key: x.0.read_key(Session("s", SessionRead::Info)), token: x.0.token() };
        let r = x.0.begin_session_read(tk);
        x.send("session.moved", json!({"location":{"directory":"/new"},"projectID":"new"}));
        x.0.complete_session_read(r, Ok((old, vec![])), false, &mut vec![]);
        let c = x.0.session("s").unwrap();
        assert!(c.location.directory.0 == "/new" && c.project_id.0 == "new" && c.subpath.is_none());
        assert!(x.0.session_reads.is_empty());
    }
    #[test]
    fn step_started_guard_and_retry_preserved_across_head_read() {
        let (mut x, e) = (Fx::default(), json!({"type":"aborted","message":"x"}));
        let (orig, rt) = (x.start("a", 1), json!({"attempt":2,"at":3,"error":e}));
        x.send("session.retry.scheduled", rt.clone());
        x.0.apply(&orig, &mut vec![]);
        assert_eq!(x.row("a")["retry"]["attempt"], 2);
        x.start("a", 3);
        assert!(x.row("a")["retry"].is_null());
        x.send("session.step.failed", json!({"error":e}));
        x.0.apply(&orig, &mut vec![]);
        x.send("session.retry.scheduled", rt);
        assert!(!x.head(vec![x.row("a")], |x| x.send("session.execution.interrupted", json!({"reason":"user"}))));
        assert!(x.row("a")["time"]["completed"].is_number() && x.row("a")["retry"].is_null());
        x.start("b", 4);
        assert!(!x.head(vec![x.row("b")], |x| x.start("c", 5)) && x.row("b")["time"]["completed"].is_number());
    }
    #[test]
    fn fragment_ordinals_and_reloaded_streaming_state() {
        let mut x = Fx::default();
        x.start("a", 1);
        let (s0, d0) = (x.frag("text", "started", 0, ""), x.frag("text", "delta", 0, "a"));
        let e0 = x.frag("text", "ended", 0, "ab");
        [&s0, &d0, &e0].into_iter().for_each(|e| x.0.apply(e, &mut vec![]));
        assert!(x.head(vec![x.row("a")], |x| x.frag("reasoning", "started", 1, "")));
        x.send("session.step.failed", json!({"error":{"type":"aborted","message":"x"}}));
        x.frag("text", "delta", 0, "late");
        assert_eq!(x.row("a")["content"], json!([{"type":"text","text":"ab"}]));
        let mut x = Fx::default();
        x.start("a", 1);
        x.frag("text", "started", 0, "");
        let snap = x.row("a");
        x.frag("text", "delta", 0, "Hel");
        assert!(!x.head(vec![snap], |_| {}));
        x.frag("text", "delta", 0, "lo");
        assert_eq!(x.row("a")["content"][0]["text"], "");
        x.frag("text", "ended", 0, "Hello");
        assert_eq!(x.row("a")["content"][0]["text"], "Hello");
    }
    #[test]
    fn tool_called_and_success_replay_guards() {
        let (mut x, ok) = (Fx::default(), |id| json!({"id":id,"executed":true,"content":[]}));
        x.start("a", 1);
        let ts = x.send("session.tool.input.started", json!({"id":"a","name":"r"}));
        let tc = x.send("session.tool.called", json!({"id":"a","input":{},"executed":false}));
        x.send("session.tool.success", ok("a"));
        [&tc, &ts].into_iter().for_each(|v| x.0.apply(v, &mut vec![]));
        assert!(x.head(vec![x.row("a")], |x| x.send("session.tool.success", ok("m"))));
        x.send("session.tool.input.started", json!({"id":"b","name":"r"}));
        assert!(x.head(vec![x.row("a")], |x| x.send("session.tool.success", ok("b"))));
        let r = x.row("a");
        assert!(r["content"][0]["state"]["status"] == "completed" && r["content"][1]["state"]["status"] == "streaming");
        assert!(Fx::default().head(vec![], |x| x.frag("text", "started", 0, "")));
    }
    #[test]
    fn merge_assistant_merges_sibling_tools_progress_and_text_prefix() {
        use {PartChange::*, PartKey::*};
        let asst = |xs| -> SessionMessageAssistant {
            serde_json::from_value(json!({"id":"a","type":"assistant","agent":"b","model":{"providerID":"d","id":"m"},"time":{"created":1},"content":xs})).unwrap()
        };
        let tl = |id, st| json!({"type":"tool","id":id,"name":"r","time":{"created":1},"state":st});
        let (ok, tx) = (json!({"status":"completed","input":{},"content":[]}), |t| json!({"type":"text","text":t}));
        let run = |p| json!({"status":"running","input":{},"metadata":{"p":p}});
        let sc = json!([tl("a", ok.clone()), tl("b", run(1)), tl("c", run(1)), tx("He"), tx("Hello"), tx("draft")]);
        let lc = json!([tl("a", run(0)), tl("b", ok), tl("c", run(2)), tx("Hello"), tx("He"), tx("done")]);
        let mut ch = HashMap::from([(Text(0), Updated), (Text(1), Updated), (Text(2), Ended)]);
        ch.extend([(Tool("b".into()), Ended), (Tool("c".into()), Progress)]);
        let c = serde_json::to_value(merge_assistant(asst(sc), &asst(lc), Some(&ch))).unwrap()["content"].take();
        assert!(c[0]["state"]["status"] == "completed" && c[1]["state"]["status"] == "completed");
        assert!(c[2]["state"]["metadata"]["p"] == 2 && c[3]["text"] == "Hello" && c[4]["text"] == "Hello");
        assert_eq!(c[5]["text"], "done");
    }
    #[test]
    fn compaction_seq_does_not_pin_unfollowed_or_missing() {
        let (mut st, m) = (State::default(), SessionID::from("gone"));
        for n in 0..256 {
            let s = SessionID(format!("u{n}"));
            st.sessions.get_or_insert(&s).unfollowed = true;
            assert!(!st.seen_compaction(&s, 2));
        }
        st.take(&mut crate::changes::Dirty::default());
        st.mark_deleted(&m);
        assert!(st.sessions.iter().count() == 1 && !st.seen_compaction(&m, 2));
        assert!(st.sessions.get(&m).unwrap().compaction_seq.is_none());
    }
}
