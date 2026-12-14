//! New navigation Sessions mode sidebar view
//! (`packages/app/src/shell/navigation/{sidebar,list}.tsx`, `opencode#67793`),
//! virtualized natively inside `nav-sessions-scroll` via Rune's `El::virtual_rows`.

mod section;

use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use opencode_feature_settings::new_navigation::RowAction;
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{Color, El, Key, KeyEvent, Mods, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::groups;
use super::row::{ROW_GAP, render_row, render_section_rows};
use super::view_model::{ListView, Row, Section, SectionHeading, SectionKind};
use super::{DeferredFocus, customize};
use crate::view::{INSTANT, UI, UI_MED, UI_SMALL};
use crate::{App, Route};
use section::{render_more_row, render_section_header};

pub const SCROLL_KEY: &str = "nav-sessions-scroll";
const SHELF_SCROLL_KEY: &str = "nav-running-shelf-scroll";

const SECTION_HEAD: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);
const COMPACT_EST: f32 = 30.0;
const DETAILED_EST: f32 = 46.0;

#[derive(Clone, Copy)]
enum NavLine {
    Header { sec: u32 },
    Row { sec: u32, row: u32, pos: u32, size: u32 },
    More { sec: u32 },
}

impl NavLine {
    fn sec(self) -> u32 {
        match self {
            Self::Header { sec } | Self::Row { sec, .. } | Self::More { sec } => sec,
        }
    }
}

fn line_vkey(view: &ListView, line: NavLine) -> &str {
    match line {
        NavLine::Header { sec } => &view.sections[sec as usize].vhdr_key,
        NavLine::Row { sec, row, .. } => view.sections[sec as usize].rows[row as usize].vkey(),
        NavLine::More { sec } => &view.sections[sec as usize].vmore_key,
    }
}

fn space_above(view: &ListView, lines: &[NavLine], i: usize) -> f32 {
    let Some(prev) = i.checked_sub(1).map(|j| lines[j]) else { return 0.0 };
    if prev.sec() == lines[i].sec() {
        return ROW_GAP;
    }
    // Groups folded down to their headings sit 6 pt apart (half the 12 pt section gap;
    // `navigation.css` `[data-kind="group"][data-collapsed] + [data-kind="group"]`, `opencode#68927`).
    let prev_sec = &view.sections[prev.sec() as usize];
    let cur_sec = &view.sections[lines[i].sec() as usize];
    if prev_sec.kind == SectionKind::Group && prev_sec.collapsed && prev_sec.rows.is_empty() && cur_sec.kind == SectionKind::Group {
        6.0
    } else {
        12.0
    }
}

fn lines_version(view: &ListView, lines: &[NavLine]) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    lines.len().hash(&mut h);
    for &line in lines {
        match line {
            NavLine::Header { sec } => {
                0u8.hash(&mut h);
                view.sections[sec as usize].collapsed.hash(&mut h);
            }
            NavLine::Row { sec, row, .. } => {
                1u8.hash(&mut h);
                if let Row::Session(sr) = &view.sections[sec as usize].rows[row as usize] {
                    sr.subagents.hash(&mut h);
                    sr.more.len().hash(&mut h);
                    for m in &sr.more {
                        m.expanded.hash(&mut h);
                        m.count.hash(&mut h);
                        m.depth.hash(&mut h);
                    }
                }
            }
            NavLine::More { .. } => 2u8.hash(&mut h),
        }
        line_vkey(view, line).hash(&mut h);
    }
    h.finish()
}

/// Visible row UIDs in exact rendered top-to-bottom order (for `App::nav_order`).
pub fn visible_uids(s: &App) -> Vec<String> {
    super::cached_view(s).1.order.clone()
}

/// Scrolls `nav-sessions-scroll` to reveal newly created/activated draft `draft_id` when New
/// navigation's Sessions list is active.
pub fn reveal_draft(s: &App, draft_id: &str, tx: &mut Tx) {
    if s.nav_surface() == crate::tabs::actions::NavSurface::NewNavSessions {
        tx.scroll_into_view_in(SCROLL_KEY, format!("nav-vdraft-{draft_id}"));
    }
}

/// Scrolls `nav-sessions-scroll` (or the Running shelf) to reveal `group_id`'s heading and session
/// `key` when New navigation's Sessions list is active, expanding the group (and widening its
/// `Show` window if needed) so the group name and newly grouped session are immediately visible.
pub fn reveal_in_group(s: &mut App, key: &str, group_id: &str, tx: &mut Tx) {
    if s.nav_surface() != crate::tabs::actions::NavSurface::NewNavSessions {
        return;
    }
    let sec_id = format!("group:{group_id}");
    super::state_mut(s).collapsed.remove(&sec_id);
    if scroll_to_key(s, key, &sec_id, tx) {
        return;
    }
    // If the newly grouped session sits outside the group's current Show window, widen Show more
    // steps until it appears so adding an older session to a group doesn't immediately hide it
    // (even when the group was initially filtered out as inactive under the time window).
    if super::view_model::show_window_days(&s.settings.new_navigation).is_some() {
        let prev = super::state(s).expanded.get(&sec_id).copied();
        for _ in 0..4 {
            *super::state_mut(s).expanded.entry(sec_id.clone()).or_insert(0) += 1;
            if scroll_to_key(s, key, &sec_id, tx) {
                return;
            }
        }
        let expanded = &mut super::state_mut(s).expanded;
        match prev {
            Some(n) => _ = expanded.insert(sec_id.clone(), n),
            None => _ = expanded.remove(&sec_id),
        }
    }
    if super::cached_view(s).1.sections.iter().any(|sec| sec.id == sec_id) {
        tx.scroll_into_view_in(SCROLL_KEY, format!("nav-vhdr-{sec_id}"));
    }
}

fn scroll_to_key(s: &App, key: &str, group_sec_id: &str, tx: &mut Tx) -> bool {
    let (_, list_view) = super::cached_view(s);
    let running_at_bottom = s.settings.new_navigation.running_at_bottom;
    let group_hdr = list_view
        .sections
        .iter()
        .find(|sec| sec.heading.is_some() && sec.id.as_str() == group_sec_id)
        .map(|sec| sec.vhdr_key.clone());
    for sec in &list_view.sections {
        if let Some(r) = sec.rows.iter().find(|r| match r {
            Row::Session(sr) => &*sr.session.key == key,
            Row::Draft(d) => &*d.draft.key == key,
        }) {
            // Reveal the target group's heading before the row so scrolling brings the group name
            // into view too whenever both fit (including when the session stays on the Running
            // shelf or in Pinned), while still keeping the added row visible.
            if let Some(hdr) = group_hdr {
                tx.scroll_into_view_in(SCROLL_KEY, hdr);
            }
            if sec.kind == SectionKind::Working && running_at_bottom {
                tx.scroll_into_view_in(SHELF_SCROLL_KEY, r.element_key());
            } else {
                if sec.id.as_str() != group_sec_id && sec.heading.is_some() {
                    tx.scroll_into_view_in(SCROLL_KEY, sec.vhdr_key.clone());
                }
                tx.scroll_into_view_in(SCROLL_KEY, r.vkey().to_owned());
            }
            return true;
        }
    }
    false
}

/// Scrolls row `uid` into view in `nav-sessions-scroll` (built or unbuilt) or the Running shelf
/// (`packages/app/src/shell/navigation/list.tsx:204`).
pub fn reveal(s: &App, uid: &str, tx: &mut Tx) {
    let (_, list_view) = super::cached_view(s);
    let running_at_bottom = s.settings.new_navigation.running_at_bottom;
    for sec in &list_view.sections {
        if let Some(r) = sec.rows.iter().find(|r| r.uid() == uid) {
            if sec.kind == SectionKind::Working && running_at_bottom {
                tx.scroll_into_view_in(SHELF_SCROLL_KEY, r.element_key());
            } else {
                tx.scroll_into_view_in(SCROLL_KEY, r.vkey().to_owned());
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

/// Appends `sec`'s stops: its heading, rows (each followed by its "more" toggles, deepest first)
/// and, in the list, its Show more row. Shelf stops scroll to their own element, list stops to
/// their virtual row.
fn push_section_stops(out: &mut Vec<FocusStop>, sec: &Section, shelf: bool) {
    let scroll_key = if shelf { SHELF_SCROLL_KEY } else { SCROLL_KEY };
    let mut push = |vkey: &dyn Fn() -> String, elem_key: String, is_row: bool| {
        let vkey = if shelf { elem_key.clone() } else { vkey() };
        out.push(FocusStop { scroll_key, vkey, elem_key, is_row });
    };
    if sec.heading.is_some() {
        push(&|| sec.vhdr_key.clone(), format!("nav-sec-hdr-{}", sec.id), false);
    }
    for r in &sec.rows {
        push(&|| r.vkey().to_owned(), r.element_key(), true);
        if let Row::Session(sr) = r
            && !sr.more.is_empty()
        {
            let mut mores = sr.more.clone();
            mores.sort_unstable_by(|a, b| b.depth.cmp(&a.depth));
            for m in mores {
                push(&|| r.vkey().to_owned(), m.element_key(), false);
            }
        }
    }
    if !shelf && sec.more > 0 {
        push(&|| sec.vmore_key.clone(), format!("nav-more-{}", sec.id), false);
    }
}

fn handle_panes_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if tx.focused() == Some(groups::RENAME_FIELD) {
        return false;
    }
    if ev.mods != Mods::default() || !matches!(ev.key, Key::Home | Key::End | Key::Up | Key::Down) {
        return false;
    }
    let (_, view) = super::cached_view(s);
    let bottom = s.settings.new_navigation.running_at_bottom;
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
    let layout = settings.shown_layout();

    let home_active = *s.route == Route::Home && !s.settings_open();
    let auto_active = *s.route == Route::Automations && !s.settings_open();
    let (_, home_glyph) = crate::view::sidebar::pinned_area::home_label(s);
    let new_btn = action_btn(p, "nav-new", &ic::EDIT, t!("command.session.new"), false);
    // Under New navigation Sessions mode, Home hosts inline search (`homeSearch`, `opencode#67795`).
    let home = action_btn(p, "nav-home", home_glyph, t!("navigation.allSessions"), home_active);
    let automations = action_btn(p, "nav-automations", &crate::automations::CLOCK, t!("automations.title"), auto_active);
    let settings_btn = action_btn(p, "nav-settings", &ic::SETTINGS_GEAR, t!("sidebar.settings"), s.settings_open());
    let actions = col()
        .key("nav-sessions-actions")
        .w_full()
        .gap(3.0)
        .child(new_btn.on_press(|s: &mut App, tx: &mut Tx| s.new_session(tx)))
        .child(home.on_press(|s: &mut App, tx: &mut Tx| {
            s.toggle_home(tx);
        }))
        .child(automations.on_press(|s: &mut App, tx: &mut Tx| crate::automations::toggle(s, tx)))
        .child(settings_btn.on_press(|s: &mut App, tx: &mut Tx| s.toggle_settings(tx)));

    let bar = row().key("nav-sessions-bar").w_full().h(28.0).mt(10.0).mb(4.0).px(8.0).center_y().justify_between();
    let bar = bar.child(text(t!("navigation.setting.mode.sessions")).font(SECTION_HEAD).color(p.faint)).child(customize::button(s, p));

    let mut shelf_idx: Option<usize> = None;
    let mut lines: Vec<NavLine> = Vec::new();
    if !list_view.empty {
        for (sec_idx, sec) in list_view.sections.iter().enumerate() {
            if sec.kind == SectionKind::Working && settings.running_at_bottom {
                shelf_idx = Some(sec_idx);
                continue;
            }
            if sec.heading.is_some() {
                lines.push(NavLine::Header { sec: sec_idx as u32 });
            }
            let size = sec.rows.len() as u32;
            lines.extend((0..size).map(|row| NavLine::Row { sec: sec_idx as u32, row, pos: row + 1, size }));
            if sec.more > 0 {
                lines.push(NavLine::More { sec: sec_idx as u32 });
            }
        }
    }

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
        let version = lines_version(&list_view, &lines);
        let estimate = if layout.is_some() { DETAILED_EST } else { COMPACT_EST };
        let lines = Rc::new(lines);
        let (keys_view, keys_lines) = (Rc::clone(&list_view), Rc::clone(&lines));
        let (built_input, built_view, built_lines) = (Rc::clone(&input), Rc::clone(&list_view), lines);
        let built_layout = layout.clone();
        let built_actions: Rc<[RowAction]> = settings.row_actions.as_slice().into();
        let pal = *p;
        col()
            .key("nav-sessions-body")
            .w_full()
            .pb(8.0)
            .growth(rune::GrowthSpec::default())
            .virtual_rows_key_with(
                n,
                estimate,
                move |_: &App, i, emit| emit(line_vkey(&keys_view, keys_lines[i])),
                move |s: &App, i| {
                    let line = built_lines[i];
                    let above = space_above(&built_view, &built_lines, i);
                    let child = match line {
                        NavLine::Header { sec } => {
                            render_section_header(s, &pal, &built_view.sections[sec as usize])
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
                            let (layout, servers) = (built_layout.as_ref(), &built_input.servers);
                            render_row(s, &pal, row, next_depth, pos, size, layout, servers, under_project, under_server, &built_actions)
                        }
                        NavLine::More { sec } => render_more_row(&pal, &built_view.sections[sec as usize]),
                    };
                    // Manual group sessions indent 18 pt to align with the group name and carry a
                    // 1 pt rail at x = 12.5 centered under the 10x10 group square (`opencode#68927`).
                    let section = &built_view.sections[line.sec() as usize];
                    let is_group_body = !matches!(line, NavLine::Header { .. })
                        && matches!(section.heading, Some(SectionHeading::Group(_)));
                    if is_group_body {
                        let is_first = matches!(line, NavLine::Row { row: 0, .. })
                            || (matches!(line, NavLine::More { .. }) && section.rows.is_empty());
                        let is_last = match line {
                            NavLine::Row { row, size, .. } => row + 1 == size && section.more == 0,
                            NavLine::More { .. } => true,
                            NavLine::Header { .. } => false,
                        };
                        let rail_top = if is_first { above } else { 0.0 };
                        let rail_bottom = if !is_last { 0.0 } else if built_layout.is_some() { 8.0 } else { 6.0 };
                        el().w_full()
                            .child(el().w_full().pt(above).pl(18.0).child(child))
                            .child(
                                el().key("group-rail")
                                    .pin(Some(12.5), Some(rail_top), None, Some(rail_bottom))
                                    .w(1.0)
                                    .fill(pal.q.border_strong),
                            )
                            .focus_return("nav-sessions-panes")
                    } else {
                        el().w_full().pt(above).child(child).focus_return("nav-sessions-panes")
                    }
                },
            )
            .virtual_rows_version(version)
            .virtual_overscan(0.5, 0.25)
    };

    let viewport = crate::view::sidebar::rows::bind_top_anchor(
        s,
        col().w_full().grow(1.0).shrink().min_h(0.0),
        |a| a.nav_sessions,
        |a| &mut a.nav_sessions,
    );
    let scroller = opencode_ui::scroller::scroller(SCROLL_KEY).hidden(viewport, body);

    let shelf = shelf_idx.map(|idx| {
        let sec = &list_view.sections[idx];
        let mut tray = col()
            .key("nav-running-shelf")
            .w_full()
            .shrink()
            .min_h(0.0)
            .pt(6.0)
            .border_sides([0.5, 0.0, 0.0, 0.0], p.border_muted)
            .gap(4.0)
            .child(render_section_header(s, p, sec));
        if !sec.rows.is_empty() {
            let rows = render_section_rows(s, p, sec, layout.as_ref(), &input.servers, &settings.row_actions);
            tray = tray.child(opencode_ui::scroller::scroller(SHELF_SCROLL_KEY).hidden(
                col().w_full().shrink().min_h(0.0),
                rows,
            ));
        }
        tray
    });

    let panes = col()
        .key("nav-sessions-panes")
        .role("list")
        .label_static(t!("navigation.setting.mode.sessions"))
        .focus_group()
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
        .child(bar)
        .child(panes)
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
        .child(text(label).font(UI).color(ink).group_color(p.text).truncate())
}
