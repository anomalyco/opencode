//! New navigation Sessions mode sidebar view
//! (`packages/app/src/shell/navigation/{sidebar,list}.tsx`, `opencode#67793`),
//! virtualized natively inside `nav-sessions-scroll` via Rune's `El::virtual_rows`.

use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use opencode_feature_settings::new_navigation::RowAction;
use opencode_i18n::{plural, t};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use rune::{Color, El, Key, KeyEvent, Mods, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::groups;
use super::row::{render_row, render_section_rows};
use super::view_model::{
    HiddenMark, ListView, Row, Section, SectionHeading, SectionKind, StatusBucket,
};
use super::{DeferredFocus, customize};
use crate::view::{INSTANT, UI, UI_MED, UI_SMALL};
use crate::{App, Route};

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
        return 2.0;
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
    for sec in &view.sections {
        if running_at_bottom && sec.kind == SectionKind::Working {
            continue;
        }
        if sec.heading.is_some() {
            out.push(FocusStop {
                scroll_key: SCROLL_KEY,
                vkey: sec.vhdr_key.clone(),
                elem_key: format!("nav-sec-hdr-{}", sec.id),
                is_row: false,
            });
        }
        for r in &sec.rows {
            out.push(FocusStop {
                scroll_key: SCROLL_KEY,
                vkey: r.vkey().to_owned(),
                elem_key: r.element_key(),
                is_row: true,
            });
            if let Row::Session(sr) = r
                && !sr.more.is_empty()
            {
                let mut mores = sr.more.clone();
                mores.sort_unstable_by(|a, b| b.depth.cmp(&a.depth));
                for m in mores {
                    out.push(FocusStop {
                        scroll_key: SCROLL_KEY,
                        vkey: r.vkey().to_owned(),
                        elem_key: m.element_key(),
                        is_row: false,
                    });
                }
            }
        }
        if sec.more > 0 {
            out.push(FocusStop {
                scroll_key: SCROLL_KEY,
                vkey: sec.vmore_key.clone(),
                elem_key: format!("nav-more-{}", sec.id),
                is_row: false,
            });
        }
    }
    if running_at_bottom
        && let Some(sec) = view.sections.iter().find(|s| s.kind == SectionKind::Working)
    {
        if sec.heading.is_some() {
            let hk = format!("nav-sec-hdr-{}", sec.id);
            out.push(FocusStop {
                scroll_key: SHELF_SCROLL_KEY,
                vkey: hk.clone(),
                elem_key: hk,
                is_row: false,
            });
        }
        for r in &sec.rows {
            let ek = r.element_key();
            out.push(FocusStop {
                scroll_key: SHELF_SCROLL_KEY,
                vkey: ek.clone(),
                elem_key: ek,
                is_row: true,
            });
            if let Row::Session(sr) = r
                && !sr.more.is_empty()
            {
                let mut mores = sr.more.clone();
                mores.sort_unstable_by(|a, b| b.depth.cmp(&a.depth));
                for m in mores {
                    let mk = m.element_key();
                    out.push(FocusStop {
                        scroll_key: SHELF_SCROLL_KEY,
                        vkey: mk.clone(),
                        elem_key: mk,
                        is_row: false,
                    });
                }
            }
        }
    }
    out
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
            if cur == Some("nav-sessions-panes") {
                Some(if ev.key == Key::Down { 0 } else { stops.len() - 1 })
            } else {
                let Some(pos) = stops.iter().position(|st| Some(st.elem_key.as_str()) == cur) else {
                    return false;
                };
                let next = if ev.key == Key::Up {
                    pos.saturating_sub(1)
                } else {
                    (pos + 1).min(stops.len() - 1)
                };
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
    let actions = col()
        .key("nav-sessions-actions")
        .w_full()
        .gap(3.0)
        .child(
            action_btn(p, "nav-new", &ic::EDIT, t!("command.session.new"), false)
                .on_press(|s: &mut App, tx: &mut Tx| s.new_session(tx)),
        )
        // Under New navigation Sessions mode, Home hosts inline search (`homeSearch`, `opencode#67795`).
        .child(
            action_btn(p, "nav-home", home_glyph, t!("navigation.allSessions"), home_active)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    s.toggle_home(tx);
                }),
        )
        .child(
            action_btn(p, "nav-automations", &crate::automations::CLOCK, t!("automations.title"), auto_active)
                .on_press(|s: &mut App, tx: &mut Tx| crate::automations::toggle(s, tx)),
        )
        .child(
            action_btn(p, "nav-settings", &ic::SETTINGS_GEAR, t!("sidebar.settings"), s.settings_open())
                .on_press(|s: &mut App, tx: &mut Tx| s.toggle_settings(tx)),
        );

    let bar = row()
        .key("nav-sessions-bar")
        .w_full()
        .h(28.0)
        .mt(10.0)
        .mb(4.0)
        .px(8.0)
        .center_y()
        .justify_between()
        .child(text(t!("navigation.setting.mode.sessions")).font(SECTION_HEAD).color(p.faint))
        .child(customize::button(s, p));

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
            for (row_idx, _) in sec.rows.iter().enumerate() {
                lines.push(NavLine::Row {
                    sec: sec_idx as u32,
                    row: row_idx as u32,
                    pos: (row_idx + 1) as u32,
                    size,
                });
            }
            if sec.more > 0 {
                lines.push(NavLine::More { sec: sec_idx as u32 });
            }
        }
    }

    let body = if list_view.empty {
        col().key("nav-sessions-body").w_full().gap(10.0).pb(8.0).child(
            col()
                .key("nav-empty")
                .w_full()
                .py(28.0)
                .px(12.0)
                .gap(4.0)
                .center()
                .child(text(t!("navigation.empty.title")).font(UI_MED).color(p.muted))
                .child(text(t!("navigation.empty.description")).font(UI_SMALL).color(p.faint)),
        )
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
            .virtual_rows(
                n,
                estimate,
                move |_: &App, i| line_vkey(&keys_view, keys_lines[i]).to_owned().into(),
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
                            render_row(
                                s,
                                &pal,
                                &section.rows[row_idx],
                                next_depth,
                                pos as usize,
                                size as usize,
                                built_layout.as_ref(),
                                &built_input.servers,
                                under_project,
                                under_server,
                                &built_actions,
                            )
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
                        let rail_bottom = if is_last {
                            if built_layout.is_some() { 8.0 } else { 6.0 }
                        } else {
                            0.0
                        };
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

    let viewport = col().w_full().grow(1.0).shrink().min_h(0.0);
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

fn section_title(heading: &SectionHeading) -> String {
    match heading {
        SectionHeading::Pinned => t!("navigation.section.pinned").to_owned(),
        SectionHeading::Status(StatusBucket::Attention) => t!("navigation.section.attention").to_owned(),
        SectionHeading::Status(StatusBucket::Running) => t!("navigation.section.running").to_owned(),
        SectionHeading::Status(StatusBucket::Recent) => t!("navigation.section.recent").to_owned(),
        SectionHeading::Project { name, .. } if name.is_empty() => t!("navigation.section.noProject").to_owned(),
        SectionHeading::Project { name, .. } | SectionHeading::Server { name } => name.clone(),
        SectionHeading::Group(g) => g.name.clone(),
        SectionHeading::Running => t!("navigation.section.running").to_owned(),
        SectionHeading::Archived => t!("navigation.section.archived").to_owned(),
    }
}

fn render_section_header(s: &App, p: &Pal, sec: &Section) -> El {
    let Some(heading) = &sec.heading else {
        return el().key(format!("nav-sec-hdr-{}", sec.id)).w_full();
    };
    let title = section_title(heading);
    let sec_id = sec.id.clone();
    // Match `packages/app/src/shell/navigation/list.tsx` (`SectionView` `leading`): 10x10 group
    // square (`GroupSquare`), project avatar, or server icon, followed by title and chevron.
    let leading = match heading {
        SectionHeading::Group(g) => Some(crate::view::sidebar::pinned_area::group_square(g.color, p.dark)),
        SectionHeading::Project { project_id: Some(pid), name } => {
            let proj = s.project(pid);
            Some(el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, proj, name)))
        }
        SectionHeading::Server { .. } => Some(el().key("server-icon").size(16.0, 16.0).center().child(icon(&ic::SERVER, 12.0).color(p.icon_muted))),
        _ => None,
    };
    if let SectionHeading::Group(g) = heading
        && let Some(field) = groups::editing(s, &g.id)
    {
        return row()
            .key(format!("nav-sec-hdr-{}", sec.id))
            .w_full()
            .h(24.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(4.0)
            .children(leading)
            .child(groups::rename_field(p, field, SECTION_HEAD));
    }
    let tray = matches!(heading, SectionHeading::Running);
    let tray_label = (tray && sec.collapsed && sec.running > 0).then(|| plural!("navigation.running", sec.running));
    let label = tray_label.clone().unwrap_or(title);
    let has_leading = leading.is_some();
    let hidden_mark = (!tray).then_some(sec.hidden_mark).flatten().map(|m| match m {
        HiddenMark::Attention => el().size(7.0, 7.0).radius(3.5).fill(p.v1_icon_warning),
        HiddenMark::Unread => el().size(7.0, 7.0).radius(3.5).fill(p.bg_accent),
        HiddenMark::Working => session_view::style::activity_ring_sized(p, 12.0),
    });
    let title_el = if has_leading {
        text(label.clone()).font(SECTION_HEAD).color(p.faint).shrink().min_w(0.0).truncate().ml(4.0)
    } else {
        text(label.clone()).font(SECTION_HEAD).color(p.faint).shrink().min_w(0.0).truncate()
    };
    let mut hdr = row()
        .key(format!("nav-sec-hdr-{}", sec.id))
        .role("button")
        .label(label)
        .expanded(!sec.collapsed)
        .w_full()
        .h(24.0)
        .px(8.0)
        .gap(4.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            let c = &mut super::state_mut(s).collapsed;
            if !c.remove(&sec_id) {
                c.insert(sec_id.clone());
            }
        });
    if tray {
        hdr = hdr
            .child(title_el)
            .children(tray_label.is_some().then(|| session_view::style::activity_ring_sized(p, 12.0).ml(4.0)))
            .child(spacer())
            .child(
                icon(&ic::CHEVRON_DOWN, 12.0)
                    .color(p.icon_muted)
                    .icon_rotation(if sec.collapsed { std::f32::consts::PI } else { 0.0 }),
            );
    } else {
        hdr = hdr
            .children(leading)
            .child(title_el)
            .child(
                icon(&ic::FILL_TRIANGLE_DOWN, 12.0)
                    .color(p.icon_muted)
                    .icon_rotation(if sec.collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                    .mirror_in_rtl(),
            )
            .child(spacer())
            .children(hidden_mark);
    }
    let has_marks = !sec.unread.is_empty() || !sec.read.is_empty();
    let group_id = match heading {
        SectionHeading::Group(g) => Some(g.id.clone()),
        _ => None,
    };
    let project_id = match heading {
        SectionHeading::Project { project_id: Some(pid), .. } => Some(pid.clone()),
        _ => None,
    };
    if let Some(rename_id) = group_id.clone() {
        hdr = hdr.on_double_press(move |s: &mut App, tx: &mut Tx| {
            groups::start_rename(s, &rename_id, tx);
        });
    }
    if group_id.is_some() || project_id.is_some() || has_marks {
        let unread = sec.unread.clone();
        let read = sec.read.clone();
        let server = crate::servers::runtime::active(s).clone();
        hdr = hdr.on_secondary_press(move |s: &mut App, press, tx| {
            let mut has_base = false;
            let mut menu = if let Some(gid) = &group_id {
                has_base = true;
                groups::group_options_menu(s, gid).unwrap_or_else(|| Menu::new(t!("navigation.group.options")))
            } else if project_id.is_some() {
                has_base = true;
                Menu::new(t!("common.moreOptions"))
                    .item(Item::new("edit", t!("dialog.project.edit.title")))
                    .separator()
                    .item(Item::new("close", t!("common.close")))
            } else {
                Menu::new(t!("common.moreOptions"))
            };
            if !unread.is_empty() || !read.is_empty() {
                if has_base {
                    menu = menu.separator();
                }
                if !unread.is_empty() {
                    menu = menu.item(Item::new("sec:mark-read", t!("navigation.section.markAllRead")));
                }
                if !read.is_empty() {
                    menu = menu.item(Item::new("sec:mark-unread", t!("navigation.section.markAllUnread")));
                }
            }
            let (gid, pid, srv, unread, read) = (group_id.clone(), project_id.clone(), server.clone(), unread.clone(), read.clone());
            popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
                let Some(picked) = picked else { return };
                tx.instant();
                if let Some(g) = &gid
                    && groups::handle_group_option(s, g, picked, tx)
                {
                    return;
                }
                match picked {
                    "edit" => {
                        if let Some(id) = &pid {
                            s.open_project_settings(&srv, id, tx);
                        }
                    }
                    "close" => {
                        if let Some(id) = &pid {
                            s.close_project(&srv, id, tx);
                        }
                    }
                    "sec:mark-read" => mark_section_read(s, &unread, true),
                    "sec:mark-unread" => mark_section_read(s, &read, false),
                    _ => {}
                }
            });
        });
    }
    hdr
}

fn mark_section_read(s: &mut App, keys: &[(opencode_kit::servers::ServerKey, String)], read: bool) {
    for (server, id) in keys {
        let _ = crate::servers::runtime::with_server(s, server, |s| {
            if read {
                crate::session_menu::unread::read(s, id);
            } else {
                let root = s.root_of(id).to_owned();
                crate::session_menu::unread::set(s, server, &root, true);
            }
        });
    }
}

fn render_more_row(p: &Pal, sec: &Section) -> El {
    let sec_id = sec.id.clone();
    row()
        .key(format!("nav-more-{}", sec.id))
        .role("button")
        .label_static(t!("navigation.section.showMore"))
        .w_full()
        .h(26.0)
        .px(8.0)
        .center_y()
        .radius(6.0)
        .hover(p.hover)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            *super::state_mut(s).expanded.entry(sec_id.clone()).or_insert(0) += 1;
        })
        .child(text(t!("navigation.section.showMore")).font(UI_SMALL).color(p.faint))
}