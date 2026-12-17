//! The session tabs, as Desktop's `TitlebarTabStrip` draws them (`tab-strip.tsx`,
//! `tab-nav.tsx`): across the titlebar for top tabs, down the sidebar for side tabs. One strip
//! over one tab store, so a tab is the same element in either place and flies between them
//! when the layout changes (`El::matched`, `shell-tab-{id}`).

pub(crate) mod cache;
mod slot;

use std::borrow::Cow;

use rune_kit::shell::{
    TabDragPhase, TabDragState, TabGroupDragPhase, TabItemStatus, TabOrientation, TabSlot,
    TabStrip, TearOutSpec,
};
pub(crate) use slot::TabBreaks;

use super::*;
use crate::session_menu::{Spot, Target};

/// The matched-flight prefix every tab shares across layouts.
pub(crate) const MATCHED: &str = "shell-tab";
/// The active session's tab or Inbox card, the same element in every layout.
pub(crate) const ACTIVE: &str = "shell-active";

/// The routed session's shared-element id (`El::matched`): its tab and its Inbox card fly as one
/// element across a layout switch. A card on the Working shelf has its own, so a prompt that moves
/// the card between the list and the shelf doesn't fly it across the sidebar: it leaves one and
/// enters the other in place, on [`place_change`]. The tab takes its card's.
pub(crate) fn active_flight(id: &str) -> String {
    format!("{ACTIVE}-{id}")
}

/// A draft tab's pencil, drawn inline in `DraftTabItem` (not the catalog's `edit`).
pub(crate) static DRAFT_PENCIL: Icon = Icon {
    name: "draft-pencil",
    view: 16.0,
    body: r#"<path d="M9.00002 13.5H14M2.60419 10.9167V13.3958H5.08335L13.3959 5.08333L10.9167 2.60416L2.60419 10.9167Z" stroke="currentColor"/>"#,
};

/// What navigation groups add to a strip (`TabStripSection`,
/// `tab-strip.tsx:642-658`, `tabLabel`, `tab-strip.tsx:1027`): what stands between its tabs,
/// which of them a header names, and optional faint trailing labels on vertical tabs.
#[derive(Default)]
pub(crate) struct Sections {
    /// A group's header down the sidebar, a divider between two groups: each before a tab, by
    /// its place in the strip. A drag stays between two of them (`tab-strip.tsx:1205-1206`).
    pub breaks: TabBreaks,
    /// Grouped tabs precede loose tabs. The final member ends the rail before the next gap.
    pub rails: Vec<(rune::Color, bool)>,
    pub side_gap: Option<f32>,
    /// For each tab of the strip, whether its group's header names its project, so the tab
    /// leaves out its avatar (`hideAvatars`).
    pub bare: Vec<bool>,
    /// Vertical only: optional faint trailing label per tab (e.g. its server name in Customize,
    /// `packages/app/src/shell/titlebar/tab-strip.tsx:1027`).
    pub labels: Vec<Option<String>>,
}

impl Sections {
    /// Appends a break before tab `before` and records its boundary/length metadata so per-tab
    /// `slot::item` memoization remains valid while group breaks are present.
    pub(crate) fn push_break(&mut self, key: impl Into<String>, before: usize, el: El, length: f32) {
        self.breaks.push(key, before, el, length);
    }
}

/// Narrow stamp of untracked `SessionInfo` display metadata for open tabs (and optionally pinned
/// sessions) on the active server, paired with `sessions_lineage_version(s)`. Keeps `titlebar`
/// and tab-based `sidebar` regions warm across unrelated background session metadata ticks.
pub(super) fn open_tabs_sessions_stamp(s: &App, include_pins: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    crate::session_cost::sessions_lineage_version(s).hash(&mut h);
    let here = s.checkout.active_untracked();
    here.as_str().hash(&mut h);
    let hash_session = |sid: &str, h: &mut std::hash::DefaultHasher| {
        if let Some(i) = s.session_untracked(sid) {
            (
                true,
                &*i.title,
                i.parent.as_deref(),
                i.directory.as_str(),
                i.project.as_str(),
                i.unread(),
                i.outcome_str(),
            )
                .hash(h);
        } else {
            false.hash(h);
        }
    };
    for t in rune::Tracked::untracked(&s.tabs) {
        if !t.is_draft() && t.server == *here {
            t.id.hash(&mut h);
            hash_session(&t.id, &mut h);
        }
    }
    if include_pins {
        let pins = s.kernel.slots.untracked(&crate::tabs::pins::PINS);
        for item in &pins.doc.items {
            match item {
                crate::tabs::pins::PinItem::Session(r) if r.server == *here => {
                    r.session_id.hash(&mut h);
                    hash_session(&r.session_id, &mut h);
                }
                crate::tabs::pins::PinItem::Group(g) => {
                    for r in &g.sessions {
                        if r.server == *here {
                            r.session_id.hash(&mut h);
                            hash_session(&r.session_id, &mut h);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // Requesting child sessions' `project` feeds `auto_accepts(session)` inside `family_requests`,
    // which controls parent-tab attention marks. Zero-cost when no requests are active.
    let requests = rune::Tracked::untracked(&s.requests);
    let pending = rune::Tracked::untracked(&s.pending);
    if !requests.is_empty() {
        let mut req_sum = 0u64;
        for (sid, _) in requests {
            let mut rh = std::hash::DefaultHasher::new();
            let proj = s.session_untracked(sid).map(|i| i.project.as_str());
            (sid.as_str(), proj).hash(&mut rh);
            req_sum = req_sum.wrapping_add(rh.finish());
        }
        req_sum.hash(&mut h);
    }
    if !pending.is_empty() {
        for p in pending {
            let sid = p.session();
            let proj = s.session_untracked(sid).map(|i| i.project.as_str());
            (sid, proj).hash(&mut h);
        }
    }
    h.finish()
}

/// Strip-wide state hoisted once out of `TabStrip::lazy_tabs` so per-tab builds avoid redundant
/// slot/route/icon lookups and can memoize per-tab avatars and tab slots.
#[derive(Clone, Copy)]
pub(super) struct StripCtx<'a> {
    pub pal_key: (usize, u64, bool, bool, bool, u16),
    pub icons_ver: (u64, u64),
    pub scale_bits: u32,
    pub locale_id: &'static str,
    pub vertical: bool,
    pub count: usize,
    pub viewport_bits: Option<u32>,
    pub width_lock_bits: Option<u32>,
    pub nav_ids_ver: u64,
    pub order_ver: u64,
    pub active_index: Option<usize>,
    pub menu_on: Option<&'a Target>,
    pub dragging_idx: Option<usize>,
    pub drag_active: bool,
    pub drag_pressed: bool,
    pub switching: bool,
    pub spring: Option<Spring>,
    pub routed_session: Option<(&'a opencode_kit::servers::ServerKey, &'a str)>,
    pub show_hints: bool,
    pub sel_on: bool,
    pub sel_mod: bool,
    pub sel_active: bool,
    pub can_tear: bool,
    pub touch_controls: bool,
    pub hover_none: bool,
    /// Which browser pages you hear (`App::browser_heard_stamp`): a session's tab shows a speaker.
    pub heard: u64,
}

/// The strip keyed `key`, running `orientation`. A horizontal one shares `viewport` points
/// (its width at the last layout) and keeps `trailing` (the `+` button) after its last tab.
pub(crate) fn tab_strip(s: &App, p: &Pal, key: &str, orientation: TabOrientation, viewport: Option<f32>, trailing: Option<El>) -> El {
    // A tab Undo brought back waits out of the strip until its page has opened (`strip_motion`).
    let all: Vec<usize> = (0..s.tabs.len()).filter(|&i| s.tab_in_strip(&s.tabs[i])).collect();
    tab_strip_filtered(s, p, key, orientation, viewport, trailing, &all, Sections::default())
}

/// [`tab_strip`] over a subset of tab indices (e.g. unpinned top tabs under Tabs), keeping
/// `strip_laid_out` tracking intact for tear-out positioning and cross-window drops.
pub(crate) fn tab_strip_filtered(
    s: &App,
    p: &Pal,
    key: &str,
    orientation: TabOrientation,
    viewport: Option<f32>,
    trailing: Option<El>,
    indices: &[usize],
    sections: Sections,
) -> El {
    strip(s, p, key, orientation, viewport, trailing, indices, false, sections, true)
}

/// A vertical side strip of `indices` (in `s.tabs`) partitioned by optional `sections` breaks
/// (e.g. manual group headers and the ungrouped-tabs barrier). Keeping every section in one
/// `TabStrip` lets all side tabs share `App.gestures.tab_drag` without sibling drag-state
/// reconciliation cancelling drags; `TabStrip` prevents drags from crossing break boundaries.
pub(crate) fn grouped_strip(s: &App, p: &Pal, key: &str, indices: &[usize], sections: Sections) -> El {
    let indent = sections.side_gap.is_some() && !sections.breaks.is_empty();
    let mut strip = strip(s, p, key, TabOrientation::Vertical, None, None, indices, false, sections, false);
    if indent {
        indent_members(&mut strip, &format!("{key}-list"));
    }
    strip
}

// TabItem::decorate replaces the slot's existing menu and drag decoration. Inset just the
// mounted slot roots in the kit's list, leaving the vertical hit areas and pitches intact.
// All group members precede the rest barrier; virtual spacers and headers keep full width.
fn indent_members(node: &mut El, list_key: &str) {
    if node.key_ref() != Some(list_key) {
        for child in &mut node.children {
            indent_members(child, list_key);
        }
        return;
    }
    for child in &mut node.children {
        let Some(key) = child.key_ref() else { continue };
        if key.ends_with("-break-nav-tabs-rest") {
            break;
        }
        if key.starts_with("t-") {
            child.set_pl(16.0);
        }
    }
}

/// Precomputed per-tab display face, status, menu target, and routing flags shared between
/// `strip_memo_ver` and `slot::item` so a memo miss never double-computes `face` or `status`.
pub(super) struct TabMeta<'a> {
    pub face: TabFace<'a>,
    pub target: Target,
    pub mark: Option<TabItemStatus>,
    pub muted: bool,
    pub has_draft: bool,
    pub marked: bool,
    pub menu_open: bool,
    pub routed: bool,
}

fn compute_tab_meta<'a>(
    s: &'a App,
    t: &'a crate::tabs::Tab,
    uid: &str,
    is_active: bool,
    ctx: StripCtx<'a>,
    marks_snap: Option<&crate::session::meta::status::MarksSnapshot<'_>>,
) -> TabMeta<'a> {
    let draft = t.is_draft();
    let face = tab_face(s, t);
    let tgt = target(s, t);
    let multi = ctx.sel_on && super::sidebar::selection::is_selected(s, &format!("tab:{uid}"));
    let menu_open = ctx.menu_on == Some(&tgt);
    let marked = menu_open || multi;
    let mark = match marks_snap {
        Some(snap) => status_with(s, t, snap),
        None => status(s, t),
    };
    let muted = !draft
        && crate::session_menu::preferences::muted(&t.server, &t.id)
        && mark != Some(TabItemStatus::Busy);
    let has_draft = !draft && super::sidebar::pins::session_has_draft(s, &t.server, &t.id, is_active);
    let routed =
        !draft && ctx.routed_session.is_some_and(|(server, root)| *server == t.server && root == t.id);
    TabMeta { face, target: tgt, mark, muted, has_draft, marked, menu_open, routed }
}

/// Checks whether a cross-window drag is hovering over `tab_drag` without cloning an idle
/// `TabDragState`, caching the non-default fallback by `(Tracked::id, Tracked::version)`.
fn tab_drag_incoming_active(s: &App, tab_drag: &TabDragState) -> bool {
    if tab_drag.incoming_slot().is_some() {
        return true;
    }
    if *tab_drag == TabDragState::default() {
        return false;
    }
    const CAP: usize = 4;
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::VecDeque<(u64, u64, bool)>> =
            const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    }
    let id = rune::Tracked::id(&s.gestures.tab_drag);
    let ver = rune::Tracked::version(&s.gestures.tab_drag);
    CACHE.with_borrow_mut(|entries| {
        if let Some((_, _, active)) = entries.iter().find(|(cid, v, _)| *cid == id && *v == ver) {
            return *active;
        }
        let mut clean = tab_drag.clone();
        clean.set_incoming(None);
        let active = *tab_drag != clean;
        if let Some(pos) = entries.iter().position(|(cid, _, _)| *cid == id) {
            entries[pos] = (id, ver, active);
        } else {
            if entries.len() >= CAP { entries.pop_front(); }
            entries.push_back((id, ver, active));
        }
        active
    })
}

#[allow(clippy::too_many_arguments)]
fn strip_memo_ver(
    key: &str,
    vertical: bool,
    track_layout: bool,
    viewport: Option<f32>,
    has_trailing: bool,
    keymap_ver: Option<u64>,
    sidebar_w_bits: Option<u32>,
    indices: &[usize],
    tabs: &[&crate::tabs::Tab],
    metas: &[TabMeta<'_>],
    shortcuts: Option<&[Option<usize>]>,
    bare: &[bool],
    labels: &[Option<String>],
    hide_avatars: bool,
    sel_active: bool,
    previewed: Option<&str>,
    ctx: StripCtx<'_>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    (
        (key, vertical, track_layout, viewport.map(f32::to_bits), has_trailing, keymap_ver, tabs.len()),
        (ctx.pal_key, ctx.icons_ver, ctx.scale_bits, ctx.locale_id),
        (ctx.active_index, ctx.switching, ctx.spring.map(|sp| (sp.duration.to_bits(), sp.bounce.to_bits()))),
        (ctx.show_hints, ctx.sel_on, ctx.sel_mod, sel_active, hide_avatars),
        (ctx.can_tear, ctx.touch_controls, ctx.hover_none, ctx.width_lock_bits, previewed, sidebar_w_bits),
        ctx.heard,
    )
        .hash(&mut h);
    for (idx, ((&tab_i, t), m)) in indices.iter().zip(tabs.iter()).zip(metas.iter()).enumerate() {
        let hide_av = hide_avatars || bare.get(idx).copied().unwrap_or(false);
        let lbl = vertical.then(|| labels.get(idx).and_then(Option::as_deref).filter(|l| !l.is_empty())).flatten();
        let project_key = m.face.project.map(|pr| {
            (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
        });
        let shortcut = shortcuts.and_then(|v| v[idx]);
        (
            tab_i,
            t.uid_str(),
            t.is_draft(),
            t.server.as_str(),
            shortcut,
            hide_av,
            lbl,
            m.face.title.as_ref(),
            m.face.dir,
            project_key,
            (m.mark, m.muted, m.has_draft, m.marked, m.menu_open, m.routed),
        )
            .hash(&mut h);
    }
    h.finish()
}

#[allow(clippy::too_many_arguments)]
fn strip(
    s: &App,
    p: &Pal,
    key: &str,
    orientation: TabOrientation,
    viewport: Option<f32>,
    trailing: Option<El>,
    indices: &[usize],
    hide_avatars: bool,
    mut sections: Sections,
    track_layout: bool,
) -> El {
    // Every server's tabs mix in one strip, each named by its `Tab::uid`.
    let settings_open = s.settings_open();
    let current = if settings_open { None } else { s.current_tab_str() };
    let vertical = orientation == TabOrientation::Vertical;
    let tabs_ref: &[crate::tabs::Tab] = &*s.tabs;
    let tabs_cell = rune::Tracked::id(&s.tabs);
    let tabs_ver = rune::Tracked::version(&s.tabs);
    let tabs_len = if indices.iter().all(|&i| i < tabs_ref.len()) {
        indices.len()
    } else {
        indices.iter().filter(|&&i| i < tabs_ref.len()).count()
    };
    // Keep the enclosing region subscribed to async project-icon loads even when every tab's
    // per-tab avatar memo hits.
    let _ = &*s.appearance_state.icons;
    // `TabSlot::keep` is only consulted when `tabs.len() > BAND_PAST`; skipping `previewed_tab()`
    // below the band threshold avoids subscribing `titlebar`/`sidebar` to `tab_preview` on hover.
    let banded = tabs_len > rune_kit::shell::BAND_PAST;
    let menus = s.kernel.slots.get(&crate::session_menu::MENUS);
    let previewed = banded.then(|| s.previewed_tab()).flatten();
    let active_index = current.and_then(|cur| {
        indices.iter().filter_map(|&i| tabs_ref.get(i)).position(|t| t.uid_str() == cur)
    });
    let show_hints = crate::tab_hints::shown(s);
    // Shortcut numbers (1..=9) are only visible while Mod hints are active; skip `s.nav_order()`
    // and its `Vec` allocations whenever `!show_hints`.
    let shortcuts: Option<Vec<Option<usize>>> = show_hints.then(|| {
        let nav_order = s.nav_order();
        indices
            .iter()
            .filter_map(|&i| tabs_ref.get(i))
            .map(|t| nav_order.iter().take(9).position(|u| u.as_str() == t.uid_str()).map(|i| i + 1))
            .collect()
    });
    let sel_on = vertical && super::sidebar::selection::enabled(s);
    let sel_mod = vertical && super::sidebar::selection::mod_held(s);
    let sel_active = vertical && super::sidebar::selection::is_active(s);
    let routed_session = match &*s.route {
        Route::Session { id: r, server } => Some((server, s.root_of(r))),
        _ => None,
    };
    let tab_drag = &*s.gestures.tab_drag;
    let incoming_active = tab_drag_incoming_active(s, tab_drag);
    let drag_moving = matches!(
        tab_drag.phase(),
        TabDragPhase::Dragging(_) | TabDragPhase::Dropping { .. }
    ) || matches!(
        tab_drag.group_phase(),
        TabGroupDragPhase::Dragging(_) | TabGroupDragPhase::Dropping { .. }
    ) || incoming_active;
    let drag_pressed = matches!(tab_drag.phase(), TabDragPhase::Pressed { .. })
        || matches!(tab_drag.group_phase(), TabGroupDragPhase::Pressed { .. });
    let dragging_any = drag_moving || drag_pressed;
    let renaming_any = menus.renaming().is_some_and(|ren| {
        ren.spot == Spot::Tab
            && indices.iter().filter_map(|&i| tabs_ref.get(i)).any(|t| t.id == ren.id && t.server == ren.server)
    });
    let can_memo_strip = !dragging_any && sections.breaks.is_empty() && !renaming_any;
    let pal_key = (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp());
    let icons_ver = cache::cell_ver(&s.appearance_state.icons);
    let scale_bits = session_view::scroller::device_scale().to_bits();
    let locale_id = opencode_i18n::locale().id();
    let viewport_bits = viewport.map(f32::to_bits);
    let width_lock_bits = tab_drag.width_lock.map(f32::to_bits);
    let switching = s.switching_layout();
    let spring = s.switch_spring();
    let can_tear = s.can_tear();
    let touch_controls = session_view::style::touch_controls();
    let hover_none = session_view::style::hover_none();
    let has_trailing = trailing.is_some();
    let keymap_ver = has_trailing.then(crate::keymap::overrides::version);
    let has_labels = vertical && sections.labels.iter().any(|l| l.as_deref().is_some_and(|x| !x.is_empty()));
    let sidebar_w_bits = has_labels.then(|| {
        match *s.gestures.sidebar_drag {
            super::sidebar::Resize::Dragging(from) => from,
            _ => *s.sidebar_w,
        }
        .to_bits()
    });
    let menu_owner_idx = menus.on.as_ref().filter(|m| m.spot == Spot::Tab).and_then(|on| {
        indices.iter().filter_map(|&i| tabs_ref.get(i)).position(|t| t.id == on.id && t.server == on.server)
    });
    let gate = can_memo_strip.then(|| {
        cache::gate_key(
            s, tabs_ver, menu_owner_idx, settings_open, vertical, track_layout,
            viewport_bits, has_trailing, keymap_ver, width_lock_bits, sidebar_w_bits, pal_key,
            icons_ver, scale_bits, locale_id, active_index, switching, spring, show_hints, sel_on,
            sel_mod, sel_active, hide_avatars, can_tear, touch_controls, hover_none,
        )
    });
    let cached = cache::lookup(
        tabs_cell, key, tabs_ver, indices, gate, &sections.bare, &sections.labels, previewed, shortcuts.as_deref(),
    );
    let mut tabs_opt: Option<Vec<&crate::tabs::Tab>> = None;
    let (nav_ids, nav_ids_ver, order_ver, cached_strip_ver, ids_from_cache) = match cached {
        Some(hit) => (hit.nav_ids, hit.nav_ids_ver, hit.order_ver, hit.strip_ver, true),
        None => {
            use std::hash::{Hash, Hasher};
            let tabs: Vec<&crate::tabs::Tab> = indices.iter().filter_map(|&i| tabs_ref.get(i)).collect();
            let ids: std::rc::Rc<[String]> = tabs.iter().map(|t| t.uid()).collect();
            let mut h_ids = std::hash::DefaultHasher::new();
            ids.hash(&mut h_ids);
            let mut h_ord = std::hash::DefaultHasher::new();
            indices.hash(&mut h_ord);
            tabs_opt = Some(tabs);
            (ids, h_ids.finish(), h_ord.finish(), None, false)
        }
    };
    let break_plan = sections.breaks.take_meta().map(|meta| slot::BreakPlan::new(tabs_len, vertical, meta));
    let ctx = StripCtx {
        pal_key, icons_ver, scale_bits, locale_id, vertical, count: tabs_len,
        viewport_bits, width_lock_bits, nav_ids_ver,
        order_ver, active_index, menu_on: menus.on.as_ref(), dragging_idx: tab_drag.dragging(),
        // Treat `drag_active` as true only once dragging actually moves (`Dragging`/`Dropping` or
        // incoming cross-window drag), while passing `drag_pressed` separately so `slot_ver`
        // invalidates when Rune's `tab_strip` switches motion springs between `REFLOW` and `SNAP`.
        drag_active: drag_moving, drag_pressed, switching, spring, routed_session, show_hints,
        sel_on, sel_mod, sel_active, can_tear, touch_controls, hover_none, heard: s.browser_heard_stamp(),
    };
    let (metas, strip_ver) = if let Some(ver) = cached_strip_ver {
        cache::subscribe_hit(s, tabs_len);
        (None, Some(ver))
    } else {
        // Only precompute `TabMeta` across all tabs when strip memoization runs (where
        // `strip_memo_ver` already visits every tab); when dragging, renaming, or grouped, keep
        // offscreen metadata lazy per visible tab inside `lazy_tabs`.
        let metas = can_memo_strip.then(|| {
            let tabs = tabs_opt.get_or_insert_with(|| indices.iter().filter_map(|&i| tabs_ref.get(i)).collect());
            let marks_snap = s.marks_snapshot();
            tabs.iter().enumerate().map(|(i, &t)| compute_tab_meta(s, t, t.uid_str(), ctx.active_index == Some(i), ctx, Some(&marks_snap))).collect::<Vec<_>>()
        });
        let ver = metas.as_deref().map(|all| {
            let tabs = tabs_opt.as_deref().expect("tabs populated with metas");
            strip_memo_ver(
                key, vertical, track_layout, viewport, has_trailing, keymap_ver, sidebar_w_bits,
                indices, tabs, all, shortcuts.as_deref(), &sections.bare, &sections.labels,
                hide_avatars, sel_active, previewed, ctx,
            )
        });
        if !ids_from_cache || ver.is_some() {
            cache::store(
                tabs_cell, key, tabs_ver, indices, &nav_ids, nav_ids_ver, order_ver,
                ids_from_cache, gate, ver, &sections.bare, &sections.labels, previewed, shortcuts.as_deref(),
            );
        }
        (metas, ver)
    };
    let build = move || {
        let tabs = tabs_opt.unwrap_or_else(|| indices.iter().filter_map(|&i| tabs_ref.get(i)).collect());
        let slots = tabs
            .iter()
            .enumerate()
            .map(|(idx, t)| {
                let uid = t.uid_str();
                let keep = banded && match metas.as_deref() {
                    Some(all) => all[idx].menu_open || previewed == Some(uid),
                    None => {
                        let on = menus.on.as_ref().is_some_and(|m| m.spot == Spot::Tab && m.id == t.id && m.server == t.server);
                        on || (renaming_any && menus.renames(&target(s, t))) || previewed == Some(uid)
                    }
                };
                TabSlot { id: uid.into(), pinned: false, two_line: false, keep }
            })
            .collect();
        let order: std::rc::Rc<[usize]> = indices.into();
        let order_for_tabs = std::rc::Rc::clone(&order);
        let break_plan = break_plan.map(std::rc::Rc::new);
        let break_plan_for_tabs = break_plan.as_ref().map(std::rc::Rc::clone);
        let bare = sections.bare;
        let labels = sections.labels;
        let rails = sections.rails;
        let nav_ids_for_tabs = std::rc::Rc::clone(&nav_ids);
        let lazy_marks = metas.is_none().then(|| s.marks_snapshot());
        let mut strip = TabStrip::new(key, orientation)
            .words(tab_words())
            .lazy_tabs(slots, move |index| {
                let label = vertical
                    .then(|| labels.get(index).and_then(Option::as_deref).filter(|l| !l.is_empty()).map(str::to_owned))
                    .flatten();
                let computed;
                let meta = match metas.as_deref() {
                    Some(all) => &all[index],
                    None => {
                        computed = compute_tab_meta(s, tabs[index], &nav_ids_for_tabs[index], ctx.active_index == Some(index), ctx, lazy_marks.as_ref());
                        &computed
                    }
                };
                slot::item(
                    s,
                    p,
                    key,
                    tabs[index],
                    meta,
                    nav_ids_for_tabs[index].clone(),
                    index,
                    order_for_tabs[index],
                    std::rc::Rc::clone(&nav_ids_for_tabs),
                    hide_avatars || bare.get(index).copied().unwrap_or(false),
                    label,
                    shortcuts.as_deref().and_then(|v| v[index]),
                    rails.get(index).copied(),
                    break_plan_for_tabs.as_deref().map(|bp| bp.for_tab(index)),
                    ctx,
                )
            })
            .active(current)
            .viewport_width(viewport)
            .fill(p.bg_deep)
            .close_icon(&ic::XMARK_SMALL)
            // Close tab is a Tab stop after its tab, as Desktop's button is.
            .close_tab_stop(true)
            .busy_indicator(|k| session_view::style::tab_busy_glyph(k, 14.0))
            .matched_prefix(Some(MATCHED))
            .label(if vertical { opencode_i18n::t!("settings.general.row.interfaceMode.side") } else { opencode_i18n::t!("titlebar.tabs") })
            .breaks(sections.breaks)
            // A mouse selects a tab as its button goes down, top or side, as Desktop's do
            // (`tab-nav.tsx`'s `onMouseDown`); a finger only on a tap, so a long press opens the
            // tab's menu and selects nothing. While a multi-selection is active, releasing the early
            // press lets a plain click on the active tab clear the selection too.
            .select_on_drag_start(!session_view::style::touch_controls() && !sel_active)
            // `tab-nav.css`'s `(hover: none)`: every tab shows its close button, its mark beside it.
            .hover_none(session_view::style::hover_none())
            .on_select(move |s: &mut App, id, tx| {
                if vertical && super::sidebar::selection::handle_press(s, &format!("tab:{id}"), tx) {
                    return;
                }
                s.select_tab(id, tx);
            })
            .on_close(|s: &mut App, id, tx| s.close_tab_animated(id, tx))
            .on_double_click(|s: &mut App, id, tx| {
                tx.instant();
                if let Some(target) = s.tab(id).map(|t| target(s, t)) {
                    s.begin_rename(&target);
                }
            })
            .on_hover(|s: &mut App, id, inside, tx| {
                s.hover_prefetch(id, inside, tx);
                // The hover preview (`tab_preview`).
                s.preview_hover(id, inside, tx);
            })
            .on_reorder(move |s: &mut App, r, _| {
                if r.from >= order.len() || r.to >= order.len() || r.from == r.to {
                    return;
                }
                if let Some(bp) = break_plan.as_deref() {
                    let lane = bp.for_tab(r.from);
                    let (lo, hi) = (lane.lane_start.min(order.len()), lane.lane_end.min(order.len()));
                    if !(lo..hi).contains(&r.from) || !(lo..hi).contains(&r.to) {
                        return;
                    }
                    s.reorder_visible_tabs(&order[lo..hi], r.from - lo, r.to - lo);
                } else {
                    s.reorder_visible_tabs(&order, r.from, r.to);
                }
            });
        if let Some(gap) = sections.side_gap {
            strip = strip.gap(gap).overflow(rune_kit::shell::TabOverflow::Scroll { fade_width: 0.0 });
        }
        if !sel_mod {
            strip = strip.drag_state(&s.gestures.tab_drag, |s: &mut App| &mut s.gestures.tab_drag);
        }
        // A tab pulled off the strip opens in a window of its own (`windows::tear`): 36 across a
        // horizontal strip, 48 out of a vertical one. The only tab goes too while another window can
        // take it.
        if s.can_tear() && !sel_mod {
            let detach_distance = if vertical { 48.0 } else { 36.0 };
            strip = strip
                .tear_out(Some(TearOutSpec { detach_distance, lone: true, ..TearOutSpec::default() }))
                .on_tear_move(|s: &mut App, m, tx| s.tear_move(m, tx))
                .on_tear_out(|s: &mut App, t, tx| s.tear_release(t, tx));
        }
        if let Some(t) = trailing {
            strip = strip.trailing_action(t);
        }
        let el = strip
            .build(&crate::palette::kit(p))
            .on_wheel(|s: &mut App, _, tx: &mut Tx| {
                s.preview_scroll_wheel(tx);
                false
            })
            .on_pointer_move_local(|s: &mut App, p: rune::PointerEvent, tx: &mut Tx| {
                s.preview_pointer_moved([p.window_x, p.window_y], tx);
            });
        if track_layout {
            el.on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
                tx.live_only();
                s.strip_laid_out(r);
            })
        } else {
            el
        }
    };
    match strip_ver {
        Some(ver) => rune::memo(key, ver, build),
        None => build(),
    }
}

/// What a tab's menu and rename act on: its session (or draft) on its own server, whichever one
/// the window works against (`tab-nav.tsx:103-104`).
pub(crate) fn target(_: &App, t: &crate::tabs::Tab) -> Target {
    Target::on(&t.server, &t.id, Spot::Tab)
}

/// Zero-allocation counterpart to [`crate::tabs::tab_title`] returning `Cow::Borrowed` when no
/// whitespace collapsing is needed.
fn tab_title_cow<'a>(title: &'a str) -> Cow<'a, str> {
    let trimmed = title.trim();
    let is_iso_stamp = |s: &str| {
        let b = s.as_bytes();
        b.len() == 24
            && b.iter().enumerate().all(|(i, c)| match i {
                4 | 7 => *c == b'-',
                10 => *c == b'T',
                13 | 16 => *c == b':',
                19 => *c == b'.',
                23 => *c == b'Z',
                _ => c.is_ascii_digit(),
            })
    };
    let fallback = ["New session - ", "Child session - "]
        .iter()
        .any(|p| trimmed.strip_prefix(p).is_some_and(is_iso_stamp));
    if trimmed.is_empty() || fallback {
        Cow::Borrowed(opencode_i18n::t!("session.tab.session"))
    } else {
        opencode_ui::style::single_line_title(trimmed, opencode_i18n::t!("session.tab.session"))
    }
}

/// Borrowed tab display face used internally by `strip` and `slot::item` to avoid per-tab
/// `String` allocations for clean single-line titles.
pub(super) struct TabFace<'a> {
    pub title: Cow<'a, str>,
    pub session_title: Option<&'a str>,
    pub dir: &'a str,
    pub project: Option<&'a model::Project>,
}

fn tab_face<'a>(s: &'a App, t: &'a crate::tabs::Tab) -> TabFace<'a> {
    if t.is_draft() {
        return TabFace { title: tab_title_cow(""), session_title: None, dir: &t.directory, project: None };
    }
    if t.server != *s.checkout.active_untracked() {
        let known = s.checkout.known(&t.server, &t.id);
        return TabFace {
            title: tab_title_cow(&t.title),
            session_title: known.then_some(t.title.as_str()),
            dir: &t.directory,
            project: s.checkout.project(&t.server, &t.id),
        };
    }
    let info = s.session_untracked(&t.id);
    let dir = info.map_or(t.directory.as_str(), |i| i.directory.as_str());
    let project = info.and_then(|i| s.project_for_session(i)).or_else(|| s.project_at(dir));
    TabFace {
        title: tab_title_cow(info.map_or(t.title.as_str(), |i| &*i.title)),
        session_title: info.map(|i| &*i.title),
        dir,
        project,
    }
}

/// What a tab shows of its session, read on the tab's own server: live on the server the window
/// works against, as of its last checkout on another (`servers::runtime::Checkout`).
pub(crate) struct Face<'a> {
    /// The strip's label (`sessionTabTitle`).
    pub title: String,
    /// The session's own title, when its server has it (the preview's `title`).
    pub session_title: Option<&'a str>,
    pub dir: &'a str,
    pub project: Option<&'a model::Project>,
}

pub(crate) fn face<'a>(s: &'a App, t: &'a crate::tabs::Tab) -> Face<'a> {
    let f = tab_face(s, t);
    Face { title: f.title.into_owned(), session_title: f.session_title, dir: f.dir, project: f.project }
}

/// What a reader hears of a tab beyond its title, in the app's language: its close button and
/// the status its mark shows (the Inbox's words for the same states).
pub(crate) fn tab_words() -> rune_kit::shell::TabWords {
    use opencode_i18n::t;
    rune_kit::shell::TabWords {
        close: t!("common.closeTab"),
        busy: t!("sidebar.inbox.status.working"),
        attention: t!("sidebar.inbox.section.needsAttention"),
        unread: t!("sidebar.recent.group.status.unread"),
        failed: t!("sidebar.inbox.status.failed"),
        saved: t!("rune.mediaTool.saved"),
    }
}

fn map_tab_status(mark: TabStatus) -> TabItemStatus {
    match mark {
        TabStatus::Busy => TabItemStatus::Busy,
        TabStatus::Attention => TabItemStatus::Attention,
        TabStatus::Unread => TabItemStatus::Unread,
        TabStatus::Failed => TabItemStatus::Failed,
    }
}

fn status_with(
    s: &App,
    t: &crate::tabs::Tab,
    snap: &crate::session::meta::status::MarksSnapshot<'_>,
) -> Option<TabItemStatus> {
    let mark = if t.is_draft() { s.tab_status_with(&t.id, snap) } else { s.tab_status_of_with(t, snap) };
    mark.map(map_tab_status)
}

/// Desktop's tab mark (`tab-nav.tsx`'s `status`): busy while the family runs, then nothing on
/// the open tab, then attention, then the unread dot, red when the run failed.
pub(crate) fn status(s: &App, t: &crate::tabs::Tab) -> Option<TabItemStatus> {
    let mark = if t.is_draft() { s.tab_status(&t.id) } else { s.tab_status_of(t) };
    mark.map(map_tab_status)
}

