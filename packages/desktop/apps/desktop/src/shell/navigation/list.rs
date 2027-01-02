//! New navigation Sessions mode sidebar view
//! (`packages/app/src/shell/navigation/{sidebar,list}.tsx`, `opencode#67793`),
//! virtualized natively inside `nav-sessions-scroll` via Rune's `El::virtual_rows`.

pub(crate) mod group_drag;
mod more;
mod section;

use std::rc::Rc;
use std::time::Duration;

use opencode_feature_settings::new_navigation::RowAction;
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{Color, El, Key, KeyEvent, Mods, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::row::{Design, LINE_GAP, ROW_GAP, Shown, TWO_LINE_H, render_row, render_section_rows};
use super::view_model::{HiddenMark, ListView, NavLine, Row, Section, SectionHeading, SectionKind};
use super::DeferredFocus;
use crate::view::{UI, UI_MED, UI_SMALL};
use crate::view::sidebar::{GAP_ROOM, INSET_END, INSET_START, section_head};
use crate::{App, Route};
use section::render_section_header;

pub const SCROLL_KEY: &str = "nav-sessions-scroll";
const SHELF_SCROLL_KEY: &str = "nav-running-shelf-scroll";
const GUTTER_KEY: &str = "nav-sessions-gutter";

/// How far the list's clip reaches into the sidebar's start padding (side tabs' sections reach as far).
const GUTTER: f32 = 8.0;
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


/// Opening a session that isn't loaded reads it here, which can move its row (out of Unread):
/// the move rides the list's springs as a click's would.
pub fn poll_pages(s: &mut App, tx: &mut Tx) -> bool {
    animate_moves(s, tx, |s, tx| s.poll_pages(tx))
}

pub fn poll_jobs(s: &mut App, tx: &mut Tx) -> bool {
    animate_moves(s, tx, |s, tx| s.poll_jobs(tx))
}

pub fn poll_background(s: &mut App, tx: &mut Tx) -> bool {
    animate_moves(s, tx, crate::servers::runtime::poll_background)
}

/// Opening an unread session reads it here, a frame after the click: its row leaves Unread on
/// the list's springs, except while a held key steps through the list (`OpenMode::RapidRepeat`),
/// where rows fading out from under each step would only lag the keyboard.
pub fn poll_viewed(s: &mut App, tx: &mut Tx) -> bool {
    if crate::session::meta::open::repeating(s) {
        return crate::session_viewed::poll(s, tx);
    }
    animate_moves(s, tx, crate::session_viewed::poll)
}

/// Last of the shell's reactions, once a frame, after every update: when the list's rows moved since the last frame and the page
/// didn't switch, the move rides the list's springs, whatever moved them (a manual unread mark
/// cleared on open, a session loading). A page switch lands at once, its moves with it.
pub fn settle_moves(s: &mut App, tx: &mut Tx) -> bool {
    // Drop the previous snapshot while another surface is active or the sidebar is hidden so
    // off-screen moves never trigger a stale animation when re-opening (and don't retain the old
    // `ListView` in memory).
    if s.nav_surface() != crate::tabs::actions::NavSurface::Sessions
        || !(*s.sidebar_open || s.peek_state().shown())
    {
        super::state(s).settled.replace(None);
        return false;
    }
    let (_, now) = super::cached_view(s);
    let route = &*s.route;
    let animate = {
        let mut settled = super::state(s).settled.borrow_mut();
        match settled.as_mut() {
            Some((before, was)) => {
                let same_route = *was == *route;
                let changed = !Rc::ptr_eq(before, &now);
                let did_move = same_route && changed && moved(before, &now);
                if changed {
                    *before = now;
                }
                if !same_route {
                    *was = route.clone();
                }
                did_move
            }
            None => {
                *settled = Some((now, route.clone()));
                false
            }
        }
    };
    if animate {
        tx.animated();
    }
    false
}

fn moved(a: &ListView, b: &ListView) -> bool {
    a.lines_inline.1 != b.lines_inline.1
        || a.lines_shelf.1 != b.lines_shelf.1
        || a.sections.len() != b.sections.len()
        || (!Rc::ptr_eq(&a.order, &b.order) && a.order != b.order)
        || a.sections.iter().zip(&b.sections).any(|(x, y)| {
            !Rc::ptr_eq(x, y) && (x.id != y.id || x.rows.len() != y.rows.len() || x.collapsed != y.collapsed)
        })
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
    for sec in view.sections.iter().filter(|sec| sec.kind != SectionKind::Pinned && !(running_at_bottom && sec.kind == SectionKind::Working)) {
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
    if let Some(more) = &sec.more { push(&|| more.key.to_string(), more.key.to_string(), false); }
}

fn handle_panes_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.mods != Mods::default()
        || !matches!(ev.key, Key::Home | Key::End | Key::Up | Key::Down)
        || s.kernel.slots.get(&crate::session_menu::MENUS).renaming().is_some()
    {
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
    // First 9 non-closing UIDs, only while shortcut hints are shown, shared by pinned rows and
    // the list's own rows so both number against the same `nav_order`.
    let mut shortcut_uids = [""; crate::view::sidebar::pinned_area::SHORTCUT_LIMIT];
    let shortcut_len = if crate::tab_hints::shown(s) {
        crate::view::sidebar::pinned_area::take_shortcut_uids(s, &list_view.order, &mut shortcut_uids)
    } else {
        0
    };
    let shortcuts = &shortcut_uids[..shortcut_len];

    // Read `auto_active` untracked (covered by `sidebar::region_inputs` and `NavCacheStamp.route`);
    // `s.home_shown()` retains the single tracked `s.route` read outside `rune::memo` so
    // `sidebar-list` stays subscribed to `Route::Session` selection changes.
    let auto_active = *rune::Tracked::untracked(&s.route) == Route::Automations && !s.settings_open();
    let home_active = s.home_shown();
    let search_label = s.search_label();
    let actions_ver = (
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        opencode_i18n::locale().id(),
        home_active,
        auto_active,
        search_label,
    );
    let actions = rune::memo("nav-sessions-actions", actions_ver, || {
        let new_btn = action_btn(p, "nav-new", &ic::EDIT, t!("command.session.new"), false);
        let home = action_btn(p, "nav-home", &crate::view::sidebar::pinned_area::SESSIONS_STACK, t!("home.title"), home_active);
        let search = action_btn(p, "nav-search", &ic::MAGNIFYING_GLASS, search_label, false);
        let automations = action_btn(p, "nav-automations", &crate::automations::CLOCK, t!("automations.title"), auto_active);
        col()
            .w_full()
            .gap(3.0)
            .child(new_btn.on_press(|s: &mut App, tx: &mut Tx| s.new_session(tx)))
            .child(home.on_press(|s: &mut App, tx: &mut Tx| {
                s.toggle_home(tx);
            }))
            .child(search.on_press(App::open_session_search))
            .child(automations.on_press(|s: &mut App, tx: &mut Tx| crate::automations::toggle(s, tx)))
    });

    let shelf_idx = settings.running_tray().then_some(list_view.shelf_idx).flatten();
    let lines = if settings.running_tray() { &list_view.lines_shelf.0 } else { &list_view.lines_inline.0 };

    let body = if list_view.empty && s.live() && crate::launch::waiting(s) {
        let loading = row().key("nav-loading").w_full().padding(8.0).justify_center().child(opencode_ui::widgets::loader().build(&crate::palette::kit(p)));
        col().key("nav-sessions-body").w_full().pb(8.0).child(loading)
    } else if list_view.empty {
        let empty = col().key("nav-empty").w_full().py(28.0).px(12.0).gap(4.0).center();
        let empty = empty
            .child(text(t!("navigation.empty.title")).font(UI_MED).color(p.muted))
            .child(text(t!("navigation.empty.description")).font(UI_SMALL).color(p.faint));
        col().key("nav-sessions-body").w_full().gap(10.0).pb(8.0).child(crate::view::sidebar::section_head::list_header(s, p)).child(empty)
    } else if lines.is_empty() {
        col().key("nav-sessions-body").w_full().pb(8.0).child(crate::view::sidebar::section_head::list_header(s, p))
    } else {
        // Drawn as side tabs' sections are: each section one block, its header over its rows'
        // group, so a fold wipes the group shut as one and the blocks below glide up.
        let actions: &[RowAction] = settings.row_actions.as_slice();
        // Past side tabs' threshold, only sections and rows near the viewport are built; the rest
        // are spacers of their estimated height. First/last sections plus any selected, active-menu,
        // renaming, dragged, or deferred-focus entry stay mounted.
        let band = (lines.len() > rune_kit::shell::BAND_PAST)
            .then(|| crate::view::sidebar::sections::scroll_band(SCROLL_KEY, "nav-sessions-body"));
        group_drag::set_banded(s, band.is_some());
        // Pins are side tabs' pinned area, the same in both sorts.
        let pinned = if crate::view::sidebar::pinned_area::has_visible_items(s) {
            crate::view::sidebar::pinned_area::vertical_with_nav(s, p, false, shortcuts)
        } else {
            None
        };
        // In Group by Project, show a `Projects` section header above the project groups.
        let first_proj_hdr = lines.iter().position(|l| {
            matches!(l, NavLine::Header { sec } if matches!(list_view.sections[*sec as usize].heading, Some(SectionHeading::Project { .. })))
        });
        // List options live on the first automatic section header (`Projects` when Group by
        // Project leads, otherwise the first non-Pinned, non-User section header); fall back to
        // `list_header` if none.
        let options_hdr = lines.iter().position(|l| {
            matches!(l, NavLine::Header { sec } if !matches!(list_view.sections[*sec as usize].kind, SectionKind::Pinned | SectionKind::User))
        });
        let projects_hdr_options = first_proj_hdr.is_some() && options_hdr == first_proj_hdr;
        let projects_collapsed = super::state(s).collapsed.contains("projects");
        let fallback_header = options_hdr.is_none().then(|| section_head::list_header(s, p));
        let mut y = if band.is_some() && pinned.is_some() {
            rune::memo::layout_with("pinned-area", |r| r[3].max(0.0).round() as i32).unwrap_or(0) as f32
        } else {
            0.0_f32
        } + if fallback_header.is_some() {
            section_head::H + section_head::LIST_HEADER_GAP
        } else {
            0.0
        };
        let mut first_block = true;
        let groups_drag = s.kernel.slots.get(&group_drag::GROUP_DRAG);
        let selected_key = input.selected.as_deref();
        let editing_section = band.and_then(|_| crate::tabs::sections::state(s).naming.editing().map(|(id, _)| id));
        let menus = band.map(|_| s.kernel.slots.get(&crate::session_menu::MENUS));
        let menu_on = menus.and_then(|m| m.on.as_ref());
        let renaming = menus.and_then(|m| m.renaming());
        let deferred_focus = band.and_then(|_| match &*super::state(s).deferred_focus.borrow() {
            DeferredFocus::Row(k) => Some(k.clone()),
            DeferredFocus::Idle => None,
        });
        let last_block_line = band.and_then(|_| {
            lines.iter().rposition(|l| list_view.sections[l.sec() as usize].kind != SectionKind::Pinned)
        });
        let keep_row = |r: &Row, selected: bool| -> bool {
            let matches_target = |t: &crate::session_menu::Target| match r {
                Row::Session(sr) => sr.session.id.as_str() == t.id.as_str() && sr.session.server == t.server,
                Row::Draft(_) => false,
            };
            selected
                || menu_on.is_some_and(matches_target)
                || renaming.as_ref().is_some_and(matches_target)
                || deferred_focus.as_deref().is_some_and(|k| row_matches_deferred(r, k))
        };
        let flush_blocks = |blocks: El, run: &mut Option<(u32, f32)>| -> El {
            match run.take() {
                Some((from, h)) if h > 0.0 => blocks.child(crate::view::sidebar::sections::band_spacer(format!("nav-sec-gap-{from}"), h)),
                _ => blocks,
            }
        };
        let mut blocks = col()
            .key("nav-sessions-body")
            .w_full()
            .pb(8.0)
            .motion(crate::view::sidebar::row_motion::GLIDE)
            .children(pinned)
            .children(fallback_header);
        let mut block_gap_run: Option<(u32, f32)> = None;
        let mut i = 0;
        while i < lines.len() {
            let sec_idx = lines[i].sec();
            let section = &list_view.sections[sec_idx as usize];
            let sec_end = section_end(lines, i, sec_idx);
            if section.kind == SectionKind::Pinned {
                i = sec_end;
                continue;
            }
            let after_projects_hdr = first_proj_hdr == Some(i);
            if after_projects_hdr {
                blocks = flush_blocks(blocks, &mut block_gap_run);
                let above_proj = if first_block { 0.0 } else { section_head::GROUP_GAP };
                first_block = false;
                y += above_proj + section_head::H;
                let proj_sessions: usize = list_view
                    .sections
                    .iter()
                    .filter(|sec| matches!(sec.heading, Some(SectionHeading::Project { .. })))
                    .map(|sec| sec.hidden_count + sec.rows.len())
                    .sum();
                let proj_hdr = section_head::motion(
                    row()
                        .key("nav-projects-header")
                        .role("button")
                        .label_static(t!("home.projects"))
                        .expanded(!projects_collapsed)
                        .w_full()
                        .h(section_head::H)
                        .mt(above_proj)
                        .pl(section_head::PAD_START)
                        .gap(section_head::GAP)
                        .center_y()
                        .radius(section_head::RADIUS)
                        .hover(p.hover)
                        .focus_inset(p),
                )
                .on_press(|s: &mut App, _: &mut Tx| {
                    let c = &mut super::state_mut(s).collapsed;
                    if !c.remove("projects") {
                        c.insert("projects".to_owned());
                    }
                })
                .child(section_head::heading(t!("home.projects").to_owned(), section_head::heading_ink(p), Some(p.muted), false))
                .children(section_head::folded_count(s, p, projects_collapsed, proj_sessions))
                .child(el().grow(1.0));
                let (proj_hdr, pad_end) = section_head::end(
                    s,
                    p,
                    proj_hdr,
                    section_head::tail(crate::view::sidebar::sections::head_end_slot(p, None, false)),
                    false,
                    projects_hdr_options,
                    projects_collapsed,
                );
                blocks = blocks.child(proj_hdr.pr(pad_end));
            }
            if projects_collapsed && matches!(section.heading, Some(SectionHeading::Project { .. })) {
                i = sec_end;
                continue;
            }
            let is_first = first_block || after_projects_hdr;
            let above = if after_projects_hdr {
                ROW_GAP
            } else if first_block {
                0.0
            } else {
                section_head::GROUP_GAP
            };
            first_block = false;
            let under_project = matches!(section.heading, Some(SectionHeading::Project { .. }));
            let under_server = section.heading.as_ref().is_some_and(SectionHeading::names_server);
            let design = Design::of(shown, under_project, under_server);
            let header_h = section_header_height(section);
            if let Some((lo, hi)) = band
                && !is_first
                && last_block_line != Some(sec_end - 1)
                && !editing_section.is_some_and(|eid| matches!(&section.heading, Some(SectionHeading::User { id, .. }) if id.as_str() == eid))
                && !deferred_focus.as_deref().is_some_and(|k| k.strip_prefix("nav-sec-hdr-") == Some(section.id.as_str()) || section.more.as_deref().is_some_and(|more| &*more.key == k))
                && !section_dragged(groups_drag, &section.id)
            {
                let sec_top = y + above;
                let mut sec_h = 0.0_f32;
                let mut has_header = false;
                let mut scan_first_row = true;
                let mut keep_section = false;
                for &line in &lines[i..sec_end] {
                    match line {
                        NavLine::Header { .. } => {
                            has_header = true;
                            sec_h += header_h;
                        }
                        NavLine::Row { row, .. } => {
                            let r = &section.rows[row as usize];
                            let gap = row_gap(scan_first_row, has_header, under_project);
                            scan_first_row = false;
                            sec_h += gap + row_height(r, design);
                            if keep_row(r, selected_key == Some(r.selection_key())) {
                                keep_section = true;
                                break;
                            }
                        }
                        NavLine::More { .. } => { let gap = row_gap(scan_first_row, has_header, under_project); scan_first_row = false; sec_h += gap + super::view_model::MORE_H; }
                    }
                    if sec_top < hi && sec_top + sec_h > lo {
                        keep_section = true;
                        break;
                    }
                }
                if !keep_section && (sec_top + sec_h <= lo || sec_top >= hi) {
                    let (from, run) = block_gap_run.unwrap_or((sec_idx, 0.0));
                    block_gap_run = Some((from, run + above + sec_h));
                    y = sec_top + sec_h;
                    i = sec_end;
                    continue;
                }
            }
            blocks = flush_blocks(blocks, &mut block_gap_run);
            y += above;
            let mut header = None;
            let mut rows = Vec::new();
            let mut gap_run: Option<(usize, f32)> = None;
            let mut first_row = true;
            while i < sec_end {
                match lines[i] {
                    NavLine::Header { .. } => {
                        let options = !projects_hdr_options && options_hdr == Some(i);
                        let el = match &section.heading {
                            Some(SectionHeading::User { id, name }) => user_header(s, p, section, id, name),
                            _ => render_section_header(s, p, section, options),
                        };
                        header = Some(el.focus_return("nav-sessions-panes"));
                        y += header_h;
                    }
                    NavLine::Row { row, pos, size, .. } => {
                        let row_idx = row as usize;
                        let next_depth = section.rows.get(row_idx + 1).and_then(|r| match r {
                            Row::Session(sr) => Some(sr.depth),
                            Row::Draft(_) => None,
                        });
                        let r = &section.rows[row_idx];
                        let gap = row_gap(first_row, header.is_some(), under_project);
                        first_row = false;
                        let h = row_height(r, design);
                        let selected = selected_key == Some(r.selection_key());
                        let row_y = y;
                        y += gap + h;
                        if !keep_row(r, selected) && band.is_some_and(|(lo, hi)| row_y + gap + h <= lo || row_y >= hi) {
                            let (from, run) = gap_run.unwrap_or((row_idx, 0.0));
                            gap_run = Some((from, run + gap + h));
                            i += 1;
                            continue;
                        }
                        if let Some((from, run)) = gap_run.take() {
                            rows.push(crate::view::sidebar::sections::band_spacer(format!("nav-gap-{}-{from}", section.id), run));
                        }
                        let row_el = render_row(s, p, r, selected, next_depth, pos as usize, size as usize, shown, &input.servers, under_project, under_server, actions, shortcuts);
                        let slot = el().key(r.vkey(&section.id)).w_full().child(row_el).focus_return("nav-sessions-panes");
                        rows.push(crate::view::sidebar::sections::row_slot(s, slot).mt(gap));
                    }
                    NavLine::More { .. } => {
                        let gap = row_gap(first_row, header.is_some(), under_project);
                        first_row = false;
                        y += gap + super::view_model::MORE_H;
                        if let Some((from, run)) = gap_run.take() {
                            rows.push(crate::view::sidebar::sections::band_spacer(format!("nav-gap-{}-{from}", section.id), run));
                        }
                        rows.push(more::project_more(p, section).mt(gap).focus_return("nav-sessions-panes"));
                    }
                }
                i += 1;
            }
            if let Some((from, run)) = gap_run.take() {
                rows.push(crate::view::sidebar::sections::band_spacer(format!("nav-gap-{}-{from}", section.id), run));
            }
            let rows = (!rows.is_empty()).then_some(rows);
            let rail = matches!(section.heading, Some(SectionHeading::Project { .. } | SectionHeading::Server { .. }))
                .then_some(p.border_muted);
            let block = crate::view::sidebar::sections::section_block(s, &section.id, above, header, rows, false, 0.0, rail);
            blocks = blocks.child(match section.heading {
                Some(SectionHeading::Project { .. }) => group_drag::block(block, &section.id, groups_drag),
                _ => block,
            });
        }
        flush_blocks(blocks, &mut block_gap_run)
    };

    // The clip reaches into the sidebar's start padding, as side tabs' sections' does. No scroll
    // anchoring, as side tabs have none: holding the top row in place scrolled at once under a
    // row leaving above it, cancelling its glide.
    let viewport = group_drag::viewport(s, col().grow(1.0).shrink().min_h(0.0).ml(-GUTTER));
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
            let rows = render_section_rows(s, p, sec, input.selected.as_deref(), shown, &input.servers, &settings.row_actions, shortcuts);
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
        .landmark_entry()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .on_key(handle_panes_key)
        .child(scroller)
        .children(shelf);

    col()
        .key("nav-sessions-root")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(actions)
        .children(crate::view::sidebar::plugin_sections(s, p))
        .child(el().key("nav-actions-gap").w_full().h(section_head::NAV_GAP))
        .child(panes)
}

#[inline]
fn section_end(lines: &[NavLine], start: usize, sec_idx: u32) -> usize {
    let mut end = start + 1;
    while end < lines.len() && lines[end].sec() == sec_idx {
        end += 1;
    }
    end
}

#[inline]
fn section_header_height(section: &Section) -> f32 {
    if matches!(section.heading, Some(SectionHeading::Running)) { 32.0 } else { section_head::H }
}

#[inline]
fn row_gap(first_row: bool, has_header: bool, under_project: bool) -> f32 {
    if first_row && !has_header {
        0.0
    } else if first_row && under_project {
        section_head::GROUP_BODY_GAP
    } else {
        ROW_GAP
    }
}

/// Matches `render_row`'s vertical height: `Design::height()` (or `TWO_LINE_H` /
/// `TWO_LINE_H + LINE_GAP + 16.0` when `sr.hidden_until_reply` adds a 16 pt `SUB_META` line),
/// plus `ROW_GAP + 28.0` for each `sr.more` subagent-toggle button.
#[inline]
fn row_height(r: &Row, design: Design) -> f32 {
    match r {
        Row::Draft(_) => 28.0,
        Row::Session(sr) => {
            let base = if sr.hidden_until_reply {
                if design.two_line() { TWO_LINE_H + LINE_GAP + 16.0 } else { TWO_LINE_H }
            } else {
                design.height()
            };
            base + sr.more.len() as f32 * (ROW_GAP + 28.0)
        }
    }
}

/// List-local `(section_id, [top, height])` spans for every project group in rendered order,
/// including band-culled sections. Called by `group_drag` only when lifting a drag so culled
/// groups stay in the saved order and previously visited offscreen rects cannot go stale.
fn project_group_spans(s: &App) -> Vec<(String, [f32; 2])> {
    let (input, list_view) = super::cached_view(s);
    let settings = &s.settings.new_navigation;
    let shown = Shown::of(settings, input.servers.len());
    let lines = if settings.running_tray() { &list_view.lines_shelf.0 } else { &list_view.lines_inline.0 };
    let mut out = Vec::new();
    let mut y = 0.0_f32;
    let mut first_block = true;
    let mut i = 0;
    while i < lines.len() {
        let sec_idx = lines[i].sec();
        let section = &list_view.sections[sec_idx as usize];
        let sec_end = section_end(lines, i, sec_idx);
        if section.kind == SectionKind::Pinned {
            i = sec_end;
            continue;
        }
        let above = if first_block { 0.0 } else { section_head::GROUP_GAP };
        first_block = false;
        let under_project = matches!(section.heading, Some(SectionHeading::Project { .. }));
        let under_server = section.heading.as_ref().is_some_and(SectionHeading::names_server);
        let design = Design::of(shown, under_project, under_server);
        let header_h = section_header_height(section);
        let sec_top = y + above;
        let mut sec_h = 0.0_f32;
        let mut has_header = false;
        let mut first_row = true;
        for &line in &lines[i..sec_end] {
            match line {
                NavLine::Header { .. } => {
                    has_header = true;
                    sec_h += header_h;
                }
                NavLine::Row { row, .. } => {
                    sec_h += row_gap(first_row, has_header, under_project) + row_height(&section.rows[row as usize], design);
                    first_row = false;
                }
                NavLine::More { .. } => {
                    sec_h += row_gap(first_row, has_header, under_project) + super::view_model::MORE_H;
                    first_row = false;
                }
            }
        }
        if under_project {
            out.push((section.id.clone(), [sec_top, sec_h]));
        }
        y = sec_top + sec_h;
        i = sec_end;
    }
    out
}

fn section_dragged(drag: &group_drag::GroupDrag, section_id: &str) -> bool {
    match drag {
        group_drag::GroupDrag::Idle => false,
        group_drag::GroupDrag::Pressed { id, .. } | group_drag::GroupDrag::Dropped { id } => id.as_str() == section_id,
        group_drag::GroupDrag::Lifted { id, .. } => id.as_str() == section_id || drag.offset(section_id) != 0.0,
    }
}

fn row_matches_deferred(r: &Row, key: &str) -> bool {
    match r {
        Row::Session(sr) => {
            key.strip_prefix("nav-row-") == Some(sr.uid())
                || (key.starts_with("nav-sub-more-") && sr.more.iter().any(|m| m.element_key() == key))
        }
        Row::Draft(d) => key.strip_prefix("nav-draft-") == Some(d.draft.id.as_ref()),
    }
}

/// A person's own section's header: side tabs' header, folded by this list.
fn user_header(s: &App, p: &Pal, sec: &Section, id: &str, name: &str) -> El {
    use rune_kit::shell::TabItemStatus;
    let status = sec.hidden_mark.map(|m| match m {
        HiddenMark::Attention => TabItemStatus::Attention,
        HiddenMark::Unread => TabItemStatus::Unread,
        HiddenMark::Working => TabItemStatus::Busy,
    });
    let count = sec.hidden_count + sec.rows.len();
    opencode_ui::virtual_key::with_prefixed_key("nav-sec-hdr-", &sec.id, |key| {
        crate::view::sidebar::sections::recent_header(s, p, key, id, name, sec.collapsed, count, status)
    })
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
        .child(icon(glyph, 16.0).color(ink).group_color(p.text))
        .child(section_head::fade(text(label).font(UI).color(ink).group_color(p.text), UI))
}
