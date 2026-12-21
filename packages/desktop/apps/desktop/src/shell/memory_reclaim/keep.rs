//! Per-server liveness predicate and candidate-collection helpers for `memory_reclaim`.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::Hasher;

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use super::maintenance::SweepMode;
use crate::{App, Route, files, windows};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HoldsCoverage {
    Base,
    Dirs,
    Hashes,
    DirsAndHashes,
}

impl HoldsCoverage {
    pub(super) const fn from_flags(need_review_dirs: bool, push_hashes: bool) -> Self {
        match (need_review_dirs, push_hashes) {
            (false, false) => Self::Base,
            (true, false) => Self::Dirs,
            (false, true) => Self::Hashes,
            (true, true) => Self::DirsAndHashes,
        }
    }

    const fn satisfies(self, required: Self) -> bool {
        matches!(
            (self, required),
            (Self::DirsAndHashes, _)
                | (_, Self::Base)
                | (Self::Dirs, Self::Dirs)
                | (Self::Hashes, Self::Hashes)
        )
    }

    const fn without_hashes(self) -> Self {
        match self {
            Self::Base | Self::Hashes => Self::Base,
            Self::Dirs | Self::DirsAndHashes => Self::Dirs,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct HoldsKey {
    pub(super) tracked_epoch: (u64, u64),
    pub(super) checkout_ver: u64,
    parked_wake_seq: u64,
    sessions: (u64, u64),
    tabs: (u64, u64),
    route: (u64, u64),
    opening: (u64, u64),
    running: (u64, u64),
    transcripts: (u64, u64),
    other_scoped: Vec<(ServerKey, String)>,
    other_shown: Vec<(ServerKey, Vec<String>)>,
}

#[derive(Default)]
pub(super) enum HoldsStamp {
    #[default]
    Stale,
    Valid { key: HoldsKey, coverage: HoldsCoverage },
}

impl HoldsStamp {
    pub(super) fn matches(&self, cur: &HoldsKey, required: HoldsCoverage) -> bool {
        matches!(self, Self::Valid { key, coverage } if key == cur && coverage.satisfies(required))
    }

    pub(super) fn drop_hashes(&mut self) {
        if let Self::Valid { coverage, .. } = self {
            *coverage = coverage.without_hashes();
        }
    }

    /// Advances only the thread-local tracked mutation epoch after synchronous non-hold-adding
    /// prune steps (such as `turn_diffs.retain` or `UserRetainState`), keeping `global_epoch` and
    /// every hold-affecting field version strict so any concurrent write or mutation invalidates.
    pub(super) fn advance_local_epoch_after_prune(&mut self, s: &App, epoch_before: (u64, u64)) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.advance_local_epoch_after_prune_impl(s, epoch_before); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { super::maintenance::split::advance_holds_epoch(self, s, epoch_before); }
    }

    #[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
    pub(super) fn advance_local_epoch_after_prune_impl(&mut self, s: &App, epoch_before: (u64, u64)) {
        let Self::Valid { key, .. } = self else { return };
        let epoch_after = rune::tracked::current_mutation_epoch();
        if epoch_after != epoch_before
            && epoch_after.1 == key.tracked_epoch.1
            && key.tracked_epoch == epoch_before
            && s.checkout.version() == key.checkout_ver
            && cell_ver(&s.sessions) == key.sessions
            && cell_ver(&s.tabs) == key.tabs
            && cell_ver(&s.route) == key.route
            && cell_ver(&s.opening) == key.opening
            && cell_ver(&s.running) == key.running
            && cell_ver(&s.transcripts) == key.transcripts
        {
            key.tracked_epoch.0 = epoch_after.0;
        }
    }
}

#[inline]
fn cell_ver<T>(cell: &Tracked<T>) -> (u64, u64) {
    (Tracked::id(cell), Tracked::version(cell))
}

pub(super) fn capture_holds_key(s: &App, win_id: &str, keys: &[ServerKey]) -> HoldsKey {
    let other_scoped = windows::other_windows_all_shown_scoped(win_id);
    let mut other_shown = Vec::new();
    for key in keys {
        let shown = windows::other_windows_shown(win_id, key);
        if !shown.is_empty() {
            other_shown.push((key.clone(), shown));
        }
    }
    HoldsKey {
        tracked_epoch: rune::tracked::current_mutation_epoch(),
        checkout_ver: s.checkout.version(),
        parked_wake_seq: crate::tick::parked_wake_seq(s),
        sessions: cell_ver(&s.sessions),
        tabs: cell_ver(&s.tabs),
        route: cell_ver(&s.route),
        opening: cell_ver(&s.opening),
        running: cell_ver(&s.running),
        transcripts: cell_ver(&s.transcripts),
        other_scoped,
        other_shown,
    }
}

#[inline]
fn hash_str(s: &str) -> u64 {
    let mut h = FxHasher::default();
    h.write(s.as_bytes());
    h.finish()
}

/// Reusable hash-indexed `session_id -> row index` scratch buffer shared across servers within a
/// sweep so [`ServerKeep::parent_of`] avoids allocating and dropping a fresh map per
/// catalog-missing server. Stores `(FxHash(id), index)` with exact `&str` verification on lookup
/// and an overflow list for hash collisions, keeping entries lifetime-free (`16 B` vs `32 B` for
/// `(&str, Option<&str>)`) with zero string cloning or `Arc` refcount churn.
#[derive(Default)]
pub(super) struct ParentScratch {
    index: FxHashMap<u64, usize>,
    overflow: Vec<usize>,
}

impl ParentScratch {
    #[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
    pub(super) fn populate(&mut self, sessions: &[SessionInfo]) {
        self.index.clear();
        self.overflow.clear();
        self.index.reserve(sessions.len());
        for (i, sess) in sessions.iter().enumerate() {
            let id = sess.id.as_str();
            let h = hash_str(id);
            if let Some(&first) = self.index.get(&h) {
                if sessions[first].id.as_str() == id
                    || self.overflow.iter().any(|&ov| sessions[ov].id.as_str() == id)
                {
                    continue;
                }
                self.overflow.push(i);
            } else {
                self.index.insert(h, i);
            }
        }
    }

    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), inline)]
    #[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
    pub(super) fn parent_index(&self, sessions: &[SessionInfo], id: &str) -> Option<usize> {
        let &first = self.index.get(&hash_str(id))?;
        if sessions[first].id.as_str() == id {
            return Some(first);
        }
        self.overflow
            .iter()
            .copied()
            .find(|&ov| sessions[ov].id.as_str() == id)
    }
}

/// Borrowed per-server liveness predicate that avoids rebuilding `Catalog` or cloning
/// unreferenced subagent session IDs during periodic 30 s sweeps.
///
/// `memory_reclaim` intentionally keeps open non-draft tabs out of closed-tab eviction (preserving
/// tab UI, files, and review state so switching stays fast; background transcript hibernation and
/// packing are owned separately by `tab_hibernate.rs`).
pub(super) struct ServerKeep<'a> {
    srv: &'a ServerKey,
    shown: FxHashSet<&'a str>,
    starts: &'a crate::new_session::Starts,
    sessions_tracked: &'a Tracked<Vec<SessionInfo>>,
    sessions: &'a [SessionInfo],
    catalog: Option<&'a crate::session_catalog::Catalog>,
    lineage: (u64, u64),
    parents: &'a RefCell<ParentScratch>,
    parents_ready: OnceCell<()>,
}

impl<'a> ServerKeep<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        srv: &'a ServerKey, tabs: &'a [crate::tabs::Tab], route: &'a Route,
        opening: Option<&'a crate::session_pages::Opening>, running: &'a HashSet<String>,
        other_shown: &'a [String], starts: &'a crate::new_session::Starts,
        sessions_tracked: &'a Tracked<Vec<SessionInfo>>, catalog: Option<&'a crate::session_catalog::Catalog>,
        lineage: (u64, u64), parents: &'a RefCell<ParentScratch>,
    ) -> Self {
        let same = |k: &ServerKey| crate::servers::runtime::same_peer_key(k, srv);
        let route_id = match route { Route::Session { server, id } if same(server) => Some(id.as_str()), _ => None };
        let open_id = opening.and_then(|o| match &o.from { Route::Session { server, id } if same(server) => Some(id.as_str()), _ => None });
        let shown = tabs.iter().filter(|t| !t.is_draft() && same(&t.server)).map(|t| t.id.as_str())
            .chain(route_id).chain(open_id)
            .chain(running.iter().map(String::as_str))
            .chain(other_shown.iter().map(String::as_str))
            .collect();
        Self {
            srv, shown, starts, sessions_tracked, sessions: Tracked::untracked(sessions_tracked),
            catalog, lineage, parents, parents_ready: OnceCell::new(),
        }
    }

    fn parent_of(&self, id: &str) -> Option<&'a str> {
        if self.sessions.len() < crate::session_catalog::THRESHOLD {
            return self.sessions.iter().find(|s| s.id == id)?.parent.as_deref();
        }
        if let Some(hit) = self.catalog.and_then(|c| c.lookup_cached_index(self.sessions_tracked, id, self.lineage)) {
            return hit.and_then(|i| self.sessions[i].parent.as_deref());
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            self.parents_ready.get_or_init(|| self.parents.borrow_mut().populate(self.sessions));
            let parents = self.parents.borrow();
            parents.parent_index(self.sessions, id).and_then(|i| self.sessions[i].parent.as_deref())
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { super::maintenance::split::parent_of(self.parents, &self.parents_ready, self.sessions, id) }
    }

    fn has_shown_ancestor<'s>(&self, cur: &'s str) -> bool where 'a: 's {
        crate::recent_page::has_ancestor_in(cur, &self.shown, |id| self.parent_of(id))
    }

    pub(super) fn is_kept(&self, id: &str) -> bool {
        self.starts.has_for(self.srv, id) || (!self.shown.is_empty() && self.has_shown_ancestor(id))
    }

    fn is_session_kept(&self, sess: &SessionInfo) -> bool {
        self.starts.has_for(self.srv, &sess.id) || (!self.shown.is_empty() && (
            self.shown.contains(sess.id.as_str())
                || sess.parent.as_deref().is_some_and(|p| self.has_shown_ancestor(p))
        ))
    }

    pub(super) fn push_kept_dirs(&self, out: &mut Vec<&'a str>) {
        if self.shown.is_empty() && self.starts.is_empty() { return; }
        let mut seen: Option<HashSet<&'a str>> = None;
        for (idx, sess) in self.sessions.iter().enumerate() {
            let d = sess.directory.as_str();
            if !d.is_empty() && self.is_session_kept(sess) {
                push_unique_str(out, &mut seen, d, self.sessions.len() - idx > 2);
            }
        }
    }

    pub(super) fn extend_all(&self, kept_ids: &mut HashSet<String>, mut keep_dirs: Option<&mut HashSet<String>>) {
        if self.shown.is_empty() && self.starts.is_empty() { return; }
        for &id in &self.shown {
            if !kept_ids.contains(id) { kept_ids.insert(id.to_owned()); }
        }
        let mut seen_raw_dirs: FxHashSet<&str> = FxHashSet::default();
        for sess in self.sessions {
            if !self.is_session_kept(sess) { continue; }
            if !kept_ids.contains(sess.id.as_str()) { kept_ids.insert(sess.id.to_string()); }
            if let Some(dirs) = keep_dirs.as_deref_mut() && seen_raw_dirs.insert(sess.directory.as_str()) {
                let d = crate::review::dir_key(&sess.directory);
                if !d.is_empty() { dirs.insert(d); }
            }
        }
    }
}

pub(super) fn push_unique_str<'a>(
    out: &mut Vec<&'a str>,
    seen: &mut Option<HashSet<&'a str>>,
    item: &'a str,
    promote: bool,
) {
    let is_new = match seen {
        Some(set) => set.insert(item),
        None if promote && out.len() > 16 => {
            let mut set = HashSet::with_capacity(out.len() + 1);
            set.extend(out.iter().copied());
            let inserted = set.insert(item);
            *seen = Some(set);
            inserted
        }
        None => !out.contains(&item),
    };
    if is_new {
        out.push(item);
    }
}

pub(super) fn collect_active_candidates(s: &App) -> HashSet<String> {
    let mut out = HashSet::new();
    if let Some(m) = crate::files::split::ready_module(s) { (m.mr_collect_candidates)(s, &mut out); }
    crate::plugin_host::PluginHostFeature::collect_cache_session_ids(s, &mut out);
    out
}

pub(crate) fn collect_candidates_impl(s: &App, out: &mut HashSet<String>) {
    if let Some(r) = s.kernel.slots.try_untracked(&crate::review::REVIEW) { out.extend(r.sessions.keys().cloned()); }
    if let Some(f) = s.kernel.slots.try_untracked(&files::FILES) {
        for id in f.sessions.keys().map(String::as_str).chain(files::watch::holder_sessions(&f.watches)) {
            if !out.contains(id) { out.insert(id.to_owned()); }
        }
    }
}

pub(super) fn stale_slot_keys(s: &App, kept: &HashSet<String>) -> (Vec<String>, Vec<String>) {
    crate::files::split::ready_module(s).map_or_else(|| (Vec::new(), Vec::new()), |m| (m.mr_stale_keys)(s, kept))
}

pub(crate) fn stale_slot_keys_impl(s: &App, kept: &HashSet<String>) -> (Vec<String>, Vec<String>) {
    let review_gone = s.kernel.slots.try_untracked(&crate::review::REVIEW)
        .map_or_else(Vec::new, |r| r.sessions.keys().filter(|id| !kept.contains(*id)).cloned().collect());
    let files_gone = s.kernel.slots.try_untracked(&files::FILES).map_or_else(Vec::new, |f| {
        let mut gone: Vec<String> = f.sessions.keys().filter(|id| !kept.contains(*id)).cloned().collect();
        if f.watches.is_empty() { return gone; }
        let mut inline = [""; 16];
        let mut inline_len = 0usize;
        let mut seen: Option<HashSet<&str>> = None;
        for id in files::watch::holder_sessions(&f.watches) {
            if kept.contains(id) || f.sessions.contains_key(id) { continue; }
            let is_new = match &mut seen {
                Some(set) => set.insert(id),
                None if inline[..inline_len].contains(&id) => false,
                None if inline_len < inline.len() => {
                    inline[inline_len] = id;
                    inline_len += 1;
                    true
                }
                None => {
                    let mut set = HashSet::with_capacity(inline.len() + 1);
                    set.extend(inline);
                    set.insert(id);
                    seen = Some(set);
                    true
                }
            };
            if is_new {
                gone.push(id.to_owned());
            }
        }
        gone
    });
    (review_gone, files_gone)
}

/// Active 30 s sweeps before running a periodic `USER_FILES` grace pass even when no transcript
/// key disappeared (120 s), reclaiming attachments left behind by LRU-evicted hover prefetches or
/// message trims.
const PERIODIC_USER_RETAIN_SWEEPS: u8 = 4;

/// Minimum `App::clock` elapsed seconds between marking an unreferenced `USER_FILES` entry
/// `GraceOnce` and evicting it on a confirming active sweep (so 5 s fast-drop sweeps cannot
/// shorten the 30 s in-flight background page-worker grace window).
const GRACE_MIN_SECS: f64 = 25.0;

/// Zero-per-ID-allocation exact string set backed by one contiguous byte buffer plus an
/// `FxHashMap<u64, (usize, usize)>` index (with an exact-byte overflow list for hash collisions).
/// Eliminates `Vec<String>` cloning across transcripts, page pools, parked halves, and peers while
/// preserving exact `&str` equality so hash collisions can never drop a live user message.
#[derive(Default)]
struct LiveUserIdSet {
    bytes: Vec<u8>,
    index: FxHashMap<u64, (usize, usize)>,
    overflow: Vec<(usize, usize)>,
}

impl LiveUserIdSet {
    #[inline]
    fn slice(&self, (start, len): (usize, usize)) -> &[u8] {
        &self.bytes[start..start + len]
    }

    fn insert(&mut self, id: &str) {
        let h = hash_str(id);
        let raw = id.as_bytes();
        if let Some(&span) = self.index.get(&h) {
            if self.slice(span) == raw || self.overflow.iter().any(|&ov| self.slice(ov) == raw) {
                return;
            }
            let start = self.bytes.len();
            self.bytes.extend_from_slice(raw);
            self.overflow.push((start, raw.len()));
            return;
        }
        let start = self.bytes.len();
        self.bytes.extend_from_slice(raw);
        self.index.insert(h, (start, raw.len()));
    }

    #[inline]
    fn contains(&self, id: &str) -> bool {
        let h = hash_str(id);
        let Some(&span) = self.index.get(&h) else {
            return false;
        };
        let raw = id.as_bytes();
        self.slice(span) == raw || self.overflow.iter().any(|&ov| self.slice(ov) == raw)
    }
}

fn collect_live_user_messages(s: &App) -> LiveUserIdSet {
    let active_server = crate::servers::runtime::active(s).clone();
    let mut live = LiveUserIdSet::default();
    for t in Tracked::untracked(&s.transcripts).values() {
        for m in &t.messages {
            if let opencode_kit::model::Message::User { id, .. } = m {
                live.insert(id);
            }
        }
    }
    for inbox in Tracked::untracked(&s.inboxes).values() {
        for item in &inbox.items {
            live.insert(&item.id);
        }
    }
    Tracked::untracked(&s.pages).visit_user_message_ids(&mut |id| live.insert(id));
    crate::servers::runtime::visit_parked_user_message_ids(s, &mut |id| live.insert(id));
    crate::servers::runtime::visit_other_peer_user_message_ids(&active_server, &mut |id| live.insert(id));
    windows::visit_other_windows_cached_user_messages(&Tracked::untracked(&s.window).id, &mut |id| live.insert(id));
    live
}

/// Immediately prunes process-global user-message metadata (`USER_FILES`, creation times,
/// mentions, comments, inbox payloads) to IDs still held across transcripts, pages, peers, and
/// active inboxes (`App::on_rest`, `Maintenance`, and `on_tab_closed`). Short-circuits in O(1)
/// when all user-message side stores are empty while still sweeping model interners once.
pub(super) fn retain_global_user_messages(s: &App) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { retain_global_user_messages_impl(s); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::maintenance::split::retain_global_user_messages(s); }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(super) fn retain_global_user_messages_impl(s: &App) {
    if !opencode_kit::model::has_user_message_entries() {
        opencode_kit::model::prune_interners();
        return;
    }
    let live = collect_live_user_messages(s);
    let evicted = opencode_kit::model::retain_user_messages_detached(&|id| live.contains(id));
    if !evicted.is_empty() { opencode_ui::drop_off_ui(evicted); }
}

#[cfg(target_arch = "wasm32")]
fn retain_global_user_messages_now(s: &App) {
    if !opencode_kit::model::has_user_message_entries() {
        opencode_kit::model::prune_interners();
        return;
    }
    let live = collect_live_user_messages(s);
    let evicted = opencode_kit::model::retain_user_messages_detached(&|id| live.contains(id));
    drop(evicted);
}

/// Two-sweep grace retention for `USER_FILES` during active 30 s sweeps (single-window only):
/// returns `true` when at least one entry remains in `GraceOnce` awaiting its confirming sweep.
/// Skips collecting message IDs when `USER_FILES` is empty.
fn retain_global_user_files_grace(s: &App) -> bool {
    if !opencode_kit::model::has_user_files() {
        return false;
    }
    let live = collect_live_user_messages(s);
    let (has_graced, evicted) =
        opencode_kit::model::retain_user_files_grace_detached(&|id| live.contains(id));
    if !evicted.is_empty() { opencode_ui::drop_off_ui(evicted); }
    has_graced
}

/// Pushes FNV-1a fingerprints of every transcript key on `srv` not present in `gone` in O(N + M).
pub(super) fn push_surviving_hashes(
    srv: &ServerKey, transcripts: &HashMap<String, opencode_kit::model::Transcript>, gone: &[String], out: &mut Vec<u64>,
) {
    // An empty `gone` collects into an unallocated set and skips every probe.
    let gone_set: FxHashSet<&str> = gone.iter().map(String::as_str).collect();
    let survives = |id: &&String| gone_set.is_empty() || !gone_set.contains(id.as_str());
    out.extend(transcripts.keys().filter(survives).map(|id| hash_transcript_key(srv, id)));
}

/// Deterministic 64-bit FNV-1a fingerprint for one `(server, session_id)` resident transcript key.
pub(super) fn hash_transcript_key(srv: &ServerKey, id: &str) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mix = |mut h: u64, bytes: &[u8]| {
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(PRIME);
        }
        h
    };
    let h = mix(OFFSET, srv.as_str().as_bytes());
    mix((h ^ 0xff).wrapping_mul(PRIME), id.as_bytes())
}

/// Explicit state machine scheduling global `USER_FILES` retention so attachments (`Arc<[Attachment]>`,
/// up to 20 MiB each) orphaned by `tab_hibernate` or prefetched-page eviction are reclaimed on
/// active 30 s sweeps via a two-sweep grace window (`>= 25 s`) without racing background page
/// workers (`session-prefetch`, history reads, `> 16 MiB` pages in flight) or sibling windows'
/// offline local transcripts.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum UserRetainState {
    #[default]
    Unprimed,
    /// Retained against `seen` (sorted deduplicated `(server, session_id)` hashes).
    Clean { seen: Vec<u64>, quiet_sweeps: u8 },
    /// At least one `USER_FILES` entry entered `GraceOnce` at `since`; confirm eviction on the
    /// next safe active sweep once `GRACE_MIN_SECS` has elapsed.
    Gracing { seen: Vec<u64>, since: f64 },
    /// A transcript disappeared or periodic check came due while unsafe; retry when safe.
    Pending,
}

/// Whether any early, active, parked, or sibling-window `session_pages` fetch or unmerged
/// channel result is in flight.
pub(super) fn any_page_work_in_flight(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { any_page_work_in_flight_impl(s) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::maintenance::split::any_page_work_in_flight(s) }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(super) fn any_page_work_in_flight_impl(s: &App) -> bool {
    Tracked::untracked(&s.launch)
        .early_page
        .as_ref()
        .is_some_and(crate::session_pages::Early::is_in_flight)
        || Tracked::untracked(&s.pages).has_in_flight_work()
        || s.checkout.has_parked_page_work_in_flight()
        || windows::any_other_window_page_work_in_flight(&Tracked::untracked(&s.window).id)
}

/// Explicit safety and intensity classification for one `UserRetainEvent::Sweep`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UserRetainEligibility {
    /// `App::on_rest` (`FullRest` / `HiddenRest`): runs `FullRetain` when `safe` (all windows
    /// reported and zero page workers in flight), else defers to `Pending`.
    FullRest { safe: bool },
    /// 5-minute `SweepMode::Maintenance` while single-window, `!input_waiting`, and zero page
    /// workers are in flight across active/parked pools: safely runs full `retain_global_user_messages`.
    MaintenanceFull,
    /// Non-destructive deferral while any page fetch/channel result is in flight (or multi-window /
    /// `input_waiting` / unreported window prevents destructive retention): preserves any active
    /// `Gracing` deadline without confirming eviction and marks due cleanups `Pending`.
    Defer { force_pending: bool },
    /// Single-window active 30 s sweep with `!input_waiting` and zero page workers in flight:
    /// safely runs two-sweep `USER_FILES` grace retention.
    ActiveGrace,
}

pub(super) enum UserRetainEvent {
    Sweep {
        current: Vec<u64>,
        removed_any: bool,
        eligibility: UserRetainEligibility,
        now: f64,
    },
    /// Outcome of [`retain_global_user_files_grace`] for the sweep that just ran.
    GraceDone { has_graced: bool, now: f64 },
    /// `on_tab_closed` already ran immediate `retain_global_user_messages` after dropping `dropped`.
    ExternalRetained { dropped: Vec<u64> },
    /// `on_tab_closed` deferred global user-message retention while a page worker was in flight.
    ExternalDeferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UserRetainAction {
    None,
    FullRetain,
    GraceRetain,
}

/// Steps the per-window `UserRetainState` machine and executes immediate (`FullRest`, or
/// single-window `Maintenance` with no page worker in flight) or two-sweep grace (`USER_FILES`,
/// single-window active sweep) retention. Returns `true` when `FullRetain` ran (which already
/// swept model interners once via `retain_user_messages_detached` or its empty-store fast path).
pub(super) fn run_user_retain(
    s: &mut App, current: Vec<u64>, removed_any: bool, mode: SweepMode, other_unreported: bool, input_waiting: bool,
) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { run_user_retain_impl(s, current, removed_any, mode, other_unreported, input_waiting) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::maintenance::split::run_user_retain(s, current, removed_any, mode, other_unreported, input_waiting) }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(super) fn run_user_retain_impl(
    s: &mut App, current: Vec<u64>, removed_any: bool, mode: SweepMode, other_unreported: bool, input_waiting: bool,
) -> bool {
    let now = *s.clock;
    let page_in_flight = any_page_work_in_flight_impl(s);
    let single_window_quiet = !other_unreported && !s.any_other_live_window() && !input_waiting;
    let eligibility = if mode.is_full_rest() {
        UserRetainEligibility::FullRest { safe: !other_unreported && !page_in_flight }
    } else if !single_window_quiet || page_in_flight {
        UserRetainEligibility::Defer { force_pending: mode == SweepMode::Maintenance }
    } else if mode == SweepMode::Maintenance {
        UserRetainEligibility::MaintenanceFull
    } else {
        UserRetainEligibility::ActiveGrace
    };
    let ev = UserRetainEvent::Sweep { current, removed_any, eligibility, now };
    match step_user_retain_impl(&mut s.kernel.slots.get_or_default(&super::SWEEP).user_retain, ev) {
        UserRetainAction::None => false,
        UserRetainAction::FullRetain => {
            #[cfg(target_arch = "wasm32")]
            if mode.is_hidden_rest() {
                retain_global_user_messages_now(s);
                return true;
            }
            retain_global_user_messages_impl(s);
            true
        }
        UserRetainAction::GraceRetain => {
            let ev = UserRetainEvent::GraceDone { has_graced: retain_global_user_files_grace(s), now };
            step_user_retain_impl(&mut s.kernel.slots.get_or_default(&super::SWEEP).user_retain, ev);
            false
        }
    }
}

pub(super) fn step_user_retain(state: &mut UserRetainState, event: UserRetainEvent) -> UserRetainAction {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { step_user_retain_impl(state, event) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::maintenance::split::step_user_retain(state, event) }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(super) fn step_user_retain_impl(state: &mut UserRetainState, event: UserRetainEvent) -> UserRetainAction {
    match event {
        UserRetainEvent::ExternalRetained { dropped } => {
            // `take` leaves `Unprimed` behind when nothing was seen yet (`Unprimed` or `Pending`).
            let (UserRetainState::Clean { mut seen, .. } | UserRetainState::Gracing { mut seen, .. }) = std::mem::take(state) else {
                return UserRetainAction::None;
            };
            seen.retain(|h| !dropped.contains(h));
            *state = UserRetainState::Clean { seen, quiet_sweeps: 0 };
            UserRetainAction::None
        }
        UserRetainEvent::ExternalDeferred => {
            *state = UserRetainState::Pending;
            UserRetainAction::None
        }
        UserRetainEvent::GraceDone { has_graced, now } => {
            if let UserRetainState::Clean { seen, .. } | UserRetainState::Gracing { seen, .. } = std::mem::take(state) {
                *state = if has_graced {
                    UserRetainState::Gracing { seen, since: now }
                } else {
                    UserRetainState::Clean { seen, quiet_sweeps: 0 }
                };
            }
            UserRetainAction::None
        }
        UserRetainEvent::Sweep { mut current, removed_any, eligibility, now } => {
            current.sort_unstable();
            current.dedup();
            let prev = std::mem::take(state);
            match eligibility {
                UserRetainEligibility::FullRest { safe } => {
                    return retain_due(state, current, safe, UserRetainAction::FullRetain);
                }
                UserRetainEligibility::MaintenanceFull => {
                    return retain_due(state, current, true, UserRetainAction::FullRetain);
                }
                UserRetainEligibility::Defer { force_pending } => {
                    *state = match prev {
                        UserRetainState::Gracing { since, .. } => {
                            UserRetainState::Gracing { seen: current, since }
                        }
                        UserRetainState::Unprimed | UserRetainState::Pending => {
                            UserRetainState::Pending
                        }
                        UserRetainState::Clean { seen, quiet_sweeps } => {
                            let dropped =
                                removed_any || seen.iter().any(|h| current.binary_search(h).is_err());
                            let elapsed = quiet_sweeps.saturating_add(1);
                            if force_pending || dropped || elapsed >= PERIODIC_USER_RETAIN_SWEEPS {
                                UserRetainState::Pending
                            } else {
                                UserRetainState::Clean { seen: current, quiet_sweeps: elapsed }
                            }
                        }
                    };
                    return UserRetainAction::None;
                }
                UserRetainEligibility::ActiveGrace => {}
            }
            match prev {
                UserRetainState::Gracing { since, .. } if now - since >= GRACE_MIN_SECS - 1e-6 => {
                    retain_due(state, current, true, UserRetainAction::GraceRetain)
                }
                UserRetainState::Gracing { since, .. } => {
                    *state = UserRetainState::Gracing { seen: current, since };
                    UserRetainAction::None
                }
                UserRetainState::Unprimed | UserRetainState::Pending => {
                    retain_due(state, current, true, UserRetainAction::GraceRetain)
                }
                UserRetainState::Clean { seen, quiet_sweeps } => {
                    let dropped = removed_any || seen.iter().any(|h| current.binary_search(h).is_err());
                    let elapsed = quiet_sweeps.saturating_add(1);
                    if dropped || elapsed >= PERIODIC_USER_RETAIN_SWEEPS {
                        return retain_due(state, current, true, UserRetainAction::GraceRetain);
                    }
                    *state = UserRetainState::Clean { seen: current, quiet_sweeps: elapsed };
                    UserRetainAction::None
                }
            }
        }
    }
}

/// A retention that came due: `action` now against `seen` when `safe`, else `Pending` until it is.
fn retain_due(state: &mut UserRetainState, seen: Vec<u64>, safe: bool, action: UserRetainAction) -> UserRetainAction {
    if !safe {
        *state = UserRetainState::Pending;
        return UserRetainAction::None;
    }
    *state = UserRetainState::Clean { seen, quiet_sweeps: 0 };
    action
}
