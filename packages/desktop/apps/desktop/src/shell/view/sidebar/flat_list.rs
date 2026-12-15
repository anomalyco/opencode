//! Unified flat sidebar (Phase 1): header row, "+ New Conversation", flat session list
//! across all projects (Running / Unread / Idle), and pinned bottom Settings + server selector.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_i18n::t;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_servers::health::Indicator;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _};
use opencode_ui::style::activity_ring;
use rune::{Align, Color, El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use session_view::style::{DOT, Dot, status_dot};

use super::{GAP_ROOM, INSET_END, INSET_START};
use crate::{App, TabStatus};

const STORAGE_NS: &str = "opencode.global.dat";
const LAST_VIEWED_KEY: &str = "antigravitySidebar.lastViewed";
const SCROLL_KEY: &str = "antigravity-sidebar-scroll";
const SERVER_MENU_KEY: &str = "antigravity-server-menu";

const HEADER_TITLE: TextStyle = TextStyle::new(14.0, 600.0).lh(20.0).tracking(-0.04);
const SECTION_TITLE: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);
const ROW_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(18.0).tracking(-0.04);
const ROW_TIME: TextStyle = TextStyle::new(11.5, 400.0).lh(16.0);
const BTN_TEXT: TextStyle = TextStyle::new(13.0, 500.0).lh(18.0).tracking(-0.04);

#[derive(Default)]
struct LastViewedInner {
    loaded: bool,
    version: u64,
    timestamps: HashMap<String, i64>,
}

#[derive(Default)]
pub(crate) struct LastViewedStore(RefCell<LastViewedInner>);

pub(crate) static LAST_VIEWED: opencode_kernel::Slot<LastViewedStore> = opencode_kernel::Slot::new();

impl LastViewedInner {
    fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        if let Some(raw) = crate::storage::text(STORAGE_NS, LAST_VIEWED_KEY)
            && let Ok(parsed) = serde_json::from_str::<HashMap<String, i64>>(&raw)
        {
            self.timestamps = parsed;
        }
    }

    fn save(&self) {
        if let Ok(encoded) = serde_json::to_string(&self.timestamps) {
            crate::storage::set(STORAGE_NS, LAST_VIEWED_KEY, encoded);
        }
    }
}

impl LastViewedStore {
    pub(crate) fn version(&self) -> u64 {
        self.0.borrow().version
    }

    pub(crate) fn seed_if_missing(&self, id: &str, updated: i64) -> (i64, bool) {
        let mut inner = self.0.borrow_mut();
        inner.ensure_loaded();
        if let Some(&ts) = inner.timestamps.get(id) {
            return (ts, false);
        }
        inner.timestamps.insert(id.to_owned(), updated);
        (updated, true)
    }

    pub(crate) fn flush(&self) {
        self.0.borrow().save();
    }

    pub(crate) fn mark_viewed(&self, id: &str, ts: i64) {
        let mut inner = self.0.borrow_mut();
        inner.ensure_loaded();
        let prev = inner.timestamps.get(id).copied().unwrap_or(0);
        if ts > prev {
            inner.timestamps.insert(id.to_owned(), ts);
            inner.version = inner.version.wrapping_add(1);
            inner.save();
        }
    }

    pub(crate) fn mark_unread(&self, id: &str) {
        let mut inner = self.0.borrow_mut();
        inner.ensure_loaded();
        inner.timestamps.insert(id.to_owned(), 0);
        inner.version = inner.version.wrapping_add(1);
        inner.save();
    }
}

pub(super) fn last_viewed_version(s: &App) -> u64 {
    s.kernel.slots.untracked(&LAST_VIEWED).version()
}

/// Syncs `last_viewed` for the currently active session so opening it clears its Unread dot.
fn sync_active_viewed(s: &App) {
    let Some(active_id) = s.active_session_id() else { return };
    let sessions: &[SessionInfo] = rune::Tracked::untracked(&s.sessions);
    let Some(ses) = sessions.iter().find(|i| i.id.as_str() == active_id) else { return };
    let ts = ses.updated.max(s.now_minute_ms());
    s.kernel.slots.untracked(&LAST_VIEWED).mark_viewed(active_id, ts);
}

fn short_relative_time(updated_ms: i64, now_ms: i64) -> String {
    let diff_s = (now_ms.saturating_sub(updated_ms) / 1000).max(0);
    if diff_s < 60 {
        return "now".to_owned();
    }
    let mins = diff_s / 60;
    if mins < 60 {
        return format!("{mins}m");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours}h");
    }
    let days = hours / 24;
    if days < 14 {
        return format!("{days}d");
    }
    let weeks = days / 7;
    format!("{weeks}w")
}

fn project_tooltip(s: &App, ses: &SessionInfo) -> String {
    if let Some(proj) = s.project_for_session(ses) {
        if !proj.name.is_empty() {
            return proj.name.clone();
        }
    }
    let dir = ses.directory.as_str();
    dir.rsplit(['/', '\\']).find(|seg| !seg.is_empty()).unwrap_or(dir).to_owned()
}

fn icon_btn(p: &Pal, key: &str, label: &str, glyph: &'static rune::Icon, active: bool) -> El {
    el()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .help(label.to_owned())
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .focus_inset(p)
        .fill(if active { p.hover } else { Color::TRANSPARENT })
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(glyph, 14.0).color(if active { p.icon } else { p.icon_muted }))
}

fn header_row(p: &Pal, show_native_chrome: bool) -> El {
    let toggle_btn = icon_btn(p, "ag-sidebar-toggle", t!("command.sidebar.toggle"), &ic::LAYOUT_LEFT, false)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.toggle_sidebar(tx);
        });
    let search_btn = icon_btn(p, "ag-sidebar-search", t!("command.session.search"), &ic::MAGNIFYING_GLASS, false)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.close_settings();
            s.open_session_search(tx);
        });

    let mut r = row()
        .key("ag-sidebar-header")
        .w_full()
        .h(36.0)
        .px(6.0)
        .gap(4.0)
        .center_y()
        .child(text("OpenCode").key("ag-app-name").font(HEADER_TITLE).color(p.text).grow(1.0).shrink().min_w(0.0).truncate());
    if !show_native_chrome {
        r = r.child(toggle_btn);
    }
    r.child(search_btn)
}

fn new_conversation_btn(p: &Pal) -> El {
    row()
        .key("ag-new-conversation")
        .role("button")
        .label("New Conversation")
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(p.layer1)
        .hover(p.hover)
        .press(p.pressed)
        .box_shadow(Pal::ring_in(p.border))
        .focus_inset(p)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.new_session(tx);
        })
        .child(icon(&ic::PLUS, 14.0).color(p.icon))
        .child(text("New Conversation").font(BTN_TEXT).color(p.text).truncate())
}

fn section_heading(title: &str, p: &Pal) -> El {
    row()
        .key(format!("ag-sec-{title}"))
        .w_full()
        .h(24.0)
        .px(8.0)
        .mt(8.0)
        .mb(2.0)
        .center_y()
        .child(text(title.to_owned()).font(SECTION_TITLE).color(p.muted))
}

fn open_row_menu(s: &mut App, server: ServerKey, id: String, title: String, anchor_key: String, unread: bool, tx: &mut Tx) {
    let target = crate::session_menu::Target::on(&server, &id, crate::session_menu::Spot::Row);
    let menu = Menu::new(title.clone())
        .min_width(170.0)
        .align(Align::End)
        .gap(4.0)
        .item(Item::new("rename", t!("common.rename")))
        .item(Item::new(
            if unread { "read" } else { "unread" },
            if unread { t!("session.markRead") } else { t!("session.markUnread") },
        ))
        .item(Item::new("copy-title", "Copy title"))
        .separator()
        .item(Item::new("archive", t!("navigation.rowAction.archive")))
        .item(Item::new("delete", t!("common.delete")));

    popup::open_drawn(s, menu, anchor_key, tx, move |s: &mut App, picked, tx| match picked {
        Some("rename") => crate::session_menu::rename_dialog::open(s, &target),
        Some("read") => {
            let ts = s.now_minute_ms();
            s.kernel.slots.untracked(&LAST_VIEWED).mark_viewed(&id, ts);
            crate::session_menu::run(s, &target, "read", tx);
        }
        Some("unread") => {
            s.kernel.slots.untracked(&LAST_VIEWED).mark_unread(&id);
            crate::session_menu::run(s, &target, "unread", tx);
        }
        Some("copy-title") => {
            tx.copy(&title);
        }
        Some("archive") => {
            s.archive_session(&id, tx);
        }
        Some("delete") => {
            crate::session_menu::run(s, &target, "delete", tx);
        }
        _ => {}
    });
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RowBadge {
    Running,
    Unread,
    Idle,
}

fn session_row(
    s: &App,
    p: &Pal,
    server: &ServerKey,
    ses: &SessionInfo,
    badge: RowBadge,
    active: bool,
    now_ms: i64,
) -> El {
    let id = ses.id.as_str();
    let title = crate::tabs::tab_title(&ses.title);
    let tooltip = project_tooltip(s, ses);
    let time_str = short_relative_time(ses.updated, now_ms);
    let menu_anchor = format!("ag-row-menu-{id}");
    let menu_open = s.popup.open_at(&menu_anchor);

    let row_ver = {
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable),
            (id, title.as_str(), tooltip.as_str(), time_str.as_str(), badge, active, menu_open),
        )
            .hash(&mut h);
        h.finish()
    };

    let row_key = format!("ag-row-{id}");
    rune::memo(row_key.as_str(), row_ver, || {
        let open_id = id.to_owned();
        let archive_id = id.to_owned();
        let menu_id = id.to_owned();
        let menu_srv = server.clone();
        let menu_title = title.clone();
        let menu_anchor_btn = menu_anchor.clone();
        let unread = badge == RowBadge::Unread;

        let trailing_badge = match badge {
            RowBadge::Running => el().key("ag-badge").size(18.0, 18.0).center().child(activity_ring(p)),
            RowBadge::Unread => el().key("ag-badge").size(18.0, 18.0).center().child(status_dot(p, Dot::Unread, DOT)),
            RowBadge::Idle => text(time_str).key("ag-badge").font(ROW_TIME).color(p.faint),
        };

        let archive_btn = el()
            .key("ag-row-archive")
            .role("button")
            .label(t!("navigation.rowAction.archive"))
            .help(t!("navigation.rowAction.archive"))
            .size(22.0, 22.0)
            .radius(5.0)
            .center()
            .hover(p.hover)
            .press(p.pressed)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                s.archive_session(&archive_id, tx);
            })
            .child(icon(&ic::ARCHIVE, 13.0).color(p.icon_muted));

        let more_btn = el()
            .key(menu_anchor_btn.clone())
            .role("button")
            .label(t!("common.moreOptions"))
            .help(t!("common.moreOptions"))
            .size(22.0, 22.0)
            .radius(5.0)
            .center()
            .fill(if menu_open { p.hover } else { Color::TRANSPARENT })
            .hover(p.hover)
            .press(p.pressed)
            .menu_button(menu_anchor_btn.clone(), move |s: &mut App, tx: &mut Tx| {
                open_row_menu(s, menu_srv.clone(), menu_id.clone(), menu_title.clone(), menu_anchor_btn.clone(), unread, tx);
            })
            .child(icon(&ic::OUTLINE_DOTS, 13.0).color(p.icon_muted));

        let hover_actions = row()
            .key("ag-row-actions")
            .gap(2.0)
            .center_y()
            .child(archive_btn)
            .child(more_btn);

        let right_slot = el()
            .key("ag-row-right")
            .h(22.0)
            .center_y()
            .child(if menu_open { trailing_badge.opacity(0.0) } else { trailing_badge.group_opacity(1.0, 0.0) })
            .child(
                el()
                    .key("ag-row-actions-wrap")
                    .pin(None, Some(0.0), Some(0.0), Some(0.0))
                    .center_y()
                    .child(if menu_open || session_view::style::hover_none() { hover_actions } else { hover_actions.group_opacity(0.0, 1.0) }),
            );

        let bg = if active { p.row_active } else if menu_open { p.hover } else { Color::TRANSPARENT };
        row()
            .key(row_key.clone())
            .role("button")
            .label(title.clone())
            .help(tooltip)
            .w_full()
            .h(34.0)
            .px(8.0)
            .gap(6.0)
            .center_y()
            .radius(8.0)
            .focus_inset(p)
            .hover_group()
            .fill(bg)
            .hover(if active { p.row_active } else { p.hover })
            .press(p.pressed)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                s.open(&open_id, tx);
            })
            .child(
                text(title)
                    .key("ag-row-title")
                    .font(ROW_TEXT)
                    .color(if active { p.text } else { p.muted })
                    .group_color(p.text)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .truncate()
                    .dir(rune::Direction::Auto),
            )
            .child(right_slot)
    })
}

fn server_dot_color(p: &Pal, key: &ServerKey) -> Color {
    match crate::servers::health::indicator(key) {
        Indicator::Healthy => p.success,
        Indicator::Unreachable | Indicator::Incompatible | Indicator::Auth => p.danger,
        Indicator::Unknown | Indicator::Connecting => p.faint,
    }
}

fn open_server_popover(s: &mut App, tx: &mut Tx) {
    let active = crate::servers::runtime::active(s).clone();
    let listed = crate::servers::runtime::listed();
    let mut menu = Menu::new(t!("settings.section.server")).min_width(200.0).align(Align::Start).gap(4.0);
    let mut keys: Vec<(String, ServerKey)> = Vec::with_capacity(listed.len());
    for (idx, srv) in listed.iter().enumerate() {
        let id = format!("srv-{idx}");
        let label = if srv.key == active { format!("{} (active)", srv.name) } else { srv.name.clone() };
        menu = menu.item(Item::new(id.clone(), label));
        keys.push((id, srv.key.clone()));
    }
    popup::open_drawn(s, menu, SERVER_MENU_KEY.to_owned(), tx, move |s: &mut App, picked, _tx| {
        if let Some(id) = picked
            && let Some((_, key)) = keys.iter().find(|(k, _)| k == id)
        {
            crate::servers::runtime::switch(s, key);
        }
    });
}

fn bottom_pinned(s: &App, p: &Pal) -> El {
    let settings_open = s.settings_open();
    let active_key = crate::servers::runtime::active(s).clone();
    let listed = crate::servers::runtime::listed();
    let active_name = listed
        .iter()
        .find(|srv| srv.key == active_key)
        .map(|srv| srv.name.clone())
        .unwrap_or_else(|| "Local Server".to_owned());
    let dot_color = server_dot_color(p, &active_key);
    let server_menu_open = s.popup.open_at(SERVER_MENU_KEY);

    let divider = el().key("ag-bottom-divider").w_full().h(1.0).my(6.0).fill(p.border_muted);

    let settings_row = row()
        .key("ag-bottom-settings")
        .role("button")
        .label(t!("sidebar.settings"))
        .w_full()
        .h(32.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .focus_inset(p)
        .fill(if settings_open { p.row_active } else { Color::TRANSPARENT })
        .hover(if settings_open { p.row_active } else { p.hover })
        .press(p.pressed)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.toggle_settings(tx);
        })
        .child(icon(&ic::SETTINGS_GEAR, 15.0).color(if settings_open { p.icon } else { p.icon_muted }))
        .child(text(t!("sidebar.settings")).font(ROW_TEXT).color(if settings_open { p.text } else { p.muted }));

    let server_row = row()
        .key(SERVER_MENU_KEY)
        .role("button")
        .label(active_name.clone())
        .w_full()
        .h(32.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .focus_inset(p)
        .fill(if server_menu_open { p.hover } else { Color::TRANSPARENT })
        .hover(p.hover)
        .press(p.pressed)
        .menu_button(SERVER_MENU_KEY.to_owned(), |s: &mut App, tx: &mut Tx| {
            open_server_popover(s, tx);
        })
        .child(el().key("ag-srv-dot").size(8.0, 8.0).radius(4.0).fill(dot_color))
        .child(text(active_name).font(ROW_TEXT).color(p.text).grow(1.0).shrink().min_w(0.0).truncate())
        .child(icon(&ic::CHEVRON_DOWN, 12.0).color(p.icon_muted));

    col().key("ag-bottom-pinned").w_full().gap(2.0).child(divider).child(settings_row).child(server_row)
}

pub(super) fn view(s: &App, p: &Pal, top: f32, peek_shown: bool) -> El {
    sync_active_viewed(s);
    let chrome = super::chrome();
    let show_native = chrome.sidebar_header();
    let active_server = crate::servers::runtime::active(s);
    let active_id = s.active_session_id();
    let now_ms = s.now_minute_ms();
    let sessions: &[SessionInfo] = rune::Tracked::untracked(&s.sessions);

    let mut running: Vec<&SessionInfo> = Vec::new();
    let mut unread: Vec<&SessionInfo> = Vec::new();
    let mut idle: Vec<&SessionInfo> = Vec::new();

    let mut seeded = false;
    let store = s.kernel.slots.untracked(&LAST_VIEWED);
    for ses in sessions {
        if ses.parent.is_some() || ses.archived().is_some() {
            continue;
        }
        if s.session_row_status(ses) == Some(TabStatus::Busy) {
            running.push(ses);
            continue;
        }
        let (last_viewed, was_new) = store.seed_if_missing(ses.id.as_str(), ses.updated);
        seeded |= was_new;
        if ses.updated > last_viewed && active_id != Some(ses.id.as_str()) {
            unread.push(ses);
        } else {
            idle.push(ses);
        }
    }
    if seeded {
        store.flush();
    }

    running.sort_unstable_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
    unread.sort_unstable_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
    idle.sort_unstable_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));

    let mut list_col = col().key("ag-session-list").w_full().gap(2.0);
    if !running.is_empty() {
        list_col = list_col.child(section_heading("Running", p));
        for ses in &running {
            let is_active = active_id == Some(ses.id.as_str());
            list_col = list_col.child(session_row(s, p, active_server, ses, RowBadge::Running, is_active, now_ms));
        }
    }
    if !unread.is_empty() {
        list_col = list_col.child(section_heading("Unread", p));
        for ses in &unread {
            let is_active = active_id == Some(ses.id.as_str());
            list_col = list_col.child(session_row(s, p, active_server, ses, RowBadge::Unread, is_active, now_ms));
        }
    }
    if !idle.is_empty() {
        list_col = list_col.child(section_heading("Idle", p));
        for ses in &idle {
            let is_active = active_id == Some(ses.id.as_str());
            list_col = list_col.child(session_row(s, p, active_server, ses, RowBadge::Idle, is_active, now_ms));
        }
    }

    let scroll = session_view::scroller::scroller(SCROLL_KEY)
        .build::<App>(p, col().w_full().grow(1.0).shrink().min_h(0.0).mt(6.0), list_col);

    col()
        .key("sidebar-contents")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .pt(top)
        .pl(INSET_START)
        .pr(if peek_shown { INSET_END + GAP_ROOM } else { INSET_END })
        .pb(10.0)
        .children(show_native.then(|| super::native_header(s, p, chrome.lights_end, vec![])))
        .child(header_row(p, show_native))
        .child(el().key("ag-new-wrap").w_full().mt(4.0).child(new_conversation_btn(p)))
        .child(scroll)
        .child(bottom_pinned(s, p))
}
