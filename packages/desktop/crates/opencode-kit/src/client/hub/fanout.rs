//! Non-blocking single-message and batch fan-out across [`super::EventHub`] subscribers.

use std::collections::VecDeque;

use super::coalesce::is_coalesce_barrier;
use super::{SendOutcome, Sub, Wakes};
use crate::client::Incoming;

/// Non-blocking fan-out of one message across `subs`, moving ownership into the last subscriber
/// that wants `m` (so filtered tail subscribers like `express` do not force the main subscriber to
/// clone) while recording coalescing barriers on skipped filtered subscribers.
pub(super) fn deliver_one(subs: &mut Vec<Sub>, m: Incoming) -> (Wakes, Vec<Sub>, Vec<Incoming>) {
    let mut retired = Vec::new();
    let barrier = is_coalesce_barrier(&m);
    let Some(mut last_want) = subs.iter().rposition(|s| s.wants(&m)) else {
        if barrier {
            for sub in subs.iter() {
                if sub.only.is_some() {
                    sub.note_barrier();
                }
            }
        }
        retired.push(m);
        return (Wakes::None, Vec::new(), retired);
    };
    let mut wakes = Wakes::None;
    let mut dead = Vec::new();
    let mut i = 0;
    while i < last_want {
        match subs[i].send_one_cloned(&m, barrier, &mut retired) {
            SendOutcome::Sent => {
                wakes.push(subs[i].wake.clone());
                i += 1;
            }
            SendOutcome::Deferred | SendOutcome::Quiet => i += 1,
            SendOutcome::Closed => {
                dead.push(subs.remove(i));
                last_want -= 1;
            }
        }
    }
    let tail_start = match subs[last_want].send_one_owned(m, barrier, &mut retired) {
        SendOutcome::Sent => {
            wakes.push(subs[last_want].wake.clone());
            last_want + 1
        }
        SendOutcome::Deferred | SendOutcome::Quiet => last_want + 1,
        SendOutcome::Closed => {
            dead.push(subs.remove(last_want));
            last_want
        }
    };
    if barrier {
        for sub in subs.iter().skip(tail_start) {
            if sub.only.is_some() {
                sub.note_barrier();
            }
        }
    }
    (wakes, dead, retired)
}

/// Non-blocking fan-out of a batch across `subs`, moving ownership into the last subscriber that
/// matches at least one message in `batch` while preserving coalescing barriers on filtered subs.
pub(super) fn deliver_batch(
    subs: &mut Vec<Sub>,
    batch: VecDeque<Incoming>,
    mut retired: Vec<Incoming>,
) -> (Wakes, Vec<Sub>, Vec<Incoming>) {
    let any_barrier = batch.iter().any(is_coalesce_barrier);
    let Some(mut last_want) = subs.iter().rposition(|s| batch.iter().any(|m| s.wants(m))) else {
        if any_barrier {
            for sub in subs.iter() {
                if sub.only.is_some() {
                    sub.note_barrier();
                }
            }
        }
        retired.extend(batch);
        return (Wakes::None, Vec::new(), retired);
    };
    let mut wakes = Wakes::None;
    let mut dead = Vec::new();
    let mut i = 0;
    while i < last_want {
        match subs[i].send_cloned(&batch, any_barrier, &mut retired) {
            SendOutcome::Sent => {
                wakes.push(subs[i].wake.clone());
                i += 1;
            }
            SendOutcome::Deferred | SendOutcome::Quiet => i += 1,
            SendOutcome::Closed => {
                dead.push(subs.remove(i));
                last_want -= 1;
            }
        }
    }
    let tail_start = match subs[last_want].send_owned(batch, any_barrier, &mut retired) {
        SendOutcome::Sent => {
            wakes.push(subs[last_want].wake.clone());
            last_want + 1
        }
        SendOutcome::Deferred | SendOutcome::Quiet => last_want + 1,
        SendOutcome::Closed => {
            dead.push(subs.remove(last_want));
            last_want
        }
    };
    if any_barrier {
        for sub in subs.iter().skip(tail_start) {
            if sub.only.is_some() {
                sub.note_barrier();
            }
        }
    }
    (wakes, dead, retired)
}
