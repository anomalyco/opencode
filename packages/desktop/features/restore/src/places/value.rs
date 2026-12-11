//! Reading and comparing the window's places and opened rows: their stamps, the value written to
//! `rune.timeline`, and the wakes that follow.

use std::cell::Cell;
use std::collections::HashMap;

use opencode_ui::scroller::Place;
use rune::Tx;
use serde_json::{Map, Value, json};

use super::OPENED;
use crate::RestoreHost;

pub(super) type StructStamp = (u64, u64, u64, u64);

pub(super) fn split_stamp(stamp: Option<(u64, u64, u64, u64, bool)>) -> (Option<StructStamp>, Option<StructStamp>) {
    let structural = stamp.map(|(rv, tv, ev, xv, _)| (rv, tv, ev, xv));
    let clean = match stamp {
        Some((rv, tv, ev, xv, false)) => Some((rv, tv, ev, xv)),
        _ => None,
    };
    (structural, clean)
}

pub(super) fn check_expanded(host: &dyn RestoreHost, expanded_ver: Option<u64>) -> (bool, Option<Vec<(String, bool)>>) {
    match expanded_ver {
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
    }
}

pub(super) fn resolve_opened(host: &mut dyn RestoreHost, expanded_same: bool, touched_raw: &Option<Vec<(String, bool)>>) -> Vec<Value> {
    if expanded_same {
        host.kept_places().last_opened.clone().unwrap_or_default()
    } else {
        let touched_vec = touched_raw.clone().unwrap_or_else(|| host.touched_expanded());
        build_opened(host, touched_vec)
    }
}

/// Rounds a timeline row offset to whole logical pixels so sub-pixel HiDPI / momentum tails
/// and `-0.0`/`+0.0` jitter do not trigger redundant `rune.timeline` writes.
pub(super) fn round_at(at: f32) -> i64 {
    if !at.is_finite() {
        return 0;
    }
    at.round().clamp(-1.0e9, 1.0e9) as i64
}

pub(super) fn same_place(x: &Place, y: &Place) -> bool {
    x.session == y.session && x.row == y.row && round_at(x.at) == round_at(y.at) && x.far == y.far
}

pub(super) fn same_places(a: &[Place], b: &[Place]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_place(x, y))
}

pub(super) fn build_places_value(places_raw: &[Place], opened: &[Value]) -> Value {
    let places_map: Map<String, Value> = places_raw
        .iter()
        .map(|p| (p.session.clone(), json!([p.row, round_at(p.at), p.far])))
        .collect();
    let mut obj = Map::with_capacity(2);
    obj.insert("places".into(), Value::Object(places_map));
    obj.insert("opened".into(), Value::Array(opened.to_vec()));
    Value::Object(obj)
}

pub(super) fn collect_places(host: &dyn RestoreHost) -> Vec<Place> {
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

pub(super) fn arm_wake(slot: &Cell<Option<f64>>, tx: &mut Tx, now: f64, at: f64) {
    if let Some(prev) = slot.get()
        && prev > now + 1e-9
        && prev <= at + 1e-9
    {
        return;
    }
    slot.set(Some(at));
    tx.wake_at(at);
}
