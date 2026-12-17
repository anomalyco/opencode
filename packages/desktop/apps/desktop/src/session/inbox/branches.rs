//! Per-directory Git branch lookups for Inbox, Home, and draft pickers (`InboxBranchEntry`).
mod coordinated;

use std::cell::Cell;
use std::collections::hash_map::Entry;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::Source;
use coordinated::CoordinatedRequest;

const BRANCH_BATCH: usize = 4;
/// Cap on `.git` pointer and `HEAD` reads so a malformed file never allocates unboundedly.
const GIT_FILE_MAX_BYTES: u64 = 4096;
pub(super) const BRANCH_RETRY_DELAY: f64 = 1.0;
pub(super) const BRANCH_RETRY_MAX_DELAY: f64 = 4.0;
/// Retries after the first failed lookup before the folder rests as failed until a reconnect.
pub(super) const BRANCH_RETRY_LIMIT: u32 = 2;
/// `CHECKOUT_PLACEHOLDER_DELAY_MS` (`new-session/workspace/checkout-machine.ts:2`): wait 250 ms
/// before showing the skeleton pill so fast `/api/vcs` loads paint the branch name directly.
const CHECKOUT_PLACEHOLDER_DELAY: f64 = 0.25;

type BranchKey = (ServerKey, String);

/// Keyed by `(ServerKey, same_directory_key(dir))` (`inbox-branch-machine.ts:14-17`) so two servers
/// sharing a path (e.g. `/workspace`) stay isolated and Windows drive/UNC paths compare
/// case-insensitively (`packages/util/src/path.ts:60-72`).
fn branch_key(server: &ServerKey, dir: &str) -> BranchKey {
    (server.clone(), opencode_servers::home::same_directory_key(dir))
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

/// The rows' branches by `(server, folder)`: passive local Inbox/Home rows read `.git/HEAD`
/// off-thread without booting server project locations (preserving Home project recency order),
/// explicit draft/picker choices load from `/api/vcs`, and `vcs.branch.updated` keeps all rows live.
/// Explicit timer-arming state for branch placeholder/retry deadlines so each deadline is armed once.
#[derive(Clone, Copy, Default, PartialEq)]
enum BranchWake {
    #[default]
    Idle,
    Armed(f64),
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

pub struct Branches {
    id: u64,
    version: u64,
    by_dir: FxHashMap<BranchKey, Branch>,
    queue: Vec<(BranchKey, String)>,
    local_observed: Vec<(BranchKey, String)>,
    landed: Arc<Mutex<Vec<BranchResult>>>,
    /// Owner-server requests queued from the read-only navigation poll through `&`. Poll drains
    /// them into `by_dir`/`queue` with the owning `Server` handle kept per server key.
    coordinated: Arc<Mutex<Vec<CoordinatedRequest>>>,
    coordinated_keys: FxHashSet<BranchKey>,
    owner_servers: FxHashMap<ServerKey, Server>,
    wake: BranchWake,
}

impl Default for Branches {
    fn default() -> Self {
        Self {
            id: next_branches_id(),
            version: 0,
            by_dir: FxHashMap::default(),
            queue: Vec::new(),
            local_observed: Vec::new(),
            landed: Arc::default(),
            coordinated: Arc::default(),
            coordinated_keys: FxHashSet::default(),
            owner_servers: FxHashMap::default(),
            wake: BranchWake::default(),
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
            .saturating_mul(size_of::<BranchKey>() + size_of::<Branch>() + 1);
        for ((srv, dir), branch) in &self.by_dir {
            total = total
                .saturating_add(branch_server_key_bytes(srv, seen_bytes))
                .saturating_add(dir.capacity())
                .saturating_add(match branch {
                    Branch::Ok(GitHead::Branch(b)) => b.capacity(),
                    Branch::Retrying { dir, .. } => dir.capacity(),
                    _ => 0,
                });
        }
        for q in [&self.queue, &self.local_observed] {
            total = total.saturating_add(q.capacity().saturating_mul(size_of::<(BranchKey, String)>()));
            for ((srv, norm), raw) in q {
                total = total
                    .saturating_add(branch_server_key_bytes(srv, seen_bytes))
                    .saturating_add(norm.capacity())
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
        total = total
            .saturating_add(self.owner_servers.capacity().saturating_mul(size_of::<(ServerKey, Server)>() + 1))
            .saturating_add(self.coordinated_keys.capacity().saturating_mul(size_of::<BranchKey>() + 1));
        if let Ok(coordinated) = self.coordinated.try_lock() {
            total = total.saturating_add(coordinated.capacity().saturating_mul(size_of::<CoordinatedRequest>()));
            for req in coordinated.iter() {
                total = total
                    .saturating_add(branch_server_key_bytes(&req.server, seen_bytes))
                    .saturating_add(req.dirs.capacity().saturating_mul(size_of::<String>()));
            }
        }
        total
    }

    pub fn get(&self, server: &ServerKey, dir: &str) -> Option<&str> {
        match self.by_dir.get(&branch_key(server, dir)) {
            Some(Branch::Ok(GitHead::Branch(b))) => Some(b.as_str()),
            _ => None,
        }
    }

    /// Whether `dir` on `server` is a Git checkout with a detached HEAD (`opencode#69404`).
    pub fn is_detached(&self, server: &ServerKey, dir: &str) -> bool {
        matches!(self.by_dir.get(&branch_key(server, dir)), Some(Branch::Ok(GitHead::Detached)))
    }

    /// Whether `dir`'s branch lookup on `server` has settled (`Ok` or `Failed`), rather than loading.
    pub fn settled(&self, server: &ServerKey, dir: &str) -> bool {
        matches!(self.by_dir.get(&branch_key(server, dir)), Some(Branch::Ok(_) | Branch::Failed))
    }

    /// Whether an in-flight lookup for `dir` on `server` has waited past `CHECKOUT_PLACEHOLDER_DELAY`.
    pub fn skeleton(&self, server: &ServerKey, dir: &str) -> bool {
        matches!(
            self.by_dir.get(&branch_key(server, dir)),
            Some(Branch::Queued { skeleton: true, .. } | Branch::Loading { skeleton: true, .. } | Branch::Retrying { skeleton: true, .. })
        )
    }

    /// Read-only check matching [`Self::observe`]: `true` when `dir` is non-empty and not yet tracked.
    pub(super) fn needs_observe(&self, server: &ServerKey, dir: &str) -> bool {
        !dir.is_empty() && !self.by_dir.contains_key(&branch_key(server, dir))
    }

    /// Read-only check matching [`Self::enqueue_draft`]: `true` when `dir` would be queued.
    pub(super) fn needs_draft(&self, server: &ServerKey, dir: Option<&str>) -> bool {
        let Some(dir) = dir.filter(|d| !d.is_empty()) else { return false };
        matches!(self.by_dir.get(&branch_key(server, dir)), None | Some(Branch::Observed | Branch::LocalReading))
    }

    /// Read-only check matching [`Self::poll`]: `true` when calling `poll` would mutate nothing,
    /// arm no timer, spawn no worker, and return `false`.
    pub(crate) fn is_quiet(&self, server_key: &ServerKey, s: &Source, now: f64) -> bool {
        if !self.coordinated.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            return false;
        }
        if !self.landed.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            return false;
        }
        let mut next_due = None::<f64>;
        let mut note_due = |due: f64| next_due = Some(next_due.map_or(due, |d| d.min(due)));
        for b in self.by_dir.values() {
            match b {
                Branch::Queued { since: None, .. } => return false,
                Branch::Queued { since: Some(t), skeleton: false, .. } => {
                    if now - *t >= CHECKOUT_PLACEHOLDER_DELAY { return false; }
                    note_due(*t + CHECKOUT_PLACEHOLDER_DELAY);
                }
                Branch::Loading { since, skeleton: false, .. } => {
                    if now - *since >= CHECKOUT_PLACEHOLDER_DELAY { return false; }
                    note_due(*since + CHECKOUT_PLACEHOLDER_DELAY);
                }
                Branch::Retrying { due, since, skeleton, .. } => {
                    if !*skeleton {
                        if now - *since >= CHECKOUT_PLACEHOLDER_DELAY { return false; }
                        note_due(*since + CHECKOUT_PLACEHOLDER_DELAY);
                    }
                    if *due <= now + 1e-9 { return false; }
                    note_due(*due);
                }
                _ => {}
            }
        }
        match (self.wake, next_due) {
            (BranchWake::Idle, None) => {}
            (BranchWake::Armed(prev), Some(due)) if prev > now + 1e-9 && prev <= due + 1e-9 => {}
            _ => return false,
        }
        if !matches!(s, Source::Live { .. }) {
            return self.queue.is_empty() && self.local_observed.is_empty();
        }
        if self.local_observed.iter().any(|((srv, _), _)| srv == server_key) {
            return false;
        }
        !(self.loading() < BRANCH_BATCH
            && self.queue.iter().any(|((srv, _), _)| srv == server_key || self.owner_servers.contains_key(srv)))
    }

    /// Merely showing a row must not boot its server location: booting advances project recency.
    /// On a local server, [`poll`] resolves observed folders directly from `.git/HEAD` off-thread
    /// so Inbox and Home show the same branch mark as official without touching `/api/vcs`.
    /// Remote servers only observe SSE updates: [`poll`] checks the source server's locality before
    /// any local head read, so queued directories on a remote key are discarded unread.
    pub(super) fn observe(&mut self, server: &ServerKey, dirs: impl IntoIterator<Item = String>) {
        for dir in dirs {
            if dir.is_empty() {
                continue;
            }
            let k = branch_key(server, &dir);
            if let Entry::Vacant(v) = self.by_dir.entry(k.clone()) {
                v.insert(Branch::Observed);
                self.local_observed.push((k, dir));
            }
        }
    }

    /// Queues a branch lookup once for an explicit draft on screen (`Route::Draft(_)`), without
    /// retrying `Failed` on every poll.
    pub(super) fn enqueue_draft(&mut self, server: &ServerKey, dir: Option<String>) {
        let Some(dir) = dir.filter(|d| !d.is_empty()) else { return };
        let k = branch_key(server, &dir);
        match self.by_dir.entry(k.clone()) {
            Entry::Vacant(v) => {
                v.insert(Branch::Queued { failures: 0, since: None, skeleton: false });
                self.queue.push((k, dir));
            }
            Entry::Occupied(mut e) if matches!(e.get(), Branch::Observed | Branch::LocalReading) => {
                e.insert(Branch::Queued { failures: 0, since: None, skeleton: false });
                self.queue.push((k, dir));
            }
            Entry::Occupied(_) => {}
        }
    }

    /// A deliberate operation (choosing a draft folder or entering its picker) needs its branch.
    pub(crate) fn enqueue(&mut self, server: &ServerKey, dirs: impl IntoIterator<Item = String>) {
        for dir in dirs {
            if dir.is_empty() {
                continue;
            }
            let k = branch_key(server, &dir);
            match self.by_dir.entry(k.clone()) {
                Entry::Vacant(v) => {
                    v.insert(Branch::Queued { failures: 0, since: None, skeleton: false });
                    self.queue.push((k, dir));
                }
                Entry::Occupied(mut e)
                    if matches!(e.get(), Branch::Observed | Branch::LocalReading | Branch::Failed) =>
                {
                    e.insert(Branch::Queued { failures: 0, since: None, skeleton: false });
                    self.queue.push((k, dir));
                }
                Entry::Occupied(_) => {}
            }
        }
    }

    /// A folder's branch changed on `server` (`packages/client/src/solid/data.ts:1478-1481`):
    /// store unconditionally scoped by `server` so events received before a draft opens are never dropped.
    pub fn updated_vcs(&mut self, server: &ServerKey, dir: &str, branch: Option<String>, detached: bool) {
        if !dir.is_empty() {
            let k = branch_key(server, dir);
            let next = Branch::Ok(GitHead::from_vcs(branch, detached));
            match self.by_dir.entry(k) {
                Entry::Occupied(mut e) => {
                    if *e.get() != next {
                        e.insert(next);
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
        let mut changed = false;
        for ((srv, _), b) in &mut self.by_dir {
            if srv == server && *b == Branch::Failed {
                *b = Branch::Observed;
                changed = true;
            }
        }
        if changed {
            self.version = self.version.wrapping_add(1);
        }
    }

    pub(crate) fn has_server(&self, server: &ServerKey) -> bool {
        self.by_dir.keys().any(|(srv, _)| srv == server)
            || self.queue.iter().any(|((srv, _), _)| srv == server)
            || self.local_observed.iter().any(|((srv, _), _)| srv == server)
            || self.landed.try_lock().is_ok_and(|l| l.iter().any(|(srv, _, _)| srv == server))
            || self.owner_servers.contains_key(server)
            || self.coordinated_keys.iter().any(|(srv, _)| srv == server)
            || self.coordinated.try_lock().is_ok_and(|r| r.iter().any(|req| req.server == *server))
    }

    /// Drops every cached/queued branch entry belonging to removed server `server`.
    pub(crate) fn forget_server(&mut self, server: &ServerKey) {
        let mut dropped_ok = false;
        self.by_dir.retain(|(srv, _), b| {
            let keep = srv != server;
            if !keep && matches!(b, Branch::Ok(_)) { dropped_ok = true; }
            keep
        });
        self.queue.retain(|((srv, _), _)| srv != server);
        self.local_observed.retain(|((srv, _), _)| srv != server);
        self.coordinated_keys.retain(|(srv, _)| srv != server);
        let _ = self.owner_servers.remove(server);
        {
            let mut coordinated = self.coordinated.lock().unwrap_or_else(|e| e.into_inner());
            coordinated.retain(|req| req.server != *server);
            let _ = shrink_vec(&mut *coordinated);
        }
        {
            let mut landed = self.landed.lock().unwrap_or_else(|e| e.into_inner());
            landed.retain(|(srv, _, _)| srv != server);
            let _ = shrink_vec(&mut *landed);
        }
        if !self.by_dir.values().any(|b| matches!(b, Branch::Queued { .. } | Branch::Loading { .. } | Branch::Retrying { .. })) {
            self.wake = BranchWake::Idle;
        }
        let _ = shrink_map(&mut self.by_dir);
        let _ = shrink_map(&mut self.owner_servers);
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
            || self.by_dir.iter().any(|((srv, norm), b)| !keep_server(srv) || (!b.is_in_flight() && !keep_dir(srv, norm)))
            || self.queue.iter().any(|(k, _)| !keep_server(&k.0) || !self.by_dir.contains_key(k))
            || self.local_observed.iter().any(|(k, _)| !keep_server(&k.0) || !self.by_dir.contains_key(k))
            || self.landed.try_lock().is_ok_and(|l| has_slack(l.len(), l.capacity()) || l.iter().any(|(srv, _, _)| !keep_server(srv)))
            || self.owner_servers.keys().any(|srv| !keep_server(srv))
            || self.coordinated_keys.iter().any(|(srv, _)| !keep_server(srv))
            || self.coordinated.try_lock().is_ok_and(|r| r.iter().any(|req| !keep_server(&req.server)))
    }

    /// Prunes settled branch entries for removed servers and inactive directories while retaining
    /// all live/visible/in-flight lookups, then shrinks oversized buffers.
    pub(crate) fn prune_maintenance(
        &mut self,
        keep_server: &dyn Fn(&ServerKey) -> bool,
        keep_dir: &dyn Fn(&ServerKey, &str) -> bool,
    ) -> bool {
        let before = self.by_dir.len() + self.queue.len() + self.local_observed.len() + self.owner_servers.len();
        let mut dropped_ok = false;
        self.by_dir.retain(|(srv, norm), b| {
            let keep = keep_server(srv) && (b.is_in_flight() || keep_dir(srv, norm));
            if !keep && matches!(b, Branch::Ok(_)) { dropped_ok = true; }
            keep
        });
        self.queue.retain(|(k, _)| keep_server(&k.0) && self.by_dir.contains_key(k));
        self.local_observed.retain(|(k, _)| keep_server(&k.0) && self.by_dir.contains_key(k));
        self.coordinated_keys.retain(|k| keep_server(&k.0) && self.by_dir.contains_key(k));
        self.owner_servers.retain(|srv, _| keep_server(srv));
        let coordinated_changed = {
            let mut coordinated = self.coordinated.lock().unwrap_or_else(|e| e.into_inner());
            let prev = coordinated.len();
            coordinated.retain(|req| keep_server(&req.server));
            (coordinated.len() != prev) | shrink_vec(&mut *coordinated)
        };
        let landed_changed = {
            let mut landed = self.landed.lock().unwrap_or_else(|e| e.into_inner());
            let prev = landed.len();
            landed.retain(|(srv, _, _)| keep_server(srv));
            (landed.len() != prev) | shrink_vec(&mut *landed)
        };
        if !self.by_dir.values().any(|b| matches!(b, Branch::Queued { .. } | Branch::Loading { .. } | Branch::Retrying { .. })) {
            self.wake = BranchWake::Idle;
        }
        let shrunk = shrink_map(&mut self.by_dir)
            | shrink_map(&mut self.owner_servers)
            | shrink_vec(&mut self.queue)
            | shrink_vec(&mut self.local_observed);
        if dropped_ok { self.version = self.version.wrapping_add(1); }
        (self.by_dir.len() + self.queue.len() + self.local_observed.len() + self.owner_servers.len() != before)
            || coordinated_changed
            || landed_changed
            || shrunk
    }

    fn loading(&self) -> usize {
        self.by_dir.values().filter(|b| matches!(b, Branch::Loading { .. })).count()
    }

    /// Takes in finished loads, starts due retries and fills the free slots. True on a change.
    pub(super) fn poll(&mut self, server_key: &ServerKey, s: &Source, waker: Option<&rune::Waker>, now: f64, tx: &mut Tx) -> bool {
        let landed = std::mem::take(&mut *self.landed.lock().unwrap_or_else(|e| e.into_inner()));
        let mut changed = !landed.is_empty();
        self.drain_owner_requests();
        for (srv, dir, result) in landed {
            let k = branch_key(&srv, &dir);
            if let Some(slot) = self.by_dir.get_mut(&k) {
                match *slot {
                    Branch::LocalReading => {
                        if let Ok(branch) = result {
                            *slot = Branch::Ok(branch);
                            self.version = self.version.wrapping_add(1);
                        }
                    }
                    Branch::Loading { failures, since, skeleton } => {
                        *slot = match result {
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
                    }
                    _ => {}
                }
            }
        }
        let mut next_due = None::<f64>;
        let mut note_due = |due: f64| next_due = Some(next_due.map_or(due, |d| d.min(due)));
        for (k, b) in &mut self.by_dir {
            match b {
                Branch::Queued { since, skeleton, .. } => {
                    let t = *since.get_or_insert(now);
                    if !*skeleton {
                        if now - t >= CHECKOUT_PLACEHOLDER_DELAY {
                            *skeleton = true;
                            changed = true;
                        } else {
                            note_due(t + CHECKOUT_PLACEHOLDER_DELAY);
                        }
                    }
                }
                Branch::Loading { since, skeleton, .. } if !*skeleton => {
                    if now - *since >= CHECKOUT_PLACEHOLDER_DELAY {
                        *skeleton = true;
                        changed = true;
                    } else {
                        note_due(*since + CHECKOUT_PLACEHOLDER_DELAY);
                    }
                }
                Branch::Retrying { failures, due, since, skeleton, dir } => {
                    if !*skeleton {
                        if now - *since >= CHECKOUT_PLACEHOLDER_DELAY {
                            *skeleton = true;
                            changed = true;
                        } else {
                            note_due(*since + CHECKOUT_PLACEHOLDER_DELAY);
                        }
                    }
                    if *due <= now + 1e-9 {
                        let raw = dir.clone();
                        *b = Branch::Queued { failures: *failures, since: Some(*since), skeleton: *skeleton };
                        self.queue.push((k.clone(), raw));
                    } else {
                        note_due(*due);
                    }
                }
                _ => {}
            }
        }
        match (self.wake, next_due) {
            (_, None) => self.wake = BranchWake::Idle,
            (BranchWake::Armed(prev), Some(due)) if prev > now + 1e-9 && prev <= due + 1e-9 => {}
            (_, Some(due)) => {
                self.wake = BranchWake::Armed(due);
                tx.wake_at(due);
            }
        }
        let Source::Live { server, .. } = s else {
            // A fixture has no git: its rows show none.
            for (k, _) in self.queue.drain(..) {
                self.by_dir.insert(k, Branch::Ok(GitHead::None));
                self.version = self.version.wrapping_add(1);
                changed = true;
            }
            self.local_observed.clear();
            self.coordinated_keys.clear();
            self.owner_servers.clear();
            return changed;
        };
        // Passive Inbox/Home rows on a local server read `.git/HEAD` directly off-thread,
        // avoiding `/api/vcs` so server project locations are never booted passively.
        let mut local_batch: Vec<(ServerKey, String)> = Vec::new();
        let mut i = 0;
        while i < self.local_observed.len() {
            if self.local_observed[i].0.0 != *server_key {
                i += 1;
                continue;
            }
            let (k, dir) = self.local_observed.remove(i);
            if server.is_local()
                && let Some(slot) = self.by_dir.get_mut(&k)
                && *slot == Branch::Observed
            {
                *slot = Branch::LocalReading;
                local_batch.push((server_key.clone(), dir));
            }
        }
        if !local_batch.is_empty() {
            let keys: Vec<BranchKey> = local_batch.iter().map(|(srv, dir)| branch_key(srv, dir)).collect();
            let (landed, wake) = (Arc::clone(&self.landed), waker.cloned());
            let spawned = rune::task::spawn("inbox-local-branch", move || {
                let results: Vec<BranchResult> = local_batch
                    .into_iter()
                    .map(|(srv, dir)| {
                        let branch = read_local_git_head(Path::new(&dir));
                        (srv, dir, Ok(branch))
                    })
                    .collect();
                landed.lock().unwrap_or_else(|e| e.into_inner()).extend(results);
                if let Some(w) = wake {
                    w();
                }
            });
            if spawned.is_err() {
                for k in keys {
                    if let Some(slot) = self.by_dir.get_mut(&k)
                        && *slot == Branch::LocalReading
                    {
                        *slot = Branch::Observed;
                    }
                }
            }
        }
        while self.loading() < BRANCH_BATCH {
            let Some(pos) = self.queue.iter().position(|((srv, _), _)| srv == server_key || self.owner_servers.contains_key(srv)) else { break };
            let (k, dir) = self.queue.remove(pos);
            let coordinated = self.coordinated_keys.remove(&k);
            let owner_key = k.0.clone();
            let Some(slot) = self.by_dir.get_mut(&k) else { continue };
            let Branch::Queued { failures, since, skeleton } = *slot else { continue };
            let since = since.unwrap_or(now);
            let skeleton = skeleton || now - since >= CHECKOUT_PLACEHOLDER_DELAY;
            if !skeleton {
                tx.wake_after(Duration::from_secs_f64((since + CHECKOUT_PLACEHOLDER_DELAY - now).max(0.0)));
            }
            *slot = Branch::Loading { failures, since, skeleton };
            let owner = self.owner_servers.get(&owner_key).cloned().or_else(|| {
                (owner_key == *server_key).then(|| server.clone())
            });
            let Some(owner) = owner else {
                self.by_dir.insert(k, Branch::Failed);
                continue;
            };
            let local = owner.is_local();
            let landed = Arc::clone(&self.landed);
            let wake = waker.cloned();
            let (srv_spawn, dir_spawn) = (owner_key.clone(), dir.clone());
            let spawned = rune::task::spawn_background("inbox-branch", move || {
                let result = if coordinated && local {
                    Ok(read_local_git_head(Path::new(&dir_spawn)))
                } else {
                    let path = format!("/api/vcs?location%5Bdirectory%5D={}", crate::switcher::encode(&dir_spawn));
                    // Non-git folders answer HTTP 200 with `{ branch: {} }` and no provider: settle
                    // immediately as `Ok(None)` instead of retrying 3× (and 3× again on reconnect).
                    // If a newly created git worktree's VCS provider loads later, `vcs.branch.updated`
                    // SSE populates it via `Branches::updated` (`packages/client/src/solid/data.ts:1475-1478`).
                    owner
                        .get_json_within_with(
                            &path,
                            opencode_kit::project::VCS_TIMEOUT,
                            opencode_kit::project::parse_vcs_bytes,
                        )
                        .map_err(|_| ())
                        .map(|(branch, detached)| match GitHead::from_vcs(branch, detached) {
                            // A cold server can answer before the VCS plugin registers. Use the
                            // same off-thread HEAD read as local Home rows until the SSE update.
                            GitHead::None if local => read_local_git_head(Path::new(&dir_spawn)),
                            head => head,
                        })
                };
                landed.lock().unwrap_or_else(|e| e.into_inner()).push((srv_spawn, dir_spawn, result));
                if let Some(w) = wake {
                    w();
                }
            });
            if spawned.is_err() {
                self.by_dir.insert(k, Branch::Failed);
                break;
            }
        }
        changed
    }
}
