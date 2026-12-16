//! The Customize sidebar (Settings › Experimental › Organize vertical sidebar, Customize;
//! `sidebar-customized.tsx`): a Sessions header with View options and New session, then the open
//! tabs and the server's sessions grouped, sorted and filtered (`grouping`), each group's tabs under
//! its header and its other sessions after them, five at a time (ten in one ungrouped list).
//!
//! The tabs are every server's; the sessions that aren't open are those of the server the window
//! works against.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kernel::Slot;
use rune_kit::shell::TabBreak;
use rustc_hash::FxHashMap;

use super::grouping::{self as m, Group, Grouping, Kind, Row, Status, ViewState};
use super::rows::{HEADER, Lead, SessionRow, ghost_button, group_header, session_row};
use super::*;
use crate::popup::MenuButton as _;
use crate::view::tab_strip::Sections;

/// Rows a group's footer shows before Show more, and in one ungrouped list (`RECENT_STEP`,
/// `RECENT_STEP_UNGROUPED`).
const STEP: usize = 5;
const STEP_UNGROUPED: usize = 10;

type CellVer = (u64, u64);

#[derive(PartialEq, Eq)]
struct CustomizeStamp {
    source: CellVer,
    sessions: ((u8, u64, u64), u64, u64),
    route: CellVer,
    settings_open: bool,
    tabs: CellVer,
    projects: CellVer,
    project_state: CellVer,
    project_closed: CellVer,
    checkout: CellVer,
    running: CellVer,
    requests: CellVer,
    pending: CellVer,
    inboxes: CellVer,
    sidebar_inbox: CellVer,
    settings: CellVer,
    strip_motion: CellVer,
    permission_sent: CellVer,
    new_worktree: CellVer,
    menus: CellVer,
    session_states: CellVer,
    launch: CellVer,
    servers_ver: u64,
    servers_runtime_ver: u64,
    servers_health_ver: u64,
    sidecar_stamp: u64,
    local_server_ver: u64,
    snaps_digest: u64,
    parked_nav_stamp: u64,
    plugin_servers_ver: u64,
    home_store_ver: u64,
    project_sandboxes_ver: u64,
    unread_gen: u64,
    prefs_gen: u64,
    locale: &'static str,
}

#[derive(Clone, Copy)]
enum ProjectRef {
    None,
    Active(usize),
    ParkedTab(usize),
}

/// Owned index-backed counterpart to a Customize row's backing tab, server, session, and project.
struct CachedItem {
    tab: Option<usize>,
    server: opencode_kit::servers::ServerKey,
    session_idx: Option<usize>,
    project: ProjectRef,
}

#[derive(Clone)]
struct CustomizeSnapshot {
    visible_servers: usize,
    server_opts: Rc<[(String, String)]>,
    rows: Rc<[Row]>,
    items: Rc<[CachedItem]>,
    groups: Rc<[Group]>,
    listed: Rc<[usize]>,
    filter_projects: Rc<[(String, String)]>,
    unread_ids: Rc<[String]>,
    tab_to_row: Rc<FxHashMap<usize, usize>>,
    visible_entries: Rc<[VisibleEntry]>,
    visible_uids: Rc<[String]>,
}

struct CachedCustomize {
    stamp: CustomizeStamp,
    snap: CustomizeSnapshot,
}

#[derive(Default)]
pub(crate) struct CustomizeViewCache(RefCell<Option<CachedCustomize>>);

/// Per-window untracked memo slot for `Organize::Customize` grouped rows and visible order.
pub(crate) static CUSTOMIZE_VIEW_CACHE: Slot<CustomizeViewCache> = Slot::new();

#[inline]
fn tracked<T>(t: &rune::Tracked<T>) -> CellVer {
    let _ = &**t;
    (rune::Tracked::id(t), rune::Tracked::version(t))
}

#[inline]
fn slot<T: 'static>(s: &App, k: &'static Slot<T>) -> CellVer {
    let _ = s.kernel.slots.get(k);
    (s.kernel.slots.cell_id(k), s.kernel.slots.version(k))
}

#[inline]
fn proj_idx(projects: &[model::Project], by_id: &FxHashMap<&str, usize>, p: &model::Project) -> Option<usize> {
    by_id
        .get(p.id.as_str())
        .copied()
        .filter(|&idx| projects.get(idx).is_some_and(|x| std::ptr::eq(x, p)))
        .or_else(|| projects.iter().position(|x| std::ptr::eq(x, p)))
}

#[inline]
fn item_session<'a>(sessions: &'a [SessionInfo], it: &CachedItem) -> Option<&'a SessionInfo> {
    it.session_idx.and_then(|idx| sessions.get(idx))
}

#[inline]
fn item_project<'a>(
    s: &'a App,
    projects: &'a [model::Project],
    tabs: &'a [crate::tabs::Tab],
    it: &CachedItem,
) -> Option<&'a model::Project> {
    match it.project {
        ProjectRef::None => None,
        ProjectRef::Active(idx) => projects.get(idx),
        ProjectRef::ParkedTab(tab_idx) => tabs.get(tab_idx).and_then(|t| s.checkout.project(&t.server, &t.id)),
    }
}

/// The rows (`rows` memo, `sidebar-customized.tsx:178-286`): the open tabs in their order, then
/// the server's root sessions (and its subagents, when shown) that no tab holds.
fn gather(s: &App, show_subagents: bool) -> (Vec<Row>, Vec<CachedItem>) {
    let current = if s.settings_open() { None } else { s.current_tab() };
    let here = crate::servers::runtime::active(s).clone();
    let sessions = rune::Tracked::untracked(&s.sessions);
    let projects = rune::Tracked::untracked(&s.projects);
    let sess_by_id: FxHashMap<&str, usize> = sessions.iter().enumerate().map(|(i, info)| (info.id.as_str(), i)).collect();
    let proj_by_id: FxHashMap<&str, usize> = projects.iter().enumerate().map(|(i, p)| (p.id.as_str(), i)).collect();
    let mut rows = vec![];
    let mut items = vec![];
    for (order, t) in s.tabs.iter().enumerate() {
        if !s.tab_in_strip(t) {
            continue;
        }
        let uid = t.uid();
        let face = crate::view::tab_strip::face(s, t);
        let session_idx = (t.server == here && !t.is_draft()).then(|| sess_by_id.get(t.id.as_str()).copied()).flatten();
        let session = session_idx.and_then(|idx| sessions.get(idx));
        let project = match face.project {
            None => ProjectRef::None,
            Some(_) if t.server != here => ProjectRef::ParkedTab(order),
            Some(p) => proj_idx(projects, &proj_by_id, p).map_or(ProjectRef::None, ProjectRef::Active),
        };
        let key = if t.is_draft() { uid.clone() } else { super::state::key(t.server.as_str(), &t.id) };
        rows.push(Row {
            key,
            server: t.server.as_str().to_owned(),
            project: face.project.map(|p| p.id.clone()),
            open: true,
            active: current.as_deref() == Some(uid.as_str()),
            parent: None,
            status: if t.is_draft() { Status::Idle } else { m::status_of(s.tab_status_of(t)) },
            // A draft has no session yet. Treat it as the newest row so a new session
            // sorts first in its group under Updated/Created ordering (Manual uses
            // `order` and is unchanged); #66968.
            updated: if t.is_draft() { i64::MAX } else { session.map_or(0, |i| s.recent_page.active_ms(i)) },
            created: if t.is_draft() { i64::MAX } else { session.map_or(0, |i| i.created) },
            order,
        });
        items.push(CachedItem { tab: Some(order), server: t.server.clone(), session_idx, project });
    }
    let open: HashSet<String> = rows.iter().map(|r| r.key.clone()).collect();
    if crate::servers::registry::is_hidden(s, &here) {
        return (rows, items);
    }
    for (session_idx, info) in sessions.iter().enumerate() {
        if info.is_archived() || crate::view::is_automation(&info.title) {
            continue;
        }
        if info.parent.is_some() && !show_subagents {
            continue;
        }
        let key = super::state::key(here.as_str(), &info.id);
        if open.contains(&key) {
            continue;
        }
        let project = s.project_for_session(info);
        let active = !s.settings_open() && *s.route == Route::here(info.id.to_string());
        if info.parent.is_some()
            && !active
            && s.ancestors(&info.id).skip(1).any(|a| s.session_untracked(a).is_some_and(|p| p.is_archived()))
        {
            continue;
        }
        // A closed project's recent sessions stay out of the list until used again (`opencode#69108`).
        if project.is_some_and(|p| s.is_project_closed(&p.id)) && !active {
            continue;
        }
        let project_ref = project.and_then(|p| proj_idx(projects, &proj_by_id, p)).map_or(ProjectRef::None, ProjectRef::Active);
        rows.push(Row {
            key,
            server: here.as_str().to_owned(),
            project: project.map(|p| p.id.clone()),
            open: false,
            active,
            parent: info.parent.as_deref().map(|p| super::state::key(here.as_str(), p)),
            status: m::status_of(s.session_row_status(info)),
            updated: s.recent_page.active_ms(info),
            created: info.created,
            order: 0,
        });
        items.push(CachedItem { tab: None, server: here.clone(), session_idx: Some(session_idx), project: project_ref });
    }
    (rows, items)
}

/// What a section's footer is (`SectionFooter`): the group's other sessions, or the one current
/// session a collapsed group keeps showing.
enum Footer<'g> {
    Group(&'g Group),
    Row(usize),
}

/// A section's shape (`SectionPlan`): its header, its open tabs and its footer.
struct Plan<'g> {
    key: String,
    header: Option<(&'g Group, bool)>,
    tabs: Vec<usize>,
    hide_avatars: bool,
    footer: Option<Footer<'g>>,
}

fn active_recent(rows: &[Row], g: &Group) -> Option<usize> {
    g.rows.iter().copied().find(|&i| rows[i].active && !rows[i].open)
}

fn leaf_plan<'g>(rows: &[Row], items: &[CachedItem], g: &'g Group) -> Plan<'g> {
    Plan {
        key: g.key.clone(),
        header: (g.kind != Kind::All).then_some((g, false)),
        tabs: g.rows.iter().filter(|&&i| rows[i].open && (!g.collapsed || rows[i].active)).filter_map(|&i| items[i].tab).collect(),
        hide_avatars: g.kind == Kind::Project,
        footer: if g.collapsed { active_recent(rows, g).map(Footer::Row) } else { Some(Footer::Group(g)) },
    }
}

/// `plans`: a leaf group's one section; a Server → Project server's title above its projects'
/// sections, or, collapsed, with only the current tab and session under it.
fn plans<'g>(rows: &[Row], items: &[CachedItem], groups: &'g [Group]) -> Vec<Plan<'g>> {
    groups
        .iter()
        .flat_map(|g| match &g.children {
            None => vec![leaf_plan(rows, items, g)],
            Some(children) if !g.collapsed => std::iter::once(Plan { key: g.key.clone(), header: Some((g, true)), tabs: vec![], hide_avatars: false, footer: None }).chain(children.iter().map(|c| leaf_plan(rows, items, c))).collect(),
            Some(children) => {
                let active = children.iter().find(|c| c.rows.iter().any(|&i| rows[i].active));
                vec![Plan {
                    key: g.key.clone(),
                    header: Some((g, true)),
                    tabs: active.map(|c| c.rows.iter().filter(|&&i| rows[i].active && rows[i].open).filter_map(|&i| items[i].tab).collect()).unwrap_or_default(),
                    hide_avatars: false,
                    footer: active.and_then(|c| active_recent(rows, c)).map(Footer::Row),
                }]
            }
        })
        .collect()
}

/// Walks a row's parents among the listed rows: its top ancestor and how deep it is.
fn anchor(rows: &[Row], by_key: &HashMap<&str, usize>, mut i: usize) -> (usize, usize) {
    let mut depth = 0;
    while let Some(&parent) = rows[i].parent.as_deref().and_then(|p| by_key.get(p)) {
        if depth > rows.len() {
            break;
        }
        i = parent;
        depth += 1;
    }
    (i, depth)
}

/// Row indices under a section's open tabs (their subagents), in rendered order.
fn tab_child_indices(rows: &[Row], items: &[CachedItem], by_key: &HashMap<&str, usize>, plan: &Plan) -> Vec<usize> {
    let Some(Footer::Group(g)) = plan.footer else { return vec![] };
    g.rows
        .iter()
        .copied()
        .filter(|&i| {
            let (top, _) = anchor(rows, by_key, i);
            top != i && rows[top].open && items[i].session_idx.is_some()
        })
        .collect()
}

/// Row indices in a group's footer (capped by `limit`, keeping each shown top-level row's
/// subagents directly after it) plus whether a Show more button follows.
fn footer_indices(s: &App, rows: &[Row], items: &[CachedItem], by_key: &HashMap<&str, usize>, g: &Group) -> (Vec<usize>, usize, usize, bool) {
    let footer: Vec<usize> = g.rows.iter().copied().filter(|&i| !rows[anchor(rows, by_key, i).0].open).collect();
    let top: Vec<usize> = footer.iter().copied().filter(|&i| anchor(rows, by_key, i).0 == i).collect();
    let step = if g.kind == Kind::All { STEP_UNGROUPED } else { STEP };
    let limit = s.project_state.customize.limits.get(&g.key).copied().unwrap_or(step);
    let shown: HashSet<usize> = top.iter().copied().take(limit).collect();
    let indices: Vec<usize> = footer
        .iter()
        .copied()
        .filter(|&i| shown.contains(&anchor(rows, by_key, i).0) && items[i].session_idx.is_some())
        .collect();
    (indices, limit, step, top.len() > limit)
}

/// One visible row in `Organize::Customize` in rendered top-to-bottom order (for sidebar multi-select).
#[derive(Clone)]
pub(super) struct VisibleEntry {
    pub key: String,
    pub server: opencode_kit::servers::ServerKey,
    pub session_id: Option<String>,
    pub tab_uid: Option<String>,
    pub active: bool,
    pub archivable: bool,
}

fn collect_visible(s: &App, rows: &[Row], items: &[CachedItem], groups: &[Group], listed: &[usize]) -> (Vec<VisibleEntry>, Vec<String>) {
    let sessions = rune::Tracked::untracked(&s.sessions);
    let by_key: HashMap<&str, usize> = listed.iter().map(|&i| (rows[i].key.as_str(), i)).collect();
    let plans = plans(rows, items, groups);
    let current = if s.settings_open() { None } else { s.current_tab() };
    let mut entries = Vec::new();
    let mut uids = Vec::new();
    let push_row = |entries: &mut Vec<VisibleEntry>, uids: &mut Vec<String>, i: usize| {
        if let Some(info) = item_session(sessions, &items[i]) {
            uids.push(crate::tabs::session_uid(&items[i].server, &info.id));
            entries.push(VisibleEntry {
                key: format!("row:{}", rows[i].key),
                server: items[i].server.clone(),
                session_id: Some(info.id.to_string()),
                tab_uid: None,
                active: rows[i].active,
                archivable: info.parent.is_none(),
            });
        }
    };
    for plan in &plans {
        for &tab_idx in &plan.tabs {
            if let Some(tab) = s.tabs.get(tab_idx) {
                let uid = tab.uid();
                uids.push(uid.clone());
                entries.push(VisibleEntry {
                    key: format!("tab:{uid}"),
                    server: tab.server.clone(),
                    session_id: (!tab.is_draft()).then(|| tab.id.clone()),
                    active: current.as_deref() == Some(uid.as_str()),
                    tab_uid: Some(uid),
                    archivable: !tab.is_draft(),
                });
            }
        }
        if !plan.tabs.is_empty() {
            for i in tab_child_indices(rows, items, &by_key, plan) {
                push_row(&mut entries, &mut uids, i);
            }
        }
        match plan.footer {
            Some(Footer::Group(g)) => {
                let (indices, ..) = footer_indices(s, rows, items, &by_key, g);
                for i in indices {
                    push_row(&mut entries, &mut uids, i);
                }
            }
            Some(Footer::Row(i)) => push_row(&mut entries, &mut uids, i),
            None => {}
        }
    }
    (entries, uids)
}

fn build_snapshot(s: &App) -> CustomizeSnapshot {
    let servers = crate::servers::registry::visible(s);
    let visible_servers = servers.len();
    let server_opts: Rc<[(String, String)]> = servers
        .iter()
        .map(|e| (e.key().as_str().to_owned(), crate::servers::registry::label(&e.conn)))
        .collect::<Vec<_>>()
        .into();
    let st = &s.project_state.customize;
    // The server groupings only separate anything with a second server; the saved choice
    // returns with it.
    let grouping = if visible_servers > 1 || !st.grouping.by_server() { st.grouping } else { Grouping::Project };
    let (rows, items) = gather(s, st.show.subagents);
    let groups = m::view(&rows, &ViewState { grouping, ordering: st.ordering, show: st.show, filters: &st.filters, collapsed: &st.collapsed });
    let listed: Vec<usize> = groups
        .iter()
        .flat_map(|g| g.children.iter().flatten().chain(std::iter::once(g)))
        .flat_map(|g| g.rows.iter().copied())
        .collect();
    let (visible_entries, visible_uids) = collect_visible(s, &rows, &items, &groups, &listed);
    let sessions = rune::Tracked::untracked(&s.sessions);
    let projects_slice = rune::Tracked::untracked(&s.projects);
    let tabs_slice = rune::Tracked::untracked(&s.tabs);
    let mut seen_projects: HashSet<&str> = HashSet::new();
    let mut filter_projects: Vec<(String, String)> = Vec::new();
    for it in &items {
        if let Some(proj) = item_project(s, projects_slice, tabs_slice, it)
            && seen_projects.insert(proj.id.as_str())
        {
            filter_projects.push((proj.id.clone(), proj.name.clone()));
        }
    }
    let here = s.checkout.active_untracked();
    let unread_ids: Vec<String> = listed
        .iter()
        .filter_map(|&i| {
            item_session(sessions, &items[i])
                .filter(|ses| items[i].server == *here && (ses.unread() || crate::session_menu::unread::manual(s, here, &ses.id)))
                .map(|ses| ses.id.to_string())
        })
        .collect();
    let tab_to_row: FxHashMap<usize, usize> = items
        .iter()
        .enumerate()
        .filter_map(|(row_idx, it)| it.tab.map(|tab_idx| (tab_idx, row_idx)))
        .collect();
    CustomizeSnapshot {
        visible_servers,
        server_opts,
        rows: Rc::from(rows),
        items: Rc::from(items),
        groups: Rc::from(groups),
        listed: Rc::from(listed),
        filter_projects: Rc::from(filter_projects),
        unread_ids: Rc::from(unread_ids),
        tab_to_row: Rc::new(tab_to_row),
        visible_entries: Rc::from(visible_entries),
        visible_uids: Rc::from(visible_uids),
    }
}

/// Per-window cached Customize projection touching every tracked dependency up front so Rune's
/// `sidebar-contents` region invalidation set matches cache invalidation identically.
fn cached_snapshot(s: &App) -> CustomizeSnapshot {
    let _ = &s.project_state.customize;
    let stamp = CustomizeStamp {
        source: tracked(&s.source),
        sessions: (
            super::list_stamp::stamp(s, crate::tabs::actions::NavSurface::Customize),
            crate::view::tab_strip::open_tabs_sessions_stamp(s, false),
            crate::view::inbox::drafts_restore_stamp(s),
        ),
        route: tracked(&s.route),
        settings_open: s.settings_open(),
        tabs: tracked(&s.tabs),
        projects: tracked(&s.projects),
        project_state: (s.project_state.state_id(), s.project_state.state_version()),
        project_closed: tracked(&s.project_state.closed),
        checkout: tracked(s.checkout.tracked()),
        running: tracked(&s.running),
        requests: tracked(&s.requests),
        pending: tracked(&s.pending),
        inboxes: tracked(&s.inboxes),
        sidebar_inbox: tracked(s.sidebar_inbox.state_tracked()),
        settings: tracked(&s.settings),
        strip_motion: slot(s, &crate::tabs::strip_motion::STRIP_MOTION),
        permission_sent: slot(s, &crate::permission::PERMISSION_SENT),
        new_worktree: slot(s, &crate::new_worktree::NEW_WORKTREE),
        menus: slot(s, &crate::session_menu::MENUS),
        session_states: (rune::Tracked::id(&s.services.session_states), rune::Tracked::version(&s.services.session_states)),
        launch: (rune::Tracked::id(&s.launch), rune::Tracked::version(&s.launch)),
        servers_ver: crate::servers::version(),
        servers_runtime_ver: crate::servers::runtime::version(),
        servers_health_ver: crate::servers::health::version(),
        sidecar_stamp: crate::servers::runtime::sidecar_stamp(),
        local_server_ver: crate::servers::local_server_version(),
        snaps_digest: crate::servers::runtime::snaps_digest(s),
        parked_nav_stamp: s.checkout.parked_nav_stamp(s),
        plugin_servers_ver: crate::plugin_host::server_sources::version(),
        home_store_ver: crate::projects::home::store_version(),
        project_sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
        unread_gen: crate::session_menu::unread::current_generation(),
        prefs_gen: crate::session_menu::preferences::current_generation(),
        locale: opencode_i18n::locale().id(),
    };
    let build = || {
        let _paused = rune::tracked::Paused::new();
        build_snapshot(s)
    };
    if let Some(cache) = s.kernel.slots.try_untracked(&CUSTOMIZE_VIEW_CACHE) {
        if let Some(prev) = cache.0.borrow().as_ref()
            && prev.stamp == stamp
        {
            return prev.snap.clone();
        }
        let snap = build();
        *cache.0.borrow_mut() = Some(CachedCustomize { stamp, snap: snap.clone() });
        snap
    } else {
        build()
    }
}

/// Visible entries for `Organize::Customize` in exact top-to-bottom rendered order.
pub(super) fn visible_entries(s: &App) -> Vec<VisibleEntry> {
    cached_snapshot(s).visible_entries.to_vec()
}

/// Visible session and draft UIDs for `Organize::Customize` in exact top-to-bottom rendered order
/// (shared with `customized()` and `App::nav_order()`).
pub(crate) fn visible_uids(s: &App) -> Vec<String> {
    cached_snapshot(s).visible_uids.to_vec()
}

/// The Customize list in the sidebar's list slot.
pub(crate) fn customized(s: &App, p: &Pal) -> El {
    let snap = cached_snapshot(s);
    let st = &s.project_state.customize;
    let sessions = rune::Tracked::untracked(&s.sessions);
    let projects_slice = rune::Tracked::untracked(&s.projects);
    let tabs_slice = rune::Tracked::untracked(&s.tabs);
    let (rows, items, groups, listed) = (&*snap.rows, &*snap.items, &*snap.groups, &*snap.listed);
    let by_key: HashMap<&str, usize> = listed.iter().map(|&i| (rows[i].key.as_str(), i)).collect();
    let group_of: HashMap<usize, &Group> = groups.iter().flat_map(|g| g.children.iter().flatten().chain(std::iter::once(g))).flat_map(|g| g.rows.iter().map(move |&i| (i, g))).collect();
    let ctx = Ctx {
        s,
        p,
        rows,
        items,
        sessions,
        projects: projects_slice,
        tabs: tabs_slice,
        by_key: &by_key,
        group_of: &group_of,
        tab_to_row: &snap.tab_to_row,
        visible_servers: snap.visible_servers,
    };

    let mut list = col().key("customize-sections").w_full().pt(4.0).child(ctx.sections(&plans(rows, items, groups)));
    let filtered = st.filters.count() > 0;
    if filtered && !listed.iter().any(|&i| !rows[i].active) {
        list = list.child(no_match(p));
    }

    let header = header(s, p, Rc::clone(&snap.server_opts), Rc::clone(&snap.filter_projects), Rc::clone(&snap.unread_ids));
    let viewport = col()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .on_wheel(|s: &mut App, _, tx: &mut Tx| {
            s.preview_scroll_wheel(tx);
            false
        })
        .on_scroll_offset(crate::view::tab_preview::watch_scroll(s, crate::view::tab_preview::ScrollSurface::Customize));
    let scroll = session_view::scroller::scroller("customize-scroll").build::<App>(p, viewport, list);
    col().key("customize").w_full().grow(1.0).shrink().min_h(0.0).child(header).child(scroll)
}

/// The Sessions header (`sidebar-customized.tsx:675-697`): its label, View options and New session.
fn header(s: &App, p: &Pal, servers: Rc<[(String, String)]>, projects: Rc<[(String, String)]>, unread: Rc<[String]>) -> El {
    let open = s.popup.open_at(super::menu::TRIGGER);
    let options = super::super::home::projects::icon_button(p, super::menu::TRIGGER, t!("sidebar.view.options"), &ic::OUTLINE_SLIDERS, open).menu_button(super::menu::TRIGGER, move |s: &mut App, tx: &mut Tx| {
        let o = super::menu::Options { servers: servers.to_vec(), projects: projects.to_vec(), can_mark_read: !unread.is_empty(), unread: unread.to_vec() };
        super::menu::open(s, o, tx)
    });
    let new = super::super::home::projects::icon_button(p, "customize-new", t!("command.session.new"), &ic::PLUS, false).on_press(|s: &mut App, tx: &mut Tx| s.new_session(tx));
    row()
        .key("customize-header")
        .w_full()
        .h(28.0)
        .pl(8.0)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .child(text(t!("sidebar.view.sessions")).font(HEADER).color(p.muted).grow(1.0).shrink().truncate())
        .child(options)
        .child(new)
}

/// "No other sessions match" and its Reset filters (`sidebar-customized.tsx:700-711`).
fn no_match(p: &Pal) -> El {
    row()
        .key("customize-no-match")
        .w_full()
        .px(8.0)
        .py(8.0)
        .gap(4.0)
        .child(text(t!("sidebar.view.noMatch")).font(UI_SMALL).color(p.faint).shrink())
        .child(
            row().key("reset").role("button").label(t!("sidebar.view.resetFilters")).focus_inset(p).hover_group().on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                s.project_state.customize.filters = Default::default();
            }).child(text(t!("sidebar.view.resetFilters")).font(UI_SMALL).color(p.faint).group_color(p.text)),
        )
}

struct Ctx<'a, 'g> {
    s: &'a App,
    p: &'a Pal,
    rows: &'a [Row],
    items: &'a [CachedItem],
    sessions: &'a [SessionInfo],
    projects: &'a [model::Project],
    tabs: &'a [crate::tabs::Tab],
    by_key: &'a HashMap<&'a str, usize>,
    group_of: &'a HashMap<usize, &'g Group>,
    tab_to_row: &'a FxHashMap<usize, usize>,
    visible_servers: usize,
}

impl Ctx<'_, '_> {
    /// The sections as official's one list has them (`sidebar-customized.tsx:481-496`,
    /// `tab-strip.tsx:1052-1073`): ONE strip of every section's open tabs, each section's header
    /// before its first tab and its other rows after its last, everything 3 apart
    /// (`tab-nav.css:179-181`). One strip, so the window's one drag names one tab, and a drag
    /// stays between its section's header and footer (`tab-strip.tsx:1205-1206`).
    ///
    /// An open tab's subagents stand after the section's tabs, not under their own tab as
    /// official's do (`tabFooter`, `sidebar-customized.tsx:522-532`): a row between two tabs
    /// would end the drag there.
    fn sections(&self, plans: &[Plan]) -> El {
        // What stands between the tabs: its key, the tab it stands before, and its height.
        let mut parts: Vec<(String, usize, El, f32)> = vec![];
        let mut indices: Vec<usize> = vec![];
        let mut bare: Vec<bool> = vec![];
        let mut labels: Vec<Option<String>> = vec![];
        for (n, plan) in plans.iter().enumerate() {
            if let Some((g, section)) = plan.header {
                // A leaf group's 28 pt row, or a section's 24 pt title 8 under what is above it.
                let h = if !section { 28.0 } else if n == 0 { 24.0 } else { 32.0 };
                parts.push((format!("head-{}", plan.key), indices.len(), self.header(g, section, n == 0), h));
            }
            bare.extend(plan.tabs.iter().map(|_| plan.hide_avatars));
            labels.extend(plan.tabs.iter().map(|&tab_idx| self.tab_label(tab_idx)));
            indices.extend(&plan.tabs);
            let (rows, h) = self.after(plan);
            if !rows.is_empty() {
                parts.push((format!("foot-{}", plan.key), indices.len(), col().key(format!("cz-foot-{}", plan.key)).w_full().gap(3.0).children(rows), h));
            }
        }
        // No open tab: the headers and rows alone, as the list's rows.
        if indices.is_empty() {
            return col().key("cz-rows").w_full().gap(3.0).children(parts.into_iter().map(|(_, _, row, _)| row));
        }
        let room: f32 = parts.iter().map(|(.., h)| h + 3.0).sum();
        let h = rune::memo::layout_with("cz-tabs-list", |r| r[3]).unwrap_or(indices.len() as f32 * 31.0 + room + 16.0);
        let breaks = parts.into_iter().map(|(key, at, row, h)| TabBreak::new(key, at, row, h)).collect();
        col().key("cz-tabs-box").w_full().h(h).child(crate::view::tab_strip::grouped_strip(self.s, self.p, "cz-tabs", &indices, Sections { breaks, bare, labels }))
    }

    /// What stands after a section's tabs: the sessions under its open tabs (their subagents),
    /// then its footer, each row 28 high (Show more 24) and 3 apart; and their height together.
    fn after(&self, plan: &Plan) -> (Vec<El>, f32) {
        let mut rows = if plan.tabs.is_empty() { vec![] } else { self.tab_children(plan) };
        let mut more = false;
        match plan.footer {
            Some(Footer::Group(g)) => {
                let (footer, button) = self.footer(g);
                rows.extend(footer);
                more = button.is_some();
                rows.extend(button);
            }
            Some(Footer::Row(i)) => rows.extend(self.session(i, true)),
            None => {}
        }
        let n = rows.len() as f32;
        let h = if rows.is_empty() { 0.0 } else { n * 28.0 + (n - 1.0) * 3.0 - if more { 4.0 } else { 0.0 } };
        (rows, h)
    }

    fn header(&self, g: &Group, section: bool, first: bool) -> El {
        let s = self.s;
        let project = (g.kind == Kind::Project)
            .then(|| self.items.iter().find_map(|it| item_project(s, self.projects, self.tabs, it).filter(|p| p.id == g.id)))
            .flatten();
        let (label, lead) = match (g.kind, project) {
            (Kind::Server, _) => (crate::servers::registry::label_of(s, &opencode_kit::servers::ServerKey::new(&g.id)), Lead::Server),
            (_, Some(proj)) => (proj.name.clone(), Lead::Project(proj)),
            _ => (t!("sidebar.view.other").to_owned(), Lead::Other),
        };
        // A group's server, or the first of its rows' servers, takes its new sessions and actions.
        let owner_server = project.map(|_| {
            let server = g.server.clone().or_else(|| g.rows.first().map(|&i| self.rows[i].server.clone())).unwrap_or_else(|| crate::servers::runtime::active(s).as_str().to_owned());
            opencode_kit::servers::ServerKey::new(&server)
        });
        let new_session = project.zip(owner_server.clone()).map(|(proj, srv)| (proj.directory.clone(), srv));
        let project_menu = project.zip(owner_server).map(|(proj, srv)| (proj.id.clone(), srv));
        // A collapsed server can own project groups rather than rows of its own.
        let hidden_draft = g.collapsed && g.rows.iter()
            .chain(g.children.iter().flatten().flat_map(|child| &child.rows))
            .any(|&i| {
                let item = &self.items[i];
                let id = item.tab.and_then(|idx| self.tabs.get(idx)).map(|t| t.id.as_str())
                    .or_else(|| item_session(self.sessions, item).map(|info| info.id.as_str()));
                id.is_some_and(|id| super::pins::session_has_draft(s, &item.server, id, self.rows[i].active))
            });
        group_header(s, self.p, &g.key, label, lead, section, first, g.collapsed, g.open, hidden_draft, new_session, project_menu)
    }

    /// The sessions under each open tab in the section: its subagents (`tabFooter`), after them.
    fn tab_children(&self, plan: &Plan) -> Vec<El> {
        tab_child_indices(self.rows, self.items, self.by_key, plan)
            .into_iter()
            .filter_map(|i| self.session(i, false))
            .collect()
    }

    /// `GroupFooter`: the group's sessions no open tab anchors, its first `limit` top-level ones
    /// with their subagents, and Show more while there are more.
    fn footer(&self, g: &Group) -> (Vec<El>, Option<El>) {
        let (indices, limit, step, has_more) = footer_indices(self.s, self.rows, self.items, self.by_key, g);
        let out: Vec<El> = indices.into_iter().filter_map(|i| self.session(i, false)).collect();
        let key = g.key.clone();
        let more = has_more.then(|| {
            ghost_button(self.p, &format!("cz-more-{}", g.key), t!("sidebar.organize.showMore"), true).on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                s.project_state.customize.limits.insert(key.clone(), limit + step);
            })
        });
        (out, more)
    }

    /// Server tag for row `i` where several servers mix: in one ungrouped list, or a project
    /// spanning servers (`showLabel`, `packages/app/src/shell/titlebar/sidebar-customized.tsx:568-579`).
    fn row_label(&self, i: usize) -> Option<String> {
        let st = &self.s.project_state.customize;
        if !st.show.server_labels || self.visible_servers < 2 {
            return None;
        }
        let group = self.group_of.get(&i).copied();
        if group.is_some_and(|g| g.kind != Kind::All && !g.spans_servers) {
            return None;
        }
        crate::servers::registry::tag_of(self.s, &self.items[i].server)
    }

    /// Trailing server label for an open tab row (`tabLabel`,
    /// `packages/app/src/shell/titlebar/sidebar-customized.tsx:954-965`).
    fn tab_label(&self, tab_idx: usize) -> Option<String> {
        let row_idx = self.tab_to_row.get(&tab_idx).copied()?;
        self.row_label(row_idx)
    }

    /// A session row (`SessionRowItem`), `flat` for a collapsed group's current one; none for a
    /// row whose session the server has not listed.
    fn session(&self, i: usize, flat: bool) -> Option<El> {
        let (row, it) = (&self.rows[i], &self.items[i]);
        let info = item_session(self.sessions, it)?;
        let group = self.group_of.get(&i).copied();
        let label = self.row_label(i);
        // Rows outside a project group carry their project's avatar; subagents follow their parent.
        let project = item_project(self.s, self.projects, self.tabs, it)
            .filter(|_| group.is_none_or(|g| g.kind != Kind::Project) && row.parent.is_none());
        let depth = if flat { 0 } else { anchor(self.rows, self.by_key, i).1 };
        Some(session_row(self.s, self.p, format!("cz-row-{}", row.key), SessionRow { server: &it.server, session: info, active: row.active, open_tab: false, label, depth, project, selection_key: Some(format!("row:{}", row.key)) }))
    }
}