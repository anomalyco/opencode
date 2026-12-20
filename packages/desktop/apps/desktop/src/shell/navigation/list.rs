//! New navigation Sessions mode sidebar view
//! (`packages/app/src/shell/navigation/{sidebar,list}.tsx`, `opencode#67793`),
//! virtualized natively inside `nav-sessions-scroll` via Rune's `El::virtual_rows`.

pub(crate) mod group_drag;
mod section;

use std::rc::Rc;
use std::time::Duration;

use opencode_feature_settings::new_navigation::RowAction;
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{Color, El, Key, KeyEvent, Mods, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::row::{ROW_GAP, Shown, render_row, render_section_rows};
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
        let loading = row().key("nav-loading").w_full().padding(8.0).justify_center().child(rune_kit::Loader::new().build(&crate::palette::kit(p)));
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
        // Past side tabs' threshold, only rows near the viewport are built; the rest are spacers
        // of their estimated height. The selected row always is, so focus and reveal find it.
        let row_count = lines.iter().filter(|l| matches!(l, NavLine::Row { .. })).count();
        let band = (row_count > rune_kit::shell::BAND_PAST)
            .then(|| crate::view::sidebar::sections::scroll_band(SCROLL_KEY, "nav-sessions-body"));
        // Pins are side tabs' pinned area, the same in both sorts. Pass only the first 9
        // non-closing UIDs (and only while shortcut hints are shown) so we never clone the full
        // session list via `App::nav_order`.
        let pinned = if crate::view::sidebar::pinned_area::has_visible_items(s) {
            let mut shortcuts = [""; crate::view::sidebar::pinned_area::SHORTCUT_LIMIT];
            let len = if crate::tab_hints::shown(s) {
                crate::view::sidebar::pinned_area::take_shortcut_uids(s, &list_view.order, &mut shortcuts)
            } else {
                0
            };
            crate::view::sidebar::pinned_area::vertical_with_nav(s, p, false, &shortcuts[..len])
        } else {
            None
        };
        let mut y = if band.is_some() && pinned.is_some() {
            rune::memo::layout_with("pinned-area", |r| r[3].max(0.0).round() as i32).unwrap_or(0) as f32
        } else {
            0.0_f32
        } + crate::view::sidebar::section_head::H + crate::view::sidebar::section_head::LIST_HEADER_GAP;
        // The list's Sessions header holds List options, below the pins, as side tabs' does.
        let mut first_block = true;
        let groups_drag = s.kernel.slots.get(&group_drag::GROUP_DRAG);
        let mut blocks = col()
            .key("nav-sessions-body")
            .w_full()
            .pb(8.0)
            .motion(crate::view::sidebar::row_motion::GLIDE)
            .children(pinned)
            .child(crate::view::sidebar::section_head::list_header(s, p));
        let mut i = 0;
        while i < lines.len() {
            let sec_idx = lines[i].sec();
            let section = &list_view.sections[sec_idx as usize];
            if section.kind == SectionKind::Pinned {
                while i < lines.len() && lines[i].sec() == sec_idx {
                    i += 1;
                }
                continue;
            }
            let above = if first_block { 0.0 } else { section_head::GROUP_GAP };
            first_block = false;
            y += above;
            let mut header = None;
            let mut rows = Vec::new();
            let mut gap_run: Option<(usize, f32)> = None;
            let mut first_row = true;
            while i < lines.len() && lines[i].sec() == sec_idx {
                match lines[i] {
                    NavLine::Header { .. } => {
                        let el = match &section.heading {
                            Some(SectionHeading::User { id, name }) => user_header(s, p, section, id, name),
                            _ => render_section_header(s, p, section),
                        };
                        header = Some(el.focus_return("nav-sessions-panes"));
                        y += crate::view::sidebar::section_head::H;
                    }
                    NavLine::Row { row, pos, size, .. } => {
                        let row_idx = row as usize;
                        let next_depth = section.rows.get(row_idx + 1).and_then(|r| match r {
                            super::view_model::Row::Session(sr) => Some(sr.depth),
                            super::view_model::Row::Draft(_) => None,
                        });
                        let under_project = matches!(section.heading, Some(SectionHeading::Project { .. }));
                        let under_server = matches!(section.heading, Some(SectionHeading::Server { .. }));
                        let r = &section.rows[row_idx];
                        let gap = if first_row {
                            if header.is_none() { 0.0 } else if under_project { section_head::GROUP_BODY_GAP } else { ROW_GAP }
                        } else {
                            ROW_GAP
                        };
                        first_row = false;
                        let h = match r {
                            super::view_model::Row::Session(_) => super::row::Design::of(shown, under_project, under_server).height(),
                            super::view_model::Row::Draft(_) => 28.0,
                        };
                        let selected = input.selected.as_deref() == Some(r.selection_key());
                        let row_y = y;
                        y += gap + h;
                        if !selected && band.is_some_and(|(lo, hi)| row_y + gap + h <= lo || row_y >= hi) {
                            let (from, run) = gap_run.unwrap_or((row_idx, 0.0));
                            gap_run = Some((from, run + gap + h));
                            i += 1;
                            continue;
                        }
                        if let Some((from, run)) = gap_run.take() {
                            rows.push(crate::view::sidebar::sections::band_spacer(format!("nav-gap-{}-{from}", section.id), run));
                        }
                        let row_el = render_row(s, p, r, selected, next_depth, pos as usize, size as usize, shown, &input.servers, under_project, under_server, actions);
                        let slot = el().key(r.vkey(&section.id)).w_full().child(row_el).focus_return("nav-sessions-panes");
                        rows.push(crate::view::sidebar::sections::row_slot(s, slot).mt(gap));
                    }
                }
                i += 1;
            }
            if let Some((from, run)) = gap_run.take() {
                rows.push(crate::view::sidebar::sections::band_spacer(format!("nav-gap-{}-{from}", section.id), run));
            }
            let rows = (!rows.is_empty()).then_some(rows);
            let block = crate::view::sidebar::sections::section_block(s, &section.id, above, header, rows, false, 0.0);
            blocks = blocks.child(match section.heading {
                Some(SectionHeading::Project { .. }) => group_drag::block(block, &section.id, groups_drag),
                _ => block,
            });
        }
        blocks
    };

    // The clip reaches into the sidebar's start padding, as side tabs' sections' does. No scroll
    // anchoring, as side tabs have none: holding the top row in place scrolled at once under a
    // row leaving above it, cancelling its glide.
    let viewport = col().grow(1.0).shrink().min_h(0.0).ml(-GUTTER);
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
            .child(render_section_header(s, p, sec));
        if !sec.rows.is_empty() {
            let rows = render_section_rows(s, p, sec, input.selected.as_deref(), shown, &input.servers, &settings.row_actions);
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
        .child(el().key("nav-actions-gap").w_full().h(section_head::NAV_GAP))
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
        .hover_motion(INSTANT, INSTANT)
        .child(icon(glyph, 16.0).color(ink).group_color(p.text))
        .child(section_head::fade(text(label).font(UI).color(ink).group_color(p.text), UI))
}
