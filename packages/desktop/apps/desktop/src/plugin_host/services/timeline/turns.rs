//! Bounded per-window incremental prefix cache for `Timeline.Turns` / [`collect_turns`].
//!
//! Stores finalized turns (`settled`) separately from the trailing unclosed assistant run (`tail`)
//! plus a single pre-last-step checkpoint (`tail_resume_cur`) inside [`TIMELINE_NAV`]. Intra-step
//! streaming deltas leave `settled` untouched and fold only the trailing assistant message once
//! `App::transcript_changed_from`, `Transcript::structural_rev`, `revert`, `user_created_generation`,
//! and leading/boundary message IDs confirm the prefix did not change.

use opencode_kit::model::{
    Assistant, Message, Part, Transcript, user_created, user_created_generation,
};
use opencode_kit::servers::ServerKey;
use opencode_plugin_spec::{TurnRole, TurnSummary};

use super::TIMELINE_NAV;
use crate::App;

/// Maximum sessions retained in each window's LRU turn-summary cache.
const MAX_CACHED_SESSIONS: usize = 8;

/// Snapshot of every input that can change `collect_turns(app, sid)`.
struct TurnsStamp<'a> {
    server: &'a ServerKey,
    cell: u64,
    version: u64,
    structural_rev: u64,
    revert: Option<&'a str>,
    busy: bool,
    user_created_gen: u64,
    visible_len: usize,
    first_msg_id: Option<&'a str>,
}

#[derive(Clone)]
struct PendingAssistant {
    id: String,
    timestamp: f64,
    steps: i64,
    all_settled: bool,
    has_text: bool,
    text: String,
}

struct CachedTurns {
    server: ServerKey,
    sid: String,
    cell: u64,
    version: u64,
    structural_rev: u64,
    revert: Option<String>,
    busy: bool,
    user_created_gen: u64,
    visible_len: usize,
    first_msg_id: Option<String>,
    /// ID of `t.messages[tail_msg_start - 1]` when `tail_msg_start > 0`.
    settled_last_id: Option<String>,
    /// Finalized turns strictly preceding `tail_msg_start`.
    settled: Vec<TurnSummary>,
    /// First message index after the last `User` or `Note` (or `0` when none).
    tail_msg_start: usize,
    /// Message index in `tail_msg_start..=visible_len` represented by `tail_resume_cur`.
    tail_resume_idx: usize,
    /// Accumulated assistant state for `tail_msg_start..tail_resume_idx` (zero flushed turns).
    tail_resume_cur: Option<PendingAssistant>,
    /// Trailing unclosed assistant turn flushed with `is_tail = true`, if any.
    tail: Option<TurnSummary>,
    /// `all_settled` of `tail` before applying `!busy`.
    tail_all_settled: bool,
    last_used: u64,
}

impl CachedTurns {
    fn empty(server: ServerKey, sid: String, last_used: u64) -> Self {
        Self {
            server,
            sid,
            cell: 0,
            version: 0,
            structural_rev: 0,
            revert: None,
            busy: false,
            user_created_gen: 0,
            visible_len: 0,
            first_msg_id: None,
            settled_last_id: None,
            settled: Vec::new(),
            tail_msg_start: 0,
            tail_resume_idx: 0,
            tail_resume_cur: None,
            tail: None,
            tail_all_settled: false,
            last_used,
        }
    }

    fn matches_contents(&self, stamp: &TurnsStamp<'_>) -> bool {
        self.server == *stamp.server
            && self.cell == stamp.cell
            && self.version == stamp.version
            && self.structural_rev == stamp.structural_rev
            && self.revert.as_deref() == stamp.revert
            && self.user_created_gen == stamp.user_created_gen
            && self.visible_len == stamp.visible_len
            && self.first_msg_id.as_deref() == stamp.first_msg_id
    }

    fn can_reuse_prefix(&self, t: &Transcript, stamp: &TurnsStamp<'_>) -> bool {
        self.visible_len > 0
            && self.server == *stamp.server
            && self.cell == stamp.cell
            && self.structural_rev == stamp.structural_rev
            && self.revert.as_deref() == stamp.revert
            && self.user_created_gen == stamp.user_created_gen
            && self.first_msg_id.as_deref() == stamp.first_msg_id
            && self.tail_msg_start.checked_sub(1).and_then(|i| t.messages.get(i)).map(Message::id)
                == self.settled_last_id.as_deref()
    }

    fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        if let Some(tail) = &mut self.tail {
            tail.completed = self.tail_all_settled && !busy;
        }
    }

    fn apply_stamp(&mut self, t: &Transcript, stamp: &TurnsStamp<'_>) {
        if self.server != *stamp.server {
            self.server.clone_from(stamp.server);
        }
        self.cell = stamp.cell;
        self.version = stamp.version;
        self.structural_rev = stamp.structural_rev;
        sync_opt_str(&mut self.revert, stamp.revert);
        self.busy = stamp.busy;
        self.user_created_gen = stamp.user_created_gen;
        self.visible_len = stamp.visible_len;
        sync_opt_str(&mut self.first_msg_id, stamp.first_msg_id);
        let last_id =
            self.tail_msg_start.checked_sub(1).and_then(|i| t.messages.get(i)).map(Message::id);
        sync_opt_str(&mut self.settled_last_id, last_id);
    }

    fn update(&mut self, t: &Transcript, stamp: &TurnsStamp<'_>, dirty: Option<usize>) {
        let vis = stamp.visible_len;
        let reuse_dirty = dirty.map(|from| from.min(self.visible_len).min(vis));
        if let Some(d) = reuse_dirty
            && d == self.visible_len
            && d == vis
        {
            self.apply_stamp(t, stamp);
            self.set_busy(stamp.busy);
            return;
        }
        let (scan_from, mut cur, save_at) = match reuse_dirty {
            Some(d) if d >= self.tail_resume_idx && self.tail_resume_cur.is_some() => {
                let from = self.tail_resume_idx;
                let tail_asst = last_assistant_in_tail(&t.messages[from..vis], from);
                if tail_asst.is_some_and(|idx| idx > from) {
                    (from, self.tail_resume_cur.take(), tail_asst)
                } else {
                    (from, self.tail_resume_cur.clone(), None)
                }
            }
            Some(d) if d >= self.tail_msg_start => {
                let from = self.tail_msg_start;
                self.tail_resume_idx = from;
                self.tail_resume_cur = None;
                (from, None, last_assistant_in_tail(&t.messages[from..vis], from))
            }
            _ => {
                self.settled.clear();
                self.tail_msg_start = 0;
                self.tail_resume_idx = 0;
                self.tail_resume_cur = None;
                (0, None, last_assistant_in_tail(&t.messages[..vis], 0))
            }
        };

        for (off, msg) in t.messages[scan_from..vis].iter().enumerate() {
            let idx = scan_from + off;
            if save_at == Some(idx) {
                self.tail_resume_idx = idx;
                self.tail_resume_cur = cur.clone();
            }
            match msg {
                Message::User { id, text } => {
                    if let Some(a) = cur.take() {
                        self.settled.push(finish_assistant(a, false, stamp.busy));
                    }
                    self.settled.push(TurnSummary {
                        id: id.clone(),
                        message_id: id.clone(),
                        role: TurnRole::User,
                        text: text.as_cow().into_owned(),
                        timestamp: user_created(id).unwrap_or(0) as f64,
                        steps: 1,
                        completed: true,
                    });
                    self.tail_msg_start = idx + 1;
                }
                Message::Assistant(a) => fold_assistant(&mut cur, a),
                Message::Note { .. } => {
                    if let Some(a) = cur.take() {
                        self.settled.push(finish_assistant(a, false, stamp.busy));
                    }
                    self.tail_msg_start = idx + 1;
                }
                Message::Notice(_) | Message::Compaction(_) => {}
            }
        }

        match cur {
            Some(a) => {
                self.tail_all_settled = a.all_settled;
                self.tail = Some(finish_assistant(a, true, stamp.busy));
            }
            None => {
                self.tail_all_settled = false;
                self.tail = None;
                self.tail_msg_start = vis;
                self.tail_resume_idx = vis;
                self.tail_resume_cur = None;
            }
        }
        self.apply_stamp(t, stamp);
    }

    fn to_vec(&self) -> Vec<TurnSummary> {
        let mut out = Vec::with_capacity(self.settled.len() + usize::from(self.tail.is_some()));
        out.extend_from_slice(&self.settled);
        if let Some(tail) = &self.tail {
            out.push(tail.clone());
        }
        out
    }

    fn into_vec(mut self) -> Vec<TurnSummary> {
        if let Some(tail) = self.tail {
            self.settled.push(tail);
        }
        self.settled
    }
}

/// Per-window bounded 8-session LRU cache stored inside [`TIMELINE_NAV`].
/// Cleared immediately on active server switch and dropped automatically on window teardown.
#[derive(Default)]
pub(super) struct TurnsCache {
    server: Option<ServerKey>,
    entries: Vec<CachedTurns>,
    tick: u64,
}

impl TurnsCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    fn sync_server(&mut self, server: &ServerKey) {
        if self.server.as_ref() != Some(server) {
            self.clear();
            self.server = Some(server.clone());
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn remove(&mut self, server: &ServerKey, sid: &str) {
        if self.entries.is_empty() {
            return;
        }
        self.sync_server(server);
        if let Some(pos) = self.entries.iter().position(|e| e.sid == sid) {
            self.entries.swap_remove(pos);
            if self.entries.is_empty() {
                self.entries.shrink_to_fit();
            }
        }
    }

    fn get_or_evict(&mut self, server: &ServerKey, sid: &str) -> (&mut CachedTurns, bool) {
        self.sync_server(server);
        let tick = self.next_tick();
        if let Some(pos) = self.entries.iter().position(|e| e.sid == sid) {
            let entry = &mut self.entries[pos];
            entry.last_used = tick;
            return (entry, true);
        }
        if self.entries.len() < MAX_CACHED_SESSIONS {
            let pos = self.entries.len();
            self.entries.push(CachedTurns::empty(server.clone(), sid.to_owned(), tick));
            return (&mut self.entries[pos], false);
        }
        let victim = self
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| e.last_used)
            .map_or(0, |(i, _)| i);
        self.entries[victim] = CachedTurns::empty(server.clone(), sid.to_owned(), tick);
        (&mut self.entries[victim], false)
    }
}

fn sync_opt_str(slot: &mut Option<String>, next: Option<&str>) {
    match (slot, next) {
        (Some(cur), Some(val)) if cur.as_str() == val => {}
        (Some(cur), Some(val)) => {
            cur.clear();
            cur.push_str(val);
        }
        (slot, Some(val)) => *slot = Some(val.to_owned()),
        (slot, None) => *slot = None,
    }
}

fn last_assistant_in_tail(slice: &[Message], base: usize) -> Option<usize> {
    for (off, msg) in slice.iter().enumerate().rev() {
        match msg {
            Message::Assistant(_) => return Some(base + off),
            Message::User { .. } | Message::Note { .. } => return None,
            Message::Notice(_) | Message::Compaction(_) => {}
        }
    }
    None
}

fn fold_assistant(cur: &mut Option<PendingAssistant>, a: &Assistant) {
    let ts = if a.created > 0 { a.created } else { a.completed.unwrap_or(0) };
    let entry = cur.get_or_insert_with(|| PendingAssistant {
        id: a.id.clone(),
        timestamp: ts as f64,
        steps: 0,
        all_settled: true,
        has_text: false,
        text: String::new(),
    });
    entry.steps += 1;
    entry.all_settled &= a.completed.is_some() || a.has_error();
    if entry.timestamp == 0.0 && ts > 0 {
        entry.timestamp = ts as f64;
    }
    for part in &a.parts {
        if let Part::Text { text } = part
            && !text.is_blank()
        {
            text.with_str(|s| {
                if entry.has_text {
                    entry.text.push_str("\n\n");
                }
                entry.has_text = true;
                entry.text.push_str(s.trim());
            });
        }
    }
}

fn finish_assistant(a: PendingAssistant, is_tail: bool, busy: bool) -> TurnSummary {
    TurnSummary {
        id: a.id.clone(),
        message_id: a.id,
        role: TurnRole::Assistant,
        text: a.text,
        timestamp: a.timestamp,
        steps: a.steps,
        completed: a.all_settled && !(is_tail && busy),
    }
}

/// Ordered user and assistant turn summaries for session `sid`.
pub fn collect_turns(app: &App, sid: &str) -> Vec<TurnSummary> {
    let Some(t) = app.transcripts.get(sid) else {
        if let Some(slot) = app.kernel.slots.try_untracked(&TIMELINE_NAV)
            && let Ok(mut cache) = slot.turns_cache.try_borrow_mut()
        {
            cache.remove(crate::servers::runtime::active(app), sid);
        }
        return Vec::new();
    };
    let revert = app.session(sid).and_then(opencode_kit::model::SessionInfo::revert);
    let busy = app.busy(sid);
    let visible_len = t.visible_len(revert);
    let server = crate::servers::runtime::active(app);
    let stamp = TurnsStamp {
        server,
        cell: rune::Tracked::id(&app.transcripts),
        version: app.own_transcript_version(sid),
        structural_rev: t.structural_rev(),
        revert,
        busy,
        user_created_gen: user_created_generation(),
        visible_len,
        first_msg_id: t.messages[..visible_len].first().map(Message::id),
    };
    if let Some(slot) = app.kernel.slots.try_untracked(&TIMELINE_NAV)
        && let Ok(mut cache) = slot.turns_cache.try_borrow_mut()
    {
        let (entry, existing) = cache.get_or_evict(server, sid);
        if existing && entry.matches_contents(&stamp) {
            if entry.busy != busy {
                entry.set_busy(busy);
            }
            return entry.to_vec();
        }
        let dirty = if existing && entry.can_reuse_prefix(t, &stamp) {
            app.transcript_changed_from(sid, entry.version)
        } else {
            None
        };
        entry.update(t, &stamp, dirty);
        return entry.to_vec();
    }
    let mut entry = CachedTurns::empty(server.clone(), String::new(), 0);
    entry.update(t, &stamp, None);
    entry.into_vec()
}
