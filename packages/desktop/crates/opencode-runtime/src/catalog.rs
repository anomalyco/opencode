//! Row lookup and family costs for a large session catalog. Plugin signals consult
//! both for every root on attachment; scanning the catalog per root is quadratic.

use std::cell::RefCell;
use std::collections::HashMap;

use opencode_kit::model::SessionInfo;
use rune::Tracked;

/// Minimum session count that builds the indexed snapshot (below the 500-row root index page).
pub const THRESHOLD: usize = 128;

/// Maximum per-server snapshots retained in LRU order (most recently used at the tail).
const MAX_SERVERS: usize = 8;

#[derive(Default)]
pub struct Catalog(RefCell<Vec<Snapshot>>);

#[derive(Default)]
struct Snapshot {
    key: (u32, u64),
    row: HashMap<String, usize>,
    levels: HashMap<usize, Vec<f64>>,
    /// Only families with children need a sum, kept in the scalar path's depth/row order.
    total: HashMap<usize, f64>,
}

impl Catalog {
    pub fn lookup(&self, sessions: &Tracked<Vec<SessionInfo>>, id: &str) -> Option<(usize, f64)> {
        // Small lists stay linear; once the 500-row index lands, lookups and family costs are O(1).
        // A tracked read is intentional: a memo that uses this result must depend on the sessions.
        let cell_id = Tracked::id(sessions);
        if sessions.len() < THRESHOLD {
            self.0.borrow_mut().retain(|s| s.key.0 != cell_id);
            return None;
        }
        let key = (cell_id, Tracked::version(sessions));
        let mut slots = self.0.borrow_mut();
        let is_new = if let Some(pos) = slots.iter().rposition(|s| s.key.0 == cell_id) {
            if pos + 1 != slots.len() {
                slots[pos..].rotate_left(1);
            }
            false
        } else {
            if slots.len() >= MAX_SERVERS {
                slots.remove(0);
            }
            slots.push(Snapshot::default());
            true
        };
        let snap = slots.last_mut()?;
        if is_new || snap.key != key {
            let same_ids = snap.row.len() == sessions.len()
                && sessions.iter().enumerate().all(|(i, s)| snap.row.get(s.id.as_str()) == Some(&i));
            if !same_ids {
                snap.row.clear();
                snap.row.reserve(sessions.len());
                for (i, s) in sessions.iter().enumerate() {
                    snap.row.entry(s.id.clone()).or_insert(i);
                }
                if snap.levels.len() > sessions.len() {
                    snap.levels.retain(|&idx, _| idx < sessions.len());
                }
            }
            for v in snap.levels.values_mut() {
                v.clear();
            }
            for s in sessions.iter().filter(|s| s.parent.is_some()) {
                let mut parent = s.parent.as_deref();
                for depth in 0..32 {
                    let Some(&i) = parent.and_then(|p| snap.row.get(p)) else { break };
                    parent = sessions[i].parent.as_deref();
                    if parent.is_none() {
                        let sums = snap.levels.entry(i).or_default();
                        if sums.len() <= depth {
                            sums.resize(depth + 1, 0.0);
                        }
                        sums[depth] += s.cost;
                        break;
                    }
                }
            }
            snap.total.clear();
            for (&i, depths) in &snap.levels {
                if !depths.is_empty() {
                    snap.total.insert(i, depths.iter().fold(sessions[i].cost, |sum, &v| sum + v));
                }
            }
            snap.key = key;
        }
        let i = *snap.row.get(id)?;
        Some((i, snap.total.get(&i).copied().unwrap_or(sessions[i].cost)))
    }
}