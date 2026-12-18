//! `+` and New session's right-click: Desktop's "Recently closed" menu
//! (`recently-closed-tabs-menu.tsx`), 224 pt wide, under its "Search recently closed" field. Up
//! to ten closed tabs that had a prompt, newest first, reopen at the end of the strip; recent
//! sessions without a tab fill the rest of ten and open as a new tab. With Experimental › Snooze
//! tabs on, the snoozed tabs lead it. Each row leads with its
//! project's avatar, and the field narrows both lists by title.

use std::borrow::Cow;

use opencode_kit::model::SessionInfo;
use rune::{PopupAnchor, Tx};
use rustc_hash::FxHashSet;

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
            } else if let Some(id) = picked.strip_prefix("recent:") {
                s.open(id, tx);
            }
        },
    );
}

/// `hay.to_lowercase().contains(lower_needle)` for an already-lowercased `lower_needle`.
///
/// Streams case-folding without allocating except on contextual Greek final sigma (`Σ`) with a
/// non-ASCII needle and on long inputs (`lower_needle.len() > 32 && hay.len() > 128`), where it
/// delegates to `str::contains` (Two-Way) to stay linear-time.
fn contains_fold(hay: &str, lower_needle: &str) -> bool {
    if lower_needle.is_empty() {
        return true;
    }
    if lower_needle.len() > 32 && hay.len() > 128 {
        return hay.to_lowercase().contains(lower_needle);
    }
    if lower_needle.is_ascii() {
        if (!lower_needle.contains('i') && !lower_needle.contains('k')) || hay.is_ascii() {
            let needle = lower_needle.as_bytes();
            return hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle));
        }
    } else if hay.is_ascii() {
        return false;
    } else if hay.contains('Σ') {
        return hay.to_lowercase().contains(lower_needle);
    }
    let mut needle = lower_needle.chars();
    let Some(first) = needle.next() else {
        return true;
    };
    let mut hay_chars = hay.chars().flat_map(char::to_lowercase);
    while let Some(c) = hay_chars.next() {
        if c == first {
            let mut h = hay_chars.clone();
            if needle.clone().all(|nc| h.next() == Some(nc)) {
                return true;
            }
        }
    }
    false
}

/// Borrowed counterpart to [`tab_title`], returning `Cow::Borrowed` unless embedded non-space
/// whitespace must be collapsed.
fn tab_title_cow<'a>(title: &'a str, fallback_title: &'a str) -> Cow<'a, str> {
    let trimmed = title.trim();
    let fallback = ["New session - ", "Child session - "]
        .iter()
        .any(|p| trimmed.strip_prefix(p).is_some_and(super::is_iso_stamp));
    if trimmed.is_empty() || fallback {
        Cow::Borrowed(fallback_title)
    } else {
        opencode_ui::style::single_line_title(trimmed, fallback_title)
    }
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
    let fallback_title = opencode_i18n::t!("session.tab.session");
    let matches = |title: &str| query.is_empty() || contains_fold(&tab_title_cow(title, fallback_title), &query);
    let active = crate::servers::runtime::active(s);
    let sidecar_off = crate::servers::local_server_disabled();
    let server_hidden = |key: &opencode_kit::servers::ServerKey| {
        (key.is_sidecar() && sidecar_off) || crate::servers::registry::is_hidden(s, key)
    };
    let session_on_active = |e: &crate::tabs::ClosedTab| (e.tab.server == *active).then(|| s.session(&e.tab.id)).flatten();
    let row = |key: &str, id: &str, title: &str, dir: &str| Item::new(format!("{key}:{id}"), tab_title(title)).project(dir);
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
            row("closed", e.tab.uid_str(), title, dir)
        })
        .collect();
    let need = LIMIT.saturating_sub(closed.len());
    let active_hidden = server_hidden(active);
    let mut recent: Vec<&SessionInfo> = if active_hidden || need == 0 {
        Vec::new()
    } else {
        // The ids already listed (open tabs and closed rows) on the active server, probed once per
        // session instead of scanning both lists for each one.
        let listed: FxHashSet<&str> = s.tabs.iter()
            .filter(|t| t.server == *active)
            .map(|t| t.id.as_str())
            .chain(entries.iter().filter(|e| e.tab.server == *active).map(|e| e.tab.id.as_str()))
            .collect();
        s.sessions
            .iter()
            .filter(|i| i.parent.is_none() && !listed.contains(i.id.as_str()) && matches(&i.title))
            // A snoozed session is listed once, under Snoozed.
            .filter(|i| !crate::tabs::snooze::holds(s, active, &i.id))
            .collect()
    };
    // Newest first (`compareSessionTime`), using clamped recency (`recent_page.active_ms`).
    let cmp_recent = |a: &&SessionInfo, b: &&SessionInfo| {
        s.recent_page.active_ms(b).cmp(&s.recent_page.active_ms(a)).then_with(|| a.id.cmp(&b.id))
    };
    if recent.len() > need {
        recent.select_nth_unstable_by(need, cmp_recent);
        recent.truncate(need);
    }
    recent.sort_unstable_by(cmp_recent);
    let recent: Vec<Item> = recent.into_iter().map(|i| row("recent", &i.id, &i.title, &i.directory)).collect();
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
