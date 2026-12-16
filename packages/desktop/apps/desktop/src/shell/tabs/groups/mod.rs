//! Desktop host for `opencode-feature-tab-groups` (`packages/app/src/shell/titlebar/tab-groups-ui.tsx`,
//! #64407): window-scoped `tabs.groups` persistence, 4-intent vertical drag execution (with 220 ms
//! dwell combine and horizontal tear-out handoff), immediate canonical ordering, and inline rename.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use rustc_hash::FxHashMap;

pub use opencode_feature_tab_groups::model::{self, Color, Doc, Group, Kind, ManualGroup, Meta, Mode};
pub use opencode_feature_tab_groups::{Rename, RenameEffect, RenameEvent, TabGroupsState, drag};

use opencode_kernel::{Feature, KernelBuilder, OverlayKind, Slot};
use rune::Tx;

mod commands;
mod history;
pub use commands::{
    cancel_tab_tear, close, create, drag_step, handle_tab_tear, header_press, recolor,
    rename_step, reveal_tab, run_tab_menu, set_mode, tab_menu, tab_press, torn_out, ungroup,
};
pub use history::{closed_membership, on_tab_closed, reopen_tab_index, restore_closed, run_undo, undo_at};
use history::HISTORY;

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
    pub rects: RefCell<FxHashMap<String, [f32; 4]>>,
    pub tearing: Cell<bool>,
    /// Untracked focus key (`uid` for a tab, `head:{group_key}` for a header) so viewport
    /// banding keeps the focused item and its immediate logical neighbors mounted.
    pub focused_key: RefCell<Option<String>>,
    /// Whether `tab_groups::list` is currently viewport-banded.
    pub banded: Cell<bool>,
    seen_tabs_ver: Cell<Option<u64>>,
    seen_current_ver: Cell<Option<(u64, u64, u64, u64)>>,
    seen_auto: RefCell<Option<(AutoStamp, opencode_kit::servers::ServerKey)>>,
    visible_servers: Cell<Option<(ServerStamp, usize)>>,
    pub(crate) rename_arm_deadline: Cell<Option<rune::time::Instant>>,
}

pub static LAYOUT: Slot<GroupLayout> = Slot::new();
/// Revision counter bumped on focus changes only while `tab_groups::list` is viewport-banded.
pub static BAND_FOCUS: Slot<u64> = Slot::new();

const ROW: &str = "tabs.groups";
const RENAME_ARM_TIMEOUT: Duration = Duration::from_millis(500);
const RENAME_ARM_STEP: Duration = Duration::from_millis(16);

pub struct TabGroupsFeature;

impl Feature<App> for TabGroupsFeature {
    fn id(&self) -> &'static str {
        "feature.tab-groups"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&TAB_GROUPS);
        builder.register_slot(&LAYOUT);
        builder.register_slot(&BAND_FOCUS);
        builder.register_slot(&HISTORY);
        builder.schedule(crate::tick::stage::REACT_SHELL, "tab-groups.poll", |s, now, tx| poll(s, now, tx));
        builder.register_overlay(opencode_kernel::OverlayRegistration::<App>::new("sidebar.tab_groups").with_render(
            crate::overlays::layer::SURFACE_POPOVER,
            crate::view::sidebar::tab_groups::preview::overlay,
        ));
    }
}

/// Tracks focus inside `tab_groups::list` so viewport banding keeps the focused item and its
/// immediate logical neighbors mounted and scrolls keyboard focus into view.
pub fn on_band_focus(s: &mut App, key: &str, anchor: &str, focused: bool, tx: &mut Tx) {
    let layout = s.kernel.slots.untracked(&LAYOUT);
    let changed = {
        let mut slot = layout.focused_key.borrow_mut();
        if focused {
            if slot.as_deref() != Some(key) {
                *slot = Some(key.to_owned());
                true
            } else {
                false
            }
        } else if slot.as_deref() == Some(key) {
            *slot = None;
            true
        } else {
            false
        }
    };
    let banded = layout.banded.get();
    let scrolled = focused && banded && tx.focus_visible();
    if scrolled {
        tx.scroll_into_view_in("tab-groups-scroll", anchor.to_owned());
    }
    if changed && banded {
        let rev = s.kernel.slots.get_mut(&BAND_FOCUS);
        *rev = rev.wrapping_add(1);
        tx.instant();
    } else if !scrolled {
        tx.live_only();
    }
}

pub fn state(s: &App) -> &TabGroupsState {
    s.kernel.slots.get(&TAB_GROUPS)
}

fn state_mut(s: &mut App) -> &mut TabGroupsState {
    s.kernel.slots.get_mut(&TAB_GROUPS)
}

#[inline]
fn untracked(s: &App) -> &TabGroupsState {
    s.kernel.slots.untracked(&TAB_GROUPS)
}

#[inline]
fn layout(s: &App) -> &GroupLayout {
    s.kernel.slots.untracked(&LAYOUT)
}

fn tab_keys(s: &App) -> Vec<String> {
    s.tabs.iter().map(tab_key).collect()
}

fn current_ver(s: &App) -> (u64, u64, u64, u64) {
    (rune::Tracked::version(&s.route), rune::Tracked::version(&s.tabs), rune::Tracked::version(&s.sessions), s.checkout.version())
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
    let mut slot = layout(s).seen_auto.borrow_mut();
    match slot.as_mut() {
        Some((prev, prev_active)) => {
            *prev = stamp;
            if prev_active != active { *prev_active = active.clone(); }
        }
        None => *slot = Some((stamp, active.clone())),
    }
}

/// Visible server count without `registry::visible`'s extra `Vec<Entry>` clone, cached against
/// `ServerStamp` in the untracked `LAYOUT` slot.
pub fn servers(s: &App) -> usize {
    let stamp = server_stamp(s);
    let cache = &layout(s).visible_servers;
    if let Some((seen, count)) = cache.get() && seen == stamp {
        return count;
    }
    let all = crate::servers::registry::list(s);
    let count = if all.is_empty() {
        0
    } else {
        let hidden = crate::projects::home::hidden();
        all.iter().filter(|e| !hidden.contains(&e.key())).count().max(1)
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
    let (keys, cur, tabs_ver, cur_ver) = (tab_keys(s), s.current_tab(), rune::Tracked::version(&s.tabs), current_ver(s));
    let st = state_mut(s);
    st.doc = doc;
    st.seen_tabs = keys;
    st.seen_current = cur;
    let l = layout(s);
    l.seen_tabs_ver.set(Some(tabs_ver));
    l.seen_current_ver.set(Some(cur_ver));
    *l.seen_auto.borrow_mut() = None;
    l.visible_servers.set(None);
    l.rename_arm_deadline.set(None);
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
        servers.iter().find(|e| e.key() == *key)
            .map_or_else(|| crate::servers::runtime::label(key), |e| crate::servers::registry::label(&e.conn))
    };
    s.tabs.iter().map(|t| {
        let face = crate::view::tab_strip::face(s, t);
        let project = face.project.or_else(|| t.is_draft().then(|| s.project_at(&t.directory)).flatten());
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
    }).collect()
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

fn groups_for(s: &App) -> Option<Vec<Group>> {
    let items = metas(s);
    groups(s, &items)
}

/// Visible tab UIDs from already-computed `list` in exact visual grouped order.
pub fn visible_uids_from(s: &App, list: &[Group]) -> Vec<String> {
    list.iter().flat_map(|g| g.visible.iter()).filter_map(|&idx| s.tabs.get(idx).map(Tab::uid)).collect()
}

/// Visible tab UIDs in exact visual grouped order (for `nav_order()`, ⌘1–9, and `#63089` hints).
pub fn visible_uids(s: &App) -> Option<Vec<String>> {
    on(s).then(|| groups_for(s).map(|list| visible_uids_from(s, &list))).flatten()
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
    let st = untracked(s);
    if !st.filter.text.trim().is_empty() { return false; }
    let mode = model::effective_mode(st.doc.mode, servers(s));
    if mode == Mode::None { return false; }
    let known = |prefix: &str, seed: &str| {
        st.doc.group_order.iter().any(|k| k.strip_prefix(prefix) == Some(seed))
            && st.doc.colors.keys().any(|k| k.strip_prefix(prefix) == Some(seed))
    };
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
    if !on(s) { return false; }
    let stamp = auto_stamp(s);
    let active = crate::servers::runtime::active(s);
    let already_seen = layout(s).seen_auto.borrow().as_ref().is_some_and(|(st, act)| *st == stamp && act == active);
    if already_seen { return false; }
    if !has_unremembered_auto_group(s) {
        store_auto_stamp(s, stamp);
        return false;
    }
    let Some((group_order, colors)) = groups_for(s).and_then(|gs| model::remember_auto_groups(&gs, &untracked(s).doc)) else {
        store_auto_stamp(s, stamp);
        return false;
    };
    update(s, |d| { d.group_order = group_order; d.colors = colors; });
    store_auto_stamp(s, auto_stamp(s));
    true
}

pub fn reorder(s: &mut App, keys: &[String]) {
    let rank: FxHashMap<&str, usize> = keys.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
    let mut tabs: Vec<Tab> = s.tabs.to_vec();
    // `tab_key` allocates: cache each tab's rank once (still a stable sort) rather than building
    // two keys per comparison.
    tabs.sort_by_cached_key(|t| rank.get(tab_key(t).as_str()).copied().unwrap_or(usize::MAX));
    if tabs != *s.tabs {
        *s.tabs = tabs;
        s.save_tabs();
    }
}

/// Immediately keeps manual group tabs contiguous in `s.tabs` so visual order and `Mod+1..9` /
/// `Close tabs below` never diverge after `assign`, `create`, or switching to `Mode::None`.
fn canonicalize_now(s: &mut App) {
    if effective_mode(s) != Mode::None { return; }
    let keys = tab_keys(s);
    let (has_groups, canonical) = {
        let doc = &state(s).doc;
        (!doc.manual_groups.is_empty(), model::canonical_order(&keys, &doc.manual_assignments))
    };
    if has_groups && canonical != keys {
        reorder(s, &canonical);
        state_mut(s).seen_tabs = tab_keys(s);
    }
}

fn prune_rects(s: &App, keys: &[String]) {
    let mut rects = layout(s).rects.borrow_mut();
    if !on(s) {
        if !rects.is_empty() { rects.clear(); rects.shrink_to_fit(); }
        return;
    }
    let gs = groups_for(s);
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
        let (has_drag, has_rename) = (!matches!(untracked(s).drag, drag::State::Idle), !matches!(untracked(s).rename, Rename::Idle));
        if has_drag { state_mut(s).drag = drag::State::Idle; changed = true; }
        if has_rename { rename_step(s, RenameEvent::Done, tx); changed = true; }
        // When disabled, never reorder tabs, prune saved state, or dirty steady-state frames.
        if !s.settings.tab_groups() { return changed; }
    }

    // 220 ms combine-tabs dwell timer.
    if let Some(due) = untracked(s).drag.dwell_due() {
        if now >= due {
            drag_step(s, drag::Event::Tick { now }, tx);
            changed = true;
        } else {
            tx.wake_after(Duration::from_secs_f64((due - now).max(0.005)));
        }
    }

    let tabs_ver = rune::Tracked::version(&s.tabs);
    if layout(s).seen_tabs_ver.get() != Some(tabs_ver) {
        let keys = tab_keys(s);
        if keys != untracked(s).seen_tabs {
            let prev_seen = untracked(s).seen_tabs.clone();
            let reconciled = model::reconcile(&prev_seen, &keys, &untracked(s).doc.manual_assignments);
            history::note_promotions(s, &prev_seen, &keys);
            state_mut(s).seen_tabs.clone_from(&keys);
            changed = true;
            if let Some(assignments) = reconciled {
                update(s, |d| { d.manual_assignments = assignments; history::prune_manual_meta(d); });
            }
            if on(s) { canonicalize_now(s); }
        }
        prune_rects(s, &keys);
        layout(s).seen_tabs_ver.set(Some(rune::Tracked::version(&s.tabs)));
    }

    enum RenamePoll {
        Focused,
        Retry { first: bool, wait: Duration },
        Done,
    }
    let surface_shown = |s: &App| {
        on(s)
            && s.nav_surface() == crate::tabs::actions::NavSurface::TabGroups
            && (*s.sidebar_open || s.peek_state().open())
            && !s.settings_open()
            && !s.window.is_settings()
            && !s.kernel.overlays.has_kind(OverlayKind::Dialog)
    };
    let rename_action = match &untracked(s).rename {
        Rename::Idle => {
            if layout(s).rename_arm_deadline.get().is_some() {
                layout(s).rename_arm_deadline.set(None);
            }
            None
        }
        Rename::Arming { group, field } => {
            let group_exists =
                surface_shown(s) && groups_for(s).is_some_and(|gs| gs.iter().any(|g| g.key == *group));
            if !group_exists {
                layout(s).rename_arm_deadline.set(None);
                Some(RenamePoll::Done)
            } else if field.focused {
                Some(RenamePoll::Focused)
            } else {
                let arm_deadline = &layout(s).rename_arm_deadline;
                let now_inst = rune::time::Instant::now();
                match arm_deadline.get() {
                    None => {
                        arm_deadline.set(Some(now_inst + RENAME_ARM_TIMEOUT));
                        Some(RenamePoll::Retry { first: true, wait: Duration::ZERO })
                    }
                    Some(deadline) if now_inst >= deadline => {
                        arm_deadline.set(None);
                        Some(RenamePoll::Done)
                    }
                    Some(deadline) => Some(RenamePoll::Retry {
                        first: false,
                        wait: deadline.saturating_duration_since(now_inst).min(RENAME_ARM_STEP),
                    }),
                }
            }
        }
        Rename::Editing { group, field } => {
            if layout(s).rename_arm_deadline.get().is_some() {
                layout(s).rename_arm_deadline.set(None);
            }
            if !field.focused
                || !surface_shown(s)
                || !groups_for(s).is_some_and(|gs| gs.iter().any(|g| g.key == *group))
            {
                Some(RenamePoll::Done)
            } else {
                None
            }
        }
    };
    match rename_action {
        None => {}
        Some(RenamePoll::Focused) => {
            layout(s).rename_arm_deadline.set(None);
            rename_step(s, RenameEvent::Focused(true), tx);
            changed = true;
        }
        Some(RenamePoll::Retry { first, wait }) => {
            if first {
                tx.focus_when_shown("tab-group-name", false);
            }
            tx.wake_after(wait);
        }
        Some(RenamePoll::Done) => {
            layout(s).rename_arm_deadline.set(None);
            rename_step(s, RenameEvent::Done, tx);
            changed = true;
        }
    }

    let cur_ver = current_ver(s);
    if layout(s).seen_current_ver.get() != Some(cur_ver) {
        let current = s.current_tab();
        if untracked(s).seen_current != current {
            state_mut(s).seen_current = current.clone();
            if on(s) { expand_current(s, current.as_deref()); }
            changed = true;
        }
        layout(s).seen_current_ver.set(Some(cur_ver));
    }
    changed | remember_auto(s)
}

fn expand_current(s: &mut App, current: Option<&str>) {
    let Some(at) = current.and_then(|uid| s.tabs.iter().position(|t| t.uid() == uid)) else { return };
    let owner = groups_for(s).into_iter().flatten().find(|g| g.collapsed && g.all.contains(&at)).map(|g| g.key);
    if let Some(key) = owner {
        update(s, |d| { d.collapsed.insert(key, false); history::prune_manual_meta(d); });
    }
}
