//! JSON persistence (`ui.json`) and the zero-allocation change stamp for `SideState`.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use rustc_hash::FxHasher;
use serde_json::{Value, json};

use crate::{SESSION_PANES, SessionPane};
use crate::state::layout::Edge;
use crate::state::{SessionSideState, SideMenu, SideState, Visibility};
use crate::tabs::{ClosedSideTab, SessionTabState, SessionTabs, session_tab_pane};
use crate::width::CompactDrag;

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
            "placement": self.placement.map(|edge| match edge { Edge::Left => "left", Edge::Right => "right" }),
            "open": self.visibility.open(),
            "bottomOpen": self.bottom_open,
            "tabState": self.tab_state.to_json(),
            "closed": closed,
            "sessionWidth": self.session_width,
            "splitRatio": self.split_ratio,
            "bottomHeight": self.bottom_height,
        })
    }

    /// Most recent `closed_ms` among closed side tabs for this session (`None` when empty).
    pub fn latest_closed_ms(&self) -> Option<i64> {
        self.closed.iter().map(|c| c.closed_ms).max()
    }

    pub fn from_json(v: &Value) -> Self {
        let finite = |key: &str| v[key].as_f64().map(|n| n as f32).filter(|n| n.is_finite());
        let mut visibility = if v["open"].as_bool().unwrap_or(false) { Visibility::Shown } else { Visibility::Unseen };
        let mut tab_state = SessionTabState::from_json(&v["tabState"]);
        scrub_legacy_perf(&mut tab_state, &mut visibility);
        Self {
            placement: match v["placement"].as_str() {
                Some("left") => Some(Edge::Left),
                Some("right") => Some(Edge::Right),
                _ => None,
            },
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
        placement,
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
    placement.hash(h);
    visibility.open().hash(h);
    bottom_open.hash(h);
    active.hash(h);
    all.hash(h);
    panes.len().hash(h);
    let (mut panes_sum_a, mut panes_sum_b, mut panes_xor) = (0u64, 0u64, 0u64);
    for (pk, pane) in panes {
        let mut ph = FxHasher::default();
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

/// Compact `Send + 'static` snapshot of a selected subset of [`SideState`] entries (sorted
/// ascending by session key), ready for off-UI JSON serialization with identical wire format to
/// [`SideState::to_json_where`].
#[derive(Clone, Debug)]
pub struct SideSnapshot {
    pub shared_open: Option<bool>,
    default_session_width: Option<f32>,
    pub sessions: Vec<(String, SessionSideState)>,
}

fn side_json(shared_open: Option<bool>, default_width: Option<f32>, sessions: serde_json::Map<String, Value>) -> Value {
    let mut side = json!({ "sessions": sessions });
    if let Some(open) = shared_open {
        side["sharedOpen"] = json!(open);
    }
    if let Some(width) = default_width {
        side["defaultSessionWidth"] = json!(width);
    }
    side
}

fn default_width(v: &Value) -> Option<f32> {
    v["defaultSessionWidth"].as_f64().map(|w| w as f32).filter(|w| w.is_finite() && *w > 0.0)
}

impl SideSnapshot {
    /// Serializes this snapshot into the canonical `side` / `side.rest` JSON shape.
    pub fn to_json(&self) -> Value {
        let sessions: serde_json::Map<String, Value> = self
            .sessions
            .iter()
            .map(|(k, v)| (k.clone(), v.to_json()))
            .collect();
        side_json(self.shared_open, self.default_session_width, sessions)
    }

    /// Serializes this snapshot directly to compact JSON text (for off-UI persistence workers).
    pub fn to_json_string(&self) -> String {
        self.to_json().to_string()
    }
}

fn finish_side_stamp(
    layout: (Option<bool>, Option<u32>),
    count: usize,
    sum_a: u64,
    sum_b: u64,
    xor_a: u64,
    xor_b: u64,
) -> (u64, u64) {
    let mut out = FxHasher::default();
    layout.hash(&mut out);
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

impl SideState {
    /// Zero-allocation, order-independent 128-bit stamp over every persisted field of the sessions
    /// matched by `keep` plus the shared open state and default chat width. Matches the logical output of
    /// [`SideState::to_json_where`] so callers can skip building large `side.rest` JSON trees.
    pub fn stamp_hash_where(&self, keep: impl Fn(&str) -> bool) -> (u64, u64) {
        let mut count = 0usize;
        let (mut sum_a, mut sum_b, mut xor_a, mut xor_b) = (0u64, 0u64, 0u64, 0u64);
        for (k, st) in &self.sessions {
            if !keep(k) {
                continue;
            }
            count += 1;
            let mut eh = FxHasher::default();
            hash_session_side_entry(k, st, &mut eh);
            let a = eh.finish();
            1u8.hash(&mut eh);
            let b = eh.finish();
            sum_a = sum_a.wrapping_add(a);
            sum_b = sum_b.wrapping_add(b);
            xor_a ^= a;
            xor_b ^= b;
        }
        finish_side_stamp((self.shared_open, self.default_session_width.map(f32::to_bits)), count, sum_a, sum_b, xor_a, xor_b)
    }

    /// Zero-allocation, order-independent 128-bit stamp over the window settings and persisted
    /// fields of `keys` present in `self.sessions`, matching [`Self::stamp_hash_where`].
    pub fn stamp_hash_keys(&self, keys: &[&str]) -> (u64, u64) {
        let mut count = 0usize;
        let (mut sum_a, mut sum_b, mut xor_a, mut xor_b) = (0u64, 0u64, 0u64, 0u64);
        for &k in keys {
            let Some(st) = self.sessions.get(k) else {
                continue;
            };
            count += 1;
            let mut eh = FxHasher::default();
            hash_session_side_entry(k, st, &mut eh);
            let a = eh.finish();
            1u8.hash(&mut eh);
            let b = eh.finish();
            sum_a = sum_a.wrapping_add(a);
            sum_b = sum_b.wrapping_add(b);
            xor_a ^= a;
            xor_b ^= b;
        }
        finish_side_stamp((self.shared_open, self.default_session_width.map(f32::to_bits)), count, sum_a, sum_b, xor_a, xor_b)
    }

    /// Number of session entries in `self.sessions` matching `keep`.
    pub fn count_where(&self, keep: impl Fn(&str) -> bool) -> usize {
        self.sessions.keys().filter(|k| keep(k)).count()
    }

    /// Selects up to `max` session keys matching `keep`, ranked by `rank` (smallest first,
    /// tie-broken ascending by key) only when more than `max` match, returned in canonical
    /// ascending key order with zero `String` clones and zero `serde_json::Value` allocations.
    pub fn select_keys_where<'a, K: Ord>(
        &'a self,
        keep: impl Fn(&str) -> bool,
        max: usize,
        mut rank: impl FnMut(&'a str, &'a SessionSideState) -> K,
    ) -> Vec<&'a str> {
        let entries: Vec<(&'a str, &'a SessionSideState)> = self
            .sessions
            .iter()
            .filter(|(k, _)| keep(k))
            .map(|(k, v)| (k.as_str(), v))
            .collect();
        if entries.len() > max {
            let mut ranked: Vec<(K, &'a str)> = entries
                .into_iter()
                .map(|(k, v)| (rank(k, v), k))
                .collect();
            ranked.select_nth_unstable_by(max, |a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
            let mut keys: Vec<&'a str> = ranked[..max].iter().map(|(_, k)| *k).collect();
            keys.sort_unstable();
            return keys;
        }
        let mut keys: Vec<&'a str> = entries.into_iter().map(|(k, _)| k).collect();
        keys.sort_unstable();
        keys
    }

    /// Clones a key-sorted native [`SideSnapshot`] of entries matching `keep` for off-UI JSON
    /// serialization (zero `serde_json::Value` allocations on the UI thread).
    pub fn snapshot_where(&self, keep: impl Fn(&str) -> bool) -> SideSnapshot {
        let mut keys: Vec<&str> = self
            .sessions
            .keys()
            .map(String::as_str)
            .filter(|k| keep(k))
            .collect();
        keys.sort_unstable();
        self.snapshot_sorted_keys(&keys)
    }

    /// Clones a native [`SideSnapshot`] for the pre-sorted session keys in `keys`.
    pub fn snapshot_sorted_keys(&self, keys: &[&str]) -> SideSnapshot {
        let sessions = keys
            .iter()
            .filter_map(|&k| self.sessions.get(k).map(|v| (k.to_owned(), v.clone())))
            .collect();
        SideSnapshot { shared_open: self.shared_open, default_session_width: self.default_session_width, sessions }
    }

    /// Builds canonical JSON only for the pre-sorted session keys in `keys`.
    pub fn to_json_sorted_keys(&self, keys: &[&str]) -> Value {
        let sessions: serde_json::Map<String, Value> = keys
            .iter()
            .filter_map(|&k| self.sessions.get(k).map(|v| (k.to_owned(), v.to_json())))
            .collect();
        side_json(self.shared_open, self.default_session_width, sessions)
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
        side_json(self.shared_open, self.default_session_width, sessions)
    }

    /// Takes the sessions `v` holds that aren't here yet (the window's `side.rest`, read after
    /// the first frame): what the first frame drew stays as it is.
    pub fn restore_rest(&mut self, v: &Value) {
        self.default_session_width = self.default_session_width.or_else(|| default_width(v));
        if self.shared_open.is_none() {
            self.shared_open = v["sharedOpen"].as_bool();
        }
        for (k, val) in v["sessions"].as_object().into_iter().flatten() {
            self.sessions.entry(k.clone()).or_insert_with(|| SessionSideState::from_json(val));
        }
    }

    pub fn restore_json(&mut self, v: &Value) {
        self.default_session_width = default_width(v);
        self.shared_open = v["sharedOpen"].as_bool();
        if let Some(obj) = v["sessions"].as_object() {
            let map: HashMap<String, SessionSideState> = obj
                .iter()
                .map(|(k, val)| (k.clone(), SessionSideState::from_json(val)))
                .collect();
            self.sessions = map;
        }
    }

    fn resolved_matches_session(&self, session_id: &str) -> bool {
        self.resolved
            .borrow()
            .as_ref()
            .and_then(|(_, _, r)| r.as_ref())
            .is_some_and(|r| r.session_id == session_id)
    }

    /// Returns whether any transient tab reference (`adding.over`, `compact`, or `SideMenu::Tab`)
    /// belonging to `session_id` satisfies `f`.
    pub(crate) fn any_transient_session_tab_key(
        &self,
        session_id: &str,
        mut f: impl FnMut(&str) -> bool,
    ) -> bool {
        if self.adding.iter().any(|entry| {
            entry.session_id == session_id && entry.over.as_deref().is_some_and(&mut f)
        }) {
            return true;
        }
        if self.compact.active.iter().any(|(sid, key)| sid == session_id && f(key)) {
            return true;
        }
        if [&self.compact.bottom_drag, &self.compact.chat_drag].into_iter().any(|drag| match drag {
            CompactDrag::Armed { session_id: sid, panel_key }
            | CompactDrag::Promoted { session_id: sid, panel_key }
                if sid.as_str() == session_id =>
            {
                f(panel_key)
            }
            _ => false,
        }) {
            return true;
        }
        matches!(
            &self.menu,
            SideMenu::Tab { key, .. } if self.resolved_matches_session(session_id) && f(key)
        )
    }

    /// Atomically rekeys all `old_key -> new_key` mappings in one simultaneous pass across
    /// `all`, `active`, `selected`, `panes`, `preview`, and transient tab references in
    /// `session_id` so chained, swapped, or colliding restored tab IDs never clobber each other.
    pub fn rekey_session_tabs(&mut self, session_id: &str, map: &HashMap<String, String>) -> bool {
        if map.is_empty() {
            return false;
        }
        self.rekey_session_tabs_with(session_id, |key| map.get(key).cloned())
    }

    /// Atomically rekeys every key in `session_id` mapped by `map_key` in one simultaneous pass
    /// across `all`, `active`, `selected`, `panes`, `preview`, and transient tab references
    /// (`adding.over`, `compact`, `SideMenu::Tab`), deduplicating `all` in first-seen order,
    /// rebuilding `panes` from surviving mapped entries, and pruning `selected` entries that no
    /// longer live in `all` or no longer belong to their pane.
    #[inline]
    pub(crate) fn rekey_session_tabs_with(
        &mut self,
        session_id: &str,
        map_key: impl Fn(&str) -> Option<String>,
    ) -> bool {
        self.rekey_session_tabs_with_dyn(session_id, &map_key)
    }

    #[inline(never)]
    fn rekey_session_tabs_with_dyn(
        &mut self,
        session_id: &str,
        map_key: &dyn Fn(&str) -> Option<String>,
    ) -> bool {
        let mut changed = false;
        if let Some(st) = self.sessions.get_mut(session_id) {
            {
                let tabs = &mut st.tab_state.tabs;
                let pre_panes: Vec<SessionPane> =
                    tabs.all.iter().map(|k| session_tab_pane(tabs, k)).collect();
                let mut seen: HashSet<String> = HashSet::with_capacity(tabs.all.len());
                let mut next_all: Vec<String> = Vec::with_capacity(tabs.all.len());
                let mut next_panes: HashMap<String, SessionPane> = HashMap::new();
                for (old_key, pane) in std::mem::take(&mut tabs.all).into_iter().zip(pre_panes) {
                    let new_key = match map_key(old_key.as_str()) {
                        Some(next) if next.as_str() != old_key.as_str() => {
                            changed = true;
                            next
                        }
                        _ => old_key,
                    };
                    if seen.insert(new_key.clone()) {
                        if pane != SessionPane::Side {
                            next_panes.insert(new_key.clone(), pane);
                        }
                        next_all.push(new_key);
                    } else {
                        changed = true;
                    }
                }
                tabs.all = next_all;
                for k in tabs.active.iter_mut().chain(tabs.selected.values_mut()) {
                    changed |= rekey_key_with(k, map_key);
                }
                if tabs.panes != next_panes {
                    tabs.panes = next_panes;
                    changed = true;
                }
                let stale_panes: Vec<SessionPane> = tabs
                    .selected
                    .iter()
                    .filter_map(|(&pane, sel_key)| {
                        (!seen.contains(sel_key.as_str())
                            || session_tab_pane(tabs, sel_key) != pane)
                            .then_some(pane)
                    })
                    .collect();
                for pane in stale_panes {
                    tabs.selected.remove(&pane);
                    changed = true;
                }
            }
            if let Some(preview) = &mut st.tab_state.preview {
                changed |= rekey_key_with(preview, map_key);
            }
        }
        for entry in &mut self.adding {
            if entry.session_id == session_id
                && let Some(over) = &mut entry.over
            {
                changed |= rekey_key_with(over, map_key);
            }
        }
        if self.compact.active.iter().any(|(sid, key)| {
            sid == session_id
                && map_key(key.as_str()).is_some_and(|next| next.as_str() != key.as_str())
        }) {
            self.compact.active = std::mem::take(&mut self.compact.active)
                .into_iter()
                .map(|(sid, mut key)| {
                    if sid == session_id {
                        changed |= rekey_key_with(&mut key, map_key);
                    }
                    (sid, key)
                })
                .collect();
        }
        for drag in [&mut self.compact.bottom_drag, &mut self.compact.chat_drag] {
            match drag {
                CompactDrag::Armed { session_id: sid, panel_key }
                | CompactDrag::Promoted { session_id: sid, panel_key }
                    if sid.as_str() == session_id =>
                {
                    changed |= rekey_key_with(panel_key, map_key);
                }
                _ => {}
            }
        }
        let resolved_matches = matches!(&self.menu, SideMenu::Tab { .. })
            && self.resolved_matches_session(session_id);
        if resolved_matches && let SideMenu::Tab { key, .. } = &mut self.menu {
            changed |= rekey_key_with(key, map_key);
        }
        if changed {
            self.resolved.borrow_mut().take();
            self.tabs_stamp.set(None);
        }
        changed
    }
}

fn rekey_key_with(key: &mut String, map_key: &dyn Fn(&str) -> Option<String>) -> bool {
    if let Some(next) = map_key(key.as_str())
        && next.as_str() != key.as_str()
    {
        *key = next;
        true
    } else {
        false
    }
}
