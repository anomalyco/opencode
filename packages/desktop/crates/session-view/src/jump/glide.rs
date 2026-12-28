//! Watches an active smooth return-to-end glide (`Jump to latest`, composer submit/steer) so
//! interrupting it via wheel, touch drag, scrollbar drag, or keyboard while still off the bottom
//! re-detaches [`Ends`] at the current position without attaching a per-frame scroll-offset
//! observer to `scroll-{id}` (preserving `PoseOnly`).

use rune::{ScrollPos, Tx, WakeKey};

use super::{Ends, THRESHOLD, show_look};
use crate::TimelineHost;
use crate::follow::Follow;

/// Interval (seconds) between scroll-position polls while a smooth return-to-end glide runs.
const GLIDE_POLL_SECS: f64 = 0.03;
/// Stall window (seconds) without advancing toward bottom before treating a glide as interrupted.
const GLIDE_STALL_SECS: f64 = 0.16;
/// Matches Rune's `AT_BOTTOM` tolerance (points) when deciding whether a glide reached the end.
const AT_BOTTOM_PT: f32 = 1.0;
const JUMP_GLIDE_WAKE: WakeKey = WakeKey::new(0x6a6d_705f_676c_6964);

/// Per-window watch state for an in-flight programmatic smooth glide back to a session's end.
pub(super) struct GlideWatch {
    pub(super) session: String,
    started: f64,
    last_advance: f64,
    next_poll: f64,
    last_offset: Option<f32>,
    last_gap: Option<f32>,
    frame_h: Option<f32>,
}

impl Ends {
    /// Whether a smooth return-to-end glide watch is currently active (O(1), untracked).
    pub fn has_gliding(&self) -> bool {
        self.gliding.borrow().is_some()
    }

    pub(super) fn clear_glide(&self, id: &str) {
        let mut slot = self.gliding.borrow_mut();
        if slot.as_ref().is_some_and(|w| w.session == id) {
            *slot = None;
        }
    }

    pub(super) fn retain_glide(&self, keep: &dyn Fn(&str) -> bool) {
        let mut slot = self.gliding.borrow_mut();
        if slot.as_ref().is_some_and(|w| !keep(&w.session)) {
            *slot = None;
        }
    }

    /// Re-detaches `id` after an interrupted smooth return to end without restoring any
    /// previously cleared `saved` anchor.
    fn re_detach(&mut self, id: &str, far: bool) {
        if !self.at_end(id) {
            return;
        }
        self.sync_far(id, far);
        self.follow.insert(id.to_owned(), Follow::Detached { far });
    }
}

/// Starts watching `session`'s smooth glide back to its end. Call right after [`super::return_to_end`]
/// whenever issuing an animated scroll to the bottom.
pub fn watch_glide<S: TimelineHost>(s: &S, session: &str, tx: &mut Tx) {
    let now = tx.clock();
    let session_owned = session.to_owned();
    *s.ends().gliding.borrow_mut() = Some(GlideWatch {
        session: session_owned.clone(),
        started: now,
        last_advance: now,
        next_poll: now + GLIDE_POLL_SECS,
        last_offset: None,
        last_gap: None,
        frame_h: None,
    });
    if let Some(frame) = s.timeline_frame() {
        tx.read_layout(frame, move |s: &mut S, rect, tx| {
            tx.live_only();
            tx.local_only();
            if let Some(r) = rect
                && r[3].is_finite()
                && r[3] > 0.0
                && let Some(w) = s.ends().gliding.borrow_mut().as_mut()
                && w.session == session_owned
            {
                w.frame_h = Some(r[3]);
            }
        });
    }
    tx.wake_at_key(JUMP_GLIDE_WAKE, now + GLIDE_POLL_SECS);
}

#[inline(never)]
fn prepare_glide_poll(ends: &Ends, is_displayed: &dyn Fn(&str) -> bool, now: f64, tx: &mut Tx) -> Option<String> {
    let mut slot = ends.gliding.borrow_mut();
    let w = slot.as_mut()?;
    if !is_displayed(w.session.as_str()) {
        *slot = None;
        tx.cancel_wake(JUMP_GLIDE_WAKE);
        return None;
    }
    if !tx.window_visible() {
        w.started = now;
        w.last_advance = now;
        w.last_offset = None;
        w.last_gap = None;
        w.next_poll = now + GLIDE_POLL_SECS;
        tx.cancel_wake(JUMP_GLIDE_WAKE);
        return None;
    }
    if now < w.next_poll && !tx.input_waiting() {
        tx.wake_at_key(JUMP_GLIDE_WAKE, w.next_poll);
        return None;
    }
    w.next_poll = now + GLIDE_POLL_SECS;
    Some(w.session.clone())
}

#[inline(never)]
fn step_glide_poll(
    ends: &Ends,
    session: &str,
    is_displayed: &dyn Fn(&str) -> bool,
    pos: Option<ScrollPos>,
    now: f64,
    tx: &mut Tx,
) -> Option<bool> {
    let now = tx.clock().max(now);
    let mut slot = ends.gliding.borrow_mut();
    let Some(w) = slot.as_mut() else {
        tx.cancel_wake(JUMP_GLIDE_WAKE);
        tx.live_only();
        tx.local_only();
        return None;
    };
    if w.session != session {
        tx.live_only();
        tx.local_only();
        return None;
    }
    let pos = pos.filter(|p| p.offset[1].is_finite() && p.max[1].is_finite());
    let Some(pos) = pos.filter(|_| is_displayed(session)) else {
        *slot = None;
        tx.cancel_wake(JUMP_GLIDE_WAKE);
        tx.live_only();
        tx.local_only();
        return None;
    };
    let offset = pos.offset[1];
    let gap = (pos.max[1] - offset).max(0.0);
    if gap <= AT_BOTTOM_PT {
        *slot = None;
        tx.cancel_wake(JUMP_GLIDE_WAKE);
        tx.live_only();
        tx.local_only();
        return None;
    }
    let moved_up = matches!(
        (w.last_offset, w.last_gap),
        (Some(po), Some(pg)) if offset < po - 0.5 && gap > pg + 0.5
    );
    if w.last_offset.is_none_or(|po| offset > po + 0.25) {
        w.last_offset = Some(offset);
        w.last_gap = Some(gap);
        w.last_advance = now;
    }
    let stalled = now - w.started >= GLIDE_STALL_SECS && now - w.last_advance >= GLIDE_STALL_SECS;
    if moved_up || stalled {
        let threshold = THRESHOLD.max(w.frame_h.unwrap_or(pos.viewport[1]));
        *slot = None;
        tx.cancel_wake(JUMP_GLIDE_WAKE);
        Some(gap > threshold)
    } else {
        tx.wake_at_key(JUMP_GLIDE_WAKE, now + GLIDE_POLL_SECS);
        tx.live_only();
        tx.local_only();
        None
    }
}

/// Polls an active smooth return-to-end glide watch (no-op when idle). If the viewport moved
/// upward or stalled away from the bottom, re-detaches [`Ends`] at the current position and
/// refreshes Jump to latest.
pub fn poll_glide<S: TimelineHost>(s: &S, now: f64, tx: &mut Tx) {
    let Some(session) = prepare_glide_poll(s.ends(), &|id| s.displayed_session_id() == Some(id), now, tx) else {
        return;
    };
    tx.read_scroll_offset(format!("scroll-{session}"), move |s: &mut S, pos, tx| {
        let detach_far = step_glide_poll(s.ends(), &session, &|id| s.displayed_session_id() == Some(id), pos, now, tx);
        if let Some(far) = detach_far {
            s.ends_mut().re_detach(&session, far);
            show_look(s, &session, far);
            let _ = s.invalidate_jump_controls(&session);
        }
    });
}
