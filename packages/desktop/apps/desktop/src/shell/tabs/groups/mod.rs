//! Desktop host for `opencode-feature-tab-groups` (`packages/app/src/shell/titlebar/tab-groups-ui.tsx`,
//! #64407): window-scoped `tabs.groups` persistence, 4-intent vertical drag execution (with 220 ms
//! dwell combine and horizontal tear-out handoff), immediate canonical ordering, and inline rename.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

pub use opencode_feature_tab_groups::model::{self, Color, Doc, Group, Kind, ManualGroup, Meta, Mode};
pub use opencode_feature_tab_groups::{Rename, RenameEffect, RenameEvent, TabGroupsState, drag};

use opencode_kernel::{Feature, KernelBuilder, Slot};
use rune::Tx;
use rune_kit::shell::{TabTearMove, TabTearOut};

mod history;
pub use history::{closed_membership, on_tab_closed, reopen_tab_index, restore_closed, run_undo, undo_at};
use history::{HISTORY, push_undo};

use crate::App;
use crate::tabs::Tab;

pub static TAB_GROUPS: Slot<TabGroupsState> = Slot::new();

type CellVer = (u64, u64);

#[inline]
fn cell_ver<T>(t: &rune::Tracked<T>) -> CellVer {
    (rune::Tracked::id(t), rune::Tracked::version(t))
}

#[inline]
fn slot_ver<T: 'static>(s: &App, id: &'static Slot<T>) -> CellVer {
    (s.kernel.slots.cell_id(id), s.kernel.slots.version(id))
}

/// Untracked stamp covering every source that can change `servers::registry::visible(s)` count.
/// Swapped `Tracked` cells key on `(id, version)` so `peer::join` / `Half::swap` cannot collide.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ServerStamp {
    servers: u64,
    plugin_sources: u64,
    sidecar: u64,
    source: CellVer,
    hidden: u64,
}

/// Untracked stamp covering every input that can create or change an auto group while `on(s)` is true.
/// Paired with the active `ServerKey` in `GroupLayout::seen_auto` to guard `Half::swap` switches.
#[derive(Clone, Copy, PartialEq, Eq)]
struct AutoStamp {
    tabs: CellVer,
    sessions: CellVer,
    projects: CellVer,
    checkout: CellVer,
    tab_groups: CellVer,
    strip_motion: CellVer,
    new_worktree: CellVer,
    project_sandboxes: u64,
    servers: ServerStamp,
}

/// Transient layout geometry and active horizontal tear-out state, kept outside tracked view state
/// so layout callbacks never dirty or trigger view rebuilds (`ours.md` §3.2).
#[derive(Default)]
pub struct GroupLayout {
    pub rects: RefCell<HashMap<String, [f32; 4]>>,
    pub tearing: Cell<bool>,
    seen_tabs_ver: Cell<Option<u64>>,
    seen_current_ver: Cell<Option<(u64, u64, u64, u64)>>,
    seen_auto: RefCell<Option<(AutoStamp, opencode_kit::servers::ServerKey)>>,
    visible_servers: Cell<Option<(ServerStamp, usize)>>,
}

pub static LAYOUT: Slot<GroupLayout> = Slot::new();

const ROW: &str = "tabs.groups";
/// Horizontal tear-out threshold out of a vertical strip (`tab_strip.rs:105`: 48 pt).
const TEAR_DX: f32 = 48.0;

pub struct TabGroupsFeature;

impl Feature<App> for TabGroupsFeature {
    fn id(&self) -> &'static str {
        "feature.tab-groups"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&TAB_GROUPS);
        builder.register_slot(&LAYOUT);
        builder.register_slot(&HISTORY);
        builder.schedule(crate::tick::stage::REACT_SHELL, "tab-groups.poll", |s, now, tx| poll(s, now, tx));
        builder.register_overlay(opencode_kernel::OverlayRegistration::<App>::new("sidebar.tab_groups").with_render(
            crate::overlays::layer::SURFACE_POPOVER,
            crate::view::sidebar::tab_groups::preview::overlay,
        ));
    }
}

pub fn state(s: &App) -> &TabGroupsState {
    s.kernel.slots.get(&TAB_GROUPS)
}

fn state_mut(s: &mut App) -> &mut TabGroupsState {
    s.kernel.slots.get_mut(&TAB_GROUPS)
}

pub fn torn_out(s: &App) -> bool {
    s.kernel.slots.untracked(&LAYOUT).tearing.get()
}

/// Clears any stale horizontal tear-out flag (and restores a torn-out preview window) when a
/// fresh press begins or the window loses focus.
pub fn cancel_tab_tear(s: &mut App) {
    if torn_out(s) {
        s.kernel.slots.untracked(&LAYOUT).tearing.set(false);
        s.tear_back();
    }
}

/// Whether grouped side tabs are active (`isGroupedSidebarList`, `titlebar.tsx:638`).
pub fn on(s: &App) -> bool {
    !s.narrow()
        && s.settings.tab_groups()
        && s.tab_layout() == crate::layout_state::TabLayout::Vertical
        && s.settings.sidebar_organize.effective() == crate::settings::Organize::List
}

fn server_stamp(s: &App) -> ServerStamp {
    ServerStamp {
        servers: crate::servers::version(),
        plugin_sources: crate::plugin_host::server_sources::version(),
        sidecar: crate::servers::runtime::sidecar_stamp(),
        source: cell_ver(&s.source),
        hidden: crate::projects::home::store_version(),
    }
}

fn auto_stamp(s: &App) -> AutoStamp {
    AutoStamp {
        tabs: cell_ver(&s.tabs),
        sessions: cell_ver(&s.sessions),
        projects: cell_ver(&s.projects),
        checkout: cell_ver(s.checkout.tracked()),
        tab_groups: slot_ver(s, &TAB_GROUPS),
        strip_motion: slot_ver(s, &crate::tabs::strip_motion::STRIP_MOTION),
        new_worktree: slot_ver(s, &crate::new_worktree::NEW_WORKTREE),
        project_sandboxes: opencode_kit::model::project_sandboxes_version(),
        servers: server_stamp(s),
    }
}

fn store_auto_stamp(s: &App, stamp: AutoStamp) {
    let active = crate::servers::runtime::active(s);
    let mut slot = s.kernel.slots.untracked(&LAYOUT).seen_auto.borrow_mut();
    match slot.as_mut() {
        Some((prev, prev_active)) => {
            *prev = stamp;
            if prev_active != active {
                *prev_active = active.clone();
            }
        }
        None => *slot = Some((stamp, active.clone())),
    }
}

/// Visible server count without `registry::visible`'s extra `Vec<Entry>` clone, cached against
/// `ServerStamp` in the untracked `LAYOUT` slot.
pub fn servers(s: &App) -> usize {
    let stamp = server_stamp(s);
    let cache = &s.kernel.slots.untracked(&LAYOUT).visible_servers;
    if let Some((seen, count)) = cache.get()
        && seen == stamp
    {
        return count;
    }
    let all = crate::servers::registry::list(s);
    let count = if all.is_empty() {
        0
    } else {
        let hidden = crate::projects::home::hidden();
        let shown = all.iter().filter(|e| !hidden.contains(&e.key())).count();
        if shown > 0 { shown } else { 1 }
    };
    cache.set(Some((stamp, count)));
    count
}

pub fn effective_mode(s: &App) -> Mode {
    model::effective_mode(state(s).doc.mode, servers(s))
}

/// Reads the window's `tabs.groups` row (from boot packet during launch).
pub fn restore(s: &mut App) {
    let ns = opencode_storage::window_namespace(&s.window.id);
    let doc = crate::storage::json(&ns, ROW).map(|v| Doc::from_json(&v)).unwrap_or_default();
    let keys: Vec<String> = s.tabs.iter().map(tab_key).collect();
    let cur = s.current_tab();
    let tabs_ver = rune::Tracked::version(&s.tabs);
    let cur_ver = (rune::Tracked::version(&s.route), tabs_ver, rune::Tracked::version(&s.sessions), s.checkout.version());
    let st = state_mut(s);
    st.doc = doc;
    st.seen_tabs = keys;
    st.seen_current = cur;
    let layout = s.kernel.slots.untracked(&LAYOUT);
    layout.seen_tabs_ver.set(Some(tabs_ver));
    layout.seen_current_ver.set(Some(cur_ver));
    *layout.seen_auto.borrow_mut() = None;
    layout.visible_servers.set(None);
}

fn save(s: &App) {
    if s.persists() {
        crate::windows::store::save(&s.window, ROW, &state(s).doc.to_json());
    }
}

pub fn update(s: &mut App, f: impl FnOnce(&mut Doc)) {
    f(&mut state_mut(s).doc);
    save(s);
}

pub fn tab_key(t: &Tab) -> String {
    t.key().encode()
}

pub fn metas(s: &App) -> Vec<Meta> {
    let servers = crate::servers::registry::list(s);
    let label = |key: &opencode_kit::servers::ServerKey| {
        servers
            .iter()
            .find(|e| e.key() == *key)
            .map_or_else(|| crate::servers::runtime::label(key), |e| crate::servers::registry::label(&e.conn))
    };
    s.tabs
        .iter()
        .map(|t| {
            let face = crate::view::tab_strip::face(s, t);
            let project = face.project.or_else(|| if t.is_draft() { s.project_at(&t.directory) } else { None });
            let dir = (!face.dir.is_empty()).then(|| face.dir.to_owned());
            Meta {
                key: tab_key(t),
                title: face.title,
                server: t.server.as_str().to_owned(),
                server_label: label(&t.server),
                project_id: project.map(|p| p.id.clone()),
                project_name: project.map(|p| p.name.clone()).or_else(|| dir.as_deref().map(folder_name)),
                directory: dir,
            }
        })
        .collect()
}

fn folder_name(dir: &str) -> String {
    dir.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(dir).to_owned()
}

pub fn groups(s: &App, items: &[Meta]) -> Option<Vec<Group>> {
    let known: Vec<String> = crate::servers::registry::visible(s).iter().map(|e| e.key().as_str().to_owned()).collect();
    let st = state(s);
    let mut built = model::build(items, &st.doc, known.len(), &known, &st.filter.text, opencode_i18n::t!("sidebar.view.other"))?;
    for g in &mut built {
        g.all.retain(|&i| s.tabs.get(i).is_some_and(|t| s.tab_in_strip(t)));
        g.visible.retain(|&i| s.tabs.get(i).is_some_and(|t| s.tab_in_strip(t)));
    }
    built.retain(|g| !g.all.is_empty());
    Some(built)
}

/// Visible tab UIDs from already-computed `list` in exact visual grouped order.
pub fn visible_uids_from(s: &App, list: &[Group]) -> Vec<String> {
    let mut out = Vec::new();
    for g in list {
        for &idx in &g.visible {
            if let Some(t) = s.tabs.get(idx) {
                out.push(t.uid());
            }
        }
    }
    out
}

/// Visible tab UIDs in exact visual grouped order (for `nav_order()`, ⌘1–9, and `#63089` hints).
pub fn visible_uids(s: &App) -> Option<Vec<String>> {
    if !on(s) {
        return None;
    }
    let items = metas(s);
    let list = groups(s, &items)?;
    Some(visible_uids_from(s, &list))
}

/// Next visible tab UID when closing `uid` while grouped side tabs are active (`closeTab`,
/// `tab-groups-ui.tsx:396-415`, #65165). Keeps collapsed groups closed instead of stepping into a
/// hidden tab-order neighbour and auto-expanding its group.
pub fn next_visible_after_closing(s: &App, uid: &str) -> Option<String> {
    let mut visible = visible_uids(s)?;
    visible.retain(|u| u == uid || !crate::tabs::strip_motion::closing_uid(s, u));
    let at = visible.iter().position(|u| u == uid)?;
    visible.get(at + 1).or_else(|| at.checked_sub(1).and_then(|p| visible.get(p))).cloned()
}

fn project_seed<'a>(s: &'a App, t: &'a Tab) -> &'a str {
    let (project, dir) = if t.is_draft() {
        (s.project_at(&t.directory), t.directory.as_str())
    } else if t.server != *crate::servers::runtime::active(s) {
        (s.checkout.project(&t.server, &t.id), t.directory.as_str())
    } else {
        let info = s.session(&t.id);
        let dir = info.map_or(t.directory.as_str(), |i| i.directory.as_str());
        let project = info.and_then(|i| s.project_for_session(i)).or_else(|| s.project_at(dir));
        (project, dir)
    };
    project.map(|p| p.id.as_str()).or_else(|| (!dir.is_empty()).then_some(dir)).unwrap_or("other")
}

fn has_unremembered_auto_group(s: &App) -> bool {
    let st = s.kernel.slots.untracked(&TAB_GROUPS);
    if !st.filter.text.trim().is_empty() {
        return false;
    }
    let mode = model::effective_mode(st.doc.mode, servers(s));
    let known = |prefix: &str, seed: &str| {
        st.doc.group_order.iter().any(|k| k.strip_prefix(prefix) == Some(seed))
            && st.doc.colors.keys().any(|k| k.strip_prefix(prefix) == Some(seed))
    };
    if mode == Mode::None {
        return false;
    }
    let hidden = crate::projects::home::hidden();
    let visible = |t: &Tab| hidden.is_empty() || !hidden.contains(&t.server) || s.tab_visible(t);
    match mode {
        Mode::None => false,
        Mode::Server => s.tabs.iter().any(|t| visible(t) && !known("server:", t.server.as_str())),
        Mode::Project => s.tabs.iter().any(|t| visible(t) && !known("project:", project_seed(s, t))),
    }
}

/// Records the position and default color of any newly visible automatic group (`rememberAutoGroups`,
/// #65165), gated behind an untracked version stamp so steady-state frames allocate nothing.
pub fn remember_auto(s: &mut App) -> bool {
    if !on(s) {
        return false;
    }
    let stamp = auto_stamp(s);
    let active = crate::servers::runtime::active(s);
    let seen = s.kernel.slots.untracked(&LAYOUT).seen_auto.borrow();
    if seen.as_ref().is_some_and(|(st, act)| *st == stamp && act == active) {
        return false;
    }
    drop(seen);
    if !has_unremembered_auto_group(s) {
        store_auto_stamp(s, stamp);
        return false;
    }
    let items = metas(s);
    let remembered = groups(s, &items).and_then(|gs| model::remember_auto_groups(&gs, &s.kernel.slots.untracked(&TAB_GROUPS).doc));
    let Some((group_order, colors)) = remembered else {
        store_auto_stamp(s, stamp);
        return false;
    };
    update(s, |d| {
        d.group_order = group_order;
        d.colors = colors;
    });
    let after = auto_stamp(s);
    store_auto_stamp(s, after);
    true
}

pub fn reorder(s: &mut App, keys: &[String]) {
    let rank: HashMap<&str, usize> = keys.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
    let mut tabs: Vec<Tab> = s.tabs.to_vec();
    tabs.sort_by_key(|t| rank.get(tab_key(t).as_str()).copied().unwrap_or(usize::MAX));
    if tabs != *s.tabs {
        *s.tabs = tabs;
        s.save_tabs();
    }
}

/// Immediately keeps manual group tabs contiguous in `s.tabs` so visual order and `Mod+1..9` /
/// `Close tabs below` never diverge after `assign`, `create`, or switching to `Mode::None`.
fn canonicalize_now(s: &mut App) {
    if effective_mode(s) != Mode::None {
        return;
    }
    let keys: Vec<String> = s.tabs.iter().map(tab_key).collect();
    let (has_groups, canonical) = {
        let doc = &state(s).doc;
        (!doc.manual_groups.is_empty(), model::canonical_order(&keys, &doc.manual_assignments))
    };
    if has_groups && canonical != keys {
        reorder(s, &canonical);
        state_mut(s).seen_tabs = s.tabs.iter().map(tab_key).collect();
    }
}

fn prune_rects(s: &App, keys: &[String]) {
    let mut rects = s.kernel.slots.untracked(&LAYOUT).rects.borrow_mut();
    if !on(s) {
        if !rects.is_empty() { rects.clear(); rects.shrink_to_fit(); }
        return;
    }
    let gs = groups(s, &metas(s));
    rects.retain(|k, _| {
        k == "list"
            || k.strip_prefix("tab:").is_some_and(|tk| keys.iter().any(|x| x == tk))
            || k.strip_prefix("section:").or_else(|| k.strip_prefix("header:"))
                .is_some_and(|gk| gs.as_ref().is_some_and(|list| list.iter().any(|g| g.key == gk)))
    });
    let len = rects.len();
    if rects.capacity() > (len * 4).max(32) { rects.shrink_to((len * 2).max(16)); }
}

fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if !on(s) {
        prune_rects(s, &[]);
        cancel_tab_tear(s);
        let (has_drag, has_rename) = {
            let u = s.kernel.slots.untracked(&TAB_GROUPS);
            (!matches!(u.drag, drag::State::Idle), !matches!(u.rename, Rename::Idle))
        };
        if has_drag {
            state_mut(s).drag = drag::State::Idle;
            changed = true;
        }
        if has_rename {
            rename_step(s, RenameEvent::Done, tx);
            changed = true;
        }
        // When disabled, never reorder tabs, prune saved state, or dirty steady-state frames.
        if !s.settings.tab_groups() {
            return changed;
        }
    }

    // 220 ms combine-tabs dwell timer.
    if let Some(due) = s.kernel.slots.untracked(&TAB_GROUPS).drag.dwell_due() {
        if now >= due {
            drag_step(s, drag::Event::Tick { now }, tx);
            changed = true;
        } else {
            tx.wake_after(Duration::from_secs_f64((due - now).max(0.005)));
        }
    }

    let tabs_ver = rune::Tracked::version(&s.tabs);
    if s.kernel.slots.untracked(&LAYOUT).seen_tabs_ver.get() != Some(tabs_ver) {
        let keys: Vec<String> = s.tabs.iter().map(tab_key).collect();
        if keys != s.kernel.slots.untracked(&TAB_GROUPS).seen_tabs {
            let prev_seen = s.kernel.slots.untracked(&TAB_GROUPS).seen_tabs.clone();
            let reconciled = model::reconcile(
                &prev_seen,
                &keys,
                &s.kernel.slots.untracked(&TAB_GROUPS).doc.manual_assignments,
            );
            history::note_promotions(s, &prev_seen, &keys);
            state_mut(s).seen_tabs = keys.clone();
            changed = true;
            if let Some(assignments) = reconciled {
                update(s, |d| {
                    d.manual_assignments = assignments;
                    history::prune_manual_meta(d);
                });
            }
            if on(s) {
                canonicalize_now(s);
            }
        }
        prune_rects(s, &keys);
        let after_tabs_ver = rune::Tracked::version(&s.tabs);
        s.kernel.slots.untracked(&LAYOUT).seen_tabs_ver.set(Some(after_tabs_ver));
    }

    let focused = match &s.kernel.slots.untracked(&TAB_GROUPS).rename {
        Rename::Arming { field, .. } => Some(field.focused),
        Rename::Editing { field, .. } if !field.focused => Some(false),
        Rename::Editing { .. } | Rename::Idle => None,
    };
    if let Some(focused) = focused {
        rename_step(s, RenameEvent::Focused(focused), tx);
        changed = true;
    }

    let cur_ver = (rune::Tracked::version(&s.route), rune::Tracked::version(&s.tabs), rune::Tracked::version(&s.sessions), s.checkout.version());
    if s.kernel.slots.untracked(&LAYOUT).seen_current_ver.get() != Some(cur_ver) {
        let current = s.current_tab();
        if s.kernel.slots.untracked(&TAB_GROUPS).seen_current != current {
            state_mut(s).seen_current = current.clone();
            if on(s) {
                expand_current(s, current.as_deref());
            }
            changed = true;
        }
        s.kernel.slots.untracked(&LAYOUT).seen_current_ver.set(Some(cur_ver));
    }
    if remember_auto(s) {
        changed = true;
    }
    changed
}

fn expand_current(s: &mut App, current: Option<&str>) {
    let Some(at) = current.and_then(|uid| s.tabs.iter().position(|t| t.uid() == uid)) else { return };
    let items = metas(s);
    let owner = groups(s, &items).into_iter().flatten().find(|g| g.collapsed && g.all.contains(&at)).map(|g| g.key);
    if let Some(key) = owner {
        update(s, |d| { d.collapsed.insert(key, false); history::prune_manual_meta(d); });
    }
}

pub fn toggle_collapsed(s: &mut App, key: &str) {
    history::clear_redo(s);
    update(s, |d| {
        let next = !d.collapsed.get(key).copied().unwrap_or(false);
        d.collapsed.insert(key.to_owned(), next);
        history::prune_manual_meta(d);
    });
}

pub fn rename(s: &mut App, key: &str, name: String) {
    if state(s).rename.editing(key).is_none() {
        let differs = match key.strip_prefix("manual:") {
            Some(id) => state(s).doc.manual_groups.iter().any(|g| g.id == id && g.name != name),
            None => state(s).doc.overrides.get(key).and_then(|o| o.name.as_deref()) != Some(name.as_str()),
        };
        if differs {
            if effective_mode(s) == Mode::None && key.starts_with("manual:") {
                push_undo(s, false);
            } else {
                history::clear_redo(s);
            }
        }
    }
    update(s, |d| match key.strip_prefix("manual:") {
        Some(id) => d.manual_groups.iter_mut().filter(|g| g.id == id).for_each(|g| g.name = name.clone()),
        None => d.overrides.entry(key.to_owned()).or_default().name = Some(name),
    });
}

pub fn recolor(s: &mut App, key: &str, color: Color) {
    let differs = match key.strip_prefix("manual:") {
        Some(id) => state(s).doc.manual_groups.iter().any(|g| g.id == id && g.color != color),
        None => state(s).doc.overrides.get(key).and_then(|o| o.color) != Some(color),
    };
    if !differs {
        return;
    }
    if effective_mode(s) == Mode::None && key.starts_with("manual:") {
        push_undo(s, false);
    } else {
        history::clear_redo(s);
    }
    update(s, |d| match key.strip_prefix("manual:") {
        Some(id) => d.manual_groups.iter_mut().filter(|g| g.id == id).for_each(|g| g.color = color),
        None => d.overrides.entry(key.to_owned()).or_default().color = Some(color),
    });
}

fn unnamed(n: usize) -> String {
    opencode_i18n::t!("tabs.groups.unnamed", number = n)
}

pub fn create(s: &mut App, seed: Option<&str>) {
    let uid = seed.map(str::to_owned).or_else(|| s.current_tab()).or_else(|| s.tabs.iter().find(|t| s.tab_visible(t)).map(Tab::uid));
    let Some(key) = uid.and_then(|uid| s.tab(&uid).map(tab_key)) else { return };
    push_undo(s, true);
    let id = crate::windows::store::new_id();
    update(s, |d| {
        let color = model::next_manual_color(&d.manual_groups);
        let name = unnamed(model::next_manual_number(&d.manual_groups, &unnamed));
        d.mode = Mode::None;
        d.manual_groups.push(ManualGroup { id: id.clone(), name, color });
        d.manual_assignments.insert(key, id);
        history::prune_manual_meta(d);
    });
    canonicalize_now(s);
}

pub fn assign(s: &mut App, uid: &str, id: Option<&str>) {
    let Some(key) = s.tab(uid).map(tab_key) else { return };
    if state(s).doc.manual_assignments.get(&key).map(String::as_str) == id && state(s).doc.mode == Mode::None {
        return;
    }
    push_undo(s, false);
    update(s, |d| {
        d.mode = Mode::None;
        match id {
            Some(id) => _ = d.manual_assignments.insert(key, id.to_owned()),
            None => _ = d.manual_assignments.remove(&key),
        }
        history::prune_manual_meta(d);
    });
    canonicalize_now(s);
}

pub fn ungroup(s: &mut App, id: &str) {
    if !state(s).doc.manual_groups.iter().any(|g| g.id == id) { return; }
    push_undo(s, false);
    update(s, |d| {
        d.manual_groups.retain(|g| g.id != id);
        d.manual_assignments.retain(|_, g| g != id);
        history::prune_manual_meta(d);
    });
}

pub fn close(s: &mut App, key: &str, tx: &mut Tx) {
    let items = metas(s);
    let Some(group) = groups(s, &items).into_iter().flatten().find(|g| g.key == key) else { return };
    let uids: Vec<String> = match group.manual_id() {
        Some(id) => s
            .tabs
            .iter()
            .filter(|t| s.tab_visible(t) && state(s).doc.manual_assignments.get(&tab_key(t)).map(String::as_str) == Some(id))
            .map(Tab::uid)
            .collect(),
        None => group.all.iter().filter_map(|&i| s.tabs.get(i).map(Tab::uid)).collect(),
    };
    s.close_tabs_bulk(&uids, tx);
}

pub fn set_mode(s: &mut App, mode: Mode) {
    if state(s).doc.mode != mode {
        history::clear_redo(s);
    }
    update(s, |d| d.mode = mode);
    if mode == Mode::None {
        canonicalize_now(s);
    } else {
        remember_auto(s);
    }
}

pub fn drag_step(s: &mut App, event: drag::Event, tx: &mut Tx) {
    match drag::step(&mut state_mut(s).drag, event) {
        drag::Effect::None => {}
        drag::Effect::Redraw { wake_after } => {
            tx.animated();
            if let Some(d) = wake_after {
                tx.wake_after(d);
            }
        }
        drag::Effect::Click => {}
        drag::Effect::Commit { blocks, intent } => {
            tx.animated();
            let all: Vec<String> = s.tabs.iter().map(tab_key).collect();
            let c = drag::commit(&all, &state(s).doc, &blocks, &intent, &crate::windows::store::new_id, &unnamed);
            let changed = c.manual_groups != state(s).doc.manual_groups
                || c.manual_assignments != state(s).doc.manual_assignments
                || c.group_order != state(s).doc.group_order
                || c.collapsed != state(s).doc.collapsed
                || c.tabs != all;
            if changed {
                if effective_mode(s) == Mode::None || c.mode == Mode::None {
                    let before_count = state(s).doc.manual_groups.len();
                    push_undo(s, c.manual_groups.len() > before_count);
                } else {
                    history::clear_redo(s);
                }
            }
            update(s, |d| {
                d.mode = c.mode;
                d.group_order = c.group_order;
                d.collapsed = c.collapsed;
                d.manual_groups = c.manual_groups;
                d.manual_assignments = c.manual_assignments;
                history::prune_manual_meta(d);
            });
            reorder(s, &c.tabs);
            state_mut(s).seen_tabs = s.tabs.iter().map(tab_key).collect();
        }
    }
}

/// Handles horizontal tear-out during a grouped tab drag so tearing a tab out of a grouped
/// sidebar works identically to an ungrouped vertical strip (`TEAR_DX = 48 pt`).
pub fn handle_tab_tear(s: &mut App, uid: &str, tab_index: usize, d: &rune::Drag, tx: &mut Tx) -> bool {
    if !s.can_tear() {
        return false;
    }
    let was_tearing = torn_out(s);
    let now_tearing = d.dx.abs() >= TEAR_DX;
    match d.phase {
        rune::Phase::Down if was_tearing => {
            cancel_tab_tear(s);
            false
        }
        rune::Phase::Move if now_tearing || was_tearing => {
            if now_tearing && !was_tearing {
                state_mut(s).drag = drag::State::Idle;
                s.kernel.slots.untracked(&LAYOUT).tearing.set(true);
            }
            if !now_tearing && was_tearing {
                s.kernel.slots.untracked(&LAYOUT).tearing.set(false);
            }
            let mv = TabTearMove { id: uid.to_owned(), index: tab_index, torn: now_tearing, grab: [16.0, 14.0], window_point: d.window_point(), screen_point: d.screen_point() };
            s.tear_move(mv, tx);
            true
        }
        rune::Phase::Up if was_tearing => {
            s.kernel.slots.untracked(&LAYOUT).tearing.set(false);
            if d.cancelled() {
                s.tear_back();
            } else {
                let out = TabTearOut { id: uid.to_owned(), index: tab_index, offset: [d.dx, d.dy], window_point: Some(d.window_point()), screen_point: d.screen_point() };
                s.tear_release(out, tx);
            }
            true
        }
        _ => false,
    }
}

pub fn header_press(s: &mut App, key: &str, tx: &mut Tx) {
    tx.instant();
    if drag::step(&mut state_mut(s).drag, drag::Event::Press) == drag::Effect::Click {
        toggle_collapsed(s, key);
    }
}

pub fn tab_press(s: &mut App, uid: &str, tx: &mut Tx) {
    if drag::step(&mut state_mut(s).drag, drag::Event::Press) == drag::Effect::Click {
        s.select_tab(uid, tx);
    }
}

pub fn rename_step(s: &mut App, event: RenameEvent<'_>, tx: &mut Tx) {
    if let RenameEvent::Start { group, .. } = &event {
        if !matches!(state(s).rename, Rename::Idle) {
            history::drop_noop_undo(s);
        }
        if effective_mode(s) == Mode::None && group.starts_with("manual:") {
            push_undo(s, false);
        } else {
            history::clear_redo(s);
        }
    }
    let was_editing = !matches!(state(s).rename, Rename::Idle);
    match state_mut(s).rename.step(event) {
        RenameEffect::None => {
            if was_editing && matches!(state(s).rename, Rename::Idle) {
                history::drop_noop_undo(s);
            }
        }
        RenameEffect::Focus => tx.focus("tab-group-name", false),
        RenameEffect::Rename { group, name } => rename(s, &group, name),
    }
}

pub fn tab_menu(s: &App, uid: &str) -> Vec<crate::session_menu::Line> {
    use crate::popup::{Item, Menu};
    use crate::session_menu::Line;
    if !on(s) || effective_mode(s) != Mode::None {
        return Vec::new();
    }
    let doc = &state(s).doc;
    let new = Item::new("tab-group:new", opencode_i18n::t!("tabs.groups.new"));
    if doc.manual_groups.is_empty() {
        return vec![Line::Extra(new)];
    }
    let assigned = s.tab(uid).and_then(|t| doc.manual_assignments.get(&tab_key(t)));
    let mut menu = Menu::new(opencode_i18n::t!("tabs.groups.addToGroup"))
        .min_width(164.0)
        .item(new.icon(&rune_theme_opencode::icons::PLUS))
        .separator();
    for g in &doc.manual_groups {
        menu = menu.item(Item::new(format!("tab-group:in:{}", g.id), g.name.clone()).checked(assigned == Some(&g.id)));
    }
    if assigned.is_some() {
        menu = menu.separator().item(Item::new("tab-group:out", opencode_i18n::t!("tabs.groups.removeFromGroup")));
    }
    vec![Line::Sub { id: "tab-group:add".into(), title: opencode_i18n::t!("tabs.groups.addToGroup").into(), menu }]
}

pub fn run_tab_menu(s: &mut App, uid: &str, id: &str) -> bool {
    let Some(rest) = id.strip_prefix("tab-group:") else { return false };
    match rest {
        "new" => create(s, Some(uid)),
        "out" => assign(s, uid, None),
        _ => match rest.strip_prefix("in:") {
            Some(g) => {
                let current = s.tab(uid).and_then(|t| state(s).doc.manual_assignments.get(&tab_key(t)).cloned());
                let next = (current.as_deref() != Some(g)).then_some(g);
                assign(s, uid, next);
            }
            None => return false,
        },
    }
    true
}
