//! JSON persistence (`ui.json`) and the zero-allocation change stamp for `SideState`.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use serde_json::{Value, json};

use crate::{SESSION_PANES, SessionPane};
use crate::state::{SessionSideState, SideState, Visibility};
use crate::tabs::{ClosedSideTab, SessionTabState, SessionTabs, session_tab_pane};

const LEGACY_PERF_KEY: &str = "perf:main";

/// Removes legacy `perf:main` entries saved when `plugins/perf` lived in session panels so
/// upgrading users never see a stale tab key or an empty New tab side pane.
fn scrub_legacy_perf(tab_state: &mut SessionTabState, visibility: &mut Visibility) {
    let tabs = &mut tab_state.tabs;
    let had_perf_in_side = tabs
        .all
        .iter()
        .any(|k| k == LEGACY_PERF_KEY && session_tab_pane(tabs, k) != SessionPane::Bottom);
    tabs.all.retain(|k| k != LEGACY_PERF_KEY);
    tabs.panes.remove(LEGACY_PERF_KEY);
    if tabs.active.as_deref() == Some(LEGACY_PERF_KEY) {
        tabs.active = tabs.all.first().cloned();
    }
    let stale_panes: Vec<SessionPane> = tabs
        .selected
        .iter()
        .filter(|(_, k)| k.as_str() == LEGACY_PERF_KEY)
        .map(|(&pane, _)| pane)
        .collect();
    for pane in stale_panes {
        match tabs.all.iter().find(|k| session_tab_pane(tabs, k) == pane).cloned() {
            Some(next) => {
                tabs.selected.insert(pane, next);
            }
            None => {
                tabs.selected.remove(&pane);
            }
        }
    }
    if tab_state.preview.as_deref() == Some(LEGACY_PERF_KEY) {
        tab_state.preview = None;
    }
    if had_perf_in_side && !tabs.all.iter().any(|k| session_tab_pane(tabs, k) != SessionPane::Bottom) {
        *visibility = Visibility::Unseen;
    }
}

impl SessionSideState {
    pub fn to_json(&self) -> Value {
        let closed: Vec<Value> = self.closed.iter().map(ClosedSideTab::to_json).collect();
        json!({
            "open": self.visibility.open(),
            "bottomOpen": self.bottom_open,
            "tabState": self.tab_state.to_json(),
            "closed": closed,
            "sessionWidth": self.session_width,
            "splitRatio": self.split_ratio,
            "bottomHeight": self.bottom_height,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let finite = |key: &str| v[key].as_f64().map(|n| n as f32).filter(|n| n.is_finite());
        let mut visibility = if v["open"].as_bool().unwrap_or(false) { Visibility::Shown } else { Visibility::Unseen };
        let mut tab_state = SessionTabState::from_json(&v["tabState"]);
        scrub_legacy_perf(&mut tab_state, &mut visibility);
        Self {
            visibility,
            bottom_open: v["bottomOpen"].as_bool().unwrap_or(true),
            tab_state,
            closed: v["closed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(ClosedSideTab::from_json)
                // Scrub legacy `perf:main` entries saved before `plugins/perf` moved to global
                // window slots, so hidden diagnostics never linger.
                .filter(|c| c.key != LEGACY_PERF_KEY)
                .collect(),
            session_width: finite("sessionWidth"),
            split_ratio: finite("splitRatio"),
            bottom_height: finite("bottomHeight"),
        }
    }
}

/// Hashes every field serialized by [`SessionSideState::to_json`] in a deterministic,
/// zero-allocation order (exhaustive destructuring forces compilation to fail if a field is added).
fn hash_session_side_entry(session_key: &str, st: &SessionSideState, h: &mut impl Hasher) {
    let SessionSideState {
        visibility,
        bottom_open,
        tab_state: SessionTabState {
            tabs: SessionTabs { active, all, panes, selected },
            preview,
        },
        closed,
        session_width,
        split_ratio,
        bottom_height,
    } = st;
    session_key.hash(h);
    visibility.open().hash(h);
    bottom_open.hash(h);
    active.hash(h);
    all.hash(h);
    panes.len().hash(h);
    let (mut panes_sum_a, mut panes_sum_b, mut panes_xor) = (0u64, 0u64, 0u64);
    for (pk, pane) in panes {
        let mut ph = DefaultHasher::new();
        pk.hash(&mut ph);
        pane.name().hash(&mut ph);
        let a = ph.finish();
        1u8.hash(&mut ph);
        let b = ph.finish();
        panes_sum_a = panes_sum_a.wrapping_add(a);
        panes_sum_b = panes_sum_b.wrapping_add(b);
        panes_xor ^= a;
    }
    panes_sum_a.hash(h);
    panes_sum_b.hash(h);
    panes_xor.hash(h);
    selected.len().hash(h);
    for pane in SESSION_PANES {
        selected.get(&pane).hash(h);
    }
    preview.hash(h);
    closed.len().hash(h);
    for c in closed {
        let ClosedSideTab { key, title, icon_name, file, detail, data, closed_ms } = c;
        key.hash(h);
        title.hash(h);
        icon_name.hash(h);
        file.hash(h);
        detail.hash(h);
        data.hash(h);
        closed_ms.hash(h);
    }
    session_width.map(f32::to_bits).hash(h);
    split_ratio.map(f32::to_bits).hash(h);
    bottom_height.map(f32::to_bits).hash(h);
}

impl SideState {
    /// Zero-allocation, order-independent 128-bit stamp over every persisted field of the sessions
    /// matched by `keep` plus `shared_open`. Matches the logical output of
    /// [`SideState::to_json_where`] so callers can skip building large `side.rest` JSON trees.
    pub fn stamp_hash_where(&self, keep: impl Fn(&str) -> bool) -> (u64, u64) {
        let mut count = 0usize;
        let (mut sum_a, mut sum_b, mut xor_a, mut xor_b) = (0u64, 0u64, 0u64, 0u64);
        for (k, st) in &self.sessions {
            if !keep(k) {
                continue;
            }
            count += 1;
            let mut eh = DefaultHasher::new();
            hash_session_side_entry(k, st, &mut eh);
            let a = eh.finish();
            1u8.hash(&mut eh);
            let b = eh.finish();
            sum_a = sum_a.wrapping_add(a);
            sum_b = sum_b.wrapping_add(b);
            xor_a ^= a;
            xor_b ^= b;
        }
        let mut out = DefaultHasher::new();
        self.shared_open.hash(&mut out);
        count.hash(&mut out);
        sum_a.hash(&mut out);
        sum_b.hash(&mut out);
        xor_a.hash(&mut out);
        xor_b.hash(&mut out);
        let lo = out.finish();
        1u8.hash(&mut out);
        let hi = out.finish();
        (lo, hi)
    }

    pub fn stamp_hash(&self, h: &mut impl Hasher) {
        self.stamp_hash_where(|_| true).hash(h);
    }

    pub fn to_json(&self) -> Value {
        self.to_json_where(|_| true)
    }

    /// The sessions `keep` names, as [`SideState::to_json`] keeps them (key-sorted so JSON
    /// output stays deterministic under `serde_json`'s `preserve_order`).
    pub fn to_json_where(&self, keep: impl Fn(&str) -> bool) -> Value {
        let mut keys: Vec<&String> = self.sessions.keys().filter(|k| keep(k)).collect();
        keys.sort_unstable();
        let sessions: serde_json::Map<String, Value> = keys
            .into_iter()
            .filter_map(|k| self.sessions.get(k).map(|v| (k.clone(), v.to_json())))
            .collect();
        match self.shared_open {
            Some(open) => json!({ "sessions": sessions, "sharedOpen": open }),
            None => json!({ "sessions": sessions }),
        }
    }

    /// Takes the sessions `v` holds that aren't here yet (the window's `side.rest`, read after
    /// the first frame): what the first frame drew stays as it is.
    pub fn restore_rest(&mut self, v: &Value) {
        if self.shared_open.is_none() {
            self.shared_open = v["sharedOpen"].as_bool();
        }
        for (k, val) in v["sessions"].as_object().into_iter().flatten() {
            self.sessions.entry(k.clone()).or_insert_with(|| SessionSideState::from_json(val));
        }
    }

    pub fn restore_json(&mut self, v: &Value) {
        self.shared_open = v["sharedOpen"].as_bool();
        if let Some(obj) = v["sessions"].as_object() {
            let map: HashMap<String, SessionSideState> = obj
                .iter()
                .map(|(k, val)| (k.clone(), SessionSideState::from_json(val)))
                .collect();
            self.sessions = map;
        }
    }
}
