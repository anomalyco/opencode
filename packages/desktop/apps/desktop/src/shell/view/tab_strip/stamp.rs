//! Cached untracked `SessionInfo` display-metadata stamp for open tabs and pins.
//!
//! Keeps `titlebar` and tab-based `sidebar` regions warm across unrelated background session
//! metadata ticks while avoiding repeated `session_untracked` scans (`O(N_sessions)` below
//! `session_catalog::THRESHOLD` or `Catalog` probes above it) and SipHash passes on steady commits.
//! Shares one entry per `App::tabs` cell across `include_pins = true` and `false`, and caches
//! resolved `App::sessions` row indices per `sessions_lineage_version` so streaming
//! `session.updated` metadata ticks index `sessions` directly in O(1) per tab.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rustc_hash::FxHasher;

use super::cache::{CAP, CellVer, cell_ver, shrink_if_excess, slot_ver, transcript_signal_version};
use crate::App;

#[derive(Clone, Copy, PartialEq, Eq)]
struct StampRowsKey {
    tabs_ver: CellVer,
    sessions_lineage: CellVer,
    checkout_ver: CellVer,
}

struct PinsStampCache {
    pins_ver: CellVer,
    rows_base_hash: u64,
    pin_rows: Vec<usize>,
    structural: CellVer,
    pins_hash: u64,
}

struct OpenTabsStampEntry {
    rows_key: StampRowsKey,
    active: ServerKey,
    rows_valid: bool,
    rows_base_hash: u64,
    tab_rows: Vec<usize>,
    tabs_structural: CellVer,
    tabs_hash: u64,
    pins: Option<PinsStampCache>,
    req_valid: bool,
    requests_ver: CellVer,
    pending_ver: CellVer,
    req_hash: u64,
}

thread_local! {
    static STAMP_CACHE: RefCell<VecDeque<OpenTabsStampEntry>> = const { RefCell::new(VecDeque::new()) };
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn hash_session_lineage(
    s: &App,
    sessions: &[SessionInfo],
    sid: &str,
    rows: &mut Vec<usize>,
    h: &mut FxHasher,
) {
    let row = (!sessions.is_empty()).then(|| s.session_index(sid)).flatten();
    if let Some(idx) = row
        && let Some(i) = sessions.get(idx)
    {
        rows.push(idx);
        (true, i.parent.as_deref(), i.directory.as_str(), i.project.as_str()).hash(h);
    } else {
        false.hash(h);
    }
}

fn rebuild_tab_rows(
    s: &App,
    sessions: &[SessionInfo],
    lineage: CellVer,
    here: &ServerKey,
    tab_rows: &mut Vec<usize>,
) -> u64 {
    tab_rows.clear();
    let mut h = FxHasher::default();
    (lineage, here.as_str()).hash(&mut h);
    let mut count = 0usize;
    for t in Tracked::untracked(&s.tabs) {
        if !t.is_draft() && t.server == *here {
            count += 1;
            t.id.hash(&mut h);
            hash_session_lineage(s, sessions, &t.id, tab_rows, &mut h);
        }
    }
    count.hash(&mut h);
    h.finish()
}

fn rebuild_pin_rows(
    s: &App,
    sessions: &[SessionInfo],
    here: &ServerKey,
    pin_rows: &mut Vec<usize>,
) -> u64 {
    use crate::tabs::pins::{PINS, PinItem};
    pin_rows.clear();
    let mut h = FxHasher::default();
    let pins = s.kernel.slots.untracked(&PINS);
    let mut count = 0usize;
    for item in &pins.doc.items {
        match item {
            PinItem::Session(r) if r.server == *here => {
                count += 1;
                0u8.hash(&mut h);
                r.session_id.hash(&mut h);
                hash_session_lineage(s, sessions, &r.session_id, pin_rows, &mut h);
            }
            PinItem::Group(g) => {
                let mut in_group = 0usize;
                for r in &g.sessions {
                    if r.server == *here {
                        in_group += 1;
                        r.session_id.hash(&mut h);
                        hash_session_lineage(s, sessions, &r.session_id, pin_rows, &mut h);
                    }
                }
                if in_group > 0 {
                    count += 1;
                    (1u8, in_group).hash(&mut h);
                }
            }
            _ => {}
        }
    }
    count.hash(&mut h);
    h.finish()
}

fn hash_rows_mutable(sessions: &[SessionInfo], rows_base_hash: u64, rows: &[usize]) -> u64 {
    let mut h = FxHasher::default();
    rows_base_hash.hash(&mut h);
    for &idx in rows {
        if let Some(i) = sessions.get(idx) {
            (&*i.title, i.unread(), i.outcome_str()).hash(&mut h);
        }
    }
    h.finish()
}

fn hash_requests_pending(s: &App) -> u64 {
    let requests = Tracked::untracked(&s.requests);
    let pending = Tracked::untracked(&s.pending);
    if requests.is_empty() && pending.is_empty() {
        return 0;
    }
    // Requesting child sessions' `project` feeds `auto_accepts(session)` inside `family_requests`,
    // which controls parent-tab attention marks.
    let mut h = FxHasher::default();
    if !requests.is_empty() {
        let mut req_sum = 0u64;
        let mut req_xor = 0u64;
        for (sid, _) in requests {
            let mut rh = FxHasher::default();
            let proj = s.session_untracked(sid).map(|i| i.project.as_str());
            (sid.as_str(), proj).hash(&mut rh);
            let m = mix64(rh.finish());
            req_sum = req_sum.wrapping_add(m);
            req_xor ^= m;
        }
        (requests.len(), req_sum, req_xor).hash(&mut h);
    }
    if !pending.is_empty() {
        pending.len().hash(&mut h);
        for p in pending {
            let sid = p.session();
            let proj = s.session_untracked(sid).map(|i| i.project.as_str());
            (sid, proj).hash(&mut h);
        }
    }
    h.finish()
}

/// Narrow untracked stamp of `SessionInfo` display metadata for open tabs (and optionally pinned
/// sessions) on the active server, paired with `sessions_lineage_version(s)` and the non-delta
/// transcript signal while `App::unsent` is non-empty (so enclosing `titlebar`/`sidebar` regions
/// invalidate if `App::run_expected` flips without touching `running`/`unsent`).
pub(super) fn open_tabs_sessions_stamp(s: &App, include_pins: bool) -> u64 {
    let tabs_ver = cell_ver(&s.tabs);
    let sessions_lineage = crate::session_cost::sessions_lineage_version(s);
    let sessions_structural = crate::session_cost::sessions_structural_version(s);
    let checkout_ver = cell_ver(s.checkout.tracked());
    let here = s.checkout.active_untracked();
    let requests_ver = cell_ver(&s.requests);
    let pending_ver = cell_ver(&s.pending);
    let transcript_signal = transcript_signal_version(s);
    let pins_ver = include_pins.then(|| slot_ver(s, &crate::tabs::pins::PINS));
    let rows_key = StampRowsKey { tabs_ver, sessions_lineage, checkout_ver };

    STAMP_CACHE.with_borrow_mut(|entries| {
        let idx = match entries.iter().position(|e| e.rows_key.tabs_ver.0 == tabs_ver.0) {
            Some(i) => i,
            None => {
                if entries.len() >= CAP {
                    entries.pop_front();
                }
                entries.push_back(OpenTabsStampEntry {
                    rows_key,
                    active: here.clone(),
                    rows_valid: false,
                    rows_base_hash: 0,
                    tab_rows: Vec::new(),
                    tabs_structural: (0, 0),
                    tabs_hash: 0,
                    pins: None,
                    req_valid: false,
                    requests_ver: (0, 0),
                    pending_ver: (0, 0),
                    req_hash: 0,
                });
                entries.len() - 1
            }
        };
        let e = &mut entries[idx];
        let same_rows = e.rows_valid && e.rows_key == rows_key && e.active == *here;
        let sessions: &[SessionInfo] = Tracked::untracked(&s.sessions);
        if !same_rows {
            e.rows_base_hash = rebuild_tab_rows(s, sessions, sessions_lineage, here, &mut e.tab_rows);
            e.tabs_hash = hash_rows_mutable(sessions, e.rows_base_hash, &e.tab_rows);
            e.rows_key = rows_key;
            if e.active != *here {
                e.active = here.clone();
            }
            e.rows_valid = true;
            e.tabs_structural = sessions_structural;
            e.pins = None;
            e.req_valid = false;
        } else if e.tabs_structural != sessions_structural {
            e.tabs_hash = hash_rows_mutable(sessions, e.rows_base_hash, &e.tab_rows);
            e.tabs_structural = sessions_structural;
        }
        let pins_hash = match pins_ver {
            Some(pver) => match &mut e.pins {
                Some(pc) if pc.pins_ver == pver => {
                    if pc.structural != sessions_structural {
                        pc.pins_hash = hash_rows_mutable(sessions, pc.rows_base_hash, &pc.pin_rows);
                        pc.structural = sessions_structural;
                    }
                    pc.pins_hash
                }
                slot => {
                    let mut pin_rows = slot.take().map_or_else(Vec::new, |p| p.pin_rows);
                    let rows_base_hash = rebuild_pin_rows(s, sessions, here, &mut pin_rows);
                    let pins_hash = hash_rows_mutable(sessions, rows_base_hash, &pin_rows);
                    *slot = Some(PinsStampCache {
                        pins_ver: pver,
                        rows_base_hash,
                        pin_rows,
                        structural: sessions_structural,
                        pins_hash,
                    });
                    pins_hash
                }
            },
            None => 0,
        };
        if !e.req_valid || e.requests_ver != requests_ver || e.pending_ver != pending_ver {
            e.req_hash = hash_requests_pending(s);
            e.requests_ver = requests_ver;
            e.pending_ver = pending_ver;
            e.req_valid = true;
        }
        let mut h = FxHasher::default();
        (e.tabs_hash, include_pins, pins_hash, e.req_hash, transcript_signal).hash(&mut h);
        h.finish()
    })
}

pub(super) fn rest_trim(active_tabs_cell: u64) {
    STAMP_CACHE.with(|cell| {
        if let Ok(mut entries) = cell.try_borrow_mut() {
            entries.retain_mut(|e| {
                if e.rows_key.tabs_ver.0 != active_tabs_cell {
                    return false;
                }
                shrink_if_excess(&mut e.tab_rows);
                if let Some(pc) = &mut e.pins {
                    shrink_if_excess(&mut pc.pin_rows);
                }
                true
            });
            entries.shrink_to_fit();
        }
    });
}

#[cfg(feature = "perf-monitor")]
pub(super) fn estimated_bytes() -> usize {
    STAMP_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else { return 0 };
        entries.iter().fold(
            entries.capacity().saturating_mul(size_of::<OpenTabsStampEntry>()),
            |acc, e| {
                let mut total =
                    acc.saturating_add(e.tab_rows.capacity().saturating_mul(size_of::<usize>()));
                if let Some(pc) = &e.pins {
                    total = total
                        .saturating_add(pc.pin_rows.capacity().saturating_mul(size_of::<usize>()));
                }
                total
            },
        )
    })
}
