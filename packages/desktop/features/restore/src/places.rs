//! Where each of the window's sessions was being read, and which rows its reader opened or shut,
//! kept in the window's own rows (`rune.timeline`) so a relaunch draws them there in the session's
//! first frame, never as a jump after it: the rows are in the boot record, read as the window is
//! built ([`crate::restore_ui`]), and the place is put back in the first commit whose transcript
//! has its row (`Ends::land`): the boot preview's, which starts at the place's turn when it fits
//! ([`crate::preview`]), or a page's, the timeline holding its loading look until then
//! (`session_view::returning`).
//!
//! Written once a change has held still for [`SETTLE`] (a scroll writes when it stops, not per
//! frame), through the kill-safe tier like every window row. A session read at its end keeps no
//! place. The disclosures keep the [`OPENED`] most recently toggled. Desktop keeps a detached
//! timeline only while the app runs (`session/timeline/cache.ts`).

use std::cell::Cell;
use std::collections::HashMap;

use rune::Tx;
use serde_json::{Map, Value, json};
use opencode_ui::scroller::Place;

use crate::{RestoreHost, RestoreRoute};

const KEY: &str = "rune.timeline";
/// How long a change holds still before it's written.
const SETTLE: f64 = 0.25;
/// Minimum interval between active-scroll `Recall` samples while the shown session is detached.
/// Well under `SETTLE` (0.25 s) so settle timing stays crisp without polling `Recall` at 165 Hz.
const SAMPLE_INTERVAL: f64 = 0.10;
/// How many opened or shut rows the window keeps.
const OPENED: usize = 200;

/// Debounce state for a pending persistence value waiting to hold still for a settle delay.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Settle<T> {
    #[default]
    Idle,
    /// Holding `value` unchanged since `since`; ready to persist once `now - since >= delay`.
    Waiting { value: T, since: f64 },
}

pub(crate) enum SettleEvent<T> {
    /// Current value matches what is already persisted (or was written immediately): reset to idle.
    Matched,
    /// Current value differs from what is persisted; arm or complete the settle delay.
    Changed { value: T, now: f64, delay: f64 },
}

pub(crate) enum SettleEffect<T> {
    None,
    /// Wait until this clock timestamp before polling again.
    WakeAt(f64),
    /// The value held still for `delay`: persist it now.
    Ready(T),
}

impl<T: PartialEq> Settle<T> {
    pub(crate) fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    /// Read-only check for the hot path: returns `Some(wake_at)` when already waiting on the same
    /// value and `delay` has not elapsed yet, so callers avoid mutating `Tracked` state.
    pub(crate) fn wake_if(&self, same: impl FnOnce(&T) -> bool, now: f64, delay: f64) -> Option<f64> {
        match self {
            Self::Waiting { value, since } if same(value) && now - *since + 1e-9 < delay => Some(*since + delay),
            _ => None,
        }
    }

    pub(crate) fn step(&mut self, event: SettleEvent<T>) -> SettleEffect<T> {
        match (std::mem::take(self), event) {
            (_, SettleEvent::Matched) => SettleEffect::None,
            (Self::Waiting { value: prev, since }, SettleEvent::Changed { value, now, delay }) if prev == value => {
                if now - since + 1e-9 >= delay {
                    SettleEffect::Ready(value)
                } else {
                    *self = Self::Waiting { value: prev, since };
                    SettleEffect::WakeAt(since + delay)
                }
            }
            (_, SettleEvent::Changed { value, now, delay }) => {
                *self = Self::Waiting { value, since: now };
                SettleEffect::WakeAt(now + delay)
            }
        }
    }
}

/// What the window last wrote, and the change waiting to hold still.
#[derive(Default)]
pub struct Kept {
    written: Option<Value>,
    candidate: Settle<Value>,
    /// The toggled disclosures, oldest toggle first, for keeping the newest [`OPENED`].
    order: Vec<String>,
    /// Exact `(route_ver, tabs_ver, ends_ver, expanded_ver)` when the currently routed session is
    /// not detached (`shown_detached == false`), matching `written` (when `candidate` is idle) or
    /// `candidate`'s pending value. `Cell` allows promoting unchanged stamps without mutating the
    /// tracked slot.
    clean_stamp: Cell<Option<(u64, u64, u64, u64)>>,
    /// Last `(route_ver, tabs_ver, ends_ver, expanded_ver)` for which `last_places` captured all
    /// open tabs (so inactive detached tabs can keep their cached places while only the active
    /// detached session is re-sampled).
    last_struct_stamp: Cell<Option<(u64, u64, u64, u64)>>,
    /// Clock timestamp of the most recent active detached `Recall` sample.
    last_sample_at: Cell<Option<f64>>,
    /// Last evaluated raw `timeline_places` snapshot for read-only comparison when the shown
    /// session is detached or the host does not supply version stamps.
    last_places: Option<Vec<Place>>,
    /// Tracked `expanded` version matching `last_opened` when the host supplies version stamps.
    last_expanded_ver: Option<u64>,
    /// Last evaluated raw `touched_expanded` snapshot when the host omits version stamps.
    last_touched: Option<Vec<(String, bool)>>,
    /// Cached `opened` JSON array matching `last_expanded_ver` / `last_touched` and `order`.
    last_opened: Option<Vec<Value>>,
    /// Last settle wake timestamp armed via `tx.wake_at`, avoiding duplicate wakes per poll.
    wake_armed: Cell<Option<f64>>,
}

impl Kept {
    fn record_stamp(&self, clean: Option<(u64, u64, u64, u64)>, structural: Option<(u64, u64, u64, u64)>, now: f64) {
        self.clean_stamp.set(clean);
        self.last_struct_stamp.set(structural);
        self.last_sample_at.set(Some(now));
    }

    fn record_snapshot(
        &mut self,
        places: Vec<Place>,
        expanded_ver: Option<u64>,
        touched: Option<Vec<(String, bool)>>,
        opened: Vec<Value>,
    ) {
        self.last_places = Some(places);
        self.last_expanded_ver = expanded_ver;
        self.last_touched = touched;
        self.last_opened = Some(opened);
    }

    fn clear_cache(&mut self) {
        self.clean_stamp.set(None);
        self.last_struct_stamp.set(None);
        self.last_sample_at.set(None);
        self.last_places = None;
        self.last_expanded_ver = None;
        self.last_touched = None;
        self.last_opened = None;
        self.wake_armed.set(None);
    }
}

/// As the window is built: its sessions' places and opened rows from its rows, and the
/// shown session's place due in the first commit.
pub fn restore_places(host: &mut dyn RestoreHost) {
    let window_id = host.window_id().to_owned();
    if window_id.is_empty() {
        return;
    }
    let Some(v) = host
        .storage_window_rows(&window_id)
        .get(KEY)
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
    else {
        return;
    };
    let places: Vec<Place> = v["places"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(session, p)| {
            Some(Place {
                session: session.clone(),
                row: p[0].as_str()?.to_owned(),
                at: p[1].as_f64()? as f32,
                far: p[2].as_bool().unwrap_or(false),
            })
        })
        .collect();
    let touched: Vec<(String, bool)> = v["opened"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| Some((d[0].as_str()?.to_owned(), d[1].as_bool()?)))
        .collect();
    host.kept_places_mut().order = touched.iter().map(|(k, _)| k.clone()).collect();
    host.restore_expanded(touched);
    host.restore_places(places);
    if let RestoreRoute::Session { id, .. } = host.route() {
        host.reopen_place(&id);
    }
    let kept = host.kept_places_mut();
    kept.written = Some(v);
    kept.clear_cache();
}

/// Puts session `id`'s place back in this commit if its transcript has the place's row
/// (`session_view::returning`); false while the row hasn't come.
pub fn land_place(host: &mut dyn RestoreHost, id: &str, tx: &mut Tx) -> bool {
    let Some(row) = host.place_due_row(id).map(str::to_owned) else { return false };
    if !host.timeline_has_row(id, &row) {
        return false;
    }
    host.land_place(id, tx);
    true
}

/// Each poll: the shown session's place lands in the first commit its timeline shows in, and
/// a change to the window's places or opened rows is written once it has held still. True
/// when the timeline changes: its place landed or was given up, so its rows show.
pub fn poll_places(host: &mut dyn RestoreHost, now: f64, tx: &mut Tx) -> bool {
    let changed = poll_due(host, now, tx);
    write_places(host, now, tx);
    changed
}

fn poll_due(host: &mut dyn RestoreHost, now: f64, tx: &mut Tx) -> bool {
    let Some(id) = host.active_session_id().filter(|id| host.place_due(id)).map(str::to_owned) else {
        return false;
    };
    // The place lands in the first commit whose transcript has its row; until then the
    // timeline holds its loading look and older pages are read on up to it, and a row
    // that never comes is given up (`session_view::returning`).
    if land_place(host, &id, tx) {
        return true;
    }
    if host.wait_place(&id, now) {
        host.read_toward_place(&id, tx);
        tx.wake_at(now + 0.25);
        return false;
    }
    true
}

fn arm_wake(slot: &Cell<Option<f64>>, tx: &mut Tx, now: f64, at: f64) {
    if let Some(prev) = slot.get()
        && prev > now + 1e-9
        && prev <= at + 1e-9
    {
        return;
    }
    slot.set(Some(at));
    tx.wake_at(at);
}

fn same_place(x: &Place, y: &Place) -> bool {
    x.session == y.session && x.row == y.row && x.at.to_bits() == y.at.to_bits() && x.far == y.far
}

fn same_places(a: &[Place], b: &[Place]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_place(x, y))
}

fn collect_places(host: &dyn RestoreHost) -> Vec<Place> {
    let shown = host.active_session_id();
    let tab_ids = host.session_tab_ids();
    let extra = shown.filter(|s| !tab_ids.iter().any(|t| t == s));
    let sessions: Vec<&str> = tab_ids.iter().map(String::as_str).chain(extra).collect();
    host.timeline_places(&sessions)
}

fn build_opened(host: &mut dyn RestoreHost, touched_vec: Vec<(String, bool)>) -> Vec<Value> {
    let touched: HashMap<String, bool> = touched_vec.into_iter().collect();
    let order_dirty = {
        let order = &host.kept_places().order;
        order.iter().any(|k| !touched.contains_key(k)) || touched.keys().any(|k| !order.contains(k))
    };
    if order_dirty {
        let order = &mut host.kept_places_mut().order;
        order.retain(|k| touched.contains_key(k));
        let mut fresh: Vec<&String> = touched.keys().filter(|k| !order.contains(k)).collect();
        fresh.sort();
        order.extend(fresh.into_iter().cloned());
    }
    let order = &host.kept_places().order;
    let from = order.len().saturating_sub(OPENED);
    order[from..].iter().filter_map(|k| touched.get(k).map(|&v| json!([k, v]))).collect()
}

fn write_places(host: &mut dyn RestoreHost, now: f64, tx: &mut Tx) {
    if !host.persists() || host.window_id().is_empty() {
        return;
    }
    let stamp = host.places_stamp();
    let struct_stamp = stamp.map(|(rv, tv, ev, xv, _)| (rv, tv, ev, xv));
    let clean_stamp = match stamp {
        Some((rv, tv, ev, xv, false)) => Some((rv, tv, ev, xv)),
        _ => None,
    };
    if let Some(cs) = clean_stamp {
        let kept = host.kept_places();
        if kept.written.is_some() && kept.clean_stamp.get() == Some(cs) {
            if kept.candidate.is_idle() {
                return;
            }
            if let Some(at) = kept.candidate.wake_if(|_| true, now, SETTLE) {
                arm_wake(&kept.wake_armed, tx, now, at);
                return;
            }
        }
    }
    // Inactive background tabs cannot scroll while unmounted. When the shown session is detached
    // and structural versions (route, tabs, ends, expanded) are unchanged, throttle re-sampling
    // and inspect ONLY the shown session, keeping cached places for inactive detached tabs.
    let mut active_only_places: Option<Vec<Place>> = None;
    if let Some((rv, tv, ev, xv, true)) = stamp
        && let Some(shown_id) = host.active_session_id()
    {
        let kept = host.kept_places();
        if kept.written.is_some()
            && kept.last_struct_stamp.get() == Some((rv, tv, ev, xv))
            && kept.last_expanded_ver == Some(xv)
            && kept.last_opened.is_some()
            && let Some(prev_places) = kept.last_places.as_deref()
        {
            if let Some(last_at) = kept.last_sample_at.get()
                && now - last_at + 1e-9 < SAMPLE_INTERVAL
            {
                let sample_due = last_at + SAMPLE_INTERVAL;
                if let Some(settle_at) = kept.candidate.wake_if(|_| true, now, SETTLE) {
                    arm_wake(&kept.wake_armed, tx, now, sample_due.min(settle_at));
                    return;
                }
                if kept.candidate.is_idle() {
                    arm_wake(&kept.wake_armed, tx, now, sample_due);
                    return;
                }
            }
            kept.last_sample_at.set(Some(now));
            let cur_shown = host.timeline_places(&[shown_id]).into_iter().next();
            let prev_idx = prev_places.iter().position(|p| p.session == shown_id);
            let unchanged = match (prev_idx.map(|i| &prev_places[i]), cur_shown.as_ref()) {
                (Some(a), Some(b)) => same_place(a, b),
                (None, None) => true,
                _ => false,
            };
            if unchanged {
                if kept.candidate.is_idle() {
                    return;
                }
                if let Some(at) = kept.candidate.wake_if(|_| true, now, SETTLE) {
                    arm_wake(&kept.wake_armed, tx, now, at);
                    return;
                }
                active_only_places = Some(prev_places.to_vec());
            } else {
                let mut updated = prev_places.to_vec();
                match (prev_idx, cur_shown) {
                    (Some(i), Some(p)) => updated[i] = p,
                    (Some(i), None) => {
                        updated.remove(i);
                    }
                    (None, Some(p)) => updated.push(p),
                    (None, None) => {}
                }
                active_only_places = Some(updated);
            }
        }
    }
    let places_raw = active_only_places.unwrap_or_else(|| collect_places(host));
    let expanded_ver = stamp.map(|(_, _, _, xv, _)| xv);
    let (expanded_same, touched_raw) = match expanded_ver {
        Some(xv) => {
            let kept = host.kept_places();
            (kept.last_expanded_ver == Some(xv) && kept.last_opened.is_some(), None)
        }
        None => {
            let touched = host.touched_expanded();
            let kept = host.kept_places();
            let same = kept.last_touched.as_deref() == Some(touched.as_slice()) && kept.last_opened.is_some();
            (same, Some(touched))
        }
    };
    {
        let kept = host.kept_places();
        if kept.written.is_some()
            && expanded_same
            && kept.last_places.as_deref().is_some_and(|prev| same_places(prev, &places_raw))
        {
            if kept.candidate.is_idle() {
                kept.record_stamp(clean_stamp, struct_stamp, now);
                return;
            }
            if let Some(at) = kept.candidate.wake_if(|_| true, now, SETTLE) {
                kept.record_stamp(clean_stamp, struct_stamp, now);
                arm_wake(&kept.wake_armed, tx, now, at);
                return;
            }
        }
    }
    let opened = if expanded_same {
        host.kept_places().last_opened.clone().unwrap_or_default()
    } else {
        let touched_vec = touched_raw.clone().unwrap_or_else(|| host.touched_expanded());
        build_opened(host, touched_vec)
    };
    let places_map: Map<String, Value> = places_raw
        .iter()
        .map(|p| (p.session.clone(), json!([p.row, p.at, p.far])))
        .collect();
    let mut obj = Map::with_capacity(2);
    obj.insert("places".into(), Value::Object(places_map));
    obj.insert("opened".into(), Value::Array(opened.clone()));
    let value = Value::Object(obj);
    // A window with nothing kept writes nothing until it has something.
    let empty_unwritten = host.kept_places().written.is_none() && places_raw.is_empty() && opened.is_empty();
    if empty_unwritten {
        let kept = host.kept_places_mut();
        if !kept.candidate.is_idle() {
            kept.candidate.step(SettleEvent::Matched);
        }
        kept.written = Some(value);
        kept.record_stamp(clean_stamp, struct_stamp, now);
        kept.record_snapshot(places_raw, expanded_ver, touched_raw, opened);
        kept.wake_armed.set(None);
        return;
    }
    if host.kept_places().written.as_ref() == Some(&value) {
        let kept = host.kept_places_mut();
        if !kept.candidate.is_idle() {
            kept.candidate.step(SettleEvent::Matched);
        }
        kept.record_stamp(clean_stamp, struct_stamp, now);
        kept.record_snapshot(places_raw, expanded_ver, touched_raw, opened);
        kept.wake_armed.set(None);
        return;
    }
    if let Some(at) = host.kept_places().candidate.wake_if(|v| *v == value, now, SETTLE) {
        let kept = host.kept_places_mut();
        kept.record_stamp(clean_stamp, struct_stamp, now);
        kept.record_snapshot(places_raw, expanded_ver, touched_raw, opened);
        arm_wake(&kept.wake_armed, tx, now, at);
        return;
    }
    match host.kept_places_mut().candidate.step(SettleEvent::Changed { value, now, delay: SETTLE }) {
        SettleEffect::Ready(value) => {
            crate::doc::save_window_key(host, KEY, &value);
            let kept = host.kept_places_mut();
            kept.written = Some(value);
            kept.record_stamp(clean_stamp, struct_stamp, now);
            kept.record_snapshot(places_raw, expanded_ver, touched_raw, opened);
            kept.wake_armed.set(None);
            // The boot preview follows the place to its turn, so a launch after a crash
            // draws it in its first frame too.
            crate::preview::preview_place(host);
        }
        SettleEffect::WakeAt(at) => {
            let kept = host.kept_places_mut();
            kept.record_stamp(clean_stamp, struct_stamp, now);
            kept.record_snapshot(places_raw, expanded_ver, touched_raw, opened);
            arm_wake(&kept.wake_armed, tx, now, at);
        }
        SettleEffect::None => {}
    }
}
