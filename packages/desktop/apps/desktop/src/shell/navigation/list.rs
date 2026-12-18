//! New navigation Sessions mode sidebar view
//! (`packages/app/src/shell/navigation/{sidebar,list}.tsx`, `opencode#67793`),
//! virtualized natively inside `nav-sessions-scroll` via Rune's `El::virtual_rows`.

mod section;

use std::rc::Rc;
use std::time::Duration;

use opencode_feature_settings::new_navigation::RowAction;
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{Color, El, GrowthSpec, Key, KeyEvent, Mods, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::row::{Design, ROW_GAP, Shown, render_row, render_section_rows};
use super::view_model::{HiddenMark, ListView, NavLine, Row, Section, SectionHeading, SectionKind};
use super::DeferredFocus;
use crate::view::{INSTANT, UI, UI_MED, UI_SMALL};
use crate::view::sidebar::{GAP_ROOM, INSET_END, INSET_START, section_head};
use crate::{App, Route};
use section::render_section_header;

pub const SCROLL_KEY: &str = "nav-sessions-scroll";
const SHELF_SCROLL_KEY: &str = "nav-running-shelf-scroll";
const GUTTER_KEY: &str = "nav-sessions-gutter";

/// How far the list's clip reaches into the sidebar's start padding (side tabs' sections reach as far).
const GUTTER: f32 = 8.0;
/// A 28 pt row (or a heading) and the gap above it; taller row designs give their own estimate.
const COMPACT_EST: f32 = 28.0 + ROW_GAP;

fn space_above(lines: &[NavLine], i: usize) -> f32 {
    let Some(prev) = i.checked_sub(1).map(|j| lines[j]) else { return 0.0 };
    if prev.sec() == lines[i].sec() {
        return ROW_GAP;
    }
    // Sections sit 12 pt apart, folded or not, as side tabs' do (`SECTION_GAP`).
    12.0
}

/// Calls `tx.animated()` when `ingest` (server news, fixture playback) moved the list's rows:
/// a session arriving, leaving, changing status section, or a section appearing or emptying.
/// Rune lands what no input caused at once; this lets those moves ride the list's growth
/// springs as a click's would. Edits that leave every row in place (a title, a spinner) stay
/// instant, and the shown view is only re-read when `ingest` reports a change.
pub fn animate_moves(s: &mut App, tx: &mut Tx, ingest: impl FnOnce(&mut App, &mut Tx) -> bool) -> bool {
    let shown = super::state(s).view_cache.borrow().as_ref().map(|c| Rc::clone(&c.list));
    let changed = ingest(s, tx);
    if changed
        && let Some(before) = shown
        && s.nav_surface() == crate::tabs::actions::NavSurface::Sessions
    {
        let (_, after) = super::cached_view(s);
        if !Rc::ptr_eq(&before, &after) && moved(&before, &after) {
            tx.animated();
        }
    }
    changed
}

/// After a change that unpinned `uid`, keeps the list's content where it shows while the
/// pinned block above it shuts, so the list grows `uid`'s place open on its spring. A virtual list
/// read away from its end lands a new row at its full height, pushing every row under it down in
/// one frame, unless a kept element drives its viewport. Holding the content's top can only scroll
/// it toward the top, which stays clamped at the top, so the list rides up with the block.
pub fn hold_for_unpin(s: &App, uid: &str, tx: &mut Tx) {
    if s.nav_surface() != crate::tabs::actions::NavSurface::Sessions {
        return;
    }
    let (_, view) = super::cached_view(s);
    let shelf = s.settings.new_navigation.running_tray().then_some(view.shelf_idx).flatten();
    let listed = view.sections.iter().enumerate().any(|(i, sec)| Some(i) != view.pinned_idx && Some(i) != shelf && sec.rows.iter().any(|r| r.uid() == uid));
    if listed {
        tx.keep_on_screen(GUTTER_KEY);
    }
}

fn moved(a: &ListView, b: &ListView) -> bool {
    a.order != b.order
        || a.lines_inline.1 != b.lines_inline.1
        || a.lines_shelf.1 != b.lines_shelf.1
        || a.sections.len() != b.sections.len()
        || a.sections.iter().zip(&b.sections).any(|(x, y)| x.id != y.id || x.rows.len() != y.rows.len() || x.collapsed != y.collapsed)
}

/// Visible row UIDs in exact rendered top-to-bottom order (for `App::nav_order`).
pub fn visible_uids(s: &App) -> Vec<String> {
    super::cached_view(s).1.order.to_vec()
}

/// Scrolls `nav-sessions-scroll` to reveal newly created/activated draft `draft_id` when New
/// navigation's Sessions list is active.
pub fn reveal_draft(s: &App, draft_id: &str, tx: &mut Tx) {
    if s.nav_surface() == crate::tabs::actions::NavSurface::Sessions {
        tx.scroll_into_view_in(SCROLL_KEY, format!("nav-vdraft-{draft_id}"));
    }
}

/// Scrolls row `uid` into view in `nav-sessions-scroll` (built or unbuilt) or the Running shelf
/// (`packages/app/src/shell/navigation/list.tsx:204`).
pub fn reveal(s: &App, uid: &str, tx: &mut Tx) {
    let (_, list_view) = super::cached_view(s);
    let running_at_bottom = s.settings.new_navigation.running_tray();
    for sec in &list_view.sections {
        if let Some(r) = sec.rows.iter().find(|r| r.uid() == uid) {
            if sec.kind == SectionKind::Working && running_at_bottom {
                tx.scroll_into_view_in(SHELF_SCROLL_KEY, r.element_key());
            } else {
                tx.scroll_into_view_in(SCROLL_KEY, r.vkey(&sec.id));
            }
            return;
        }
    }
}

struct FocusStop {
    scroll_key: &'static str,
    vkey: String,
    elem_key: String,
    is_row: bool,
}

fn focus_stops(view: &ListView, running_at_bottom: bool) -> Vec<FocusStop> {
    let mut out = Vec::with_capacity(view.order.len() + view.sections.len() * 2);
    for sec in view.sections.iter().filter(|sec| !(running_at_bottom && sec.kind == SectionKind::Working)) {
        push_section_stops(&mut out, sec, false);
    }
    if running_at_bottom
        && let Some(sec) = view.sections.iter().find(|s| s.kind == SectionKind::Working)
    {
        push_section_stops(&mut out, sec, true);
    }
    out
}

/// Appends `sec`'s stops: its heading and rows (each followed by its "more" toggles, deepest
/// first). Shelf stops scroll to their own element, list stops to
/// their virtual row.
fn push_section_stops(out: &mut Vec<FocusStop>, sec: &Section, shelf: bool) {
    let scroll_key = if shelf { SHELF_SCROLL_KEY } else { SCROLL_KEY };
    let mut push = |vkey: &dyn Fn() -> String, elem_key: String, is_row: bool| {
        let vkey = if shelf { elem_key.clone() } else { vkey() };
        out.push(FocusStop { scroll_key, vkey, elem_key, is_row });
    };
    if sec.heading.is_some() && sec.collapsible {
        push(&|| sec.vhdr_key.clone(), format!("nav-sec-hdr-{}", sec.id), false);
    }
    for r in &sec.rows {
        push(&|| r.vkey(&sec.id), r.element_key(), true);
        if let Row::Session(sr) = r
            && !sr.more.is_empty()
        {
            let mut mores = sr.more.clone();
            mores.sort_unstable_by(|a, b| b.depth.cmp(&a.depth));
            for m in mores {
                push(&|| r.vkey(&sec.id), m.element_key(), false);
            }
        }
    }
}

fn handle_panes_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.mods != Mods::default() || !matches!(ev.key, Key::Home | Key::End | Key::Up | Key::Down) {
        return false;
    }
    let (_, view) = super::cached_view(s);
    let bottom = s.settings.new_navigation.running_tray();
    let stops = focus_stops(&view, bottom);
    if stops.is_empty() {
        *super::state(s).deferred_focus.borrow_mut() = DeferredFocus::Idle;
        return false;
    }
    let target_idx = match ev.key {
        Key::Home => stops.iter().position(|st| st.is_row),
        Key::End => stops.iter().rposition(|st| st.is_row),
        Key::Up | Key::Down => {
            let pending = match &*super::state(s).deferred_focus.borrow() {
                DeferredFocus::Row(k) => Some(k.clone()),
                DeferredFocus::Idle => None,
            };
            let cur = pending.as_deref().or_else(|| tx.focused());
            // The disclosure button shares its row's Up/Down position.
            let parent = cur.and_then(|k| k.strip_prefix("nav-sub-toggle-")).map(|uid| format!("nav-row-{uid}"));
            let cur = parent.as_deref().or(cur);
            if cur == Some("nav-sessions-panes") {
                Some(if ev.key == Key::Down { 0 } else { stops.len() - 1 })
            } else {
                let Some(pos) = stops.iter().position(|st| Some(st.elem_key.as_str()) == cur) else {
                    return false;
                };
                let next = if ev.key == Key::Up { pos.saturating_sub(1) } else { (pos + 1).min(stops.len() - 1) };
                if next == pos && pending.is_none() {
                    return true;
                }
                Some(next)
            }
        }
        _ => None,
    };
    let Some(idx) = target_idx else {
        return false;
    };
    let st = &stops[idx];
    *super::state(s).deferred_focus.borrow_mut() = DeferredFocus::Idle;
    tx.scroll_into_view_in(st.scroll_key, st.vkey.clone());
    tx.focus_when_shown(st.elem_key.clone(), true);
    let elem_key = st.elem_key.clone();
    tx.read_layout(elem_key.clone(), move |s: &mut App, rect, tx| {
        if rect.is_none() {
            *super::state(s).deferred_focus.borrow_mut() = DeferredFocus::Row(elem_key);
            tx.wake_after(Duration::ZERO);
        }
    });
    true
}

/// Full Sessions-mode sidebar body: action buttons, Customize bar, virtualized scrollable sections,
/// and optional Running-at-bottom shelf.
pub fn view(s: &App, p: &Pal) -> El {
    // Touch project-icon cache up front so region tracking sees icon arrivals while rows build lazily.
    let _ = &*s.appearance_state.icons;
    let (input, list_view) = super::cached_view(s);
    let settings = &s.settings.new_navigation;
    let shown = Shown::of(settings, input.servers.len());

    let auto_active = *s.route == Route::Automations && !s.settings_open();
    let new_btn = action_btn(p, "nav-new", &ic::EDIT, t!("command.session.new"), false);
    let home = action_btn(p, "nav-home", &crate::view::sidebar::pinned_area::SESSIONS_STACK, t!("home.title"), s.home_shown());
    let search = action_btn(p, "nav-search", &ic::MAGNIFYING_GLASS, t!("command.session.search"), false);
    let automations = action_btn(p, "nav-automations", &crate::automations::CLOCK, t!("automations.title"), auto_active);
    let actions = col()
        .key("nav-sessions-actions")
        .w_full()
        .gap(3.0)
        .child(new_btn.on_press(|s: &mut App, tx: &mut Tx| s.new_session(tx)))
        .child(home.on_press(|s: &mut App, tx: &mut Tx| {
            s.toggle_home(tx);
        }))
        .child(search.on_press(App::open_session_search))
        .child(automations.on_press(|s: &mut App, tx: &mut Tx| crate::automations::toggle(s, tx)));

    let shelf_idx = settings.running_tray().then_some(list_view.shelf_idx).flatten();
    let (lines, version) = if settings.running_tray() {
        (&list_view.lines_shelf.0, list_view.lines_shelf.1)
    } else {
        (&list_view.lines_inline.0, list_view.lines_inline.1)
    };

    let body = if list_view.empty && s.live() && crate::launch::waiting(s) {
        let loading = row().key("nav-loading").w_full().padding(8.0).justify_center().child(rune_kit::Loader::new().build(&crate::palette::kit(p)));
        col().key("nav-sessions-body").w_full().pb(8.0).child(loading)
    } else if list_view.empty {
        let empty = col().key("nav-empty").w_full().py(28.0).px(12.0).gap(4.0).center();
        let empty = empty
            .child(text(t!("navigation.empty.title")).font(UI_MED).color(p.muted))
            .child(text(t!("navigation.empty.description")).font(UI_SMALL).color(p.faint));
        col().key("nav-sessions-body").w_full().gap(10.0).pb(8.0).child(empty)
    } else if lines.is_empty() {
        col().key("nav-sessions-body").w_full().pb(8.0)
    } else {
        let n = lines.len();
        let (keys_view, keys_lines) = (Rc::clone(&list_view), Rc::clone(lines));
        let (built_input, built_view, built_lines) = (Rc::clone(&input), Rc::clone(&list_view), Rc::clone(lines));
        // List options sit on the list's first automatic heading; pinned sessions and a person's
        // own sections above it have none.
        let options_hdr =
            lines.iter().position(|l| matches!(l, NavLine::Header { sec } if list_view.sections[*sec as usize].kind != SectionKind::User));
        let built_actions: Rc<[RowAction]> = settings.row_actions.as_slice().into();
        let pal = *p;
        let mut list = col()
            .key("nav-sessions-body")
            .w_full()
            .pb(8.0)
            .growth(GrowthSpec::default())
            .virtual_rows_key_with(
                n,
                COMPACT_EST,
                move |_: &App, i, emit| keys_view.emit_line_vkey(keys_lines[i], emit),
                move |s: &App, i| {
                    let line = built_lines[i];
                    let above = space_above(&built_lines, i);
                    let child = match line {
                        NavLine::Header { sec } => {
                            let section = &built_view.sections[sec as usize];
                            match &section.heading {
                                Some(SectionHeading::User { id, name }) => user_header(s, &pal, section, id, name),
                                _ => render_section_header(s, &pal, section, options_hdr == Some(i)),
                            }
                            .transition(rune::Transition::opacity())
                        }
                        NavLine::Row { sec, row, pos, size } => {
                            let section = &built_view.sections[sec as usize];
                            let row_idx = row as usize;
                            let next_depth = section.rows.get(row_idx + 1).and_then(|r| match r {
                                super::view_model::Row::Session(sr) => Some(sr.depth),
                                super::view_model::Row::Draft(_) => None,
                            });
                            let under_project = matches!(section.heading, Some(SectionHeading::Project { .. }));
                            let under_server = matches!(section.heading, Some(SectionHeading::Server { .. }));
                            let (row, pos, size) = (&section.rows[row_idx], pos as usize, size as usize);
                            render_row(s, &pal, row, next_depth, pos, size, shown, &built_input.servers, under_project, under_server, &built_actions, !built_view.relocated.contains(row.uid()))
                        }
                    };
                    let wrap = el().w_full().pt(above).child(child).focus_return("nav-sessions-panes");
                    if matches!(line, NavLine::Row { .. }) { super::row::slot(wrap) } else { wrap }
                },
            )
            .virtual_rows_version(version)
            .virtual_overscan(0.5, 0.25);
        if shown != Shown::default() {
            let (est_view, est_lines) = (Rc::clone(&list_view), Rc::clone(lines));
            list = list
                .virtual_row_estimates(move |_: &App, i| -> Option<f32> {
                    let NavLine::Row { sec, row, .. } = est_lines[i] else { return None };
                    let section = &est_view.sections[sec as usize];
                    let Row::Session(_) = section.rows[row as usize] else { return None };
                    let under_project = matches!(section.heading, Some(SectionHeading::Project { .. }));
                    let under_server = matches!(section.heading, Some(SectionHeading::Server { .. }));
                    Some(Design::of(shown, under_project, under_server).height() + ROW_GAP)
                })
                .virtual_row_estimates_version((version, shown));
        }
        list
    };

    // The clip reaches into the sidebar's start padding, as side tabs' sections' does.
    let viewport = crate::view::sidebar::rows::bind_top_anchor(
        s,
        col().grow(1.0).shrink().min_h(0.0).ml(-GUTTER),
        |a| a.nav_sessions,
        |a| &mut a.nav_sessions,
    );
    let scroller = opencode_ui::scroller::scroller(SCROLL_KEY).hidden(viewport, col().key(GUTTER_KEY).w_full().pl(GUTTER).child(body));

    let shelf = shelf_idx.map(|idx| {
        let sec = &list_view.sections[idx];
        let mut tray = col()
            .key("nav-running-shelf")
            // The aside's whole width, which reaches GAP_ROOM past the sidebar before its clip; a
            // full-width column would only shift left with the start margin.
            .w(crate::view::sidebar::effective_w(s) + GAP_ROOM)
            .shrink()
            .min_h(0.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], p.border)
            // Bleed past the sidebar's insets so the border and hover span its full width.
            .ml(-INSET_START)
            .mb(-10.0)
            .pb(10.0)
            .child(render_section_header(s, p, sec, false));
        if !sec.rows.is_empty() {
            let rows = render_section_rows(s, p, sec, shown, &input.servers, &settings.row_actions, &list_view.relocated);
            tray = tray.child(opencode_ui::scroller::scroller(SHELF_SCROLL_KEY).hidden(
                col().w_full().shrink().min_h(0.0).pl(INSET_START).pr(INSET_END + GAP_ROOM),
                rows,
            ));
        }
        tray
    });

    let panes = col()
        .key("nav-sessions-panes")
        .role("list")
        .label_static(t!("navigation.section.recent"))
        .focus_group()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .on_key(handle_panes_key)
        .child(scroller)
        .children(shelf);

    // Pinned sessions sit above the list, apart from the scrolling list and without a title. The
    // block is a growth stack that stays mounted, so the first pin opens it and the last one closes
    // it on the rows' springs while the list slides.
    let pinned_rows = list_view.pinned_idx.map(|idx| {
        let rows = render_section_rows(s, p, &list_view.sections[idx], shown, &input.servers, &settings.row_actions, &list_view.relocated);
        // The list's 12 pt section gap below, as between any two sections.
        super::row::slot(col().key("nav-pinned-rows").w_full().pb(12.0).child(rows))
    });
    let pinned = col().key("nav-pinned").w_full().growth(GrowthSpec::default()).children(pinned_rows);

    col()
        .key("nav-sessions-root")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(actions)
        // The same 10 pt below the actions whether pins or the first heading come next.
        .child(el().key("nav-actions-gap").h(10.0))
        .child(pinned)
        .child(panes)
}

/// A person's own section's header: side tabs' header, folded by this list.
fn user_header(s: &App, p: &Pal, sec: &Section, id: &str, name: &str) -> El {
    use rune_kit::shell::TabItemStatus;
    let status = sec.hidden_mark.map(|m| match m {
        HiddenMark::Attention => TabItemStatus::Attention,
        HiddenMark::Unread => TabItemStatus::Unread,
        HiddenMark::Working => TabItemStatus::Busy,
    });
    let count = sec.hidden_sessions.len() + sec.rows.len();
    crate::view::sidebar::sections::recent_header(s, p, format!("nav-sec-hdr-{}", sec.id), id, name, sec.collapsed, count, status)
}

fn action_btn(p: &Pal, key: &'static str, glyph: &'static rune::Icon, label: &'static str, pressed: bool) -> El {
    let ink = if pressed { p.text } else { p.faint };
    row()
        .key(key)
        .role("button")
        .label(label)
        .h(28.0)
        .w_full()
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover_group_focus()
        .fill(if pressed { p.pressed } else { Color::TRANSPARENT })
        .hover(if pressed { Color::TRANSPARENT } else { p.hover })
        .press(if pressed { Color::TRANSPARENT } else { p.pressed })
        .hover_motion(INSTANT, INSTANT)
        .child(icon(glyph, 16.0).color(ink).group_color(p.text))
        .child(section_head::fade(text(label).font(UI).color(ink).group_color(p.text), UI))
}
