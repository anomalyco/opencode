//! Requests and visibility inherited along a session's parent and child links.

use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::{FamilyRequest, NavSession, Status, ViewInput, nav_key_in};

pub(super) fn family_requests(sessions: &[Rc<NavSession>], subagents: bool) -> FxHashMap<usize, FamilyRequest> {
    if !sessions.iter().any(|s| matches!(s.status, Status::Approval | Status::Question)) {
        return FxHashMap::default();
    }
    let by_key: FxHashMap<&str, usize> = if !subagents {
        sessions.iter().enumerate().map(|(i, s)| (&*s.key, i)).collect()
    } else {
        FxHashMap::default()
    };
    let mut out: FxHashMap<usize, FamilyRequest> = FxHashMap::default();
    let mut seen: FxHashSet<usize> = FxHashSet::default();
    let mut pkey = String::new();
    let mut record = |target: usize, req: FamilyRequest| {
        out.entry(target)
            .and_modify(|cur| {
                if req.since < cur.since {
                    *cur = req;
                }
            })
            .or_insert(req);
    };
    for (idx, s) in sessions.iter().enumerate() {
        if !matches!(s.status, Status::Approval | Status::Question) {
            continue;
        }
        let req = FamilyRequest { kind: s.status, since: s.request_since.unwrap_or(s.activity) };
        record(idx, req);
        if !subagents && s.parent_id.is_some() {
            seen.clear();
            seen.insert(idx);
            let mut cur = idx;
            while let Some(pid) = sessions[cur].parent_id.as_deref() {
                let Some(&pidx) = by_key.get(nav_key_in(&mut pkey, &sessions[cur].server, pid)) else { break };
                if !seen.insert(pidx) {
                    break;
                }
                cur = pidx;
                if sessions[cur].parent_id.is_none() {
                    record(cur, req);
                    break;
                }
            }
        }
    }
    out
}

#[derive(Clone, Copy, Default)]
pub(super) struct AncestorState {
    pub(super) archived: bool,
    pub(super) hidden: bool,
    pub(super) missing: bool,
}

pub(super) fn resolve_ancestors(
    sessions: &[Rc<NavSession>],
    by_key: &FxHashMap<&str, usize>,
    is_hidden: &dyn Fn(&NavSession) -> bool,
) -> Vec<AncestorState> {
    let n = sessions.len();
    let mut out = vec![AncestorState::default(); n];
    let mut seen: FxHashSet<usize> = FxHashSet::with_capacity_and_hasher(8, Default::default());
    let mut pkey = String::new();
    for (idx, slot) in out.iter_mut().enumerate() {
        if sessions[idx].parent_id.is_none() {
            continue;
        }
        seen.clear();
        seen.insert(idx);
        let mut cur = idx;
        let mut state = AncestorState::default();
        while let Some(pid) = sessions[cur].parent_id.as_deref() {
            let Some(&pidx) = by_key.get(nav_key_in(&mut pkey, &sessions[cur].server, pid)) else {
                state.missing = true;
                break;
            };
            if !seen.insert(pidx) {
                state.missing = true;
                break;
            }
            let anc: &NavSession = &sessions[pidx];
            if anc.archived {
                state.archived = true;
            }
            if is_hidden(anc) {
                state.hidden = true;
            }
            cur = pidx;
        }
        *slot = state;
    }
    out
}

/// Sessions with a running session in their subtree (including themselves), through idle ancestors.
pub(super) fn running_subtree(input: &ViewInput, children: &FxHashMap<usize, Vec<usize>>) -> Vec<bool> {
    if children.is_empty() {
        return Vec::new();
    }
    let n = input.sessions.len();
    let mut cache: Vec<Option<bool>> = vec![None; n];
    fn compute(idx: usize, input: &ViewInput, children: &FxHashMap<usize, Vec<usize>>, cache: &mut [Option<bool>]) -> bool {
        if let Some(v) = cache[idx] {
            return v;
        }
        cache[idx] = Some(false);
        let own = input.sessions[idx].status == Status::Working || input.sessions[idx].running_children > 0;
        let v = own || children.get(&idx).is_some_and(|kids| kids.iter().any(|&c| compute(c, input, children, cache)));
        cache[idx] = Some(v);
        v
    }
    let mut out = vec![false; n];
    for (idx, slot) in out.iter_mut().enumerate() {
        *slot = compute(idx, input, children, &mut cache);
    }
    out
}

pub(super) fn must_show(
    input: &ViewInput,
    requests: &FxHashMap<usize, FamilyRequest>,
    children: &FxHashMap<usize, Vec<usize>>,
) -> Vec<bool> {
    let n = input.sessions.len();
    // A subagent must show while it, or one below it, needs you or is selected; otherwise it lists
    // while it or a descendant is running, capped to `SUBAGENT_LIMIT` (`view.ts`, `opencode#68891`).
    let mut must_show_cache: Vec<Option<bool>> = vec![None; n];
    fn compute_must_show(
        idx: usize,
        input: &ViewInput,
        requests: &FxHashMap<usize, FamilyRequest>,
        children: &FxHashMap<usize, Vec<usize>>,
        cache: &mut [Option<bool>],
    ) -> bool {
        if let Some(v) = cache[idx] {
            return v;
        }
        // Break cycles defensively before recursing.
        cache[idx] = Some(false);
        let direct = requests.contains_key(&idx) || input.selected.as_deref() == Some(input.sessions[idx].key.as_ref());
        let v = direct
            || children
                .get(&idx)
                .is_some_and(|kids| kids.iter().any(|&c| compute_must_show(c, input, requests, children, cache)));
        cache[idx] = Some(v);
        v
    }
    let mut must_show = vec![false; n];
    if !children.is_empty() {
        for idx in 0..n {
            must_show[idx] = compute_must_show(idx, input, requests, children, &mut must_show_cache);
        }
    }
    must_show
}
