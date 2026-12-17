//! New navigation Sessions mode sidebar view
//! (`packages/app/src/shell/navigation/{sidebar,list}.tsx`, `opencode#67793`),
//! virtualized natively inside `nav-sessions-scroll` via Rune's `El::virtual_rows`.

mod section;

use std::rc::Rc;
use std::time::Duration;

use opencode_feature_settings::new_navigation::RowAction;
use opencode_feature_settings::row_layout::RowItem;
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{Color, El, GrowthSpec, Key, KeyEvent, Mods, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::groups;
use super::row::{ROW_GAP, has_compact_subtitle, render_section_row, render_section_rows};
use super::view_model::{ListView, NavLine, Row, Section, SectionHeading, SectionKind};
use super::{DeferredFocus, customize};
use crate::view::{INSTANT, UI, UI_MED, UI_SMALL};
use crate::{App, Route};
use section::{render_more_row, render_section_header};

pub(super) fn row_section_label(sec: &Section, enabled: bool) -> Option<&str> {
    if !enabled {
        return None;
    }
    match &sec.heading {
        Some(heading) => Some(section::section_title(heading, enabled)),
        None if sec.kind == SectionKind::Main => Some(t!("navigation.section.recent")),
        None => None,
    }
}

pub const SCROLL_KEY: &str = "nav-sessions-scroll";
const SHELF_SCROLL_KEY: &str = "nav-running-shelf-scroll";

const SECTION_HEAD: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);
const COMPACT_EST: f32 = 30.0;
const DETAILED_EST: f32 = 46.0;

fn space_above(enabled: bool, view: &ListView, lines: &[NavLine], i: usize) -> f32 {
    let Some(prev) = i.checked_sub(1).map(|j| lines[j]) else { return 0.0 };
    if prev.sec() == lines[i].sec() {
        return if enabled { 0.0 } else { ROW_GAP };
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

/// Scrolls `nav-sessions-scroll` (or the Running shelf) to reveal `group_id`'s heading and session
/// `key` when New navigation's Sessions list is active, expanding the group so the group name
/// and newly grouped session are immediately visible.
pub fn reveal_in_group(s: &mut App, key: &str, group_id: &str, tx: &mut Tx) {
    if s.nav_surface() != crate::tabs::actions::NavSurface::Sessions {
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
    let running_at_bottom = s.settings.new_navigation.effective_running_at_bottom();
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
                tx.scroll_into_view_in(SCROLL_KEY, r.vkey(&sec.id));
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
    let running_at_bottom = s.settings.new_navigation.effective_running_at_bottom();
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

fn focus_stops(s: &App, view: &ListView, running_at_bottom: bool) -> Vec<FocusStop> {
    let mut out = Vec::with_capacity(view.order.len() + view.sections.len() * 2);
    for sec in view.sections.iter().filter(|sec| !(running_at_bottom && sec.kind == SectionKind::Working)) {
        push_section_stops(s, &mut out, sec, false);
    }
    if running_at_bottom
        && let Some(sec) = view.sections.iter().find(|s| s.kind == SectionKind::Working)
    {
        push_section_stops(s, &mut out, sec, true);
    }
    out
}

/// Section controls, rows, subagent disclosures and Show more, in display order.
/// Shelf stops scroll to their own element, list stops to their virtual row.
fn push_section_stops(s: &App, out: &mut Vec<FocusStop>, sec: &Section, shelf: bool) {
    let scroll_key = if shelf { SHELF_SCROLL_KEY } else { SCROLL_KEY };
    let mut push = |vkey: &dyn Fn() -> String, elem_key: String, is_row: bool| {
        let vkey = if shelf { elem_key.clone() } else { vkey() };
        out.push(FocusStop { scroll_key, vkey, elem_key, is_row });
    };
    if sec.heading.is_some() && sec.collapsible {
        push(&|| sec.vhdr_key.clone(), format!("nav-sec-hdr-{}", sec.id), false);
    }
    if s.settings.new_navigation.enabled && section::has_options(s, sec) {
        push(&|| sec.vhdr_key.clone(), format!("nav-sec-menu-{}", sec.id), false);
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
    if !shelf && sec.more > 0 && !sec.collapsed {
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
    let bottom = s.settings.new_navigation.effective_running_at_bottom();
    let stops = focus_stops(s, &view, bottom);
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
            // Disclosure and action buttons share their row's Up/Down position.
            let parent = cur.and_then(|key| {
                if let Some(uid) = key.strip_prefix("nav-sub-toggle-") {
                    return Some(format!("nav-row-{uid}"));
                }
                if !s.settings.new_navigation.enabled {
                    return None;
                }
                if let Some(id) = key.strip_prefix("nav-draft-close-") {
                    return Some(format!("nav-draft-{id}"));
                }
                let (_, uid) = key.strip_prefix("nav-act-")?.split_once('-')?;
                Some(format!("nav-row-{uid}"))
            });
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
    focus_stop(s, &stops[idx], tx);
    true
}

fn focus_stop(s: &App, st: &FocusStop, tx: &mut Tx) {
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
}

/// Focus the first newly reachable row, even when a date expansion adds a different section.
fn show_more(s: &mut App, id: &str, tx: &mut Tx) {
    let before = tx.by_keys().then(|| super::cached_view(s).1);
    *super::state_mut(s).expanded.entry(id.to_owned()).or_default() += 1;
    let Some(before) = before else { return };
    let (_, after) = super::cached_view(s);
    let mut old = before.sections.iter().flat_map(|sec| &sec.rows);
    for sec in &after.sections {
        for row in &sec.rows {
            if old.next().is_some_and(|prev| prev.uid() == row.uid()) {
                continue;
            }
            let stop = FocusStop { scroll_key: SCROLL_KEY, vkey: row.vkey(&sec.id), elem_key: row.element_key(), is_row: true };
            focus_stop(s, &stop, tx);
            return;
        }
    }
}

/// Full Sessions-mode sidebar body: action buttons, virtualized scrollable sections,
/// and optional Running-at-bottom shelf.
pub fn view(s: &App, p: &Pal) -> El {
    // Touch project-icon cache up front so region tracking sees icon arrivals while rows build lazily.
    let _ = &*s.appearance_state.icons;
    let (input, list_view) = super::cached_view(s);
    let settings = &s.settings.new_navigation;
    let enabled = settings.enabled;
    let layout = settings.shown_layout();
    let bottom_pad = if enabled { 14.0 } else { 8.0 };

    let actions = actions(s, p, enabled);
    let row_actions = enabled.then(|| settings.effective_row_actions());
    let row_actions = row_actions.as_deref().unwrap_or(&settings.row_actions);
    let bottom = settings.effective_running_at_bottom();
    let shelf_idx = bottom.then_some(list_view.shelf_idx).flatten();
    let (lines, version) = if bottom {
        (&list_view.lines_shelf.0, list_view.lines_shelf.1)
    } else {
        (&list_view.lines_inline.0, list_view.lines_inline.1)
    };

    let body = if list_view.empty && s.live() && crate::launch::waiting(s) {
        let loading = row().key("nav-loading").w_full().padding(8.0).justify_center().child(rune_kit::Loader::new().build(&crate::palette::kit(p)));
        col().key("nav-sessions-body").w_full().pb(bottom_pad).child(loading)
    } else if list_view.empty {
        let empty = col().key("nav-empty").w_full().gap(4.0);
        let empty = if enabled { empty.padding(8.0) } else { empty.py(28.0).px(12.0).center() };
        let empty = empty
            .child(text(t!("navigation.empty.title")).font(UI_MED).color(p.muted))
            .child(text(t!("navigation.empty.description")).font(if enabled { UI } else { UI_SMALL }).color(p.faint));
        col().key("nav-sessions-body").w_full().gap(10.0).pb(bottom_pad).child(empty)
    } else if lines.is_empty() {
        col().key("nav-sessions-body").w_full().pb(bottom_pad)
    } else {
        let n = lines.len();
        let detailed = layout.is_some();
        let servers_multi = input.servers.len() > 1;
        let (show_project, show_server) = (settings.effective_show_project(), settings.effective_show_server());
        let compact_subtitles = !enabled && !detailed && (show_project || (show_server && servers_multi));
        let estimate: f32 = if enabled {
            // The default third lane contains only Server. Its absence on single-server
            // setups must not add 22pt to every unmeasured row.
            layout.as_ref().map_or(28.0, |layout| {
                let count = [&layout.line1, &layout.line2, &layout.line3].into_iter()
                    .filter(|lane| lane.iter().any(|item| servers_multi || *item != RowItem::Server))
                    .count();
                32.0 + 22.0 * count.saturating_sub(1) as f32
            })
        } else if detailed {
            DETAILED_EST
        } else {
            COMPACT_EST
        };
        let (keys_view, keys_lines) = (Rc::clone(&list_view), Rc::clone(lines));
        let (built_input, built_view, built_lines) = (Rc::clone(&input), Rc::clone(&list_view), Rc::clone(lines));
        let built_layout = layout.clone();
        let built_actions: Rc<[RowAction]> = row_actions.into();
        let pal = *p;
        let mut list = col()
            .key("nav-sessions-body")
            .w_full()
            .pb(bottom_pad)
            .growth(GrowthSpec::default())
            .virtual_rows_key_with(
                n,
                estimate,
                move |_: &App, i, emit| keys_view.emit_line_vkey(keys_lines[i], emit),
                move |s: &App, i| {
                    let line = built_lines[i];
                    let above = space_above(enabled, &built_view, &built_lines, i);
                    let (child, padded_row) = match line {
                        NavLine::Header { sec } => (
                            render_section_header(s, &pal, &built_view.sections[sec as usize]).transition(rune::Transition::opacity()),
                            false,
                        ),
                        NavLine::More { sec } => (render_more_row(&pal, &built_view.sections[sec as usize]), detailed),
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
                            let label = row_section_label(section, enabled);
                            let padded = detailed
                                || (compact_subtitles
                                    && has_compact_subtitle(row, show_project, show_server, servers_multi, under_project, under_server));
                            (
                                render_section_row(s, &pal, row, next_depth, pos, size, layout, servers, under_project, under_server, label, &built_actions),
                                padded,
                            )
                        }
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
                        let rail_bottom = if !is_last { 0.0 } else if padded_row { 8.0 } else { 6.0 };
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
            .virtual_overscan(0.5, 0.25);
        if enabled {
            let (view, lines) = (Rc::clone(&list_view), Rc::clone(lines));
            list = list.whole_rows()
                .virtual_row_estimates(move |_: &App, i| {
                    let height = match lines[i] {
                        NavLine::Header { .. } => 24.0,
                        NavLine::More { .. } => 28.0,
                        NavLine::Row { sec, row, .. } => match &view.sections[sec as usize].rows[row as usize] {
                            Row::Draft(_) => 28.0,
                            Row::Session(sr) => estimate + 28.0 * sr.more.len() as f32,
                        },
                    };
                    Some(height + space_above(true, &view, &lines, i))
                })
                .virtual_row_estimates_version((version, estimate.to_bits()));
        } else if compact_subtitles {
            let (est_view, est_lines) = (Rc::clone(&list_view), Rc::clone(lines));
            let est_ver = (
                version,
                show_project,
                show_server,
                servers_multi,
                show_project.then(|| {
                    (
                        rune::Tracked::id(&s.projects),
                        rune::Tracked::version(&s.projects),
                        crate::view::sidebar::list_stamp::stamp(s),
                        s.checkout.parked_nav_stamp(s),
                        opencode_kit::model::project_sandboxes_version(),
                    )
                }),
            );
            list = list
                .virtual_row_estimates(move |_: &App, i| -> Option<f32> {
                    let NavLine::Row { sec, row, .. } = est_lines[i] else { return None };
                    let section = &est_view.sections[sec as usize];
                    let under_project = matches!(section.heading, Some(SectionHeading::Project { .. }));
                    let under_server = matches!(section.heading, Some(SectionHeading::Server { .. }));
                    has_compact_subtitle(&section.rows[row as usize], show_project, show_server, servers_multi, under_project, under_server)
                        .then_some(DETAILED_EST)
                })
                .virtual_row_estimates_version(est_ver);
        }
        list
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
        if enabled {
            let mut content = col().w_full().child(render_section_header(s, p, sec));
            if !sec.rows.is_empty() {
                content = content.child(render_section_rows(s, p, sec, layout.as_ref(), &input.servers, row_actions));
            }
            let viewport = col().w_full().shrink().min_h(0.0);
            return col().key("nav-running-shelf").w_full().max_h_frac(0.4).shrink().min_h(0.0).pt(7.0)
                .child(el().key("divider").pin(Some(-10.0), Some(0.0), Some(-2.0), None).h(1.0).fill(p.border_muted).a11y_hidden())
                .child(opencode_ui::scroller::scroller(SHELF_SCROLL_KEY).hidden(viewport, content));
        }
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
            let rows = render_section_rows(s, p, sec, layout.as_ref(), &input.servers, row_actions);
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
        .label_static(if enabled { t!("sidebar.sessions") } else { t!("navigation.section.recent") })
        .focus_group()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .on_key(handle_panes_key)
        .child(scroller)
        .children(shelf);

    let root = col().key("nav-sessions-root").w_full().grow(1.0).shrink().min_h(0.0).child(actions);
    // The enabled list already contains Pinned in its virtual rows.
    if enabled {
        return root.child(panes.mt(8.0));
    }

    // 2 pt right padding centres the 24 pt options button 14 pt from the edge, on the rows' status
    // column (a 16 pt slot inside ROW_END_PAD's 6 pt).
    let bar = row().key("nav-sessions-bar").w_full().h(28.0).mt(10.0).mb(4.0).pl(8.0).pr(2.0).center_y().justify_between();
    let bar = bar.child(text(t!("navigation.section.recent")).font(SECTION_HEAD).color(p.faint)).children(opencode_feature_settings::new_navigation::options_available().then(|| customize::button(s, p)));

    // Pinned sessions sit above the Recent bar under their own title, apart from the scrolling
    // list. The block is a growth stack that stays mounted, so the first pin opens it (title
    // included) and the last one closes it on the rows' springs while the bar and list slide.
    let pinned_rows = list_view.pinned_idx.map(|idx| {
        let rows = render_section_rows(s, p, &list_view.sections[idx], layout.as_ref(), &input.servers, row_actions);
        let title = row().key("nav-pinned-bar").w_full().h(28.0).mt(10.0).mb(4.0).px(8.0).center_y().child(text(t!("navigation.section.pinned")).font(SECTION_HEAD).color(p.faint));
        col().key("nav-pinned-rows").w_full().child(title).child(rows)
    });
    let pinned = col().key("nav-pinned").w_full().growth(GrowthSpec::default()).children(pinned_rows);

    root.child(pinned).child(bar).child(panes)
}

fn actions(s: &App, p: &Pal, enabled: bool) -> El {
    use crate::keymap::Bind;

    let home_browser = s.uses_home_browser();
    let home_active = *s.route == Route::Home && !s.settings_open();
    let auto_active = *s.route == Route::Automations && !s.settings_open();
    let new_btn = action_btn(p, "nav-new", &ic::EDIT, t!("command.session.new"), false, enabled.then_some(Bind::TabNew));
    let navigate = if home_browser {
        action_btn(
            p, "nav-home", &crate::view::sidebar::pinned_area::SESSIONS_STACK, t!("home.title"), home_active, enabled.then_some(Bind::Home),
        )
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.toggle_home(tx);
        })
    } else {
        action_btn(
            p, "nav-search", &ic::MAGNIFYING_GLASS, t!("command.session.search"), false, enabled.then_some(Bind::SessionSearch),
        )
        .on_press(App::open_session_search)
    };
    let automations = action_btn(p, "nav-automations", &crate::automations::CLOCK, t!("automations.title"), auto_active, None);
    let settings = action_btn(p, "nav-settings", &ic::SETTINGS_GEAR, t!("sidebar.settings"), s.settings_open(), enabled.then_some(Bind::Settings))
        .on_press(|s: &mut App, tx: &mut Tx| s.toggle_settings(tx));
    let settings = if enabled {
        el().w_full().child(settings.pr(32.0))
            .child(customize::button(s, p).pin(None, Some(2.0), Some(2.0), None))
    } else {
        settings
    };
    col().key("nav-sessions-actions").w_full().gap(3.0)
        .child(new_btn.on_press(|s: &mut App, tx: &mut Tx| s.new_session(tx)))
        .child(navigate)
        .child(automations.on_press(|s: &mut App, tx: &mut Tx| crate::automations::toggle(s, tx)))
        .child(settings)
}

fn action_btn(p: &Pal, key: &'static str, glyph: &'static rune::Icon, label: &'static str, pressed: bool, bind: Option<crate::keymap::Bind>) -> El {
    let ink = if pressed { p.text } else { p.faint };
    let button = row()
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
        .child(icon(glyph, 16.0).color(ink).group_color(p.text));
    let font = if bind.is_some() { TextStyle::new(13.0, 440.0).lh(16.0) } else { UI };
    let title = || text(label).font(font).color(ink).group_color(p.text).truncate();
    let Some(keys) = bind.map(|b| b.keycaps()).filter(|keys| !keys.is_empty()) else {
        return button.child(title());
    };
    let hint = opencode_ui::keycap::chord(p, &keys, opencode_ui::keycap::Size::Md, opencode_ui::keycap::Tone::Selected);
    let edge = Some(0.0);
    button.child(el().grow(1.0).min_w(0.0).h(28.0)
        .child(row().pin(edge, edge, edge, edge).center_y().group_opacity(1.0, 0.0).child(title()))
        .child(row().pin(edge, edge, edge, edge).center_y().gap(8.0).clip_soft(0.0).a11y_hidden()
            .group_opacity(0.0, 1.0).child(title().grow(1.0).min_w(0.0)).child(hint)))
}
