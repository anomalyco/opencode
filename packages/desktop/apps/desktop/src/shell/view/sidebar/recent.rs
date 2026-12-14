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

use std::collections::{HashSet, VecDeque};
use std::rc::Rc;

use rune_kit::shell::{TabItem, TabItemStatus, TabOrientation, TabStrip};

mod drafts;
use drafts::{draft_tabs, drafts_section};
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

const CACHE_CAP: usize = 8;
type CellVer = (u64, u64);
type StampKey = (CellVer, CellVer, CellVer, u64, i64);
struct PartitionCached { server: opencode_kit::servers::ServerKey, key: StampKey, pinned: Vec<usize>, visible: Vec<usize>, more: bool }
struct ConsolidatedCached { server: opencode_kit::servers::ServerKey, key: StampKey, pins: Option<CellVer>, all: Vec<usize>, limit: usize, more: bool }

thread_local! {
    static PARTITION_CACHE: std::cell::RefCell<VecDeque<PartitionCached>> = const { std::cell::RefCell::new(VecDeque::new()) };
    static CONSOLIDATED_CACHE: std::cell::RefCell<VecDeque<ConsolidatedCached>> = const { std::cell::RefCell::new(VecDeque::new()) };
}

fn lru_get_or<'a, T>(q: &'a mut VecDeque<T>, hit: impl Fn(&T) -> bool, same: impl Fn(&T) -> bool, build: impl FnOnce() -> T) -> &'a T {
    if let Some(p) = q.iter().position(hit) { if p + 1 != q.len() && let Some(v) = q.remove(p) { q.push_back(v); } } else {
        if let Some(p) = q.iter().position(same) { q.remove(p); }
        if q.len() >= CACHE_CAP { q.pop_front(); }
        q.push_back(build());
    }
    q.back().expect("populated above")
}

/// Touches non-cost `Tracked` dependencies up front so cache hits keep enclosing regions subscribed
/// while ignoring pure `SessionInfo.cost` and `recent_page` writes (structural session and recency
/// changes enter via `sidebar_sessions_stamp` in `sidebar::region_inputs`).
fn stamp_key(s: &App) -> StampKey {
    let _ = &s.project_state.recent;
    (crate::session_cost::sessions_structural_version(s), (rune::Tracked::id(&s.recent_page), rune::Tracked::version(&s.recent_page)),
        (s.project_state.state_id(), s.project_state.state_version()), preferences::current_generation(), s.now_minute_ms())
}

fn sort_and_window(s: &App, sessions: &[SessionInfo], indices: &mut [usize], now_min: i64) -> (usize, bool) {
    let recent_page = rune::Tracked::untracked(&s.recent_page);
    indices.sort_by_key(|&i| (std::cmp::Reverse(recent_page.time(&sessions[i])), sessions[i].id.as_str()));
    let cutoff = now_min - WINDOW_MS;
    let in_window = indices.iter().position(|&i| recent_page.time(&sessions[i]) < cutoff).unwrap_or(indices.len());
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
    let sessions: &[SessionInfo] = rune::Tracked::untracked(&s.sessions);
    PARTITION_CACHE.with_borrow_mut(|q| {
        let c = lru_get_or(q, |c| c.server == *here && c.key == stamp, |c| c.server == *here, || {
            let shown = |i: &SessionInfo| !preferences::hidden(here, &i.id);
            let pinned: Vec<usize> = s.project_state.recent.pins.iter()
                .filter_map(|k| super::state::split(k))
                .filter(|(server, _)| *server == here.as_str())
                .filter_map(|(_, id)| if sessions.len() >= crate::session_catalog::THRESHOLD {
                    s.kernel.slots.untracked(&crate::session_catalog::CATALOG).lookup_index_untracked(&s.sessions, id, crate::session_cost::sessions_catalog_epochs(s))
                } else { sessions.iter().position(|x| x.id == id) })
                .filter(|&i| !sessions[i].is_archived() && shown(&sessions[i]))
                .collect();
            let mut visible: Vec<usize> = sessions.iter().enumerate()
                .filter(|(_, i)| i.parent.is_none() && !i.is_archived() && !crate::view::is_automation(&i.title)
                    && !pinned.iter().any(|&p| sessions[p].id == i.id) && shown(i))
                .map(|(idx, _)| idx)
                .collect();
            let (limit, more) = sort_and_window(s, sessions, &mut visible, stamp.4);
            visible.truncate(limit); visible.shrink_to_fit();
            PartitionCached { server: here.clone(), key: stamp, pinned, visible, more }
        });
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

/// Visible entries for `Organize::Recent` in rendered order: `(draft_uids, pinned_ids, recent_ids)`.
pub(super) fn recent_entries(s: &App) -> (Vec<String>, Vec<String>, Vec<String>) {
    let drafts = draft_tabs(s).into_iter().map(crate::tabs::Tab::uid).collect();
    let (pinned, recent, _) = partition(s);
    (
        drafts,
        pinned.into_iter().map(|i| i.id.to_string()).collect(),
        recent.into_iter().map(|i| i.id.to_string()).collect(),
    )
}

/// Visible session and draft UIDs for `Organize::Recent` (`App::nav_order()`).
pub(crate) fn recent_visible_uids(s: &App) -> Vec<String> {
    let here = crate::servers::runtime::active(s);
    let drafts = draft_tabs(s);
    let (pinned, recent, _) = partition(s);
    recent_uids_from(here, &drafts, &pinned, &recent)
}

/// Renders the Drafts section while keeping `RESTORE` and `s.composer` untracked (draft
/// presence/titles enter `sidebar::region_inputs` via `inbox::restore_stamp`).
fn drafts_section_isolated(s: &App, p: &Pal, drafts: &[&crate::tabs::Tab], consolidated: bool, nav_order: &[String]) -> El {
    let _ = (&*s.source, &*s.route, s.settings_open(), crate::tab_hints::shown(s), recent_view::current(s), super::selection::is_active(s), &*s.projects, &**s.checkout.tracked(), s.kernel.slots.get(&crate::session_menu::MENUS));
    let _paused = rune::tracked::Paused::new();
    drafts_section(s, p, drafts, consolidated, nav_order)
}

/// The Recent list in `Organize::Recent`.
pub(crate) fn recent(s: &App, p: &Pal) -> El {
    let here = crate::servers::runtime::active(s);
    let drafts = draft_tabs(s);
    let (pinned, recent, more) = partition(s);
    let nav_order = recent_uids_from(here, &drafts, &pinned, &recent);
    let mut list = col().key("recent-content").w_full().pb(4.0);
    if !drafts.is_empty() {
        list = list.child(drafts_section_isolated(s, p, &drafts, false, &nav_order));
    }
    if !pinned.is_empty() {
        let ids: Vec<String> = pinned.iter().map(|i| i.id.to_string()).collect();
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
            lines.push(RecentLine::session(None, info.id.to_string(), i + 1, size, shortcut));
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
    if drafts.is_empty() && pinned.is_empty() && recent.is_empty() && !more && !(s.live() && crate::launch::waiting(s)) {
        list = list.child(text(t!("sidebar.recent.empty")).key("recent-empty").font(UI).color(p.faint).px(6.0).py(8.0));
    }
    let scroll = session_view::scroller::scroller("recent-scroll").build::<App>(p, super::rows::recent_viewport(s), list);
    col().key("sidebar-recent").w_full().grow(1.0).shrink().min_h(0.0).child(scroll)
}

/// The Recent group header button currently under the pointer (not its Group and sort button),
/// so only hovering the heading button brightens the label (`recent-sessions.tsx:1201`, `opencode#66265`).
pub(crate) static HOVERED_HEADER: opencode_kernel::Slot<Option<String>> = opencode_kernel::Slot::new();

/// Explicit hover-header transition: returns `Some(next)` only when `HOVERED_HEADER` changes.
fn next_hovered_header(cur: Option<&str>, key: &str, inside: bool) -> Option<Option<String>> {
    match (inside, cur == Some(key)) {
        (true, false) => Some(Some(key.to_owned())),
        (false, true) => Some(None),
        _ => None,
    }
}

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

/// Visible entries for Consolidated List in rendered order: `(draft_uids, recent_session_ids)`.
pub(super) fn consolidated_entries(s: &App) -> (Vec<String>, Vec<String>) {
    let drafts = draft_tabs(s).into_iter().map(crate::tabs::Tab::uid).collect();
    let view = recent_view::effective(s);
    let (groups, _) = consolidated_groups(s);
    let mut recent = Vec::new();
    for g in &groups {
        for ses in shown_rows(s, &view, g) {
            let id = ses.id.to_string();
            if !recent.contains(&id) {
                recent.push(id);
            }
        }
    }
    (drafts, recent)
}

/// Visible session and draft UIDs for Consolidated List (`App::nav_order()`).
pub(crate) fn consolidated_list_visible_uids(s: &App) -> Vec<String> {
    let drafts = draft_tabs(s);
    let (groups, _) = consolidated_groups(s);
    consolidated_uids_from(s, &drafts, &groups)
}

pub(super) fn recent_status(s: &App, here: &opencode_kit::servers::ServerKey, id: &str) -> RecentStatus {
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
    let sessions: &[SessionInfo] = rune::Tracked::untracked(&s.sessions);
    let (visible, more) = CONSOLIDATED_CACHE.with_borrow_mut(|q| {
        let c = lru_get_or(q, |c| c.server == *here && c.key == stamp && c.pins == pins, |c| c.server == *here, || {
            let mut all: Vec<usize> = sessions.iter().enumerate()
                .filter(|(_, i)| i.parent.is_none() && !i.is_archived() && !crate::view::is_automation(&i.title)
                    && !preferences::hidden(here, &i.id) && !crate::tabs::pins::holds_session(s, here, &i.id))
                .map(|(idx, _)| idx)
                .collect();
            let (limit, more) = sort_and_window(s, sessions, &mut all, stamp.4);
            all.shrink_to_fit();
            ConsolidatedCached { server: here.clone(), key: stamp, pins, all, limit, more }
        });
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
    let recent_page = rune::Tracked::untracked(&s.recent_page);
    let rows: Vec<ViewRow<&SessionInfo>> = visible
        .into_iter()
        .map(|ses| {
            let project = s.project_for_session(ses).map(|p| (format!("{}\0{}", here.as_str(), p.directory), p.name.clone()));
            ViewRow {
                key: key(here.as_str(), &ses.id),
                title: crate::tabs::tab_title(&ses.title),
                updated: recent_page.time(ses),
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
        list = list.child(drafts_section_isolated(s, p, &drafts, true, &nav_order));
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
                lines.push(RecentLine::session(Some(&g.key), info.id.to_string(), i + 1, size, shortcut));
            }
        }
        if more {
            lines.push(RecentLine::More);
        }
        let est = if view.metadata { TWO_LINE_H + ROW_GAP } else { ROW_H + ROW_GAP };
        list = list.child(virtual_list(p, "sidebar-recent-groups", here, lines, true, hide_avatars, est).pb(10.0));
    } else if drafts.is_empty() && crate::tabs::pins::state(s).doc.items.is_empty() && !(s.live() && crate::launch::waiting(s)) {
        list = list.child(text(t!("sidebar.recent.empty")).key("recent-empty").font(UI).color(p.faint).px(6.0).py(8.0));
    }
    let scroll = session_view::scroller::scroller("recent-scroll").build::<App>(p, super::rows::recent_viewport(s), list);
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
            .on_press(move |s: &mut App, _tx: &mut Tx| {
                recent_view::toggle_collapsed(s, &toggle_key);
            })
            // Track pointer hover on the heading button itself so hovering the sibling Group and
            // sort button keeps the heading label muted while keeping the chevron visible
            // (`packages/app/src/shell/titlebar/recent-sessions.tsx:1201`, `opencode#66265`).
            .on_hover_change({
                let key = button_key.clone();
                move |s: &mut App, inside: bool, tx: &mut Tx| {
                    let next = next_hovered_header(s.kernel.slots.untracked(&HOVERED_HEADER).as_deref(), &key, inside);
                    if let Some(next) = next {
                        *s.kernel.slots.get_mut(&HOVERED_HEADER) = next;
                        tx.instant();
                    } else {
                        tx.live_only();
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
                    RecentLine::Session { vkey, id, pos, size, shortcut } => {
                        session_row(s, &pal, &here, vkey, id, *pos, *size, *shortcut, consolidated, hide_avatars)
                    }
                    RecentLine::More => super::rows::ghost_button(&pal, "recent-more", t!("sidebar.inbox.showMore"), false).on_press(|s: &mut App, tx: &mut Tx| {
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
    vkey: &str,
    id: &str,
    pos: usize,
    size: usize,
    shortcut: Option<usize>,
    consolidated: bool,
    hide_avatars: bool,
) -> El {
    let Some(info) = s.session_untracked(id) else {
        return el().key(format!("t-{id}")).w_full().h(ROW_H);
    };
    let target = Target::on(here, id, Spot::Row);
    let muted = preferences::muted(here, id);
    let view = recent_view::current(s);
    let subtitle = (consolidated && !muted)
        .then(|| recent_view::meta_label(view, recent_status(s, here, id), info.created, rune::Tracked::untracked(&s.recent_page).time(info), s.now_minute_ms()))
        .flatten();
    let active = is_selected_session(s, id);
    let marked = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target);
    let raw_mark = status(s, id, false);
    let mark = status(s, id, muted);
    let editor = crate::session_menu_view::field(s, p, &target, UI_MED);
    let show_hints = crate::tab_hints::shown(s);
    let selection_key = format!("recent:{}", key(here.as_str(), id));
    let build = |editor: Option<El>, subtitle: Option<String>, selection_key: String| {
        let row_data = super::rows::RecentTabRow {
            vkey,
            info,
            pos,
            size,
            shortcut,
            active,
            marked,
            muted,
            raw_mark,
            mark,
            subtitle,
            editor,
            hide_avatar: hide_avatars,
            show_hints,
            selection_key,
        };
        let (server, menu_id) = (here.clone(), id.to_owned());
        super::rows::recent_tab_row(s, p, row_data, move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
            open_menu(s, &server, &menu_id, None, consolidated, press, tx)
        })
    };
    if editor.is_some() {
        return build(editor, subtitle, selection_key);
    }
    let _ = &*s.appearance_state.icons;
    let multi_selected = super::selection::is_selected(s, &selection_key);
    let project_key = s.project_for_session(info).map(|pr| {
        (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
    });
    let row_ver = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons)),
            (here.as_str(), vkey, id, &*info.title, project_key, subtitle.as_deref()),
            (pos, size, shortcut, active, marked, multi_selected),
            (muted, raw_mark, mark, hide_avatars, show_hints, consolidated),
        )
            .hash(&mut h);
        h.finish()
    };
    rune::memo(format!("t-{id}"), row_ver, || build(None, subtitle, selection_key))
}

/// Reorderable pinned rows in `Organize::Recent` (`TabStrip` handles drag reorder).
fn pinned_strip(s: &App, p: &Pal, strip_key: &str, sessions: &[&SessionInfo], pins: Vec<String>, nav_order: &[String]) -> El {
    let here = crate::servers::runtime::active(s).clone();
    let selected = match &*s.route {
        crate::Route::Session { id, server } if *server == here && !s.settings_open() => Some(s.root_of(id).to_owned()),
        _ => None,
    };
    let show_hints = crate::tab_hints::shown(s);
    let sel_on = super::selection::enabled(s);
    let sel_mod = super::selection::mod_held(s);
    let sel_active = super::selection::is_active(s);
    let items = sessions.iter().enumerate().map(|(index, info)| {
        let target = Target::on(&here, &info.id, Spot::Row);
        let muted = preferences::muted(&here, &info.id);
        let raw_mark = status(s, &info.id, false);
        let shortcut = nav_order.iter().take(9).position(|u| crate::tabs::session_uid_eq(&here, &info.id, u)).map(|i| i + 1);
        let sel_key = format!("recent:{}", key(here.as_str(), &info.id));
        let multi_selected = sel_on && super::selection::is_selected(s, &sel_key);
        let mut item = TabItem::new(info.id.as_str(), crate::tabs::tab_title(&info.title))
            .status(status(s, &info.id, muted))
            .closable(false)
            .marked(s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target) || multi_selected)
            .avatar(crate::icons::tab_badge(s, p, s.project_for_session(info), &info.title, shortcut, show_hints));
        if let Some(field) = crate::session_menu_view::field(s, p, &target, UI_MED) {
            item = item.editor(field);
        }
        let (id, server, count) = (info.id.clone(), here.clone(), sessions.len());
        item.decorate(move |slot, _| {
            let slot = if muted { super::pins::marked_slot(slot, super::pins::muted_mark(p), raw_mark) } else { slot };
            let slot = if sel_mod { slot.press_on_down() } else { slot };
            slot.non_closable_tab::<App>().on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
                if super::selection::handle_context_menu(s, &sel_key, press, tx) {
                    return;
                }
                open_menu(s, &server, &id, Some((index, count)), false, press, tx);
            })
        })
    });
    let server = here.as_str().to_owned();
    let select_server = server.clone();
    let mut strip = TabStrip::new(strip_key, TabOrientation::Vertical)
        .words(crate::view::tab_strip::tab_words())
        .tabs(items)
        .active(selected.as_deref())
        .fill(p.bg_deep)
        .close_icon(&ic::XMARK_SMALL)
        .busy_indicator(|k| session_view::style::tab_busy_glyph(k, 14.0))
        .label(t!("sidebar.recent.pinned"))
        .on_select(move |s: &mut App, id, tx| {
            if super::selection::handle_press(s, &format!("recent:{}", key(&select_server, id)), tx) {
                return;
            }
            s.open(id, tx);
        })
        .on_hover(|s: &mut App, id, inside, tx| {
            tx.live_only();
            s.hover_prefetch(id, inside, tx);
        })
        .select_on_drag_start(!session_view::style::touch_controls() && !sel_active)
        .on_reorder(move |s: &mut App, r, _| {
            let visible: Vec<String> = pins.iter().map(|id| key(&server, id)).collect();
            s.project_state.recent.reorder(&visible, r.from, r.to);
        });
    if !sel_mod {
        strip = strip.drag_state(&s.gestures.tab_drag, |s: &mut App| &mut s.gestures.tab_drag);
    }
    let h = rune::memo::layout_with(&format!("{strip_key}-list"), |r| r[3]).unwrap_or(sessions.len() as f32 * (ROW_H + ROW_GAP));
    col().key(format!("{strip_key}-box")).w_full().h(h).child(strip.build(&crate::palette::kit(p)))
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
        if consolidated && crate::tabs::pins::run_menu(s, &srv, &sid, picked, tx) {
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

/// The pins the list shows, in order: the server's, unarchived.
fn pinned_keys(s: &App) -> Vec<String> {
    let here = crate::servers::runtime::active(s).as_str().to_owned();
    partition(s).0.iter().map(|i| key(&here, &i.id)).collect()
}
