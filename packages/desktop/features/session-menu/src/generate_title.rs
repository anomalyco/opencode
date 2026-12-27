//! Desktop's session title regeneration (`packages/app/src/session/commands/regenerate-title-machine.ts`,
//! `regenerate-title.tsx`, `opencode#66396`, `opencode#67748`): `/rename <title>` renames the
//! session, and a bare `/rename`, Generate session title, or any session menu's Regenerate title
//! asks the server to generate a new title from the conversation so far (an empty title PATCH).
//!
//! Generating takes a model call, so each `(server, session)` has at most one request in flight
//! at a time (90 s timeout): repeated triggers join it, rename controls stay disabled while it
//! runs, and its title shimmers in the header meanwhile.

use std::cell::Cell;

use opencode_i18n::t;
use opencode_kit::client::Write;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use rune::{Tx, WakeKey};

use crate::SessionMenuHost;
use crate::host::on_server;

/// Covers a configured title-model call plus fallback to the session's primary model on slow
/// providers (`SESSION_TITLE_REGENERATE_TIMEOUT_MS = 90_000`, `regenerate-title-machine.ts:4`).
const TIMEOUT_SECS: f64 = 90.0;
/// Grace window for the post-reply `refresh_session` round-trip to land before checking unchanged
/// or timed-out title state.
const REFRESH_SETTLE_SECS: f64 = 1.5;

/// Unique even ASCII `WakeKey` (`b"smnu_gtl"`, LSB `0`) for AI title regeneration timers.
const SMENU_GEN_TITLE_WAKE_KEY: WakeKey = WakeKey::new(0x736d_6e75_5f67_746c);

#[inline]
pub(crate) fn disarm_wake(armed: &Cell<Option<f64>>, key: WakeKey, tx: &mut Tx) {
    if armed.take().is_some() {
        tx.cancel_wake(key);
    }
}

pub(crate) fn sync_wake(armed: &Cell<Option<f64>>, key: WakeKey, due: Option<f64>, tx: &mut Tx) {
    let clock = tx.clock();
    if let Some(at) = due.filter(|d| clock.is_finite() && d.is_finite()) {
        if armed.get().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) {
            return;
        }
        armed.set(Some(at));
        tx.wake_at_key(key, at);
        return;
    }
    disarm_wake(armed, key, tx);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    TimedOut,
}

#[derive(Clone, Debug)]
struct InFlight {
    server: ServerKey,
    session: String,
    previous_title: Option<String>,
    deadline: f64,
}

#[derive(Clone, Debug)]
struct PendingRefresh {
    server: ServerKey,
    session: String,
    previous_title: Option<String>,
    outcome: Outcome,
    settle_at: f64,
}

/// Explicit state machine tracking in-flight AI title regenerations and post-refresh checks,
/// keyed by `(server, session)` (`SessionTitleRegenerateState`, `regenerate-title-machine.ts`).
#[derive(Default)]
pub struct Generating {
    active: Vec<InFlight>,
    pending_refresh: Vec<PendingRefresh>,
    armed_wake: Cell<Option<f64>>,
    /// Per-window armed deadline slots for sibling `rename` and `rename_dialog` enum states,
    /// kept here so `lib.rs` and `rename::Save`'s 8-byte niche stay unchanged.
    pub(crate) rename_armed_wake: Cell<Option<f64>>,
    pub(crate) rename_dialog_armed_wake: Cell<Option<f64>>,
}

pub enum Event<'a> {
    /// A generated title is wanted for `session` on `server`.
    Asked { server: &'a ServerKey, session: &'a str, previous_title: Option<String>, now: f64 },
    /// The server answered the ask, or it could not be sent.
    Replied { server: &'a ServerKey, session: &'a str, failed: bool, now: f64 },
    /// Frame clock tick for 90 s timeouts and post-refresh checks.
    Tick { now: f64 },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// Send the session's update with an empty title.
    Send,
    /// Refresh the session from the server after success or timeout.
    Refresh { server: ServerKey, session: String },
    /// Check whether the refreshed title changed after `outcome`.
    CheckRefreshed { server: ServerKey, session: String, previous_title: Option<String>, outcome: Outcome },
    /// Wake the frame loop at the next deadline.
    WakeAt(u64),
}

impl Generating {
    /// Whether `session` on `server` waits for its generated title.
    pub fn has(&self, server: &ServerKey, session: &str) -> bool {
        self.active.iter().any(|e| &e.server == server && e.session == session)
    }

    /// Earliest timeout or post-refresh settle deadline across in-flight items, if any
    /// (`NaN` if any entry has a non-finite deadline so callers expire it immediately).
    pub fn next_due(&self) -> Option<f64> {
        let mut earliest: Option<f64> = None;
        for due in self
            .active
            .iter()
            .map(|e| e.deadline)
            .chain(self.pending_refresh.iter().map(|p| p.settle_at))
        {
            if !due.is_finite() {
                return Some(f64::NAN);
            }
            earliest = Some(earliest.map_or(due, |cur| cur.min(due)));
        }
        earliest
    }

    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        let mut total = self
            .active
            .capacity()
            .saturating_mul(size_of::<InFlight>())
            .saturating_add(self.pending_refresh.capacity().saturating_mul(size_of::<PendingRefresh>()));
        for e in &self.active {
            total = total
                .saturating_add(crate::bytes::server_key_bytes(&e.server, seen_bytes))
                .saturating_add(e.session.capacity())
                .saturating_add(e.previous_title.as_ref().map_or(0, String::capacity));
        }
        for p in &self.pending_refresh {
            total = total
                .saturating_add(crate::bytes::server_key_bytes(&p.server, seen_bytes))
                .saturating_add(p.session.capacity())
                .saturating_add(p.previous_title.as_ref().map_or(0, String::capacity));
        }
        total
    }

    pub fn step(&mut self, event: Event<'_>) -> Vec<Effect> {
        match event {
            Event::Asked { server, session, previous_title, now } => {
                if self.has(server, session) {
                    return Vec::new();
                }
                self.pending_refresh.retain(|p| !(&p.server == server && p.session == session));
                let deadline = now + TIMEOUT_SECS;
                self.active.push(InFlight {
                    server: server.clone(),
                    session: session.to_owned(),
                    previous_title,
                    deadline,
                });
                vec![Effect::Send, Effect::WakeAt((deadline * 1000.0) as u64)]
            }
            Event::Replied { server, session, failed, now } => {
                let Some(pos) = self.active.iter().position(|e| &e.server == server && e.session == session) else {
                    return Vec::new();
                };
                let entry = self.active.remove(pos);
                if failed {
                    return Vec::new();
                }
                let settle_at = now + REFRESH_SETTLE_SECS;
                self.pending_refresh.push(PendingRefresh {
                    server: entry.server.clone(),
                    session: entry.session.clone(),
                    previous_title: entry.previous_title,
                    outcome: Outcome::Succeeded,
                    settle_at,
                });
                vec![
                    Effect::Refresh { server: entry.server, session: entry.session },
                    Effect::WakeAt((settle_at * 1000.0) as u64),
                ]
            }
            Event::Tick { now } => {
                let mut effects = Vec::new();
                let mut idx = 0;
                while idx < self.active.len() {
                    if !now.is_finite() || !self.active[idx].deadline.is_finite() || now >= self.active[idx].deadline {
                        let entry = self.active.remove(idx);
                        let settle_at = now + REFRESH_SETTLE_SECS;
                        effects.push(Effect::Refresh {
                            server: entry.server.clone(),
                            session: entry.session.clone(),
                        });
                        self.pending_refresh.push(PendingRefresh {
                            server: entry.server,
                            session: entry.session,
                            previous_title: entry.previous_title,
                            outcome: Outcome::TimedOut,
                            settle_at,
                        });
                    } else {
                        idx += 1;
                    }
                }
                let mut p = 0;
                while p < self.pending_refresh.len() {
                    if !now.is_finite() || !self.pending_refresh[p].settle_at.is_finite() || now >= self.pending_refresh[p].settle_at {
                        let item = self.pending_refresh.remove(p);
                        effects.push(Effect::CheckRefreshed {
                            server: item.server,
                            session: item.session,
                            previous_title: item.previous_title,
                            outcome: item.outcome,
                        });
                    } else {
                        p += 1;
                    }
                }
                if let Some(due) = self.next_due().filter(|d| d.is_finite()) {
                    effects.push(Effect::WakeAt((due * 1000.0) as u64));
                }
                effects
            }
        }
    }
}

/// `/rename` with `words` after it, or with none: the open session `id` takes them as its
/// title, or the server is asked to generate one.
pub fn set_title(host: &mut dyn SessionMenuHost, id: &str, words: &str) {
    let words = words.trim();
    if !words.is_empty() {
        // Sent, and shown when the server's own event names the session again
        // (`controller.tsx:472-478`): nothing changes here before that, so a rename the server
        // refuses, or one that could not be sent, leaves the title as it is.
        host.write_server(Write::Rename { session: id.to_owned(), title: words.to_owned() });
        return;
    }
    let server = host.active_server();
    regenerate(host, &server, id);
}

/// Triggers AI title regeneration for `session` on `server` (any connected server;
/// `regenerate-title.tsx`, `opencode#67748`).
pub fn regenerate(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str) {
    let info = on_server(host, server, |h| {
        h.session(id).map(|i| (i.parent.is_some(), i.title.clone()))
    })
    .flatten();
    if info.as_ref().is_some_and(|(is_subagent, _)| *is_subagent) {
        return;
    }
    let previous_title = info.map(|(_, title)| title.to_string());
    let now = host.clock();
    let effects = host.menus_mut().generating.step(Event::Asked {
        server,
        session: id,
        previous_title,
        now,
    });
    if !effects.iter().any(|e| matches!(e, Effect::Send)) {
        return;
    }
    let sent = on_server(host, server, |h| {
        h.write_server(Write::Rename { session: id.to_owned(), title: String::new() })
    })
    .unwrap_or(false);
    // A story's write goes nowhere and a build that can't write sends none (and says so): each
    // answers at once.
    if host.stage_active() || !sent {
        let _ = host.menus_mut().generating.step(Event::Replied {
            server,
            session: id,
            failed: true,
            now,
        });
    }
}

/// The server answered the ask for `session`'s generated title (`client.session.write`, a
/// rename with an empty title).
pub fn replied(host: &mut dyn SessionMenuHost, session: &str, error: Option<WireError>) {
    // The reply comes in on its own server, checked out for it.
    let server = host.active_server();
    let now = host.clock();
    let effects = host.menus_mut().generating.step(Event::Replied {
        server: &server,
        session,
        failed: error.is_some(),
        now,
    });
    if let Some(e) = error {
        let desc = host.format_wire_error("", &e);
        let fallback = t!("toast.session.regenerateTitle.failed.description");
        host.toast_fail(
            t!("toast.session.regenerateTitle.failed.title"),
            if desc.is_empty() { fallback } else { &desc },
        );
        return;
    }
    for effect in effects {
        if let Effect::Refresh { session, .. } = effect {
            host.refresh_session(&session);
        }
    }
}

/// Polls 90 s regeneration timeouts and post-refresh unchanged-title checks.
pub fn poll(host: &mut dyn SessionMenuHost, now: f64, tx: &mut Tx) -> bool {
    let generating = &host.menus().generating;
    let Some(due) = generating.next_due() else {
        if generating.armed_wake.get().is_some() {
            disarm_wake(&generating.armed_wake, SMENU_GEN_TITLE_WAKE_KEY, tx);
        }
        return false;
    };
    if now.is_finite() && due.is_finite() && now + 1e-9 < due {
        sync_wake(&generating.armed_wake, SMENU_GEN_TITLE_WAKE_KEY, Some(due), tx);
        return false;
    }
    let effects = host.menus_mut().generating.step(Event::Tick { now });
    let mut changed = false;
    for effect in effects {
        match effect {
            Effect::Send | Effect::WakeAt(_) => {}
            Effect::Refresh { server, session } => {
                changed = true;
                let _ = on_server(host, &server, |h| h.refresh_session(&session));
            }
            Effect::CheckRefreshed { server, session, previous_title, outcome } => {
                let updated = on_server(host, &server, |h| h.session(&session).map(|i| i.title.to_string())).flatten();
                if let Some(ref title) = updated
                    && previous_title.as_deref() != Some(title.as_str())
                {
                    host.on_session_renamed(&server, &session, title);
                }
                match outcome {
                    Outcome::Succeeded if updated.is_some() && updated == previous_title => {
                        changed = true;
                        host.toast_say(
                            t!("toast.session.regenerateTitle.unchanged.title"),
                            t!("toast.session.regenerateTitle.unchanged.description"),
                        );
                    }
                    Outcome::TimedOut if updated.as_deref().is_none_or(str::is_empty) || updated == previous_title => {
                        changed = true;
                        host.toast_fail(
                            t!("toast.session.regenerateTitle.failed.title"),
                            t!("toast.session.regenerateTitle.failed.description"),
                        );
                    }
                    _ => {}
                }
            }
        }
    }
    let generating = &host.menus().generating;
    let next = now.is_finite().then(|| generating.next_due()).flatten();
    sync_wake(&generating.armed_wake, SMENU_GEN_TITLE_WAKE_KEY, next, tx);
    changed
}
