//! Bounded per-frame peer stream drain and shared-state application (`heard`).

use std::rc::Rc;

use opencode_kit::client::Incoming;

use crate::App;
use crate::events::Heard;

/// `poll`: drains available stream events into `peer.stream.pending` with coalescing (so
/// superseded `session.tool.progress` snapshots collapse immediately instead of backing up),
/// applies popped items to the shared copy inside the frame `deadline` slice, and returns what
/// this window hasn't reacted to yet in strict FIFO order alongside `has_more`.
///
/// Pre-checks `items_applied >= 1 && Instant::now() >= deadline` before draining or applying so
/// an already-over-budget reply or earlier server never chains a `heard` pass on the same frame,
/// while `items_applied == 0` guarantees `>= 1` item of forward progress per frame across the window.
pub fn heard(
    s: &mut App,
    deadline: rune::time::Instant,
    max_react: usize,
    items_applied: usize,
) -> (Vec<Rc<Heard>>, bool) {
    const DRAIN_CHUNK: usize = 128;
    const MAX_RAW_DRAIN: usize = 512;
    const MAX_APPLY: usize = 64;
    const PENDING_SHRINK_TRIGGER: usize = 128;
    const PENDING_SHRINK_FLOOR: usize = 16;
    const LARGE_DROP_BYTES: usize = 64 * 1024;
    let (peer, token) = {
        let link = rune::Tracked::untracked(&s.store);
        // O(1) empty-stream fast exit: zero `Instant::now()`, zero `Rc` clone, zero member scan.
        if !link.has_pending_events() {
            return (Vec::new(), false);
        }
        let Some(peer) = link.peer.clone() else { return (Vec::new(), false) };
        (peer, link.token)
    };
    let bounded = !crate::headless() || crate::harness_writes();
    if bounded && items_applied >= 1 && rune::time::Instant::now() >= deadline {
        let has_more = peer.has_pending_events(token);
        return (Vec::new(), has_more);
    }
    let max_react = max_react.max(1);
    let (wants_meta, wants_tool_data) = s.tool_wants_cached();
    let (already_queued, keep_meta, keep_tool_data) = {
        let mut members = peer.members.borrow_mut();
        let mut queued = 0usize;
        let mut any_meta = wants_meta;
        let mut any_tool_data = wants_tool_data;
        for m in members.iter_mut() {
            if m.token == token {
                m.wants_tool_progress_meta = wants_meta;
                m.wants_tool_event_data = wants_tool_data;
                queued = m.heard.len();
            } else {
                any_meta |= m.wants_tool_progress_meta;
                any_tool_data |= m.wants_tool_event_data;
            }
        }
        (queued, any_meta, any_tool_data)
    };
    let mut more = false;

    // Drain events in bounded chunks with coalescing so lock holds stay short while 10 Hz
    // tool-progress snapshots collapse immediately instead of backing up.
    let mut dropped = Vec::new();
    {
        let mut pending = peer.stream.pending.borrow_mut();
        let mut drained_total = 0usize;
        loop {
            let chunk = if bounded {
                DRAIN_CHUNK.min(MAX_RAW_DRAIN.saturating_sub(drained_total))
            } else {
                DRAIN_CHUNK
            };
            if chunk == 0 {
                more |= peer.stream.events.has_pending();
                break;
            }
            let (n, has_more) = peer.stream.events.drain_coalesced_into(&mut pending, chunk, &mut dropped);
            drained_total += n;
            if !has_more || n == 0 {
                break;
            }
            if bounded && (drained_total >= MAX_RAW_DRAIN || rune::time::Instant::now() >= deadline) {
                more = true;
                break;
            }
        }
    }
    if dropped.iter().any(|m| {
        matches!(m, Incoming::ToolProgress { raw_metadata, .. } if raw_metadata.len() >= LARGE_DROP_BYTES)
            || matches!(m, Incoming::Event { ty, .. } if ty == "session.tool.progress")
    }) {
        opencode_ui::drop_off_ui(dropped);
    }

    let mut applied: Vec<Rc<Heard>> = Vec::new();
    if !bounded || already_queued < max_react {
        let max_apply = if bounded {
            max_react.saturating_sub(already_queued).clamp(1, MAX_APPLY)
        } else {
            usize::MAX
        };
        loop {
            if bounded
                && (applied.len() >= max_apply
                    || (items_applied.saturating_add(applied.len()) >= 1
                        && rune::time::Instant::now() >= deadline))
            {
                if !peer.stream.pending.borrow().is_empty() {
                    more = true;
                }
                break;
            }
            let next = {
                let mut pending = peer.stream.pending.borrow_mut();
                let item = pending.pop_front();
                if pending.is_empty() && pending.capacity() > PENDING_SHRINK_TRIGGER {
                    pending.shrink_to(PENDING_SHRINK_FLOOR);
                }
                item
            };
            let Some(m) = next else { break };
            applied.push(Rc::new(s.apply_shared_for_peer(m, keep_meta, keep_tool_data)));
        }
    } else if !peer.stream.pending.borrow().is_empty() {
        more = true;
    }

    if !applied.is_empty() {
        let wake: Vec<_> = peer.members.borrow_mut().iter_mut().filter_map(|m| {
            m.heard.extend(applied.iter().cloned());
            m.wake.clone().filter(|_| m.token != token)
        }).collect();
        wake.iter().for_each(|w| w());
    }
    let out = if bounded
        && items_applied >= 1
        && applied.is_empty()
        && rune::time::Instant::now() >= deadline
    {
        if peer.members.borrow().iter().any(|m| m.token == token && !m.heard.is_empty()) {
            more = true;
        }
        Vec::new()
    } else {
        peer.members.borrow_mut().iter_mut().find(|m| m.token == token).map(|m| {
            if bounded && m.heard.len() > max_react { more = true; m.heard.drain(..max_react).collect() }
            else { m.heard.drain(..).collect() }
        }).unwrap_or_default()
    };
    if !peer.stream.pending.borrow().is_empty() || peer.stream.events.has_pending() {
        more = true;
    }
    (out, more)
}
/// Separate shared-stream vs window-local queue counts and oldest timestamps so one minimized
/// window's aged `Member::heard` never forces a server-wide discard on visible sibling windows.
#[derive(Clone, Copy, Default)]
pub struct StreamPendingStats {
    pub shared_len: usize,
    pub shared_oldest: Option<rune::time::Instant>,
    pub member_len: usize,
    pub member_oldest: Option<rune::time::Instant>,
}

/// Queued stream stats for the active server without draining or mutating any queue.
pub fn pending_stream_stats(s: &App) -> StreamPendingStats {
    let link = rune::Tracked::untracked(&s.store);
    let Some(peer) = &link.peer else {
        return StreamPendingStats::default();
    };
    let (ev_len, ev_oldest) = peer.stream.events.pending_stats();
    let (pending_len, pending_oldest) = {
        let pending = peer.stream.pending.borrow();
        let oldest = pending.front().and_then(|m| match m {
            Incoming::Event { data, .. } => opencode_kit::client::heard_at(data),
            _ => None,
        });
        (pending.len(), oldest)
    };
    let (member_len, member_oldest) = {
        let members = peer.members.borrow();
        members
            .iter()
            .find(|m| m.token == link.token)
            .map_or((0, None), |m| {
                let oldest = m.heard.front().and_then(|h| match &**h {
                    Heard::Event(e) => opencode_kit::client::heard_at(&e.data),
                    Heard::Message(_) => None,
                });
                (m.heard.len(), oldest)
            })
    };
    StreamPendingStats {
        shared_len: ev_len.saturating_add(pending_len),
        shared_oldest: [pending_oldest, ev_oldest].into_iter().flatten().min(),
        member_len,
        member_oldest,
    }
}


/// Server-wide gap discard: clears `peer.stream.events`, `peer.stream.pending`, and every
/// `Member::heard`, marks sibling members `View::Stale` + `resync_owed = true`, and invokes their
/// wakers outside all borrows so every window on this server resyncs instead of replaying backlog.
pub fn discard_server_backlog(s: &App) -> bool {
    let link = rune::Tracked::untracked(&s.store);
    let Some(peer) = &link.peer else {
        return false;
    };
    let token = link.token;
    peer.stream.events.clear();
    let dropped_pending = {
        let mut pending = peer.stream.pending.borrow_mut();
        let taken = std::mem::take(&mut *pending);
        if pending.capacity() > 128 {
            pending.shrink_to(16);
        }
        taken
    };
    if !dropped_pending.is_empty() {
        opencode_ui::drop_off_ui(dropped_pending);
    }
    let mut dropped_heard: Vec<Rc<Heard>> = Vec::new();
    let wakes: Vec<_> = {
        let mut members = peer.members.borrow_mut();
        let mut wakes = Vec::new();
        for m in members.iter_mut() {
            if !m.heard.is_empty() {
                dropped_heard.extend(m.heard.drain(..));
                if m.heard.capacity() > 64 {
                    m.heard.shrink_to(16);
                }
            }
            if m.token == token {
                m.resync_owed = false;
            } else {
                m.view = super::View::Stale;
                m.resync_owed = true;
                if let Some(w) = &m.wake {
                    wakes.push(w.clone());
                }
            }
        }
        wakes
    };
    drop(dropped_heard);
    for w in wakes {
        w();
    }
    true
}

/// Window-local gap discard: clears only this window's `Member::heard`, leaving shared peer
/// queues and visible sibling windows untouched.
pub fn discard_member_backlog(s: &App) -> bool {
    let link = rune::Tracked::untracked(&s.store);
    let Some(peer) = &link.peer else {
        return false;
    };
    let token = link.token;
    let dropped = {
        let mut members = peer.members.borrow_mut();
        let Some(m) = members.iter_mut().find(|m| m.token == token) else {
            return false;
        };
        m.resync_owed = false;
        let taken = std::mem::take(&mut m.heard);
        if m.heard.capacity() > 64 {
            m.heard.shrink_to(16);
        }
        taken
    };
    drop(dropped);
    true
}

/// Takes and clears whether a sibling window triggered a server-wide resync that this window still
/// needs to reflect in its local view (`resync_view`, drip/jump settle).
pub fn take_resync_owed(s: &App) -> bool {
    let link = rune::Tracked::untracked(&s.store);
    let Some(peer) = &link.peer else {
        return false;
    };
    let token = link.token;
    peer.members
        .borrow_mut()
        .iter_mut()
        .find(|m| m.token == token)
        .is_some_and(|m| std::mem::take(&mut m.resync_owed))
}
