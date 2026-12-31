//! Keyed, per-window wake timers for [`super::Launch`].
//!
//! All five constants are unique even ASCII `WakeKey`s (LSB `0`, disjoint from `cold_pack` odd
//! hashed keys and reserved dynamic ranges). Armed deadlines live in untracked `Cell`s on
//! `Launch` so polling never bumps `Tracked<Launch>` and sibling windows never cancel each other.

use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use opencode_kit::servers::link::Link;
use rune::time::Instant;
use rune::{Tracked, Tx, WakeKey};

#[cfg(not(target_arch = "wasm32"))]
use super::ENGINE_FETCH_LATEST;
use super::{FIRST_PATIENCE, Launch, Phase};
use crate::{App, Source};

/// `b"lnc_eng0"` (LSB `0`): deferred browser-engine fetch latest-start deadline.
#[cfg(not(target_arch = "wasm32"))]
const LAUNCH_ENGINE_WAKE_KEY: WakeKey = WakeKey::new(0x6c6e_635f_656e_6730);
/// `b"lnc_stp0"` (LSB `0`): earliest offline first-reads retry deadline across window servers.
const LAUNCH_STEP_WAKE_KEY: WakeKey = WakeKey::new(0x6c6e_635f_7374_7030);
/// `b"lnc_net0"` (LSB `0`): one-shot `--harness-network-change` trigger deadline.
#[cfg(not(target_arch = "wasm32"))]
const LAUNCH_NET_WAKE_KEY: WakeKey = WakeKey::new(0x6c6e_635f_6e65_7430);
/// `b"lnc_slw0"` (LSB `0`): earliest accepted-probe `FIRST_PATIENCE` slow-link deadline.
const LAUNCH_SLOW_WAKE_KEY: WakeKey = WakeKey::new(0x6c6e_635f_736c_7730);
/// `b"lnc_rst0"` (LSB `0`): staggered `windows::open_rest` wake while saved windows remain.
#[cfg(not(target_arch = "wasm32"))]
const LAUNCH_REST_WAKE_KEY: WakeKey = WakeKey::new(0x6c6e_635f_7273_7430);

/// Armed state for a logical-clock keyed wake (`Tx::wake_at_key`). Calls outside `poll` (such as
/// `launch::setup`'s `Tx::default()`) may discard `Tx`, so they record `MaybeArmed` / `NeedsCancel`
/// until the next confirmed `poll` reconciles the key.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ClockWake { #[default] Idle, Armed(u64), MaybeArmed, NeedsCancel }

/// Per-window untracked wake state stored on [`Launch`].
#[derive(Default)]
pub(super) struct Wakes {
    #[cfg(not(target_arch = "wasm32"))]
    engine: Cell<ClockWake>,
    step: Cell<ClockWake>,
    #[cfg(not(target_arch = "wasm32"))]
    net: Cell<ClockWake>,
    slow: Cell<Option<(Instant, f64)>>,
    #[cfg(not(target_arch = "wasm32"))]
    rest: Cell<Option<f64>>,
}

fn tx_clock(now: f64, tx: &Tx) -> f64 {
    let clock = tx.clock();
    if clock.is_finite() && (!now.is_finite() || clock > now) { clock } else { now }
}

fn sync_clock(cell: &Cell<ClockWake>, key: WakeKey, want: Option<f64>, now: f64, tx: &mut Tx, confirmed: bool) {
    let want = want.filter(|due| due.is_finite()).map(|due| if due <= 0.0 { 0.0 } else { due });
    match (cell.get(), want) {
        (ClockWake::Idle, None) => {}
        (_, None) => {
            cell.set(if confirmed { ClockWake::Idle } else { ClockWake::NeedsCancel });
            tx.cancel_wake(key);
        }
        (ClockWake::Armed(prev), Some(due)) if prev == due.to_bits() && now.is_finite() && now < due => {}
        (_, Some(due)) => {
            cell.set(if confirmed { ClockWake::Armed(due.to_bits()) } else { ClockWake::MaybeArmed });
            tx.wake_at_key(key, due);
        }
    }
}

/// Arms `LAUNCH_ENGINE_WAKE_KEY` from `ready` (confirmed on the next `poll` if `Tx` was discarded).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn arm_engine(launch: &Launch, since: f64, tx: &mut Tx) {
    sync_clock(&launch.wakes.engine, LAUNCH_ENGINE_WAKE_KEY, Some(since + ENGINE_FETCH_LATEST.as_secs_f64()), tx_clock(since, tx), tx, false);
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn sync_engine(launch: &Launch, want: Option<f64>, now: f64, tx: &mut Tx) {
    if want.is_none() && launch.wakes.engine.get() == ClockWake::Idle { return; }
    sync_clock(&launch.wakes.engine, LAUNCH_ENGINE_WAKE_KEY, want, tx_clock(now, tx), tx, true);
}

fn is_pollable(s: &App, id: &str, is_live: bool) -> bool {
    if is_live { s.checkout.keys_untracked_ref().any(|k| k.as_str() == id) } else { id == s.checkout.active_untracked().as_str() }
}

/// Reconciles `LAUNCH_STEP_WAKE_KEY` to the earliest finite `Phase::Offline` retry deadline across
/// pollable servers (retaining due entries so a sibling poll cannot cancel an unprocessed retry).
pub(super) fn sync_step(s: &App, tx: &mut Tx, confirmed: bool) {
    let (launch, clock) = (Tracked::untracked(&s.launch), tx_clock(*s.clock, tx));
    let is_live = matches!(*Tracked::untracked(&s.source), Source::Live { .. });
    let want = (is_live && crate::attended())
        .then(|| launch.phases.iter().filter_map(|(id, phase)| match phase {
            Phase::Offline { retry_at, .. } if retry_at.is_finite() && is_pollable(s, id, is_live) => Some(*retry_at),
            _ => None,
        }).min_by(f64::total_cmp))
        .flatten();
    sync_clock(&launch.wakes.step, LAUNCH_STEP_WAKE_KEY, want, clock, tx, confirmed);
}

pub(super) fn sync_step_if_needed(s: &App, tx: &mut Tx) {
    let launch = Tracked::untracked(&s.launch);
    let active_offline = matches!(launch.phase(crate::servers::runtime::active(s).as_str()), Some(Phase::Offline { retry_at, .. }) if retry_at.is_finite());
    if launch.wakes.step.get() != ClockWake::Idle || active_offline { sync_step(s, tx, true); }
}

/// Reconciles `LAUNCH_SLOW_WAKE_KEY` to the earliest accepted-probe slow-link deadline for a
/// pollable server still in `Link::Online | Link::Connecting` (retaining due entries until that
/// server transitions via `Event::FirstReadsSlow`, so a sibling poll cannot cancel it mid-turn).
pub(super) fn sync_slow(s: &App, now: Instant, tx: &mut Tx) {
    let (launch, links) = (Tracked::untracked(&s.launch), Tracked::untracked(&s.services.server_links));
    let is_live = matches!(*Tracked::untracked(&s.source), Source::Live { .. });
    let want = launch.phases.iter().filter_map(|(id, phase)| match phase {
        Phase::Probing { again: None, accepted, .. } => {
            let at = *accepted.get()?;
            (is_pollable(s, id, is_live) && matches!(links.state(id), Link::Online | Link::Connecting)).then_some(at + FIRST_PATIENCE)
        }
        _ => None,
    }).min();
    let clock = tx.clock();
    match (launch.wakes.slow.get(), want) {
        (None, None) => {}
        (Some(_), None) => { launch.wakes.slow.set(None); tx.cancel_wake(LAUNCH_SLOW_WAKE_KEY); }
        (Some((prev, clk)), Some(due)) if prev == due && now < due && clock.is_finite() && clock + 0.005 < clk => {}
        (_, Some(due)) => {
            let left = due.saturating_duration_since(now);
            launch.wakes.slow.set(Some((due, clock + left.as_secs_f64())));
            tx.wake_after_key(LAUNCH_SLOW_WAKE_KEY, left);
        }
    }
}

pub(super) fn sync_slow_if_armed(s: &App, tx: &mut Tx) {
    if Tracked::untracked(&s.launch).wakes.slow.get().is_some() { sync_slow(s, Instant::now(), tx); }
}

/// Reconciles `LAUNCH_REST_WAKE_KEY` with the remaining delay returned by `windows::open_rest`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn sync_rest(launch: &Launch, after: Option<Duration>, tx: &mut Tx) {
    let Some(after) = after else {
        if launch.wakes.rest.replace(None).is_some() { tx.cancel_wake(LAUNCH_REST_WAKE_KEY); }
        return;
    };
    let (clock, next) = (tx.clock(), tx.clock() + after.as_secs_f64());
    if !after.is_zero() && clock.is_finite() && let Some(armed) = launch.wakes.rest.get() && clock < armed && armed <= next { return; }
    launch.wakes.rest.set(Some(if next.is_finite() { next } else { clock }));
    tx.wake_after_key(LAUNCH_REST_WAKE_KEY, after);
}

/// `--harness-network-change <secs>`: the OS's network change or wake, stood in for once (`network::simulate`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn harness_network_change(s: &App, tx: &mut Tx) {
    static AT: OnceLock<Option<f64>> = OnceLock::new();
    static DONE: AtomicBool = AtomicBool::new(false);
    let Some(at) = *AT.get_or_init(|| crate::arg("--harness-network-change").and_then(|v| v.parse::<f64>().ok()).filter(|t| t.is_finite())) else { return };
    let (launch, clock) = (Tracked::untracked(&s.launch), tx_clock(*s.clock, tx));
    if DONE.load(Ordering::Relaxed) {
        if launch.wakes.net.get() != ClockWake::Idle { sync_clock(&launch.wakes.net, LAUNCH_NET_WAKE_KEY, None, clock, tx, true); }
        return;
    }
    if *s.clock + 1e-9 < at { sync_clock(&launch.wakes.net, LAUNCH_NET_WAKE_KEY, Some(at), clock, tx, true); return; }
    DONE.store(true, Ordering::Relaxed);
    sync_clock(&launch.wakes.net, LAUNCH_NET_WAKE_KEY, None, clock, tx, true);
    rune::marks::mark("harness.network_change");
    super::network::simulate();
}
