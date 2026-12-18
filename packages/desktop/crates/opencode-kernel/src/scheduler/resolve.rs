//! Schedule finalization: validates stages, system names, and `after` edges, then resolves every
//! phase into a deterministic execution list.

use std::sync::Arc;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{LifecycleScheduler, Phase, SystemMeta};

static NEXT_SCHEDULE_ID: AtomicU64 = AtomicU64::new(1);

fn alloc_schedule_id() -> u64 {
    loop {
        let id = NEXT_SCHEDULE_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

impl<S> LifecycleScheduler<S> {
    /// Validates all declared stages, system names, and `after` edges, and resolves every phase
    /// into a deterministic, registration-order-independent execution list.
    ///
    /// Panics if:
    /// - any stage name is declared more than once,
    /// - any system targets an undeclared stage,
    /// - any system name is registered more than once,
    /// - any `after` dependency names an unknown system,
    /// - any `after` dependency points to a later phase or later stage, or
    /// - any `after` dependency forms a cycle (including self-dependencies).
    #[track_caller]
    pub fn resolve(&mut self) {
        let Some(inner) = self.inner.as_mut() else { return };
        let sched = Arc::make_mut(inner);
        if sched.resolved {
            return;
        }

        // 1. Validate unique stage names and assign a monotonic global rank to every stage.
        let mut seen_stages: HashSet<&'static str> = HashSet::new();
        let mut stage_rank: HashMap<(Phase, &'static str), usize> = HashMap::new();
        let mut next_rank = 0usize;
        for phase in Phase::ALL {
            for &stage_name in &sched.stages[phase.index()] {
                assert!(
                    seen_stages.insert(stage_name),
                    "scheduler: duplicate stage '{stage_name}'"
                );
                stage_rank.insert((phase, stage_name), next_rank);
                next_rank += 1;
            }
        }

        // 2. Validate unique system names and declared stages.
        let mut by_name: HashMap<&'static str, usize> = HashMap::with_capacity(sched.pending.len());
        let mut ranks: Vec<usize> = Vec::with_capacity(sched.pending.len());
        for (idx, sys) in sched.pending.iter().enumerate() {
            let Some(&rank) = stage_rank.get(&(sys.stage.phase, sys.stage.name)) else {
                panic!(
                    "scheduler: system '{}' targets undeclared stage '{}' in phase {:?}",
                    sys.name, sys.stage.name, sys.stage.phase
                );
            };
            assert!(
                by_name.insert(sys.name, idx).is_none(),
                "scheduler: duplicate system name '{}'",
                sys.name
            );
            ranks.push(rank);
        }

        // 3. Validate all `after` edges and build intra-stage DAG adjacency lists.
        let n = sched.pending.len();
        let mut in_degree: Vec<usize> = vec![0; n];
        let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (idx, sys) in sched.pending.iter().enumerate() {
            let mut seen_deps: HashSet<&'static str> = HashSet::new();
            for &dep in &sys.after {
                assert!(
                    dep != sys.name,
                    "scheduler: cycle detected: system '{}' cannot run after itself",
                    sys.name
                );
                let Some(&dep_idx) = by_name.get(dep) else {
                    panic!(
                        "scheduler: system '{}' depends on missing system '{dep}'",
                        sys.name
                    );
                };
                if ranks[dep_idx] > ranks[idx] {
                    let target = &sched.pending[dep_idx];
                    panic!(
                        "scheduler: system '{}' ({:?}/{}) cannot run after '{}' in later stage ({:?}/{})",
                        sys.name,
                        sys.stage.phase,
                        sys.stage.name,
                        dep,
                        target.stage.phase,
                        target.stage.name
                    );
                }
                if ranks[dep_idx] == ranks[idx] && seen_deps.insert(dep) {
                    outgoing[dep_idx].push(idx);
                    in_degree[idx] += 1;
                }
            }
        }

        // 4. Resolve each `(phase, stage)` via Kahn's algorithm with lexicographical name tie-break.
        let mut stage_buckets: Vec<Vec<usize>> = vec![Vec::new(); next_rank];
        for (idx, &rank) in ranks.iter().enumerate() {
            stage_buckets[rank].push(idx);
        }
        sched.runs.clear();
        sched.meta.clear();
        sched.phase_ranges = [0..0, 0..0, 0..0, 0..0];
        sched.runs.reserve(n);
        sched.meta.reserve(n);
        sched.per_server_runs.clear();
        sched.per_server_meta.clear();
        for phase in Phase::ALL {
            let start = sched.runs.len();
            for &stage_name in &sched.stages[phase.index()] {
                let rank = stage_rank[&(phase, stage_name)];
                let bucket = &stage_buckets[rank];
                let mut ready: BTreeSet<&'static str> = BTreeSet::new();
                for &idx in bucket {
                    if in_degree[idx] == 0 {
                        ready.insert(sched.pending[idx].name);
                    }
                }
                let mut emitted = 0usize;
                while let Some(name) = ready.pop_first() {
                    let idx = by_name[name];
                    let sys = &sched.pending[idx];
                    let meta = SystemMeta { stage: stage_name, name: sys.name };
                    sched.runs.push(sys.run);
                    sched.meta.push(meta);
                    if let Some(bg_run) = sys.per_server {
                        sched.per_server_runs.push(bg_run);
                        sched.per_server_meta.push(meta);
                    }
                    emitted += 1;
                    for &next_idx in &outgoing[idx] {
                        in_degree[next_idx] -= 1;
                        if in_degree[next_idx] == 0 {
                            ready.insert(sched.pending[next_idx].name);
                        }
                    }
                }
                if emitted < bucket.len() {
                    let mut stuck: Vec<&'static str> = bucket
                        .iter()
                        .copied()
                        .filter(|&idx| in_degree[idx] > 0)
                        .map(|idx| sched.pending[idx].name)
                        .collect();
                    stuck.sort_unstable();
                    panic!(
                        "scheduler: dependency cycle in {:?}/{stage_name} involving: {}",
                        phase,
                        stuck.join(", ")
                    );
                }
            }
            sched.phase_ranges[phase.index()] = start..sched.runs.len();
        }
        sched.id = alloc_schedule_id();
        sched.resolved = true;
    }
}
