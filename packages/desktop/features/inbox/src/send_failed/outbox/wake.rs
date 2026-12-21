//! Keyed earliest-deadline wake helpers for the durable prompt outbox.

use rune::{Tx, WakeKey};

use super::super::{Retry, SendFailedHost};

/// Reserved even `WakeKey` prefix (`0x05xx_...`, LSB `0`) for per-server outbox wakes, disjoint
/// from `0x0100`/`0x0200` allocators, static ASCII keys, `0xD100..=0xD300`, and odd `cold_pack` keys.
const OUTBOX_WAKE_PREFIX: u64 = 0x0500_0000_0000_0000;
const OUTBOX_TOKEN_MASK: u64 = 0x007f_ffff_ffff_ffff;
/// Safety-net wake cadence while awaiting an async storage read or cross-tab lease so wake-less
/// IndexedDB fallback contention retries without 100 Hz polling or backoff escalation.
const ASYNC_WAKE_SECS: f64 = 0.25;

#[derive(Clone, Copy)]
pub(super) enum RetryWait { None, Backoff, AwaitingAsync }

fn retry_due(retry: Retry, now: f64) -> Option<f64> {
    let next = match retry { Retry::Ready => now, Retry::Backoff { until, .. } => until };
    let delay = next - now;
    if !now.is_finite() || !next.is_finite() || !delay.is_finite() { return None; }
    let at = if delay > 0.01 { next } else { now + 0.01 };
    at.is_finite().then_some(at)
}

pub(super) fn sync(host: &dyn SendFailedHost, now: f64, slow_at: Option<f64>, wait: RetryWait, was_active: bool, tx: &mut Tx) {
    let retry_at = match wait {
        RetryWait::None => None,
        RetryWait::Backoff => retry_due(host.unsent().retry, host.clock()),
        RetryWait::AwaitingAsync => {
            let at = host.clock() + ASYNC_WAKE_SECS;
            at.is_finite().then_some(at)
        }
    };
    let due = if now.is_finite() && tx.clock().is_finite() {
        [slow_at, retry_at].into_iter().flatten().filter(|d| d.is_finite()).reduce(f64::min)
    } else {
        None
    };
    if due.is_none() && !was_active { return; }
    let token = host.peer_token();
    if token == 0 || host.waker().is_none() {
        if let Some(at) = due { tx.wake_at(at); }
        return;
    }
    let key = WakeKey::new(OUTBOX_WAKE_PREFIX | ((token & OUTBOX_TOKEN_MASK) << 1));
    if let Some(at) = due { tx.wake_at_key(key, at); } else { tx.cancel_wake(key); }
}
