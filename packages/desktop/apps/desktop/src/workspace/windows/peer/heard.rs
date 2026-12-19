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
    let max_apply_cap = max_react.clamp(64, 256);
    let max_raw_drain = max_apply_cap.saturating_mul(8);
    // Retain deferred zero-DOM payloads conservatively whenever any sibling window (active or
    // parked) shares this peer so a plugin enabled on a parked sibling never misses events; each
    // window still materializes JSON lazily only if its own `wants_*` check passes. Single-window
    // peers use this window's O(1) cached `EventDataWants` directly.
    let (already_queued, has_sibling) = {
        let members = peer.members.borrow();
        let queued = members
            .iter()
            .find(|m| m.token == token)
            .map_or(0, |m| m.heard.len());
        (queued, members.len() > 1)
    };
    let keep = if has_sibling {
        crate::events::EventDataWants::ALL
    } else {
        s.event_data_wants_cached()
    };
    let mut more = false;

    // Drain events in bounded chunks with coalescing so lock holds stay short while 10 Hz
    // tool-progress snapshots collapse immediately instead of backing up. Carry any batch count
    // cleared on `events` into `pending_unpolled` until `pending` actually drains empty.
    let mut dropped = Vec::new();
    {
        let mut pending = peer.stream.pending.borrow_mut();
        let mut drained_total = 0usize;
        let mut cleared_batches = 0u64;
        loop {
            let chunk = if bounded {
                DRAIN_CHUNK.min(max_raw_drain.saturating_sub(drained_total))
            } else {
                DRAIN_CHUNK
            };
            if chunk == 0 {
                more |= peer.stream.events.has_pending();
                break;
            }
            let (n, has_more, cleared) =
                peer.stream.events.drain_coalesced_with_batches_into(&mut pending, chunk, &mut dropped);
            drained_total += n;
            cleared_batches = cleared_batches.saturating_add(cleared);
            if !has_more || n == 0 {
                break;
            }
            if bounded && (drained_total >= max_raw_drain || rune::time::Instant::now() >= deadline) {
                more = true;
                break;
            }
        }
        if cleared_batches > 0 && !pending.is_empty() {
            peer.stream
                .pending_unpolled
                .set(peer.stream.pending_unpolled.get().saturating_add(cleared_batches));
        }
    }
    if dropped.iter().any(|m| {
        matches!(m, Incoming::ToolProgress { raw_metadata, prepared, .. } if raw_metadata.as_ref().is_some_and(|r| r.len() >= LARGE_DROP_BYTES) || prepared.as_ref().is_some_and(|p| p.heap_bytes() >= LARGE_DROP_BYTES))
            || matches!(m, Incoming::Delta(d) if d.delta.len() >= LARGE_DROP_BYTES)
            || matches!(m, Incoming::Event { ty, .. } if ty == "session.tool.progress")
    }) {
        opencode_ui::drop_off_ui(dropped);
    }

    let mut applied: Vec<Rc<Heard>> = Vec::new();
    if !bounded || already_queued < max_react {
        let max_apply = if bounded {
            max_react.saturating_sub(already_queued).clamp(1, max_apply_cap)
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
                if pending.is_empty() {
                    peer.stream.pending_unpolled.set(0);
                    if pending.capacity() > PENDING_SHRINK_TRIGGER {
                        pending.shrink_to(PENDING_SHRINK_FLOOR);
                    }
                }
                item
            };
            let Some(m) = next else { break };
            applied.push(Rc::new(s.apply_shared_for_peer(m, keep)));
        }
    } else if !peer.stream.pending.borrow().is_empty() {
        more = true;
    }

    if !applied.is_empty() {
        let wake: Vec<_> = peer.members.borrow_mut().iter_mut().filter_map(|m| {
            m.heard.extend(applied.iter().cloned());
            if m.token != token {
                m.unpolled_batches = m.unpolled_batches.saturating_add(1);
                m.wake.clone()
            } else {
                None
            }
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
            let drained = if bounded && m.heard.len() > max_react {
                more = true;
                m.heard.drain(..max_react).collect()
            } else {
                m.heard.drain(..).collect()
            };
            if m.heard.is_empty() {
                m.unpolled_batches = 0;
            }
            drained
        }).unwrap_or_default()
    };
    let pending_empty = peer.stream.pending.borrow().is_empty();
    if pending_empty {
        peer.stream.pending_unpolled.set(0);
    }
    if !pending_empty || peer.stream.events.has_pending() {
        more = true;
    }
    (out, more)
}
/// Clock-free unpolled-batch counts distinguishing shared peer stream stalls from
/// window-local `Member::heard` stalls so one obstructed window never forces a server-wide
/// discard on visible sibling windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamGapStats {
    pub shared_unpolled: u64,
    pub member_unpolled: u64,
}

/// Clock-free unpolled-batch counts for the active server without draining or mutating any queue.
pub fn stream_gap_stats(s: &App) -> StreamGapStats {
    let link = rune::Tracked::untracked(&s.store);
    let Some(peer) = &link.peer else {
        return StreamGapStats::default();
    };
    let shared_unpolled = peer
        .stream
        .events
        .unpolled_batches()
        .saturating_add(peer.stream.pending_unpolled.get());
    let member_unpolled = peer
        .members
        .borrow()
        .iter()
        .find(|m| m.token == link.token)
        .map_or(0, |m| m.unpolled_batches);
    StreamGapStats { shared_unpolled, member_unpolled }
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
    peer.stream.pending_unpolled.set(0);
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
            m.unpolled_batches = 0;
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
        m.unpolled_batches = 0;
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
