//! Immutable projection of workspace file paths and a headless latest-wins live builder.
//! Query results refer to the same snapshot as their labels, even if a directory reply arrives.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use crate::{MAX_PACKED_BYTES, SearchArena, checked_packed_end};

/// Wake callback invoked when a background path-index build lands.
/// Type-identical to `rune::Waker` without depending on Rune.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// The most rows any surface asks of a path query (Ctrl+P's file search).
const MOST: usize = 100;

#[inline]
fn slice_at<'a>(data: &'a str, ends: &[u32], index: usize) -> &'a str {
    let start = index.checked_sub(1).map_or(0, |prev| ends[prev] as usize);
    &data[start..ends[index] as usize]
}

fn push_dedup(data: &mut String, ends: &mut Vec<u32>, s: &str) -> bool {
    if let Some(last) = ends.len().checked_sub(1)
        && slice_at(data, ends, last) == s
    {
        return false;
    }
    let Some(end) = checked_packed_end(data.len(), s.len()) else {
        return false;
    };
    data.push_str(s);
    ends.push(end);
    true
}

fn push_dedup_capped(data: &mut String, ends: &mut Vec<u32>, s: &str, headroom: &mut usize) -> bool {
    if let Some(last) = ends.len().checked_sub(1)
        && slice_at(data, ends, last) == s
    {
        return false;
    }
    if s.len() > *headroom {
        return false;
    }
    let Some(end) = checked_packed_end(data.len(), s.len()) else {
        return false;
    };
    *headroom -= s.len();
    data.push_str(s);
    ends.push(end);
    true
}

#[cfg(debug_assertions)]
fn assert_sorted<'a>(added: impl IntoIterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    let mut prev: Option<&str> = None;
    added.into_iter().inspect(move |&a| {
        debug_assert!(
            prev.is_none_or(|p| p.cmp(a) != Ordering::Greater),
            "PackedPaths::merge_sorted requires non-decreasing `added` entries"
        );
        prev = Some(a);
    })
}

#[cfg(not(debug_assertions))]
fn assert_sorted<'a>(added: impl IntoIterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    added.into_iter()
}

/// Sorted, deduplicated workspace paths packed end-to-end into two exact-sized allocations
/// (`data: Box<str>` + `ends: Box<[u32]>`): zero per-path heap allocations, O(1) drop,
/// O(log N) binary-search membership, and zero-copy `Arc` sharing with [`PathIndex`].
/// Total UTF-8 bytes are capped at `min(u32::MAX, isize::MAX)`; overflow entries are skipped
/// without panicking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackedPaths {
    data: Box<str>,
    ends: Box<[u32]>,
}

impl PackedPaths {
    /// Shared empty snapshot so default sessions perform zero heap allocation.
    pub fn empty_arc() -> Arc<Self> {
        static EMPTY: OnceLock<Arc<PackedPaths>> = OnceLock::new();
        Arc::clone(EMPTY.get_or_init(|| Arc::new(Self::default())))
    }

    /// Packs a `BTreeSet<String>` into exact-sized `data` and `ends` allocations.
    pub fn from_btree(set: &BTreeSet<String>) -> Self {
        if set.is_empty() {
            return Self::default();
        }
        let (cap, count) = set.iter().fold((0usize, 0usize), |(cap, n), p| {
            match cap.checked_add(p.len()).filter(|&next| next <= MAX_PACKED_BYTES) {
                Some(next) => (next, n + 1),
                None => (cap, n),
            }
        });
        let mut data = String::with_capacity(cap);
        let mut ends = Vec::with_capacity(count);
        for p in set {
            if let Some(end) = checked_packed_end(data.len(), p.len()) {
                data.push_str(p);
                ends.push(end);
            }
        }
        Self { data: data.into_boxed_str(), ends: ends.into_boxed_slice() }
    }

    #[inline]
    fn at(&self, index: usize) -> &str {
        slice_at(&self.data, &self.ends, index)
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<&str> {
        (index < self.ends.len()).then(|| self.at(index))
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Exact heap bytes owned by this packed snapshot (`data` + `ends`).
    pub fn estimated_bytes(&self) -> usize {
        self.data.len().saturating_add(self.ends.len().saturating_mul(size_of::<u32>()))
    }

    fn binary_search(&self, target: &str) -> Result<usize, usize> {
        let (mut lo, mut hi) = (0usize, self.ends.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.at(mid).cmp(target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }

    #[inline]
    pub fn contains(&self, path: &str) -> bool {
        self.binary_search(path).is_ok()
    }

    /// Whether any stored path begins with `prefix` (`O(log N)`).
    pub fn has_prefix(&self, prefix: &str) -> bool {
        let idx = self.binary_search(prefix).unwrap_or_else(|i| i);
        self.get(idx).is_some_and(|p| p.starts_with(prefix))
    }

    /// Yields every path in ascending UTF-8 byte order without allocating.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &str> + DoubleEndedIterator + '_ {
        (0..self.ends.len()).map(|i| self.at(i))
    }

    /// Returns a new snapshot containing `path`, or `None` if already present or over the byte cap.
    pub fn with_inserted(&self, path: &str) -> Option<Self> {
        let Err(idx) = self.binary_search(path) else { return None };
        let new_len = checked_packed_end(self.data.len(), path.len())? as usize;
        let add = path.len() as u32;
        let split = idx.checked_sub(1).map_or(0, |prev| self.ends[prev] as usize);
        let mut data = String::with_capacity(new_len);
        data.push_str(&self.data[..split]);
        data.push_str(path);
        data.push_str(&self.data[split..]);
        let mut ends = Vec::with_capacity(self.ends.len() + 1);
        ends.extend_from_slice(&self.ends[..idx]);
        ends.push(split as u32 + add);
        ends.extend(self.ends[idx..].iter().map(|&e| e + add));
        Some(Self { data: data.into_boxed_str(), ends: ends.into_boxed_slice() })
    }

    /// Returns a new snapshot without `path`, or `None` if `path` is absent.
    pub fn with_removed(&self, path: &str) -> Option<Self> {
        let Ok(idx) = self.binary_search(path) else { return None };
        let start = idx.checked_sub(1).map_or(0, |prev| self.ends[prev] as usize);
        let end = self.ends[idx] as usize;
        let removed_len = end - start;
        let sub = removed_len as u32;
        let mut data = String::with_capacity(self.data.len() - removed_len);
        data.push_str(&self.data[..start]);
        data.push_str(&self.data[end..]);
        let mut ends = Vec::with_capacity(self.ends.len() - 1);
        ends.extend_from_slice(&self.ends[..idx]);
        ends.extend(self.ends[idx + 1..].iter().map(|&e| e - sub));
        Some(Self { data: data.into_boxed_str(), ends: ends.into_boxed_slice() })
    }

    /// Sorted merge: retains entries matching `keep` and inserts non-decreasing `added`
    /// entries without displacing retained paths at the byte cap. Returns `None` when the
    /// resulting set equals `self`.
    pub fn merge_sorted<'a>(
        &self,
        keep: impl Fn(&str) -> bool,
        added: impl IntoIterator<Item = &'a str>,
    ) -> Option<Self> {
        let (kept_bytes, kept_count) = self.iter().fold((0usize, 0usize), |(bytes, count), e| {
            if keep(e) { (bytes + e.len(), count + 1) } else { (bytes, count) }
        });
        let mut headroom = MAX_PACKED_BYTES.saturating_sub(kept_bytes);
        let mut existing = self.iter().peekable();
        let mut incoming = assert_sorted(added).peekable();
        let mut data = String::with_capacity(kept_bytes);
        let mut ends = Vec::with_capacity(kept_count);
        let mut changed = false;
        loop {
            match (existing.peek().copied(), incoming.peek().copied()) {
                (Some(e), Some(a)) if e == a => {
                    existing.next();
                    incoming.next();
                    if keep(e) {
                        let _ = push_dedup(&mut data, &mut ends, e);
                    } else if !push_dedup_capped(&mut data, &mut ends, a, &mut headroom) {
                        changed = true;
                    }
                }
                (Some(e), Some(a)) if e > a => {
                    incoming.next();
                    changed |= push_dedup_capped(&mut data, &mut ends, a, &mut headroom);
                }
                (None, Some(a)) => {
                    incoming.next();
                    changed |= push_dedup_capped(&mut data, &mut ends, a, &mut headroom);
                }
                (Some(e), _) => {
                    existing.next();
                    if keep(e) {
                        let _ = push_dedup(&mut data, &mut ends, e);
                    } else {
                        changed = true;
                    }
                }
                (None, None) => break,
            }
        }
        changed.then(|| Self { data: data.into_boxed_str(), ends: ends.into_boxed_slice() })
    }
}

enum PathStorage {
    /// Caller-ordered snapshot packed into two exact-sized allocations (`u32` byte ends).
    Owned { data: Box<str>, ends: Box<[u32]> },
    /// Shared sorted snapshot reused directly from a workspace's `Arc<PackedPaths>`.
    Shared(Arc<PackedPaths>),
}

impl PathStorage {
    #[inline]
    fn path(&self, index: usize) -> &str {
        match self {
            Self::Owned { data, ends } => slice_at(data, ends, index),
            Self::Shared(paths) => paths.at(index),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Owned { ends, .. } => ends.len(),
            Self::Shared(paths) => paths.len(),
        }
    }

    fn estimated_bytes(&self) -> usize {
        match self {
            Self::Owned { data, ends } => {
                data.len().saturating_add(ends.len().saturating_mul(size_of::<u32>()))
            }
            Self::Shared(paths) => paths.estimated_bytes(),
        }
    }
}

pub struct PathIndex {
    storage: PathStorage,
    arena: SearchArena,
}

impl PathIndex {
    pub fn new(paths: impl Iterator<Item = String>) -> Self {
        let mut arena = SearchArena::default();
        let (lower, _) = paths.size_hint();
        let mut data = String::new();
        let mut ends = Vec::with_capacity(lower);
        for p in paths {
            let Some(end) = checked_packed_end(data.len(), p.len()) else {
                continue;
            };
            arena.push(&p);
            data.push_str(&p);
            ends.push(end);
        }
        // A first letter answers from a list made here, not by ranking every path on the key.
        arena.prepare_first_letters(MOST);
        arena.compact();
        let storage = PathStorage::Owned {
            data: data.into_boxed_str(),
            ends: ends.into_boxed_slice(),
        };
        Self { storage, arena }
    }

    /// Builds a search index sharing `paths` directly (zero duplicate path-text copy).
    pub fn from_packed(paths: Arc<PackedPaths>) -> Self {
        let mut arena = SearchArena::with_capacity(paths.len(), paths.data.len());
        for p in paths.iter() {
            arena.push(p);
        }
        arena.prepare_first_letters(MOST);
        arena.compact();
        Self { storage: PathStorage::Shared(paths), arena }
    }

    pub fn len(&self) -> usize {
        self.storage.len()
    }

    pub fn is_empty(&self) -> bool {
        self.storage.len() == 0
    }

    /// Approximate heap bytes owned by this packed path snapshot and its search arena.
    pub fn estimated_bytes(&self) -> usize {
        self.storage.estimated_bytes().saturating_add(self.arena.allocated_bytes())
    }

    /// Approximate heap bytes deduplicating shared [`Arc<PackedPaths>`] via `count_packed`.
    pub fn estimated_bytes_with(
        &self,
        count_packed: &mut dyn FnMut(&Arc<PackedPaths>) -> usize,
    ) -> usize {
        let path_bytes = match &self.storage {
            PathStorage::Owned { .. } => self.storage.estimated_bytes(),
            PathStorage::Shared(paths) => count_packed(paths),
        };
        path_bytes.saturating_add(self.arena.allocated_bytes())
    }

    pub fn query(&self, query: &str, limit: usize) -> Vec<String> {
        if query.is_empty() {
            return (0..self.storage.len().min(limit))
                .map(|i| self.storage.path(i).to_owned())
                .collect();
        }
        self.arena
            .query(query, limit)
            .into_iter()
            .map(|i| self.storage.path(i).to_owned())
            .collect()
    }
}

enum BuildInput {
    Owned(Vec<String>),
    Packed(Arc<PackedPaths>),
}

impl BuildInput {
    fn build(self) -> PathIndex {
        match self {
            Self::Owned(paths) => PathIndex::new(paths.into_iter()),
            Self::Packed(paths) => PathIndex::from_packed(paths),
        }
    }
}

/// A path list's index, built on a worker (or inline on `wasm32`) when the list changes so no
/// keystroke waits for it.
#[derive(Default)]
pub struct LivePaths {
    state: PathsState,
    worker: PathWorker,
    /// The last generation asked for.
    asked: u64,
}

/// Empty until a list arrives; building a generation (still answering from the index before
/// it, if any); or ready on one.
#[derive(Default)]
enum PathsState {
    #[default]
    Empty,
    Building {
        generation: u64,
        shown: Option<(u64, Arc<PathIndex>)>,
    },
    Ready {
        generation: u64,
        index: Arc<PathIndex>,
    },
}

enum PathsEvent {
    /// The list changed: generation `0` is the one to build.
    Changed(u64),
    Landed(u64, Arc<PathIndex>),
}

enum PathsEffect {
    Build(u64),
}

impl PathsState {
    fn step(&mut self, event: PathsEvent) -> Option<PathsEffect> {
        match event {
            PathsEvent::Changed(generation) => {
                let shown = match std::mem::take(self) {
                    PathsState::Empty => None,
                    PathsState::Building { shown, .. } => shown,
                    PathsState::Ready { generation, index } => Some((generation, index)),
                };
                *self = PathsState::Building { generation, shown };
                Some(PathsEffect::Build(generation))
            }
            PathsEvent::Landed(generation, index) => {
                if matches!(self, PathsState::Building { generation: g, .. } if *g == generation) {
                    *self = PathsState::Ready { generation, index };
                }
                None
            }
        }
    }

    fn index(&self) -> Option<&Arc<PathIndex>> {
        match self {
            PathsState::Empty => None,
            PathsState::Building { shown, .. } => shown.as_ref().map(|(_, i)| i),
            PathsState::Ready { index, .. } => Some(index),
        }
    }
}

impl LivePaths {
    pub fn set_waker(&mut self, waker: Waker) {
        self.worker.set_waker(waker);
    }

    fn request(&mut self, input: BuildInput) {
        self.asked += 1;
        if let Some(PathsEffect::Build(generation)) =
            self.state.step(PathsEvent::Changed(self.asked))
        {
            self.worker.request(generation, input);
        }
    }

    /// The list is now `paths`: its index builds on a worker.
    pub fn changed(&mut self, paths: Vec<String>) {
        self.request(BuildInput::Owned(paths));
    }

    /// The list is now the shared packed snapshot `paths`: its index builds on a worker and
    /// shares `paths` directly without cloning strings or duplicating raw path bytes.
    pub fn changed_packed(&mut self, paths: Arc<PackedPaths>) {
        self.request(BuildInput::Packed(paths));
    }

    /// Whether a background index build is in flight.
    pub fn is_building(&self) -> bool {
        matches!(self.state, PathsState::Building { .. })
    }

    /// Lands a built index: true when the answers change.
    pub fn poll(&mut self) -> bool {
        let Some((generation, index)) = self.worker.take() else {
            return false;
        };
        let _ = self.state.step(PathsEvent::Landed(generation, index));
        matches!(self.state, PathsState::Ready { generation: g, .. } if g == generation)
    }

    /// Which index answers: changes when one lands.
    pub fn version(&self) -> u64 {
        match &self.state {
            PathsState::Empty | PathsState::Building { shown: None, .. } => 0,
            PathsState::Building {
                shown: Some((generation, _)),
                ..
            }
            | PathsState::Ready { generation, .. } => *generation,
        }
    }

    /// Approximate heap bytes owned by the currently retained [`PathIndex`] (`0` when empty).
    pub fn estimated_bytes(&self) -> usize {
        self.state.index().map_or(0, |i| i.estimated_bytes())
    }

    /// Approximate heap bytes deduplicating shared [`Arc<PackedPaths>`] via `count_packed`.
    pub fn estimated_bytes_with(
        &self,
        count_packed: &mut dyn FnMut(&Arc<PackedPaths>) -> usize,
    ) -> usize {
        self.state
            .index()
            .map_or(0, |i| i.estimated_bytes_with(count_packed))
    }

    /// The paths matching `query` in the index built last; none before the first lands.
    pub fn query(&self, query: &str, limit: usize) -> Vec<String> {
        self.state
            .index()
            .map(|i| i.query(query, limit))
            .unwrap_or_default()
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod worker {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Mutex};

    use super::{BuildInput, PathIndex, Waker};

    /// Active worker phase. At most one worker thread exists at any time: none in `Idle` or
    /// `Ready`, and one in `Queued`, `Building`, or `Draining`. A queued job always supersedes
    /// any previously landed index, so `Queued` and a landed index can never coexist.
    #[derive(Default)]
    enum Phase {
        /// No worker thread is running and no built index waits for `take`.
        #[default]
        Idle,
        /// No worker thread is running; the latest built index waits for `take`.
        Ready(u64, Arc<PathIndex>),
        /// A worker thread exists and a newer job is queued (either freshly spawned before its
        /// first dequeue, or currently building a stale generation whose result will be discarded).
        Queued(u64, BuildInput),
        /// The worker thread is actively building `generation` with no newer request queued.
        Building(u64),
        /// The worker finished its current build (storing `landed` if it succeeded and has not
        /// yet been taken) and is looping back to exit unless another request arrives first.
        Draining(Option<(u64, Arc<PathIndex>)>),
    }

    /// Shared worker slot protected by `Inner::slot`: either active or cancelled on drop (which
    /// holds no waker, pending job, or landed index).
    enum Slot {
        Active { waker: Option<Waker>, phase: Phase },
        Cancelled,
    }

    impl Default for Slot {
        fn default() -> Self {
            Self::Active {
                waker: None,
                phase: Phase::Idle,
            }
        }
    }

    enum SlotEvent {
        SetWaker(Waker),
        Request { generation: u64, paths: BuildInput },
        Take,
        Cancel,
        WorkerNext,
        WorkerFinished { generation: u64, built: Option<Arc<PathIndex>> },
    }

    enum SlotEffect {
        DropWaker(Option<Waker>),
        Requested {
            spawn: bool,
            drop_landed: Option<(u64, Arc<PathIndex>)>,
            drop_pending: Option<(u64, BuildInput)>,
        },
        Taken(Option<(u64, Arc<PathIndex>)>),
        DropSlot(Slot),
        Run(Option<(u64, BuildInput)>),
        Finished {
            wake: Option<Waker>,
            drop_index: Option<Arc<PathIndex>>,
        },
    }

    impl Slot {
        /// Pure state transition run under `Inner::slot`. Every replaced or discarded value is
        /// returned in the effect so the caller drops it after releasing the mutex.
        fn step(&mut self, event: SlotEvent) -> SlotEffect {
            match (self, event) {
                (Slot::Active { waker, .. }, SlotEvent::SetWaker(next)) => {
                    SlotEffect::DropWaker(waker.replace(next))
                }
                (Slot::Cancelled, SlotEvent::SetWaker(next)) => SlotEffect::DropWaker(Some(next)),
                (Slot::Active { phase, .. }, SlotEvent::Request { generation, paths }) => {
                    let (spawn, drop_landed, drop_pending) =
                        match std::mem::replace(phase, Phase::Queued(generation, paths)) {
                            Phase::Idle => (true, None, None),
                            Phase::Ready(g, idx) => (true, Some((g, idx)), None),
                            Phase::Queued(g, p) => (false, None, Some((g, p))),
                            Phase::Building(_) => (false, None, None),
                            Phase::Draining(landed) => (false, landed, None),
                        };
                    SlotEffect::Requested {
                        spawn,
                        drop_landed,
                        drop_pending,
                    }
                }
                (Slot::Cancelled, SlotEvent::Request { generation, paths }) => {
                    SlotEffect::Requested {
                        spawn: false,
                        drop_landed: None,
                        drop_pending: Some((generation, paths)),
                    }
                }
                (Slot::Active { phase, .. }, SlotEvent::Take) => {
                    let taken = match phase {
                        Phase::Ready(_, _) => match std::mem::replace(phase, Phase::Idle) {
                            Phase::Ready(g, idx) => Some((g, idx)),
                            _ => unreachable!(),
                        },
                        Phase::Draining(landed) => landed.take(),
                        Phase::Idle | Phase::Queued(_, _) | Phase::Building(_) => None,
                    };
                    SlotEffect::Taken(taken)
                }
                (Slot::Cancelled, SlotEvent::Take) => SlotEffect::Taken(None),
                (slot, SlotEvent::Cancel) => {
                    SlotEffect::DropSlot(std::mem::replace(slot, Slot::Cancelled))
                }
                (Slot::Active { phase, .. }, SlotEvent::WorkerNext) => {
                    match std::mem::take(phase) {
                        Phase::Queued(generation, paths) => {
                            *phase = Phase::Building(generation);
                            SlotEffect::Run(Some((generation, paths)))
                        }
                        Phase::Draining(Some((g, idx))) => {
                            *phase = Phase::Ready(g, idx);
                            SlotEffect::Run(None)
                        }
                        Phase::Draining(None) | Phase::Idle => {
                            *phase = Phase::Idle;
                            SlotEffect::Run(None)
                        }
                        prev @ (Phase::Ready(_, _) | Phase::Building(_)) => {
                            *phase = prev;
                            SlotEffect::Run(None)
                        }
                    }
                }
                (Slot::Cancelled, SlotEvent::WorkerNext) => SlotEffect::Run(None),
                (
                    Slot::Active { waker, phase },
                    SlotEvent::WorkerFinished { generation, built },
                ) => match phase {
                    Phase::Building(g) if *g == generation => {
                        let wake = built.as_ref().and_then(|_| waker.clone());
                        *phase = Phase::Draining(built.map(|idx| (generation, idx)));
                        SlotEffect::Finished {
                            wake,
                            drop_index: None,
                        }
                    }
                    _ => SlotEffect::Finished {
                        wake: None,
                        drop_index: built,
                    },
                },
                (Slot::Cancelled, SlotEvent::WorkerFinished { built, .. }) => {
                    SlotEffect::Finished {
                        wake: None,
                        drop_index: built,
                    }
                }
            }
        }
    }

    #[derive(Default)]
    struct Inner {
        slot: Mutex<Slot>,
    }

    impl Inner {
        fn step(&self, event: SlotEvent) -> SlotEffect {
            self.slot.lock().unwrap_or_else(|e| e.into_inner()).step(event)
        }
    }

    /// Latest-wins background builder: at most one thread per `LivePaths`, coalescing rapid
    /// updates and dropping stale builds before they can land or wake.
    #[derive(Default)]
    pub(super) struct PathWorker {
        inner: Arc<Inner>,
    }

    impl PathWorker {
        pub(super) fn set_waker(&mut self, waker: Waker) {
            if let SlotEffect::DropWaker(old) = self.inner.step(SlotEvent::SetWaker(waker)) {
                drop(old);
            }
        }

        pub(super) fn request(&mut self, generation: u64, paths: BuildInput) {
            let SlotEffect::Requested {
                spawn,
                drop_landed,
                drop_pending,
            } = self.inner.step(SlotEvent::Request { generation, paths })
            else {
                return;
            };
            drop(drop_landed);
            drop(drop_pending);
            if spawn {
                let inner = self.inner.clone();
                if std::thread::Builder::new()
                    .name("opencode-paths".into())
                    .spawn(move || drive(inner))
                    .is_err()
                {
                    drive(self.inner.clone());
                }
            }
        }

        pub(super) fn take(&mut self) -> Option<(u64, Arc<PathIndex>)> {
            match self.inner.step(SlotEvent::Take) {
                SlotEffect::Taken(landed) => landed,
                _ => None,
            }
        }
    }

    impl Drop for PathWorker {
        fn drop(&mut self) {
            if let SlotEffect::DropSlot(old) = self.inner.step(SlotEvent::Cancel) {
                drop(old);
            }
        }
    }

    fn drive(inner: Arc<Inner>) {
        loop {
            let SlotEffect::Run(Some((generation, paths))) = inner.step(SlotEvent::WorkerNext)
            else {
                return;
            };
            let built = catch_unwind(AssertUnwindSafe(|| Arc::new(paths.build()))).ok();
            let SlotEffect::Finished { wake, drop_index } =
                inner.step(SlotEvent::WorkerFinished { generation, built })
            else {
                return;
            };
            drop(drop_index);
            if let Some(waker) = wake {
                waker();
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod worker {
    use std::sync::Arc;

    use super::{BuildInput, PathIndex, Waker};

    #[derive(Default)]
    pub(super) struct PathWorker {
        landed: Option<(u64, Arc<PathIndex>)>,
        waker: Option<Waker>,
    }

    impl PathWorker {
        pub(super) fn set_waker(&mut self, waker: Waker) {
            self.waker = Some(waker);
        }

        pub(super) fn request(&mut self, generation: u64, paths: BuildInput) {
            self.landed = Some((generation, Arc::new(paths.build())));
            if let Some(waker) = self.waker.clone() {
                waker();
            }
        }

        pub(super) fn take(&mut self) -> Option<(u64, Arc<PathIndex>)> {
            self.landed.take()
        }
    }
}

use worker::PathWorker;
