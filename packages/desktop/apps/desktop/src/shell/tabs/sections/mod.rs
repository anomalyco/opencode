//! Side tab sections (desktop host): side tabs a person picks several of with ⌘-click and
//! ⇧-click, acts on together from a right-click, and gathers under quiet named headers (⌘G).
//!
//! Every window shares one set of sections (`sidebar.sections` in the global store, changes
//! carried live to the other windows); each window's tab order is its list's (`model`): a closed
//! draft leaves its section, and a section left empty goes. A closed session stays in its section,
//! which the Recent sidebar lists too (`sessions`).

mod old_groups;
mod ops;
pub mod sessions;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use opencode_kernel::{EscapeLayer, Feature, KernelBuilder, OverlayKind, OverlayRegistration, Slot};
use rune::{KeyEvent, Live as RuneLive, ScrollPos, Tx};
use rustc_hash::{FxHashMap, FxHashSet};

pub use model::{Doc, Drop, Entry, Laid, Section};
pub use opencode_runtime::sections::{drag, model, naming, select};
pub use ops::{
    clear_selection, close_tabs, closed_membership, delete, header_drag, header_press,
    move_to, on_tab_closed, press, put_back, remove_section, reopen_tab_index,
    reorder_section, restore_closed, run_undo, session_count, tab_drag, toggle, undo_at, ungroup,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use ops::{land, torn_out};
pub(crate) use ops::{shown_items, viewport_bounds_from_items_y};

use crate::App;
use crate::tabs::Tab;
use crate::tabs::pins::{self, PinItem, PinsDoc};

const _: () = assert!(model::HEAD_H.to_bits() == crate::view::sidebar::section_head::H.to_bits());
const _: () =
    assert!(model::TWO_LINE_H.to_bits() == crate::shell::navigation::row::TWO_LINE_H.to_bits());

/// A window's sections, its selection, the name being edited and the drag.
#[derive(Default)]
pub struct SectionsState {
    pub doc: Doc,
    pub selection: select::Selection,
    pub naming: naming::Naming,
    pub drag: drag::DragState,
    pub(crate) history: crate::tabs::undo_history::UndoHistory<Doc>,
    /// Group by Project's folded groups (`model::GROUP` ids), saved beside the sections.
    pub folded: Vec<String>,
    /// Group by Project's groups in the order they were dragged to (`model::GROUP` ids), saved
    /// beside the folds; a group not in it goes after, by name.
    pub group_order: Vec<String>,
    /// The tabs open when last looked (`Tab::uid`): one gone leaves its section.
    seen: Vec<String>,
    /// `Tracked::version(&s.tabs)` when `seen` was last synced (skips `Vec<String>` alloc on idle frames).
    seen_tabs_ver: Cell<Option<u64>>,
}

pub static SECTIONS: Slot<SectionsState> = Slot::new();

/// What the rows and scroll viewport report without redrawing: laid-out rects and scroll viewport
/// rect + offset for drag auto-scroll and floating overlay placement.
pub struct Live {
    pub rects: RefCell<FxHashMap<String, [f32; 4]>>,
    /// `scroll_pos.offset[1]` when `"content"` (`sidebar-sections-items`) last reported `on_layout_tx`.
    pub content_scroll_y: Cell<f32>,
    /// Last `tx.clock()` timestamp when `auto_scroll` stepped, keeping velocity uniform at 60/120 Hz.
    pub last_auto_scroll_at: Cell<Option<f64>>,
    pub scroll_rect: RuneLive<[f32; 4]>,
    pub scroll_pos: Rc<Cell<ScrollPos>>,
    /// Untracked key of the focused tab (`uid`) or header (`head:{id}`) so viewport banding
    /// keeps the keyboard-focused row and its immediate logical neighbors mounted.
    pub focused_key: RefCell<Option<String>>,
    /// Whether `sections::list` is currently viewport-banded (so focus changes only bump
    /// `BAND_FOCUS` and trigger neighbor-window rebuilds when banding is active).
    pub banded: Cell<bool>,
    /// Each drawn tab's place when the list last drew, by uid: its section's id, or empty when
    /// it's in no section. A tab whose place changed outside a drag fades out and in rather than
    /// flying (`sections::list`).
    pub places: RefCell<HashMap<String, Box<str>>>,
    /// Whether the dragged tab is out past the horizontal tear-out threshold.
    tearing: Cell<bool>,
    rename_arm_deadline: Cell<Option<rune::time::Instant>>,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            rects: RefCell::new(FxHashMap::default()),
            content_scroll_y: Cell::new(0.0),
            last_auto_scroll_at: Cell::new(None),
            scroll_rect: RuneLive::new([0.0; 4]),
            scroll_pos: Rc::new(Cell::new(ScrollPos::default())),
            focused_key: RefCell::new(None),
            banded: Cell::new(false),
            places: RefCell::new(HashMap::new()),
            tearing: Cell::new(false),
            rename_arm_deadline: Cell::new(None),
        }
    }
}

pub static LIVE: Slot<Live> = Slot::new();
/// Revision counter bumped on focus changes only while `sections::list` is viewport-banded.
pub static BAND_FOCUS: Slot<u64> = Slot::new();

/// The sections' key: in the global store, and in a window's own row (Group by Project's folds;
/// before sections were shared, its sections too).
const ROW: &str = "sidebar.sections";
const GLOBAL: &str = "opencode.global.dat";
pub const OVERLAY_ID: &str = "sidebar.sections";
/// The name field's key.
pub const FIELD: &str = "sidebar-section-name";
const RENAME_ARM_TIMEOUT: Duration = Duration::from_millis(500);
const RENAME_ARM_STEP: Duration = Duration::from_millis(16);
/// The scroll viewport's key.
pub const SCROLL_KEY: &str = "sidebar-sections-scroll";
/// The items column's key inside `SCROLL_KEY`.
pub const ITEMS_KEY: &str = "sidebar-sections-items";

pub struct SidebarSectionsFeature;

impl Feature<App> for SidebarSectionsFeature {
    fn id(&self) -> &'static str {
        "feature.sidebar-sections"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&SECTIONS);
        builder.register_slot(&LIVE);
        builder.register_slot(&BAND_FOCUS);
        builder.schedule(crate::tick::stage::REACT_SHELL, "sidebar-sections.poll", poll);
        // ⌘G gathers the selection before Find reads it as Find next (Find closed); the floating
        // drag preview draws in `SURFACE_POPOVER` (default key band `LOW`) above the sidebar's
        // scroll clip and edge fades.
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(
                    crate::overlays::layer::SURFACE_POPOVER,
                    crate::view::sidebar::sections::preview::overlay,
                )
                .with_key(key),
        );
        builder.register_escape_layer(EscapeLayer::<App>::new(
            "escape.sidebar_sections_drag",
            crate::overlays::escape_band::CHROME,
            |s| state(s).drag.is_gesture() || ops::torn_out(s),
            |s, _, tx| {
                let now = tx.clock();
                let reduced_motion = *s.appearance_state.reduced_motion;
                ops::cancel_tab_tear(s);
                s.kernel.slots.untracked(&LIVE).last_auto_scroll_at.set(None);
                if drag::step(&mut state_mut(s).drag, drag::Event::Cancel { now, reduced_motion }) == drag::Effect::Redraw {
                    tx.animated();
                }
                if let Some(until) = state(s).drag.land_due() {
                    tx.wake_at(until);
                }
            },
        ));
        builder.register_escape_layer(EscapeLayer::<App>::new(
            "escape.sidebar_sections_naming",
            crate::overlays::escape_band::CHROME,
            |s| state(s).naming.editing().is_some(),
            |s, _, tx| {
                naming_step(s, naming::Event::Cancel, tx);
                tx.blur();
            },
        ));
        builder.register_escape_layer(EscapeLayer::<App>::new(
            "escape.sidebar_sections",
            crate::overlays::escape_band::FALLBACK,
            |s| !state(s).selection.is_empty(),
            |s, _, tx| {
                tx.instant();
                clear_selection(s);
            },
        ));
    }
}

/// Tracks focus inside `sections::list` so viewport banding keeps the focused item and its
/// immediate logical neighbors mounted and scrolls keyboard focus into view.
pub fn on_band_focus(s: &mut App, key: &str, anchor: &str, focused: bool, tx: &mut Tx) {
    let live = s.kernel.slots.untracked(&LIVE);
    let changed = {
        let mut slot = live.focused_key.borrow_mut();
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
    let banded = live.banded.get();
    let scrolled = focused && banded && tx.focus_visible();
    if scrolled {
        tx.scroll_into_view_in(SCROLL_KEY, anchor.to_owned());
    }
    if changed && banded {
        let rev = s.kernel.slots.get_mut(&BAND_FOCUS);
        *rev = rev.wrapping_add(1);
        tx.instant();
    } else if !scrolled {
        tx.live_only();
    }
}

pub fn state(s: &App) -> &SectionsState {
    s.kernel.slots.get(&SECTIONS)
}

pub(crate) fn state_mut(s: &mut App) -> &mut SectionsState {
    s.kernel.slots.get_mut(&SECTIONS)
}

/// Steps inline section naming, resetting the bounded arming deadline on start and exit.
pub fn naming_step(s: &mut App, event: naming::Event<'_>, tx: &mut Tx) {
    let starting = matches!(event, naming::Event::Start { .. });
    ops::naming_step(s, event, tx);
    let naming = &s.kernel.slots.untracked(&SECTIONS).naming;
    if starting || !matches!(naming, naming::Naming::Arming { .. }) {
        s.kernel.slots.untracked(&LIVE).rename_arm_deadline.set(None);
    }
    if starting && matches!(naming, naming::Naming::Arming { .. }) {
        tx.focus_when_shown(FIELD, false);
    }
}

/// A new section of `uids` in place where the first of them stands, resetting the arming deadline.
pub fn create(s: &mut App, uids: &[String], tx: &mut Tx) {
    let prev = s.kernel.slots.version(&SECTIONS);
    ops::create(s, uids, tx);
    if s.kernel.slots.version(&SECTIONS) != prev
        && matches!(s.kernel.slots.untracked(&SECTIONS).naming, naming::Naming::Arming { .. })
    {
        s.kernel.slots.untracked(&LIVE).rename_arm_deadline.set(None);
        tx.focus_when_shown(FIELD, false);
    }
}

/// Rename section `id` in place, resetting the arming deadline.
pub fn start_rename(s: &mut App, id: &str, tx: &mut Tx) {
    let prev = s.kernel.slots.version(&SECTIONS);
    ops::start_rename(s, id, tx);
    if s.kernel.slots.version(&SECTIONS) != prev
        && matches!(s.kernel.slots.untracked(&SECTIONS).naming, naming::Naming::Arming { .. })
    {
        s.kernel.slots.untracked(&LIVE).rename_arm_deadline.set(None);
        tx.focus_when_shown(FIELD, false);
    }
}

/// Window-space `[x, y, w, h]` of `sidebar-sections-items`, accounting for any instant
/// `auto_scroll` step applied since `"content"` last reported `on_layout_tx`.
pub fn items_window_box(s: &App) -> Option<[f32; 4]> {
    let live = s.kernel.slots.untracked(&LIVE);
    let mut r = *live.rects.borrow().get("content")?;
    if r[2] <= 0.0 {
        return None;
    }
    r[1] += live.content_scroll_y.get() - live.scroll_pos.get().offset[1];
    Some(r)
}

/// Whether the sidebar lists its tabs in sections now: the Sidebar sorted by Manual, in a window
/// wide enough for its sidebar.
pub fn on(s: &App) -> bool {
    s.nav_surface() == crate::tabs::actions::NavSurface::Tabs && s.settings.new_navigation.manual_list()
}

/// Whether the Recent sidebar lists the sections now (names are edited in its headers too).
pub fn in_recent(s: &App) -> bool {
    s.nav_surface() == crate::tabs::actions::NavSurface::Sessions
}

/// Borrowed pin lookup over `pins::PINS`: reads the reactive slot at most once on the first
/// non-draft tab, skips allocation when empty or tiny, and indexes into a set for larger lists.
enum Pinned<'a> {
    Unloaded,
    Empty,
    Scan(&'a PinsDoc),
    Set(FxHashSet<(&'a str, &'a str)>),
}

impl<'a> Pinned<'a> {
    fn holds(&mut self, s: &'a App, tab: &Tab) -> bool {
        if tab.is_draft() {
            return false;
        }
        if matches!(self, Self::Unloaded) {
            let doc = &pins::state(s).doc;
            let count: usize = doc.items.iter().map(|item| match item {
                PinItem::Session(_) => 1,
                PinItem::Group(g) => g.sessions.len(),
            }).sum();
            *self = if count == 0 {
                Self::Empty
            } else if count <= 8 || rune::Tracked::untracked(&s.tabs).len() <= 4 {
                Self::Scan(doc)
            } else {
                let mut set = FxHashSet::with_capacity_and_hasher(count, Default::default());
                for r in doc.refs() {
                    set.insert((r.server.as_str(), r.session_id.as_str()));
                }
                Self::Set(set)
            };
        }
        match &*self {
            Self::Unloaded | Self::Empty => false,
            Self::Scan(doc) => doc.is_pinned_on(&tab.server, &tab.id),
            Self::Set(set) => set.contains(&(tab.server.as_str(), tab.id.as_str())),
        }
    }
}

/// Every open unpinned tab's uid in tab order, including `STRIP_MOTION.coming` and hidden-server
/// tabs so canonicalizing `Doc` and `s.tabs` never drops or displaces them.
pub(crate) fn unpinned_uids(s: &App) -> Vec<String> {
    let mut pinned = Pinned::Unloaded;
    s.tabs.iter().filter(|t| !pinned.holds(s, t)).map(Tab::uid).collect()
}

/// The tabs the list shows (a pinned one is in the pinned area): index and uid.
pub fn shown(s: &App) -> Vec<(usize, String)> {
    let mut pinned = Pinned::Unloaded;
    s.tabs.iter().enumerate().filter(|(_, t)| s.tab_in_strip(t) && !pinned.holds(s, t)).map(|(i, t)| (i, t.uid())).collect()
}

/// Zero-allocation check matching
/// `laid(s).visible().any(|i| s.tabs.get(i).is_some_and(|t| t.uid_eq(uid)))`.
///
/// Preserves tracked subscriptions on `s.tabs`, `STRIP_MOTION`, `pins::PINS`, `SECTIONS` (`doc`
/// and `folded`), and `s.settings` alongside server/owner visibility checks. Skips `s.projects`
/// on the common path (Group by Project off, user section, draft tab, or no matching folded
/// project group) and keeps the single-tab project lookup tracked when a matching folded project
/// group exists so visibility changes cannot go stale.
pub fn is_tab_visible(s: &App, uid: &str) -> bool {
    let tabs = &*s.tabs;
    let Some((tab_idx, tab)) = tabs.iter().enumerate().find(|(_, t)| t.uid_eq(uid)) else {
        return false;
    };
    if !s.tab_in_strip(tab) || pins::holds(s, tab) {
        return false;
    }
    let st = state(s);
    let grouped = on(s)
        && s.settings.new_navigation.manual_group_by
            == crate::settings::new_navigation::ManualGroupBy::Project;
    if let Some(sec) = st.doc.section_of(uid) {
        // `model::{items, lay}` emit only the first encountered section per `id` in `shown` order.
        let emitted = if st.doc.sections.iter().filter(|other| other.id == sec.id).count() > 1 {
            let winner = tabs[..tab_idx]
                .iter()
                .find_map(|other| {
                    let owner = st.doc.section_of(other.uid_str())?;
                    (owner.id == sec.id && s.tab_in_strip(other) && !pins::holds(s, other))
                        .then_some(owner)
                })
                .unwrap_or(sec);
            if !std::ptr::eq(winner, sec) && !winner.members.iter().any(|m| m == uid) {
                return false;
            }
            winner
        } else {
            sec
        };
        if !grouped || !model::is_group(&emitted.id) {
            return !emitted.collapsed;
        }
    }
    if !grouped || st.folded.is_empty() {
        return true;
    }
    let server = tab.server.as_str();
    let matches_folded = |project_id: Option<&str>| {
        st.folded.iter().any(|f| {
            let Some(rest) = f.strip_prefix(model::GROUP) else {
                return false;
            };
            match project_id {
                Some(pid) => {
                    rest.strip_prefix(server)
                        .and_then(|tail| tail.strip_prefix('\0'))
                        == Some(pid)
                }
                None => rest.is_empty(),
            }
        })
    };
    let maybe_folded = st.folded.iter().any(|f| {
        f.strip_prefix(model::GROUP).is_some_and(|rest| {
            rest.is_empty() || rest.strip_prefix(server).is_some_and(|tail| tail.starts_with('\0'))
        })
    });
    if !maybe_folded {
        return true;
    }
    let project_id = crate::view::tab_strip::project_of(s, tab).map(|p| p.id.as_str());
    !matches_folded(project_id)
}

pub fn laid(s: &App) -> Laid {
    lay_in(s, &shown(s))
}

/// Lays `shown` out by the sections, and under Group by Project the rest by project.
fn lay_in(s: &App, shown: &[(usize, String)]) -> Laid {
    let g = grouping(s);
    if g.groups.is_empty() {
        return model::lay(&state(s).doc, shown);
    }
    let order: Vec<String> = shown.iter().map(|(_, u)| u.clone()).collect();
    let mut items = model::items(&state(s).doc, &order);
    model::regroup(&mut items, &g);
    model::lay_items(items, shown)
}

/// Group-by-Project `(id, name)` for `tab` in `s`.
pub(crate) fn project_group(s: &App, tab: &Tab) -> (String, String) {
    match crate::view::tab_strip::project_of(s, tab) {
        Some(pr) => (format!("{}{}\0{}", model::GROUP, tab.server.as_str(), pr.id), pr.name.clone()),
        None => (model::GROUP.to_owned(), opencode_i18n::t!("navigation.section.noProject").to_owned()),
    }
}

/// The Sidebar sorted by Manual's Group by Project, from each open tab's project; empty when off.
pub(crate) fn grouping(s: &App) -> model::Grouping {
    use crate::settings::new_navigation::ManualGroupBy;
    if !on(s) || s.settings.new_navigation.manual_group_by != ManualGroupBy::Project {
        return model::Grouping::default();
    }
    let mut g = model::Grouping { folded: state(s).folded.clone(), ..model::Grouping::default() };
    for t in s.tabs.iter() {
        let (id, name) = project_group(s, t);
        if !g.groups.iter().any(|(known, _)| *known == id) {
            g.groups.push((id.clone(), name));
        }
        g.of.insert(t.uid(), id);
    }
    // Pinned projects first, then where they were dragged to, then by name; no project goes last.
    let pinned = crate::shell::navigation::project_order::preferences();
    let pin_rank = |id: &str| u8::from(!pinned.pinned(id));
    let rank = |id: &str| state(s).group_order.iter().position(|o| o == id).unwrap_or(usize::MAX);
    g.groups.sort_by(|a, b| {
        pin_rank(&a.0)
            .cmp(&pin_rank(&b.0))
            .then_with(|| rank(&a.0).cmp(&rank(&b.0)))
            .then_with(|| (a.0 == model::GROUP).cmp(&(b.0 == model::GROUP)))
            .then_with(|| rune::text::compare_names(&a.1, &b.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    g
}

/// Group by Project's groups in `shown`'s order, in either sort: the groups not shown stay
/// just above the shown group they were above in `group_order`. Saved.
pub(crate) fn order_groups(s: &mut App, shown: &[String]) {
    let order = model::merged_order(&state(s).group_order, shown);
    if order != state(s).group_order {
        state_mut(s).group_order = order;
        save(s);
    }
}

/// The tabs as listed, a folded section's hidden (⌘1–9 and ⇧-click run through these).
pub fn visible_uids(s: &App) -> Option<Vec<String>> {
    if !on(s) {
        return None;
    }
    Some(laid(s).visible().filter_map(|i| s.tabs.get(i).map(Tab::uid)).collect())
}

/// Next visible tab UID when closing `uid` while sidebar sections are active, keeping collapsed
/// sections closed instead of stepping into a hidden member tab.
pub fn next_visible_after_closing(s: &App, uid: &str) -> Option<String> {
    let mut visible = visible_uids(s)?;
    visible.retain(|u| u == uid || !crate::tabs::strip_motion::closing_uid(s, u));
    let at = visible.iter().position(|u| u == uid)?;
    visible.get(at + 1).or_else(|| at.checked_sub(1).and_then(|p| visible.get(p))).cloned()
}

/// Every open unpinned tab in section-canonical order, folded, `coming`, and hidden-server ones included.
pub(crate) fn listed_uids(s: &App) -> Vec<String> {
    let mut pinned = Pinned::Unloaded;
    let unpinned: Vec<(usize, String)> = s
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| !pinned.holds(s, t))
        .map(|(i, t)| (i, t.uid()))
        .collect();
    lay_in(s, &unpinned).all().filter_map(|i| s.tabs.get(i).map(Tab::uid)).collect()
}

/// Reads the shared sections and the window's own row (from the boot packet at launch). With no
/// shared sections yet, the first window to open adopts the ones it kept for itself before
/// sections were shared. The old sidebar's groups and legacy `tabs.groups` become sections once
/// (`old_groups`). Pre-`v: 2` rows are upgraded in place without hoisting sections above loose
/// tabs. Another window's drafts stay in their sections: this one only lists its own.
pub fn restore(s: &mut App) {
    let ns = opencode_storage::window_namespace(&s.window.id);
    let own = crate::storage::json(&ns, ROW);
    let shared = crate::storage::json(GLOBAL, ROW);
    let adopted = shared.is_none() && own.as_ref().is_some_and(|v| v["sections"].is_array());
    let saved = if adopted { own.as_ref() } else { shared.as_ref() };
    let mut doc = saved.map(Doc::from_json).unwrap_or_default();
    let old_groups = old_groups::convert(&mut doc);
    let old_tab_groups = (!s.window.id.is_empty())
        .then(|| old_groups::convert_tab_groups(&mut doc, &ns, &s.tabs))
        .flatten();
    let tab_groups_added = old_tab_groups.as_ref().is_some_and(|(_, added)| *added);
    let legacy = saved.is_some_and(|v| v["v"].as_u64() != Some(2));
    if crate::attended() {
        if adopted || legacy || old_groups.is_some() || tab_groups_added {
            crate::storage::set_json(GLOBAL, ROW, &doc.to_json());
        }
        if let Some(old) = old_groups {
            old_groups::mark(old);
        }
        if let Some((old, _)) = old_tab_groups {
            old_groups::mark_tab_groups(&ns, old);
        }
    }
    let uids: Vec<String> = s.tabs.iter().map(Tab::uid).collect();
    let strings = |key: &str| -> Vec<String> {
        own.as_ref().and_then(|v| v[key].as_array()).map(|a| a.iter().filter_map(|f| f.as_str().map(str::to_owned)).collect()).unwrap_or_default()
    };
    let (folded, group_order) = (strings("folded"), strings("groups"));
    let tabs_ver = rune::Tracked::version(&s.tabs);
    let st = state_mut(s);
    st.doc = doc;
    st.folded = folded;
    st.group_order = group_order;
    st.seen = uids;
    st.seen_tabs_ver.set(Some(tabs_ver));
    if tab_groups_added && crate::attended() {
        crate::windows::sync_sections(&s.window.id, &state(s).doc);
    }
}

/// The window's tabs in `order` (uids); saved when `save` and anything moved.
pub(crate) fn arrange_tabs(s: &mut App, order: &[String], save: bool) {
    let rank: HashMap<&str, usize> = order.iter().enumerate().map(|(i, u)| (u.as_str(), i)).collect();
    let mut sorted: Vec<Tab> = s.tabs.to_vec();
    sorted.sort_by_key(|t| rank.get(t.uid().as_str()).copied().unwrap_or(usize::MAX));
    if sorted != *s.tabs {
        *s.tabs = sorted;
        if save {
            s.save_tabs();
        }
    }
}

fn save(s: &App) {
    if s.persists() {
        crate::storage::set_json(GLOBAL, ROW, &state(s).doc.to_json());
        crate::windows::store::save(&s.window, ROW, &serde_json::json!({ "v": 2, "folded": state(s).folded, "groups": state(s).group_order }));
    }
    crate::windows::sync_sections(&s.window.id, &state(s).doc);
}

/// Another window changed the shared sections: this one shows `doc`, its tabs in the list's
/// order. Whether anything changed.
pub fn adopt(s: &mut App, doc: Doc) -> bool {
    if state(s).doc == doc {
        return false;
    }
    state_mut(s).doc = doc;
    prune_live_rects(s);
    let mut order: Vec<String> = s.tabs.iter().filter(|t| crate::tabs::pins::holds(s, t)).map(Tab::uid).collect();
    order.extend(listed_uids(s));
    arrange_tabs(s, &order, true);
    true
}

fn prune_live_rects(s: &App) {
    let mut rects = s.kernel.slots.untracked(&LIVE).rects.borrow_mut();
    if rects.is_empty() {
        return;
    }
    let sections = &s.kernel.slots.untracked(&SECTIONS).doc.sections;
    rects.retain(|k, _| {
        k == "content"
            || k.strip_prefix("row:").is_some_and(|u| s.tabs.iter().any(|t| t.uid() == u))
            || k.strip_prefix("head:").is_some_and(|id| model::is_group(id) || sections.iter().any(|sec| sec.id == id))
    });
    let len = rects.len();
    if rects.capacity() > (len * 4).max(32) {
        rects.shrink_to((len * 2).max(16));
    }
}

pub(crate) fn update(s: &mut App, f: impl FnOnce(&mut Doc)) {
    f(&mut state_mut(s).doc);
    prune_live_rects(s);
    save(s);
}

pub(crate) fn sync_seen(s: &mut App) {
    let uids: Vec<String> = s.tabs.iter().map(Tab::uid).collect();
    let tabs_ver = rune::Tracked::version(&s.tabs);
    let st = state_mut(s);
    st.selection.step(select::Event::Retain(&uids));
    st.seen = uids;
    st.seen_tabs_ver.set(Some(tabs_ver));
}

/// Moves `from`'s section membership in place to `to` (draft promotion or rollback).
pub(crate) fn rekey(s: &mut App, from: &str, to: &str) {
    if from != to {
        if s.kernel.slots.untracked(&SECTIONS).doc.section_of(from).is_some() {
            update(s, |d| { d.rekey(from, to); });
        }
        state_mut(s).history.rekey(from, to, |d| { d.rekey(from, to); });
        crate::undo::rekey_sections(s, from, to);
    }
    sync_seen(s);
}

/// Clears any non-idle drag or tear-out state when the window loses focus.
pub fn window_left(s: &mut App, tx: &mut Tx) {
    ops::cancel_tab_tear(s);
    s.kernel.slots.untracked(&LIVE).last_auto_scroll_at.set(None);
    if !s.kernel.slots.untracked(&SECTIONS).drag.is_idle() {
        let was_gesture = s.kernel.slots.untracked(&SECTIONS).drag.is_gesture();
        state_mut(s).drag = drag::DragState::Idle;
        if was_gesture {
            tx.animated();
        }
    }
}

fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let active = on(s);
    let named = active || in_recent(s);
    let mut changed = false;
    if !active {
        {
            let mut rects = s.kernel.slots.untracked(&LIVE).rects.borrow_mut();
            if !rects.is_empty() {
                rects.clear();
                rects.shrink_to_fit();
            }
        }
        let (has_sel, has_naming, has_drag) = {
            let u = s.kernel.slots.untracked(&SECTIONS);
            (!u.selection.is_empty(), u.naming.editing().is_some(), !u.drag.is_idle())
        };
        if has_sel {
            clear_selection(s);
            changed = true;
        }
        if has_naming && !named {
            s.kernel.slots.untracked(&LIVE).rename_arm_deadline.set(None);
            naming_step(s, naming::Event::Commit, tx);
            changed = true;
        }
        ops::cancel_tab_tear(s);
        if has_drag {
            state_mut(s).drag = drag::DragState::Idle;
            changed = true;
        }
    }
    if matches!(s.kernel.slots.untracked(&SECTIONS).drag, drag::DragState::Dropped { .. }) {
        drag::step(&mut state_mut(s).drag, drag::Event::Press(None));
        changed = true;
    }
    if let Some(until) = s.kernel.slots.untracked(&SECTIONS).drag.land_due() {
        if now >= until {
            if drag::step(&mut state_mut(s).drag, drag::Event::Tick { now }) == drag::Effect::Redraw {
                changed = true;
            }
        } else {
            tx.wake_at(until);
        }
    }
    let tabs_ver = rune::Tracked::version(&s.tabs);
    if s.kernel.slots.untracked(&SECTIONS).seen_tabs_ver.get() != Some(tabs_ver) {
        let uids: Vec<String> = s.tabs.iter().map(Tab::uid).collect();
        if uids != s.kernel.slots.untracked(&SECTIONS).seen {
            let gone: Vec<String> = s.kernel.slots.untracked(&SECTIONS).seen.iter().filter(|u| !model::lasting(u) && !uids.contains(u)).cloned().collect();
            if !gone.is_empty() && state(s).doc.sections.iter().any(|sec| sec.members.iter().any(|m| gone.contains(m))) {
                update(s, |d| d.pull(&gone));
            }
            let st = state_mut(s);
            st.selection.step(select::Event::Retain(&uids));
            st.seen = uids;
            changed = true;
        }
        prune_live_rects(s);
        s.kernel.slots.untracked(&SECTIONS).seen_tabs_ver.set(Some(tabs_ver));
    }
    enum NamingPoll {
        Focused,
        Retry { first: bool, wait: Duration },
        Commit,
        Blur,
    }
    let surface_shown = |s: &App| {
        named
            && (*s.sidebar_open || s.peek_state().open())
            && !s.settings_open()
            && !s.window.is_settings()
            && !s.kernel.overlays.has_kind(OverlayKind::Dialog)
    };
    let naming_action = match &s.kernel.slots.untracked(&SECTIONS).naming {
        naming::Naming::Idle => {
            let arm_deadline = &s.kernel.slots.untracked(&LIVE).rename_arm_deadline;
            if arm_deadline.get().is_some() {
                arm_deadline.set(None);
            }
            None
        }
        naming::Naming::Arming { section, field, .. } => {
            let st = s.kernel.slots.untracked(&SECTIONS);
            if !surface_shown(s) || st.doc.get(section).is_none() {
                s.kernel.slots.untracked(&LIVE).rename_arm_deadline.set(None);
                Some(NamingPoll::Commit)
            } else if field.focused {
                Some(NamingPoll::Focused)
            } else {
                let arm_deadline = &s.kernel.slots.untracked(&LIVE).rename_arm_deadline;
                let now_inst = rune::time::Instant::now();
                match arm_deadline.get() {
                    None => {
                        arm_deadline.set(Some(now_inst + RENAME_ARM_TIMEOUT));
                        Some(NamingPoll::Retry { first: true, wait: Duration::ZERO })
                    }
                    Some(deadline) if now_inst >= deadline => {
                        arm_deadline.set(None);
                        Some(NamingPoll::Commit)
                    }
                    Some(deadline) => Some(NamingPoll::Retry {
                        first: false,
                        wait: deadline.saturating_duration_since(now_inst).min(RENAME_ARM_STEP),
                    }),
                }
            }
        }
        naming::Naming::Editing { section, field, .. } => {
            let arm_deadline = &s.kernel.slots.untracked(&LIVE).rename_arm_deadline;
            if arm_deadline.get().is_some() {
                arm_deadline.set(None);
            }
            let st = s.kernel.slots.untracked(&SECTIONS);
            if st.doc.get(section).is_none() {
                Some(NamingPoll::Commit)
            } else if !field.focused || !surface_shown(s) {
                Some(NamingPoll::Blur)
            } else {
                None
            }
        }
    };
    match naming_action {
        None => {}
        Some(NamingPoll::Focused) => {
            s.kernel.slots.untracked(&LIVE).rename_arm_deadline.set(None);
            naming_step(s, naming::Event::Focused(true), tx);
            changed = true;
        }
        Some(NamingPoll::Retry { first, wait }) => {
            if first {
                tx.focus_when_shown(FIELD, false);
            }
            tx.wake_after(wait);
        }
        Some(NamingPoll::Commit) => {
            s.kernel.slots.untracked(&LIVE).rename_arm_deadline.set(None);
            naming_step(s, naming::Event::Commit, tx);
            changed = true;
        }
        Some(NamingPoll::Blur) => {
            s.kernel.slots.untracked(&LIVE).rename_arm_deadline.set(None);
            naming_step(s, naming::Event::Focused(false), tx);
            changed = true;
        }
    }
    changed
}

/// `Bind::GroupTabs` (⌘G / Ctrl+G by default) with tabs selected: a new section of them. Find's
/// own `Bind::FindNext` keeps the key while its bar is open.
fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !crate::keymap::Bind::GroupTabs.matches_tx(ev, tx) || state(s).selection.is_empty() || !on(s) || s.settings_open() {
        return false;
    }
    if s.kernel.slots.get(&crate::find::FIND).is_open() && crate::keymap::Bind::FindNext.matches_tx(ev, tx) {
        return false;
    }
    let uids = state(s).selection.uids().to_vec();
    create(s, &uids, tx);
    true
}
