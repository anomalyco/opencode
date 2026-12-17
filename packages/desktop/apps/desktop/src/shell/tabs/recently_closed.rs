//! `+` and New session's right-click: Desktop's "Recently closed" menu
//! (`recently-closed-tabs-menu.tsx`), 224 pt wide, under its "Search recently closed" field. Up
//! to ten closed tabs that had a prompt, newest first, reopen at the end of the strip; recent
//! sessions without a tab fill the rest of ten and open as a new tab. With Experimental › Snooze
//! tabs on, the snoozed tabs lead it. Each row leads with its
//! project's avatar, and the field narrows both lists by title.

use std::borrow::Cow;

use opencode_kit::servers::ServerKey;
use rune::{PopupAnchor, Tx};
use rustc_hash::FxHashSet;

use crate::shell::navigation::source::{server_eligible, session_activity};
use crate::App;
use crate::popup::{self, Item, Menu};
use crate::tabs::tab_title;

/// How many entries the menu lists in all.
const LIMIT: usize = 10;

/// The menu's width (`w-56`). Its two titles and ten rows fit without scrolling, as in
/// Desktop's two-thirds-of-the-window cap.
const WIDTH: f32 = 224.0;

/// Anchor key for opening the menu from a shortcut or the command palette: `"new"` (`+` in top
/// tabs, `New session` in an open tabs sidebar) when visible, falling back to
/// `"narrow-tabs-trigger"` in narrow layout or `"sidebar-toggle"` when the sidebar is collapsed
/// or showing the Sessions list without `"new"`.
fn command_anchor_key(s: &App) -> &'static str {
    if s.narrow() {
        "narrow-tabs-trigger"
    } else if !s.shows_sidebar()
        || (*s.sidebar_open && s.nav_surface() != super::actions::NavSurface::Sessions)
    {
        "new"
    } else {
        "sidebar-toggle"
    }
}

/// Opens or dismisses the menu from a keyboard shortcut or the command palette, anchored to the
/// visible tab-bar control (`"new"` when mounted and visible).
pub fn toggle(s: &mut App, tx: &mut Tx) {
    if tx.key_repeat() {
        return;
    }
    let key = command_anchor_key(s);
    if s.popup.open_at(key) {
        popup::dismiss(s, tx);
        return;
    }
    open(s, PopupAnchor::Key(key.to_owned()), tx);
}

/// Opens the menu at `at`, drawn on every platform for its search field, as Desktop draws it.
#[inline]
pub fn open(s: &mut App, at: impl Into<PopupAnchor>, tx: &mut Tx) {
    open_inner(s, at.into(), tx);
}

fn open_inner(s: &mut App, at: PopupAnchor, tx: &mut Tx) {
    tx.instant();
    popup::open_searchable(
        s,
        opencode_i18n::t!("session.tabs.closed.search"),
        menu,
        at,
        tx,
        |s: &mut App, picked, tx| {
            tx.instant();
            let Some(picked) = picked else { return };
            if let Some(uid) = picked.strip_prefix("wake:") {
                crate::tabs::snooze::wake(s, uid, crate::tabs::snooze::How::Picked, tx);
            } else if let Some(id) = picked.strip_prefix("closed:") {
                s.reopen_closed(Some(id), true, tx);
            } else if let Some(rest) = picked.strip_prefix("recent:") {
                if let Some((server, id)) = rest.split_once('\0') {
                    let server = ServerKey::new(server);
                    crate::servers::runtime::with_server(s, &server, |s| {
                        s.clear_home_search(false, tx);
                        s.open(id, tx);
                    });
                } else {
                    s.open(rest, tx);
                }
            }
        },
    );
}

fn contains_fold(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle_lower.is_ascii() {
        let needle = needle_lower.as_bytes();
        return hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle));
    }
    hay.to_lowercase().contains(needle_lower)
}

struct RecentEntry {
    server: ServerKey,
    id: String,
    title: String,
    directory: String,
    activity: i64,
}

/// The rows whose titles hold `query`, ignoring case.
fn menu(s: &App, query: &str) -> Menu {
    let trimmed = query.trim();
    let query: Cow<'_, str> = if trimmed.is_ascii() {
        if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(trimmed.to_ascii_lowercase())
        } else {
            Cow::Borrowed(trimmed)
        }
    } else {
        Cow::Owned(trimmed.to_lowercase())
    };
    let matches = |title: &str| query.is_empty() || contains_fold(&tab_title(title), &query);
    let active = crate::servers::runtime::active(s);
    let enabled = s.settings.new_navigation.enabled;
    let sidecar_off = crate::servers::local_server_disabled();
    let server_hidden = |key: &ServerKey| {
        if enabled {
            !server_eligible(s, key)
        } else {
            (key.is_sidecar() && sidecar_off) || crate::servers::registry::is_hidden(s, key)
        }
    };
    let session_on_active = |e: &crate::tabs::ClosedTab| (e.tab.server == *active).then(|| s.session(&e.tab.id)).flatten();
    let row = |key: &str, id: &str, title: &str, dir: &str, project: bool| {
        let item = Item::new(format!("{key}:{id}"), tab_title(title));
        if project { item.project(dir) } else { item }
    };
    let entries: Vec<_> = s
        .gestures
        .closed
        .list(&s.tabs)
        .filter(|e| !server_hidden(&e.tab.server))
        .filter(|e| e.prompted)
        .filter(|e| matches(session_on_active(e).map_or(e.tab.title.as_str(), |i| &*i.title)))
        .take(LIMIT)
        .collect();
    let closed: Vec<Item> = entries
        .iter()
        .map(|e| {
            let info = session_on_active(e);
            let title = info.map_or(e.tab.title.as_str(), |i| &*i.title);
            let dir = if e.tab.directory.is_empty() { info.map_or("", |i| i.directory.as_str()) } else { e.tab.directory.as_str() };
            row("closed", e.tab.uid_str(), title, dir, !enabled || e.tab.server == *active)
        })
        .collect();
    let need = LIMIT.saturating_sub(closed.len());
    let mut recent: Vec<RecentEntry> = Vec::new();
    if need > 0 {
        let listed: FxHashSet<(&str, &str)> = s.tabs.iter()
            .map(|t| (t.server.as_str(), t.id.as_str()))
            .chain(entries.iter().map(|e| (e.tab.server.as_str(), e.tab.id.as_str())))
            .collect();
        let collect_active = |recent: &mut Vec<RecentEntry>| {
            for info in &s.sessions {
                if info.parent.is_some()
                    || listed.contains(&(active.as_str(), info.id.as_str()))
                    || !matches(&info.title)
                    || crate::tabs::snooze::holds(s, active, &info.id)
                {
                    continue;
                }
                let activity = if enabled {
                    session_activity(&s.recent_page, info, true)
                } else {
                    s.recent_page.active_ms(info)
                };
                recent.push(RecentEntry {
                    server: active.clone(),
                    id: info.id.to_string(),
                    title: (*info.title).to_owned(),
                    directory: info.directory.as_str().to_owned(),
                    activity,
                });
            }
        };
        if enabled {
            let mut server_keys: Vec<ServerKey> = Vec::new();
            for key in s.checkout.keys_untracked_ref() {
                if server_hidden(key) || server_keys.iter().any(|k| k == key) {
                    continue;
                }
                server_keys.push(key.clone());
            }
            for key in server_keys {
                if key == *active {
                    collect_active(&mut recent);
                    continue;
                }
                let _ = s.checkout.with_parked_nav(&key, |link, _, _, _, _| {
                    link.with_nav_data(|_, sessions, recent_page, _, _, _, _, _| {
                        for info in sessions {
                            if info.parent.is_some()
                                || listed.contains(&(key.as_str(), info.id.as_str()))
                                || !matches(&info.title)
                                || crate::tabs::snooze::holds(s, &key, &info.id)
                            {
                                continue;
                            }
                            recent.push(RecentEntry {
                                server: key.clone(),
                                id: info.id.to_string(),
                                title: (*info.title).to_owned(),
                                directory: info.directory.as_str().to_owned(),
                                activity: session_activity(recent_page, info, true),
                            });
                        }
                    });
                });
            }
        } else if !server_hidden(active) {
            collect_active(&mut recent);
        }
    }
    // Newest first; enabled uses real session activity across every eligible server.
    let cmp_recent = |a: &RecentEntry, b: &RecentEntry| {
        b.activity
            .cmp(&a.activity)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.server.as_str().cmp(b.server.as_str()))
    };
    if recent.len() > need {
        recent.select_nth_unstable_by(need, cmp_recent);
        recent.truncate(need);
    }
    recent.sort_unstable_by(cmp_recent);
    let recent: Vec<Item> = recent
        .into_iter()
        .map(|entry| {
            let id = if enabled {
                format!("{}\0{}", entry.server.as_str(), entry.id)
            } else {
                entry.id
            };
            let item = Item::new(format!("recent:{id}"), tab_title(&entry.title));
            if !enabled || entry.server == *active { item.project(entry.directory) } else { item }
        })
        .collect();
    // Experimental › Snooze tabs: the snoozed tabs lead, so one is reachable with no tab left.
    let snoozed: Vec<Item> = crate::tabs::snooze::rows(s, matches);
    let none = closed.is_empty() && recent.is_empty() && snoozed.is_empty();
    let mut menu = Menu::new(opencode_i18n::t!("home.recentlyClosed")).width(WIDTH).rows_before_scroll(13.5);
    if !snoozed.is_empty() {
        menu = menu.group(opencode_i18n::t!("rune.tabs.snooze.snoozed")).items(snoozed);
    }
    if !closed.is_empty() {
        menu = menu.group(opencode_i18n::t!("home.recentlyClosed")).items(closed);
    }
    if !recent.is_empty() {
        menu = menu.group(opencode_i18n::t!("palette.group.recentSessions")).items(recent);
    }
    if none {
        let empty = if query.is_empty() { opencode_i18n::t!("session.tabs.closed.empty") } else { opencode_i18n::t!("session.search.noResults") };
        menu = menu.item(Item::new("empty", empty).enabled(false));
    }
    menu
}
