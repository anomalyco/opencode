//! Precomputed and lazily indexed session/request lookup helpers shared by `watch` and `services`.

use std::collections::{HashMap, HashSet};

use opencode_kit::model::{Pending, Project, SessionInfo, Transcript};
use rustc_hash::{FxHashMap, FxHashSet};

use super::super::session::{SessionFields, last_assistant_failure, resolve_project_id_fast};
use crate::App;

/// Pair count above which `classify_pending` indexes `pending` into a SipHash map instead of
/// scanning linearly.
const PENDING_INDEX_THRESHOLD: usize = 16;

/// Classifies `req_id` as `(is_form, required)` with first-match semantics against `pending`.
/// Lazily builds a borrowed SipHash index only when `request_count > 1`, `pending.len() > 1`, and
/// `request_count * pending.len() > 16`; smaller or single-sided lookups scan linearly with no
/// heap allocation.
pub(in super::super) fn classify_pending<'a>(
    pending: &'a [Pending],
    request_count: usize,
    req_id: &str,
    index: &mut Option<HashMap<&'a str, &'a Pending>>,
) -> (bool, bool) {
    let found = if request_count > 1
        && pending.len() > 1
        && request_count.saturating_mul(pending.len()) > PENDING_INDEX_THRESHOLD
    {
        index
            .get_or_insert_with(|| {
                let mut map = HashMap::with_capacity(pending.len());
                for p in pending {
                    map.entry(p.id()).or_insert(p);
                }
                map
            })
            .get(req_id)
            .copied()
    } else {
        pending.iter().find(|p| p.id() == req_id)
    };
    match found {
        Some(Pending::Form { .. }) => (true, false),
        Some(Pending::Permission { required, .. }) => (false, *required),
        None => (!req_id.starts_with("per"), false),
    }
}

/// Running sessions and their ancestors (up to 32 levels), matching [`App::subtree_running`]
/// without registering a tracked read on `app.sessions`.
fn running_ancestors(app: &App) -> HashSet<&str> {
    let running = &*app.running;
    let mut out = HashSet::with_capacity(running.len());
    for r in running {
        // Keep the full 32-step walk without breaking on already-seen ancestors so a deeper
        // running session truncated at 32 hops cannot hide an ancestor reachable from a shallower
        // running session.
        for cur in std::iter::successors(Some(r.as_str()), |cur| {
            app.session_untracked(cur)?.parent.as_deref()
        })
        .take(32)
        {
            out.insert(cur);
        }
    }
    out
}

/// Returns [`App::subtree_running`] for `id`, lazily populating a shared SipHash ancestor set when
/// `cache_if` is true and `app.running` is non-empty.
pub(super) fn is_subtree_running<'a>(
    app: &'a App,
    id: &str,
    ancestors: &mut Option<HashSet<&'a str>>,
    cache_if: bool,
) -> bool {
    if let Some(set) = ancestors {
        return set.contains(id);
    }
    if app.running.is_empty() {
        return false;
    }
    if cache_if {
        return ancestors.get_or_insert_with(|| running_ancestors(app)).contains(id);
    }
    app.subtree_running(id)
}

type DirCache<'a> = FxHashMap<(&'a str, &'a str), Option<&'a str>>;
enum FamilyCosts<'a> {
    Small(FxHashMap<&'a str, f64>),
    Parents(FxHashSet<&'a str>),
    Direct,
}

/// Precomputed per-batch lookup tables shared by `rebuild_sweep_entry` and `Sessions.List`/`Open`.
pub(in super::super) struct SessionIndex<'a> {
    running: HashSet<&'a str>,
    proj_by_id: FxHashMap<&'a str, &'a Project>,
    dir_cache: DirCache<'a>,
    req_flags: FxHashMap<&'a str, u8>,
    costs: FamilyCosts<'a>,
}

impl<'a> SessionIndex<'a> {
    pub(in super::super) fn new(app: &'a App) -> Self {
        let mut proj_by_id: FxHashMap<&'a str, &'a Project> =
            FxHashMap::with_capacity_and_hasher(app.projects.len(), Default::default());
        for p in app.projects.iter() {
            proj_by_id.entry(p.id.as_str()).or_insert(p);
        }
        let mut req_flags: FxHashMap<&'a str, u8> = FxHashMap::default();
        let requests = &*app.requests;
        if !requests.is_empty() {
            let pending = &*app.pending;
            let mut pending_by_id = None;
            let sent = app
                .kernel
                .slots
                .get(&crate::permission::PERMISSION_SENT)
                .for_server(app.checkout.active_untracked());
            for (sid, req_id) in requests {
                let (is_form, required) =
                    classify_pending(pending, requests.len(), req_id, &mut pending_by_id);
                if !is_form && (sent.busy(req_id) || (app.auto_accepts(sid) && !required && !sent.failed(req_id))) {
                    continue;
                }
                let (sub_bit, root_bit) =
                    if is_form { (0b0010u8, 0b1000u8) } else { (0b0001u8, 0b0100u8) };
                for anc in std::iter::successors(Some(sid.as_str()), |cur| {
                    app.session_untracked(cur)?.parent.as_deref()
                })
                .take(32)
                {
                    *req_flags.entry(anc).or_insert(0) |= sub_bit;
                }
                *req_flags.entry(app.root_of(sid.as_str())).or_insert(0) |= root_bit;
            }
        }
        Self {
            running: running_ancestors(app),
            proj_by_id,
            dir_cache: FxHashMap::default(),
            req_flags,
            costs: build_family_costs(&app.sessions),
        }
    }

    pub(in super::super) fn canonical(
        &self,
        app: &'a App,
        info: &'a SessionInfo,
    ) -> &'a SessionInfo {
        if matches!(self.costs, FamilyCosts::Direct) {
            app.session(info.id.as_str()).unwrap_or(info)
        } else {
            info
        }
    }

    pub(in super::super) fn fields(
        &mut self,
        app: &'a App,
        info: &'a SessionInfo,
        t: Option<&'a Transcript>,
    ) -> SessionFields<'a> {
        let id = info.id.as_str();
        let (busy, (failed, err_status)) = (self.running.contains(id), last_assistant_failure(t));
        let f = self.req_flags.get(id).copied().unwrap_or(0);
        let (has_perm, has_form) = if info.parent.is_none() && f & 0b1100 != 0 {
            (f & 0b0100 != 0, f & 0b1000 != 0)
        } else {
            (f & 0b0001 != 0, f & 0b0010 != 0)
        };
        let status = if has_perm {
            "waiting-permission"
        } else if has_form {
            "waiting-question"
        } else if busy {
            "busy"
        } else if failed || info.outcome_str() == Some("failed") {
            "error"
        } else {
            "idle"
        };
        let proj_id = resolve_project_id_fast(app, info, &self.proj_by_id, &mut self.dir_cache);
        let cost = match &self.costs {
            FamilyCosts::Direct => app.session_cost_untracked(id),
            FamilyCosts::Small(t) if info.parent.is_none() => t.get(id).copied().unwrap_or(info.cost),
            FamilyCosts::Parents(p) if info.parent.is_none() && p.contains(id) => {
                app.session_cost_untracked(id)
            }
            FamilyCosts::Small(_) | FamilyCosts::Parents(_) => info.cost,
        };
        SessionFields { t, busy, status, err_status, proj_id, cost }
    }
}

fn build_family_costs(sessions: &[SessionInfo]) -> FamilyCosts<'_> {
    let mut row_by_id: FxHashMap<&str, usize> =
        FxHashMap::with_capacity_and_hasher(sessions.len(), Default::default());
    for (i, s) in sessions.iter().enumerate() {
        if row_by_id.insert(s.id.as_str(), i).is_some() {
            return FamilyCosts::Direct;
        }
    }
    if sessions.len() >= crate::session_catalog::THRESHOLD {
        return FamilyCosts::Parents(sessions.iter().filter_map(|s| s.parent.as_deref()).collect());
    }
    if !sessions.iter().any(|s| s.parent.is_some()) {
        return FamilyCosts::Parents(FxHashSet::default());
    }
    let mut levels: FxHashMap<usize, Vec<f64>> = FxHashMap::default();
    for s in sessions.iter().filter(|s| s.parent.is_some()) {
        let mut parent = s.parent.as_deref();
        for depth in 0..32 {
            let Some(&i) = parent.and_then(|p| row_by_id.get(p)) else { break };
            parent = sessions[i].parent.as_deref();
            if parent.is_none() {
                let d = levels.entry(i).or_default();
                if d.len() <= depth {
                    d.resize(depth + 1, -0.0_f64);
                }
                d[depth] += s.cost;
                break;
            }
        }
    }
    FamilyCosts::Small(
        levels
            .into_iter()
            .map(|(i, d)| (sessions[i].id.as_str(), d.iter().fold(sessions[i].cost, |sum, &v| sum + v)))
            .collect(),
    )
}
