//! Keyed earliest-deadline wake tracking for the durable prompt outbox.

use std::{cell::{Cell, RefCell}, sync::{Arc, Weak}, time::Duration};

use rune::{Tx, WakeKey, Waker, time::Instant};

use super::super::{Retry, SendFailedHost};

/// Unique even ASCII `WakeKey` (`b"outbx_wj"`, LSB `0`) for outbox slow-send and retry wakes.
const OUTBOX_WAKE_KEY: WakeKey = WakeKey::new(0x6f75_7462_785f_776a);
const MAX_ARMED: usize = 64;
const MAX_WAKE_SECS: f64 = 31_536_000.0;

type WakerWeak = Weak<dyn Fn() + Send + Sync>;

struct ServerRef<'a> { host: usize, token: u64, store: Option<&'a str> }
struct ServerWake { host: usize, token: u64, store: Option<Box<str>>, due: f64 }
struct WindowWake { waker: WakerWeak, last_clock: f64, armed: Option<f64>, overflow: Option<(f64, f64)>, inst: (Instant, Instant), servers: Vec<ServerWake> }
struct ArmedWakes { windows: Vec<WindowWake>, overflow: Option<(Instant, Instant)>, anon_until: Option<Instant> }
enum WakeAction { Keep, Arm(f64), Cancel }

thread_local! {
    static HAS_ARMED: Cell<bool> = const { Cell::new(false) };
    static ARMED: RefCell<ArmedWakes> = const { RefCell::new(ArmedWakes { windows: Vec::new(), overflow: None, anon_until: None }) };
}

fn weak_addr(w: &WakerWeak) -> usize { w.as_ptr().cast::<()>().addr() }
fn sync_has_armed(s: &ArmedWakes) { HAS_ARMED.set(!s.windows.is_empty() || s.overflow.is_some() || s.anon_until.is_some()); }
fn deadline_inst(now: Instant, delta: f64) -> Instant { now.checked_add(Duration::try_from_secs_f64(if delta.is_finite() { delta.clamp(0.0, MAX_WAKE_SECS) } else { 0.0 }).unwrap_or(Duration::ZERO)).unwrap_or(now) }
fn expire<T: PartialOrd + Copy>(r: &mut Option<(T, T)>, now: T) { if let Some((lo, hi)) = *r { *r = if now >= hi { None } else if now >= lo { Some((hi, hi)) } else { Some((lo, hi)) }; } }
fn fold_f64(r: &mut Option<(f64, f64)>, d: f64, now: f64) { if d.is_finite() && d > now { *r = Some(r.map_or((d, d), |(lo, hi)| (lo.min(d), hi.max(d)))); } }
fn retry_due(retry: Retry, now: f64) -> Option<f64> {
    let next = match retry { Retry::Ready => now, Retry::Backoff { until, .. } => until };
    let delay = next - now;
    if !now.is_finite() || !next.is_finite() || !delay.is_finite() { return None; }
    let at = if delay > 0.01 { next } else { now + 0.01 };
    at.is_finite().then_some(at)
}
fn insert_server(win: &mut WindowWake, srv: ServerRef<'_>, at: f64, clock: f64) {
    let entry = ServerWake { host: srv.host, token: srv.token, store: (srv.token == 0).then_some(srv.store).flatten().map(Box::<str>::from), due: at };
    if win.servers.len() < MAX_ARMED { win.servers.push(entry); return; }
    let Some((i, due)) = win.servers.iter().enumerate().map(|(i, e)| (i, e.due)).max_by(|a, b| a.1.total_cmp(&b.1)) else { return };
    if at >= due { fold_f64(&mut win.overflow, at, clock); } else { fold_f64(&mut win.overflow, due, clock); win.servers[i] = entry; }
}
fn update(s: &mut ArmedWakes, waker: &Waker, srv: ServerRef<'_>, due: Option<f64>, clock: f64, now: Instant) -> WakeAction {
    let addr = Arc::as_ptr(waker).cast::<()>().addr();
    expire(&mut s.overflow, now);
    if s.anon_until.is_some_and(|m| now >= m) { s.anon_until = None; }
    s.windows.retain(|w| w.waker.strong_count() > 0 && (weak_addr(&w.waker) == addr || w.inst.1 > now));
    if let Some(wi) = s.windows.iter().position(|w| weak_addr(&w.waker) == addr) {
        let win = &mut s.windows[wi];
        let reset = clock < win.last_clock;
        win.last_clock = clock;
        if reset { win.servers.clear(); win.overflow = None; } else { expire(&mut win.overflow, clock); }
        let mut updated = false;
        win.servers.retain_mut(|e| {
            if e.host != srv.host || e.token != srv.token || (srv.token == 0 && e.store.as_deref() != srv.store) { return e.due > clock; }
            updated = true;
            if let Some(at) = due { e.due = at; true } else { false }
        });
        if !updated && let Some(at) = due { insert_server(win, srv, at, clock); }
        if let Some(at) = win.servers.iter().map(|e| e.due).chain(win.overflow.map(|(lo, _)| lo)).reduce(f64::min) {
            let latest = win.servers.iter().map(|e| e.due).chain(win.overflow.map(|(_, hi)| hi)).reduce(f64::max).unwrap_or(at);
            win.inst = (deadline_inst(now, at - clock), deadline_inst(now, latest - clock));
            if !reset && win.armed.is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) { return WakeAction::Keep; }
            win.armed = Some(at);
            return WakeAction::Arm(at);
        }
        let cancel = win.armed.take().is_some();
        s.windows.swap_remove(wi);
        sync_has_armed(s);
        return if cancel { WakeAction::Cancel } else { WakeAction::Keep };
    }
    let Some(at) = due else { sync_has_armed(s); return WakeAction::Keep; };
    let ov = s.overflow.and_then(|(lo, hi)| {
        let (a, b) = (clock + lo.saturating_duration_since(now).as_secs_f64(), clock + hi.saturating_duration_since(now).as_secs_f64());
        (a.is_finite() && b.is_finite()).then_some((a, b))
    });
    let (target, latest) = ov.map_or((at, at), |(lo, hi)| (lo.min(at), hi.max(at)));
    let ev_i = (s.windows.len() >= MAX_ARMED).then(|| s.windows.iter().enumerate().min_by_key(|(_, w)| w.inst.1).map(|(i, _)| i)).flatten();
    if let Some(i) = ev_i {
        let (lo, hi) = s.windows.swap_remove(i).inst;
        if hi > now { let lo = if lo > now { lo } else { hi }; s.overflow = Some(s.overflow.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi)))); }
    }
    let inst = (deadline_inst(now, target - clock), deadline_inst(now, latest - clock));
    let mut win = WindowWake { waker: Arc::downgrade(waker), last_clock: clock, armed: Some(target), overflow: ov, inst, servers: Vec::with_capacity(1) };
    insert_server(&mut win, srv, at, clock);
    s.windows.push(win);
    sync_has_armed(s);
    WakeAction::Arm(target)
}

pub(super) fn sync(host: &dyn SendFailedHost, now: f64, slow_at: Option<f64>, waiting: bool, tx: &mut Tx) {
    let retry_at = waiting.then(|| retry_due(host.unsent().retry, host.clock())).flatten();
    let clock = tx.clock();
    let due = if now.is_finite() && clock.is_finite() { [slow_at, retry_at].into_iter().flatten().filter(|d| d.is_finite()).reduce(f64::min) } else { None };
    if due.is_none() && !HAS_ARMED.get() { return; }
    let now_inst = Instant::now();
    let action = match host.waker() {
        Some(w) => {
            let srv = ServerRef { host: std::ptr::from_ref(host).cast::<()>().addr(), token: host.peer_token(), store: host.unsent_untracked().store.server() };
            ARMED.with_borrow_mut(|s| update(s, &w, srv, due, clock, now_inst))
        }
        None => ARMED.with_borrow_mut(|s| {
            expire(&mut s.overflow, now_inst);
            if s.anon_until.is_some_and(|m| now_inst >= m) { s.anon_until = None; }
            s.windows.retain(|w| w.waker.strong_count() > 0 && w.inst.1 > now_inst);
            let act = if let Some(at) = due {
                if at > clock { let u = deadline_inst(now_inst, at - clock); s.anon_until = Some(s.anon_until.map_or(u, |m| m.max(u))); }
                WakeAction::Arm(at)
            } else if s.anon_until.is_some() { WakeAction::Cancel } else { WakeAction::Keep };
            sync_has_armed(s);
            act
        }),
    };
    match action { WakeAction::Keep => {} WakeAction::Arm(at) => tx.wake_at_key(OUTBOX_WAKE_KEY, at), WakeAction::Cancel => tx.cancel_wake(OUTBOX_WAKE_KEY) }
}
