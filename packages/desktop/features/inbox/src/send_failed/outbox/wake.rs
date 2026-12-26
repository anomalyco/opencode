//! Keyed earliest-deadline wake helpers for the durable prompt outbox.

use std::cell::RefCell;

use rune::{Tx, WakeKey};

use super::super::{Retry, SendFailedHost};

/// Reserved even `WakeKey` prefix (`0x05xx_...`, LSB `0`) for per-server outbox wakes, disjoint
/// from `0x0100`/`0x0200` allocators, static ASCII keys, `0xD100..=0xD300`, and odd `cold_pack` keys.
const OUTBOX_WAKE_PREFIX: u64 = 0x0500_0000_0000_0000;
const OUTBOX_TOKEN_MASK: u64 = 0x007f_ffff_ffff_ffff;
/// Even fallback `WakeKey` (`0x0500_0000_0000_0000`, unused `token == 0` slot, LSB `0`) when a
/// host has not joined a peer token yet or has no window waker attached.
const OUTBOX_FALLBACK_WAKE_KEY: WakeKey = WakeKey::new(OUTBOX_WAKE_PREFIX);

struct FallbackWindow { key: Box<str>, entries: Vec<(Box<str>, f64)>, armed: Option<u64> }
enum FallbackOp { None, Arm(f64), Cancel }

thread_local! {
    static FALLBACK: RefCell<Vec<FallbackWindow>> = const { RefCell::new(Vec::new()) };
}

fn server_id(host: &dyn SendFailedHost) -> String {
    host.unsent_untracked().store.server().map(str::to_owned).or_else(|| host.outbox_server()).unwrap_or_default()
}

fn sync_fallback(host: &dyn SendFailedHost, due: Option<f64>, tx: &mut Tx) {
    let win_present = {
        let win = tx.window_key().unwrap_or_else(|| host.window_id());
        FALLBACK.with_borrow(|ws| ws.iter().any(|w| w.key.as_ref() == win))
    };
    if due.is_none() && !win_present { return; }
    let srv = server_id(host);
    let op = {
        let win = tx.window_key().unwrap_or_else(|| host.window_id());
        let clock = tx.clock();
        FALLBACK.with_borrow_mut(|ws| {
            let idx = match ws.iter().position(|w| w.key.as_ref() == win) {
                Some(i) => i,
                None => {
                    ws.push(FallbackWindow { key: Box::from(win), entries: Vec::new(), armed: None });
                    ws.len() - 1
                }
            };
            let w = &mut ws[idx];
            match due {
                Some(at) => match w.entries.iter_mut().find(|(k, _)| k.as_ref() == srv.as_str()) {
                    Some(entry) => entry.1 = at,
                    None => w.entries.push((srv.clone().into_boxed_str(), at)),
                },
                None => w.entries.retain(|(k, _)| k.as_ref() != srv.as_str()),
            }
            // Drop expired entries from other servers once `clock` reaches their deadline so a
            // removed server cannot spin the next frame; live parked servers re-poll in
            // `servers.background` (or via `BG_SRV_WAKE_KEY` when throttled) and re-register any
            // new deadline, while all future deadlines (`*d > clock`, even `> 5 s` away) remain.
            if clock.is_finite() {
                w.entries.retain(|(k, d)| k.as_ref() == srv.as_str() || *d > clock);
            }
            let op = match w.entries.iter().map(|(_, d)| *d).reduce(f64::min) {
                Some(_) if !clock.is_finite() => FallbackOp::None,
                Some(at) => {
                    let bits = at.to_bits();
                    if w.armed == Some(bits) && clock < at {
                        FallbackOp::None
                    } else {
                        w.armed = Some(bits);
                        FallbackOp::Arm(at)
                    }
                }
                None if w.armed.take().is_some() => FallbackOp::Cancel,
                None => FallbackOp::None,
            };
            if w.entries.is_empty() && w.armed.is_none() { ws.swap_remove(idx); }
            op
        })
    };
    match op {
        FallbackOp::Arm(at) => tx.wake_at_key(OUTBOX_FALLBACK_WAKE_KEY, at),
        FallbackOp::Cancel => tx.cancel_wake(OUTBOX_FALLBACK_WAKE_KEY),
        FallbackOp::None => {}
    }
}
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
    let has_fallback = FALLBACK.with_borrow(|ws| !ws.is_empty());
    if due.is_none() && !was_active && !has_fallback { return; }
    let masked = host.peer_token() & OUTBOX_TOKEN_MASK;
    if masked == 0 || host.waker().is_none() {
        sync_fallback(host, due, tx);
        return;
    }
    if has_fallback { sync_fallback(host, None, tx); }
    if due.is_none() && !was_active { return; }
    let key = WakeKey::new(OUTBOX_WAKE_PREFIX | (masked << 1));
    if let Some(at) = due { tx.wake_at_key(key, at); } else { tx.cancel_wake(key); }
}
