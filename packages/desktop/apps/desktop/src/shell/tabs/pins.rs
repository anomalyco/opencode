//! Pinned sessions and pin groups for the navigation (`packages/app/src/shell/tabs/pins.ts`,
//! `pinned-area.tsx`, #64668).
//!
//! Groups exist only among pins (Arc's folders): grouping a session pins it, and unpinning removes
//! it from its group (pruning empty groups). Persisted globally in `opencode.global.dat` under
//! `"navigation.pins"` in Desktop's exact JSON shape.

use std::collections::{HashMap, HashSet};

use opencode_i18n::t;
use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
pub use opencode_runtime::pins::{AUTO_COLORS, PinColor, PinGroup, PinItem, PinRef, PinsDoc};
use rune::Tx;

use crate::App;
use crate::popup::Item;
use crate::session::meta::status::MarksSnapshot;
use crate::session_menu::Line;
use crate::tabs::Tab;

pub static PINS: Slot<PinsState> = Slot::new();

const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "navigation.pins";

#[derive(Default)]
pub struct PinsState {
    pub doc: PinsDoc,
}

pub fn state(s: &App) -> &PinsState {
    s.kernel.slots.get(&PINS)
}

fn state_mut(s: &mut App) -> &mut PinsState {
    s.kernel.slots.get_mut(&PINS)
}

pub fn restore(s: &mut App) {
    let doc = crate::storage::json(GLOBAL, KEY).map(|v| PinsDoc::from_json(&v)).unwrap_or_default();
    state_mut(s).doc = doc;
}

fn save(s: &App) {
    if s.persists() {
        crate::storage::set_json(GLOBAL, KEY, &state(s).doc.to_json());
    }
}

pub fn update(s: &mut App, f: impl FnOnce(&mut PinsDoc) -> bool) {
    if f(&mut state_mut(s).doc) {
        save(s);
    }
}

pub fn is_current(s: &App, r: &PinRef) -> bool {
    if s.settings_open() {
        return false;
    }
    match &*s.route {
        crate::Route::Session { id, server } => *server == r.server && s.root_of(id) == r.session_id,
        _ => false,
    }
}

/// Zero-allocation equivalent of `r.uid() == uid`.
///
/// `PinRef` lives in `opencode-runtime`, so this stays a free helper rather than an inherent method.
#[inline]
pub(crate) fn uid_eq(r: &PinRef, uid: &str) -> bool {
    crate::tabs::session_uid_eq(&r.server, &r.session_id, uid)
}

fn should_index(pins: usize, tabs: usize) -> bool {
    pins > 2 && tabs > 8
}

/// Counts total pinned session references across loose pins and groups in `items`.
pub(crate) fn item_pin_count(items: &[PinItem]) -> usize {
    items
        .iter()
        .map(|item| match item {
            PinItem::Session(_) => 1,
            PinItem::Group(g) => g.sessions.len(),
        })
        .sum()
}

fn find_tab<'a>(tabs: &'a [Tab], r: &PinRef) -> Option<&'a Tab> {
    tabs.iter().find(|t| !t.is_draft() && t.is(&r.server, &r.session_id))
}

/// Borrowed non-draft tab lookup keyed by `(server, session_id)` with first-match semantics.
///
/// Uses `std::collections::HashMap` (SipHash) and skips allocation when `lookups <= 2` or
/// `tabs.len() <= 8`.
pub(crate) enum TabIndex<'a> {
    Scan(&'a [Tab]),
    Map(HashMap<(&'a str, &'a str), &'a Tab>),
}

impl<'a> TabIndex<'a> {
    pub(crate) fn new(tabs: &'a [Tab], lookups: usize) -> Self {
        if !should_index(lookups, tabs.len()) {
            return Self::Scan(tabs);
        }
        let count = tabs.iter().filter(|t| !t.is_draft()).count();
        if count == 0 {
            return Self::Scan(&[]);
        }
        let mut map = HashMap::with_capacity(count);
        for t in tabs {
            if !t.is_draft() {
                map.entry((t.server.as_str(), t.id.as_str())).or_insert(t);
            }
        }
        Self::Map(map)
    }

    pub(crate) fn get(&self, r: &PinRef) -> Option<&'a Tab> {
        match self {
            Self::Scan(tabs) => find_tab(tabs, r),
            Self::Map(map) => map.get(&(r.server.as_str(), r.session_id.as_str())).copied(),
        }
    }
}

enum Pinned<'a> {
    Scan(&'a PinsDoc),
    Set(HashSet<(&'a str, &'a str)>),
}

/// Allocation-free for small workspaces counterpart to
/// `s.tabs.iter().any(|t| s.tab_in_strip(t) && !holds(s, t))`, preserving lazy `PINS` subscription
/// and using a SipHash `HashSet` once both `pins > 2` and `tabs > 8`.
pub(crate) fn has_unpinned_in_strip(s: &App) -> bool {
    let tabs = &*s.tabs;
    let mut pinned: Option<Pinned<'_>> = None;
    tabs.iter().any(|t| {
        if !s.tab_in_strip(t) {
            return false;
        }
        if t.is_draft() {
            return true;
        }
        let lookup = pinned.get_or_insert_with(|| {
            let doc = &state(s).doc;
            let count = item_pin_count(&doc.items);
            if should_index(count, tabs.len()) {
                let mut set = HashSet::with_capacity(count);
                set.extend(doc.refs().map(|r| (r.server.as_str(), r.session_id.as_str())));
                Pinned::Set(set)
            } else {
                Pinned::Scan(doc)
            }
        });
        match lookup {
            Pinned::Scan(doc) => !doc.is_pinned_on(&t.server, &t.id),
            Pinned::Set(set) => !set.contains(&(t.server.as_str(), t.id.as_str())),
        }
    })
}

pub fn holds(s: &App, tab: &Tab) -> bool {
    !tab.is_draft() && state(s).doc.is_pinned_on(&tab.server, &tab.id)
}

/// Sessions shown for a group: all when open, or only the active session while collapsed.
pub fn visible_in_group<'a>(s: &App, group: &'a PinGroup) -> Vec<&'a PinRef> {
    let collapsed = state(s).doc.collapsed.get(&group.id).copied().unwrap_or(false);
    if collapsed {
        group.sessions.iter().filter(|r| is_current(s, r)).collect()
    } else {
        group.sessions.iter().collect()
    }
}

/// Whether `r` belongs to a visible server, is not hidden by a session owner, and is not
/// currently in Recent's Hidden section.
pub(crate) fn ref_visible(s: &App, r: &PinRef) -> bool {
    !crate::servers::registry::is_hidden(s, &r.server)
        && !crate::plugin_host::services::session::owners::is_hidden(s, &r.session_id)
        && !crate::shell::navigation::hide::is_hidden_pin(s, &r.server, &r.session_id)
}

/// Pinned items belonging to visible (non-hidden) servers (`visibleItems`,
/// `packages/app/src/shell/titlebar/pinned-area.tsx:79-86`, `opencode#67520`).
pub fn visible_items(s: &App) -> Vec<PinItem> {
    let doc = &state(s).doc;
    let mut out = Vec::new();
    for item in &doc.items {
        match item {
            PinItem::Session(r) if ref_visible(s, r) => {
                out.push(PinItem::Session(r.clone()));
            }
            PinItem::Group(g) => {
                let sessions: Vec<PinRef> =
                    g.sessions.iter().filter(|r| ref_visible(s, r)).cloned().collect();
                if !sessions.is_empty() {
                    out.push(PinItem::Group(PinGroup { sessions, ..g.clone() }));
                }
            }
            PinItem::Session(_) => {}
        }
    }
    out
}

/// Zero-allocation check matching
/// `visible_refs(s).iter().any(|r| r.server == *server && r.session_id == root)`.
pub fn is_visible_pin(s: &App, server: &ServerKey, root: &str) -> bool {
    let doc = &state(s).doc;
    doc.items.iter().any(|item| match item {
        PinItem::Session(r) => r.server == *server && r.session_id == root && ref_visible(s, r),
        PinItem::Group(g) => g.sessions.iter().any(|r| {
            r.server == *server
                && r.session_id == root
                && (!doc.collapsed.get(&g.id).copied().unwrap_or(false) || is_current(s, r))
                && ref_visible(s, r)
        }),
    })
}

/// Visible pinned sessions in display order (used for ⌘1–9 numbering and keyboard tab stepping).
pub fn visible_refs(s: &App) -> Vec<PinRef> {
    let mut out = Vec::new();
    for item in visible_items(s) {
        match item {
            PinItem::Session(r) => out.push(r),
            PinItem::Group(g) => out.extend(visible_in_group(s, &g).into_iter().cloned()),
        }
    }
    out
}

pub fn visible_uids(s: &App) -> Vec<String> {
    visible_refs(s).into_iter().map(|r| r.uid()).collect()
}

pub fn open_pin(s: &mut App, r: &PinRef, tx: &mut Tx) {
    crate::servers::runtime::switch(s, &r.server);
    if tx.by_keys() && tx.focus_within("sidebar-sections") {
        s.open_from_tablist(&r.session_id, tx);
    } else {
        s.open(&r.session_id, tx);
    }
}

/// A middle click on a pinned session (`pinned-area.tsx`'s `close`, opencode#66265): unpins it
/// and closes its tab, if one is open.
pub fn close(s: &mut App, r: &PinRef, tx: &mut Tx) {
    tx.instant();
    update(s, |d| d.unpin(r));
    let open = find_tab(&s.tabs, r).map(Tab::uid);
    if let Some(uid) = open {
        s.close_tab(&uid, tx);
    }
}

pub fn new_group(s: &mut App, r: PinRef) {
    let id = crate::windows::store::new_id();
    update(s, |d| {
        let name = d.next_name();
        let color = d.next_color();
        d.create_group(r, id, name, color)
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HiddenMark {
    Attention,
    Failed,
    Unread,
}

/// Precomputes one shared [`MarksSnapshot`] when at least two pins in `items` live on the active
/// server (open or closed, since both query marks in [`status_of_tab`]), skipping snapshot
/// construction when 0 or 1 active-server pins are present.
pub(crate) fn marks_for_items<'a>(s: &'a App, items: &[PinItem]) -> Option<MarksSnapshot<'a>> {
    if item_pin_count(items) < 2 {
        return None;
    }
    let active = crate::servers::runtime::active(s);
    let refs = items.iter().flat_map(|item| match item {
        PinItem::Session(r) => std::slice::from_ref(r),
        PinItem::Group(g) => g.sessions.as_slice(),
    });
    (refs.filter(|r| r.server == *active).take(2).count() == 2).then(|| s.marks_snapshot())
}

/// What a collapsed pin group's hidden sessions need (`hiddenMark`, `pinned-area.tsx`): the most
/// urgent of them, Attention over Failed over Unread. The current session and muted ones' unread
/// or failed runs don't count.
pub(crate) fn hidden_mark_with(
    s: &App,
    group: &PinGroup,
    tabs: &TabIndex<'_>,
    marks: Option<&MarksSnapshot<'_>>,
) -> Option<HiddenMark> {
    if !state(s).doc.collapsed.get(&group.id).copied().unwrap_or(false) {
        return None;
    }
    let (mut failed, mut unread) = (false, false);
    for r in &group.sessions {
        if is_current(s, r) {
            continue;
        }
        let muted = crate::session_menu::preferences::muted(&r.server, &r.session_id);
        match status_of_tab(s, r, tabs.get(r), marks) {
            Some(crate::TabStatus::Attention) => return Some(HiddenMark::Attention),
            Some(crate::TabStatus::Failed) if !muted => failed = true,
            Some(crate::TabStatus::Unread) if !muted => unread = true,
            _ => {}
        }
    }
    if failed {
        Some(HiddenMark::Failed)
    } else {
        unread.then_some(HiddenMark::Unread)
    }
}

/// Status mark for pin `r` given `tab = tabs.get(r)` (`None` iff no non-draft tab is open for
/// `r`). Reuses `marks` when provided; for closed active-server pins, queries marks directly
/// instead of scanning `s.tabs` via `App::tab_status` (avoiding 3 linear `tab_at` scans and
/// cross-server fallback on colliding session IDs).
pub(crate) fn status_of_tab(
    s: &App,
    r: &PinRef,
    tab: Option<&Tab>,
    marks: Option<&MarksSnapshot<'_>>,
) -> Option<crate::TabStatus> {
    if let Some(tab) = tab {
        return match marks {
            Some(snap) => s.tab_status_of_with(tab, snap),
            None => s.tab_status_of(tab),
        };
    }
    if r.server == *crate::servers::runtime::active(s) {
        let resolved = match marks {
            Some(snap) => snap.marks_for_root(&r.session_id),
            None => s.marks(&r.session_id),
        };
        return s.status_from_marks(&r.session_id, resolved);
    }
    None
}

/// Pin or Unpin row (`PinMenuItems`, `pinned-area.tsx`; navigation omits the group submenu,
/// `pinned-area.tsx:629`).
pub fn menu_lines(s: &App, server: &ServerKey, session_id: &str) -> Vec<Line> {
    let pinned = state(s).doc.is_pinned_on(server, session_id);
    vec![Line::Extra(Item::new(
        if pinned { "pin:unpin" } else { "pin:pin" },
        if pinned { t!("sidebar.recent.unpin") } else { t!("sidebar.recent.pin") },
    ))]
}

fn reveal_pin(s: &App, r: &PinRef, tx: &mut Tx) {
    if crate::servers::registry::is_hidden(s, &r.server) {
        return;
    }
    if !crate::tabs::sections::on(s) {
        return;
    }
    let scope = crate::tabs::sections::SCROLL_KEY;
    if let Some(g) = state(s).doc.group_of(r) {
        tx.scroll_into_view_in(scope, format!("pin-group-row-{}", g.id));
    }
    tx.scroll_into_view_in(scope, format!("pin-{}", r.key()));
}

pub fn run_menu(s: &mut App, server: &ServerKey, session_id: &str, id: &str, tx: &mut Tx) -> bool {
    let Some(rest) = id.strip_prefix("pin:") else { return false };
    let r = PinRef::new(server.clone(), session_id);
    match rest {
        "pin" => update(s, |d| d.pin(r)),
        "unpin" => update(s, |d| d.unpin(&r)),
        "group-new" => {
            new_group(s, r.clone());
            reveal_pin(s, &r, tx);
        }
        "group-out" => update(s, |d| d.remove_from_group(&r)),
        _ => match rest.strip_prefix("group-in:") {
            Some(gid) => {
                let already = state(s).doc.group_of(&r).is_some_and(|g| g.id == gid);
                if already {
                    update(s, |d| d.remove_from_group(&r));
                } else {
                    let mut moved = false;
                    update(s, |d| {
                        moved = d.move_to_group(r.clone(), gid);
                        moved
                    });
                    if moved {
                        reveal_pin(s, &r, tx);
                    }
                }
            }
            None => return false,
        },
    }
    true
}
