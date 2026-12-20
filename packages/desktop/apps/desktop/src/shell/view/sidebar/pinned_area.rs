//! Tabs mode's pinned area (`packages/app/src/shell/titlebar/pinned-area.tsx`, `pinned-area.css`,
//! #64668): loose pinned sessions and accordion-collapsible colored pin groups, rendered vertically
//! in side tabs and horizontally as icon-only pinned tabs in top tabs.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune_kit::shell::TabItemStatus;

use super::*;
use crate::popup::{self, Item, Menu, MenuButton as _};
use crate::session::meta::status::MarksSnapshot;
use crate::session_menu::{Spot, Target, preferences};
use opencode_ui::virtual_key::{with_prefixed_key, with_stack_key_parts};
use crate::shell::navigation::pin_drag::{self, PinDrag};
use crate::shell::navigation::row::{PinActions, PinDetails, PinTitle};
use opencode_feature_settings::new_navigation::RowAction;
use crate::tabs::pins::{self, HiddenMark, PinColor, PinGroup, PinItem, PinRef};
use opencode_i18n::t;
use session_view::style::{DOT, DOT_BADGE, Dot, dot_color, status_dot};

/// `sessions-stack` (`packages/ui/src/icons/catalog.ts:393`): Home's glyph in every layout
/// (`packages/app/src/shell/titlebar/titlebar.tsx:427,438`, `opencode#66594`).
pub(crate) static SESSIONS_STACK: Icon = Icon {
    name: "sessions-stack",
    view: 16.0,
    body: r#"<path d="M3.5 3.5H12.5M1.5 5.5V12.5H14.5V5.5H12.5H3.5H1.5Z" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

/// Group marker colors matching `pinned-area.css` (`--pinned-group-bg` / `--pinned-group-border`)
/// and `tab-groups.css` (`--tab-group-pill-border`).
fn group_colors(c: PinColor, dark: bool) -> (Color, Color, Color) {
    use rune::{oklch, oklcha};
    let (h, bd, bl) = match c {
        PinColor::Blue => (254.0, 0.12, 0.11),
        PinColor::Cyan => (206.0, 0.10, 0.095),
        PinColor::Green => (158.0, 0.10, 0.095),
        PinColor::Orange => (56.0, 0.11, 0.10),
        PinColor::Purple => (292.0, 0.12, 0.11),
        PinColor::Pink => (350.0, 0.11, 0.10),
        PinColor::Gray => (260.0, 0.012, 0.01),
    };
    if dark {
        (oklch(0.62, bd, h), oklcha(0.75, bd, h, 0.55), oklcha(0.42, bd * 0.85, h, 0.55))
    } else {
        (oklch(0.64, bl, h), oklcha(0.45, bl, h, 0.45), oklcha(0.78, bl * 0.9, h, 0.72))
    }
}

/// 10×10 rounded-2 colored square (`[data-slot="pinned-group-rect"]`).
pub(crate) fn group_square(c: PinColor, dark: bool) -> El {
    let (bg, border, _) = group_colors(c, dark);
    el().key("group-square")
        .size(10.0, 10.0)
        .radius(2.0)
        .fill(bg)
        .box_shadow(Pal::ring_in(border))
        .a11y_hidden()
}

fn hidden_dot(p: &Pal, mark: HiddenMark) -> El {
    let dot = match mark {
        HiddenMark::Attention => Dot::Attention,
        HiddenMark::Failed => Dot::Failed,
        HiddenMark::Unread => Dot::Unread,
    };
    // Centered on the 10×10 marker's top-end corner (auto-mirrored in RTL by `El::pin`).
    // Vertical rows apply `.mx(3.0)` on the marker itself, so `-3.0` lands on the square's corner
    // in both orientations.
    el().key("group-mark").pin(None, Some(-3.0), Some(-3.0), None).child(status_dot(p, dot, DOT_BADGE))
}

/// Maximum number of keyboard-shortcut badges (`⌘1–9`) resolved for pinned sessions.
pub(crate) const SHORTCUT_LIMIT: usize = 9;

/// Allocation-free check matching [`pins::visible_items`]: whether any pinned item is visible
/// (subscribes to `PINS`, server visibility, and Recent's hide preferences identically).
pub(crate) fn has_visible_items(s: &App) -> bool {
    pins::state(s).doc.items.iter().any(|item| match item {
        PinItem::Session(r) => pins::ref_visible(s, r),
        PinItem::Group(g) => g.sessions.iter().any(|r| pins::ref_visible(s, r)),
    })
}

/// Writes up to [`SHORTCUT_LIMIT`] non-closing UIDs from `order` into `out`, filtering before
/// truncating so a pending close in the top 9 promotes the next item identically to
/// `App::nav_order().iter().take(9)`.
pub(crate) fn take_shortcut_uids<'a>(s: &App, order: &'a [String], out: &mut [&'a str; SHORTCUT_LIMIT]) -> usize {
    let _ = s.kernel.slots.get(&crate::tabs::strip_motion::STRIP_MOTION);
    let mut len = 0;
    for uid in order {
        if !crate::tabs::strip_motion::closing_uid(s, uid) {
            out[len] = uid.as_str();
            len += 1;
            if len == out.len() {
                break;
            }
        }
    }
    len
}

fn borrow_shortcuts<'a>(owned: &'a [String], out: &mut [&'a str; SHORTCUT_LIMIT]) -> usize {
    let len = owned.len().min(out.len());
    for (dst, src) in out[..len].iter_mut().zip(&owned[..len]) {
        *dst = src.as_str();
    }
    len
}

/// Collects only the first [`SHORTCUT_LIMIT`] non-closing UIDs needed to number pinned sessions
/// without cloning the full session or tab list in [`App::nav_order`].
fn owned_shortcut_uids(s: &App) -> Vec<String> {
    let _ = s.kernel.slots.get(&crate::tabs::strip_motion::STRIP_MOTION);
    let mut out = Vec::new();
    match s.nav_surface() {
        crate::tabs::actions::NavSurface::Sessions => {
            let (_, view) = crate::shell::navigation::cached_view(s);
            for uid in &*view.order {
                if !crate::tabs::strip_motion::closing_uid(s, uid) {
                    out.push(uid.clone());
                    if out.len() == SHORTCUT_LIMIT {
                        break;
                    }
                }
            }
        }
        crate::tabs::actions::NavSurface::Tabs => {
            // `navigation::tabs::visible_uids` lists every visible pin first and omits pinned tabs
            // from the unpinned tail, so pinned ⌘1–9 indices depend only on visible pins (avoiding
            // `tabs::sections::laid` and cloning unpinned open tabs).
            let mut push = |uid: String| -> bool {
                if crate::tabs::strip_motion::closing_uid(s, &uid) {
                    return false;
                }
                out.push(uid);
                out.len() == SHORTCUT_LIMIT
            };
            let doc = &pins::state(s).doc;
            'items: for item in &doc.items {
                match item {
                    PinItem::Session(r) if pins::ref_visible(s, r) => {
                        if push(r.uid()) {
                            break 'items;
                        }
                    }
                    PinItem::Group(g) => {
                        let collapsed = doc.collapsed.get(&g.id).copied().unwrap_or(false);
                        for r in g.sessions.iter().filter(|r| pins::ref_visible(s, r) && (!collapsed || pins::is_current(s, r))) {
                            if push(r.uid()) {
                                break 'items;
                            }
                        }
                    }
                    PinItem::Session(_) => {}
                }
            }
        }
        crate::tabs::actions::NavSurface::Narrow => {
            out = s.nav_order();
            out.truncate(SHORTCUT_LIMIT);
        }
    }
    out
}

/// Vertical `PinnedArea` for side tabs, with a divider below it when `divider`.
pub(crate) fn vertical(s: &App, p: &Pal, divider: bool) -> Option<El> {
    if !has_visible_items(s) {
        return None;
    }
    // Shortcut numbers (1..=9) are only visible while Mod hints are active (matching `tab_strip`).
    if !crate::tab_hints::shown(s) {
        return vertical_with_nav(s, p, divider, &[]);
    }
    let owned = owned_shortcut_uids(s);
    let mut shortcuts = [""; SHORTCUT_LIMIT];
    let len = borrow_shortcuts(&owned, &mut shortcuts);
    vertical_with_nav(s, p, divider, &shortcuts[..len])
}

#[derive(Clone, Copy)]
struct VerticalPinCtx<'a> {
    pal_key: (usize, u64, bool, bool, bool, u16),
    icons_ver: (u64, u64),
    scale_bits: u32,
    locale_id: &'static str,
    rtl: bool,
    hover_none: bool,
    show_hints: bool,
    recent: bool,
    actions: &'a [RowAction],
    menu_on: Option<&'a Target>,
    drag: &'a PinDrag,
    tabs: &'a pins::TabIndex<'a>,
    marks: Option<&'a MarksSnapshot<'a>>,
}

fn vertical_slot(s: &App, p: &Pal, r: &PinRef, nav_order: &[&str], ctx: VerticalPinCtx<'_>, fade: bool) -> El {
    let slot = with_stack_key_parts(&["pin-slot-", r.server.as_str(), "\0", r.session_id.as_str()], |k| el().key(k))
        .w_full()
        .motion(super::row_motion::GLIDE);
    let slot = if fade { slot.transition(super::row_motion::fade(*s.appearance_state.reduced_motion).hold_layout()) } else { slot };
    slot.child(vertical_session(s, p, r, nav_order, ctx))
}

/// Vertical `PinnedArea` using a caller-supplied `nav_order` (only the first `SHORTCUT_LIMIT`
/// non-closing UIDs are inspected, and only while shortcut hints are active).
pub(crate) fn vertical_with_nav(s: &App, p: &Pal, divider: bool, nav_order: &[&str]) -> Option<El> {
    if !has_visible_items(s) {
        return None;
    }
    let items = pins::visible_items(s);
    // Keep enclosing `sidebar-list` subscribed to async project-icon loads even on per-row hits.
    let _ = &*s.appearance_state.icons;
    let nav = &s.settings.new_navigation;
    let menus = s.kernel.slots.get(&crate::session_menu::MENUS);
    let drag = s.kernel.slots.get(&pin_drag::PIN_DRAG);
    let show_hints = crate::tab_hints::shown(s);
    let nav_order = if show_hints { nav_order } else { &[] };
    let collapsed = crate::shell::navigation::state(s).collapsed.contains("pinned");
    let tabs = pins::TabIndex::new(&s.tabs, if collapsed { 0 } else { pins::item_pin_count(&items) });
    let marks = if collapsed { None } else { pins::marks_for_items(s, &items) };
    let ctx = VerticalPinCtx {
        pal_key: (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        icons_ver: (
            rune::Tracked::id(&s.appearance_state.icons),
            rune::Tracked::version(&s.appearance_state.icons),
        ),
        scale_bits: session_view::scroller::device_scale().to_bits(),
        locale_id: opencode_i18n::locale().id(),
        rtl: opencode_i18n::direction() == opencode_i18n::Direction::Rtl,
        hover_none: session_view::style::hover_none(),
        show_hints,
        recent: nav.recent_list(),
        actions: &nav.row_actions,
        menu_on: menus.on.as_ref(),
        drag,
        tabs: &tabs,
        marks: marks.as_ref(),
    };
    let head = super::section_head::pinned_header(s, p, collapsed, items.len());
    let mut area = col()
        .key("pinned-area")
        .role("group")
        .label_static(t!("sidebar.recent.pinned"))
        .w_full()
        .gap(3.0)
        .transition(super::row_motion::fade(*s.appearance_state.reduced_motion).hold_layout())
        .child(head);
    if !divider {
        area = area.pb(super::section_head::GROUP_GAP);
    }
    if !collapsed {
        let mut rows = col()
            .key("pinned-rows")
            .w_full()
            .gap(3.0)
            .motion(super::row_motion::GLIDE)
            .transition(super::row_motion::fold(*s.appearance_state.reduced_motion));
        for item in &items {
            rows = match item {
                // A pin arriving or leaving fades in or out where it is while the rows around glide,
                // as a side tab does (`row_motion`).
                PinItem::Session(r) => rows.child(vertical_slot(s, p, r, nav_order, ctx, true)),
                PinItem::Group(g) => rows.child(vertical_group(s, p, g, nav_order, ctx)),
            };
        }
        area = area.child(rows);
    }
    let has_unpinned = pins::has_unpinned_in_strip(s);
    if divider && has_unpinned {
        area = area.child(el().key("pinned-divider").mx(8.0).my(12.0).h(1.0).fill(p.border_muted).a11y_hidden());
    }
    Some(area)
}

/// Horizontal `PinnedArea` for top tabs (`pinned-area.tsx`, `orientation="horizontal"`):
/// leading divider, icon-only pinned sessions and outlined groups, trailing divider.
pub(crate) fn horizontal(s: &App, p: &Pal) -> Option<El> {
    if !has_visible_items(s) {
        return None;
    }
    let items = pins::visible_items(s);
    let tabs = pins::TabIndex::new(&s.tabs, pins::item_pin_count(&items));
    let marks = pins::marks_for_items(s, &items);
    let show_hints = crate::tab_hints::shown(s);
    let owned = show_hints.then(|| owned_shortcut_uids(s));
    let mut shortcuts = [""; SHORTCUT_LIMIT];
    let len = owned.as_deref().map_or(0, |o| borrow_shortcuts(o, &mut shortcuts));
    let nav_order = &shortcuts[..len];
    let sep = |key: &'static str| el().key(key).mx(4.0).w(1.0).h(16.0).fill(p.border_muted).a11y_hidden();
    let mut bar = row()
        .key("pinned-area-horizontal")
        .role("group")
        .label_static(t!("sidebar.recent.pinned"))
        .gap(4.0)
        .center_y()
        .child(sep("pinned-sep-start"));
    for item in &items {
        bar = match item {
            PinItem::Session(r) => bar.child(horizontal_session(s, p, r, nav_order, show_hints, &tabs, marks.as_ref())),
            PinItem::Group(g) => bar.child(horizontal_group(s, p, g, nav_order, show_hints, &tabs, marks.as_ref())),
        };
    }
    Some(bar.child(sep("pinned-sep-end")))
}

struct SessionDisplay<'a> {
    title: String,
    project: Option<&'a model::Project>,
    status: Option<TabItemStatus>,
    muted: bool,
    active: bool,
    shortcut: Option<usize>,
}

fn resolve_session<'a>(s: &'a App, r: &PinRef, nav_order: &[&str], tabs: &pins::TabIndex<'a>, marks: Option<&MarksSnapshot<'_>>) -> SessionDisplay<'a> {
    let tab = tabs.get(r);
    let info = (r.server == *crate::servers::runtime::active(s)).then(|| s.session_untracked(&r.session_id)).flatten();
    let closed = s.gestures.closed.entries().find(|c| c.tab.is(&r.server, &r.session_id));
    let raw_title = info
        .map(|i| &*i.title)
        .or_else(|| tab.map(|t| t.title.as_str()))
        .or_else(|| closed.map(|c| c.tab.title.as_str()))
        .unwrap_or("");
    let title = crate::tabs::tab_title(raw_title);
    let project = info
        .and_then(|i| s.project_for_session(i))
        .or_else(|| tab.and_then(|t| crate::view::tab_strip::face(s, t).project))
        .or_else(|| s.checkout.project(&r.server, &r.session_id));
    let status = pins::status_of_tab(s, r, tab, marks).map(|st| match st {
        crate::TabStatus::Busy => TabItemStatus::Busy,
        crate::TabStatus::Attention => TabItemStatus::Attention,
        crate::TabStatus::Unread => TabItemStatus::Unread,
        crate::TabStatus::Failed => TabItemStatus::Failed,
    });
    let muted = preferences::muted(&r.server, &r.session_id);
    let active = pins::is_current(s, r);
    let shortcut = nav_order.iter().take(SHORTCUT_LIMIT).position(|u| pins::uid_eq(r, u)).map(|i| i + 1);
    SessionDisplay { title, project, status, muted, active, shortcut }
}

fn vertical_session(s: &App, p: &Pal, r: &PinRef, nav_order: &[&str], ctx: VerticalPinCtx<'_>) -> El {
    let d = resolve_session(s, r, nav_order, ctx.tabs, ctx.marks);
    let target = Target::on(&r.server, &r.session_id, Spot::Row);
    let marked = ctx.menu_on == Some(&target);
    let multi_selected = with_stack_key_parts(&["pinned:", r.server.as_str(), "\0", r.session_id.as_str()], |k| {
        super::selection::is_selected(s, k)
    });
    let has_draft = super::pins::session_has_draft(s, &r.server, &r.session_id, d.active);
    let editing_field = crate::session_menu_view::field(s, p, &target, UI_MED);
    let (drag_offset, drag_lifted) = if editing_field.is_none() { ctx.drag.state_for(&r.server, &r.session_id) } else { (0.0, false) };
    let panel_controls =
        d.active && !s.narrow() && s.nav_surface() == crate::tabs::actions::NavSurface::Tabs;
    let details = PinDetails::of(s, &r.server, &r.session_id, d.project.map(|pr| pr.name.as_str()), ctx.recent, ctx.actions.contains(&RowAction::HideUntilReply));
    // The project's tile leads the row unless its name is shown, as on every other row; a
    // shortcut hint still takes the tile's place.
    let leads = details.design.tile() || (ctx.show_hints && d.shortcut.is_some());
    let build_row = |editing: Option<El>| {
        let not_editing = editing.is_none();
        let show_draft = has_draft && not_editing;
        let avatar = crate::icons::tab_badge(s, p, d.project, &d.title, d.shortcut, ctx.show_hints);
        let mark = match d.status {
            Some(TabItemStatus::Busy) => Some(session_view::style::tab_busy_glyph(&crate::palette::kit(p), 14.0)),
            _ if d.muted => Some(super::pins::muted_mark(p)),
            Some(TabItemStatus::Attention) => Some(status_dot(p, Dot::Attention, DOT)),
            Some(TabItemStatus::Unread) if !d.active => Some(status_dot(p, Dot::Unread, DOT)),
            Some(TabItemStatus::Failed) if !d.active => Some(status_dot(p, Dot::Failed, DOT)),
            _ => None,
        };
        let highlighted = d.active || multi_selected;
        let ink = super::section_head::row_ink(p, highlighted);
        let title = match editing { Some(field) => PinTitle::Edit(field), None => PinTitle::Text(&d.title, ink) };
        let pin = Rc::new(r.clone());
        let (pin_click, pin_ctx, pin_close) = (Rc::clone(&pin), Rc::clone(&pin), pin);
        let drag_uid = not_editing.then(|| r.uid());
        let sel_press: Rc<str> =
            with_stack_key_parts(&["pinned:", r.server.as_str(), "\0", r.session_id.as_str()], |k| Rc::from(k));
        let sel_ctx = Rc::clone(&sel_press);
        let mut item = row()
            .role("tab")
            .label(d.title.clone())
            .focus_selected(d.active)
            .controls(if panel_controls { "panel-body" } else { "" })
            .w_full()
            .pl(8.0)
            .pr(4.0)
            .gap(8.0)
            .radius(6.0)
            .focus_inset(p)
            .hover_group_focus()
            .fill(if highlighted { p.pressed } else if marked { p.hover } else { Color::TRANSPARENT })
            .hover(if highlighted || marked { Color::TRANSPARENT } else { p.hover })
            .on_press(move |s: &mut App, tx: &mut Tx| {
                if not_editing && pin_drag::dropped(s) && pin_drag::take_press(s, &pin_click.uid()) {
                    return;
                }
                if super::selection::handle_press(s, &sel_press, tx) {
                    return;
                }
                pins::open_pin(s, &pin_click, tx);
            })
            // A middle click unpins it and closes its tab (`onMiddleClick`, opencode#66265).
            .closable_tab(move |s: &mut App, tx: &mut Tx| pins::close(s, &pin_close, tx))
            .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
                if super::selection::handle_context_menu(s, &sel_ctx, press, tx) {
                    return;
                }
                open_pin_menu(s, &pin_ctx, true, press, tx);
            })
            .children(leads.then(|| el().size(16.0, 16.0).center().child(avatar)));
        if d.muted || show_draft {
            item = item.description(super::pins::row_description(d.status, d.muted, show_draft));
        }
        let draft = show_draft.then(|| el().key("draft-badge").size(16.0, 16.0).center().child(super::pins::draft_mark(p)));
        let pin_actions = drag_uid.as_deref().filter(|_| !ctx.actions.is_empty()).map(|uid| PinActions {
            server: &r.server, id: &r.session_id, uid, unread: d.status == Some(TabItemStatus::Unread), actions: ctx.actions, always_show: marked || ctx.hover_none, hover_none: ctx.hover_none,
        });
        let item = details.lay_out(p, item, title, draft, mark, highlighted, pin_actions.as_ref());
        match drag_uid {
            Some(uid) => pin_drag::attach_area(item, uid, drag_offset, drag_lifted),
            None => item,
        }
    };
    if let Some(field) = editing_field {
        return with_stack_key_parts(&["pin-", r.server.as_str(), "\0", r.session_id.as_str()], |k| {
            build_row(Some(field)).key(k)
        });
    }
    let project_key = d.project.map(|pr| {
        (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
    });
    let mut h = DefaultHasher::new();
    (
        (ctx.pal_key, ctx.icons_ver, ctx.scale_bits, ctx.locale_id),
        (
            r.server.as_str(),
            r.session_id.as_str(),
            d.active,
            panel_controls,
            multi_selected,
            marked,
            d.status,
            d.muted,
            has_draft,
            d.shortcut,
            ctx.show_hints,
        ),
        (d.title.as_str(), project_key, drag_offset.to_bits(), drag_lifted),
        (&details, leads, ctx.hover_none, ctx.actions),
    )
        .hash(&mut h);
    with_stack_key_parts(&["pin-", r.server.as_str(), "\0", r.session_id.as_str()], |k| {
        rune::memo(k, h.finish(), || build_row(None))
    })
}

fn horizontal_session(s: &App, p: &Pal, r: &PinRef, nav_order: &[&str], show_hints: bool, tabs: &pins::TabIndex<'_>, marks: Option<&MarksSnapshot<'_>>) -> El {
    let d = resolve_session(s, r, nav_order, tabs, marks);
    let has_draft = super::pins::session_has_draft(s, &r.server, &r.session_id, d.active);
    let target = Target::on(&r.server, &r.session_id, Spot::Row);
    let marked = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target);
    let avatar = if d.status == Some(TabItemStatus::Busy) && !show_hints {
        session_view::style::tab_busy_glyph(&crate::palette::kit(p), 14.0)
    } else {
        crate::icons::tab_badge(s, p, d.project, &d.title, d.shortcut, show_hints)
    };
    let dot = match d.status {
        Some(TabItemStatus::Attention) => Some(Dot::Attention),
        Some(TabItemStatus::Unread) if !d.active && !d.muted => Some(Dot::Unread),
        Some(TabItemStatus::Failed) if !d.active && !d.muted => Some(Dot::Failed),
        _ => None,
    };
    let mut lead = if let Some(dot) = dot {
        // `El::cutout_circle` is physical (not mirrored in RTL), while `.pin(..., Some(-3.0), ...)`
        // mirrors to the start edge in RTL, so place the hole at physical `[0.0, 0.0]` in RTL.
        let cut_x = if opencode_i18n::direction() == opencode_i18n::Direction::Rtl { 0.0 } else { 16.0 };
        let mark = el().key("mark").size(16.0, 16.0).center().cutout_circle([cut_x, 0.0], 4.0, 5.0).child(avatar);
        el().size(16.0, 16.0).center().child(mark).child(
            el().key("dot").pin(None, Some(-3.0), Some(-3.0), None).size(DOT_BADGE, DOT_BADGE).radius(DOT_BADGE / 2.0).fill(dot_color(p, dot)).a11y_hidden(),
        )
    } else {
        el().size(16.0, 16.0).center().child(avatar)
    };
    if has_draft {
        lead = lead.child(super::pins::corner_draft_badge(p).pin(None, None, Some(-4.0), Some(-3.0)));
    }
    let pin = Rc::new(r.clone());
    let (pin_click, pin_ctx, pin_close) = (Rc::clone(&pin), Rc::clone(&pin), pin);
    let mut slot = with_stack_key_parts(&["pin-h-", r.server.as_str(), "\0", r.session_id.as_str()], |k| row().key(k))
        .role("tab")
        .label(d.title.clone())
        .help(d.title)
        .focus_selected(d.active)
        .controls(if d.active && !s.narrow() {
            "panel-body"
        } else {
            ""
        })
        .size(28.0, 28.0)
        .center()
        .radius(6.0)
        .focus_inset(p)
        .fill(if d.active { p.pressed } else if marked { p.hover } else { Color::TRANSPARENT })
        .hover(if d.active || marked { Color::TRANSPARENT } else { p.hover })
        .on_press(move |s: &mut App, tx: &mut Tx| pins::open_pin(s, &pin_click, tx))
        // A middle click unpins it and closes its tab (`onMiddleClick`, opencode#66265).
        .closable_tab(move |s: &mut App, tx: &mut Tx| pins::close(s, &pin_close, tx))
        .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| open_pin_menu(s, &pin_ctx, false, press, tx))
        .child(lead);
    if has_draft {
        slot = slot.help_row(t!("rune.sidebar.unsentDraft"));
    }
    if d.muted || has_draft {
        slot = slot.description(super::pins::row_description(d.status, d.muted, has_draft));
    }
    slot
}

/// A header's chevron that shows immediately with the pointer over the header's row or with the
/// keyboard's focus on its toggle (the ancestor keyed `toggle`), and always where the pointer
/// cannot hover (`pinned-area.tsx:376`, `recent-sessions.tsx:1222-1225`, opencode#66265).
/// It rotates over 150 ms when toggled.
pub(super) fn group_chevron(p: &Pal, open: bool, toggle: &str) -> El {
    let chevron = icon(&ic::FILL_TRIANGLE_DOWN, 14.0)
        .color(p.icon_muted)
        .icon_rotation(if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 })
        .mirror_in_rtl()
        .motion(Spring::new(0.15, 0.0));
    if session_view::style::hover_none() {
        return chevron;
    }
    chevron.group_opacity(0.0, 1.0).group_focus_within(toggle.to_owned()).group_motion(INSTANT, INSTANT)
}

fn group_marker(p: &Pal, color: PinColor, hidden: Option<HiddenMark>, vertical: bool, rtl: bool) -> El {
    let mut sq = group_square(color, p.dark);
    if hidden.is_some() {
        // `El::cutout_circle` is physical (not mirrored in RTL), matching `hidden_dot`'s corner.
        let cut_x = if rtl { 0.0 } else { 10.0 };
        sq = sq.cutout_circle([cut_x, 0.0], 4.0, 5.0);
    }
    let mut marker = el().key("marker").size(10.0, 10.0).center().child(sq).children(hidden.map(|m| hidden_dot(p, m)));
    if vertical { marker = marker.mx(3.0); }
    marker
}

fn vertical_group(s: &App, p: &Pal, g: &PinGroup, nav_order: &[&str], ctx: VerticalPinCtx<'_>) -> El {
    let open = !pins::state(s).doc.collapsed.get(&g.id).copied().unwrap_or(false);
    let hidden = pins::hidden_mark_with(s, g, ctx.tabs, ctx.marks);
    let menu_open = with_prefixed_key("pin-group-menu-", &g.id, |menu_key| s.popup.open_at(menu_key));
    let hidden_tag = hidden.map(|m| match m {
        HiddenMark::Attention => 1u8,
        HiddenMark::Failed => 2,
        HiddenMark::Unread => 3,
    });
    let mut h = DefaultHasher::new();
    (
        (ctx.pal_key, ctx.scale_bits, ctx.locale_id, ctx.rtl, ctx.hover_none),
        (g.id.as_str(), g.name.as_str(), g.color, open, hidden_tag, menu_open),
    )
        .hash(&mut h);
    let header_row = with_prefixed_key("pin-group-row-", &g.id, |hdr_key| {
        rune::memo(hdr_key, h.finish(), || {
            let marker = group_marker(p, g.color, hidden, true, ctx.rtl);
            let label_el = super::section_head::fade(text(g.name.clone()).font(UI_MED).color(p.text).shrink().min_w(0.0), UI_MED).dir(rune::Direction::Auto);
            let (toggle_id, ctx_id, trigger_id) = (g.id.clone(), g.id.clone(), g.id.clone());
            let menu_key = format!("pin-group-menu-{}", g.id);
            let (trigger_key, ctx_key) = (menu_key.clone(), menu_key.clone());
            let trigger = with_prefixed_key("pin-group-trigger-", &g.id, |k| row().key(k))
                .role("button")
                .label(g.name.clone())
                .expanded(open)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h(28.0)
                .pl(8.0)
                .pr(32.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .focus_inset(p)
                // Commit without `tx.instant()` so the chevron rotates smoothly over 150 ms (`CHEVRON`,
                // `packages/app/src/shell/titlebar/pinned-area.tsx:376`, `opencode#66265`).
                .on_press(move |s: &mut App, _tx: &mut Tx| {
                    pins::update(s, |d| d.toggle_group(&toggle_id));
                })
                // A right-click opens the menu where the row's `⋯` does, as official's `Menu` (`bottom-end`).
                .on_secondary_press(move |s: &mut App, _: rune::PointerPress, tx: &mut Tx| {
                    open_group_menu(s, &ctx_id, ctx_key.clone().into(), rune::Align::End, tx)
                })
                // The toggle's fill follows the ROW's hover, the pointer over the row's menu button
                // too (`pinned-area.tsx:350`: `group-hover/row:bg-v2-overlay-simple-overlay-hover`), and
                // not the keyboard's focus, which draws the ring alone.
                .child(el().key("hover").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(6.0).fill(p.hover).group_opacity(0.0, 1.0).a11y_hidden())
                .child(marker)
                .child(label_el)
                .child(with_prefixed_key("pin-group-trigger-", &g.id, |k| group_chevron(p, open, k)));
            let dots = super::super::home::projects::icon_button(p, menu_key.as_str(), t!("navigation.group.options"), &ic::OUTLINE_DOTS, menu_open)
                .menu_button(menu_key.as_str(), move |s: &mut App, tx: &mut Tx| {
                    open_group_menu(s, &trigger_id, trigger_key.clone().into(), rune::Align::End, tx)
                });
            let dots = el().pin(None, Some(4.0), Some(4.0), None).child(if menu_open { dots } else { session_view::style::hover_reveal(dots) });
            row().w_full().hover_group_pointer().child(trigger).child(dots)
        })
    });

    let mut group_col = with_prefixed_key("pin-group-", &g.id, |k| col().key(k)).w_full().gap(3.0).child(header_row);
    let visible = pins::visible_in_group(s, g);
    if !visible.is_empty() {
        let mut sessions = col().key("sessions").w_full().pl(24.0).gap(3.0);
        // Logical start rail (`inset-inline-start: 15.5px`), RTL-safe.
        sessions = sessions.child(el().key("rail").pin(Some(15.5), Some(2.0), None, Some(2.0)).w(1.0).radius(1.0).fill(p.border_muted).a11y_hidden());
        for r in visible {
            sessions = sessions.child(vertical_slot(s, p, r, nav_order, ctx, false));
        }
        group_col = group_col.child(sessions);
    }
    group_col
}

fn horizontal_group(s: &App, p: &Pal, g: &PinGroup, nav_order: &[&str], show_hints: bool, tabs: &pins::TabIndex<'_>, marks: Option<&MarksSnapshot<'_>>) -> El {
    let open = !pins::state(s).doc.collapsed.get(&g.id).copied().unwrap_or(false);
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let marker = group_marker(p, g.color, pins::hidden_mark_with(s, g, tabs, marks), false, rtl);
    let (_, _, outline) = group_colors(g.color, p.dark);
    let toggle_id = g.id.clone();
    let ctx_id = g.id.clone();
    let ctx_key = format!("pin-group-h-{}", g.id);
    let menu_open = s.popup.open_at(&ctx_key);
    let trigger = with_prefixed_key("pin-group-h-trigger-", &g.id, |k| row().key(k))
        .role("button")
        .label(g.name.clone())
        .expanded(open)
        .size(28.0, 28.0)
        .center()
        .radius(6.0)
        .focus_inset(p)
        .hover(if menu_open { Color::TRANSPARENT } else { p.hover })
        // Commit without `tx.instant()` so the chevron rotates smoothly over 150 ms (`CHEVRON`,
        // `packages/app/src/shell/titlebar/pinned-area.tsx:376`, `opencode#66265`).
        .on_press(move |s: &mut App, _tx: &mut Tx| {
            pins::update(s, |d| d.toggle_group(&toggle_id));
        })
        // Top tabs open it under the group's start (official's hidden `Menu.Trigger`, `bottom-start`).
        .on_secondary_press(move |s: &mut App, _: rune::PointerPress, tx: &mut Tx| open_group_menu(s, &ctx_id, ctx_key.clone().into(), rune::Align::Start, tx))
        .child(marker);
    let trigger = if menu_open {
        trigger.fill(p.pressed)
    } else {
        trigger.help(g.name.clone())
    };
    // No gap between the group's square and its sessions (`pinned-area.tsx:390`, opencode#66343).
    let mut r = with_prefixed_key("pin-group-h-", &g.id, |k| row().key(k))
        .center_y()
        .radius(8.0)
        .box_shadow(Pal::ring_in(outline))
        .child(trigger);
    for ses in pins::visible_in_group(s, g) {
        r = r.child(horizontal_session(s, p, ses, nav_order, show_hints, tabs, marks));
    }
    r
}

fn open_pin_menu(s: &mut App, r: &PinRef, vertical: bool, press: rune::PointerPress, tx: &mut Tx) {
    // `pinned-area.tsx:546-562` (opencode#66576, opencode#67499): Rename, PinMenuItems, Mark read/unread, ---, Copy >, Export…, ---, Close tab.
    crate::session_menu::hydrate(s);
    let target = Target::on(&r.server, &r.session_id, Spot::Row);
    let (server, id) = (r.server.clone(), r.session_id.clone());
    let pin = r.clone();
    let (read, copy_sub, plugins) = crate::servers::runtime::with_server(s, &server, |s| {
        (
            crate::session_menu::read_toggle_line(s, &target),
            crate::session_menu::copy::submenu(s, &server, &id),
            crate::session_menu::plugin_lines(s, &id),
        )
    })
    .unwrap_or_default();
    let known = copy_sub.is_some();
    let regenerating = s.kernel.slots.get(&crate::session_menu::MENUS).generating(&server, &id);
    let mut lines = vec![
        crate::session_menu::Line::Extra(Item::new("rename", t!("common.rename")).enabled(!regenerating)),
    ];
    lines.extend(pins::menu_lines(s, &server, &id));
    if vertical && let Some((at, count)) = pin_drag::position_in_area(s, &server, &id).filter(|&(_, count)| count > 1) {
        lines.push(crate::session_menu::Line::Extra(Item::new("pin-up", t!("sidebar.recent.moveUp")).enabled(at > 0)));
        lines.push(crate::session_menu::Line::Extra(Item::new("pin-down", t!("sidebar.recent.moveDown")).enabled(at + 1 < count)));
    }
    if let Some(read_line) = read {
        lines.push(read_line);
    }
    let muted = preferences::muted(&server, &id);
    if !id.is_empty() {
        lines.push(crate::session_menu::Line::Extra(Item::new(
            "mute",
            if muted { t!("sidebar.recent.unmute") } else { t!("sidebar.recent.mute") },
        )));
    }
    lines.push(crate::session_menu::Line::Sep);
    if let Some(sub) = copy_sub {
        lines.push(sub);
    }
    lines.push(crate::session_menu::Line::Extra(
        Item::new("export", format!("{}\u{2026}", t!("common.export"))).enabled(known && !s.exporting(&server, &id)),
    ));
    lines.extend(plugins);
    lines.push(crate::session_menu::Line::Sep);
    lines.push(crate::session_menu::Line::Extra(Item::new("close", t!("common.closeTab"))));
    let menu = crate::session_menu::menu(&lines);
    s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = Some(target.clone());
    tx.instant();
    popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
        s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = None;
        tx.instant();
        let before = (*s.route).clone();
        match picked {
            Some("rename") => crate::session_menu::rename_dialog::open(s, &target),
            Some("pin-up") => pin_drag::move_in_area(s, &server, &id, -1),
            Some("pin-down") => pin_drag::move_in_area(s, &server, &id, 1),
            Some("mute") => preferences::update(s, preferences::Kind::Muted, &server, &id, !muted),
            Some("close") => pins::close(s, &pin, tx),
            Some(action @ ("regenerate-title" | "export" | "read" | "unread")) => crate::session_menu::run(s, &target, action, tx),
            Some(action) if action.starts_with("copy:") || action.starts_with("plugin:") => crate::session_menu::run(s, &target, action, tx),
            Some(menu_id) => {
                pins::run_menu(s, &server, &id, menu_id, tx);
            }
            None => {}
        }
        crate::shell::navigation::archive::animate_unless_switched(s, &before, tx);
    });
}

fn open_group_menu(s: &mut App, group_id: &str, at: rune::PopupAnchor, align: rune::Align, tx: &mut Tx) {
    let Some(g) = pins::state(s).doc.groups().find(|g| g.id == group_id).cloned() else { return };
    // `GroupEditor` (`pinned-area.tsx:449-489`): the group's name in a bare field, its square
    // before it, then its colours as a radio list, then Ungroup and Unpin, 192 wide (`w-48`).
    let (lead_id, edit_id, rows_id, color_id, id) = (g.id.clone(), g.id.clone(), g.id.clone(), g.id.clone(), g.id.clone());
    let lead = move |s: &App, p: &Pal| {
        let color = pins::state(s).doc.groups().find(|g| g.id == lead_id).map(|g| g.color);
        color.map_or_else(el, |c| group_square(c, p.dark))
    };
    let rename = move |s: &mut App, name: &str, _: &mut Tx| pins::update(s, |d| d.rename_group(&edit_id, name.to_owned()));
    // A colour is a radio row: it recolours the group and the menu stays open.
    let recolor = move |s: &mut App, choice: &str, _: &mut Tx| {
        if let Some(c) = choice.strip_prefix("color:").and_then(|c| PinColor::parse(Some(c))) {
            pins::update(s, |d| d.recolor_group(&color_id, c));
        }
    };
    let rows = move |s: &App| {
        let current = pins::state(s).doc.groups().find(|g| g.id == rows_id).map(|g| g.color);
        let menu = Menu::new(t!("tabs.groups.color")).width(192.0).align(align).separator();
        pins::AUTO_COLORS
            .into_iter()
            .fold(menu, |m, c| {
                let ((lf, le, _), (df, de, _)) = (group_colors(c, false), group_colors(c, true));
                m.item(Item::new(format!("color:{}", c.name()), c.label()).swatch([lf, le], [df, de]).radio(Some(c) == current))
            })
            .separator()
            .item(Item::new("ungroup", t!("tabs.groups.ungroup")))
            .item(Item::new("unpin-group", t!("navigation.group.unpin")))
    };
    tx.instant();
    popup::open_with_field(s, t!("tabs.groups.name.placeholder"), &g.name, lead, rename, recolor, rows, at, tx, move |s: &mut App, picked, tx| {
        tx.instant();
        match picked {
            Some("ungroup") => pins::update(s, |d| d.ungroup(&id)),
            Some("unpin-group") => pins::update(s, |d| d.unpin_group(&id)),
            _ => return,
        }
        tx.animated();
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn seed_tabs_scene(s: &mut App, side: bool) {
    crate::scenes::open_scene(s);
    s.finish_stream();
    use crate::settings::new_navigation::{NavMode, SidebarSort};
    s.settings.new_navigation.mode = if side { NavMode::Sessions } else { NavMode::Tabs };
    s.settings.new_navigation.sidebar_sort = SidebarSort::Manual;
    *s.layout = crate::layout_state::Shell::at_rest(s.settings.effective_tab_layout());
    let server = crate::servers::runtime::active(s).clone();
    let ids: Vec<String> = s.sessions.iter().filter(|i| i.parent.is_none()).take(3).map(|i| i.id.to_string()).collect();
    if let Some(first) = ids.first() { pins::update(s, |d| d.pin(PinRef::new(server.clone(), first))); }
    if let Some(second) = ids.get(1) { pins::update(s, |d| d.create_group(PinRef::new(server.clone(), second), "g1".into(), "Focus".into(), PinColor::Blue)); }
    if let Some(third) = ids.get(2) { pins::update(s, |d| d.move_to_group(PinRef::new(server.clone(), third), "g1")); }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    // Tabs at the side: one loose pinned session + one colored pin group (2 sessions).
    ("tabs-pins-side", |s| seed_tabs_scene(s, true)),
    // Tabs at the top with the horizontal pinned area & group outline.
    ("tabs-pins-top", |s| seed_tabs_scene(s, false)),
]);
