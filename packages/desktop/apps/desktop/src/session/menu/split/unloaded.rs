//! Lightweight Frame-0 / unloaded `session_menu` helpers compiled strictly under
//! `all(target_arch = "wasm32", rune_wasm_split)`.
//!
//! Keeps eager hydration (`unread` / `preferences`), `session_write_replied` handling for
//! archive/unarchive, synchronous menu-line builders used by `row_actions` / `pinned_area` /
//! `sections::menu`, and gesture-sensitive immediate menu actions (`copy:*`, `read`/`unread`,
//! `mute-toggle`, `audio-toggle`, `open`, `open-background`, `unarchive`) working without
//! unsizing `App` into `dyn SessionMenuHost` or fetching the `session_menu` chunk.

#![deny(unsafe_code)]

use std::cell::RefCell;

use opencode_feature_session_menu::{Item, Line, Menus, SessionMenuHost, Spot, Target, copy};
use opencode_kernel::{AppEnv, AppOverlays};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_ui::popup::{self, Menu};
use rune::Tx;
use serde_json::Value;

use super::super::MENUS;
use crate::App;

/// Minimal `SessionMenuHost` adapter supplying only the storage, slot, and `root_of` hooks read
/// by `opencode_feature_session_menu::{unread, preferences}` so Frame-0 hydration never constructs
/// `<App as SessionMenuHost>`'s full vtable in `app_bg.wasm`.
struct PrefsHost<'a>(&'a mut App);

impl AppEnv for PrefsHost<'_> {}
impl AppOverlays for PrefsHost<'_> {}

impl SessionMenuHost for PrefsHost<'_> {
    fn menus(&self) -> &Menus {
        self.0.kernel.slots.get(&MENUS)
    }

    fn menus_mut(&mut self) -> &mut Menus {
        self.0.kernel.slots.get_mut(&MENUS)
    }

    fn root_of<'a>(&'a self, id: &'a str) -> &'a str {
        App::root_of(self.0, id)
    }

    fn active_server(&self) -> ServerKey {
        crate::servers::runtime::active(self.0).clone()
    }

    fn storage_ready(&self) -> bool {
        crate::storage::is_ready()
    }

    fn storage_boot_readable(&self) -> bool {
        crate::storage::is_ready() || crate::storage::boot_packet().is_some()
    }

    fn storage_read_json(&self, namespace: &str, key: &str) -> Option<Value> {
        crate::storage::json(namespace, key)
    }

    fn storage_write_json(&mut self, namespace: &str, key: &str, value: &Value) {
        crate::storage::set_json(namespace, key, value);
    }

    fn mark_viewed(&mut self, root: &str) {
        crate::session_viewed::mark(self.0, root);
    }

    fn touch_peers(&mut self) {
        crate::windows::peer::touch(self.0);
    }
}

pub(super) fn with_prefs_host<R>(s: &mut App, f: impl FnOnce(&mut dyn SessionMenuHost) -> R) -> R {
    let mut host = PrefsHost(s);
    f(&mut host)
}

/// Read-only probe used solely to pass a hydrated `Menus::unread_generation` witness into
/// `opencode_feature_session_menu::unread::manual` once `MENUS.unread_generation() != 0`, without
/// forming `<App as SessionMenuHost>`.
struct ReadyUnreadProbe(Menus);

impl AppEnv for ReadyUnreadProbe {}
impl AppOverlays for ReadyUnreadProbe {}

impl SessionMenuHost for ReadyUnreadProbe {
    fn menus(&self) -> &Menus {
        &self.0
    }

    fn menus_mut(&mut self) -> &mut Menus {
        &mut self.0
    }
}

thread_local! {
    static READY_UNREAD: RefCell<ReadyUnreadProbe> = RefCell::new(ReadyUnreadProbe(Menus::default()));
}

pub(super) fn manual_unread(s: &App, server: &ServerKey, id: &str) -> bool {
    if s.kernel.slots.get(&MENUS).unread_generation() == 0 {
        return false;
    }
    READY_UNREAD.with(|cell| {
        let needs_sync = cell.borrow().0.unread_generation() == 0;
        if needs_sync {
            let mut probe = cell.borrow_mut();
            let _synced = opencode_feature_session_menu::unread::poll(&mut *probe);
        }
        let probe = cell.borrow();
        opencode_feature_session_menu::unread::manual(&*probe, server, id)
    })
}

fn item(id: &'static str, title: impl Into<String>, enabled: bool) -> Line {
    Line::Item(Item { id, title: title.into(), enabled, danger: false })
}

fn asks(word: &str) -> String {
    format!("{word}\u{2026}")
}

fn mute_line(server: &ServerKey, id: &str) -> Line {
    let muted = super::super::preferences::muted(server, id);
    item(
        "mute-toggle",
        if muted { opencode_i18n::t!("sidebar.recent.unmute") } else { opencode_i18n::t!("sidebar.recent.mute") },
        true,
    )
}

fn audio_line(s: &App, server: &ServerKey, id: &str) -> Option<Line> {
    let muted = s.session_browser_audio(server, id)?;
    Some(item(
        "audio-toggle",
        if muted { opencode_i18n::t!("rune.browser.audio.unmuteSession") } else { opencode_i18n::t!("rune.browser.audio.muteSession") },
        true,
    ))
}

fn on_server_app<R>(s: &mut App, server: &ServerKey, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    if *server == *crate::servers::runtime::active(s) {
        Some(f(s))
    } else {
        crate::servers::runtime::with_server(s, server, f)
    }
}

pub(super) fn read_toggle_line(s: &App, t: &Target) -> Option<Line> {
    if s.kernel.slots.get(&MENUS).unread_generation() == 0 || t.spot == Spot::Header {
        return None;
    }
    let here = t.server == *crate::servers::runtime::active(s);
    let known = here.then(|| super::super::session_lookup(s, &t.id)).flatten();
    if t.spot == Spot::Row && known.is_none() {
        return None;
    }
    let read = if let Some(info) = known {
        let root = App::root_of(s, &info.id);
        let marks = s.marks(root);
        (!marks.busy && !marks.attention && (marks.unread || info.idle.is_some())).then_some(marks.unread)
    } else {
        s.checkout.read_menu(&t.server, &t.id)
    }?;
    Some(if read {
        item("read", opencode_i18n::t!("session.markRead"), true)
    } else {
        item("unread", opencode_i18n::t!("session.markUnread"), true)
    })
}

pub(super) fn plugin_items(s: &App, session_id: &str) -> Vec<popup::Item> {
    if session_id.is_empty() {
        return Vec::new();
    }
    crate::plugin_host::commands::session_row_menu_items(s, session_id)
        .into_iter()
        .map(|(k, title, enabled, glyph)| {
            let mut it = popup::Item::new(format!("plugin:{k}"), title).enabled(enabled);
            if let Some(g) = glyph {
                it = it.icon(g);
            }
            it
        })
        .collect()
}

pub(super) fn plugin_lines(s: &App, session_id: &str) -> Vec<Line> {
    let items = plugin_items(s, session_id);
    if items.is_empty() {
        Vec::new()
    } else {
        std::iter::once(Line::Sep).chain(items.into_iter().map(Line::Extra)).collect()
    }
}

pub(super) fn copy_submenu(s: &App, server: &ServerKey, id: &str) -> Option<Line> {
    let (title, project_id) = super::super::session_copy_info(s, server, id)?;
    let mut sub = Menu::new(opencode_i18n::t!("session.copy"))
        .min_width(164.0)
        .item(popup::Item::new(copy::COPY_ID, opencode_i18n::t!("session.copy.id")));
    if !copy::is_fallback_title(&title) {
        sub = sub.item(popup::Item::new(copy::COPY_TITLE, opencode_i18n::t!("session.copy.title")));
    }
    if !project_id.is_empty() {
        sub = sub.item(popup::Item::new(copy::COPY_PROJECT_ID, opencode_i18n::t!("session.copy.projectID")));
    }
    Some(Line::Sub { id: "copy-menu".into(), title: opencode_i18n::t!("session.copy").into(), menu: sub })
}

fn copy_run(s: &mut App, server: &ServerKey, id: &str, picked: &str, tx: &mut Tx) -> bool {
    match picked {
        copy::COPY_ID => {
            tx.copy(id.to_owned());
            true
        }
        copy::COPY_TITLE => {
            let mut live_title = None;
            let _ran = on_server_app(s, server, |app| {
                live_title = super::super::session_lookup(app, id).map(|i| i.title.to_string());
            });
            let title = live_title.or_else(|| super::super::session_copy_info(s, server, id).map(|(t, _)| t));
            if let Some(t) = title.filter(|t| !copy::is_fallback_title(t)) {
                tx.copy(t);
            }
            true
        }
        copy::COPY_PROJECT_ID => {
            let mut live_proj = None;
            let _ran = on_server_app(s, server, |app| {
                live_proj = super::super::session_lookup(app, id).map(|i| i.project.as_str().to_owned());
            });
            let proj = live_proj.or_else(|| super::super::session_copy_info(s, server, id).map(|(_, p)| p));
            if let Some(p) = proj.filter(|p| !p.is_empty()) {
                tx.copy(p);
            }
            true
        }
        _ => false,
    }
}

fn shows_plugins(s: &App, t: &Target) -> bool {
    if t.id.is_empty() {
        return false;
    }
    match t.spot {
        Spot::Tab => !s
            .tabs
            .iter()
            .find(|x| x.id == t.id && (x.is_draft() || x.server == t.server))
            .is_some_and(crate::tabs::Tab::is_draft),
        Spot::Row => t.server == *crate::servers::runtime::active(s) && super::super::session_lookup(s, &t.id).is_some(),
        Spot::Header => {
            t.server == *crate::servers::runtime::active(s)
                && super::super::session_lookup(s, &t.id).is_some_and(|i| i.parent.is_none())
        }
    }
}

pub(super) fn open_lines(s: &mut App, t: &Target) -> Vec<Line> {
    let plugins = if shows_plugins(s, t) {
        on_server_app(s, &t.server, |app| plugin_lines(app, &t.id)).unwrap_or_default()
    } else {
        Vec::new()
    };
    let here = t.server == *crate::servers::runtime::active(s);
    let known = here.then(|| super::super::session_lookup(s, &t.id)).flatten();
    let known_elsewhere = !here && s.checkout.known(&t.server, &t.id);
    let menus = s.kernel.slots.get(&MENUS);
    let regenerating = menus.generating(&t.server, &t.id);
    let exporting = menus.exporting(&t.server, &t.id);
    match t.spot {
        Spot::Tab => {
            let tabs = s.tab_summaries();
            let tab = tabs.iter().find(|x| t.matches_tab(x));
            let draft = tab.is_some_and(|x| x.is_draft);
            let uid = tab.map(|x| x.uid.clone()).unwrap_or_default();
            let strip = super::super::strip_tabs(s);
            let shown = if strip.iter().any(|x| t.matches_tab(x)) { strip } else { tabs };
            let at = shown.iter().position(|x| x.uid == uid);
            let known = known.is_some() || known_elsewhere;
            let close = [
                item("close", opencode_i18n::t!("common.closeTab"), true),
                item("close-others", opencode_i18n::t!("common.closeOtherTabs"), shown.iter().any(|x| x.uid != uid)),
                item(
                    "close-right",
                    if s.tab_layout().has_sidebar() {
                        opencode_i18n::t!("common.closeTabsBelow")
                    } else if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
                        opencode_i18n::t!("common.closeTabsToLeft")
                    } else {
                        opencode_i18n::t!("common.closeTabsToRight")
                    },
                    at.is_some_and(|i| i + 1 < shown.len()),
                ),
            ];
            let extra = super::super::tab_menu_extra(s, &uid);
            if draft {
                let sep = (!extra.is_empty()).then_some(Line::Sep);
                return extra.into_iter().chain(sep).chain(close).collect();
            }
            [item("rename", opencode_i18n::t!("common.rename"), known && !regenerating)]
                .into_iter()
                .chain(extra)
                .chain(read_toggle_line(s, t))
                .chain((!t.id.is_empty()).then(|| mute_line(&t.server, &t.id)))
                .chain(audio_line(s, &t.server, &t.id))
                .chain([Line::Sep])
                .chain(copy_submenu(s, &t.server, &t.id))
                .chain([item("export", asks(opencode_i18n::t!("common.export")), known && !exporting)])
                .chain(plugins)
                .chain([Line::Sep])
                .chain(close)
                .chain([Line::Sep, item("delete", asks(opencode_i18n::t!("common.delete")), known)])
                .collect()
        }
        Spot::Row | Spot::Header if known.is_none_or(|i| i.parent.is_some() && t.spot == Spot::Header) => Vec::new(),
        Spot::Header => [item("rename", opencode_i18n::t!("common.rename"), !regenerating)]
            .into_iter()
            .chain(super::super::pin_menu_extra(s, &t.server, &t.id))
            .chain([item("export", asks(opencode_i18n::t!("common.export")), !exporting)])
            .chain(plugins)
            .chain([Line::Sep, item("delete", asks(opencode_i18n::t!("common.delete")), true)])
            .collect(),
        Spot::Row => [item("rename", opencode_i18n::t!("common.rename"), !regenerating)]
            .into_iter()
            .chain(read_toggle_line(s, t))
            .chain((!t.id.is_empty()).then(|| mute_line(&t.server, &t.id)))
            .chain(audio_line(s, &t.server, &t.id))
            .chain([Line::Sep])
            .chain(copy_submenu(s, &t.server, &t.id))
            .chain([item("export", asks(opencode_i18n::t!("common.export")), !exporting)])
            .chain(plugins)
            .chain([Line::Sep, item("delete", asks(opencode_i18n::t!("common.delete")), true)])
            .collect(),
    }
}

/// Runs menu actions that are already eager in `app_bg.wasm` (preserving browser clipboard user
/// gestures and instant mark-read/mute hover buttons). Returns `true` when handled synchronously.
pub(super) fn try_run_immediate(s: &mut App, t: &Target, id: &str, tx: &mut Tx) -> bool {
    if copy_run(s, &t.server, &t.id, id, tx) {
        return true;
    }
    match id {
        "open" => {
            let _ran = crate::servers::runtime::with_server(s, &t.server, |app| {
                app.clear_home_search(false, tx);
                app.open(&t.id, tx);
            });
            true
        }
        "open-background" => {
            let _ran = crate::servers::runtime::with_server(s, &t.server, |app| app.open_in_background(&t.id));
            true
        }
        "audio-toggle" => {
            if let Some(muted) = s.session_browser_audio(&t.server, &t.id) {
                s.set_session_browser_muted(&t.server, &t.id, !muted);
            }
            true
        }
        "mute-toggle" => {
            let next = !super::super::preferences::muted(&t.server, &t.id);
            super::super::preferences::update(s, super::super::preferences::Kind::Muted, &t.server, &t.id, next);
            true
        }
        "unarchive" => {
            let _ran = crate::servers::runtime::with_server(s, &t.server, |app| App::unarchive_session(app, &t.id));
            true
        }
        "read" | "unread" => {
            let _ran = on_server_app(s, &t.server, |app| {
                if id == "read" {
                    super::super::unread::read(app, &t.id);
                } else {
                    let root = App::root_of(app, &t.id).to_owned();
                    super::super::unread::set(app, &t.server, &root, true);
                }
            });
            true
        }
        _ => false,
    }
}

/// Handles `Incoming::SessionWrite` replies that can arrive before `session_menu` loads
/// (`archive` / `unarchive` triggered from inbox or switcher, plus error toasts).
pub(super) fn session_write_replied(s: &mut App, data: &Value, error: Option<WireError>, tx: &mut Tx) {
    let session = data["sessionID"].as_str().unwrap_or_default().to_owned();
    let ok = data["ok"].as_bool() == Some(true);
    let kind = data["kind"].as_str();
    match kind {
        Some("archive") => s.archive_move_replied(&session, true, ok, tx),
        Some("unarchive") => {
            let why = error.as_ref().map(|e| crate::errors::said(s, "", e)).unwrap_or_default();
            s.archive_move_replied(&session, false, ok, tx);
            s.switcher_restore_replied(session, ok, &why, tx);
        }
        _ => {}
    }
    match (error, kind) {
        (Some(e), Some("rename" | "archive" | "unarchive")) => {
            crate::status_toast::failed_wire(s, opencode_i18n::t!("common.requestFailed"), &e);
        }
        (Some(e), _) => crate::status_toast::from_wire(s, e),
        (None, _) => {}
    }
}
