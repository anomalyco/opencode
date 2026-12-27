//! Delete: Desktop's confirmation (`session/delete-machine.ts`, `home/sessions/controller.tsx:
//! 423-524`) stays, since once the server has deleted a session its copy is gone for good. Beyond
//! Desktop, which sends the delete at once and waits with both buttons off, Delete in the dialog
//! closes it and takes the session and its subagents off the list at once, and a toast offers it
//! back for its 8 s: only when the toast goes is the delete sent (at once when the app quits).
//! Undo puts the sessions back, nothing sent. Once sent, the server decides: they go with their
//! tabs when it has deleted them, and come back with Desktop's failure toast if it refuses or
//! hasn't answered in 15 s. Killed before the toast goes, nothing was sent: the session is still
//! there next launch. The session is on its own server, whichever one the window works against
//! (`ProjectSessionRow`'s `ctx()`).

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use opencode_kit::client::Write;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::machine::Effects;
use rune::{Tx, WakeKey};

use crate::DELETE_OVERLAY_ID;
use crate::generate_title::{disarm_wake, sync_wake};
use crate::host::{SessionMenuHost, on_server};

/// `SESSION_DELETE_TIMEOUT_MS`.
pub const TIMEOUT: f64 = 15.0;

/// Unique even ASCII `WakeKey` (`b"smnu_del"`, LSB `0`) for in-flight session-delete timeouts.
const SMENU_DELETE_WAKE_KEY: WakeKey = WakeKey::new(0x736d_6e75_5f64_656c);

const INDEX_THRESHOLD: usize = 8;

fn make_id_set(ids: &[String], work: usize) -> Option<HashSet<&str>> {
    (ids.len() > INDEX_THRESHOLD && work > INDEX_THRESHOLD)
        .then(|| ids.iter().map(String::as_str).collect())
}

fn contains_id(ids: &[String], set: Option<&HashSet<&str>>, target: &str) -> bool {
    match set {
        Some(set) => set.contains(target),
        None => ids.iter().any(|id| id == target),
    }
}

fn sending_refs_exceed(entries: &[Sending], server: &ServerKey, limit: usize) -> bool {
    let mut count = 0usize;
    for entry in entries {
        if entry.server == *server {
            count = count.saturating_add(1).saturating_add(entry.hidden.len());
            if count > limit {
                return true;
            }
        }
    }
    false
}

fn retain_without_ids(sessions: &mut Vec<SessionInfo>, ids: &[String]) {
    let set = make_id_set(ids, sessions.len());
    sessions.retain(|s| !contains_id(ids, set.as_ref(), s.id.as_str()));
}

fn collect_descendant_ids(sessions: &[SessionInfo], root: &str) -> Vec<String> {
    let mut gone = vec![root.to_owned()];
    if sessions.len() <= INDEX_THRESHOLD {
        let mut at = 0;
        while at < gone.len() {
            let cur = gone[at].as_str();
            let mut found = [0usize; INDEX_THRESHOLD];
            let mut found_len = 0;
            for (idx, s) in sessions.iter().enumerate() {
                let row_id = s.id.as_str();
                if s.parent.as_deref() == Some(cur) && !gone.iter().any(|g| g == row_id) {
                    found[found_len] = idx;
                    found_len += 1;
                }
            }
            for &idx in &found[..found_len] {
                let child_id = sessions[idx].id.as_str();
                if !gone.iter().any(|g| g == child_id) {
                    gone.push(child_id.to_owned());
                }
            }
            at += 1;
        }
        return gone;
    }
    let mut order: Vec<usize> = sessions
        .iter()
        .enumerate()
        .filter_map(|(idx, s)| (s.parent.as_deref() == Some(root) && s.id.as_str() != root).then_some(idx))
        .collect();
    if order.is_empty() {
        return gone;
    }
    let mut by_parent: HashMap<&str, Vec<usize>> = HashMap::new();
    for (idx, s) in sessions.iter().enumerate() {
        if let Some(parent) = s.parent.as_deref()
            && parent != root
        {
            by_parent.entry(parent).or_default().push(idx);
        }
    }
    let mut seen: HashSet<&str> = HashSet::with_capacity(order.len().saturating_add(1));
    seen.insert(root);
    order.retain(|&idx| seen.insert(sessions[idx].id.as_str()));
    let mut at = 0;
    while at < order.len() {
        if let Some(children) = by_parent.get(sessions[order[at]].id.as_str()) {
            for &idx in children {
                if seen.insert(sessions[idx].id.as_str()) {
                    order.push(idx);
                }
            }
        }
        at += 1;
    }
    gone.reserve(order.len());
    for idx in order {
        gone.push(sessions[idx].id.to_string());
    }
    gone
}

/// The session Delete asks about: on its server, with the title the dialog names it by
/// (`sessionLabel(props.session)`, taken as it opens).
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    pub session: String,
    pub server: ServerKey,
    pub title: String,
}

/// The confirmation.
#[derive(Clone, Debug, Default)]
pub enum Delete {
    #[default]
    Closed,
    Confirming { asked: Asked },
}

pub enum Event {
    Ask(Asked),
    /// Cancel, Escape or a press outside (`cancel.requested`).
    Cancel,
    /// Delete (`confirm.requested`): `tree` is the session and its subagents, empty once it's gone.
    Confirm { tree: Vec<SessionInfo> },
}

#[derive(Debug)]
pub enum Effect {
    /// Take these sessions off `server`'s list (the data layer's hide).
    Hide(ServerKey, Vec<String>),
    /// Offer `session` back; the delete is sent when the offer's toast goes.
    Defer { server: ServerKey, session: String, hidden: Vec<SessionInfo> },
}

pub fn step(delete: &mut Delete, event: Event) -> Effects<Effect> {
    match (std::mem::take(delete), event) {
        (_, Event::Ask(asked)) => {
            *delete = Delete::Confirming { asked };
            Effects::none()
        }
        (Delete::Confirming { .. }, Event::Cancel) => Effects::none(),
        (Delete::Confirming { asked }, Event::Confirm { tree }) => {
            if tree.is_empty() {
                return Effects::none();
            }
            let hide = Effect::Hide(asked.server.clone(), tree.iter().map(|s| s.id.to_string()).collect());
            Effects::two(hide, Effect::Defer { server: asked.server, session: asked.session, hidden: tree })
        }
        (state, _) => {
            *delete = state;
            Effects::none()
        }
    }
}

/// A delete sent, its sessions hidden until the server answers.
#[derive(Clone, Debug)]
struct Sending {
    server: ServerKey,
    session: String,
    hidden: Vec<SessionInfo>,
    due: f64,
}

/// The deletes sent and not answered yet.
#[derive(Clone, Debug, Default)]
pub struct Sent(Vec<Sending>, Cell<Option<f64>>);

pub enum SentEvent {
    /// The toast went: the delete of `session` on `server` goes now.
    Sent { server: ServerKey, session: String, hidden: Vec<SessionInfo>, now: f64 },
    /// `server` answered the delete of `session`.
    Replied { session: String, server: ServerKey, ok: bool },
    Tick { now: f64 },
}

#[derive(Debug)]
pub enum SentEffect {
    /// `server` deleted them: their tabs and page go (`session.removed`).
    Removed(ServerKey, Vec<String>),
    /// Put hidden sessions back on `server`'s list, and say it failed.
    Failed(ServerKey, String, Vec<SessionInfo>),
    WakeAt(f64),
}

impl Sent {
    pub(crate) fn estimated_bytes(
        &self,
        seen_bytes: &mut std::collections::HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut std::collections::HashSet<usize>) -> usize,
    ) -> usize {
        let mut total = self.0.capacity().saturating_mul(size_of::<Sending>());
        for s in &self.0 {
            total = total
                .saturating_add(crate::bytes::server_key_bytes(&s.server, seen_bytes))
                .saturating_add(s.session.capacity())
                .saturating_add(s.hidden.capacity().saturating_mul(size_of::<SessionInfo>()));
            for info in &s.hidden {
                total = total.saturating_add(session_bytes(info, seen_bytes));
            }
        }
        total
    }

    pub fn step(&mut self, event: SentEvent) -> Effects<SentEffect> {
        match event {
            SentEvent::Sent { server, session, hidden, now } => {
                let due = now + TIMEOUT;
                self.0.retain(|s| !(s.session == session && s.server == server));
                self.0.push(Sending { server, session, hidden, due });
                Effects::one(SentEffect::WakeAt(due))
            }
            SentEvent::Replied { session, server, ok } => {
                let Some(at) = self.0.iter().position(|s| s.session == session && s.server == server) else {
                    // A delete that timed out can still land: the session is gone, so its tabs go too.
                    return if ok { Effects::one(SentEffect::Removed(server, vec![session])) } else { Effects::none() };
                };
                let s = self.0.remove(at);
                if ok {
                    let mut ids: Vec<String> = s.hidden.into_iter().map(|h| h.id.to_string()).collect();
                    if !ids.iter().any(|id| id == &s.session) {
                        ids.push(s.session);
                    }
                    return Effects::one(SentEffect::Removed(s.server, ids));
                }
                Effects::one(SentEffect::Failed(s.server, s.session, s.hidden))
            }
            SentEvent::Tick { now } => {
                let (late, waiting): (Vec<Sending>, Vec<Sending>) = std::mem::take(&mut self.0).into_iter().partition(|s| now + 1e-9 >= s.due);
                self.0 = waiting;
                let mut effects: Vec<SentEffect> = late.into_iter().rev().map(|s| SentEffect::Failed(s.server, s.session, s.hidden)).collect();
                effects.extend(self.next_due().map(SentEffect::WakeAt));
                Effects::Many(effects)
            }
        }
    }

    /// When the oldest delete in flight times out.
    pub fn next_due(&self) -> Option<f64> {
        self.0.iter().map(|s| s.due).reduce(f64::min)
    }

    /// Whether no deletes are currently waiting for a server reply.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether any in-flight delete on `server` references a session in `gone`.
    pub fn has_match(&self, server: &ServerKey, gone: &[String]) -> bool {
        let set: Option<HashSet<&str>> = (gone.len() > INDEX_THRESHOLD
            && sending_refs_exceed(&self.0, server, INDEX_THRESHOLD))
        .then(|| gone.iter().map(String::as_str).collect());
        let is_gone = |id: &str| contains_id(gone, set.as_ref(), id);
        self.0.iter().any(|s| {
            s.server == *server && (is_gone(&s.session) || s.hidden.iter().any(|h| is_gone(h.id.as_str())))
        })
    }

    /// Drops matching `(server, gone)` sessions from in-flight deletes so a subsequent failure or
    /// timeout cannot resurrect sessions already deleted externally.
    pub fn prune(&mut self, server: &ServerKey, gone: &[String]) {
        let set: Option<HashSet<&str>> = (gone.len() > INDEX_THRESHOLD
            && sending_refs_exceed(&self.0, server, INDEX_THRESHOLD))
        .then(|| gone.iter().map(String::as_str).collect());
        let is_gone = |id: &str| contains_id(gone, set.as_ref(), id);
        self.0.retain_mut(|s| {
            if s.server != *server {
                return true;
            }
            if is_gone(&s.session) {
                return false;
            }
            s.hidden.retain(|h| !is_gone(h.id.as_str()));
            true
        });
    }
}

/// Asks before deleting `id` on the server the window works against.
pub fn ask_delete(host: &mut dyn SessionMenuHost, id: &str) {
    let server = host.active_server();
    ask_delete_on(host, &server, id);
}

/// Asks before deleting `id` on `server`, named by its title there.
pub fn ask_delete_on(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str) {
    let title = on_server(host, server, |h| h.session(id).map(crate::title_of))
        .flatten()
        .unwrap_or_else(|| opencode_i18n::t!("command.session.new").to_owned());
    let asked = Asked { session: id.to_owned(), server: server.clone(), title };
    dispatch(host, Event::Ask(asked), &mut Tx::default());
}

/// Cancel, Escape or a press outside Delete's confirmation.
pub fn cancel_delete(host: &mut dyn SessionMenuHost, tx: &mut Tx) {
    dispatch(host, Event::Cancel, tx);
    if tx.system_screen_reader() { tx.return_focus("header-more", false); }
}

/// Delete: the session the confirmation asks about and its subagents leave its server's
/// list, and the toast that offers them back sends the delete when it goes (`delete`).
pub fn delete_session(host: &mut dyn SessionMenuHost, tx: &mut Tx) {
    let Some(asked) = host.menus().asked().cloned() else {
        return;
    };
    let tree = on_server(host, &asked.server, |h| {
        let gone = collect_descendant_ids(h.sessions(), &asked.session);
        gone.iter().filter_map(|g| h.session(g).cloned()).collect()
    })
    .unwrap_or_default();
    dispatch(host, Event::Confirm { tree }, tx);
}

/// The deadline of the deletes sent.
pub fn poll_delete(host: &mut dyn SessionMenuHost, now: f64, tx: &mut Tx) -> bool {
    // Only a delete in flight hears the clock: polls leave the menus untouched otherwise, so
    // regions that read them stay reused.
    let sent = &host.menus().sent;
    let Some(due) = sent.next_due() else {
        if sent.1.get().is_some() {
            disarm_wake(&sent.1, SMENU_DELETE_WAKE_KEY, tx);
        }
        return false;
    };
    if !now.is_finite() {
        disarm_wake(&sent.1, SMENU_DELETE_WAKE_KEY, tx);
        return false;
    }
    if now + 1e-9 < due {
        sync_wake(&sent.1, SMENU_DELETE_WAKE_KEY, Some(due), tx);
        return false;
    }
    sent_event(host, SentEvent::Tick { now }, "", tx);
    true
}

/// Runs `event` through Delete's confirmation and carries out what it asks.
fn dispatch(host: &mut dyn SessionMenuHost, event: Event, tx: &mut Tx) {
    let was_open = host.menus().asked().is_some();
    if !was_open && matches!(event, Event::Cancel | Event::Confirm { .. }) {
        return;
    }
    let effects = step(&mut host.menus_mut().delete, event);
    let now_open = host.menus().asked().is_some();
    match (was_open, now_open) {
        (false, true) => {
            tx.instant();
            host.on_overlay_opened(DELETE_OVERLAY_ID, None);
        }
        (true, false) => {
            tx.instant();
            host.on_overlay_closed(DELETE_OVERLAY_ID);
        }
        _ => {}
    }
    for effect in effects {
        tx.instant();
        match effect {
            Effect::Hide(server, ids) => {
                let _ = on_server(host, &server, |h| {
                    if let Some(sessions) = h.sessions_mut() {
                        retain_without_ids(sessions, &ids);
                    }
                });
                host.on_sessions_hidden(&server, &ids, tx);
            }
            Effect::Defer { server, session, hidden } => {
                host.offer_delete_undo(opencode_i18n::t!("rune.undo.sessionDeleted"), server, session, hidden);
            }
        }
    }
}

/// The delete of `session` on `server` goes now: its undo toast went, or the app quits.
pub fn send_delete(host: &mut dyn SessionMenuHost, server: ServerKey, session: String, hidden: Vec<SessionInfo>, tx: &mut Tx) {
    send_deletes(host, vec![(server, session, hidden)], tx);
}

/// Sends a batch of deferred deletes, processing any immediate failures or stage replies in
/// reverse order so restored tabs return to their exact prior indices.
pub fn send_deletes(host: &mut dyn SessionMenuHost, batch: Vec<(ServerKey, String, Vec<SessionInfo>)>, tx: &mut Tx) {
    let now = host.clock();
    let stage = host.stage_active();
    let mut immediate = Vec::new();
    for (server, session, hidden) in batch {
        sent_event(host, SentEvent::Sent { server: server.clone(), session: session.clone(), hidden, now }, "", tx);
        // A story's write goes nowhere and a build that can't write sends none: each answers at once.
        let sent = on_server(host, &server, |h| h.write_server(Write::Delete(session.clone()))).unwrap_or(false);
        if stage || !sent {
            immediate.push((server, session, sent));
        }
    }
    for (server, session, ok) in immediate.into_iter().rev() {
        sent_event(host, SentEvent::Replied { session, server, ok }, "", tx);
    }
}

/// Undo on a delete's toast: its sessions are listed again, nothing sent.
pub fn undelete(host: &mut dyn SessionMenuHost, server: &ServerKey, session: &str, hidden: Vec<SessionInfo>, tx: &mut Tx) {
    unhide(host, server, session, hidden, true, tx);
}

fn unhide(host: &mut dyn SessionMenuHost, server: &ServerKey, session: &str, hidden: Vec<SessionInfo>, restore_focus: bool, tx: &mut Tx) {
    let _ = on_server(host, server, |h| {
        if hidden.is_empty() {
            return;
        }
        let missing: Vec<SessionInfo> = hidden.iter().filter(|s| h.session(&s.id).is_none()).cloned().collect();
        if !missing.is_empty()
            && let Some(sessions) = h.sessions_mut()
        {
            sessions.extend(missing);
        }
    });
    host.on_sessions_unhidden(server, session, &hidden, restore_focus, tx);
}

/// Runs `event` through the deletes sent and carries out what it asks.
pub(crate) fn sent_event(host: &mut dyn SessionMenuHost, event: SentEvent, why: &str, tx: &mut Tx) {
    let effects = host.menus_mut().sent.step(event);
    for effect in effects {
        match effect {
            SentEffect::WakeAt(_) => {}
            SentEffect::Removed(server, gone) => {
                tx.instant();
                let _ = on_server(host, &server, |h| {
                    if let Some(sessions) = h.sessions_mut() {
                        retain_without_ids(sessions, &gone);
                    }
                });
                host.on_sessions_removed(&server, &gone, tx);
            }
            SentEffect::Failed(server, session, hidden) => {
                tx.instant();
                unhide(host, &server, &session, hidden, false, tx);
                // A refusal with the server's words has its own toast (`from_server`, in
                // `session_write_replied`).
                if why.is_empty() {
                    host.toast_fail(opencode_i18n::t!("session.delete.failed.title"), "");
                }
            }
        }
    }
    let sent = &host.menus().sent;
    sync_wake(&sent.1, SMENU_DELETE_WAKE_KEY, sent.next_due(), tx);
}
