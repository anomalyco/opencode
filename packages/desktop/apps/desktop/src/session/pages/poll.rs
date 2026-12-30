//! Bounded per-frame `poll_pages` drain and O(1) idle fast exit.
//!
//! Avoids redundant `set_active` / `sync_protected_tabs` checks, `near_top` mutable borrows,
//! `recall.scroll_offset` lookups, and `Instant::now()` syscalls on steady-state frames when no
//! pool results, opening/stalled/timed histories, near-top transitions, or due `cold_pack` work
//! exist.

#![forbid(unsafe_code)]

use std::time::Duration;

use opencode_kit::model::Message;
use rune::Tracked;
use rune::time::Instant;

use super::bridge;
use super::cold_pack::{NearTopState, ParkedFingerprint, parked_readiness};
use super::machines::{History, HistoryEvent, OpenEvent, Stall};
use super::{DeliveredOutcome, Pages, is_timed_history};
use crate::tick::ParkedReadiness;

/// Small safety margin (2 ms) before an armed `cold_pack` deadline so frame-clock vs monotonic
/// `Instant` rounding never delays a due compression tick.
const COLD_PACK_CLOCK_SLACK_SECS: f64 = 0.002;

/// Untracked snapshot matching `cold_pack::Fingerprint` plus `pages` cell version so idle
/// `poll_pages` frames skip `poll_cold_pack` and `Instant::now()` while settled or cooling down.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ColdPackStamp {
    route_ver: u64,
    ends_ver: u64,
    running_ver: u64,
    starts_ver: u64,
    sessions_ver: (u64, u64),
    find_ver: u64,
    fork_ver: u64,
    jump_ver: u64,
    rewind_ver: u64,
    transcripts_len: usize,
    unpack_seq: u64,
    turn_or_tool_settled_seq: u64,
    active_server_ver: u64,
    pages_ver: u64,
}

impl ColdPackStamp {
    #[inline]
    fn capture(s: &crate::App, pages_ver: u64) -> Self {
        let slots = &s.kernel.slots;
        Self {
            route_ver: Tracked::version(&s.route),
            ends_ver: Tracked::version(&s.timeline_fx.ends),
            running_ver: Tracked::version(&s.running),
            starts_ver: Tracked::version(&s.queue.starts),
            sessions_ver: crate::session_cost::sessions_structural_version(s),
            find_ver: slots
                .try_tracked(&crate::find::FIND)
                .map_or(0, Tracked::version),
            fork_ver: slots
                .try_tracked(&crate::fork::FORK)
                .map_or(0, Tracked::version),
            jump_ver: slots
                .try_tracked(&crate::message_nav::JUMP)
                .map_or(0, Tracked::version),
            rewind_ver: slots
                .try_tracked(&crate::rewind::REWIND)
                .map_or(0, Tracked::version),
            transcripts_len: Tracked::untracked(&s.transcripts).len(),
            unpack_seq: s.transcript_edits.unpack_seq(),
            turn_or_tool_settled_seq: s.transcript_edits.turn_or_tool_settled_seq(),
            active_server_ver: s.checkout.version(),
            pages_ver,
        }
    }

    #[inline]
    fn parked(self) -> ParkedFingerprint {
        ParkedFingerprint {
            active_server_ver: self.active_server_ver,
            running_ver: self.running_ver,
            sessions_ver: self.sessions_ver,
            transcripts_len: self.transcripts_len,
            unpack_seq: self.unpack_seq,
            turn_or_tool_settled_seq: self.turn_or_tool_settled_seq,
        }
    }
}

impl super::State {
    /// Lightweight `(cell_id, version)` stamp of active `near_top` flips (zero `RefCell` borrow).
    #[inline]
    pub(crate) fn near_top_version(&self) -> (u64, u64) {
        (
            Tracked::id(self.near_top_track.as_ref()),
            Tracked::version(self.near_top_track.as_ref()),
        )
    }
}

/// Explicit probe state machine mirroring `cold_pack::Driver` readiness across idle `poll_pages`
/// frames so cooled-down (`Armed`) and `Settled` frames avoid repeated `Instant::now()` calls,
/// 14-field `ColdPackStamp::capture`, and `cold_pack.borrow()` when the tracked epoch holds.
#[derive(Clone, Copy, Default)]
pub(super) enum ColdPackProbe {
    #[default]
    Unknown,
    Settled {
        stamp: ColdPackStamp,
        anchor: Instant,
        certified_tracked_epoch: Option<((u64, u64), u64)>,
    },
    Armed {
        stamp: ColdPackStamp,
        due_clock: f64,
        certified_tracked_epoch: Option<((u64, u64), u64)>,
    },
}

enum ColdPackProbeEvent {
    Observed {
        stamp: ColdPackStamp,
        now_inst: Instant,
        now_clock: f64,
        readiness: ParkedReadiness,
        certified_tracked_epoch: Option<((u64, u64), u64)>,
    },
}

fn step_cold_pack_probe(state: &mut ColdPackProbe, event: ColdPackProbeEvent) {
    let ColdPackProbeEvent::Observed {
        stamp,
        now_inst,
        now_clock,
        readiness,
        certified_tracked_epoch,
    } = event;
    *state = match readiness {
        ParkedReadiness::Idle => ColdPackProbe::Settled {
            stamp,
            anchor: now_inst,
            certified_tracked_epoch,
        },
        ParkedReadiness::DueAt(due) => ColdPackProbe::Armed {
            stamp,
            due_clock: now_clock + due.saturating_duration_since(now_inst).as_secs_f64(),
            certified_tracked_epoch,
        },
        ParkedReadiness::ReadyNow => ColdPackProbe::Unknown,
    };
}

impl crate::App {
    /// True when neither a top scroll nor a short pinned page can request history.
    #[inline]
    fn near_top_idle_far(&self) -> bool {
        let crate::Route::Session { id, .. } = Tracked::untracked(&self.route) else {
            return true;
        };
        let pages = Tracked::untracked(&self.pages);
        let near = pages.near_top.borrow();
        if near.wants_poll(id) { return false; }
        let ends = Tracked::untracked(&self.timeline_fx.ends);
        if ends.at_end(id) || ends.due(id) {
            return !self.needs_history_fill(id, false);
        }
        !matches!(&*near, NearTopState::AtBottomNear(s) if s == id)
            && !ends.recall.scroll_offset(id).is_some_and(|y| y < session_view::timeline::NEAR_TOP_PT)
    }

    /// True when `cold_pack` is known to have no due poll for the current untracked stamp with
    /// zero `Instant::now()` syscalls.
    #[inline]
    fn cold_pack_idle_fast(&self, pages_ver: u64) -> bool {
        if crate::launch::trace::held().is_some() {
            return false;
        }
        let pages = Tracked::untracked(&self.pages);
        let cur_epoch = (rune::tracked::current_mutation_epoch(), self.checkout.version());
        match pages.cold_pack_probe.get() {
            ColdPackProbe::Unknown => false,
            ColdPackProbe::Armed { stamp, due_clock, certified_tracked_epoch } => {
                if *self.clock + COLD_PACK_CLOCK_SLACK_SECS >= due_clock {
                    return false;
                }
                if certified_tracked_epoch == Some(cur_epoch) {
                    return true;
                }
                let ok = matches!(Tracked::untracked(&self.source), crate::Source::Live { .. })
                    && stamp == ColdPackStamp::capture(self, pages_ver);
                if ok {
                    pages.cold_pack_probe.set(ColdPackProbe::Armed {
                        stamp,
                        due_clock,
                        certified_tracked_epoch: Some(cur_epoch),
                    });
                }
                ok
            }
            ColdPackProbe::Settled { stamp, anchor, certified_tracked_epoch } => {
                if certified_tracked_epoch == Some(cur_epoch) {
                    return true;
                }
                let cur = ColdPackStamp::capture(self, pages_ver);
                if stamp != cur {
                    return false;
                }
                let cold_pack = pages.cold_pack.borrow();
                let parked = cur.parked();
                if !matches!(parked_readiness(&cold_pack, parked, anchor), ParkedReadiness::Idle) {
                    return false;
                }
                if !cold_pack.is_compressing() {
                    pages.cold_pack_probe.set(ColdPackProbe::Settled {
                        stamp,
                        anchor,
                        certified_tracked_epoch: Some(cur_epoch),
                    });
                }
                true
            }
        }
    }

    /// O(1) non-destructive check for delivered page-pool results.
    #[inline]
    pub(crate) fn has_pending_page_results(&self) -> bool {
        Tracked::untracked(&self.pages)
            .pool
            .as_ref()
            .is_some_and(Pages::has_pending_results)
    }

    /// Earliest clock deadline before [`Self::poll_pages`] can have work (assuming `tracked_epoch`
    /// and `checkout.version()` stay unchanged), or `None` when not idle/certified.
    pub(crate) fn pages_fast_exit_due(&self, now: f64) -> Option<f64> {
        if crate::launch::trace::held().is_some() {
            return None;
        }
        let pages_ver = Tracked::version(&self.pages);
        let pages = Tracked::untracked(&self.pages);
        let sync_key = (
            Tracked::version(&self.route),
            Tracked::version(&self.tabs),
            self.checkout.version(),
            pages_ver,
        );
        if pages.sync_stamp.get() != Some(sync_key)
            || pages.pool.as_ref().is_some_and(Pages::has_pending_results)
            || Tracked::untracked(&self.opening).is_some()
            || pages.has_timed()
            || pages.stall != Stall::Quiet
            || pages.pool.as_ref().is_some_and(Pages::is_stalled)
        {
            return None;
        }
        let active_srv = crate::servers::runtime::active(self);
        let launch = Tracked::untracked(&self.launch);
        let shown_idle = matches!(launch.page_tab, crate::launch::saved::page_tab::PageTab::Unsaid)
            && launch.shown_read.is_none()
            && match Tracked::untracked(&self.route) {
                crate::Route::Session { id, server } if server == active_srv => {
                    Tracked::untracked(&self.transcripts).contains_key(id)
                }
                _ => true,
            };
        if !shown_idle || !self.near_top_idle_far() {
            return None;
        }
        let cur_epoch = (rune::tracked::current_mutation_epoch(), self.checkout.version());
        match pages.cold_pack_probe.get() {
            ColdPackProbe::Settled { certified_tracked_epoch, .. }
                if certified_tracked_epoch == Some(cur_epoch) =>
            {
                Some(f64::INFINITY)
            }
            ColdPackProbe::Armed { due_clock, certified_tracked_epoch, .. }
                if certified_tracked_epoch == Some(cur_epoch) =>
            {
                let due = due_clock - COLD_PACK_CLOCK_SLACK_SECS;
                (due.is_finite() && due > now + 1e-4).then_some(due)
            }
            _ => None,
        }
    }

    /// Copies a delivered transcript page's user messages into that session's ↑ history window.
    fn note_history_messages(&mut self, session: &str, messages: &[Message]) -> bool {
        let texts = history_texts_from(messages);
        if texts.is_empty() {
            return false;
        }
        self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).note_server_messages(Some(session), &texts, false)
    }

    pub fn poll_pages(&mut self, tx: &mut rune::Tx) -> bool {
        let route_ver = Tracked::version(&self.route);
        let tabs_ver = Tracked::version(&self.tabs);
        let checkout_ver = self.checkout.version();
        let pages_ver = Tracked::version(&self.pages);
        let active_srv = crate::servers::runtime::active(self);

        let sync_key = (route_ver, tabs_ver, checkout_ver, pages_ver);
        let pages = Tracked::untracked(&self.pages);
        if pages.sync_stamp.get() != Some(sync_key) {
            let active_route = match Tracked::untracked(&self.route) {
                crate::Route::Session { id, server } if server == active_srv => Some(id.as_str()),
                _ => None,
            };
            pages.set_active(active_route);
            pages.sync_protected_tabs(tabs_ver, active_srv, Tracked::untracked(&self.tabs));
            pages.sync_stamp.set(Some(sync_key));
        }

        let pool_pending = pages.pool.as_ref().is_some_and(Pages::has_pending_results);
        let opening_active = Tracked::untracked(&self.opening).is_some();
        let has_timed = pages.has_timed();
        let stalled =
            pages.stall != Stall::Quiet || pages.pool.as_ref().is_some_and(Pages::is_stalled);

        // O(1) idle fast exit: no delivered pages, no opening/stalled/timed state, shown session
        // already settled, no history request is due, and `cold_pack` has no due poll.
        if !pool_pending && !opening_active && !has_timed && !stalled {
            let launch = Tracked::untracked(&self.launch);
            let shown_idle = matches!(
                launch.page_tab,
                crate::launch::saved::page_tab::PageTab::Unsaid
            ) && launch.shown_read.is_none()
                && match Tracked::untracked(&self.route) {
                    crate::Route::Session { id, server } if server == active_srv => {
                        Tracked::untracked(&self.transcripts).contains_key(id)
                    }
                    _ => true,
                };
            if shown_idle && self.near_top_idle_far() && self.cold_pack_idle_fast(pages_ver) {
                return false;
            }
        }

        let mut changed = false;
        let bounded = !crate::headless() || crate::harness_writes();
        let (mut started, mut cached_epoch, mut shown, mut seen) = (None, None, 0usize, 0usize);
        if pool_pending {
            loop {
                // Cap adoption to 1 page per frame and wake immediately so multi-page landings slice cleanly.
                if bounded
                    && (shown >= 1
                        || seen >= 32
                        || (seen > 0
                            && started
                                .is_some_and(|s: Instant| s.elapsed() >= Duration::from_millis(3))))
                {
                    tx.wake_after(Duration::ZERO);
                    break;
                }
                let Some(((epoch, outcome), _flight)) =
                    self.pages.pool.as_ref().and_then(Pages::try_recv_delivered)
                else {
                    break;
                };
                let current_epoch = *cached_epoch
                    .get_or_insert_with(|| self.pages.pool.as_ref().map_or(0, Pages::epoch));
                if bounded && started.is_none() {
                    started = Some(Instant::now());
                }
                seen += 1;
                if epoch != current_epoch {
                    changed |= self.discard_obsolete_delivered(outcome, tx);
                    continue;
                }
                match outcome {
                    DeliveredOutcome::Ready { slot_id, key, explicit_open, .. } => {
                        // A late speculative response cannot rewind a transcript reconciled by an
                        // explicit read while the speculative lane was still in flight.
                        if !explicit_open && self.pages.sync.live(&key.id) {
                            if let Some(pool) = &self.pages.pool {
                                pool.settle_unadopted_delivery(slot_id);
                            }
                            continue;
                        }
                        let Some(delivery) = self
                            .pages
                            .pool
                            .as_ref()
                            .and_then(|pool| pool.take_delivery(slot_id))
                        else {
                            continue;
                        };
                        let (owned, loaded_at) = (delivery.entry, delivery.loaded_at);
                        // A prefetched page warms the cache. Resident transcripts also receive it
                        // below, so a later tab visit can reuse it without reading again.
                        changed |= self.judge_sends_by_page(&owned.page.key.id, owned.messages());
                        self.check_sends();
                        changed |= self.note_history_messages(&owned.page.key.id, owned.messages());
                        let want_adopt = self.route == crate::Route::here(owned.page.key.id.clone())
                            || self.opening.as_ref().is_some_and(|o| o.id == owned.page.key.id)
                            || crate::plugin_host::native::thread::contains(self, &owned.page.key.id)
                            || self.transcripts.contains_key(&owned.page.key.id)
                            || crate::reconnect::is_refreshing(self, &owned.page.key.id);
                        if want_adopt {
                            self.land_polled_page(owned, tx);
                            shown += 1;
                            changed = true;
                        } else {
                            if !owned.page.history
                                && self.page_key(&owned.page.key.id).updated <= owned.page.key.updated
                            {
                                changed |= crate::subagents::marks::note_messages(
                                    self,
                                    &owned.page.key.id,
                                    owned.messages(),
                                );
                            }
                            if let Some(pool) = &self.pages.pool {
                                pool.cache_delivered(owned, loaded_at);
                            }
                        }
                    }
                    DeliveredOutcome::Direct(owned) => {
                        if !owned.page.explicit_open && self.pages.sync.live(&owned.page.key.id) {
                            opencode_ui::drop_off_ui(owned);
                            continue;
                        }
                        changed |= self.judge_sends_by_page(&owned.page.key.id, owned.messages());
                        self.check_sends();
                        changed |= self.note_history_messages(&owned.page.key.id, owned.messages());
                        let want_adopt = self.route == crate::Route::here(owned.page.key.id.clone())
                            || self.opening.as_ref().is_some_and(|o| o.id == owned.page.key.id)
                            || crate::plugin_host::native::thread::contains(self, &owned.page.key.id)
                            || self.transcripts.contains_key(&owned.page.key.id)
                            || crate::reconnect::is_refreshing(self, &owned.page.key.id);
                        if want_adopt {
                            self.land_polled_page(owned, tx);
                            shown += 1;
                            changed = true;
                        } else {
                            if !owned.page.history
                                && self.page_key(&owned.page.key.id).updated <= owned.page.key.updated
                            {
                                changed |= crate::subagents::marks::note_messages(
                                    self,
                                    &owned.page.key.id,
                                    owned.messages(),
                                );
                            }
                            opencode_ui::drop_off_ui(owned);
                        }
                    }
                    DeliveredOutcome::Err((key, bridge::ReadOf::Newest, _, error)) => {
                        if let Some(pool) = &self.pages.pool {
                            pool.evict_ready(&key.id);
                        }
                        let is_opening = self.opening.as_ref().is_some_and(|o| o.id == key.id);
                        let is_routed = self.route == crate::Route::here(key.id.clone());
                        let active_srv = error
                            .is_session_not_found()
                            .then(|| crate::servers::runtime::active(self).clone());
                        let owns_tab = active_srv.as_ref().is_some_and(|srv| {
                            Tracked::untracked(&self.tabs)
                                .iter()
                                .any(|t| !t.is_draft() && t.server == *srv && t.id == key.id)
                        });
                        if owns_tab
                            || (error.status() == Some(404)
                                && (is_opening
                                    || is_routed
                                    || self
                                        .services
                                        .session_states
                                        .get(crate::servers::runtime::active(self).as_str(), &key.id)
                                        .is_some()))
                        {
                            if is_opening {
                                *self.opening = None;
                            }
                            let starts = Tracked::untracked(&self.queue.starts);
                            if starts.has(&key.id) || starts.has_rollback(&key.id) {
                                changed |= is_opening;
                            } else if let Some(srv) = active_srv
                                && owns_tab
                            {
                                changed |= self.prune_deleted_session_tabs(&srv, std::slice::from_ref(&key.id), tx) || is_opening;
                            } else {
                                changed |= crate::session_state::missing(self, &key.id, tx);
                            }
                        } else if is_opening {
                            *self.diag.status = error.to_string();
                            // What the timeline's loading row says: why, from the typed error (`crate::errors`).
                            let server = crate::servers::runtime::label(
                                crate::servers::runtime::active(self),
                            );
                            let why = crate::errors::UserError::from_wire(
                                "Couldn't load this session",
                                &server,
                                &error,
                            )
                            .description()
                            .replace('\n', " ");
                            if let Some(o) = &mut *self.opening {
                                o.step(match error.kind {
                                    opencode_kit::wire_error::WireKind::PartialOutput {
                                        head,
                                        ..
                                    } => OpenEvent::Partial(why, head),
                                    _ => OpenEvent::Failed(why),
                                });
                            }
                            changed = true;
                        } else if is_routed {
                            self.pages.remove_bridge(&key.id);
                            // A busy server is waited out; only silence that lasts is told (below).
                            if error.transient() {
                                eprintln!("opencode-rune: session read failed: {error}");
                            } else {
                                crate::status_toast::failed_wire(
                                    self,
                                    "Couldn't load this session",
                                    &error,
                                );
                                changed = true;
                            }
                        }
                    }
                    DeliveredOutcome::Err((key, bridge::ReadOf::Before(cursor), _, error)) => {
                        changed |= self.before_page_failed(key, cursor, error, tx)
                    }
                    DeliveredOutcome::Err(_) => {}
                }
            }
        }
        // Run after draining `pool.results` so a ready page in the channel unwraps uniquely instead of cloning.
        // Skip while `PendingRouteSideEffects::Armed` defers boot-preview hydration and `open_page`.
        let deferring_shown = matches!(
            Tracked::untracked(&self.route),
            crate::Route::Session { server, id }
                if crate::session::meta::open::is_page_load_deferred(self, server, id)
        );
        if !deferring_shown && (!bounded || shown == 0) {
            changed |= self.read_shown_session(tx);
        }
        changed |= self.poll_open(tx);
        changed |= self.tell_stall();
        // Each timed history (the first page's wait, a slow or stuck older page).
        if Tracked::untracked(&self.pages).has_timed() {
            let server = Tracked::untracked(&self.pages).server().to_owned();
            let timed = Tracked::untracked(&self.pages).histories.timed(&server);
            Tracked::untracked(&self.pages).has_timed.set(false);
            let mut any_timed = false;
            for id in timed {
                let routed = *Tracked::untracked(&self.route) == crate::Route::here(id.clone());
                let expanding = matches!(
                    Tracked::untracked(&self.pages).histories.get(&server, &id),
                    Some(History::Expanding { .. })
                );
                if routed || !expanding {
                    changed |= self.step_history(
                        &id,
                        HistoryEvent::Tick {
                            now: Instant::now(),
                        },
                        tx,
                    );
                    any_timed |= is_timed_history(
                        Tracked::untracked(&self.pages).histories.get(&server, &id),
                    );
                } else {
                    any_timed = true;
                }
            }
            if any_timed {
                Tracked::untracked(&self.pages).has_timed.set(true);
            }
        }
        let older_changed = self.load_older(tx, shown > 0);
        let pack_changed = self.poll_cold_pack(tx);
        let next_probe = if !pack_changed
            && Tracked::untracked(&self.opening).is_none()
            && crate::launch::trace::held().is_none()
        {
            let pages_ver_after = Tracked::version(&self.pages);
            let stamp = ColdPackStamp::capture(self, pages_ver_after);
            let now_inst = Instant::now();
            let parked = stamp.parked();
            let cold_pack = Tracked::untracked(&self.pages).cold_pack.borrow();
            let readiness = parked_readiness(&cold_pack, parked, now_inst);
            let cur_epoch = (rune::tracked::current_mutation_epoch(), self.checkout.version());
            let certified_tracked_epoch = match readiness {
                ParkedReadiness::Idle => (!cold_pack.is_compressing()).then_some(cur_epoch),
                ParkedReadiness::DueAt(_) => {
                    matches!(Tracked::untracked(&self.source), crate::Source::Live { .. })
                        .then_some(cur_epoch)
                }
                ParkedReadiness::ReadyNow => None,
            };
            drop(cold_pack);
            let mut probe = ColdPackProbe::Unknown;
            step_cold_pack_probe(
                &mut probe,
                ColdPackProbeEvent::Observed {
                    stamp,
                    now_inst,
                    now_clock: *self.clock,
                    readiness,
                    certified_tracked_epoch,
                },
            );
            probe
        } else {
            ColdPackProbe::Unknown
        };
        Tracked::untracked(&self.pages)
            .cold_pack_probe
            .set(next_probe);
        changed | older_changed | pack_changed
    }
}

/// The user messages' text of a delivered page, oldest first, blanks skipped, raw text kept.
fn history_texts_from(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::User { text, .. } => {
                let cow = text.as_cow();
                (!cow.trim().is_empty()).then(|| cow.into_owned())
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use opencode_kit::model::{Message, ProseText};

    use super::history_texts_from;

    #[test]
    fn history_texts_take_user_messages_oldest_first_and_skip_blanks() {
        let messages = vec![
            Message::User { id: "m1".to_owned(), text: ProseText::live("first".to_owned()) },
            Message::User { id: "m2".to_owned(), text: ProseText::live("   ".to_owned()) },
            Message::User { id: "m3".to_owned(), text: ProseText::live("third".to_owned()) },
        ];
        assert_eq!(history_texts_from(&messages), vec!["first".to_owned(), "third".to_owned()]);
        assert!(history_texts_from(&[]).is_empty());
    }
}
