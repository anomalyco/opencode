//! Cached multi-server Inbox row snapshots and per-pass project resolution.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::Tracked;

use super::model::{Row, is_worktree};
use crate::App;
use crate::layout_state::TabLayout;

type CellVer = (u64, u64);

/// Exact version stamp of every input read by [`snap`] for one checked-out server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SnapStamp {
    sessions: CellVer,
    recent_page: CellVer,
    projects: CellVer,
    running: CellVer,
    requests: CellVer,
    pending: CellVer,
    inboxes: CellVer,
    settings: CellVer,
    new_worktree: CellVer,
    permission_sent: CellVer,
    menus: CellVer,
    project_sandboxes_ver: u64,
    unread_gen: u64,
    branches: (u64, u64),
    asked_hash: u64,
    archived_hash: u64,
    servers_ver: u64,
}

/// Per-pass memoized project lookup by `(session.project, session.directory)` so multi-hundred-row
/// Inbox scans avoid repeated O(|projects|) `project_for_session` walks.
pub(super) struct ProjectResolver<'a> {
    by_id: HashMap<&'a str, &'a Project>,
    by_key: HashMap<(&'a str, &'a str), Option<&'a Project>>,
}

impl<'a> ProjectResolver<'a> {
    pub(super) fn new(s: &'a App) -> Self {
        let mut by_id = HashMap::with_capacity(s.projects.len());
        for p in &*s.projects {
            by_id.entry(p.id.as_str()).or_insert(p);
        }
        Self { by_id, by_key: HashMap::new() }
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
        && a.session.archived == b.session.archived
        && a.status == b.status
        && a.since == b.since
        && a.branch == b.branch
        && a.project.as_ref().map(|p| p.id.as_str()) == b.project.as_ref().map(|p| p.id.as_str())
        && a.worktree == b.worktree
}

fn cell<T>(t: &Tracked<T>) -> CellVer {
    (Tracked::id(t), Tracked::version(t))
}

fn slot<T: 'static>(s: &App, id: &'static opencode_kernel::Slot<T>) -> CellVer {
    (s.kernel.slots.cell_id(id), s.kernel.slots.version(id))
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
        (a.updated, a.created, a.idle, a.viewed, a.busy, a.outcome_str(), a.archived).hash(&mut h);
    }
    h.finish()
}

fn snap_stamp(s: &App, key: &ServerKey) -> SnapStamp {
    let inbox = s.sidebar_inbox.state_untracked();
    let archived: &[SessionInfo] = inbox.archives.get(key).map_or(&[], |a| a.list.as_slice());
    SnapStamp {
        sessions: cell(&s.sessions),
        recent_page: cell(&s.recent_page),
        projects: cell(&s.projects),
        running: cell(&s.running),
        requests: cell(&s.requests),
        pending: cell(&s.pending),
        inboxes: cell(&s.inboxes),
        settings: cell(&s.settings),
        new_worktree: slot(s, &crate::new_worktree::NEW_WORKTREE),
        permission_sent: slot(s, &crate::permission::PERMISSION_SENT),
        menus: slot(s, &crate::session_menu::MENUS),
        project_sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
        unread_gen: crate::session_menu::unread::current_generation(),
        branches: Tracked::untracked(&s.sidebar_inbox.branches).version(),
        asked_hash: hash_asked(&inbox.asked),
        archived_hash: hash_archived(archived),
        servers_ver: crate::servers::runtime::version(),
    }
}

/// Snapshots this server's Inbox rows before leaving checkout, for multi-server Inbox rendering.
/// Skips rebuilding when every tracked input for the checked-out server matches the last snapshot.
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
        app.sessions
            .iter()
            .filter(|i| i.parent.is_none())
            .chain(app.inbox_archived().iter().filter(|a| app.session(&a.id).is_none()))
            .map(|i| {
                let (status, since) = app.inbox_status(i);
                let project = resolver.resolve(app, i);
                let worktree = is_worktree(project, &i.directory);
                let session = SessionInfo { updated: app.recent_page.active_ms(i), ..i.clone() };
                Row { session, status, since, project: project.cloned(), worktree, branch: None }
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
        inbox.servers.sort_by_key(|(k, _)| order.iter().position(|o| o == k));
        inbox.snap_stamps.retain(|k, _| order.contains(k));
        inbox.servers_order_ver = Some(stamp.servers_ver);
    }
    inbox.snap_stamps.insert(key, stamp);
}
