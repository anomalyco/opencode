//! Cached multi-server Inbox row snapshots, per-pass project resolution, and heap accounting.

use std::collections::{HashMap, HashSet};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rustc_hash::FxHashMap;

use super::model::{Archive, Row, SidebarInboxState, is_worktree};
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
        *self
            .by_key
            .entry((info.project.as_str(), info.directory.as_str()))
            .or_insert_with(|| s.project_for_session(info))
    }
}

fn same_face(a: &Row, b: &Row) -> bool {
    a.session.id == b.session.id
        && a.session.title == b.session.title
        && a.session.updated == b.session.updated
        && a.session.archived() == b.session.archived()
        && a.status == b.status
        && a.since == b.since
        && a.branch == b.branch
        && a.project.as_ref().map(|p| p.id.as_str()) == b.project.as_ref().map(|p| p.id.as_str())
        && a.worktree == b.worktree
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
    if s.sidebar_inbox.state_untracked().snap_stamps.get(&key) == Some(&stamp) {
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
                let project = project.map(|p| {
                    Arc::clone(
                        shared_projects
                            .entry(std::ptr::from_ref(p).addr())
                            .or_insert_with(|| Arc::new(p.clone())),
                    )
                });
                Row { session, status, since, project, worktree, branch: None }
            })
            .collect()
    };
    let branches = &mut s.sidebar_inbox.branches;
    branches.observe(&key, rows.iter().map(|r| r.session.directory.clone()));
    for r in &mut rows {
        r.branch = branches.get(&key, &r.session.directory).map(str::to_owned);
    }
    let inbox = &mut *s.sidebar_inbox;
    let mut pushed = false;
    match inbox.servers.iter_mut().find(|(k, _)| *k == key) {
        Some((_, list)) => {
            if list.len() != rows.len() || list.iter().zip(&rows).any(|(a, b)| !same_face(a, b)) {
                inbox.redraw = true;
            }
            *list = rows;
        }
        None => {
            inbox.redraw = true;
            inbox.servers.push((key.clone(), rows));
            pushed = true;
        }
    }
    if pushed || inbox.servers_order_ver != Some(stamp.servers_ver) {
        let order: Vec<ServerKey> = crate::servers::runtime::listed().into_iter().map(|l| l.key).collect();
        inbox.servers.retain(|(k, _)| order.contains(k));
        inbox.servers.sort_unstable_by_key(|(k, _)| order.iter().position(|o| o == k));
        inbox.snap_stamps.retain(|k, _| order.contains(k));
        inbox.servers_order_ver = Some(stamp.servers_ver);
    }
    inbox.snap_stamps.insert(key, stamp);
}

/// Approximate heap bytes owned by one [`Project`]'s string and icon buffers
/// (deduplicating shared `ProjectIcon` `Arc<str>` buffers via `seen_bytes`).
pub(crate) fn project_heap_bytes(p: &Project, seen_bytes: &mut HashSet<usize>) -> usize {
    p.id.capacity()
        .saturating_add(p.name.capacity())
        .saturating_add(p.directory.capacity())
        .saturating_add(p.icon.url.heap_bytes(seen_bytes))
        .saturating_add(p.icon.override_url.heap_bytes(seen_bytes))
        .saturating_add(p.icon.color.heap_bytes(seen_bytes))
}

fn server_key_bytes(k: &ServerKey, seen_bytes: &mut HashSet<usize>) -> usize {
    if seen_bytes.insert(Arc::as_ptr(&k.0).cast::<()>().addr()) { k.0.len() } else { 0 }
}

impl SidebarInboxState {
    /// Approximate heap bytes retained by multi-server Inbox snapshots, archived session pages,
    /// live request timestamps, cached ordering, and stamp maps (deduplicating shared
    /// `Arc<Project>`, `Rc<[Shown]>`, `ServerKey`, and interned session strings via `seen_bytes`).
    pub(crate) fn estimated_bytes(
        &self,
        seen_bytes: &mut HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
    ) -> usize {
        let mut total = self
            .servers
            .capacity()
            .saturating_mul(size_of::<(ServerKey, Vec<Row>)>());
        for (srv, rows) in &self.servers {
            total = total
                .saturating_add(server_key_bytes(srv, seen_bytes))
                .saturating_add(rows.capacity().saturating_mul(size_of::<Row>()));
            for r in rows {
                total = total
                    .saturating_add(session_bytes(&r.session, seen_bytes))
                    .saturating_add(r.branch.as_ref().map_or(0, String::capacity));
                if let Some(proj) = &r.project
                    && seen_bytes.insert(Arc::as_ptr(proj).addr())
                {
                    total = total
                        .saturating_add(size_of::<Project>())
                        .saturating_add(project_heap_bytes(proj, seen_bytes));
                }
            }
        }
        total = total.saturating_add(
            self.archives
                .capacity()
                .saturating_mul(size_of::<ServerKey>() + size_of::<Archive>() + 1),
        );
        for (srv, archive) in &self.archives {
            total = total
                .saturating_add(server_key_bytes(srv, seen_bytes))
                .saturating_add(archive.list.capacity().saturating_mul(size_of::<SessionInfo>()));
            for s in &archive.list {
                total = total.saturating_add(session_bytes(s, seen_bytes));
            }
        }
        total = total.saturating_add(
            self.asked
                .capacity()
                .saturating_mul(size_of::<String>() + size_of::<i64>() + 1),
        );
        for k in self.asked.keys() {
            total = total.saturating_add(k.capacity());
        }
        total = total.saturating_add(
            self.snap_stamps
                .capacity()
                .saturating_mul(size_of::<ServerKey>() + size_of::<SnapStamp>() + 1),
        );
        for srv in self.snap_stamps.keys() {
            total = total.saturating_add(server_key_bytes(srv, seen_bytes));
        }
        if let Some((k, ks)) = &self.shown {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(ks.capacity().saturating_mul(size_of::<String>()))
                .saturating_add(ks.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())));
        }
        total.saturating_add(self.order.estimated_bytes(seen_bytes))
    }
}
