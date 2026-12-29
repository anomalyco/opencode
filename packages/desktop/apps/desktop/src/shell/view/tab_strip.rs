//! The session tabs, as Desktop's `TitlebarTabStrip` draws them (`tab-strip.tsx`,
//! `tab-nav.tsx`): across the titlebar for top tabs, down the sidebar for side tabs. One strip
//! over one tab store, so a tab is the same element in either place and flies between them
//! when the layout changes (`El::matched`, `shell-tab-{id}`).

pub(crate) mod cache;
mod slot;
mod stamp;

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rustc_hash::FxHasher;

use rune_kit::shell::{
    TabDragPhase, TabDragState, TabGroupDragPhase, TabItemStatus, TabOrientation, TabSlot,
    TabStrip, TearOutSpec,
};
pub(crate) use slot::TabBreaks;

use super::*;
use crate::session_menu::{Spot, Target};
use opencode_ui::virtual_key::with_prefixed_key;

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

/// What breaks and labels add to a strip (`TabStripSection`,
/// `tab-strip.tsx:642-658`, `tabLabel`, `tab-strip.tsx:1027`): what stands between its tabs,
/// which of them a header names, and optional faint trailing labels on vertical tabs.
#[derive(Default)]
pub(crate) struct Sections {
    /// A group's header down the sidebar, a divider between two groups: each before a tab, by
    /// its place in the strip. A drag stays between two of them (`tab-strip.tsx:1205-1206`).
    pub breaks: TabBreaks,
    /// For each tab of the strip, whether its group's header names its project, so the tab
    /// leaves out its avatar (`hideAvatars`).
    pub bare: Vec<bool>,
    /// Vertical only: optional faint trailing label per tab (e.g. its server name in Customize,
    /// `packages/app/src/shell/titlebar/tab-strip.tsx:1027`).
    pub labels: Vec<Option<String>>,
}

/// Cached narrow stamp of untracked `SessionInfo` display metadata for open tabs (and optionally
/// pinned sessions) on the active server, paired with `sessions_lineage_version(s)`. Keeps
/// `titlebar` and tab-based `sidebar` regions warm across unrelated background session updates.
pub(super) fn open_tabs_sessions_stamp(s: &App, include_pins: bool) -> u64 {
    stamp::open_tabs_sessions_stamp(s, include_pins)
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
    pub renaming_any: bool,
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

/// Per-tab display face, status, and routing flags resolved from `CachedStripData` or computed
/// lazily when strip memoization is bypassed (dragging, renaming, or grouped breaks).
pub(super) struct TabMeta<'a> {
    pub face: TabFace<'a>,
    pub mark: Option<TabItemStatus>,
    pub muted: bool,
    pub has_draft: bool,
    pub marked: bool,
    pub routed: bool,
}

#[inline]
pub(super) fn menu_matches_tab(menu_on: Option<&Target>, t: &crate::tabs::Tab) -> bool {
    menu_on.is_some_and(|on| on.spot == Spot::Tab && on.id == t.id && on.server == t.server)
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
    let multi = ctx.sel_on
        && with_prefixed_key("tab:", uid, |sel_key| super::sidebar::selection::is_selected(s, sel_key));
    let menu_open = menu_matches_tab(ctx.menu_on, t);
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
    TabMeta { face, mark, muted, has_draft, marked, routed }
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
        static CACHE: std::cell::Cell<([(u64, u64, bool); CAP], u8)> =
            const { std::cell::Cell::new(([(0, 0, false); CAP], 0)) };
    }
    let id = rune::Tracked::id(&s.gestures.tab_drag);
    let ver = rune::Tracked::version(&s.gestures.tab_drag);
    let (mut entries, mut len) = CACHE.get();
    let count = usize::from(len);
    if let Some((_, _, active)) = entries[..count].iter().find(|(cid, v, _)| *cid == id && *v == ver) {
        return *active;
    }
    let mut clean = tab_drag.clone();
    clean.set_incoming(None);
    let active = *tab_drag != clean;
    if let Some(pos) = entries[..count].iter().position(|(cid, _, _)| *cid == id) {
        entries[pos] = (id, ver, active);
    } else if count >= CAP {
        entries.copy_within(1..CAP, 0);
        entries[CAP - 1] = (id, ver, active);
    } else {
        entries[count] = (id, ver, active);
        len += 1;
    }
    CACHE.set((entries, len));
    active
}

#[allow(clippy::too_many_arguments)]
fn resolve_overlay(
    tabs_ref: &[crate::tabs::Tab],
    indices: &[usize],
    all_in_bounds: bool,
    here: &opencode_kit::servers::ServerKey,
    active_index: Option<usize>,
    open_session_id: Option<&str>,
    routed_session: Option<(&opencode_kit::servers::ServerKey, &str)>,
    menu_owner_idx: Option<usize>,
) -> cache::StripOverlay {
    let at_fast = |pos: Option<usize>| {
        pos.filter(|_| all_in_bounds).and_then(|p| indices.get(p)).and_then(|&i| tabs_ref.get(i))
    };
    let open_idx = open_session_id.and_then(|oid| {
        let matches = |t: &crate::tabs::Tab| t.id == oid && (t.is_draft() || t.server == *here);
        active_index
            .filter(|_| at_fast(active_index).is_some_and(matches))
            .or_else(|| indices.iter().filter_map(|&i| tabs_ref.get(i)).position(matches))
    });
    let routed_idx = routed_session.and_then(|(rsrv, rroot)| {
        let matches = |t: &crate::tabs::Tab| !t.is_draft() && t.server == *rsrv && t.id == rroot;
        active_index
            .filter(|_| at_fast(active_index).is_some_and(matches))
            .or_else(|| open_idx.filter(|_| at_fast(open_idx).is_some_and(matches)))
            .or_else(|| indices.iter().filter_map(|&i| tabs_ref.get(i)).position(matches))
    });
    cache::StripOverlay { active_index, open_idx, routed_idx, menu_owner_idx }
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
    let here = s.checkout.active_untracked();
    let all_in_bounds = indices.iter().all(|&i| i < tabs_ref.len());
    let tabs_len = if all_in_bounds {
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
    let (routed_session, open_session_id) = match &*s.route {
        Route::Session { id: r, server } => {
            (Some((server, s.root_of(r))), (server == here).then_some(r.as_str()))
        }
        _ => (None, None),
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
    let heard = s.browser_heard_stamp();
    let data_gate = can_memo_strip.then(|| {
        cache::data_gate_key(s, tabs_ver, settings_open, vertical, sel_on, hide_avatars, locale_id)
    });
    let view_gate = can_memo_strip.then(|| {
        cache::view_gate_key(
            s, active_index, menu_owner_idx, track_layout, viewport_bits, has_trailing, keymap_ver,
            width_lock_bits, sidebar_w_bits, pal_key, icons_ver, scale_bits, switching, spring,
            show_hints, sel_on, sel_mod, sel_active, can_tear, touch_controls, hover_none, heard,
        )
    });
    let cached = cache::lookup(
        tabs_cell, key, tabs_ver, here, indices, data_gate, view_gate,
        &sections.bare, &sections.labels, previewed, shortcuts.as_deref(),
    );
    let (order, nav_ids, nav_ids_ver, order_ver, cached_data, cached_strip_ver, ids_from_cache) = match cached {
        Some(hit) => (hit.order, hit.nav_ids, hit.nav_ids_ver, hit.order_ver, hit.data, hit.strip_ver, true),
        None => {
            let ids: Rc<[String]> = if all_in_bounds {
                indices.iter().map(|&i| tabs_ref[i].uid()).collect()
            } else {
                indices.iter().filter_map(|&i| tabs_ref.get(i)).map(crate::tabs::Tab::uid).collect()
            };
            let mut h_ids = FxHasher::default();
            ids.hash(&mut h_ids);
            let mut h_ord = FxHasher::default();
            indices.hash(&mut h_ord);
            let order: Rc<[usize]> = Rc::from(indices);
            (order, ids, h_ids.finish(), h_ord.finish(), None, None, false)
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
        drag_active: drag_moving, drag_pressed, renaming_any, switching, spring, routed_session, show_hints,
        sel_on, sel_mod, sel_active, can_tear, touch_controls, hover_none, heard,
    };
    let (data, strip_ver) = if let Some(ver) = cached_strip_ver {
        cache::subscribe_hit(s, tabs_len);
        (None, Some(ver))
    } else if let Some(dg) = data_gate {
        let data_from_cache = cached_data.is_some();
        let data = match cached_data {
            Some(d) => {
                cache::subscribe_hit(s, tabs_len);
                d
            }
            None => Rc::new(cache::build_cached_strip_data(
                s, here, tabs_ref, indices, tabs_len, vertical, hide_avatars, sel_on,
                &sections.bare, &sections.labels, dg,
            )),
        };
        let overlay = resolve_overlay(
            tabs_ref, indices, all_in_bounds, here, active_index,
            open_session_id, routed_session, menu_owner_idx,
        );
        let ver = cache::compute_strip_ver(
            key, vertical, track_layout, viewport_bits, has_trailing, keymap_ver, sidebar_w_bits,
            tabs_len, data.base_hash, overlay, &data.tabs, shortcuts.as_deref(),
            hide_avatars, sel_active, previewed, ctx,
        );
        cache::store(
            tabs_cell, key, tabs_ver, here, &order, &nav_ids, nav_ids_ver, order_ver,
            ids_from_cache, data_from_cache, (!data_from_cache).then_some(&data),
            view_gate, Some(ver), previewed, shortcuts.as_deref(),
        );
        (Some(data), Some(ver))
    } else {
        if !ids_from_cache {
            cache::store(
                tabs_cell, key, tabs_ver, here, &order, &nav_ids, nav_ids_ver, order_ver,
                false, false, None, None, None, previewed, shortcuts.as_deref(),
            );
        }
        (None, None)
    };
    let build = move || {
        let tabs_vec: Option<Vec<&crate::tabs::Tab>> = (!all_in_bounds)
            .then(|| indices.iter().filter_map(|&i| tabs_ref.get(i)).collect());
        let slots = (0..tabs_len)
            .map(|idx| {
                let t = match tabs_vec.as_deref() {
                    Some(v) => v[idx],
                    None => &tabs_ref[order[idx]],
                };
                let uid = t.uid_str();
                let keep = banded
                    && (menu_matches_tab(menus.on.as_ref(), t)
                        || (renaming_any && menus.renames(&target(s, t)))
                        || previewed == Some(uid));
                TabSlot::new(uid).keep(keep)
            })
            .collect();
        let order_for_tabs = Rc::clone(&order);
        let break_plan = break_plan.map(Rc::new);
        let break_plan_for_tabs = break_plan.as_ref().map(Rc::clone);
        let bare = sections.bare;
        let labels = sections.labels;
        let nav_ids_for_tabs = Rc::clone(&nav_ids);
        let sessions_ref: &[SessionInfo] = rune::Tracked::untracked(&s.sessions);
        let projects_ref: &[model::Project] = rune::Tracked::untracked(&s.projects);
        let lazy_marks = data.is_none().then(|| s.marks_snapshot());
        let mut strip = TabStrip::new(key, orientation)
            .words(tab_words())
            .lazy_tabs(slots, move |index| {
                let t = match tabs_vec.as_deref() {
                    Some(v) => v[index],
                    None => &tabs_ref[order_for_tabs[index]],
                };
                let label = vertical
                    .then(|| labels.get(index).and_then(Option::as_deref).filter(|l| !l.is_empty()).map(str::to_owned))
                    .flatten();
                let uid = t.uid_str();
                let meta = match data.as_deref() {
                    Some(cached) => cache::resolve_tab_meta(
                        s, sessions_ref, projects_ref, here, open_session_id,
                        t, &cached.tabs[index], ctx.active_index == Some(index), ctx,
                    ),
                    None => compute_tab_meta(s, t, uid, ctx.active_index == Some(index), ctx, lazy_marks.as_ref()),
                };
                slot::item(
                    s,
                    p,
                    key,
                    t,
                    &meta,
                    uid,
                    index,
                    order_for_tabs[index],
                    Rc::clone(&nav_ids_for_tabs),
                    hide_avatars || bare.get(index).copied().unwrap_or(false),
                    label,
                    shortcuts.as_deref().and_then(|v| v[index]),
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
            .busy_essential(true)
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
                let before = (*s.route).clone();
                s.select_tab_from_tablist(id, tx);
                super::splits::drop::remember(s, id, before);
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
        if !sel_mod {
            strip = strip.drag_state(&s.gestures.tab_drag, |s: &mut App| &mut s.gestures.tab_drag);
        }
        // A tab pulled off the strip opens in a window of its own (`windows::tear`): 36 across a
        // horizontal strip, 48 out of a vertical one. The only tab goes too while another window can
        // take it.
        if (s.can_tear() || super::splits::available(s)) && !sel_mod {
            let detach_distance = if vertical { 48.0 } else { 36.0 };
            strip = strip
                .tear_out(Some(TearOutSpec { detach_distance, lone: true, ..TearOutSpec::default() }))
                // Over the chat the tab splits it; anywhere else it tears into a window.
                .on_tear_move(|s: &mut App, m, tx| {
                    if super::splits::drop::tab_move(s, &m.id, m.torn, m.window_point, tx) {
                        s.tear_back();
                    } else if s.can_tear() {
                        s.tear_move(m, tx);
                    }
                })
                .on_tear_out(|s: &mut App, t, tx| {
                    if super::splits::drop::tab_release(s, &t.id, t.window_point, tx) {
                        s.tear_back();
                    } else if s.can_tear() {
                        s.tear_release(t, tx);
                    }
                });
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

/// Normalizes a tab title and reports whether it fell back to the localized default label.
pub(super) fn classify_tab_title(title: &str) -> (Cow<'_, str>, bool) {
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
        (Cow::Borrowed(opencode_i18n::t!("session.tab.session")), true)
    } else {
        (opencode_ui::style::single_line_title(trimmed, opencode_i18n::t!("session.tab.session")), false)
    }
}

/// Zero-allocation counterpart to [`crate::tabs::tab_title`] returning `Cow::Borrowed` when no
/// whitespace collapsing is needed.
pub(super) fn tab_title_cow(title: &str) -> Cow<'_, str> {
    classify_tab_title(title).0
}

/// Borrowed tab display face used internally by `strip` and `slot::item` to avoid per-tab
/// `String` allocations for clean single-line titles.
pub(super) struct TabFace<'a> {
    pub title: Cow<'a, str>,
    pub session_title: Option<&'a str>,
    pub dir: &'a str,
    pub project: Option<&'a model::Project>,
}

pub(super) fn active_project<'a>(
    s: &'a App,
    info: Option<&model::SessionInfo>,
    dir: &str,
) -> Option<&'a model::Project> {
    info.and_then(|i| s.project_for_session(i)).or_else(|| s.project_at(dir))
}

/// A draft has no session yet, so its project is its folder's. `projects` lists the active
/// server's only, so a draft on another server has the one it had when last checked out there.
pub(super) fn draft_project<'a>(s: &'a App, t: &crate::tabs::Tab) -> Option<&'a model::Project> {
    if t.server != *s.checkout.active_untracked() {
        return s.checkout.project(&t.server, &t.id);
    }
    s.project_at(&t.directory)
}

fn tab_face<'a>(s: &'a App, t: &'a crate::tabs::Tab) -> TabFace<'a> {
    if t.is_draft() {
        return TabFace { title: tab_title_cow(""), session_title: None, dir: &t.directory, project: draft_project(s, t) };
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
    let project = active_project(s, info, dir);
    TabFace {
        title: tab_title_cow(info.map_or(t.title.as_str(), |i| &*i.title)),
        session_title: info.map(|i| &*i.title),
        dir,
        project,
    }
}

/// Borrowed project of `t`, matching [`face`]'s `.project` and tracked reads without formatting or
/// allocating its title (or calling `checkout.known` on parked servers).
pub(crate) fn project_of<'a>(s: &'a App, t: &crate::tabs::Tab) -> Option<&'a model::Project> {
    if t.is_draft() {
        return draft_project(s, t);
    }
    if t.server != *s.checkout.active_untracked() {
        return s.checkout.project(&t.server, &t.id);
    }
    let info = s.session_untracked(&t.id);
    let dir = info.map_or(t.directory.as_str(), |i| i.directory.as_str());
    active_project(s, info, dir)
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

fn status_pair_for_session(
    s: &App,
    here: &opencode_kit::servers::ServerKey,
    t: &crate::tabs::Tab,
    snap: &crate::session::meta::status::MarksSnapshot<'_>,
) -> (Option<TabItemStatus>, Option<TabItemStatus>) {
    if t.server != *here {
        let m = s.checkout.snap(&t.server, &t.id).map(map_tab_status);
        return (m, m);
    }
    let marks = snap.marks_for_root(&t.id);
    (
        s.status_from_marks_as(&t.id, marks, false).map(map_tab_status),
        s.status_from_marks_as(&t.id, marks, true).map(map_tab_status),
    )
}

/// Computes `(mark_when_closed, mark_when_open)` once so cached tab rows switch status across
/// route changes without rebuilding `MarksSnapshot`.
pub(super) fn status_pair_with(
    s: &App,
    here: &opencode_kit::servers::ServerKey,
    t: &crate::tabs::Tab,
    snap: &crate::session::meta::status::MarksSnapshot<'_>,
) -> (Option<TabItemStatus>, Option<TabItemStatus>) {
    if t.is_draft() {
        return match s.tab(&t.id) {
            Some(other) if !other.is_draft() => status_pair_for_session(s, here, other, snap),
            _ => {
                let marks = snap.marks_for_root(&t.id);
                (
                    s.status_from_marks_as(&t.id, marks, false).map(map_tab_status),
                    s.status_from_marks_as(&t.id, marks, true).map(map_tab_status),
                )
            }
        };
    }
    status_pair_for_session(s, here, t, snap)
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

