//! Standalone per-tab unthrottle hold state machine (30 s idle cooldown) and keyed wake handle
//! for the `/in-app` `browse` bridge.
//!
//! Keeps background CEF OSR tabs awake while `browse` opens them, runs CDP commands (so `click`
//! and `fill` get `input_fps::boost` instead of stalling at 1 FPS), or holds `keepVisible: true`,
//! then returns idle tabs to `was_hidden(1)` / 1 FPS once the cooldown expires.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune::time::Instant;
use rune::{Tx, WakeKey};
use rustc_hash::FxHashSet;

use super::BrowseHost;

/// Idle rendering cooldown after the last agent tab open or CDP command.
pub const COOLDOWN: Duration = Duration::from_secs(30);
/// Minimum wake floor to avoid spinning on near-due deadlines.
const WAKE_FLOOR: Duration = Duration::from_millis(10);

/// Unique even [`WakeKey`] allocator in `0x0600_BRWS_...` (disjoint from `0x0600_BRPC_...`,
/// `0x0700_...`, and odd `| 1` `cold_pack` keys).
static NEXT_BROWSE_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0600_4252_5753_0000);

/// Explicit hold lifecycle for one browser tab driven by the `/in-app` bridge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HoldState {
    #[default]
    Idle,
    Active,
    Cooldown { until: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldEvent {
    Sync { ongoing: bool, touched: bool, now: Instant },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HoldEffects {
    pub set_unthrottled: Option<bool>,
    pub wake_at: Option<Instant>,
}

/// Pure transition function for [`HoldState`].
pub fn step(state: &mut HoldState, event: HoldEvent) -> HoldEffects {
    let HoldEvent::Sync { ongoing, touched, now } = event;
    match (*state, ongoing, touched) {
        (HoldState::Idle, true, _) => {
            *state = HoldState::Active;
            HoldEffects { set_unthrottled: Some(true), wake_at: None }
        }
        (HoldState::Active, true, _) => HoldEffects::default(),
        (HoldState::Cooldown { .. }, true, _) => {
            *state = HoldState::Active;
            HoldEffects::default()
        }
        (HoldState::Idle, false, true) => {
            let until = now + COOLDOWN;
            *state = HoldState::Cooldown { until };
            HoldEffects { set_unthrottled: Some(true), wake_at: Some(until) }
        }
        (HoldState::Active | HoldState::Cooldown { .. }, false, true) => {
            let until = now + COOLDOWN;
            *state = HoldState::Cooldown { until };
            HoldEffects { set_unthrottled: None, wake_at: Some(until) }
        }
        (HoldState::Idle, false, false) => HoldEffects::default(),
        (HoldState::Active, false, false) => {
            let until = now + COOLDOWN;
            *state = HoldState::Cooldown { until };
            HoldEffects { set_unthrottled: None, wake_at: Some(until) }
        }
        (HoldState::Cooldown { until }, false, false) if now >= until => {
            *state = HoldState::Idle;
            HoldEffects { set_unthrottled: Some(false), wake_at: None }
        }
        (HoldState::Cooldown { until }, false, false) => {
            HoldEffects { set_unthrottled: None, wake_at: Some(until) }
        }
    }
}

/// Explicit timer-arming state so each deadline is scheduled once on `Tx` without busy-polling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WakeState {
    #[default]
    Idle,
    Armed { requested_due: Instant, armed_at: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WakeEffect {
    None,
    Arm(Duration),
    Cancel,
}

fn step_wake(state: &mut WakeState, now: Instant, want: Option<Instant>) -> WakeEffect {
    match (*state, want) {
        (WakeState::Idle, None) => WakeEffect::None,
        (WakeState::Armed { .. }, None) => {
            *state = WakeState::Idle;
            WakeEffect::Cancel
        }
        (WakeState::Armed { requested_due, armed_at }, Some(at)) if armed_at > now => {
            if armed_at <= at || requested_due <= at {
                return WakeEffect::None;
            }
            let delay = at.saturating_duration_since(now).max(WAKE_FLOOR);
            let candidate = now + delay;
            if armed_at <= candidate {
                *state = WakeState::Armed { requested_due: requested_due.min(at), armed_at };
                WakeEffect::None
            } else {
                *state = WakeState::Armed { requested_due: at, armed_at: candidate };
                WakeEffect::Arm(delay)
            }
        }
        (_, Some(at)) => {
            let delay = at.saturating_duration_since(now).max(WAKE_FLOOR);
            *state = WakeState::Armed { requested_due: at, armed_at: now + delay };
            WakeEffect::Arm(delay)
        }
    }
}

/// Per-window keyed wake handle (`Cell`: zero tracked slot bumps).
pub(super) struct BrowseWakeHandle {
    key: WakeKey,
    state: Cell<WakeState>,
}

impl Default for BrowseWakeHandle {
    fn default() -> Self {
        Self {
            key: WakeKey::new(NEXT_BROWSE_WAKE_KEY.fetch_add(2, Ordering::Relaxed)),
            state: Cell::new(WakeState::Idle),
        }
    }
}

impl BrowseWakeHandle {
    pub fn sync(&self, now: Instant, want: Option<Instant>, tx: &mut Tx) {
        let mut st = self.state.get();
        let eff = step_wake(&mut st, now, want);
        self.state.set(st);
        match eff {
            WakeEffect::None => {}
            WakeEffect::Arm(delay) => tx.wake_after_key(self.key, delay),
            WakeEffect::Cancel => tx.cancel_wake(self.key),
        }
    }

    pub fn is_armed(&self) -> bool {
        matches!(self.state.get(), WakeState::Armed { .. })
    }
}

/// Tracks per-tab [`HoldState`] entries for one window's `/in-app` bridge.
#[derive(Default)]
pub(super) struct BrowseHoldManager {
    states: BTreeMap<u64, HoldState>,
    touched: Vec<u64>,
}

impl BrowseHoldManager {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.states.is_empty() && self.touched.is_empty()
    }

    /// Earliest cooldown deadline currently tracked, if any.
    pub fn next_wake(&self) -> Option<Instant> {
        self.states
            .values()
            .filter_map(|s| match *s {
                HoldState::Cooldown { until } => Some(until),
                HoldState::Idle | HoldState::Active => None,
            })
            .min()
    }

    /// True when `sync` has pending work (a touch, an `Active` tab, or an expired cooldown).
    pub fn has_due_work(&self, now: Instant) -> bool {
        if !self.touched.is_empty() {
            return true;
        }
        self.states.values().any(|s| match *s {
            HoldState::Cooldown { until } => now >= until,
            HoldState::Active => true,
            HoldState::Idle => false,
        })
    }

    pub fn note_touched(&mut self, tab_id: u64) {
        if !self.touched.contains(&tab_id) {
            self.touched.push(tab_id);
        }
    }

    pub fn remove(&mut self, tab_id: u64) -> bool {
        self.touched.retain(|&id| id != tab_id);
        self.states.remove(&tab_id).is_some()
    }

    pub fn drain_all(&mut self) -> Vec<u64> {
        let mut ids: Vec<u64> = std::mem::take(&mut self.states).into_keys().collect();
        for id in self.touched.drain(..) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }
}

/// Synchronously unthrottles `tab_id` ahead of a tab open or CDP call and marks it touched so the
/// 30 s cooldown begins once in-flight work completes.
pub(super) fn acquire_now(app: &mut dyn BrowseHost, tab_id: u64) {
    app.browser_mut().host.set_tab_unthrottled(tab_id, true);
    app.browse_mut().holds.note_touched(tab_id);
}

/// Releases `tab_id`'s hold immediately and re-throttles it if still open.
pub(super) fn release_now(app: &mut dyn BrowseHost, tab_id: u64) {
    let had = app.browse_mut().holds.remove(tab_id);
    if had && app.browser_untracked().host.tab(tab_id).is_some() {
        app.browser_mut().host.set_tab_unthrottled(tab_id, false);
    }
}

/// Releases every active/cooldown hold (relay disconnect or window close).
pub(super) fn clear_all(app: &mut dyn BrowseHost) {
    if app.browse_untracked().holds.is_empty() {
        return;
    }
    let ids = app.browse_mut().holds.drain_all();
    for id in ids {
        if app.browser_untracked().host.tab(id).is_some() {
            app.browser_mut().host.set_tab_unthrottled(id, false);
        }
    }
}

/// Steps all tracked/ongoing/touched tab holds and returns the earliest cooldown deadline.
pub(super) fn sync(app: &mut dyn BrowseHost, now: Instant) -> Option<Instant> {
    let mut ongoing: FxHashSet<u64> = FxHashSet::default();
    {
        let st = app.browse_untracked();
        for p in &st.pending_cdp {
            ongoing.insert(p.tab_id);
        }
        for o in &st.pending_opens {
            if let Some(tid) = o.opened_tab_id {
                ongoing.insert(tid);
            }
        }
        for (&tid, owned) in &st.owned_tabs {
            if owned.keep_visible {
                ongoing.insert(tid);
            }
        }
        if st.holds.is_empty() && ongoing.is_empty() {
            return None;
        }
        // Fast path: avoid mutating `BROWSE_BRIDGE` when every hold is already steady.
        if st.holds.touched.is_empty() {
            let host = &app.browser_untracked().host;
            let steady = ongoing.iter().all(|id| st.holds.states.get(id) == Some(&HoldState::Active))
                && st.holds.states.iter().all(|(id, &state)| {
                    host.tab(*id).is_some()
                        && match (state, ongoing.contains(id)) {
                            (HoldState::Active, true) => true,
                            (HoldState::Cooldown { until }, false) => now < until,
                            _ => false,
                        }
                });
            if steady {
                return st.holds.next_wake();
            }
        }
    }

    let mut mgr = std::mem::take(&mut app.browse_mut().holds);
    let touched: FxHashSet<u64> = mgr.touched.drain(..).collect();
    {
        let host = &app.browser_untracked().host;
        mgr.states.retain(|&id, _| host.tab(id).is_some());
        ongoing.retain(|&id| host.tab(id).is_some());
    }
    let mut all_tabs: Vec<u64> = mgr.states.keys().copied().collect();
    for &id in ongoing.iter().chain(touched.iter()) {
        if app.browser_untracked().host.tab(id).is_some() && !all_tabs.contains(&id) {
            all_tabs.push(id);
        }
    }

    let mut updates: Vec<(u64, bool)> = Vec::new();
    let mut earliest: Option<Instant> = None;
    for id in all_tabs {
        let state = mgr.states.entry(id).or_default();
        let eff = step(
            state,
            HoldEvent::Sync {
                ongoing: ongoing.contains(&id),
                touched: touched.contains(&id),
                now,
            },
        );
        if let Some(active) = eff.set_unthrottled {
            updates.push((id, active));
        }
        if let Some(w) = eff.wake_at {
            earliest = Some(earliest.map_or(w, |cur| cur.min(w)));
        }
        if *state == HoldState::Idle {
            mgr.states.remove(&id);
        }
    }
    app.browse_mut().holds = mgr;
    for (id, active) in updates {
        app.browser_mut().host.set_tab_unthrottled(id, active);
    }
    earliest
}
