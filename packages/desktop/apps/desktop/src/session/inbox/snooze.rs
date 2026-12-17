//! Server-backed Inbox snoozes only change where a session appears. Its run, tabs and
//! browser stay live. Expiry is a local projection of the server's wall-clock deadline.

use std::time::Duration;

use opencode_kernel::Slot;
use opencode_kit::client::Write;
use opencode_kit::model::OptTimestamp;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::layout_state::TabLayout;
use crate::servers::runtime;
use crate::{App, Route};

pub(crate) static MOVES: Slot<SnoozeMoves> = Slot::new();

pub(crate) fn enabled(s: &App, server: &ServerKey) -> bool {
    crate::session::meta::flags::server_flag_state(s, server, "session_snooze") == Some(true)
}

struct Move {
    server: ServerKey,
    session: String,
    prev_until: OptTimestamp,
    target_until: OptTimestamp,
}

#[derive(Default)]
pub(crate) struct SnoozeMoves(State);

#[derive(Default)]
enum State {
    #[default]
    Idle,
    InFlight(Vec<Move>),
}

enum Event<'a> {
    Sent(Move),
    Replied {
        server: &'a ServerKey,
        session: &'a str,
        until: OptTimestamp,
        ok: bool,
    },
}

enum Effect {
    RollBack(Move),
}

impl SnoozeMoves {
    fn step(&mut self, event: Event<'_>) -> Option<Effect> {
        match event {
            Event::Sent(m) => {
                match &mut self.0 {
                    State::Idle => self.0 = State::InFlight(vec![m]),
                    State::InFlight(moves) => moves.push(m),
                }
                None
            }
            Event::Replied {
                server,
                session,
                until,
                ok,
            } => {
                let State::InFlight(moves) = &mut self.0 else {
                    return None;
                };
                let same = |m: &Move| &m.server == server && m.session == session;
                let at = moves
                    .iter()
                    .position(|m| same(m) && m.target_until == until)?;
                let m = moves.remove(at);
                // Session writes are ordered. A newer snooze or Undo already shows its own
                // target; if that too fails it must restore the last accepted deadline.
                if !ok && let Some(next) = moves[at..].iter_mut().find(|n| same(n)) {
                    next.prev_until = m.prev_until;
                    return None;
                }
                if moves.is_empty() {
                    self.0 = State::Idle;
                }
                (!ok).then_some(Effect::RollBack(m))
            }
        }
    }
}

impl App {
    pub(crate) fn apply_session_snooze(&mut self, id: &str, until: OptTimestamp) -> bool {
        let Some(idx) = self.session_index(id) else {
            return false;
        };
        if rune::Tracked::untracked(&self.sessions)[idx].snoozed_until() != until {
            self.write_session_meta_at(idx, |i| i.set_snoozed_until(until));
        }
        true
    }

    pub(crate) fn snooze_session(&mut self, id: &str, until_ms: i64, tx: &mut Tx) {
        let here = runtime::active(self).clone();
        self.record_inbox_shown();
        let open = self.tab_layout() == TabLayout::Inbox
            && (self.nav_current().as_deref()
                == Some(crate::tabs::session_uid(&here, id).as_str())
                || matches!(&*self.route, Route::Session { server, id: rid }
                    if !self.settings_open() && *server == here && self.ancestors(rid).any(|a| a == id)));
        let Some(prev_until) = self.change_snooze(id, OptTimestamp::some(until_ms)) else {
            return;
        };
        let title = opencode_i18n::t!(
            "rune.tabs.snooze.until",
            time = crate::tabs::snooze::when(until_ms, *self.now_ms)
        );
        crate::undo::offer_now(
            self,
            &title,
            crate::undo::Undoable::SessionSnoozed {
                server: here.clone(),
                session: id.to_owned(),
                prev_until,
            },
        );
        if open {
            if let Some(next) = self.pick_inbox_successor(&here, &[id.to_owned()]) {
                self.open_inbox_session(&next, tx);
            } else if !self.tabs.iter().any(|t| t.is(&here, id) && !t.is_draft()) {
                self.go_home(tx);
            }
        }
    }

    pub(crate) fn unsnooze_session(&mut self, id: &str) {
        self.change_snooze(id, OptTimestamp::NONE);
    }

    pub(crate) fn restore_session_snooze(&mut self, id: &str, prev_until: OptTimestamp) {
        // A deadline that passed while the toast was visible is no longer a valid PATCH.
        if prev_until.is_some_and(|until| until > *self.now_ms) {
            self.change_snooze(id, prev_until);
        } else {
            self.unsnooze_session(id);
        }
    }

    fn change_snooze(&mut self, id: &str, target_until: OptTimestamp) -> Option<OptTimestamp> {
        let info = self.session(id)?;
        let prev_until = info.snoozed_until();
        if info.parent.is_some() || info.is_archived() || target_until == prev_until {
            return None;
        }
        let server = runtime::active(self).clone();
        crate::undo::withdraw_session_snooze(self, &server, id);
        self.apply_session_snooze(id, target_until);
        if !self.live() || self.fixture_run.stage.is_some() {
            return Some(prev_until);
        }
        let write = match target_until.get() {
            Some(until) => Write::Snooze {
                session: id.to_owned(),
                until,
            },
            None => Write::Unsnooze(id.to_owned()),
        };
        self.kernel.slots.get_mut(&MOVES).step(Event::Sent(Move {
            server,
            session: id.to_owned(),
            prev_until,
            target_until,
        }));
        if !self.write(write) {
            self.snooze_replied(id, target_until.get(), false);
            return None;
        }
        Some(prev_until)
    }

    pub(crate) fn snooze_replied(&mut self, session: &str, until: Option<i64>, ok: bool) {
        let server = runtime::active(self).clone();
        let event = Event::Replied {
            server: &server,
            session,
            until: OptTimestamp::from_option(until),
            ok,
        };
        if let Some(Effect::RollBack(m)) = self.kernel.slots.get_mut(&MOVES).step(event) {
            crate::undo::withdraw_session_snooze(self, &server, session);
            if self
                .session(session)
                .is_some_and(|i| i.snoozed_until() == m.target_until)
            {
                self.apply_session_snooze(session, m.prev_until);
            }
        }
    }
}

/// Only called on order changes. Parked rows are the snapshots the Inbox actually displays.
pub(crate) fn next_expiry(s: &App, now_ms: i64) -> Option<i64> {
    let here = runtime::active(s);
    let visible = !crate::servers::registry::is_hidden(s, here);
    let active = rune::Tracked::untracked(&s.sessions)
        .iter()
        .filter(|i| visible && i.parent.is_none());
    let parked = s
        .sidebar_inbox
        .state_untracked()
        .servers
        .iter()
        .filter(|(key, _)| {
            key != here && !crate::servers::registry::is_hidden(s, key) && !runtime::signed_out(key)
        })
        .flat_map(|(_, rows)| rows.iter().map(|r| &r.session));
    active
        .chain(parked)
        .filter(|i| {
            i.is_snoozed(now_ms) && !i.is_archived() && !crate::view::is_automation(&i.title)
        })
        .filter_map(|i| i.snoozed_until().get())
        .min()
}

pub(crate) fn on_power(s: &App, event: &rune::PowerEvent, tx: &mut Tx) {
    let inbox = s.sidebar_inbox.state_untracked();
    if matches!(event, rune::PowerEvent::DidWake { .. }) && inbox.next_snooze_ms.get().is_some() {
        inbox.reset_tick_wake();
        tx.wake_after(Duration::ZERO);
    }
}
