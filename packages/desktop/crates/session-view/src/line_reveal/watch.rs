//! The watched session's per-frame Adaptive Drip pass: skips unchanged frames, then steps the
//! pending parts in place or rediscovers them from the transcript.

use std::borrow::Cow;

use opencode_kit::model::{Message, NoticeKind, Part, ProseText, ReasoningText, Transcript};
use rune::Tx;

use super::drip::{Drip, DripEvent, DripPhase, DripRole, MAX_ARMED_SPAN, Origin, drip_step};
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

struct PollCheck {
    prior_len: Option<usize>,
    prior: Option<(u64, usize)>,
    skip: PollSkip,
}

#[derive(Clone, Copy)]
enum WatchPart<'a> {
    Text(&'a ProseText),
    Reasoning { text: &'a ReasoningText, completed: bool },
}

impl<'a> WatchPart<'a> {
    fn from_part(part: &'a Part) -> Option<Self> {
        match part {
            Part::Text { text } => Some(Self::Text(text)),
            Part::Reasoning { text, completed, .. } => Some(Self::Reasoning { text, completed: completed.is_some() }),
            Part::Tool(_) => None,
        }
    }
    fn len(self) -> usize {
        match self { Self::Text(t) => t.len(), Self::Reasoning { text, .. } => text.len() }
    }
    fn is_blank(self) -> bool {
        match self { Self::Text(t) => t.is_blank(), Self::Reasoning { text, .. } => text.is_blank() }
    }
    fn as_cow(self) -> Cow<'a, str> {
        match self { Self::Text(t) => t.as_cow(), Self::Reasoning { text, .. } => text.as_cow() }
    }
    fn is_reasoning(self) -> bool {
        matches!(self, Self::Reasoning { .. })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ThoughtWatch {
    Off,
    Open,
    Shutting,
}

fn trailing_thought_watch(
    t: &Transcript,
    detail: &crate::detail::Detail,
    executing: bool,
    expanded: &crate::disclosure::Disclosures,
    default_open: bool,
) -> ThoughtWatch {
    let default = if default_open { ThoughtWatch::Open } else { ThoughtWatch::Off };
    if expanded.none_touched() {
        return default;
    }
    let (mut first_nonblank, mut first_any) = (None, None);
    crate::working::walk_trailing_thoughts(&t.messages, detail, executing, |msg, ord, body, _| {
        first_any = Some((msg, ord));
        if !body.is_blank() {
            first_nonblank = Some((msg, ord));
        }
        true
    });
    let Some((msg, ord)) = first_nonblank.or(first_any) else { return ThoughtWatch::Off };
    crate::disclosure::with_thought_key(msg, ord, |key| match expanded.get(key) {
        None => default,
        Some(crate::disclosure::Disclosure::Open) => ThoughtWatch::Open,
        Some(crate::disclosure::Disclosure::Shutting { .. }) => ThoughtWatch::Shutting,
        Some(_) => ThoughtWatch::Off,
    })
}

#[inline(never)]
fn check_poll_state(
    hold: &Hold,
    sid: &str,
    version: Option<u64>,
    flags: [bool; 3],
    expanded: (u64, u64),
    thinking: (bool, bool),
    now: f64,
) -> PollCheck {
    let [live, instant, coalesce] = flags;
    let poll_ref = hold.poll.borrow();
    let prior_len = match &*poll_ref {
        Poll::Watching { session, len, .. } if session == sid => Some(*len),
        _ => None,
    };
    let prior = match &*poll_ref {
        Poll::Watching {
            session,
            version: Some(v),
            live: l,
            instant: i,
            coalesce: c,
            expanded: e,
            thinking: th,
            len,
        } if session == sid && *l == live && *i == instant && *c == coalesce && *e == expanded && *th == thinking => Some((*v, *len)),
        _ => None,
    };
    let same_version = prior.is_some_and(|(v, _)| Some(v) == version);
    let skip = if same_version {
        // An armed wake guarantees the next visible word boundary or hold release is at `due`,
        // while matching `(session, version, live, instant)` ensures no transcript or control
        // state changed since `due` was computed.
        if matches!(hold.wake.get(), WakeState::Armed { due, .. } if now + EARLY_WAKE_GUARD < due && due - now <= MAX_ARMED_SPAN)
        {
            PollSkip::Armed
        } else if hold.pending.borrow().is_empty() {
            PollSkip::Steady
        } else {
            PollSkip::None
        }
    } else {
        PollSkip::None
    };
    PollCheck {
        prior_len,
        prior,
        skip,
    }
}

struct TranscriptStepParams<'a> {
    prior_len: Option<usize>,
    prior: Option<(u64, usize)>,
    version: Option<u64>,
    from: usize,
    stopped: bool,
    live: bool,
    instant: bool,
    coalesce: bool,
    executing: bool,
    detail: crate::detail::Detail,
    thinking: (bool, bool),
    expanded: &'a crate::disclosure::Disclosures,
    now: f64,
    step_dt: f64,
    fade: f64,
}

#[inline(never)]
fn step_transcript(
    hold: &Hold,
    sid: &str,
    t: &Transcript,
    p: TranscriptStepParams<'_>,
) -> (usize, f64, bool) {
    let mut next = f64::INFINITY;
    let mut tail_stepped = false;
    // Sub-delta fast path: when transcript version, message count, live, and instant are all
    // unchanged, turn structure and cached `DripRole` are invariant. Step only the 1–2
    // `(mi, pi)` entries already in `hold.pending` in place with zero allocations.
    if let Some((v, prev_len)) = p.prior
        && Some(v) == p.version
        && t.messages.len() == prev_len
    {
        let mut pending = hold.pending.borrow_mut();
        let mut drip = hold.drip.borrow_mut();
        let mut keep_len = 0usize;
        let mut any_done = false;
        let remove_sess = if let Some(sess_map) = drip.get_mut(sid) {
            for idx in 0..pending.len() {
                let (mi, pi) = pending[idx];
                let Some(Message::Assistant(a)) = t.messages.get(mi) else {
                    continue;
                };
                let Some(wp) = a.parts.get(pi).and_then(WatchPart::from_part) else {
                    continue;
                };
                if matches!(wp, WatchPart::Reasoning { completed: true, .. }) {
                    continue;
                }
                let remove_msg = if let Some(msg_map) = sess_map.get_mut(&a.id) {
                    let Some(d) = msg_map.get_mut(&pi) else {
                        continue;
                    };
                    let was_draining = d.draining();
                    let text_cow = wp.as_cow();
                    let effects = d.advance(
                        DripEvent {
                            text: &text_cow,
                            live: d.role.is_live(),
                            superseded: d.role.is_superseded(),
                            instant: p.instant,
                            coalesce: p.coalesce,
                            now: p.now,
                            step_dt: p.step_dt,
                        },
                        p.fade,
                        p.stopped && a.completed.is_none() && !a.has_error(),
                    );
                    tail_stepped |= effects.shown_changed || (d.draining() != was_draining);
                    if let Some(w) = effects.next_wake {
                        next = next.min(w);
                        pending[keep_len] = (mi, pi);
                        keep_len += 1;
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
        return (t.messages.len(), next, tail_stepped);
    }

    let from = if p.prior.is_none_or(|(_, len)| t.messages.len() < len)
        || t.messages
            .iter()
            .skip(p.from)
            .any(|m| matches!(m, Message::User { .. }))
    {
        0
    } else {
        p.from
    };
    let mut pending = hold.pending.borrow_mut();
    pending.clear();
    let mut drip = hold.drip.borrow_mut();
    // Keep already-active drips in the current turn alive across an appended `Idle` notice or
    // `live` flip so buffered text drains smoothly over 90 ms instead of snapping at turn end.
    let part_has_content = |part: &Part| match part {
        Part::Tool(_) => true,
        Part::Text { text } => !text.is_blank(),
        Part::Reasoning { text, .. } => !text.is_blank(),
    };
    // A new user row can seal the previous turn before its last boundary.
    // Keep just that owner's pending work across the user barrier.
    let mut turn_start = 0;
    if let Some(messages) = drip.get(sid) {
        for (id, parts) in messages {
            if parts.values().any(|d| d.role == DripRole::Interrupted)
                && let Some(mi) = t.hot_index_of(id)
            {
                pending.extend(
                    parts
                        .iter()
                        .filter(|(_, d)| d.role == DripRole::Interrupted)
                        .map(|(&pi, _)| (mi, pi)),
                );
            }
        }
    }
    let mut last_idle = None;
    let mut last_content_mi = None;
    let mut last_text_mi = None;
    let sess_has_drip = drip.get(sid).is_some_and(|m| !m.is_empty());
    for (mi, m) in t.messages.iter().enumerate().rev() {
        match m {
            Message::User { .. } => {
                turn_start = mi + 1;
                break;
            }
            Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_)) => {
                // A second run can finish before this turn's earlier text has drained.
                if last_idle.is_some() && !sess_has_drip {
                    break;
                }
                last_idle.get_or_insert(mi);
                if last_content_mi.is_some() && !sess_has_drip {
                    break;
                }
            }
            Message::Assistant(a) => {
                if last_text_mi.is_none()
                    && a.parts.iter().any(|part| matches!(part, Part::Text { .. }))
                {
                    last_text_mi = Some(mi);
                }
                let newest = last_content_mi.is_none() && a.parts.iter().any(part_has_content);
                if newest {
                    last_content_mi = Some(mi);
                }
                // A complete answer and Idle can arrive together. Include its last
                // text even on entry so an older page can't later make it look new.
                if (mi >= from && last_idle.is_none()) || (newest && last_idle.is_some()) {
                    pending.extend(a.parts.iter().enumerate().filter_map(|(pi, part)| {
                        (matches!(part, Part::Text { .. })
                            || (p.thinking.0 && matches!(part, Part::Reasoning { .. })))
                        .then_some((mi, pi))
                    }));
                } else if let Some(parts) = drip.get(sid).and_then(|sm| sm.get(&a.id)) {
                    pending.extend(parts.keys().copied().map(|pi| (mi, pi)));
                }
                if !sess_has_drip && last_idle.is_some() && newest {
                    break;
                }
            }
            _ => {}
        }
    }
    pending.sort_unstable();
    pending.dedup();
    let mut keep_len = 0usize;
    let mut live_keys = hold.live_keys_scratch.borrow_mut();
    live_keys.clear();
    let mut reasoning_watch: Option<ThoughtWatch> = None;
    // Cache the latest content/text part indices per message so suffix checks stay O(1) across
    // repeated parts of the same message (and remain exact even if `pending` were unsorted).
    let mut cached_mi: Option<usize> = None;
    let mut last_content: Option<usize> = None;
    let mut last_text: Option<Option<usize>> = None;
    for idx in 0..pending.len() {
        let (mi, i) = pending[idx];
        let Some(Message::Assistant(a)) = t.messages.get(mi) else {
            continue;
        };
        let Some(text) = a.parts.get(i).and_then(WatchPart::from_part) else {
            continue;
        };
        if text.is_blank() {
            if let Some(d) = drip_mut(&mut drip, sid, &a.id, i)
                && d.last_len > 0
            {
                let _ = d.step(DripEvent {
                    text: "",
                    live: false,
                    superseded: false,
                    instant: true,
                    coalesce: false,
                    now: p.now,
                    step_dt: p.step_dt,
                });
                tail_stepped = true;
            }
            continue;
        }
        let aborted = crate::run_state::aborted(&t.messages[mi]);
        let interrupted = if mi < turn_start {
            aborted
                || drip_mut(&mut drip, sid, &a.id, i)
                    .is_some_and(|d| d.role == DripRole::Interrupted)
        } else {
            p.stopped || aborted
        };
        let is_tail_msg = last_content_mi == Some(mi);
        let is_reasoning = text.is_reasoning();
        let need_text = is_reasoning && last_text_mi.is_none_or(|tmi| tmi <= mi);
        if (is_tail_msg || need_text) && cached_mi != Some(mi) {
            cached_mi = Some(mi);
            last_content = if is_tail_msg {
                a.parts.iter().rposition(part_has_content)
            } else {
                None
            };
            last_text = None;
        }
        let tail_part = is_tail_msg && last_content.is_none_or(|last| last <= i);
        let later_text = is_reasoning
            && (!need_text
                || last_text
                    .get_or_insert_with(|| {
                        a.parts.iter().rposition(|part| matches!(part, Part::Text { .. }))
                    })
                    .is_some_and(|last| last > i));
        let superseded = !interrupted && (!tail_part || later_text);
        let part_live = p.live
            && !interrupted
            && !superseded
            && a.completed.is_none()
            && last_idle.is_none_or(|idle_mi| mi > idle_mi);
        if let WatchPart::Reasoning { completed, .. } = text {
            let watch = if !completed && part_live {
                *reasoning_watch.get_or_insert_with(|| {
                    trailing_thought_watch(t, &p.detail, p.executing, p.expanded, p.thinking.1)
                })
            } else {
                ThoughtWatch::Off
            };
            if watch != ThoughtWatch::Open {
                let lineage = t.reasoning_append_lineage(mi, i);
                if let Some((proof, _)) = lineage {
                    let _ = hold.observe(proof.epoch, text.len());
                }
                // Keep an active drip frozen at its last `shown` offset without advancing or arming
                // a wake while the thought folds shut, unless the part was replaced or shrunk.
                if watch == ThoughtWatch::Shutting
                    && !p.instant
                    && let Some(d) = drip_mut(&mut drip, sid, &a.id, i)
                    && d.phase != DripPhase::AwaitingEnd
                    && d.shown <= text.len()
                    && (d.is_current(a.part_gen(i))
                        || lineage.is_some_and(|(proof, _)| d.same_epoch(proof.epoch, text.len())))
                {
                    d.message = mi;
                    live_keys.push((mi, i));
                }
                continue;
            }
        }
        let mut previous = drip_mut(&mut drip, sid, &a.id, i);
        let generation = a.part_gen(i);
        let lineage = if is_reasoning {
            t.reasoning_append_lineage(mi, i)
        } else {
            t.text_append_lineage(mi, i)
        };
        // Idle may retire the proof without changing the part. Keep draining its live ink.
        let start = if previous.as_ref().is_some_and(|d| d.is_current(generation)) {
            None
        } else if let Some((proof, base)) = lineage {
            let seen = hold.observe(proof.epoch, text.len());
            if previous
                .as_mut()
                .is_some_and(|d| d.extend(proof.epoch, base, text.len(), generation))
            {
                None
            } else {
                let prefix = if p.prior_len.is_some() && tail_part {
                    base.max(seen)
                } else {
                    text.len()
                };
                Some(Origin::Append {
                    epoch: proof.epoch,
                    prefix,
                })
            }
        } else {
            Some(Origin::Snapshot)
        };
        let prefix = start.map_or(text.len(), |origin| origin.prefix(text.len()));
        let arrived = prefix < text.len();
        if !part_live && previous.is_none() && !arrived {
            continue;
        }
        // A page and live suffix received together must paint their prefix first.
        let seed = arrived && prefix > 0 && !p.coalesce && p.fade > 0.0;
        let text_cow = text.as_cow();
        let make = |origin| {
            Drip::new(
                &text_cow,
                part_live || arrived,
                origin,
                generation,
                p.instant && !seed,
                p.coalesce,
                p.now,
            )
        };
        let d = if let Some(d) = previous {
            if let Some(origin) = start {
                *d = make(origin);
                tail_stepped = true;
            }
            d
        } else {
            let sess_map = match drip.get_mut(sid) {
                Some(m) => m,
                None => drip.entry(sid.to_owned()).or_default(),
            };
            let msg_map = match sess_map.get_mut(&a.id) {
                Some(m) => m,
                None => sess_map.entry(a.id.clone()).or_default(),
            };
            let d = msg_map
                .entry(i)
                .or_insert_with(|| make(start.unwrap_or_default()));
            tail_stepped |= d.shown < text.len() || d.has_live_ink();
            d
        };
        let was_draining = d.draining();
        d.reasoning = is_reasoning;
        d.message = mi;
        d.role = if interrupted {
            DripRole::Interrupted
        } else {
            DripRole::from_flags(part_live, superseded)
        };
        let open = p.stopped && mi >= turn_start && a.completed.is_none() && !a.has_error();
        let effects = if seed {
            super::drip::DripEffects {
                shown_changed: true,
                next_wake: Some(p.step_dt),
            }
        } else {
            d.advance(
                DripEvent {
                    text: &text_cow,
                    live: part_live,
                    superseded,
                    instant: p.instant,
                    coalesce: p.coalesce,
                    now: p.now,
                    step_dt: p.step_dt,
                },
                p.fade,
                open,
            )
        };
        tail_stepped |= effects.shown_changed || (d.draining() != was_draining);
        if let Some(w) = effects.next_wake {
            next = next.min(w);
            pending[keep_len] = (mi, i);
            keep_len += 1;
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
                    && t.messages
                        .get(d.message)
                        .is_some_and(|m| m.id() == msg_id.as_str())
                    && ((!d.reasoning && d.message < from) || live_keys.binary_search(&(d.message, part)).is_ok())
            });
            let removed = parts.len() != before;
            if session == sid && p.prior_len.is_some() {
                tail_stepped |= removed;
            }
            !parts.is_empty()
        });
        !messages.is_empty()
    });
    live_keys.clear();
    if live_keys.capacity() > 64 {
        live_keys.shrink_to(64);
    }
    (t.messages.len(), next, tail_stepped)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn finish_poll(
    hold: &Hold,
    sid: &str,
    version: Option<u64>,
    flags: [bool; 3],
    expanded: (u64, u64),
    thinking: (bool, bool),
    checked: Option<usize>,
    next: f64,
    now: f64,
    tx: &mut Tx,
) {
    let [live, instant, coalesce] = flags;
    let mut poll = hold.poll.borrow_mut();
    match checked {
        Some(len) => set_watching(&mut poll, sid, version, live, instant, coalesce, expanded, thinking, len),
        None => {
            *poll = Poll::Unwatched;
            hold.pending.borrow_mut().clear();
        }
    }
    let wake_event = if next.is_finite() {
        WakeEvent::Arm {
            now,
            wait: next.max(0.0),
        }
    } else {
        WakeEvent::Disarm
    };
    apply_wake(&hold.wake, wake_event, tx);
}

mod ops {
    use opencode_kit::model::Transcript;
    use rune_knobs::Knobs;

    use super::Hold;
    use crate::TimelineHost;
    use crate::detail::Detail;
    use crate::disclosure::Disclosures;

    pub(super) trait WatchOps: 'static {
        fn is_session_stopped(&self, session: &str) -> bool;
        fn is_session_live(&self, session: &str) -> bool;
        fn reduced_motion(&self) -> bool;
        fn knobs(&self) -> &Knobs;
        fn software_decorative_reduced(&self) -> bool;
        fn timeline_detail(&self) -> Detail;
        fn expanded(&self) -> &Disclosures;
        fn is_session_executing(&self, session: &str) -> bool;
        fn transcript_version(&self, session: &str) -> Option<u64>;
        fn line_hold(&self) -> &Hold;
        fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize>;
        fn display_hz(&self) -> Option<f64>;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
    }

    const _: Option<&dyn WatchOps> = None;

    impl<S: TimelineHost> WatchOps for S {
        fn is_session_stopped(&self, session: &str) -> bool {
            <S as TimelineHost>::is_session_stopped(self, session)
        }
        fn is_session_live(&self, session: &str) -> bool {
            <S as TimelineHost>::is_session_live(self, session)
        }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn knobs(&self) -> &Knobs { <S as TimelineHost>::knobs(self) }
        fn software_decorative_reduced(&self) -> bool {
            <S as TimelineHost>::software_decorative_reduced(self)
        }
        fn timeline_detail(&self) -> Detail { <S as TimelineHost>::timeline_detail(self) }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn is_session_executing(&self, session: &str) -> bool {
            <S as TimelineHost>::is_session_executing(self, session)
        }
        fn transcript_version(&self, session: &str) -> Option<u64> {
            <S as TimelineHost>::transcript_version(self, session)
        }
        fn line_hold(&self) -> &Hold { <S as TimelineHost>::line_hold(self) }
        fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize> {
            <S as TimelineHost>::transcript_changed_from(self, session, since)
        }
        fn display_hz(&self) -> Option<f64> { <S as TimelineHost>::display_hz(self) }
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) {
            let _ = <S as TimelineHost>::with_transcript(self, session, f);
        }
    }
}

#[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), inline)]
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(super) fn poll_watched<S: TimelineHost>(
    s: &S,
    sid: &str,
    now: f64,
    tx: &mut Tx,
) -> PollOutcome {
    poll_watched_inner(s, sid, now, tx)
}

#[inline(never)]
fn poll_watched_inner(s: &dyn ops::WatchOps, sid: &str, now: f64, tx: &mut Tx) -> PollOutcome {
    let stopped = s.is_session_stopped(sid);
    let live = !stopped && s.is_session_live(sid);
    let visible = tx.window_visible();
    let instant = !visible || s.reduced_motion() || !crate::experiments::drip(s.knobs());
    let coalesce = !instant && s.software_decorative_reduced();
    let detail = s.timeline_detail();
    let thinking = (
        crate::turns::live_thinking_shows(&detail),
        detail.expanded(crate::detail::Category::Thinking),
    );
    let expanded = s.expanded();
    let expanded_stamp = expanded.session_stamp(sid);
    let executing = live && s.is_session_executing(sid);
    let version = s.transcript_version(sid);
    let hold = s.line_hold();
    let check = check_poll_state(hold, sid, version, [live, instant, coalesce], expanded_stamp, thinking, now);
    match check.skip {
        PollSkip::Armed if visible => return PollOutcome::default(),
        PollSkip::Steady => {
            apply_wake(&hold.wake, WakeEvent::Disarm, tx);
            return PollOutcome::default();
        }
        PollSkip::None | PollSkip::Armed => {}
    }
    let retired = if check.prior_len.is_none() && !hold.is_empty() {
        hold.retire_drips_impl()
    } else {
        false
    };
    let from = check.prior.map_or(0, |(v, _)| {
        if Some(v) == version {
            usize::MAX
        } else {
            s.transcript_changed_from(sid, v).unwrap_or(0)
        }
    });
    let step_dt = drip_step(s.display_hz());
    let fade = if !visible || s.reduced_motion() {
        0.0
    } else {
        f64::from(crate::experiments::stream_edge_for(s.knobs(), coalesce).word_fade)
    };
    let mut next = f64::INFINITY;
    let mut checked = None;
    let mut tail_stepped = false;
    s.visit_transcript(sid, &mut |t| {
        let (len, wake_next, stepped) = step_transcript(
            hold,
            sid,
            t,
            TranscriptStepParams {
                prior_len: check.prior_len,
                prior: check.prior,
                version,
                from,
                stopped,
                live,
                instant,
                coalesce,
                executing,
                detail,
                thinking,
                expanded,
                now,
                step_dt,
                fade,
            },
        );
        checked = Some(len);
        next = wake_next;
        tail_stepped = stepped;
    });
    finish_poll(
        hold,
        sid,
        version,
        [live, instant, coalesce],
        expanded_stamp,
        thinking,
        checked,
        next,
        now,
        tx,
    );
    PollOutcome {
        retired,
        tail_stepped,
    }
}
