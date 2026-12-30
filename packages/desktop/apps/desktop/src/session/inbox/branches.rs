//! Per-directory Git branch lookups for Inbox, Home, and draft pickers (`InboxBranchEntry`).
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::hash_map::Entry;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opencode_kit::servers::ServerKey;
use rune::{Tx, WakeKey};
use rustc_hash::FxHashMap;

use crate::Source;

const BRANCH_BATCH: usize = 4;
/// Cap on `.git` pointer and `HEAD` reads so a malformed file never allocates unboundedly.
#[cfg(not(target_arch = "wasm32"))]
const GIT_FILE_MAX_BYTES: u64 = 4096;
pub(super) const BRANCH_RETRY_DELAY: f64 = 1.0;
pub(super) const BRANCH_RETRY_MAX_DELAY: f64 = 4.0;
/// Retries after the first failed lookup before the folder rests as failed until a reconnect.
pub(super) const BRANCH_RETRY_LIMIT: u32 = 2;
/// `CHECKOUT_PLACEHOLDER_DELAY_MS` (`new-session/workspace/checkout-machine.ts:2`): wait 250 ms
/// before showing the skeleton pill so fast `/api/vcs` loads paint the branch name directly.
const CHECKOUT_PLACEHOLDER_DELAY: f64 = 0.25;
/// Unique even ASCII `WakeKey` (`b"inbx_brp"`, LSB `0`) for branch placeholder and retry timers.
const INBOX_BRANCH_WAKE_KEY: WakeKey = WakeKey::new(0x696e_6278_5f62_7270);
/// Per-window deadline currently armed under `INBOX_BRANCH_WAKE_KEY`, stored in a lazy untracked
/// kernel slot so switching between per-server `Branches` halves never loses or skips a wake.
static INBOX_BRANCH_ARMED: opencode_kernel::Slot<Option<f64>> = opencode_kernel::Slot::new_untracked_mut();

type BranchKey = (ServerKey, Box<str>);

/// Keyed by `(ServerKey, same_directory_key(dir))` (`inbox-branch-machine.ts:14-17`) so two servers
/// sharing a path (e.g. `/workspace`) stay isolated and Windows drive/UNC paths compare
/// case-insensitively (`packages/util/src/path.ts:60-72`).
fn branch_key(server: &ServerKey, dir: &str) -> BranchKey {
    (server.clone(), opencode_servers::home::same_directory_key(dir).into_boxed_str())
}

/// Checked-out Git HEAD state for a folder: named branch, detached HEAD, or not a git checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
enum GitHead {
    None,
    Branch(String),
    Detached,
}

impl GitHead {
    fn from_vcs(branch: Option<String>, detached: bool) -> Self {
        match branch.filter(|b| !b.is_empty()) {
            Some(b) => Self::Branch(b),
            None if detached => Self::Detached,
            None => Self::None,
        }
    }
}

/// Reads the checked-out Git HEAD of a local folder directly from `.git/HEAD` (or a worktree's
/// `gitdir:` target) without calling `/api/vcs` or booting a server project location. Matches
/// official's `git symbolic-ref --quiet --short HEAD` (`packages/core/src/plugin/vcs/git.ts`):
/// returns `Branch(name)` for `ref: refs/heads/<branch>`, `Detached` for a git detached HEAD,
/// and `None` for non-git folders.
#[cfg(not(target_arch = "wasm32"))]
fn read_local_git_head(dir: &Path) -> GitHead {
    let Some(head) = find_git_head(dir) else { return GitHead::None };
    let Some(content) = read_bounded(&head) else { return GitHead::None };
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return GitHead::None;
    }
    if let Some(target) = trimmed.strip_prefix("ref:") {
        if let Some(branch) = target.trim().strip_prefix("refs/heads/").map(str::trim).filter(|b| !b.is_empty()) {
            return GitHead::Branch(branch.to_owned());
        }
        return GitHead::Detached;
    }
    GitHead::Detached
}

#[cfg(not(target_arch = "wasm32"))]
fn find_git_head(dir: &Path) -> Option<PathBuf> {
    for ancestor in dir.ancestors() {
        let dot_git = ancestor.join(".git");
        let Ok(meta) = std::fs::metadata(&dot_git) else {
            continue;
        };
        if meta.is_dir() {
            return Some(dot_git.join("HEAD"));
        }
        if meta.is_file() {
            let text = read_bounded(&dot_git)?;
            let raw = text.lines().find_map(|line| line.trim().strip_prefix("gitdir:"))?.trim();
            if raw.is_empty() {
                return None;
            }
            let gitdir = Path::new(raw);
            let resolved = if gitdir.is_absolute() { gitdir.to_path_buf() } else { ancestor.join(gitdir) };
            return Some(resolved.join("HEAD"));
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn read_bounded(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    file.take(GIT_FILE_MAX_BYTES).read_to_string(&mut buf).ok()?;
    Some(buf)
}

/// One folder's git branch load (`InboxBranchEntry`).
#[derive(Clone, Debug, PartialEq)]
enum Branch {
    /// A row displays this folder, but nobody has selected it. Listen for server events only
    /// (remote servers) or await a passive local `.git/HEAD` read (local servers).
    Observed,
    /// Passive local `.git/HEAD` read in flight (never boots a server location or shows a skeleton).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    LocalReading,
    Queued { failures: u32, since: Option<f64>, skeleton: bool },
    Loading { failures: u32, since: f64, skeleton: bool },
    Retrying { failures: u32, due: f64, since: f64, skeleton: bool, dir: String },
    Ok(GitHead),
    Failed,
}

impl Branch {
    fn is_in_flight(&self) -> bool {
        matches!(self, Self::LocalReading | Self::Queued { .. } | Self::Loading { .. } | Self::Retrying { .. })
    }

    fn has_timer(&self) -> bool { matches!(self, Self::Queued { .. } | Self::Loading { .. } | Self::Retrying { .. }) }
}

fn adjust_timer_count(count: &mut usize, was_timer: bool, is_timer: bool) {
    match (was_timer, is_timer) { (false, true) => *count += 1, (true, false) => *count -= 1, _ => {} }
}

fn replace_branch(count: &mut usize, slot: &mut Branch, next: Branch) {
    adjust_timer_count(count, slot.has_timer(), next.has_timer());
    *slot = next;
}

type BranchResult = (ServerKey, String, Result<GitHead, ()>);

fn has_slack(len: usize, cap: usize) -> bool {
    (len == 0 && cap > 0) || cap > len.max(16).saturating_mul(2)
}

fn shrink_vec<T>(v: &mut Vec<T>) -> bool {
    if v.is_empty() {
        if v.capacity() > 0 { v.shrink_to_fit(); return true; }
        return false;
    }
    if v.capacity() > v.len().max(16).saturating_mul(2) {
        let len = v.len();
        v.shrink_to(len);
        return true;
    }
    false
}

fn shrink_map<K: Eq + std::hash::Hash, V>(m: &mut FxHashMap<K, V>) -> bool {
    if m.is_empty() {
        if m.capacity() > 0 { m.shrink_to_fit(); return true; }
        return false;
    }
    if m.capacity() > m.len().max(16).saturating_mul(2) {
        let len = m.len();
        m.shrink_to(len);
        return true;
    }
    false
}

thread_local! {
    static NEXT_BRANCHES_ID: Cell<u64> = const { Cell::new(1) };
}

fn next_branches_id() -> u64 {
    NEXT_BRANCHES_ID.with(|next| {
        let id = next.get();
        next.set(id.wrapping_add(1));
        id
    })
}

/// The rows' branches by `(server, folder)`: passive local Inbox/Home rows read `.git/HEAD`
/// off-thread without booting server project locations (preserving Home project recency order),
/// explicit draft/picker choices load from `/api/vcs`, and `vcs.branch.updated` keeps all rows live.
pub struct Branches {
    id: u64,
    version: u64,
    /// Nested by `ServerKey` so lookups borrow `&str` without cloning or normalizing-allocating.
    /// Empty inner maps are always removed so `by_dir.is_empty()` and `contains_key` stay exact.
    by_dir: FxHashMap<ServerKey, FxHashMap<Box<str>, Branch>>,
    /// Exact count of `Queued | Loading | Retrying` entries in `by_dir`.
    in_flight_timers: usize,
    queue: Vec<(BranchKey, String)>,
    local_observed: Vec<(BranchKey, String)>,
    landed: Arc<Mutex<Vec<BranchResult>>>,
    /// Set `true` (`Release`) and cleared `false` (`Relaxed`) only while holding `landed`'s mutex,
    /// letting quiet polls skip locking via an `Acquire` load. The paired `rune::Waker` uses
    /// `fetch_add(1, Release)` (`tick.rs`) and `WakeGate` `swap(_, AcqRel)` RMWs (no plain stores).
    has_landed: Arc<AtomicBool>,
}

impl Default for Branches {
    fn default() -> Self {
        Self {
            id: next_branches_id(),
            version: 0,
            by_dir: FxHashMap::default(),
            in_flight_timers: 0,
            queue: Vec::new(),
            local_observed: Vec::new(),
            landed: Arc::default(),
            has_landed: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[cfg(feature = "perf-monitor")]
fn branch_server_key_bytes(k: &ServerKey, seen: &mut std::collections::HashSet<usize>) -> usize {
    if seen.insert(Arc::as_ptr(&k.0).cast::<()>().addr()) { k.0.len() } else { 0 }
}

impl Branches {
    /// Monotonic `(instance_id, version)` bumped whenever a resolved `Branch::Ok(_)` entry changes.
    pub(crate) fn version(&self) -> (u64, u64) {
        (self.id, self.version)
    }

    /// Approximate heap bytes retained by branch lookup tables, pending queues, and landed results.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        let mut total = self
            .by_dir
            .capacity()
            .saturating_mul(size_of::<ServerKey>() + size_of::<FxHashMap<Box<str>, Branch>>() + 1);
        for (srv, dirs) in &self.by_dir {
            total = total
                .saturating_add(branch_server_key_bytes(srv, seen_bytes))
                .saturating_add(dirs.capacity().saturating_mul(size_of::<Box<str>>() + size_of::<Branch>() + 1));
            for (dir, branch) in dirs {
                total = total.saturating_add(dir.len()).saturating_add(match branch {
                    Branch::Ok(GitHead::Branch(b)) => b.capacity(),
                    Branch::Retrying { dir, .. } => dir.capacity(),
                    _ => 0,
                });
            }
        }
        for q in [&self.queue, &self.local_observed] {
            total = total.saturating_add(q.capacity().saturating_mul(size_of::<(BranchKey, String)>()));
            for ((srv, norm), raw) in q {
                total = total
                    .saturating_add(branch_server_key_bytes(srv, seen_bytes))
                    .saturating_add(norm.len())
                    .saturating_add(raw.capacity());
            }
        }
        if let Ok(landed) = self.landed.try_lock() {
            total = total.saturating_add(landed.capacity().saturating_mul(size_of::<BranchResult>()));
            for (srv, dir, res) in landed.iter() {
                total = total
                    .saturating_add(branch_server_key_bytes(srv, seen_bytes))
                    .saturating_add(dir.capacity())
                    .saturating_add(match res {
                        Ok(GitHead::Branch(b)) => b.capacity(),
                        _ => 0,
                    });
            }
        }
        total
    }

    fn entry_ref(&self, server: &ServerKey, dir: &str) -> Option<&Branch> {
        self.by_dir.get(server)?.get(opencode_servers::home::same_directory_cow(dir).as_ref())
    }

    fn contains_key(&self, k: &BranchKey) -> bool {
        self.by_dir.get(&k.0).is_some_and(|dirs| dirs.contains_key(k.1.as_ref()))
    }

    fn set_entry(&mut self, server: ServerKey, norm: Box<str>, next: Branch) {
        let next_timer = next.has_timer();
        let prev = self.by_dir.entry(server).or_default().insert(norm, next);
        adjust_timer_count(&mut self.in_flight_timers, prev.as_ref().is_some_and(Branch::has_timer), next_timer);
    }

    pub fn get(&self, server: &ServerKey, dir: &str) -> Option<&str> {
        match self.entry_ref(server, dir) {
            Some(Branch::Ok(GitHead::Branch(b))) => Some(b.as_str()),
            _ => None,
        }
    }

    /// Whether `dir` on `server` is a Git checkout with a detached HEAD (`opencode#69404`).
    pub fn is_detached(&self, server: &ServerKey, dir: &str) -> bool {
        matches!(self.entry_ref(server, dir), Some(Branch::Ok(GitHead::Detached)))
    }

    /// Whether `dir`'s branch lookup on `server` has settled (`Ok` or `Failed`), rather than loading.
    pub fn settled(&self, server: &ServerKey, dir: &str) -> bool {
        matches!(self.entry_ref(server, dir), Some(Branch::Ok(_) | Branch::Failed))
    }

    /// Whether an in-flight lookup for `dir` on `server` has waited past `CHECKOUT_PLACEHOLDER_DELAY`.
    pub fn skeleton(&self, server: &ServerKey, dir: &str) -> bool {
        matches!(
            self.entry_ref(server, dir),
            Some(Branch::Queued { skeleton: true, .. } | Branch::Loading { skeleton: true, .. } | Branch::Retrying { skeleton: true, .. })
        )
    }

    /// Read-only check matching [`Self::observe`]: `true` when `dir` is non-empty and not yet tracked.
    pub(super) fn needs_observe(&self, server: &ServerKey, dir: &str) -> bool {
        !dir.is_empty() && self.entry_ref(server, dir).is_none()
    }

    /// Read-only check matching [`Self::enqueue_draft`]: `true` when `dir` would be queued.
    pub(super) fn needs_draft(&self, server: &ServerKey, dir: Option<&str>) -> bool {
        let Some(dir) = dir.filter(|d| !d.is_empty()) else { return false };
        matches!(self.entry_ref(server, dir), None | Some(Branch::Observed | Branch::LocalReading))
    }

    /// Read-only check matching [`Self::poll`]: `true` when calling `poll` would mutate nothing,
    /// arm no timer, spawn no worker, and return `false`.
    pub(crate) fn is_quiet(&self, server_key: &ServerKey, s: &Source, now: f64) -> bool {
        self.is_work_quiet(server_key, s, now) && (!now.is_finite() || self.earliest_due().is_none())
    }

    /// `true` when [`Self::poll`] would mutate no branch state and spawn no worker (window-scoped
    /// wake arming is reconciled separately via [`sync_wake`]).
    pub(super) fn is_work_quiet(&self, server_key: &ServerKey, s: &Source, now: f64) -> bool {
        if self.has_landed.load(Ordering::Acquire) {
            return false;
        }
        if self.in_flight_timers > 0 {
            for dirs in self.by_dir.values() {
                for b in dirs.values() {
                    match b {
                        Branch::Queued { since: None, .. } => return false,
                        Branch::Queued { since: Some(t), skeleton: false, .. }
                        | Branch::Loading { since: t, skeleton: false, .. }
                            if now - *t >= CHECKOUT_PLACEHOLDER_DELAY => return false,
                        Branch::Retrying { due, since, skeleton, .. }
                            if (!*skeleton && now - *since >= CHECKOUT_PLACEHOLDER_DELAY)
                                || *due <= now + 1e-9 => return false,
                        _ => {}
                    }
                }
            }
        }
        if !matches!(s, Source::Live { .. }) {
            return self.queue.is_empty() && self.local_observed.is_empty();
        }
        if self.local_observed.iter().any(|((srv, _), _)| srv == server_key) {
            return false;
        }
        !(self.loading() < BRANCH_BATCH && self.queue.iter().any(|((srv, _), _)| srv == server_key))
    }

    /// Merely showing a row must not boot its server location: booting advances project recency.
    /// On a local server, [`poll`] resolves observed folders directly from `.git/HEAD` off-thread
    /// so Inbox and Home show the same branch mark as official without touching `/api/vcs`.
    pub(super) fn observe(&mut self, server: &ServerKey, dirs: impl IntoIterator<Item = String>) {
        for dir in dirs {
            if dir.is_empty() {
                continue;
            }
            let norm = match opencode_servers::home::same_directory_cow(&dir) {
                norm if self.by_dir.get(server).is_some_and(|m| m.contains_key(norm.as_ref())) => continue,
                Cow::Borrowed(s) => Box::<str>::from(s),
                Cow::Owned(s) => s.into_boxed_str(),
            };
            self.set_entry(server.clone(), norm.clone(), Branch::Observed);
            #[cfg(not(target_arch = "wasm32"))]
            self.local_observed.push(((server.clone(), norm), dir));
        }
    }

    fn enqueue_one(&mut self, server: &ServerKey, dir: String, retry_failed: bool) {
        if dir.is_empty() {
            return;
        }
        let k = branch_key(server, &dir);
        let queued = Branch::Queued { failures: 0, since: None, skeleton: false };
        match self.by_dir.entry(k.0.clone()).or_default().entry(k.1.clone()) {
            Entry::Vacant(v) => {
                v.insert(queued);
                self.in_flight_timers += 1;
                self.queue.push((k, dir));
            }
            Entry::Occupied(mut e)
                if matches!(e.get(), Branch::Observed | Branch::LocalReading)
                    || (retry_failed && *e.get() == Branch::Failed) =>
            {
                replace_branch(&mut self.in_flight_timers, e.get_mut(), queued);
                self.queue.push((k, dir));
            }
            Entry::Occupied(_) => {}
        }
    }

    /// Queues a branch lookup once for an explicit draft on screen (`Route::Draft(_)`), without
    /// retrying `Failed` on every poll.
    pub(super) fn enqueue_draft(&mut self, server: &ServerKey, dir: Option<String>) {
        if let Some(dir) = dir { self.enqueue_one(server, dir, false); }
    }

    /// A deliberate operation (choosing a draft folder or entering its picker) needs its branch.
    pub(crate) fn enqueue(&mut self, server: &ServerKey, dirs: impl IntoIterator<Item = String>) {
        for dir in dirs { self.enqueue_one(server, dir, true); }
    }

    /// A folder's branch changed on `server` (`packages/client/src/solid/data.ts:1478-1481`):
    /// store unconditionally scoped by `server` so events received before a draft opens are never dropped.
    pub fn updated_vcs(&mut self, server: &ServerKey, dir: &str, branch: Option<String>, detached: bool) {
        if !dir.is_empty() {
            let (srv, norm) = branch_key(server, dir);
            let next = Branch::Ok(GitHead::from_vcs(branch, detached));
            match self.by_dir.entry(srv).or_default().entry(norm) {
                Entry::Occupied(mut e) => {
                    if *e.get() != next {
                        replace_branch(&mut self.in_flight_timers, e.get_mut(), next);
                        self.version = self.version.wrapping_add(1);
                    }
                }
                Entry::Vacant(v) => {
                    v.insert(next);
                    self.version = self.version.wrapping_add(1);
                }
            }
        }
    }

    /// A reconnect isn't a visit. Do not re-open locations for failed decoration reads.
    pub fn reconnected(&mut self, server: &ServerKey) {
        if let Some(dirs) = self.by_dir.get_mut(server) {
            for b in dirs.values_mut().filter(|b| **b == Branch::Failed) { *b = Branch::Observed; }
        }
    }

    pub(crate) fn has_server(&self, server: &ServerKey) -> bool {
        self.by_dir.contains_key(server)
            || self.queue.iter().any(|((srv, _), _)| srv == server)
            || self.local_observed.iter().any(|((srv, _), _)| srv == server)
            || self.landed.try_lock().is_ok_and(|l| l.iter().any(|(srv, _, _)| srv == server))
    }

    /// Drops every cached/queued branch entry belonging to removed server `server`.
    pub(crate) fn forget_server(&mut self, server: &ServerKey) {
        let mut dropped_ok = false;
        if let Some(dirs) = self.by_dir.remove(server) {
            for b in dirs.into_values() {
                if matches!(b, Branch::Ok(_)) { dropped_ok = true; }
                if b.has_timer() { self.in_flight_timers -= 1; }
            }
        }
        self.queue.retain(|((srv, _), _)| srv != server);
        self.local_observed.retain(|((srv, _), _)| srv != server);
        {
            let mut landed = self.landed.lock().unwrap_or_else(|e| e.into_inner());
            landed.retain(|(srv, _, _)| srv != server);
            if landed.is_empty() { self.has_landed.store(false, Ordering::Relaxed); }
            let _ = shrink_vec(&mut *landed);
        }
        let _ = shrink_map(&mut self.by_dir);
        let _ = shrink_vec(&mut self.queue);
        let _ = shrink_vec(&mut self.local_observed);
        if dropped_ok { self.version = self.version.wrapping_add(1); }
    }

    /// Untracked pre-check whether maintenance pruning would drop dead server/directory entries or slack.
    pub(crate) fn has_prunable(
        &self,
        keep_server: &dyn Fn(&ServerKey) -> bool,
        keep_dir: &dyn Fn(&ServerKey, &str) -> bool,
    ) -> bool {
        has_slack(self.by_dir.len(), self.by_dir.capacity())
            || has_slack(self.queue.len(), self.queue.capacity())
            || has_slack(self.local_observed.len(), self.local_observed.capacity())
            || self.by_dir.iter().any(|(srv, dirs)| {
                !keep_server(srv)
                    || has_slack(dirs.len(), dirs.capacity())
                    || dirs.iter().any(|(norm, b)| !b.is_in_flight() && !keep_dir(srv, norm))
            })
            || self.queue.iter().any(|(k, _)| !keep_server(&k.0) || !self.contains_key(k))
            || self.local_observed.iter().any(|(k, _)| !keep_server(&k.0) || !self.contains_key(k))
            || self.landed.try_lock().is_ok_and(|l| has_slack(l.len(), l.capacity()) || l.iter().any(|(srv, _, _)| !keep_server(srv)))
    }

    /// Prunes settled branch entries for removed servers and inactive directories while retaining
    /// all live/visible/in-flight lookups, then shrinks oversized buffers.
    pub(crate) fn prune_maintenance(
        &mut self,
        keep_server: &dyn Fn(&ServerKey) -> bool,
        keep_dir: &dyn Fn(&ServerKey, &str) -> bool,
    ) -> bool {
        let before = self.queue.len() + self.local_observed.len();
        let mut dropped_any = false;
        let mut dropped_ok = false;
        let mut shrunk = false;
        let timers = &mut self.in_flight_timers;
        self.by_dir.retain(|srv, dirs| {
            if !keep_server(srv) {
                for b in dirs.values() {
                    if matches!(b, Branch::Ok(_)) { dropped_ok = true; }
                    if b.has_timer() { *timers -= 1; }
                }
                dropped_any = true;
                return false;
            }
            let prev = dirs.len();
            dirs.retain(|norm, b| {
                let keep = b.is_in_flight() || keep_dir(srv, norm);
                if !keep {
                    if matches!(b, Branch::Ok(_)) { dropped_ok = true; }
                    if b.has_timer() { *timers -= 1; }
                }
                keep
            });
            if dirs.len() != prev { dropped_any = true; }
            if dirs.is_empty() { return false; }
            shrunk |= shrink_map(dirs);
            true
        });
        let by_dir = &self.by_dir;
        self.queue.retain(|(k, _)| keep_server(&k.0) && by_dir.get(&k.0).is_some_and(|m| m.contains_key(k.1.as_ref())));
        self.local_observed.retain(|(k, _)| keep_server(&k.0) && by_dir.get(&k.0).is_some_and(|m| m.contains_key(k.1.as_ref())));
        let landed_changed = {
            let mut landed = self.landed.lock().unwrap_or_else(|e| e.into_inner());
            let prev = landed.len();
            landed.retain(|(srv, _, _)| keep_server(srv));
            if landed.is_empty() { self.has_landed.store(false, Ordering::Relaxed); }
            (landed.len() != prev) | shrink_vec(&mut *landed)
        };
        shrunk |= shrink_map(&mut self.by_dir) | shrink_vec(&mut self.queue) | shrink_vec(&mut self.local_observed);
        if dropped_ok { self.version = self.version.wrapping_add(1); }
        dropped_any || (self.queue.len() + self.local_observed.len() != before) || landed_changed || shrunk
    }

    fn loading(&self) -> usize {
        if self.in_flight_timers == 0 { return 0; }
        self.by_dir.values().map(|dirs| dirs.values().filter(|b| matches!(b, Branch::Loading { .. })).count()).sum()
    }

    pub(super) fn earliest_due(&self) -> Option<f64> {
        if self.in_flight_timers == 0 { return None; }
        let mut next = None::<f64>;
        let mut note = |due: f64| if due.is_finite() { next = Some(next.map_or(due, |prev| prev.min(due))); };
        for dirs in self.by_dir.values() {
            for b in dirs.values() {
                match b {
                    Branch::Queued { since: Some(t), skeleton: false, .. }
                    | Branch::Loading { since: t, skeleton: false, .. } => note(*t + CHECKOUT_PLACEHOLDER_DELAY),
                    Branch::Retrying { due, since, skeleton, .. } => {
                        if !*skeleton { note(*since + CHECKOUT_PLACEHOLDER_DELAY); }
                        note(*due);
                    }
                    _ => {}
                }
            }
        }
        next
    }

    /// Takes in finished loads, starts due retries and fills the free slots. True on a change.
    pub(super) fn poll(&mut self, server_key: &ServerKey, s: &Source, waker: Option<&rune::Waker>, now: f64) -> bool {
        let landed = if self.has_landed.load(Ordering::Acquire) {
            let mut guard = self.landed.lock().unwrap_or_else(|e| e.into_inner());
            self.has_landed.store(false, Ordering::Relaxed);
            std::mem::take(&mut *guard)
        } else {
            Vec::new()
        };
        let mut changed = !landed.is_empty();
        for (srv, dir, result) in landed {
            let slot = self
                .by_dir
                .get_mut(&srv)
                .and_then(|dirs| dirs.get_mut(opencode_servers::home::same_directory_cow(&dir).as_ref()));
            if let Some(slot) = slot {
                match *slot {
                    Branch::LocalReading => {
                        if let Ok(branch) = result {
                            replace_branch(&mut self.in_flight_timers, slot, Branch::Ok(branch));
                            self.version = self.version.wrapping_add(1);
                        }
                    }
                    Branch::Loading { failures, since, skeleton } => {
                        let next = match result {
                            Ok(branch) => {
                                self.version = self.version.wrapping_add(1);
                                Branch::Ok(branch)
                            }
                            Err(()) if failures >= BRANCH_RETRY_LIMIT => Branch::Failed,
                            Err(()) => {
                                let delay =
                                    (BRANCH_RETRY_DELAY * f64::from(1u32 << failures)).min(BRANCH_RETRY_MAX_DELAY);
                                Branch::Retrying { failures: failures + 1, due: now + delay, since, skeleton, dir }
                            }
                        };
                        replace_branch(&mut self.in_flight_timers, slot, next);
                    }
                    _ => {}
                }
            }
        }
        if self.in_flight_timers > 0 {
            for (srv, dirs) in &mut self.by_dir {
                for (norm, b) in dirs {
                    match b {
                        Branch::Queued { since, skeleton, .. } => {
                            let t = *since.get_or_insert(now);
                            if !*skeleton && now - t >= CHECKOUT_PLACEHOLDER_DELAY { (*skeleton, changed) = (true, true); }
                        }
                        Branch::Loading { since, skeleton, .. } if !*skeleton && now - *since >= CHECKOUT_PLACEHOLDER_DELAY => {
                            (*skeleton, changed) = (true, true);
                        }
                        Branch::Retrying { failures, due, since, skeleton, dir } => {
                            if !*skeleton && now - *since >= CHECKOUT_PLACEHOLDER_DELAY { (*skeleton, changed) = (true, true); }
                            if *due <= now + 1e-9 {
                                let raw = dir.clone();
                                *b = Branch::Queued { failures: *failures, since: Some(*since), skeleton: *skeleton };
                                self.queue.push(((srv.clone(), norm.clone()), raw));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let Source::Live { server, .. } = s else {
            // A fixture has no git: its rows show none.
            let (by_dir, timers) = (&mut self.by_dir, &mut self.in_flight_timers);
            for ((srv, norm), _) in self.queue.drain(..) {
                let prev = by_dir.entry(srv).or_default().insert(norm, Branch::Ok(GitHead::None));
                adjust_timer_count(timers, prev.as_ref().is_some_and(Branch::has_timer), false);
                self.version = self.version.wrapping_add(1);
                changed = true;
            }
            self.local_observed.clear();
            return changed;
        };
        // Passive Inbox/Home rows on a local server read `.git/HEAD` directly off-thread,
        // avoiding `/api/vcs` so server project locations are never booted passively.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut local_batch: Vec<(ServerKey, String)> = Vec::new();
            let mut i = 0;
            while i < self.local_observed.len() {
                if self.local_observed[i].0.0 != *server_key {
                    i += 1;
                    continue;
                }
                let (k, dir) = self.local_observed.remove(i);
                if server.is_local()
                    && let Some(slot) = self.by_dir.get_mut(&k.0).and_then(|m| m.get_mut(k.1.as_ref()))
                    && *slot == Branch::Observed
                {
                    *slot = Branch::LocalReading;
                    local_batch.push((server_key.clone(), dir));
                }
            }
            if !local_batch.is_empty() {
                let keys: Vec<BranchKey> = local_batch.iter().map(|(srv, dir)| branch_key(srv, dir)).collect();
                let (landed, has_landed, wake) =
                    (Arc::clone(&self.landed), Arc::clone(&self.has_landed), waker.cloned());
                let spawned = rune::task::spawn("inbox-local-branch", move || {
                    let results: Vec<BranchResult> = local_batch
                        .into_iter()
                        .map(|(srv, dir)| {
                            let branch = read_local_git_head(Path::new(&dir));
                            (srv, dir, Ok(branch))
                        })
                        .collect();
                    {
                        let mut guard = landed.lock().unwrap_or_else(|e| e.into_inner());
                        guard.extend(results);
                        has_landed.store(true, Ordering::Release);
                    }
                    if let Some(w) = wake {
                        w();
                    }
                });
                if spawned.is_err() {
                    for k in keys {
                        if let Some(slot) = self.by_dir.get_mut(&k.0).and_then(|m| m.get_mut(k.1.as_ref()))
                            && *slot == Branch::LocalReading
                        {
                            *slot = Branch::Observed;
                        }
                    }
                }
            }
        }
        while self.loading() < BRANCH_BATCH {
            let Some(pos) = self.queue.iter().position(|((srv, _), _)| srv == server_key) else { break };
            let (k, dir) = self.queue.remove(pos);
            let Some(slot) = self.by_dir.get_mut(&k.0).and_then(|m| m.get_mut(k.1.as_ref())) else { continue };
            let Branch::Queued { failures, since, skeleton } = *slot else { continue };
            let since = since.unwrap_or(now);
            let skeleton = skeleton || now - since >= CHECKOUT_PLACEHOLDER_DELAY;
            *slot = Branch::Loading { failures, since, skeleton };
            let (server, landed, has_landed, wake) =
                (server.clone(), Arc::clone(&self.landed), Arc::clone(&self.has_landed), waker.cloned());
            let (srv_spawn, dir_spawn) = (server_key.clone(), dir.clone());
            let spawned = opencode_kit::async_task::spawn_async_background("inbox-branch", async move {
                let path = format!("/api/vcs?location%5Bdirectory%5D={}", crate::switcher::encode(&dir_spawn));
                // Non-git folders answer HTTP 200 with `{ branch: {} }` and no provider: settle
                // immediately as `Ok(None)` instead of retrying 3× (and 3× again on reconnect).
                // If a newly created git worktree's VCS provider loads later, `vcs.branch.updated`
                // SSE populates it via `Branches::updated` (`packages/client/src/solid/data.ts:1475-1478`).
                let result = server
                    .get_json_within_with(
                        &path,
                        opencode_kit::project::VCS_TIMEOUT,
                        opencode_kit::project::parse_vcs_bytes,
                    )
                    .await
                    .map_err(|_| ())
                    .map(|(branch, detached)| {
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            match GitHead::from_vcs(branch, detached) {
                                // A cold server can answer before the VCS plugin registers. Use the
                                // same off-thread HEAD read as local Home rows until the SSE update.
                                GitHead::None if server.is_local() => read_local_git_head(Path::new(&dir_spawn)),
                                head => head,
                            }
                        }
                        #[cfg(target_arch = "wasm32")]
                        {
                            GitHead::from_vcs(branch, detached)
                        }
                    });
                {
                    let mut guard = landed.lock().unwrap_or_else(|e| e.into_inner());
                    guard.push((srv_spawn, dir_spawn, result));
                    has_landed.store(true, Ordering::Release);
                }
                if let Some(w) = wake {
                    w();
                }
            });
            if spawned.is_err() {
                self.set_entry(k.0, k.1, Branch::Failed);
                break;
            }
        }
        changed
    }
}

/// Reconciles this window's keyed branch wake against the active `Branches`' earliest finite
/// deadline (or cancels it when `due` is `None` or `now` is non-finite).
pub(super) fn sync_wake(slots: &mut opencode_kernel::StateSlots, due: Option<f64>, now: f64, tx: &mut Tx) {
    if now.is_finite() && let Some(at) = due.filter(|d| d.is_finite()) {
        let clock = tx.clock();
        if slots
            .try_untracked(&INBOX_BRANCH_ARMED)
            .copied()
            .flatten()
            .is_some_and(|prev| prev > clock && prev > now + 1e-9 && prev.to_bits() == at.to_bits())
        {
            return;
        }
        *slots.get_or_default_mut_untracked(&INBOX_BRANCH_ARMED) = Some(at);
        tx.wake_at_key(INBOX_BRANCH_WAKE_KEY, at);
        return;
    }
    if slots.try_get_mut_untracked(&INBOX_BRANCH_ARMED).and_then(Option::take).is_some() {
        tx.cancel_wake(INBOX_BRANCH_WAKE_KEY);
    }
}
