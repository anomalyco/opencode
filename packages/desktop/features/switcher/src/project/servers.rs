//! The location dialog across servers (`new-session/project/controller.ts`, `selector.tsx`,
//! `location/dialog.tsx`): once more than one server is listed, its projects are every ready
//! server's, used ones first then by recent activity, each tagged with its server unless it's the
//! app's own; a query also matches a server's name; and Add project first asks which server
//! (the Servers step). Picking another server's project moves the new session there.

use std::collections::HashMap;

use opencode_i18n::t;
use opencode_kit::model::{Project, project_git};
use opencode_kit::servers::ServerKey;
use rune::{El, Icon, TextStyle, icon, row, text};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::Pal;

use super::{ProjectSwitcherHost, QueryMatcher, RowKind, StepMode, SwitcherRow, same_directory};
use crate::folder_name;

/// How a server's row and tag mark it (`PromptServer.kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The app's own: no tag, the monitor.
    Current,
    /// Added by address: the globe.
    Remote,
    /// A plugin's (WSL, SSH): the terminal.
    Plugin,
}

/// A ready server, as the dialog lists it.
#[derive(Clone, Debug)]
pub struct Listed {
    pub key: ServerKey,
    pub name: String,
    /// "This computer" beside the app's own.
    pub hint: Option<String>,
    pub kind: Kind,
    /// The server's home folder to pin, once known and while the experiment is on.
    pub home: Option<String>,
    pub used: Vec<Project>,
    pub others: Vec<Project>,
    /// Each drilled project's worktrees.
    pub worktrees: HashMap<String, Vec<String>>,
    pub checkout_branch: Option<(String, String)>,
}

fn projects_eq(a: &[Project], b: &[Project]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.id == y.id
                && x.name == y.name
                && x.directory == y.directory
                && x.active == y.active
                && x.icon == y.icon
        })
}

impl PartialEq for Listed {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
            && self.name == other.name
            && self.hint == other.hint
            && self.kind == other.kind
            && self.home == other.home
            && self.checkout_branch == other.checkout_branch
            && self.worktrees == other.worktrees
            && projects_eq(&self.used, &other.used)
            && projects_eq(&self.others, &other.others)
    }
}

impl Eq for Listed {}

impl Listed {
    pub fn project(&self, id: &str) -> Option<&Project> {
        self.used.iter().chain(&self.others).find(|p| p.id == id)
    }
}

pub(super) fn drilled_project(mode: &StepMode) -> Option<&str> {
    match mode {
        StepMode::Worktrees { project, .. } | StepMode::Branches { project, .. } => Some(project.as_str()),
        _ => None,
    }
}

/// The ready servers that aren't down, read through the host when more than one is listed
/// (`controller.ts:48-64`); none with one server.
pub fn read(host: &mut dyn ProjectSwitcherHost) -> Vec<Listed> {
    let drilled = host.project_switcher().mode().and_then(drilled_project).map(str::to_owned);
    host.read_listed_servers(drilled.as_deref())
}

/// Reads listed servers and returns a cached stamp only when the pre- and post-read stamps agree,
/// so a concurrent update (for example from a background worker) forces the next poll to refresh.
pub(super) fn read_stamped(host: &mut dyn ProjectSwitcherHost, drilled: Option<&str>, pre: Option<u64>) -> (Vec<Listed>, Option<u64>) {
    let next = host.read_listed_servers(drilled);
    let post = host.listed_servers_stamp(drilled);
    (next, pre.filter(|_| pre == post))
}

/// Each poll while the dialog is open: what each server lists now.
pub fn poll(host: &mut dyn ProjectSwitcherHost) -> bool {
    let drilled = {
        let Some(open) = host.project_switcher().state.open_state() else {
            return false;
        };
        drilled_project(&open.mode).map(str::to_owned)
    };
    let pre = host.listed_servers_stamp(drilled.as_deref());
    if pre.is_some() && host.project_switcher().state.open_state().is_some_and(|open| open.servers_stamp.get() == pre) {
        return false;
    }
    let (next, next_stamp) = read_stamped(host, drilled.as_deref(), pre);
    if next.as_slice() == host.project_switcher().servers() {
        if let Some(open) = host.project_switcher().state.open_state() {
            open.servers_stamp.set(next_stamp);
        }
        return false;
    }
    let Some(open) = host.project_switcher_mut().state.open_state_mut() else {
        return false;
    };
    open.servers = next;
    open.servers_stamp.set(next_stamp);
    true
}

/// The server step's rows (`serverEntries`).
pub fn server_rows(host: &dyn ProjectSwitcherHost, q: &str) -> Vec<SwitcherRow> {
    let mut matcher = QueryMatcher::new(q);
    host.project_switcher()
        .servers()
        .iter()
        .filter(|l| matcher.matches_any(&[&l.name]))
        .map(|l| SwitcherRow {
            key: format!("server:{}", l.key),
            title: l.name.clone(),
            subtitle: l.hint.clone().unwrap_or_default(),
            section: "Servers",
            kind: RowKind::Server { key: l.key.clone() },
        })
        .collect()
}

/// The projects step across servers: top actions, then every project in one flat list.
pub fn project_rows(host: &dyn ProjectSwitcherHost, q: &str) -> Vec<SwitcherRow> {
    let mut matcher = QueryMatcher::new(q);
    let listed = host.project_switcher().servers();
    let mut all: Vec<(&Listed, &Project, bool)> = Vec::new();
    for l in listed {
        all.extend(l.used.iter().map(|p| (l, p, true)));
        all.extend(l.others.iter().map(|p| (l, p, false)));
    }
    // Used first, then by recent activity (`selector.tsx:60-66`).
    all.sort_by(|a, b| b.2.cmp(&a.2).then(b.1.active.cmp(&a.1.active)));
    let mut out = Vec::with_capacity(all.len() + 1 + listed.len());
    push_project_action_rows(host, &mut out, &mut matcher);
    out.extend(
        all.into_iter()
            .filter(|(l, p, _)| !opencode_kit::project::with_project_scope(l.key.as_str(), || shown_as_home(l.home.as_deref(), p)))
            .filter(|(l, p, _)| matcher.matches_any(&[&p.name, &p.directory, if l.kind == Kind::Current { "" } else { &l.name }]))
            .map(|(l, p, used)| {
                let drillable = opencode_kit::project::with_project_scope(l.key.as_str(), || project_git(&p.id))
                    || l.worktrees.get(&p.id).is_some_and(|w| !w.is_empty());
                build_project_row(p, format!("project:{}:{}", l.key, p.directory), used, drillable, Some(l.key.clone()))
            }),
    );
    out
}

pub(super) fn build_project_row(p: &Project, key: String, used: bool, drillable: bool, server: Option<ServerKey>) -> SwitcherRow {
    SwitcherRow {
        key,
        title: p.name.clone(),
        subtitle: p.directory.clone(),
        section: "Projects",
        kind: RowKind::Project { id: p.id.clone(), directory: p.directory.clone(), used, drillable, server },
    }
}

/// The checkout and New worktree, then the worktrees (`dialog.tsx:156-173`).
pub(super) fn build_worktree_rows(project: &Project, dirs: impl IntoIterator<Item = String>, server: Option<ServerKey>) -> Vec<SwitcherRow> {
    let (id, root) = (&project.id, &project.directory);
    let main = SwitcherRow {
        key: format!("wt:main:{id}"),
        title: project.name.clone(),
        subtitle: root.clone(),
        section: "Worktrees",
        kind: RowKind::Worktree { project_id: id.clone(), directory: root.clone(), main: true, server: server.clone() },
    };
    let create = SwitcherRow {
        key: format!("wt:create:{id}"),
        title: t!("workspace.new").into(),
        subtitle: t!("session.new.workspace.new.tooltip").into(),
        section: "Worktrees",
        kind: RowKind::Create { project_id: id.clone(), directory: root.clone(), server: server.clone() },
    };
    let worktrees = dirs.into_iter().map(|dir| SwitcherRow {
        key: format!("wt:{dir}"),
        title: folder_name(&dir),
        subtitle: dir.clone(),
        section: "Worktrees",
        kind: RowKind::Worktree { project_id: id.clone(), directory: dir, main: false, server: server.clone() },
    });
    [main, create].into_iter().chain(worktrees).collect()
}

pub(super) fn push_project_action_rows(host: &dyn ProjectSwitcherHost, out: &mut Vec<SwitcherRow>, matcher: &mut QueryMatcher) {
    out.push(SwitcherRow {
        key: "+add".into(),
        title: t!("session.new.project.add").into(),
        subtitle: String::new(),
        section: "Actions",
        kind: RowKind::Add,
    });
    let title = t!("rune.location.home");
    let listed = host.project_switcher().servers();
    if listed.is_empty() {
        if let Some(home) = host.home_folder() && matcher.matches_any(&[title, &home]) {
            out.push(home_row(home.into_owned(), None));
        }
        return;
    }
    for l in listed {
        let Some(home) = &l.home else { continue };
        let server_name = if l.kind == Kind::Current { "" } else { l.name.as_str() };
        if matcher.matches_any(&[title, home, server_name]) {
            out.push(home_row(home.clone(), Some(l.key.clone())));
        }
    }
}

pub(super) fn home_row(directory: String, server: Option<ServerKey>) -> SwitcherRow {
    let key = match &server {
        Some(k) => format!("home:{k}"),
        None => "home".into(),
    };
    SwitcherRow {
        key,
        title: t!("rune.location.home").into(),
        subtitle: directory.clone(),
        section: "Actions",
        kind: RowKind::Home { directory, server },
    }
}

/// The active server's `Home` row, when present, so pressing Enter with no matching project stays
/// on the active server instead of switching to the first listed server's `Home`.
pub(super) fn active_home<'a>(host: &dyn ProjectSwitcherHost, rows: &'a [SwitcherRow]) -> Option<&'a SwitcherRow> {
    let active = host.active_server();
    rows.iter().find(|r| matches!(&r.kind, RowKind::Home { server, .. } if server.as_ref().is_none_or(|k| *k == active)))
}

/// Whether the pinned home row stands in for `p`. A Git home keeps its own row, for its worktrees.
pub(super) fn shown_as_home(home: Option<&str>, p: &Project) -> bool {
    home.is_some_and(|home| same_directory(home, &p.directory)) && !project_git(&p.id)
}

fn find_server<'a>(host: &'a dyn ProjectSwitcherHost, server: &ServerKey) -> Option<&'a Listed> {
    host.project_switcher().servers().iter().find(|l| l.key == *server)
}

/// A drilled project's checkout, New worktree and worktrees, on its server.
pub fn worktree_rows(host: &dyn ProjectSwitcherHost, server: &ServerKey, pid: &str) -> Vec<SwitcherRow> {
    let Some(l) = find_server(host, server) else { return Vec::new() };
    let Some(project) = l.project(pid) else { return Vec::new() };
    let dirs = l.worktrees.get(&project.id).into_iter().flatten().cloned();
    build_worktree_rows(project, dirs, Some(server.clone()))
}

/// A project of `server`'s: the dialog's project for the badge and the worktree check.
pub fn project<'a>(host: &'a dyn ProjectSwitcherHost, server: &ServerKey, id: &str) -> Option<&'a Project> {
    find_server(host, server).and_then(|l| l.project(id))
}

/// `ServerTag`: a subtle badge with the server's icon and name, for any server but the app's own
/// (`dialog.tsx:540-552`, `.new-session-location-tag`).
pub fn tag(host: &dyn ProjectSwitcherHost, p: &Pal, server: &ServerKey) -> Option<El> {
    let l = find_server(host, server).filter(|l| l.kind != Kind::Current)?;
    Some(
        row()
            .key("tag")
            .h(16.0)
            .max_w(160.0)
            .px(4.0)
            .gap(3.0)
            .radius(2.0)
            .center_y()
            .fill(p.layer3)
            .child(icon(glyph(l.kind), 12.0).color(p.muted))
            .child(text(l.name.clone()).font(TextStyle::new(11.0, 530.0).lh(16.0).tracking(0.05)).color(p.muted).truncate().shrink().min_w(0.0)),
    )
}

/// `serverIcon`.
pub fn glyph(kind: Kind) -> &'static Icon {
    match kind {
        Kind::Current => &ic::MONITOR,
        Kind::Plugin => &ic::TERMINAL,
        Kind::Remote => &ic::GLOBE,
    }
}

/// The server's kind, for its row's glyph.
pub fn kind(host: &dyn ProjectSwitcherHost, server: &ServerKey) -> Kind {
    find_server(host, server).map_or(Kind::Current, |l| l.kind)
}
