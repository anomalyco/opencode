//! Navigation runtime, migration, Row layout editor, Sessions
//! list, Customize menu, and Tabs integration (`packages/app/src/shell/navigation/*`,
//! `opencode#67793`, `opencode#67795`).

pub mod archive;
pub mod customize;
pub mod drafts;
pub mod hide;
pub mod layout_editor;
pub mod list;
pub mod model;
pub(crate) mod pin_drag;
pub(crate) mod row;
pub(crate) mod row_actions;
pub mod source;
pub(crate) mod subagents;
pub mod tabs;
pub mod view_model;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_feature_settings::row_layout::RowLayout;
use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::model::SharedStr;
use opencode_kit::servers::ServerKey;

use crate::App;
pub(crate) use row_actions::{EYE_OFF, apply_hide, hide_menu, quick_hide};

pub(crate) static NEW_NAV: Slot<NavState> = Slot::new();

type CellVer = (u64, u64);

#[derive(PartialEq, Eq)]
struct NavInputStamp {
    source: CellVer,
    sessions: (u8, u64, u64),
    projects: CellVer,
    running: CellVer,
    working_jobs: CellVer,
    requests: CellVer,
    pending: CellVer,
    inboxes: CellVer,
    /// A new session's start and prompts sent (`App::run_expected`).
    run_expected: (CellVer, CellVer, CellVer),
    sidebar_inbox: CellVer,
    sidebar_inbox_branches: CellVer,
    recent_page: CellVer,
    tabs: CellVer,
    settings: CellVer,
    checkout: CellVer,
    project_closed: CellVer,
    new_nav: CellVer,
    pins: CellVer,
    sections: CellVer,
    restore: CellVer,
    permission_sent: CellVer,
    menus: CellVer,
    new_worktree: CellVer,
    servers_ver: u64,
    servers_runtime_ver: u64,
    servers_health_ver: u64,
    sidecar_stamp: u64,
    parked_nav_stamp: u64,
    plugin_servers_ver: u64,
    home_store_ver: u64,
    project_sandboxes_ver: u64,
    prefs_gen: u64,
    heard: u64,
    unread_gen: u64,
    owners_ver: u64,
    now_min: i64,
    locale: &'static str,
}

#[derive(PartialEq, Eq)]
pub(crate) struct NavCacheStamp {
    rest: NavInputStamp,
    draft_stamp: u64,
    route: CellVer,
    settings_open: bool,
}

#[derive(PartialEq, Eq)]
enum CachedRoute {
    Session(ServerKey, SharedStr),
    Draft,
    Other,
}

/// Untracked stamp covering every input that can change a collected session's inclusion,
/// `hidden_at`, `request_since`, `activity`, or working/request `status` for `hide::prune_replied`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReplyPruneStamp {
    source: CellVer,
    sessions: CellVer,
    projects: CellVer,
    running: CellVer,
    working_jobs: CellVer,
    requests: CellVer,
    pending: CellVer,
    inboxes: CellVer,
    /// A new session's start and prompts sent (`App::run_expected`).
    run_expected: (CellVer, CellVer, CellVer),
    sidebar_inbox: CellVer,
    recent_page: CellVer,
    tabs: CellVer,
    settings: CellVer,
    checkout: CellVer,
    project_closed: CellVer,
    route: CellVer,
    permission_sent: CellVer,
    new_worktree: CellVer,
    servers_ver: u64,
    servers_runtime_ver: u64,
    sidecar_stamp: u64,
    parked_nav_stamp: u64,
    plugin_servers_ver: u64,
    home_store_ver: u64,
    project_sandboxes_ver: u64,
    prefs_gen: u64,
    unread_gen: u64,
    owners_ver: u64,
    menus_unread_gen: u64,
}

pub(super) struct NavCached {
    stamp: NavCacheStamp,
    sessions_structural: CellVer,
    settings: opencode_feature_settings::new_navigation::NavigationSettings,
    route: CachedRoute,
    input: Rc<view_model::ViewInput>,
    pub(super) list: Rc<view_model::ListView>,
}

/// Post-scroll focus target queued by `Home` / `End` on an unbuilt virtual row.
#[derive(Default)]
pub(crate) enum DeferredFocus {
    #[default]
    Idle,
    Row(String),
}

#[derive(Default)]
pub struct NavState {
    pub collapsed: model::Shared<HashSet<String>>,
    pub project_show_all: model::Shared<HashSet<String>>,
    pub subagents: Vec<(String, model::SubagentView)>,
    pub layout_editor: Option<RowLayout>,
    pub(crate) reply_prune_stamp: std::cell::Cell<Option<ReplyPruneStamp>>,
    pub(crate) session_cache: std::cell::RefCell<source::SessionCache>,
    pub(crate) deferred_focus: std::cell::RefCell<DeferredFocus>,
    pub(crate) placed: Placed,
    view_cache: std::cell::RefCell<Option<NavCached>>,
    /// The list and route the last frame ended on (`list::settle_moves`).
    settled: std::cell::RefCell<Option<(Rc<view_model::ListView>, crate::Route)>>,
}

/// The open session retained from a closed project (`source::collect_server`, `opencode#69108`).
/// Stays `Nothing` whenever the open session is not inside a closed project so ordinary session
/// switches never bump `NEW_NAV` and defeat `cached_view`'s selection fast path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Placed {
    #[default]
    Nothing,
    Session { server: ServerKey, id: String },
}

fn session_in_closed_project(s: &App, server: &ServerKey, id: &str) -> bool {
    let here = crate::servers::runtime::active(s);
    if server != here {
        return s.checkout.with_parked_nav(server, |_, closed, _, _, _| !closed.is_empty()).unwrap_or(false);
    }
    let closed = rune::Tracked::untracked(&s.project_state.closed);
    if closed.is_empty() {
        return false;
    }
    let is_closed = |pid: &str| !pid.is_empty() && closed.iter().any(|c| c == pid);
    let root = s.root_of(id);
    let nav = s.kernel.slots.untracked(&NEW_NAV);
    let cache = nav.view_cache.borrow();
    let Some(prev) = cache.as_ref() else {
        return true;
    };
    let mut key_buf = String::new();
    let mut check = |sid: &str| {
        let k = nav_key_in(&mut key_buf, here, sid);
        prev.input.sessions.iter().find(|n| &*n.key == k).is_none_or(|n| n.project_id.as_deref().is_some_and(is_closed))
    };
    check(root) || (root != id && check(id))
}

/// Moves `Placed` when entering or leaving a session inside a closed project; `true` when changed.
pub(crate) fn place_open(s: &mut App) -> bool {
    let target = match rune::Tracked::untracked(&s.route) {
        crate::Route::Session { server, id } if session_in_closed_project(s, server, id) => {
            Placed::Session { server: server.clone(), id: id.clone() }
        }
        _ => Placed::Nothing,
    };
    if s.kernel.slots.untracked(&NEW_NAV).placed == target {
        return false;
    }
    state_mut(s).placed = target;
    true
}

/// Canonical session key used across navigation: `"<server>\0<session_id>"`.
pub fn nav_key(server: &ServerKey, session_id: &str) -> String {
    let mut key = String::with_capacity(server.as_str().len() + 1 + session_id.len());
    nav_key_in(&mut key, server, session_id);
    key
}

/// Writes [`nav_key`] into `buf` (reusing its capacity) and borrows it, so hot lookups that
/// only read the key allocate once per pass instead of once per probe.
#[inline]
pub fn nav_key_in<'a>(buf: &'a mut String, server: &ServerKey, session_id: &str) -> &'a str {
    buf.clear();
    buf.push_str(server.as_str());
    buf.push('\0');
    buf.push_str(session_id);
    buf
}

pub(crate) fn state(s: &App) -> &NavState {
    s.kernel.slots.get(&NEW_NAV)
}

pub(crate) fn state_mut(s: &mut App) -> &mut NavState {
    s.kernel.slots.get_mut(&NEW_NAV)
}

#[cfg(feature = "perf-monitor")]
pub(super) fn subagents_rc_bytes(map: &Rc<HashMap<String, model::SubagentView>>, seen_bytes: &mut HashSet<usize>) -> usize {
    if !seen_bytes.insert(Rc::as_ptr(map).addr()) {
        return 0;
    }
    let mut total = size_of::<HashMap<String, model::SubagentView>>()
        .saturating_add(map.capacity().saturating_mul(size_of::<String>() + size_of::<model::SubagentView>() + 1));
    for k in map.keys() {
        total = total.saturating_add(k.capacity());
    }
    total
}

#[cfg(feature = "perf-monitor")]
fn collapsed_rc_bytes(set: &Rc<HashSet<String>>, seen_bytes: &mut HashSet<usize>) -> usize {
    if !seen_bytes.insert(Rc::as_ptr(set).addr()) {
        return 0;
    }
    let mut total = size_of::<HashSet<String>>().saturating_add(set.capacity().saturating_mul(size_of::<String>() + 1));
    for k in set.iter() {
        total = total.saturating_add(k.capacity());
    }
    total
}

#[cfg(feature = "perf-monitor")]
fn nav_draft_bytes(d: &model::NavDraft) -> usize {
    d.key
        .len()
        .saturating_add(d.uid.len())
        .saturating_add(d.id.len())
        .saturating_add(d.project_id.as_deref().map_or(0, str::len))
        .saturating_add(d.preview.len())
}

#[cfg(feature = "perf-monitor")]
fn section_keys_rc_bytes(keys: &Rc<[(ServerKey, SharedStr)]>, seen_bytes: &mut HashSet<usize>) -> usize {
    if !seen_bytes.insert(Rc::as_ptr(keys).cast::<()>().addr()) {
        return 0;
    }
    let mut total = keys.len().saturating_mul(size_of::<(ServerKey, SharedStr)>());
    for (_, sid) in keys.iter() {
        total = total.saturating_add(sid.heap_bytes(seen_bytes));
    }
    total
}

#[cfg(feature = "perf-monitor")]
fn section_rc_bytes(sec: &Rc<model::Section>, seen_bytes: &mut HashSet<usize>) -> usize {
    if !seen_bytes.insert(Rc::as_ptr(sec).addr()) {
        return 0;
    }
    let mut total = size_of::<model::Section>()
        .saturating_add(sec.id.capacity())
        .saturating_add(sec.vhdr_key.capacity())
        .saturating_add(sec.rows.capacity().saturating_mul(size_of::<model::Row>()))
        .saturating_add(section_keys_rc_bytes(&sec.unread, seen_bytes))
        .saturating_add(section_keys_rc_bytes(&sec.read, seen_bytes))
        .saturating_add(sec.more.as_ref().map_or(0, |m| size_of::<model::SectionMore>().saturating_add(m.key.len())));
    if let Some(h) = &sec.heading {
        total = total.saturating_add(match h {
            model::SectionHeading::Project { project_id, name, shelf, .. } => project_id
                .as_ref()
                .map_or(0, String::capacity)
                .saturating_add(name.capacity())
                .saturating_add(shelf.as_ref().map_or(0, |l| source::rc_str_bytes(&l.first_uid, seen_bytes))),
            model::SectionHeading::Server { name } => name.capacity(),
            model::SectionHeading::User { id, name } => id.capacity().saturating_add(name.capacity()),
            model::SectionHeading::Status(_)
            | model::SectionHeading::Date(_)
            | model::SectionHeading::Running
            | model::SectionHeading::Hidden => 0,
        });
    }
    for row in &sec.rows {
        match row {
            model::Row::Draft(d) => {
                total = total
                    .saturating_add(d.uid.capacity())
                    .saturating_add(d.vkey.capacity())
                    .saturating_add(nav_draft_bytes(&d.draft));
            }
            model::Row::Session(sr) => {
                total = total
                    .saturating_add(source::nav_session_rc_bytes(&sr.session, seen_bytes))
                    .saturating_add(sr.more.capacity().saturating_mul(size_of::<model::SubagentMore>()));
                for m in &sr.more {
                    total = total.saturating_add(m.parent_key.capacity()).saturating_add(m.parent_uid.capacity());
                }
            }
        }
    }
    total
}

impl NavState {
    /// Approximate heap bytes owned by `NavState` (`session_cache`, `view_cache`,
    /// `collapsed`, `subagents`, and `deferred_focus`), deduplicating shared
    /// `Rc` handles against `seen_bytes`.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = self
            .session_cache
            .try_borrow()
            .map_or(0, |cache| cache.estimated_bytes(seen_bytes))
            .saturating_add(collapsed_rc_bytes(self.collapsed.as_rc(), seen_bytes))
            .saturating_add(collapsed_rc_bytes(self.project_show_all.as_rc(), seen_bytes))
            .saturating_add(self.subagents.capacity().saturating_mul(size_of::<(String, model::SubagentView)>()));
        for (k, _) in &self.subagents {
            total = total.saturating_add(k.capacity());
        }
        if let Ok(focus) = self.deferred_focus.try_borrow()
            && let DeferredFocus::Row(r) = &*focus
        {
            total = total.saturating_add(r.capacity());
        }
        if let Ok(cache) = self.view_cache.try_borrow()
            && let Some(cached) = cache.as_ref()
        {
            let (input, list) = (&cached.input, &cached.list);
            if seen_bytes.insert(Rc::as_ptr(input).addr()) {
                total = total
                    .saturating_add(size_of::<model::ViewInput>())
                    .saturating_add(input.selected.as_ref().map_or(0, String::capacity))
                    .saturating_add(source::nav_projects_rc_bytes(Some(&input.projects), seen_bytes))
                    .saturating_add(collapsed_rc_bytes(&input.collapsed, seen_bytes))
                    .saturating_add(collapsed_rc_bytes(&input.project_show_all, seen_bytes))
                    .saturating_add(subagents_rc_bytes(&input.subagents, seen_bytes));
                if seen_bytes.insert(Rc::as_ptr(input.sessions.as_rc()).cast::<()>().addr()) {
                    total = total.saturating_add(input.sessions.len().saturating_mul(size_of::<Rc<model::NavSession>>()));
                    for s in &input.sessions {
                        total = total.saturating_add(source::nav_session_rc_bytes(s, seen_bytes));
                    }
                }
                if seen_bytes.insert(Rc::as_ptr(input.drafts.as_rc()).cast::<()>().addr()) {
                    total = total.saturating_add(input.drafts.len().saturating_mul(size_of::<model::NavDraft>()));
                    for d in &input.drafts {
                        total = total.saturating_add(nav_draft_bytes(d));
                    }
                }
                if seen_bytes.insert(Rc::as_ptr(input.pins.as_rc()).cast::<()>().addr()) {
                    total = total.saturating_add(input.pins.len().saturating_mul(size_of::<String>()));
                    for p in &input.pins {
                        total = total.saturating_add(p.capacity());
                    }
                }
                if seen_bytes.insert(Rc::as_ptr(input.servers.as_rc()).cast::<()>().addr()) {
                    total = total.saturating_add(input.servers.len().saturating_mul(size_of::<model::NavServer>()));
                    for srv in &input.servers {
                        total = total.saturating_add(srv.name.capacity());
                    }
                }
            }
            if seen_bytes.insert(Rc::as_ptr(list).addr()) {
                total = total
                    .saturating_add(size_of::<model::ListView>())
                    .saturating_add(list.sections.capacity().saturating_mul(size_of::<Rc<model::Section>>()));
                if seen_bytes.insert(Rc::as_ptr(&list.order).cast::<()>().addr()) {
                    total = total.saturating_add(list.order.len().saturating_mul(size_of::<String>()));
                    for k in list.order.iter() {
                        total = total.saturating_add(k.capacity());
                    }
                }
                for lines in [&list.lines_inline.0, &list.lines_shelf.0] {
                    if seen_bytes.insert(Rc::as_ptr(lines).cast::<()>().addr()) {
                        total = total.saturating_add(lines.len().saturating_mul(size_of::<model::NavLine>()));
                    }
                }
                for sec in &list.sections {
                    total = total.saturating_add(section_rc_bytes(sec, seen_bytes));
                }
            }
        }
        total
    }
}

const PANE_KEY_STEMS: [&str; 6] = ["nav-row-", "nav-draft-", "nav-project-more-", "nav-sec-hdr-", "nav-sub-more-", "nav-sub-toggle-"];

fn focus_in_panes(tx: &rune::Tx) -> bool {
    tx.focused().is_none_or(|f| f == "nav-sessions-panes" || PANE_KEY_STEMS.iter().any(|stem| f.starts_with(stem)))
}

/// Cancels any pending `DeferredFocus` in the root capture-phase preview before native list
/// typeahead or element key handlers can consume unrelated keys.
pub(crate) fn note_key_preview(s: &App, ev: &rune::KeyEvent, tx: &rune::Tx) {
    let nav_step = ev.mods == rune::Mods::default()
        && matches!(ev.key, rune::Key::Home | rune::Key::End | rune::Key::Up | rune::Key::Down)
        && focus_in_panes(tx);
    if !nav_step {
        *state(s).deferred_focus.borrow_mut() = DeferredFocus::Idle;
    }
}

pub struct NewNavigationFeature;

impl Feature<App> for NewNavigationFeature {
    fn id(&self) -> &'static str {
        "feature.new_navigation"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&NEW_NAV);
        builder.register_slot(&pin_drag::PIN_DRAG);
        builder.register_slot(&pin_drag::PIN_LIVE);
        list::group_drag::register(builder);
        builder.register_overlay(
            OverlayRegistration::<App>::new(layout_editor::OVERLAY_ID).with_is_open(|s| state(s).layout_editor.is_some())
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    layout_editor::view(s, p, cx)
                })
                .with_dismiss(layout_editor::close),
        );
        builder.schedule(crate::tick::stage::REACT_SHELL, "new_navigation.poll", |s, now, tx| {
            let mut changed = false;
            if !tx.input_waiting()
                && let DeferredFocus::Row(key) = std::mem::take(&mut *state(s).deferred_focus.borrow_mut())
            {
                if focus_in_panes(tx)
                    && !s.composer.focused
                    && !s.settings_open()
                    && !s.popup.is_open()
                {
                    tx.focus(key, true);
                    changed = true;
                }
            }
            changed |= pin_drag::poll(s) | list::group_drag::poll(s);
            changed | archive::poll(s, now, tx)
        });
    }
}

#[inline]
fn untracked_ver<T>(t: &rune::Tracked<T>) -> CellVer {
    (rune::Tracked::id(t), rune::Tracked::version(t))
}

#[inline]
fn slot_ver<T: 'static>(s: &App, k: &'static Slot<T>) -> CellVer {
    (s.kernel.slots.cell_id(k), s.kernel.slots.version(k))
}

fn tracked<T>(t: &rune::Tracked<T>) -> CellVer {
    let _ = &**t;
    untracked_ver(t)
}

fn slot<T: 'static>(s: &App, k: &'static Slot<T>) -> CellVer {
    let _ = s.kernel.slots.get(k);
    slot_ver(s, k)
}

fn working_jobs_stamp(s: &App) -> CellVer {
    let _ = s.kernel.slots.get(&crate::subagents::WORKING_JOBS);
    (s.kernel.slots.cell_id(&crate::subagents::WORKING_JOBS), crate::view::sidebar::list_stamp::working_jobs_sidebar_digest(s))
}

pub(crate) fn reply_prune_stamp(s: &App) -> ReplyPruneStamp {
    ReplyPruneStamp {
        source: untracked_ver(&s.source),
        sessions: crate::session_cost::sessions_structural_version(s),
        projects: untracked_ver(&s.projects),
        running: untracked_ver(&s.running),
        working_jobs: slot_ver(s, &crate::subagents::WORKING_JOBS),
        requests: untracked_ver(&s.requests),
        pending: untracked_ver(&s.pending),
        inboxes: untracked_ver(&s.inboxes),
        run_expected: (untracked_ver(&s.queue.starts), untracked_ver(&s.unsent), untracked_ver(&s.stops)),
        sidebar_inbox: untracked_ver(s.sidebar_inbox.state_tracked()),
        recent_page: untracked_ver(&s.recent_page),
        tabs: untracked_ver(&s.tabs),
        settings: untracked_ver(&s.settings),
        checkout: untracked_ver(s.checkout.tracked()),
        project_closed: untracked_ver(&s.project_state.closed),
        route: untracked_ver(&s.route),
        permission_sent: slot_ver(s, &crate::permission::PERMISSION_SENT),
        new_worktree: slot_ver(s, &crate::new_worktree::NEW_WORKTREE),
        servers_ver: crate::servers::version(),
        servers_runtime_ver: crate::servers::runtime::version(),
        sidecar_stamp: crate::servers::runtime::sidecar_stamp(),
        parked_nav_stamp: s.checkout.parked_nav_stamp(s),
        plugin_servers_ver: crate::plugin_host::server_sources::version(),
        home_store_ver: crate::projects::home::store_version(),
        project_sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
        prefs_gen: crate::session_menu::preferences::current_generation(),
        unread_gen: crate::session_menu::unread::current_generation(),
        owners_ver: crate::plugin_host::services::session::owners::version(s),
        menus_unread_gen: s
            .kernel
            .slots
            .try_untracked(&crate::session_menu::MENUS)
            .map_or(0, |m| m.unread_generation()),
    }
}

fn active_cached_route(s: &App) -> CachedRoute {
    match rune::Tracked::untracked(&s.route) {
        crate::Route::Session { server, id } => CachedRoute::Session(server.clone(), SharedStr::new(id)),
        crate::Route::Draft(_) => CachedRoute::Draft,
        crate::Route::Home | crate::Route::Automations => CachedRoute::Other,
    }
}

/// Returns `true` only when changing `route` / `settings_open` cannot alter `ViewInput.sessions`
/// or `ViewInput.drafts` (neither route is a draft route, neither old nor new session triggers
/// unread/attention status suppression or closed-project auto-reveal, and neither sits on a parked
/// server). Otherwise returns `false` so `cached_view` falls back cleanly to full `collect_input`.
fn can_fast_path_selection(
    s: &App,
    prev_route: &CachedRoute,
    next_route: &CachedRoute,
    prev_input: &view_model::ViewInput,
) -> bool {
    // Empty drafts are only included in `draft_ids` while selected (`view/inbox/drafts.rs:89-95`),
    // so any route involving a draft must recollect `ViewInput.drafts`.
    if *prev_route == CachedRoute::Draft || *next_route == CachedRoute::Draft {
        return false;
    }
    if prev_route == next_route {
        return true;
    }
    let requests = rune::Tracked::untracked(&s.requests);
    let touches_request = |id: &str| {
        let root = s.root_of(id);
        requests.iter().any(|(sid, _)| sid.as_str() == id || sid.as_str() == root || s.root_of(sid) == root)
    };
    let here = crate::servers::runtime::active(s);
    let closed = rune::Tracked::untracked(&s.project_state.closed);
    let is_closed = |pid: &str| !pid.is_empty() && closed.iter().any(|c| c == pid);
    let mut key_buf = String::new();
    let find_session = |sid: &str, buf: &mut String| {
        let k = nav_key_in(buf, here, sid);
        prev_input.sessions.iter().find(|n| &*n.key == k)
    };
    if let CachedRoute::Session(srv, old_id) = prev_route {
        if srv != here {
            return false;
        }
        let Some(info) = s.session_untracked(old_id) else {
            return false;
        };
        if info.unread() || (!requests.is_empty() && touches_request(old_id)) {
            return false;
        }
        if !closed.is_empty() {
            let root = s.root_of(old_id);
            let Some(root_nav) = find_session(root, &mut key_buf) else {
                return false;
            };
            if root_nav.project_id.as_deref().is_some_and(is_closed) {
                return false;
            }
            if root != old_id.as_str()
                && find_session(old_id, &mut key_buf)
                    .is_none_or(|n| n.project_id.as_deref().is_some_and(is_closed))
            {
                return false;
            }
        }
    }
    if let CachedRoute::Session(srv, new_id) = next_route {
        if srv != here {
            return false;
        }
        let Some(info) = s.session_untracked(new_id) else {
            return false;
        };
        if info.unread() || (!requests.is_empty() && touches_request(new_id)) {
            return false;
        }
        let Some(new_nav) = find_session(new_id, &mut key_buf) else {
            return false;
        };
        if !matches!(new_nav.status, model::Status::Idle | model::Status::Working) {
            return false;
        }
        if !closed.is_empty() {
            if new_nav.project_id.as_deref().is_some_and(is_closed) {
                return false;
            }
            let root = s.root_of(new_id);
            if root != new_id.as_str()
                && find_session(root, &mut key_buf)
                    .is_none_or(|n| n.project_id.as_deref().is_some_and(is_closed))
            {
                return false;
            }
        }
    }
    true
}

pub(crate) fn read_cache_stamp(s: &App) -> NavCacheStamp {
    let now_min = s.now_minute_ms();
    let settings_open = s.settings_open();
    NavCacheStamp {
        rest: NavInputStamp {
            source: tracked(&s.source),
            sessions: crate::view::sidebar::list_stamp::stamp(s),
            projects: { let _ = &*s.projects; crate::session_cost::projects_structural_version(s) },
            running: tracked(&s.running),
            working_jobs: working_jobs_stamp(s),
            requests: tracked(&s.requests),
            pending: tracked(&s.pending),
            inboxes: tracked(&s.inboxes),
            run_expected: (tracked(&s.queue.starts), tracked(&s.unsent), tracked(&s.stops)),
            sidebar_inbox: tracked(s.sidebar_inbox.state_tracked()),
            sidebar_inbox_branches: tracked(&s.sidebar_inbox.branches),
            recent_page: untracked_ver(&s.recent_page),
            tabs: tracked(&s.tabs),
            settings: tracked(&s.settings),
            checkout: tracked(s.checkout.tracked()),
            project_closed: tracked(&s.project_state.closed),
            new_nav: slot(s, &NEW_NAV),
            pins: slot(s, &crate::tabs::pins::PINS),
            sections: slot(s, &crate::tabs::sections::SECTIONS),
            restore: slot_ver(s, &crate::restore::RESTORE),
            permission_sent: slot(s, &crate::permission::PERMISSION_SENT),
            menus: slot(s, &crate::session_menu::MENUS),
            new_worktree: slot(s, &crate::new_worktree::NEW_WORKTREE),
            servers_ver: crate::servers::version(),
            servers_runtime_ver: crate::servers::runtime::version(),
            servers_health_ver: crate::servers::health::version(),
            sidecar_stamp: crate::servers::runtime::sidecar_stamp(),
            parked_nav_stamp: s.checkout.parked_nav_stamp(s),
            plugin_servers_ver: crate::plugin_host::server_sources::version(),
            home_store_ver: crate::projects::home::store_version(),
            project_sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
            prefs_gen: crate::session_menu::preferences::current_generation(),
            heard: s.browser_heard_stamp(),
            unread_gen: crate::session_menu::unread::current_generation(),
            owners_ver: crate::plugin_host::services::session::owners::version(s),
            now_min,
            locale: opencode_i18n::locale().id(),
        },
        draft_stamp: drafts::drafts_restore_stamp(s),
        route: untracked_ver(&s.route),
        settings_open,
    }
}

/// Reuses `view_cache`'s `ViewInput` when its untracked stamp and `sessions_structural_version`
/// still match (so intra-minute `info.updated` bumps folded by `list_stamp` cannot serve stale
/// `activity` or `request_since`), otherwise collects a fresh `ViewInput` without subscribing.
pub(crate) fn cached_or_collect_input(s: &App) -> Rc<view_model::ViewInput> {
    let _paused = rune::tracked::Paused::new();
    let has_cache = s.kernel.slots.untracked(&NEW_NAV).view_cache.borrow().is_some();
    if has_cache {
        let sessions_structural = crate::session_cost::sessions_structural_version(s);
        let stamp = read_cache_stamp(s);
        let cache = s.kernel.slots.untracked(&NEW_NAV).view_cache.borrow();
        if let Some(prev) = cache.as_ref()
            && prev.stamp == stamp
            && prev.sessions_structural == sessions_structural
        {
            return Rc::clone(&prev.input);
        }
    }
    Rc::new(view_model::collect_input(s))
}

/// Shared per-window cached `(ViewInput, ListView)` for `list::view` and `list::visible_uids`,
/// touching every `Tracked` and `Slot` dependency (`collect_input` + `project`) up front through
/// [`tracked`] and [`slot`] so Rune's region invalidation set and the cache stamp can never drift.
///
/// `route`, `recent_page`, `RESTORE`, and live draft composer/attachment/quote state stay untracked
/// here (active route selection is tracked by `list::view` while `NavCacheStamp.route` keys the
/// cache; session/list and draft changes enter via `list_stamp::stamp`, `sidebar_sessions_stamp`,
/// and `inbox::restore_stamp` / `inbox::drafts_restore_stamp`), and `s.plugins` is
/// omitted because navigation reads only `server_sources::version()` (never `PluginHost` itself).
pub fn cached_view(s: &App) -> (Rc<view_model::ViewInput>, Rc<view_model::ListView>) {
    let nav_state = state(s);
    let stamp = read_cache_stamp(s);
    {
        let cache = nav_state.view_cache.borrow();
        if let Some(prev) = cache.as_ref()
            && prev.stamp == stamp
        {
            return (Rc::clone(&prev.input), Rc::clone(&prev.list));
        }
    }
    let nav_settings = &s.settings.new_navigation;
    let next_route = active_cached_route(s);
    // Fast paths when every non-draft, non-route input stamp and navigation settings match:
    // 1. Draft-only: only `draft_stamp` moved on the same `Route::Draft` (and `settings_open`).
    // 2. Pure selection: only `route` / `settings_open` moved without touching drafts, unread or
    //    attention status suppression, or closed-project reveal.
    {
        let mut cache = nav_state.view_cache.borrow_mut();
        if let Some(prev) = cache.as_mut()
            && prev.stamp.rest == stamp.rest
            && prev.settings == *nav_settings
        {
            if prev.stamp.route == stamp.route
                && prev.stamp.settings_open == stamp.settings_open
                && prev.route == CachedRoute::Draft
            {
                if let Some((next_input, next_list)) = drafts::patch_cached_drafts(s, &prev.input, &prev.list, nav_settings) {
                    prev.input = next_input;
                    prev.list = next_list;
                }
                prev.stamp = stamp;
                return (Rc::clone(&prev.input), Rc::clone(&prev.list));
            }
            if prev.stamp.draft_stamp == stamp.draft_stamp
                && can_fast_path_selection(s, &prev.route, &next_route, &prev.input)
            {
                let next_selected = {
                    let _paused = rune::tracked::Paused::new();
                    source::resolve_selected(s)
                };
                if prev.input.selected == next_selected {
                    prev.stamp = stamp;
                    prev.route = next_route;
                    return (Rc::clone(&prev.input), Rc::clone(&prev.list));
                }
                let mut next_input = (*prev.input).clone();
                next_input.selected = next_selected;
                let next_input = Rc::new(next_input);
                let next_list = Rc::new(
                    view_model::try_patch_selection(&prev.list, &prev.input, next_input.selected.as_deref())
                        .unwrap_or_else(|| view_model::project(&next_input, nav_settings, Some(&prev.list), pin_drag::dropped(s))),
                );
                prev.stamp = stamp;
                prev.route = next_route;
                prev.input = Rc::clone(&next_input);
                prev.list = Rc::clone(&next_list);
                return (next_input, next_list);
            }
        }
    }
    // All tracked dependencies were touched above; pause tracking across `collect_input` so
    // cache-miss builds cannot subscribe `sidebar-list` to `s.recent_page` or `RESTORE`.
    let sessions_structural = crate::session_cost::sessions_structural_version(s);
    let input = {
        let _paused = rune::tracked::Paused::new();
        Rc::new(view_model::collect_input(s))
    };
    {
        let mut cache = nav_state.view_cache.borrow_mut();
        if let Some(prev) = cache.as_mut()
            && prev.settings == *nav_settings
            && prev.input.same_as(&input)
        {
            prev.stamp = stamp;
            prev.sessions_structural = sessions_structural;
            prev.route = next_route;
            return (Rc::clone(&prev.input), Rc::clone(&prev.list));
        }
    }
    let prev = nav_state.view_cache.borrow().as_ref().map(|prev| Rc::clone(&prev.list));
    let list = Rc::new(view_model::project(&input, nav_settings, prev.as_deref(), pin_drag::dropped(s)));
    *nav_state.view_cache.borrow_mut() = Some(NavCached {
        stamp,
        sessions_structural,
        settings: nav_settings.clone(),
        route: next_route,
        input: Rc::clone(&input),
        list: Rc::clone(&list),
    });
    (input, list)
}