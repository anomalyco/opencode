//! The watched session's per-frame Adaptive Drip pass: skips unchanged frames, then steps the
//! pending parts in place or rediscovers them from the transcript.

use rune::Tx;

use super::drip::{Drip, DripEvent, DripPhase, DripRole, MAX_ARMED_SPAN, drip_step};
use super::wake::{EARLY_WAKE_GUARD, WakeEvent, WakeState, apply_wake};
use super::{Hold, Poll, PollOutcome, drip_mut, set_watching};
use crate::TimelineHost;

/// Fast-path skip decision when the watched session's transcript version is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollSkip {
    None,
    Armed,
    Steady,
}

pub(super) fn poll_watched<S: TimelineHost>(s: &S, sid: &str, now: f64, tx: &mut Tx) -> PollOutcome {
    let stopped = s.is_session_stopped(sid);
    let live = !stopped && s.is_session_live(sid);
    let instant = s.reduced_motion();
    let coalesce = !instant && s.software_decorative_reduced();
    let version = s.transcript_version(sid);
    let hold = s.line_hold();
    let (prior_len, prior, skip) = {
        let poll_ref = hold.poll.borrow();
        let prior_len = match &*poll_ref {
            Poll::Watching { session, len, .. } if session == sid => Some(*len),
            _ => None,
        };
        let prior = match &*poll_ref {
            Poll::Watching { session, version: Some(v), live: l, instant: i, coalesce: c, len }
                if session == sid && *l == live && *i == instant && *c == coalesce =>
            {
                Some((*v, *len))
            }
            _ => None,
        };
        let same_version = prior.is_some_and(|(v, _)| Some(v) == version);
        let skip = if same_version {
            // An armed wake guarantees the next visible word boundary or hold release is at `due`,
            // while matching `(session, version, live, instant)` ensures no transcript or control
            // state changed since `due` was computed.
            if matches!(hold.wake.get(), WakeState::Armed { due, .. } if now + EARLY_WAKE_GUARD < due && due - now <= MAX_ARMED_SPAN) {
                PollSkip::Armed
            } else if hold.pending.borrow().is_empty() {
                PollSkip::Steady
            } else {
                PollSkip::None
            }
        } else {
            PollSkip::None
        };
        (prior_len, prior, skip)
    };
    match skip {
        PollSkip::Armed => return PollOutcome::default(),
        PollSkip::Steady => {
            apply_wake(&hold.wake, WakeEvent::Disarm, tx);
            return PollOutcome::default();
        }
        PollSkip::None => {}
    }
    let retired = if prior_len.is_none() {
        hold.retire_drips()
    } else {
        false
    };
    let turn_boundary = |m: &opencode_kit::model::Message| {
        matches!(m, opencode_kit::model::Message::User { .. })
            || matches!(m, opencode_kit::model::Message::Notice(n) if n.kind == opencode_kit::model::NoticeKind::Idle)
    };
    if !live && hold.is_empty() && (!stopped || prior_len.is_none() || instant) {
        apply_wake(&hold.wake, WakeEvent::Disarm, tx);
        let same_poll = |len: usize, p: &Poll| {
            matches!(p, Poll::Watching { session, version: v, live: l, instant: i, coalesce: c, len: n }
                if session == sid && *v == version && *l == live && *i == instant && *c == coalesce && *n == len)
        };
        if let Some(len) = s.with_transcript(sid, |t| t.messages.len()) {
            if !same_poll(len, &hold.poll.borrow()) || !hold.pending.borrow().is_empty() {
                let mut seen = hold.seen.borrow_mut();
                let mut seen_order = hold.seen_order.borrow_mut();
                s.with_transcript(sid, |t| {
                    for m in t.messages.iter().rev().take_while(|m| !turn_boundary(m)) {
                        let opencode_kit::model::Message::Assistant(a) = m else { continue };
                        for (pi, p) in a.parts.iter().enumerate() {
                            if let opencode_kit::model::Part::Text { text } = p
                                && !text.is_blank()
                            {
                                Hold::mark_seen(&mut seen, &mut seen_order, sid, &a.id, pi);
                            }
                        }
                    }
                });
                set_watching(&mut hold.poll.borrow_mut(), sid, version, live, instant, coalesce, len);
                hold.pending.borrow_mut().clear();
            }
        } else {
            *hold.poll.borrow_mut() = Poll::Unwatched;
            hold.pending.borrow_mut().clear();
        }
        return PollOutcome { retired, tail_stepped: false };
    }
    let from = prior.map_or(0, |(v, _)| {
        if Some(v) == version { usize::MAX } else { s.transcript_changed_from(sid, v).unwrap_or(0) }
    });
    let step_dt = drip_step(s.display_hz());
    let fade = f64::from(crate::experiments::stream_edge_for(s.knobs(), coalesce).word_fade);
    let mut next = f64::INFINITY;
    let mut checked = None;
    let mut tail_stepped = false;
    s.with_transcript(sid, |t| {
        // Sub-delta fast path: when transcript version, message count, live, and instant are all
        // unchanged, turn structure and cached `DripRole` are invariant. Step only the 1–2
        // `(mi, pi)` entries already in `hold.pending` in place with zero allocations.
        if let Some((v, prev_len)) = prior
            && Some(v) == version
            && t.messages.len() == prev_len
        {
            let mut pending = hold.pending.borrow_mut();
            let mut drip = hold.drip.borrow_mut();
            let mut seen = hold.seen.borrow_mut();
            let mut seen_order = hold.seen_order.borrow_mut();
            let mut keep_len = 0usize;
            let mut any_done = false;
            let remove_sess = if let Some(sess_map) = drip.get_mut(sid) {
                for idx in 0..pending.len() {
                    let (mi, pi) = pending[idx];
                    let Some(opencode_kit::model::Message::Assistant(a)) = t.messages.get(mi) else { continue };
                    let Some(opencode_kit::model::Part::Text { text }) = a.parts.get(pi) else { continue };
                    let remove_msg = if let Some(msg_map) = sess_map.get_mut(&a.id) {
                        let Some(d) = msg_map.get_mut(&pi) else { continue };
                        let was_draining = d.draining();
                        let text_cow = text.as_cow();
                        let effects = d.advance(DripEvent {
                            text: &text_cow,
                            live: d.role.is_live(),
                            superseded: d.role.is_superseded(),
                            instant,
                            coalesce,
                            now,
                            step_dt,
                        }, fade, stopped && a.completed.is_none() && !a.has_error());
                        tail_stepped |= effects.shown_changed || (d.draining() != was_draining);
                        if let Some(w) = effects.next_wake {
                            next = next.min(w);
                            pending[keep_len] = (mi, pi);
                            keep_len += 1;
                        }
                        if d.shown >= d.last_len && d.last_len > 0 {
                            Hold::mark_seen(&mut seen, &mut seen_order, sid, &a.id, pi);
                        }
                        if matches!(d.phase, DripPhase::Done) {
                            msg_map.remove(&pi);
                            tail_stepped = true;
                            msg_map.is_empty()
                        } else {
                            false
                        }
                    } else {
                        continue;
                    };
                    if remove_msg {
                        sess_map.remove(&a.id);
                        any_done = true;
                    }
                }
                any_done && sess_map.is_empty()
            } else {
                false
            };
            if remove_sess {
                drip.remove(sid);
            }
            pending.truncate(keep_len);
            checked = Some(t.messages.len());
            return;
        }
        let from = if prior.is_none_or(|(_, len)| t.messages.len() < len)
            || t.messages.iter().skip(from).any(|m| matches!(m, opencode_kit::model::Message::User { .. }))
        { 0 } else { from };
        let mut pending = hold.pending.borrow_mut();
        if from == 0 { pending.clear(); }
        let mut drip = hold.drip.borrow_mut();
        // Keep already-active drips in the current turn alive across an appended `Idle` notice or
        // `live` flip so buffered text drains smoothly over 90 ms instead of snapping at turn end.
        let part_has_content = |p: &opencode_kit::model::Part| match p {
            opencode_kit::model::Part::Tool(_) => true,
            opencode_kit::model::Part::Text { text } => !text.is_blank(),
            opencode_kit::model::Part::Reasoning { text, .. } => !text.is_blank(),
        };
        // A new user row can seal the previous turn before its last boundary.
        // Keep just that owner's pending work across the user barrier.
        let mut turn_start = 0;
        if let Some(messages) = drip.get(sid) {
            for parts in messages.values() {
                pending.extend(parts.iter().filter(|(_, d)| d.role == DripRole::Interrupted).map(|(&pi, d)| (d.message, pi)));
            }
        }
        let mut last_idle = None;
        let mut last_content_mi = None;
        let sess_has_drip = drip.get(sid).is_some_and(|m| !m.is_empty());
        for (mi, m) in t.messages.iter().enumerate().rev() {
            match m {
                opencode_kit::model::Message::User { .. } => { turn_start = mi + 1; break; }
                opencode_kit::model::Message::Notice(n) if n.kind == opencode_kit::model::NoticeKind::Idle => {
                    if last_idle.is_none() {
                        last_idle = Some(mi);
                        if !sess_has_drip {
                            break;
                        }
                    }
                }
                opencode_kit::model::Message::Assistant(a) => {
                    if last_content_mi.is_none() && a.parts.iter().any(part_has_content) {
                        last_content_mi = Some(mi);
                    }
                    if sess_has_drip && let Some(parts) = drip.get(sid).and_then(|sm| sm.get(&a.id)) {
                        pending.extend(parts.keys().copied().map(|pi| (mi, pi)));
                    }
                }
                _ => {}
            }
        }
        // Only edited/new messages need discovery. Stop at any user prompt or `Idle` notice so a
        // previous run's reply is never re-dripped while a follow-up prompt sits in `inboxes`.
        for (mi, m) in t.messages.iter().enumerate().skip(from).rev().take_while(|(_, m)| !turn_boundary(m)) {
            let opencode_kit::model::Message::Assistant(a) = m else { continue };
            pending.extend(a.parts.iter().enumerate().filter_map(|(pi, p)| matches!(p, opencode_kit::model::Part::Text { .. }).then_some((mi, pi))));
        }
        pending.sort_unstable();
        pending.dedup();
        let mut seen = hold.seen.borrow_mut();
        let mut seen_order = hold.seen_order.borrow_mut();
        let mut keep_len = 0usize;
        let mut live_keys = hold.live_keys_scratch.borrow_mut();
        live_keys.clear();
        for idx in 0..pending.len() {
            let (mi, i) = pending[idx];
            let Some(opencode_kit::model::Message::Assistant(a)) = t.messages.get(mi) else { continue };
            let Some(opencode_kit::model::Part::Text { text }) = a.parts.get(i) else { continue };
            if text.is_blank() {
                if let Some(d) = drip_mut(&mut drip, sid, &a.id, i) && d.last_len > 0 {
                    Hold::unmark_seen(&mut seen, sid, &a.id, i);
                    let _ = d.step(DripEvent { text: "", live: false, superseded: false, instant: true, coalesce: false, now, step_dt });
                    tail_stepped = true;
                }
                continue;
            }
            let aborted = crate::run_state::aborted(&t.messages[mi]);
            let interrupted = if mi < turn_start {
                aborted || drip_mut(&mut drip, sid, &a.id, i).is_some_and(|d| d.role == DripRole::Interrupted)
            } else { stopped || aborted };
            let superseded = !interrupted && (a.parts[i + 1..].iter().any(part_has_content) || last_content_mi.is_some_and(|last_mi| mi < last_mi));
            let existing = drip.get(sid).and_then(|sm| sm.get(&a.id)).is_some_and(|p| p.contains_key(&i));
            let part_live = live && !interrupted && !superseded && a.completed.is_none() && last_idle.is_none_or(|idle_mi| mi > idle_mi);
            let arrived = interrupted && !instant && prior_len.is_some() && last_content_mi == Some(mi)
                && !a.parts[i + 1..].iter().any(part_has_content) && !Hold::has_seen(&seen, sid, &a.id, i);
            if !part_live && !existing && !arrived {
                Hold::mark_seen(&mut seen, &mut seen_order, sid, &a.id, i);
                continue;
            }
            let text_cow = text.as_cow();
            let (d, created_behind) = if let Some(d) = drip_mut(&mut drip, sid, &a.id, i) {
                (d, false)
            } else {
                // Entering a session, completed assistant steps, and non-trailing parts start
                // at full length so only bytes arriving while viewing this session animate.
                let already_seen = prior_len.is_none() || a.completed.is_some() || superseded || Hold::has_seen(&seen, sid, &a.id, i);
                let sess_map = match drip.get_mut(sid) { Some(m) => m, None => drip.entry(sid.to_owned()).or_default() };
                let msg_map = match sess_map.get_mut(&a.id) { Some(m) => m, None => sess_map.entry(a.id.clone()).or_default() };
                let d = msg_map.entry(i).or_insert_with(|| Drip::new(&text_cow, part_live || arrived, already_seen && !arrived, instant, coalesce, now));
                let behind = d.shown < text.len();
                (d, behind)
            };
            let was_draining = d.draining();
            d.message = mi;
            d.role = if interrupted { DripRole::Interrupted } else { DripRole::from_flags(part_live, superseded) };
            let open = stopped && mi >= turn_start && a.completed.is_none() && !a.has_error();
            let effects = d.advance(DripEvent { text: &text_cow, live: part_live, superseded, instant, coalesce, now, step_dt }, fade, open);
            tail_stepped |= created_behind || effects.shown_changed || (d.draining() != was_draining);
            if let Some(w) = effects.next_wake {
                next = next.min(w);
                pending[keep_len] = (mi, i);
                keep_len += 1;
            }
            if d.shown >= d.last_len && d.last_len > 0 {
                Hold::mark_seen(&mut seen, &mut seen_order, sid, &a.id, i);
            }
            live_keys.push((mi, i));
        }
        pending.truncate(keep_len);
        drip.retain(|session, messages| {
            messages.retain(|msg_id, parts| {
                let before = parts.len();
                parts.retain(|&part, d| {
                    session == sid
                        && !matches!(d.phase, DripPhase::Done)
                        && t.messages.get(d.message).is_some_and(|m| m.id() == msg_id.as_str())
                        && (d.message < from || live_keys.binary_search(&(d.message, part)).is_ok())
                });
                let removed = parts.len() != before;
                if session == sid && prior_len.is_some() {
                    tail_stepped |= removed;
                }
                !parts.is_empty()
            });
            !messages.is_empty()
        });
        live_keys.clear();
        if live_keys.capacity() > 64 { live_keys.shrink_to(64); }
        checked = Some(t.messages.len());
    });
    let mut poll = hold.poll.borrow_mut();
    match checked {
        Some(len) => set_watching(&mut poll, sid, version, live, instant, coalesce, len),
        None => {
            *poll = Poll::Unwatched;
            hold.pending.borrow_mut().clear();
        }
    }
    let wake_event = if next.is_finite() {
        WakeEvent::Arm { now, wait: next.max(0.0) }
    } else {
        WakeEvent::Disarm
    };
    apply_wake(&hold.wake, wake_event, tx);
    PollOutcome { retired, tail_stepped }
}
