//! Cached multi-server Inbox row snapshots, per-pass project resolution, and heap accounting.

use std::collections::HashMap;
#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rustc_hash::FxHashMap;

#[cfg(feature = "perf-monitor")]
use super::model::{Archive, SidebarInboxState};
use super::model::{Row, is_worktree};
use crate::App;
use crate::layout_state::TabLayout;
use crate::servers::runtime::{CellVer, CoreServerStamp, cell};

/// Exact version stamp of every input read by [`snap`] for one checked-out server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SnapStamp {
    core: CoreServerStamp,
    recent_page: CellVer,
    branches: (u64, u64),
    asked_hash: u64,
    archived_hash: u64,
    servers_ver: u64,
}

/// Per-pass memoized project lookup by `(session.project, session.directory)` so multi-hundred-row
/// Inbox scans avoid repeated O(|projects|) `project_for_session` walks.
pub(super) struct ProjectResolver<'a> {
    by_id: FxHashMap<&'a str, &'a Project>,
    by_key: FxHashMap<(&'a str, &'a str), Option<&'a Project>>,
}

impl<'a> ProjectResolver<'a> {
    pub(super) fn new(s: &'a App) -> Self {
        let mut by_id = FxHashMap::with_capacity_and_hasher(s.projects.len(), Default::default());
        for p in &*s.projects {
            by_id.entry(p.id.as_str()).or_insert(p);
        }
        Self { by_id, by_key: FxHashMap::default() }
    }

    pub(super) fn resolve(&mut self, s: &'a App, info: &'a SessionInfo) -> Option<&'a Project> {
        let dir = opencode_kit::path::trim(info.directory.trim());
        if !dir.is_empty()
            && !info.project.is_empty()
            && info.project != "global"
            && let Some(&p) = self.by_id.get(info.project.as_str())
            && opencode_kit::path::same(opencode_kit::path::trim(&p.directory), dir)
        {
            return Some(p);
        }
        *self.by_key.entry((info.project.as_str(), info.directory.as_str())).or_insert_with(|| s.project_for_session(info))
    }
}

fn same_face(a: &Row, b: &Row) -> bool {
    a.session.id == b.session.id
        && a.session.title == b.session.title
        && a.session.updated == b.session.updated
        && a.session.archived() == b.session.archived()
        && a.session.snoozed_until() == b.session.snoozed_until()
        && a.status == b.status
        && a.since == b.since
        && a.branch == b.branch
        && a.project.as_ref().map(|p| p.id.as_str()) == b.project.as_ref().map(|p| p.id.as_str())
        && a.worktree == b.worktree
}

fn same_project(a: Option<&Project>, b: Option<&Project>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            let Project { id, name, directory, active: _, icon } = a;
            *id == b.id && *name == b.name && *directory == b.directory && *icon == b.icon
        }
        _ => false,
    }
}

/// Non-face fields read by inbox rendering, ordering, cutoff filtering, and session opening;
/// checked only after [`same_face`] holds so unchanged background polls skip mutating `Tracked`.
fn same_row_details(a: &Row, b: &Row) -> bool {
    a.session.directory == b.session.directory
        && a.session.created == b.session.created
        && a.session.busy == b.session.busy
        && a.session.idle == b.session.idle
        && same_project(a.project.as_deref(), b.project.as_deref())
}

/// True when `servers` contains only keys present in `order` and already follows `order`'s sequence.
fn servers_match_order(servers: &[(ServerKey, Vec<Row>)], order: &[ServerKey]) -> bool {
    let mut prev = 0usize;
    for (k, _) in servers {
        let Some(pos) = order.iter().position(|o| o == k) else {
            return false;
        };
        if pos < prev {
            return false;
        }
        prev = pos;
    }
    true
}

fn hash_asked(asked: &HashMap<String, i64>) -> u64 {
    if asked.is_empty() {
        return 0;
    }
    let mut xor = 0u64;
    for (k, v) in asked {
        let mut one = DefaultHasher::new();
        (k, v).hash(&mut one);
        xor ^= one.finish();
    }
    let mut h = DefaultHasher::new();
    (asked.len(), xor).hash(&mut h);
    h.finish()
}

fn hash_archived(list: &[SessionInfo]) -> u64 {
    if list.is_empty() {
        return 0;
    }
    let mut h = DefaultHasher::new();
    list.len().hash(&mut h);
    for a in list {
        (&a.id, &a.parent, &a.project, &a.title, &a.directory).hash(&mut h);
        (a.updated, a.created, a.idle, a.viewed, a.busy, a.outcome_str(), a.archived()).hash(&mut h);
    }
    h.finish()
}

fn snap_stamp(s: &App, key: &ServerKey) -> SnapStamp {
    let inbox = s.sidebar_inbox.state_untracked();
    let archived: &[SessionInfo] = inbox.archives.get(key).map_or(&[], |a| a.list.as_slice());
    SnapStamp {
        core: CoreServerStamp::capture(s),
        recent_page: cell(&s.recent_page),
        branches: Tracked::untracked(&s.sidebar_inbox.branches).version(),
        asked_hash: hash_asked(&inbox.asked),
        archived_hash: hash_archived(archived),
        servers_ver: crate::servers::runtime::version(),
    }
}

/// Snapshots this server's Inbox rows before leaving checkout, for multi-server Inbox rendering.
/// Skips rebuilding when every tracked input for the checked-out server matches the last snapshot,
/// and shares one `Arc<Project>` per distinct project across all rows in the snapshot.
pub fn snap(s: &mut App) {
    if s.tab_layout() != TabLayout::Inbox {
        return;
    }
    let key = crate::servers::runtime::active(s).clone();
    let stamp = snap_stamp(s, &key);
    if s.sidebar_inbox.state_untracked().snap_stamps.borrow().get(&key) == Some(&stamp) {
        return;
    }
    let mut rows: Vec<Row> = {
        let app: &App = s;
        let mut resolver = ProjectResolver::new(app);
        let mut shared_projects: HashMap<usize, Arc<Project>> = HashMap::new();
        app.sessions
            .iter()
            .filter(|i| i.parent.is_none())
            .chain(app.inbox_archived().iter().filter(|a| app.session(&a.id).is_none()))
            .map(|i| {
                let (status, since) = app.inbox_status(i);
                let project = resolver.resolve(app, i);
                let worktree = is_worktree(project, &i.directory);
                let session = SessionInfo { updated: app.recent_page.active_ms(i), ..i.clone() };
                let project = project.map(|p| Arc::clone(shared_projects.entry(std::ptr::from_ref(p).addr()).or_insert_with(|| Arc::new(p.clone()))));
                Row { session, status, since, project, worktree, branch: None }
            })
            .collect()
    };
    // Probe `branches` untracked so steady-state polls with no new directories never bump `Tracked`.
    let to_observe: Vec<String> = {
        let branches = Tracked::untracked(&s.sidebar_inbox.branches);
        rows.iter()
            .filter(|r| branches.needs_observe(&key, &r.session.directory))
            .map(|r| r.session.directory.clone())
            .collect()
    };
    if !to_observe.is_empty() {
        s.sidebar_inbox.branches.observe(&key, to_observe);
    }
    {
        let branches = Tracked::untracked(&s.sidebar_inbox.branches);
        for r in &mut rows {
            r.branch = branches.get(&key, &r.session.directory).map(str::to_owned);
        }
    }
    let (existing_idx, rows_changed, needs_reorder) = {
        let inbox = s.sidebar_inbox.state_untracked();
        let (existing_idx, rows_changed) = match inbox.servers.iter().position(|(k, _)| *k == key) {
            Some(pos) => {
                let list = &inbox.servers[pos].1;
                let changed = list.len() != rows.len()
                    || list.iter().zip(&rows).any(|(a, b)| !same_face(a, b) || !same_row_details(a, b));
                (Some(pos), changed)
            }
            None => (None, true),
        };
        let needs_reorder = existing_idx.is_none() || inbox.servers_order_ver.get() != Some(stamp.servers_ver);
        (existing_idx, rows_changed, needs_reorder)
    };
    let reorder = if needs_reorder {
        let order: Vec<ServerKey> = crate::servers::runtime::listed().into_iter().map(|l| l.key).collect();
        let order_changed = existing_idx.is_none()
            || !servers_match_order(&s.sidebar_inbox.state_untracked().servers, &order);
        Some((order, order_changed))
    } else {
        None
    };
    // Mutate `SidebarInboxState` via `DerefMut` only when visible rows or server ordering actually
    // changed; no-op background polls record their stamp untracked without invalidating `sidebar-contents`.
    let order_changed = reorder.as_ref().is_some_and(|(_, changed)| *changed);
    if rows_changed || order_changed {
        let inbox = &mut *s.sidebar_inbox;
        inbox.redraw = true;
        match existing_idx {
            Some(pos) => {
                if rows_changed {
                    inbox.servers[pos].1 = rows;
                }
            }
            None => {
                inbox.servers.push((key.clone(), rows));
            }
        }
        if let Some((order, true)) = &reorder {
            inbox.servers.retain(|(k, _)| order.contains(k));
            inbox.servers.sort_unstable_by_key(|(k, _)| order.iter().position(|o| o == k));
        }
    }
    let inbox = s.sidebar_inbox.state_untracked();
    if let Some((order, _)) = reorder {
        inbox.snap_stamps.borrow_mut().retain(|k, _| order.contains(k));
        inbox.servers_order_ver.set(Some(stamp.servers_ver));
    }
    inbox.snap_stamps.borrow_mut().insert(key, stamp);
}

/// Approximate heap bytes owned by one [`Project`]'s string and icon buffers
/// (deduplicating shared `ProjectIcon` `Arc<str>` buffers via `seen_bytes`).
#[cfg(feature = "perf-monitor")]
pub(crate) fn project_heap_bytes(p: &Project, seen_bytes: &mut HashSet<usize>) -> usize {
    p.id.capacity()
        .saturating_add(p.name.capacity())
        .saturating_add(p.directory.capacity())
        .saturating_add(p.icon.url.heap_bytes(seen_bytes))
        .saturating_add(p.icon.override_url.heap_bytes(seen_bytes))
        .saturating_add(p.icon.color.heap_bytes(seen_bytes))
}

#[cfg(feature = "perf-monitor")]
fn server_key_bytes(k: &ServerKey, seen_bytes: &mut HashSet<usize>) -> usize {
    if seen_bytes.insert(Arc::as_ptr(&k.0).cast::<()>().addr()) { k.0.len() } else { 0 }
}

#[cfg(feature = "perf-monitor")]
impl SidebarInboxState {
    /// Approximate heap bytes retained by multi-server Inbox snapshots, archived session pages,
    /// live request timestamps, cached ordering, and stamp maps (deduplicating shared
    /// `Arc<Project>`, `Rc<[Shown]>`, `ServerKey`, and interned session strings via `seen_bytes`).
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>, session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize) -> usize {
        // A map's or vector's slots: `cap` entries of `each` bytes.
        let slots = |cap: usize, each: usize| cap.saturating_mul(each);
        let mut total = slots(self.servers.capacity(), size_of::<(ServerKey, Vec<Row>)>());
        for (srv, rows) in &self.servers {
            total = total.saturating_add(server_key_bytes(srv, seen_bytes)).saturating_add(slots(rows.capacity(), size_of::<Row>()));
            for r in rows {
                total = total.saturating_add(session_bytes(&r.session, seen_bytes)).saturating_add(r.branch.as_ref().map_or(0, String::capacity));
                if let Some(proj) = &r.project
                    && seen_bytes.insert(Arc::as_ptr(proj).addr())
                {
                    total = total.saturating_add(size_of::<Project>()).saturating_add(project_heap_bytes(proj, seen_bytes));
                }
            }
        }
        total = total.saturating_add(slots(self.archives.capacity(), size_of::<ServerKey>() + size_of::<Archive>() + 1));
        for (srv, archive) in &self.archives {
            total = total.saturating_add(server_key_bytes(srv, seen_bytes));
            total = total.saturating_add(slots(archive.list.capacity(), size_of::<SessionInfo>()));
            for s in &archive.list {
                total = total.saturating_add(session_bytes(s, seen_bytes));
            }
        }
        total = total.saturating_add(slots(self.asked.capacity(), size_of::<String>() + size_of::<i64>() + 1));
        total = self.asked.keys().fold(total, |a, k| a.saturating_add(k.capacity()));
        let snap_stamps = self.snap_stamps.borrow();
        total = total.saturating_add(slots(snap_stamps.capacity(), size_of::<ServerKey>() + size_of::<SnapStamp>() + 1));
        for srv in snap_stamps.keys() {
            total = total.saturating_add(server_key_bytes(srv, seen_bytes));
        }
        drop(snap_stamps);
        if let Some((k, ks)) = &self.shown {
            total = total.saturating_add(k.capacity()).saturating_add(slots(ks.capacity(), size_of::<String>()));
            total = ks.iter().fold(total, |a, s| a.saturating_add(s.capacity()));
        }
        total.saturating_add(self.order.estimated_bytes(seen_bytes))
    }
}
