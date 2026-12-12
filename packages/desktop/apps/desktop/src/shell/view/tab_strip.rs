//! The session tabs, as Desktop's `TitlebarTabStrip` draws them (`tab-strip.tsx`,
//! `tab-nav.tsx`): across the titlebar for top tabs, down the sidebar for side tabs. One strip
//! over one tab store, so a tab is the same element in either place and flies between them
//! when the layout changes (`El::matched`, `shell-tab-{id}`).

mod slot;

use rune_kit::shell::{
    TabBreak, TabDragPhase, TabGroupDragPhase, TabItemStatus, TabOrientation, TabSlot, TabStrip,
    TearOutSpec,
};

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
pub(crate) fn active_flight(id: &str, on_shelf: bool) -> String {
    if on_shelf { format!("{ACTIVE}-shelf-{id}") } else { format!("{ACTIVE}-{id}") }
}

/// How an Inbox card enters and leaves the list or the Working shelf (`view::inbox`): it shrinks
/// out of one and grows into the other, each where it stands, as its row closes and opens.
pub(crate) fn place_change(reduced_motion: bool) -> rune::Transition {
    if reduced_motion { rune::Transition::none() } else { rune::Transition::scale(0.9) }
}

/// A draft tab's pencil, drawn inline in `DraftTabItem` (not the catalog's `edit`).
pub(crate) static DRAFT_PENCIL: Icon = Icon {
    name: "draft-pencil",
    view: 16.0,
    body: r#"<path d="M9.00002 13.5H14M2.60419 10.9167V13.3958H5.08335L13.3959 5.08333L10.9167 2.60416L2.60419 10.9167Z" stroke="currentColor"/>"#,
};


/// What Consolidated's Group tabs and Customize add to a strip (`TabStripSection`,
/// `tab-strip.tsx:642-658`, `tabLabel`, `tab-strip.tsx:1027`): what stands between its tabs,
/// which of them a header names, and optional faint trailing labels on vertical tabs.
#[derive(Default)]
pub(crate) struct Sections {
    /// A group's header down the sidebar, a divider between two groups: each before a tab, by
    /// its place in the strip. A drag stays between two of them (`tab-strip.tsx:1205-1206`).
    pub breaks: Vec<TabBreak>,
    /// For each tab of the strip, whether its group's header names its project, so the tab
    /// leaves out its avatar (`hideAvatars`).
    pub bare: Vec<bool>,
    /// Vertical only: optional faint trailing label per tab (e.g. its server name in Customize,
    /// `packages/app/src/shell/titlebar/tab-strip.tsx:1027`).
    pub labels: Vec<Option<String>>,
}

/// Narrow stamp of untracked `SessionInfo` display metadata for open tabs (and optionally pinned
/// sessions) on the active server, paired with `sessions_lineage_version(s)`. Keeps `titlebar`
/// and tab-based `sidebar` regions warm across unrelated background session metadata ticks.
pub(super) fn open_tabs_sessions_stamp(s: &App, include_pins: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    crate::session_cost::sessions_lineage_version(s).hash(&mut h);
    let here = crate::servers::runtime::active(s);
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
    pub breaks_len: usize,
    pub viewport_bits: Option<u32>,
    pub width_lock_bits: Option<u32>,
    pub nav_ids_ver: u64,
    pub order_ver: u64,
    pub active_index: Option<usize>,
    pub menu_on: Option<&'a Target>,
    pub dragging_idx: Option<usize>,
    pub drag_active: bool,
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
}

/// The strip keyed `key`, running `orientation`. A horizontal one shares `viewport` points
/// (its width at the last layout) and keeps `trailing` (the `+` button) after its last tab.
pub(crate) fn tab_strip(s: &App, p: &Pal, key: &str, orientation: TabOrientation, viewport: Option<f32>, trailing: Option<El>) -> El {
    // A tab Undo brought back waits out of the strip until its page has opened (`strip_motion`).
    let all: Vec<usize> = (0..s.tabs.len()).filter(|&i| s.tab_in_strip(&s.tabs[i])).collect();
    tab_strip_filtered(s, p, key, orientation, viewport, trailing, &all, Sections::default())
}

/// [`tab_strip`] over a subset of tab indices (e.g. unpinned top tabs under Consolidated), keeping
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

/// A side strip of only the tabs at `indices` (in `s.tabs`), as the Customize sidebar's sections
/// draw theirs (`verticalTabStrip(…, grouped)`, `sidebar-customized.tsx`). A drag reorders them
/// among themselves; `hide_avatars` drops their project avatars under a project's header.
pub(crate) fn section_strip(s: &App, p: &Pal, key: &str, indices: &[usize], hide_avatars: bool) -> El {
    strip(s, p, key, TabOrientation::Vertical, None, None, indices, hide_avatars, Sections::default(), false)
}

/// The side strip of Consolidated's tabs under Group tabs
/// (`shell/titlebar/auto-tab-sections.tsx:197-204`, anomalyco/opencode#66350): every group's
/// shown tabs in one list, each group's header before its first tab (`tab-strip.tsx:1052-1073`).
pub(crate) fn grouped_strip(s: &App, p: &Pal, key: &str, indices: &[usize], sections: Sections) -> El {
    strip(s, p, key, TabOrientation::Vertical, None, None, indices, false, sections, false)
}

#[allow(clippy::too_many_arguments)]
fn strip_memo_ver(
    s: &App,
    key: &str,
    vertical: bool,
    track_layout: bool,
    viewport: Option<f32>,
    has_trailing: bool,
    indices: &[usize],
    tabs: &[&crate::tabs::Tab],
    nav_ids: &[String],
    shortcuts: &[Option<usize>],
    bare: &[bool],
    labels: &[Option<String>],
    hide_avatars: bool,
    sel_active: bool,
    previewed: Option<&str>,
    ctx: StripCtx<'_>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    let has_labels = vertical && labels.iter().any(|l| l.as_deref().is_some_and(|x| !x.is_empty()));
    let sidebar_w_bits = has_labels.then(|| {
        match *s.gestures.sidebar_drag {
            super::sidebar::Resize::Dragging(from) => from,
            _ => *s.sidebar_w,
        }
        .to_bits()
    });
    (
        (
            key,
            vertical,
            track_layout,
            viewport.map(f32::to_bits),
            has_trailing,
            has_trailing.then(crate::keymap::overrides::version),
            tabs.len(),
        ),
        (ctx.pal_key, ctx.icons_ver, ctx.scale_bits, opencode_i18n::locale().id()),
        (
            ctx.active_index,
            ctx.switching,
            ctx.spring.map(|sp| (sp.duration.to_bits(), sp.bounce.to_bits())),
        ),
        (ctx.show_hints, ctx.sel_on, ctx.sel_mod, sel_active, hide_avatars),
        (
            s.can_tear(),
            session_view::style::touch_controls(),
            session_view::style::hover_none(),
            s.gestures.tab_drag.width_lock.map(f32::to_bits),
            previewed,
            sidebar_w_bits,
        ),
    )
        .hash(&mut h);
    for (idx, (&tab_i, t)) in indices.iter().zip(tabs.iter()).enumerate() {
        let uid = nav_ids[idx].as_str();
        let draft = t.is_draft();
        let f = face(s, t);
        let tgt = target(s, t);
        let multi = ctx.sel_on && super::sidebar::selection::is_selected(s, &format!("tab:{uid}"));
        let marked = ctx.menu_on == Some(&tgt) || multi;
        let mark = status(s, t);
        let muted = !draft && crate::session_menu::preferences::muted(&t.server, &t.id) && mark != Some(TabItemStatus::Busy);
        let hide_av = hide_avatars || bare.get(idx).copied().unwrap_or(false);
        let lbl = vertical.then(|| labels.get(idx).and_then(Option::as_deref).filter(|l| !l.is_empty())).flatten();
        let project_key = f.project.map(|pr| {
            (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
        });
        let routed = !draft && ctx.routed_session.is_some_and(|(server, root)| *server == t.server && root == t.id);
        let on_shelf = routed.then(|| s.inbox_on_shelf(&t.server, &t.id));
        (
            tab_i,
            uid,
            draft,
            shortcuts[idx],
            hide_av,
            lbl,
            f.title.as_str(),
            f.dir,
            project_key,
            (mark, muted, marked, routed, on_shelf),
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
    sections: Sections,
    track_layout: bool,
) -> El {
    // Every server's tabs mix in one strip, each named by its `Tab::uid`.
    let current = if s.settings_open() { None } else { s.current_tab() };
    let vertical = orientation == TabOrientation::Vertical;
    let tabs: Vec<&crate::tabs::Tab> = indices.iter().filter_map(|&i| s.tabs.get(i)).collect();
    let nav_ids: std::rc::Rc<[String]> = tabs.iter().map(|t| t.uid()).collect();
    // Keep the enclosing region subscribed to async project-icon loads even when every tab's
    // per-tab avatar memo hits.
    let _ = &*s.appearance_state.icons;
    // `TabSlot::keep` is only consulted when `tabs.len() > BAND_PAST`; skipping `previewed_tab()`
    // below the band threshold avoids subscribing `titlebar`/`sidebar` to `tab_preview` on hover.
    let banded = tabs.len() > rune_kit::shell::BAND_PAST;
    let menus = s.kernel.slots.get(&crate::session_menu::MENUS);
    let previewed = banded.then(|| s.previewed_tab()).flatten();
    let active_index = current.as_deref().and_then(|cur| nav_ids.iter().position(|u| u == cur));
    let show_hints = crate::tab_hints::shown(s);
    let nav_order = s.nav_order();
    let shortcuts: Vec<Option<usize>> = nav_ids
        .iter()
        .map(|uid| nav_order.iter().take(9).position(|u| u == uid).map(|i| i + 1))
        .collect();
    let sel_on = vertical && super::sidebar::selection::enabled(s);
    let sel_mod = vertical && super::sidebar::selection::mod_held(s);
    let sel_active = vertical && super::sidebar::selection::is_active(s);
    let routed_session = match &*s.route {
        Route::Session { id: r, server } => Some((server, s.root_of(r))),
        _ => None,
    };
    // Short-circuit on `incoming_slot().is_some()` before calling `set_incoming(None)` on a clone:
    // `Incoming::Landing` shares `slot: Rc<Cell<Option<usize>>>` across clones, so clearing when
    // already `None` is a no-op that still detects a first-frame cross-window hover before gap open.
    let incoming_active = s.gestures.tab_drag.incoming_slot().is_some() || {
        let mut clean = (*s.gestures.tab_drag).clone();
        clean.set_incoming(None);
        *s.gestures.tab_drag != clean
    };
    let drag_moving = matches!(
        s.gestures.tab_drag.phase(),
        TabDragPhase::Dragging(_) | TabDragPhase::Dropping { .. }
    ) || matches!(
        s.gestures.tab_drag.group_phase(),
        TabGroupDragPhase::Dragging(_) | TabGroupDragPhase::Dropping { .. }
    ) || incoming_active;
    let drag_pressed = matches!(s.gestures.tab_drag.phase(), TabDragPhase::Pressed { .. })
        || matches!(s.gestures.tab_drag.group_phase(), TabGroupDragPhase::Pressed { .. });
    let dragging_any = drag_moving || drag_pressed;
    let (nav_ids_ver, order_ver) = {
        use std::hash::{Hash, Hasher};
        let mut h_ids = std::hash::DefaultHasher::new();
        nav_ids.hash(&mut h_ids);
        let mut h_ord = std::hash::DefaultHasher::new();
        indices.hash(&mut h_ord);
        (h_ids.finish(), h_ord.finish())
    };
    let ctx = StripCtx {
        pal_key: (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        icons_ver: (
            rune::Tracked::id(&s.appearance_state.icons),
            rune::Tracked::version(&s.appearance_state.icons),
        ),
        scale_bits: session_view::scroller::device_scale().to_bits(),
        locale_id: opencode_i18n::locale().id(),
        vertical,
        count: tabs.len(),
        breaks_len: sections.breaks.len(),
        viewport_bits: viewport.map(f32::to_bits),
        width_lock_bits: s.gestures.tab_drag.width_lock.map(f32::to_bits),
        nav_ids_ver,
        order_ver,
        active_index,
        menu_on: menus.on.as_ref(),
        dragging_idx: s.gestures.tab_drag.dragging(),
        // Treat `drag_active` as true only once dragging actually moves (`Dragging`/`Dropping` or
        // incoming cross-window drag), not during initial `Pressed` on an ordinary mouse click.
        drag_active: drag_moving,
        switching: s.switching_layout(),
        spring: s.switch_spring(),
        routed_session,
        show_hints,
        sel_on,
        sel_mod,
        sel_active,
        can_tear: s.can_tear(),
        touch_controls: session_view::style::touch_controls(),
        hover_none: session_view::style::hover_none(),
    };
    let any_editing = tabs.iter().any(|t| menus.renames(&target(s, t)));
    let can_memo_strip = !dragging_any && !any_editing && sections.breaks.is_empty();
    let strip_ver = can_memo_strip.then(|| {
        strip_memo_ver(
            s,
            key,
            vertical,
            track_layout,
            viewport,
            trailing.is_some(),
            indices,
            &tabs,
            &nav_ids,
            &shortcuts,
            &sections.bare,
            &sections.labels,
            hide_avatars,
            sel_active,
            previewed,
            ctx,
        )
    });
    let build = move || {
        let slots = tabs
            .iter()
            .zip(nav_ids.iter())
            .map(|(t, uid)| {
                let keep = banded && {
                    let target = target(s, t);
                    menus.on.as_ref() == Some(&target) || menus.renames(&target) || previewed == Some(uid.as_str())
                };
                TabSlot { id: uid.as_str().into(), pinned: false, two_line: false, keep }
            })
            .collect();
        let order: std::rc::Rc<[usize]> = indices.into();
        let order_for_tabs = std::rc::Rc::clone(&order);
        let bare = sections.bare;
        let labels = sections.labels;
        let nav_ids_for_tabs = std::rc::Rc::clone(&nav_ids);
        let mut strip = TabStrip::new(key, orientation)
            .words(tab_words())
            .lazy_tabs(slots, move |index| {
                let label = vertical
                    .then(|| labels.get(index).and_then(Option::as_deref).filter(|l| !l.is_empty()).map(str::to_owned))
                    .flatten();
                slot::item(
                    s,
                    p,
                    key,
                    tabs[index],
                    nav_ids_for_tabs[index].clone(),
                    index,
                    order_for_tabs[index],
                    std::rc::Rc::clone(&nav_ids_for_tabs),
                    hide_avatars || bare.get(index).copied().unwrap_or(false),
                    label,
                    shortcuts[index],
                    ctx,
                )
            })
            .active(current.as_deref())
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
                s.reorder_visible_tabs(&order, r.from, r.to);
            });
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

/// A draft tab's 16×16 leading face (`DraftTabItem` in `tab-nav.tsx`, #63089): the pencil icon at
/// rest, snapping immediately to the `1..=9` shortcut keycap while Mod is held.
pub(crate) fn draft_avatar(p: &Pal, active: bool, shortcut: usize, show_hints: bool) -> El {
    if show_hints {
        return crate::icons::shortcut_badge(p, shortcut);
    }
    icon(&DRAFT_PENCIL, 16.0).key("tab-icon-face").color(if active { p.icon } else { p.icon_muted })
}

/// What a tab's menu and rename act on: its session (or draft) on its own server, whichever one
/// the window works against (`tab-nav.tsx:103-104`).
pub(crate) fn target(_: &App, t: &crate::tabs::Tab) -> Target {
    Target::on(&t.server, &t.id, Spot::Tab)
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
    if t.is_draft() {
        return Face { title: crate::tabs::tab_title(""), session_title: None, dir: &t.directory, project: None };
    }
    if t.server != *crate::servers::runtime::active(s) {
        let known = s.checkout.known(&t.server, &t.id);
        return Face { title: crate::tabs::tab_title(&t.title), session_title: known.then_some(t.title.as_str()), dir: &t.directory, project: s.checkout.project(&t.server, &t.id) };
    }
    let info = s.session_untracked(&t.id);
    let dir = info.map_or(t.directory.as_str(), |i| i.directory.as_str());
    let project = info.and_then(|i| s.project_for_session(i)).or_else(|| s.project_at(dir));
    Face { title: crate::tabs::tab_title(info.map_or(t.title.as_str(), |i| &*i.title)), session_title: info.map(|i| &*i.title), dir, project }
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
    }
}

/// Desktop's tab mark (`tab-nav.tsx`'s `status`): busy while the family runs, then nothing on
/// the open tab, then attention, then the unread dot, red when the run failed.
pub(crate) fn status(s: &App, t: &crate::tabs::Tab) -> Option<TabItemStatus> {
    let mark = if t.is_draft() { s.tab_status(&t.id) } else { s.tab_status_of(t) };
    Some(match mark? {
        TabStatus::Busy => TabItemStatus::Busy,
        TabStatus::Attention => TabItemStatus::Attention,
        TabStatus::Unread => TabItemStatus::Unread,
        TabStatus::Failed => TabItemStatus::Failed,
    })
}

