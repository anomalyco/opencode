//! Keyed earliest-deadline wake tracking for the durable prompt outbox.

use std::cell::{Cell, RefCell};

use rune::{Tx, WakeKey};

use super::super::{Retry, SendFailedHost};

/// Unique even ASCII `WakeKey` (`b"outbx_wj"`, LSB `0`) for outbox slow-send and retry wakes.
const OUTBOX_WAKE_KEY: WakeKey = WakeKey::new(0x6f75_7462_785f_776a);
const MAX_ARMED: usize = 64;

struct ServerWake { token: u64, store: Option<Box<str>>, due: f64 }
struct WindowWake { window: usize, armed: Option<f64>, servers: Vec<ServerWake> }
struct ArmedWakes { windows: Vec<WindowWake>, evicted: bool }
enum WakeAction { Keep, Arm(f64), Cancel }

thread_local! {
    static HAS_ARMED: Cell<bool> = const { Cell::new(false) };
    static ARMED: RefCell<ArmedWakes> = const { RefCell::new(ArmedWakes { windows: Vec::new(), evicted: false }) };
}

fn retry_due(retry: Retry, now: f64) -> Option<f64> {
    let next = match retry { Retry::Ready => now, Retry::Backoff { until, .. } => until };
    let delay = next - now;
    if !now.is_finite() || !next.is_finite() || !delay.is_finite() { return None; }
    let at = if delay > 0.01 { next } else { now + 0.01 };
    at.is_finite().then_some(at)
}

fn new_server(token: u64, store: Option<&str>, due: f64) -> ServerWake {
    ServerWake { token, store: (token == 0).then_some(store).flatten().map(Box::<str>::from), due }
}

fn update(state: &mut ArmedWakes, window: usize, token: u64, store: Option<&str>, due: Option<f64>, clock: f64) -> WakeAction {
    if let Some(wi) = state.windows.iter().position(|w| w.window == window) {
        let win = &mut state.windows[wi];
        let mut updated = false;
        win.servers.retain_mut(|e| {
            if e.token != token || (token == 0 && e.store.as_deref() != store) { return e.due > clock; }
            updated = true;
            let Some(at) = due else { return false };
            e.due = at;
            true
        });
        if !updated && let Some(at) = due {
            if win.servers.len() >= MAX_ARMED { win.servers.remove(0); }
            win.servers.push(new_server(token, store, at));
        }
        if let Some(at) = win.servers.iter().map(|e| e.due).reduce(f64::min) {
            if win.armed.is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) { return WakeAction::Keep; }
            win.armed = Some(at);
            return WakeAction::Arm(at);
        }
        let cancel = win.armed.take().is_some() || state.evicted;
        state.windows.swap_remove(wi);
        if state.windows.is_empty() && !state.evicted { HAS_ARMED.set(false); }
        return if cancel { WakeAction::Cancel } else { WakeAction::Keep };
    }
    let Some(at) = due else { return if state.evicted { WakeAction::Cancel } else { WakeAction::Keep }; };
    if state.windows.len() >= MAX_ARMED { state.windows.remove(0); state.evicted = true; }
    state.windows.push(WindowWake { window, armed: Some(at), servers: vec![new_server(token, store, at)] });
    HAS_ARMED.set(true);
    WakeAction::Arm(at)
}

pub(super) fn sync(host: &dyn SendFailedHost, now: f64, slow_at: Option<f64>, waiting: bool, tx: &mut Tx) {
    let retry_at = waiting.then(|| retry_due(host.unsent().retry, host.clock())).flatten();
    let clock = tx.clock();
    let due = if now.is_finite() && clock.is_finite() {
        [slow_at, retry_at].into_iter().flatten().filter(|d| d.is_finite()).reduce(f64::min)
    } else {
        None
    };
    if due.is_none() && !HAS_ARMED.get() { return; }
    let (window, token) = (std::ptr::from_ref(host).cast::<()>().addr(), host.peer_token());
    let store = host.unsent_untracked().store.server();
    match ARMED.with_borrow_mut(|state| update(state, window, token, store, due, clock)) {
        WakeAction::Keep => {}
        WakeAction::Arm(at) => tx.wake_at_key(OUTBOX_WAKE_KEY, at),
        WakeAction::Cancel => tx.cancel_wake(OUTBOX_WAKE_KEY),
    }
}
