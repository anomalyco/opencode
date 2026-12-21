//! Reading and comparing the window's places and opened rows: their stamps, the value written to
//! `rune.timeline`, and the wakes that follow.

use std::cell::Cell;
use std::collections::HashMap;

use opencode_ui::scroller::Place;
use rune::Tx;
use serde_json::{Map, Value, json};

use super::OPENED;
use crate::RestoreHost;
use crate::wake::{RESTORE_PLACES_WAKE_KEY, arm_cell, cancel_cell};

pub(super) type StructStamp = (u64, u64, u64, u64, bool);

/// Rounds a timeline row offset to whole logical pixels so sub-pixel HiDPI / momentum tails
/// and `-0.0`/`+0.0` jitter do not trigger redundant `rune.timeline` writes.
pub fn round_at(at: f32) -> i64 {
    if !at.is_finite() {
        return 0;
    }
    at.round().clamp(-1.0e9, 1.0e9) as i64
}

pub(super) fn same_place(x: &Place, y: &Place) -> bool {
    x.session == y.session && x.row == y.row && round_at(x.at) == round_at(y.at) && x.far == y.far
}

pub(super) fn same_places(a: &[Place], b: &[Place]) -> bool {
    if a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.session == y.session) {
        return a.iter().zip(b).all(|(x, y)| same_place(x, y));
    }
    // A stored JSON object has no tab order, and two tabs may reference the same session.
    fn indexed(places: &[Place]) -> HashMap<&str, (&str, i64, bool)> {
        places
            .iter()
            .map(|p| (p.session.as_str(), (p.row.as_str(), round_at(p.at), p.far)))
            .collect()
    }
    indexed(a) == indexed(b)
}

pub(super) fn build_places_value(places_raw: &[Place], opened: &[(String, bool)]) -> Value {
    let places_map: Map<String, Value> = places_raw
        .iter()
        .map(|p| (p.session.clone(), json!([p.row, round_at(p.at), p.far])))
        .collect();
    let mut obj = Map::with_capacity(2);
    obj.insert("places".into(), Value::Object(places_map));
    obj.insert("opened".into(), json!(opened));
    Value::Object(obj)
}

pub(super) fn collect_places(host: &dyn RestoreHost) -> Vec<Place> {
    let shown = host.active_session_id();
    let tab_ids = host.session_tab_ids();
    let extra = shown.filter(|s| !tab_ids.iter().any(|t| t == s));
    let sessions: Vec<&str> = tab_ids.iter().map(String::as_str).chain(extra).collect();
    host.timeline_places(&sessions)
}

pub(super) fn opened_rows(
    order: &mut Vec<String>,
    touched_vec: Vec<(String, bool)>,
) -> Vec<(String, bool)> {
    let touched: HashMap<String, bool> = touched_vec.into_iter().collect();
    let order_dirty = {
        order.iter().any(|k| !touched.contains_key(k)) || touched.keys().any(|k| !order.contains(k))
    };
    if order_dirty {
        order.retain(|k| touched.contains_key(k));
        let mut fresh: Vec<&String> = touched.keys().filter(|k| !order.contains(k)).collect();
        fresh.sort();
        order.extend(fresh.into_iter().cloned());
    }
    let from = order.len().saturating_sub(OPENED);
    order[from..]
        .iter()
        .filter_map(|k| touched.get(k).map(|&v| (k.clone(), v)))
        .collect()
}

pub(super) fn arm_wake(slot: &Cell<Option<f64>>, tx: &mut Tx, now: f64, at: f64) {
    if !now.is_finite() {
        cancel_cell(slot, tx, RESTORE_PLACES_WAKE_KEY);
        return;
    }
    arm_cell(slot, tx, RESTORE_PLACES_WAKE_KEY, at);
}
