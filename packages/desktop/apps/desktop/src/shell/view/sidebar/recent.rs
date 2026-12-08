//! The Recent sidebar (Settings › Experimental › Organize vertical sidebar, Recent & Consolidated
//! List; local and dev builds only; `recent-sessions.tsx`, #64668):
//! - Both views surface open/non-empty unsent drafts in a Drafts section above sessions (as Inbox
//!   does via `inbox::draft_ids`, `opencode#65525`) because neither view has a tab strip.
//! - Under `Organize::Recent`: drafts, pinned sessions from `sidebar.recent`, then root sessions
//!   active in the last 7 days by recency (at most 30 until Show more reveals 30 more).
//! - Under `Organize::Consolidated` + `Navigation::List`: drafts, `PinnedArea` (`navigation.pins`)
//!   above, then Recent organized by `recent_view` (Group by, Sort by, Direction, Show
//!   Metadata/Empty groups, collapsible group headers with attention/unread dots, and View all ->
//!   Sessions).

use std::collections::HashSet;
use std::rc::Rc;

use rune_kit::shell::{TabItem, TabItemStatus, TabOrientation, TabStrip};

use super::recent_view::{self, GroupBy, RecentStatus, ViewGroup, ViewRow};
use super::rows::{RECENT_ROW_GAP as ROW_GAP, RECENT_ROW_H as ROW_H, RECENT_TWO_LINE_H as TWO_LINE_H, RecentLine, section_title};
use super::state::key;
use super::*;
use crate::popup::{self, Item, Menu, MenuButton as _};
use crate::session_menu::preferences::{self, Kind};
use crate::session_menu::{Spot, Target};
use opencode_i18n::t;

/// `RECENT_WINDOW_MS` and `RECENT_VISIBLE_LIMIT`.
const WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub(crate) const VISIBLE: usize = 30;

type CellVer = (u32, u64);
type StampKey = (CellVer, CellVer, CellVer, u64, i64);
struct PartitionCached { server: String, key: StampKey, pinned: Vec<usize>, visible: Vec<usize>, more: bool }
struct ConsolidatedCached { server: String, key: StampKey, pins: Option<CellVer>, all: Vec<usize>, limit: usize, more: bool }

thread_local! {
    static PARTITION_CACHE: std::cell::RefCell<Option<PartitionCached>> = const { std::cell::RefCell::new(None) };
    static CONSOLIDATED_CACHE: std::cell::RefCell<Option<ConsolidatedCached>> = const { std::cell::RefCell::new(None) };
}

/// Touches every `Tracked` dependency up front so cache hits keep enclosing regions subscribed.
fn stamp_key(s: &App) -> StampKey {
    let _ = (&*s.sessions, &*s.recent_page, &s.project_state.recent);
    ((rune::Tracked::id(&s.sessions), rune::Tracked::version(&s.sessions)), (rune::Tracked::id(&s.recent_page), rune::Tracked::version(&s.recent_page)),
        (s.project_state.state_id(), s.project_state.state_version()), preferences::current_generation(), s.now_minute_ms())
}

fn sort_and_window(s: &App, sessions: &[SessionInfo], indices: &mut [usize], now_min: i64) -> (usize, bool) {
    indices.sort_by_key(|&i| (std::cmp::Reverse(s.recent_page.time(&sessions[i])), sessions[i].id.as_str()));
    let cutoff = now_min - WINDOW_MS;
    let in_window = indices.iter().position(|&i| s.recent_page.time(&sessions[i]) < cutoff).unwrap_or(indices.len());
    let limit = in_window.min(VISIBLE) + s.project_state.recent.revealed;
    (limit, indices.len() > limit)
}

/// The pinned and recent sessions (`partitionRecentSessions`, `windowRecentSessions`), and
/// whether Show more has more to show. Cached across session switches by input stamps.
fn partition(s: &App) -> (Vec<&SessionInfo>, Vec<&SessionInfo>, bool) {
    let here = crate::servers::runtime::active(s);
    if crate::servers::registry::is_hidden(s, here) {
        return (Vec::new(), Vec::new(), false);
    }
    let stamp = stamp_key(s);
    let sessions: &[SessionInfo] = &s.sessions;
    PARTITION_CACHE.with_borrow_mut(|slot| {
        if !slot.as_ref().is_some_and(|c| c.key == stamp && c.server == here.as_str()) {
            let shown = |i: &SessionInfo| !preferences::hidden(here, &i.id);
            let pinned: Vec<usize> = s.project_state.recent.pins.iter()
                .filter_map(|k| super::state::split(k))
                .filter(|(server, _)| *server == here.as_str())
                .filter_map(|(_, id)| if sessions.len() >= crate::session_catalog::THRESHOLD {
                    s.kernel.slots.untracked(&crate::session_catalog::CATALOG).lookup(&s.sessions, id).map(|(i, _)| i)
                } else { sessions.iter().position(|x| x.id == id) })
                .filter(|&i| sessions[i].archived.is_none() && shown(&sessions[i]))
                .collect();
            let mut visible: Vec<usize> = sessions.iter().enumerate()
                .filter(|(_, i)| i.parent.is_none() && i.archived.is_none() && !crate::view::is_automation(&i.title)
                    && !pinned.iter().any(|&p| sessions[p].id == i.id) && shown(i))
                .map(|(idx, _)| idx)
                .collect();
            let (limit, more) = sort_and_window(s, sessions, &mut visible, stamp.4);
            visible.truncate(limit);
            *slot = Some(PartitionCached { server: here.as_str().to_owned(), key: stamp, pinned, visible, more });
        }
        let c = slot.as_ref().expect("populated above");
        (c.pinned.iter().map(|&i| &sessions[i]).collect(), c.visible.iter().map(|&i| &sessions[i]).collect(), c.more)
    })
}

/// Visible UIDs for `Organize::Recent` in exact top-to-bottom order (Drafts -> Pinned -> Recent),
/// shared between `recent()` rendering and `App::nav_order()`.
fn recent_uids_from(here: &opencode_kit::servers::ServerKey, drafts: &[&crate::tabs::Tab], pinned: &[&SessionInfo], recent: &[&SessionInfo]) -> Vec<String> {
    let mut out = Vec::with_capacity(drafts.len() + pinned.len() + recent.len());
    out.extend(drafts.iter().map(|t| t.uid()));
    out.extend(pinned.iter().map(|i| crate::tabs::session_uid(here, &i.id)));
    out.extend(recent.iter().map(|i| crate::tabs::session_uid(here, &i.id)));
    out
}

/// Visible session and draft UIDs for `Organize::Recent` (`App::nav_order()`).
pub(crate) fn recent_visible_uids(s: &App) -> Vec<String> {
    let here = crate::servers::runtime::active(s);
    let drafts = draft_tabs(s);
    let (pinned, recent, _) = partition(s);
    recent_uids_from(here, &drafts, &pinned, &recent)
}

/// The Recent list in `Organize::Recent`.
pub(crate) fn recent(s: &App, p: &Pal) -> El {
    let here = crate::servers::runtime::active(s);
    let drafts = draft_tabs(s);
    let (pinned, recent, more) = partition(s);
    let nav_order = recent_uids_from(here, &drafts, &pinned, &recent);
    let mut list = col().key("recent-content").w_full().pb(4.0);
    if !drafts.is_empty() {
        list = list.child(drafts_section(s, p, &drafts, false, &nav_order));
    }
    if !pinned.is_empty() {
        let ids: Vec<String> = pinned.iter().map(|i| i.id.clone()).collect();
        list = list.child(
            col().key("recent-pinned").role("group").label(t!("sidebar.recent.pinned")).w_full().gap(8.0).pb(10.0)
                .child(section_title(p, "recent-pinned-title", t!("sidebar.recent.pinned")))
                .child(pinned_strip(s, p, "recent-pinned-tabs", &pinned, ids, &nav_order)),
        );
    }
    if !recent.is_empty() || more {
        let mut lines = Vec::with_capacity(recent.len() + usize::from(more));
        let size = recent.len();
        for (i, info) in recent.iter().enumerate() {
            let shortcut = nav_order.iter().take(9).position(|u| crate::tabs::session_uid_eq(here, &info.id, u)).map(|k| k + 1);
            lines.push(RecentLine::Session { id: info.id.clone(), pos: i + 1, size, shortcut });
        }
        if more {
            lines.push(RecentLine::More);
        }
        let group = col()
            .key("recent-list")
            .role("group")
            .label(t!("sidebar.recent.section.recent"))
            .w_full()
            .gap(8.0)
            .pb(10.0)
            .child(section_title(p, "recent-list-title", t!("sidebar.recent.section.recent")))
            .child(virtual_list(p, "recent-tabs", here.clone(), lines, false, false, ROW_H + ROW_GAP));
        list = list.child(group);
    }
    if drafts.is_empty() && pinned.is_empty() && recent.is_empty() && !more {
        list = list.child(text(t!("sidebar.recent.empty")).key("recent-empty").font(UI).color(p.faint).px(6.0).py(8.0));
    }
    let viewport = col().grow(1.0).shrink().min_h(0.0);
    let scroll = session_view::scroller::scroller("recent-scroll").build::<App>(p, viewport, list);
    col().key("sidebar-recent").w_full().grow(1.0).shrink().min_h(0.0).child(scroll)
}

/// The Recent group header button currently under the pointer (not its Group and sort button),
/// so only hovering the heading button brightens the label (`recent-sessions.tsx:1201`, `opencode#66265`).
pub(crate) static HOVERED_HEADER: opencode_kernel::Slot<Option<String>> = opencode_kernel::Slot::new();

/// Visible UIDs for Consolidated List in exact top-to-bottom order
/// (Drafts -> PinnedArea -> Recent groups), shared between `recent_consolidated()` and `App::nav_order()`.
fn consolidated_uids_from(s: &App, drafts: &[&crate::tabs::Tab], groups: &[ViewGroup<&SessionInfo>]) -> Vec<String> {
    let here = crate::servers::runtime::active(s);
    let view = recent_view::effective(s);
    let mut out: Vec<String> = drafts.iter().map(|t| t.uid()).collect();
    for uid in crate::tabs::pins::visible_uids(s) {
        if !out.contains(&uid) {
            out.push(uid);
        }
    }
    for g in groups {
        for ses in shown_rows(s, &view, g) {
            let uid = crate::tabs::session_uid(here, &ses.id);
            if !out.contains(&uid) {
                out.push(uid);
            }
        }
    }
    out
}

/// Visible session and draft UIDs for Consolidated List (`App::nav_order()`).
pub(crate) fn consolidated_list_visible_uids(s: &App) -> Vec<String> {
    let drafts = draft_tabs(s);
    let (groups, _) = consolidated_groups(s);
    consolidated_uids_from(s, &drafts, &groups)
}

fn recent_status(s: &App, here: &opencode_kit::servers::ServerKey, id: &str) -> RecentStatus {
    let muted = preferences::muted(here, id);
    match s.tab_status(id) {
        Some(crate::TabStatus::Attention) => RecentStatus::Attention,
        Some(crate::TabStatus::Busy) => RecentStatus::Working,
        Some(crate::TabStatus::Unread | crate::TabStatus::Failed) if !muted => RecentStatus::Unread,
        _ => RecentStatus::Read,
    }
}

fn consolidated_groups(s: &App) -> (Vec<ViewGroup<&SessionInfo>>, bool) {
    let here = crate::servers::runtime::active(s);
    if crate::servers::registry::is_hidden(s, here) {
        return (Vec::new(), false);
    }
    let view = recent_view::effective(s);
    let stamp = stamp_key(s);
    let pins_on = s.settings.navigation_prototype() || s.settings.new_navigation_enabled();
    let pins = pins_on.then(|| {
        let _ = s.kernel.slots.get(&crate::tabs::pins::PINS);
        (s.kernel.slots.cell_id(&crate::tabs::pins::PINS), s.kernel.slots.version(&crate::tabs::pins::PINS))
    });
    let sessions: &[SessionInfo] = &s.sessions;
    let (visible, more) = CONSOLIDATED_CACHE.with_borrow_mut(|slot| {
        if !slot.as_ref().is_some_and(|c| c.key == stamp && c.pins == pins && c.server == here.as_str()) {
            let mut all: Vec<usize> = sessions.iter().enumerate()
                .filter(|(_, i)| i.parent.is_none() && i.archived.is_none() && !crate::view::is_automation(&i.title)
                    && !preferences::hidden(here, &i.id) && !crate::tabs::pins::holds_session(s, here, &i.id))
                .map(|(idx, _)| idx)
                .collect();
            let (limit, more) = sort_and_window(s, sessions, &mut all, stamp.4);
            *slot = Some(ConsolidatedCached { server: here.as_str().to_owned(), key: stamp, pins, all, limit, more });
        }
        let c = slot.as_ref().expect("populated above");
        let end = c.limit.min(c.all.len());
        let mut visible: Vec<&SessionInfo> = c.all[..end].iter().map(|&i| &sessions[i]).collect();
        // Status grouping includes older sessions that need attention or are running (the old Inbox).
        if view.group_by == GroupBy::Status {
            let shown: HashSet<&str> = visible.iter().map(|i| i.id.as_str()).collect();
            for &idx in &c.all[end..] {
                let ses = &sessions[idx];
                if !shown.contains(ses.id.as_str()) && matches!(recent_status(s, here, &ses.id), RecentStatus::Attention | RecentStatus::Working) {
                    visible.push(ses);
                }
            }
        }
        (visible, c.more)
    });
    let servers: Vec<(String, String)> = crate::servers::registry::visible(s)
        .into_iter()
        .map(|e| (e.key().as_str().to_owned(), crate::servers::registry::label(&e.conn)))
        .collect();
    let rows: Vec<ViewRow<&SessionInfo>> = visible
        .into_iter()
        .map(|ses| {
            let project = s.project_for_session(ses).map(|p| (format!("{}\0{}", here.as_str(), p.directory), p.name.clone()));
            ViewRow {
                key: key(here.as_str(), &ses.id),
                title: crate::tabs::tab_title(&ses.title),
                updated: s.recent_page.time(ses),
                created: ses.created,
                status: recent_status(s, here, &ses.id),
                project,
                server: here.as_str().to_owned(),
                item: ses,
            }
        })
        .collect();
    (recent_view::build_groups(rows, &view, s.now_minute_ms(), &servers), more)
}

fn is_selected_session(s: &App, id: &str) -> bool {
    if s.settings_open() {
        return false;
    }
    let here = crate::servers::runtime::active(s);
    matches!(&*s.route, crate::Route::Session { id: cur, server } if server == here && s.root_of(cur) == id)
}

/// Collapsed group still keeps the currently viewed session visible (`shownRows`).
fn shown_rows<'a>(s: &App, view: &recent_view::RecentView, group: &ViewGroup<&'a SessionInfo>) -> Vec<&'a SessionInfo> {
    if !view.is_collapsed(&group.key) {
        return group.rows.iter().map(|r| r.item).collect();
    }
    group.rows.iter().filter(|r| is_selected_session(s, &r.item.id)).map(|r| r.item).collect()
}

fn hidden_group_mark(s: &App, view: &recent_view::RecentView, group: &ViewGroup<&SessionInfo>) -> Option<RecentStatus> {
    if !view.is_collapsed(&group.key) {
        return None;
    }
    let mut unread = false;
    for r in &group.rows {
        if is_selected_session(s, &r.item.id) {
            continue;
        }
        match r.status {
            RecentStatus::Attention => return Some(RecentStatus::Attention),
            RecentStatus::Unread => unread = true,
            _ => {}
        }
    }
    unread.then_some(RecentStatus::Unread)
}

/// Consolidated navigation's List view (Drafts + `PinnedArea` + grouped/sorted Recent with
/// `RecentViewMenu`).
pub(crate) fn recent_consolidated(s: &App, p: &Pal) -> El {
    let drafts = draft_tabs(s);
    let view = recent_view::effective(s);
    let (groups, more) = consolidated_groups(s);
    let nav_order = consolidated_uids_from(s, &drafts, &groups);
    let pinned_el = super::pinned_area::vertical_with_nav(s, p, false, &nav_order);
    let has_groups = groups.iter().any(|g| !g.rows.is_empty() || view.empty_groups) || more;
    let hide_avatars = view.group_by == GroupBy::Project;

    let mut list = col().key("recent-content").w_full().pb(4.0);
    if !drafts.is_empty() {
        list = list.child(drafts_section(s, p, &drafts, true, &nav_order));
    }
    if let Some(pins) = pinned_el {
        list = list.child(pins);
    }
    if has_groups {
        let here = crate::servers::runtime::active(s).clone();
        let mut lines = Vec::new();
        for g in &groups {
            let rows = shown_rows(s, &view, g);
            let collapsible = view.group_by != GroupBy::None;
            let collapsed = view.is_collapsed(&g.key);
            let count = (view.metadata && collapsible).then_some(g.rows.len());
            let mark = hidden_group_mark(s, &view, g);
            lines.push(RecentLine::Header {
                key: g.key.clone(),
                data: GroupHeader { label: g.label.clone(), count, collapsible, collapsed, mark },
            });
            let size = rows.len();
            for (i, info) in rows.iter().enumerate() {
                let shortcut = nav_order.iter().take(9).position(|u| crate::tabs::session_uid_eq(&here, &info.id, u)).map(|k| k + 1);
                lines.push(RecentLine::Session { id: info.id.clone(), pos: i + 1, size, shortcut });
            }
        }
        if more {
            lines.push(RecentLine::More);
        }
        let est = if view.metadata { TWO_LINE_H + ROW_GAP } else { ROW_H + ROW_GAP };
        list = list.child(virtual_list(p, "sidebar-recent-groups", here, lines, true, hide_avatars, est).pb(10.0));
    } else if drafts.is_empty() && crate::tabs::pins::state(s).doc.items.is_empty() {
        list = list.child(text(t!("sidebar.recent.empty")).key("recent-empty").font(UI).color(p.faint).px(6.0).py(8.0));
    }
    let viewport = col().grow(1.0).shrink().min_h(0.0);
    let scroll = session_view::scroller::scroller("recent-scroll").build::<App>(p, viewport, list);
    col().key("sidebar-recent").w_full().grow(1.0).shrink().min_h(0.0).child(scroll)
}

fn group_header(s: &App, p: &Pal, group_key: &str, g: &GroupHeader) -> El {
    let (label, count, collapsible, collapsed, mark) = (g.label.as_str(), g.count, g.collapsible, g.collapsed, g.mark);
    let trigger_key = format!("recent-view-trigger-{group_key}");
    let menu_open = s.popup.open_at(&trigger_key);
    let open_key = trigger_key.clone();
    let sliders = super::super::home::projects::icon_button(p, &trigger_key, t!("sidebar.recent.view.options"), &ic::OUTLINE_SLIDERS, menu_open)
        .focus_inset(p)
        .menu_button(trigger_key.clone(), move |s: &mut App, tx: &mut Tx| recent_view::open_menu(s, open_key.clone(), tx));
    let sliders = if menu_open { sliders } else { sliders.help(t!("sidebar.recent.view.options")) };
    let sliders = el().pin(None, Some(2.0), Some(4.0), None).child(if menu_open { sliders } else { session_view::style::hover_reveal(sliders) });

    let heading = if collapsible {
        let toggle_key = group_key.to_owned();
        let button_key = format!("recent-header-{group_key}");
        let mut btn = row()
            .key(button_key.clone())
            .role("button")
            .label(label.to_owned())
            .expanded(!collapsed)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(24.0)
            .pl(8.0)
            .pr(32.0)
            .gap(4.0)
            .center_y()
            .radius(6.0)
            .focus_inset(p)
            // Commit without `tx.instant()` so the chevron rotates smoothly over 150 ms (`CHEVRON`,
            // `recent-sessions.tsx:1222-1225`, `opencode#66265`).
            .on_press_tx(move |s: &mut App, _tx: &mut Tx| {
                recent_view::toggle_collapsed(s, &toggle_key);
            })
            // Track pointer hover on the heading button itself so hovering the sibling Group and
            // sort button keeps the heading label muted while keeping the chevron visible
            // (`packages/app/src/shell/titlebar/recent-sessions.tsx:1201`, `opencode#66265`).
            .on_hover_change({
                let key = button_key.clone();
                move |s: &mut App, inside: bool, tx: &mut Tx| {
                    tx.instant();
                    let slot = s.kernel.slots.get_mut(&HOVERED_HEADER);
                    if inside {
                        *slot = Some(key.clone());
                    } else if slot.as_deref() == Some(key.as_str()) {
                        *slot = None;
                    }
                }
            })
            .child(
                text(label.to_owned())
                    .font(UI_MED)
                    .color(if s.kernel.slots.get(&HOVERED_HEADER).as_deref() == Some(button_key.as_str()) { p.text } else { p.muted })
                    .shrink()
                    .truncate(),
            );
        if let Some(n) = count {
            btn = btn.child(text(n.to_string()).font(UI_SMALL).color(p.faint));
        }
        if let Some(m) = mark {
            let dot = if m == RecentStatus::Attention { session_view::style::Dot::Attention } else { session_view::style::Dot::Unread };
            btn = btn.child(el().key("group-dot").child(session_view::style::status_dot(p, dot, session_view::style::DOT)));
        }
        // Under Consolidated the chevron shows with the pointer over the header or the keyboard's
        // focus on the header's button, on a 150 ms fade (`recent-sessions.tsx:1222-1225`,
        // `GroupHeader`'s `hoverReveal`, opencode#66265); otherwise it always shows.
        btn.child(if s.settings.navigation_prototype() {
            super::pinned_area::group_chevron(p, !collapsed, &button_key)
        } else {
            icon(&ic::FILL_TRIANGLE_DOWN, 14.0).color(p.icon_muted).icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 }).mirror_in_rtl()
        })
    } else {
        row()
            .key(format!("recent-header-{group_key}"))
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(24.0)
            .pl(8.0)
            .pr(32.0)
            .center_y()
            .child(text(label.to_owned()).font(UI_MED).color(p.muted).shrink().truncate())
    };
    // Only the pointer lights the header (`group-hover/header`): the Group and sort button shows
    // for the header's hover or its own focus (`recent-sessions.tsx:1231`), not for focus on
    // the header's button.
    row().key(format!("recent-head-row-{group_key}")).w_full().h(24.0).center_y().hover_group_pointer().child(heading).child(sliders)
}

struct GroupHeader {
    label: String,
    count: Option<usize>,
    collapsible: bool,
    collapsed: bool,
    mark: Option<RecentStatus>,
}

/// Virtualized session list inside `recent-scroll` (using Rune's native `.virtual_rows`, matching
/// `inbox.rs`): windows against `recent-scroll` directly using real measured row heights and
/// scroll anchoring, avoiding nested `TabStrip` scrollers and their viewport-offset band bug.
fn virtual_list(
    p: &Pal,
    list_key: &'static str,
    here: opencode_kit::servers::ServerKey,
    lines: Vec<RecentLine<GroupHeader>>,
    consolidated: bool,
    hide_avatars: bool,
    estimate: f32,
) -> El {
    let n = lines.len();
    let version = super::rows::recent_lines_version(&lines);
    let lines = Rc::new(lines);
    let (keys, built, pal) = (lines.clone(), lines.clone(), *p);
    col()
        .key(list_key)
        .role("tablist")
        .label(t!("sidebar.recent.section.recent"))
        .focus_group()
        .w_full()
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            n,
            estimate,
            move |_: &App, i| keys[i].key().into(),
            move |s: &App, i| {
                let above = super::rows::recent_space_above(&built, i);
                let child = match &built[i] {
                    RecentLine::Header { key, data } => group_header(s, &pal, key, data),
                    RecentLine::Session { id, pos, size, shortcut } => {
                        session_row(s, &pal, &here, id, *pos, *size, *shortcut, consolidated, hide_avatars)
                    }
                    RecentLine::More => super::rows::ghost_button(&pal, "recent-more", t!("sidebar.inbox.showMore"), false).on_press_tx(|s: &mut App, tx: &mut Tx| {
                        tx.instant();
                        s.project_state.recent.revealed += VISIBLE;
                    }),
                };
                el().w_full().pt(above).child(child)
            },
        )
        .virtual_rows_version(version)
        .virtual_overscan(0.5, 0.25)
}

#[allow(clippy::too_many_arguments)]
fn session_row(
    s: &App,
    p: &Pal,
    here: &opencode_kit::servers::ServerKey,
    id: &str,
    pos: usize,
    size: usize,
    shortcut: Option<usize>,
    consolidated: bool,
    hide_avatars: bool,
) -> El {
    let Some(info) = s.session(id) else {
        return el().key(format!("t-{id}")).w_full().h(ROW_H);
    };
    let target = Target::on(here, id, Spot::Row);
    let muted = preferences::muted(here, id);
    let view = recent_view::current(s);
    let subtitle = (consolidated && !muted)
        .then(|| recent_view::meta_label(view, recent_status(s, here, id), info.created, s.recent_page.time(info), s.now_minute_ms()))
        .flatten();
    let row_data = super::rows::RecentTabRow {
        info,
        pos,
        size,
        shortcut,
        active: is_selected_session(s, id),
        marked: s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target),
        muted,
        raw_mark: status(s, id, false),
        mark: status(s, id, muted),
        subtitle,
        editor: crate::session_menu_view::field(s, p, &target, UI_MED),
        dragging: crate::view::tab_strip::is_dragging_tab(s, here, id, false),
        hide_avatar: hide_avatars,
        show_hints: crate::tab_hints::shown(s),
    };
    let (server, menu_id) = (here.clone(), id.to_owned());
    super::rows::recent_tab_row(s, p, row_data, move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
        open_menu(s, &server, &menu_id, None, consolidated, press, tx)
    })
}

/// Reorderable pinned rows in `Organize::Recent` (`TabStrip` handles drag reorder).
fn pinned_strip(s: &App, p: &Pal, strip_key: &str, sessions: &[&SessionInfo], pins: Vec<String>, nav_order: &[String]) -> El {
    let here = crate::servers::runtime::active(s).clone();
    let selected = match &*s.route {
        crate::Route::Session { id, server } if *server == here && !s.settings_open() => Some(s.root_of(id).to_owned()),
        _ => None,
    };
    let show_hints = crate::tab_hints::shown(s);
    let items = sessions.iter().enumerate().map(|(index, info)| {
        let target = Target::on(&here, &info.id, Spot::Row);
        let muted = preferences::muted(&here, &info.id);
        let raw_mark = status(s, &info.id, false);
        let shortcut = nav_order.iter().take(9).position(|u| crate::tabs::session_uid_eq(&here, &info.id, u)).map(|i| i + 1);
        let mut item = TabItem::new(info.id.as_str(), crate::tabs::tab_title(&info.title))
            .status(status(s, &info.id, muted))
            .closable(false)
            .marked(s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target))
            .avatar(crate::icons::tab_badge(s, p, s.project_for_session(info), &info.title, shortcut, show_hints));
        let editing = if let Some(field) = crate::session_menu_view::field(s, p, &target, UI_MED) {
            item = item.editor(field);
            true
        } else {
            false
        };
        let busy = editing || s.gestures.tab_drag.dragging() == Some(index) || crate::view::tab_strip::is_dragging_tab(s, &here, &info.id, false);
        let dim_hint = show_hints && shortcut.is_none() && !busy;
        let (id, server, count) = (info.id.clone(), here.clone(), sessions.len());
        item.decorate(move |slot, _| {
            let slot = if muted { super::pins::marked_slot(slot, super::pins::muted_mark(p), raw_mark) } else { slot };
            let slot = if dim_hint { slot.layer_opacity(0.38) } else { slot };
            slot.non_closable_tab::<App>().on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
                open_menu(s, &server, &id, Some((index, count)), false, press, tx)
            })
        })
    });
    let server = here.as_str().to_owned();
    let strip = TabStrip::new(strip_key, TabOrientation::Vertical)
        .words(crate::view::tab_strip::tab_words())
        .tabs(items)
        .active(selected.as_deref())
        .fill(p.bg_deep)
        .close_icon(&ic::XMARK_SMALL)
        .busy_indicator(|k| session_view::style::tab_busy_glyph(k, 14.0))
        .label(t!("sidebar.recent.pinned"))
        .on_select(|s: &mut App, id, tx| s.open(id, tx))
        .on_hover(|s: &mut App, id, inside, _| {
            if inside {
                s.prefetch_session(id);
            }
        })
        .select_on_drag_start(!session_view::style::touch_controls())
        .drag_state(&s.gestures.tab_drag, |s: &mut App| &mut s.gestures.tab_drag)
        .on_reorder(move |s: &mut App, r, _| {
            let visible: Vec<String> = pins.iter().map(|id| key(&server, id)).collect();
            s.project_state.recent.reorder(&visible, r.from, r.to);
        });
    let h = rune::memo::layout_with(&format!("{strip_key}-list"), |r| r[3]).unwrap_or(sessions.len() as f32 * (ROW_H + ROW_GAP));
    col().key(format!("{strip_key}-box")).w_full().h(h).child(strip.build(crate::palette::kit(p)))
}

/// A row's mark, as a side tab's (`useSessionTabAvatarState`); a muted session shows no unread
/// dot (`recentRowUnread`).
fn status(s: &App, id: &str, muted: bool) -> Option<TabItemStatus> {
    Some(match s.tab_status(id)? {
        crate::TabStatus::Busy => TabItemStatus::Busy,
        crate::TabStatus::Attention => TabItemStatus::Attention,
        crate::TabStatus::Unread if muted => return None,
        crate::TabStatus::Unread => TabItemStatus::Unread,
        crate::TabStatus::Failed => TabItemStatus::Failed,
    })
}

/// A row's menu (`RecentSessionTab`'s `menu`).
fn open_menu(
    s: &mut App,
    server: &opencode_kit::servers::ServerKey,
    id: &str,
    pinned: Option<(usize, usize)>,
    consolidated: bool,
    press: rune::PointerPress,
    tx: &mut Tx,
) {
    // `recent-sessions.tsx:1339-1372` (opencode#66576): Rename, Pin/Unpin, Mark read/unread, Mute,
    // Hide, (Move up/down when pinned), ---, Copy >, Export…, ---, Archive, Delete….
    crate::session_menu::hydrate(s);
    let target = Target::on(server, id, Spot::Row);
    let read = crate::session_menu::lines(s, &target).into_iter().find_map(|line| match line {
        crate::session_menu::Line::Item(i) if matches!(i.id, "read" | "unread") => Some(Item::new(i.id, i.title)),
        _ => None,
    });
    let regenerating = s.kernel.slots.get(&crate::session_menu::MENUS).generating(server, id);
    let subagent = crate::servers::runtime::with_server(s, server, |s| s.session(id).is_some_and(|i| i.parent.is_some())).unwrap_or(false);
    let copy_sub = crate::session_menu::copy::submenu(s, server, id);
    let mut menu = Menu::new(t!("command.category.session"))
        .item(Item::new("rename", t!("common.rename")).enabled(!regenerating))
        .item(Item::new("regenerate-title", t!("common.regenerateTitle")).enabled(!subagent && !regenerating));
    if consolidated {
        for line in crate::tabs::pins::menu_lines(s, server, id) {
            menu = match line {
                crate::session_menu::Line::Extra(i) => menu.item(i),
                crate::session_menu::Line::Sub { id, title, menu: sub } => menu.submenu(id, title, sub),
                crate::session_menu::Line::Sep => menu.separator(),
                crate::session_menu::Line::Item(i) => menu.item(Item::new(i.id, i.title).enabled(i.enabled).danger(i.danger)),
            };
        }
    } else {
        menu = match pinned {
            None => menu.item(Item::new("pin", t!("sidebar.recent.pin"))),
            Some(_) => menu.item(Item::new("unpin", t!("sidebar.recent.unpin"))),
        };
    }
    let muted = preferences::muted(server, id);
    menu = menu
        .items(read)
        .item(Item::new("mute", if muted { t!("sidebar.recent.unmute") } else { t!("sidebar.recent.mute") }))
        .item(Item::new("hide", t!("sidebar.recent.hide")));
    if !consolidated
        && let Some((at, count)) = pinned
    {
        menu = menu
            .separator()
            .item(Item::new("up", t!("sidebar.recent.moveUp")).enabled(at > 0))
            .item(Item::new("down", t!("sidebar.recent.moveDown")).enabled(at + 1 < count));
    }
    menu = menu.separator();
    if let Some(crate::session_menu::Line::Sub { id: sub_id, title, menu: sub }) = copy_sub {
        menu = menu.submenu(sub_id, title, sub);
    }
    menu = menu
        .item(Item::new("export", format!("{}\u{2026}", t!("common.export"))).enabled(!s.exporting(server, id)))
        .separator()
        .item(Item::new("archive", t!("common.archive")))
        .item(Item::new("delete", format!("{}\u{2026}", t!("common.delete"))).danger(true));
    s.finish_rename(true);
    s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = Some(target.clone());
    tx.instant();
    let pin = key(server.as_str(), id);
    let (srv, sid) = (server.clone(), id.to_owned());
    popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
        s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = None;
        tx.instant();
        let Some(picked) = picked else { return };
        if consolidated && crate::tabs::pins::run_menu(s, &srv, &sid, picked) {
            return;
        }
        let visible = || pinned_keys(s);
        match picked {
            "pin" => s.project_state.recent.pin(pin),
            "unpin" => s.project_state.recent.unpin(&pin),
            dir @ ("up" | "down") => {
                let visible = visible();
                s.project_state.recent.shift(&visible, &pin, dir == "up");
            }
            "mute" => preferences::update(s, Kind::Muted, &target.server, &target.id, !muted),
            "hide" => preferences::update(s, Kind::Hidden, &target.server, &target.id, true),
            "archive" => {
                let id = target.id.clone();
                s.archive_session(&id, tx);
            }
            other => crate::session_menu::run(s, &target, other, tx),
        }
    });
}

/// The open draft and every other draft tab still holding content, newest first — matching
/// Inbox's `draft_ids` (`inbox.tsx` `drafts`, `opencode#65525`).
///
/// Official `packages/app/src/shell/titlebar/recent-sessions.tsx` has no drafts section because its
/// tab strip keeps draft tabs visible; in Rune's Recent / Consolidated List sidebar there is no tab
/// strip, so unsent drafts would otherwise be unreachable without blind `Ctrl+Tab` cycling.
fn draft_tabs(s: &App) -> Vec<&crate::tabs::Tab> {
    crate::view::inbox::draft_ids(s)
        .into_iter()
        .filter_map(|id| s.tabs.iter().find(|t| t.is_draft() && t.id == id))
        .collect()
}

/// The Drafts group shown above Pinned and Recent while any draft is open or holds content.
fn drafts_section(s: &App, p: &Pal, drafts: &[&crate::tabs::Tab], consolidated: bool, nav_order: &[String]) -> El {
    col()
        .key("recent-drafts")
        .role("group")
        .label(t!("sidebar.inbox.section.drafts"))
        .w_full()
        .gap(8.0)
        .pb(10.0)
        .child(section_title(p, "recent-drafts-title", t!("sidebar.inbox.section.drafts")))
        .child(drafts_strip(s, p, drafts, consolidated, nav_order))
}

/// Vertical side-tab strip for unsent drafts: first non-empty line (or "New session") as title,
/// pencil/shortcut leading face, hover close button, and right-click Discard draft menu.
fn drafts_strip(s: &App, p: &Pal, drafts: &[&crate::tabs::Tab], consolidated: bool, nav_order: &[String]) -> El {
    let here = crate::servers::runtime::active(s);
    let selected = match &*s.route {
        crate::Route::Draft(id) if !s.settings_open() => Some(id.as_str()),
        _ => None,
    };
    let show_hints = crate::tab_hints::shown(s);
    let view = recent_view::current(s);
    let items = drafts.iter().map(|tab| {
        let uid = tab.uid();
        let active_tab = selected == Some(uid.as_str());
        let shortcut = nav_order.iter().take(9).position(|u| u == &uid).map(|i| i + 1);
        let title = crate::tabs::draft_title(s.draft_text(&tab.id).as_deref());
        let mut item = TabItem::new(uid.clone(), title).closable(true);
        item = match shortcut {
            Some(n) => item.avatar(crate::view::tab_strip::draft_avatar(p, active_tab, n, show_hints)),
            None => item.icon(&crate::view::tab_strip::DRAFT_PENCIL),
        };
        if consolidated && view.metadata {
            let project = if tab.server == *here { s.project_at(&tab.directory) } else { s.checkout.project(&tab.server, &tab.id) };
            let name = project_or_dir(project, &tab.directory);
            if !name.is_empty() {
                item = item.subtitle(name);
            }
        }
        let target = Target::on(&tab.server, &tab.id, Spot::Row);
        let renaming = match crate::session_menu_view::field(s, p, &target, UI_MED) {
            Some(field) => { item = item.editor(field); true }
            None => crate::view::tab_strip::is_renaming_tab(s, &tab.server, &tab.id, true),
        };
        let dim_hint = show_hints && shortcut.is_none() && !renaming && !crate::view::tab_strip::is_dragging_tab(s, &tab.server, &tab.id, true);
        let menu_uid = uid;
        item.decorate(move |slot, _| {
            let slot = if dim_hint { slot.layer_opacity(0.38) } else { slot };
            slot.on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
                open_draft_menu(s, &menu_uid, press, tx)
            })
        })
    });
    let strip_key = "recent-draft-tabs";
    let strip = TabStrip::new(strip_key, TabOrientation::Vertical)
        .words(crate::view::tab_strip::tab_words())
        .tabs(items)
        .active(selected)
        .fill(p.bg_deep)
        .close_icon(&ic::XMARK_SMALL)
        .busy_indicator(|k| session_view::style::tab_busy_glyph(k, 14.0))
        .label(t!("sidebar.inbox.section.drafts"))
        .on_select(|s: &mut App, id, tx| s.select_tab(id, tx))
        .on_close(|s: &mut App, id, tx| s.close_tab(id, tx))
        .select_on_drag_start(!session_view::style::touch_controls());
    let row_h = if consolidated && view.metadata { 48.0 } else { 31.0 };
    let h = rune::memo::layout_with(&format!("{strip_key}-list"), |r| r[3]).unwrap_or(drafts.len() as f32 * row_h);
    col().key(format!("{strip_key}-box")).w_full().h(h).child(strip.build(crate::palette::kit(p)))
}

fn open_draft_menu(s: &mut App, uid: &str, press: rune::PointerPress, tx: &mut Tx) {
    let uid = uid.to_owned();
    tx.instant();
    popup::open(
        s,
        Menu::new(t!("sidebar.inbox.section.drafts")).item(Item::new("discard", t!("sidebar.inbox.discardDraft"))),
        press,
        tx,
        move |s: &mut App, picked, tx| {
            if picked == Some("discard") {
                tx.instant();
                s.close_tab(&uid, tx);
            }
        },
    );
}

/// The pins the list shows, in order: the server's, unarchived.
fn pinned_keys(s: &App) -> Vec<String> {
    let here = crate::servers::runtime::active(s).as_str().to_owned();
    partition(s).0.iter().map(|i| key(&here, &i.id)).collect()
}
