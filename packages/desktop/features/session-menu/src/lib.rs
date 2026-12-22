//! Right-click menus on sessions and renaming them in place, as Desktop has them (`tab-nav.tsx`,
//! `home/sessions/view.tsx`, `message-timeline.tsx`). The menus are native on macOS and drawn
//! elsewhere (`opencode_ui::popup`); the actions go through the same calls Desktop's do
//! (`PATCH /api/session/:id` with `{ title }`, `DELETE`, the Export JSON).
//!
//! | Where | Items |
//! | --- | --- |
//! | Sidebar tab | Rename, Close tab, Close other tabs, Close tabs to the right, —, Archive, Delete session… |
//! | Home row | Open, Open in background, —, Rename, Export…, Mark as read or unread, —, Archive, Delete… |
//! | Session header | Rename, Export…, —, Archive, —, Delete… |
//! | Recent row | Pin (or Unpin, Move up, Move down), Mute or Unmute, Hide, —, Rename, Archive, —, Delete… |
//! | Inbox card, project sidebar row | Rename (a dialog: `rename_dialog`), Export…, Mark as read or unread, Archive (the inbox), —, Delete… |
//!
//! Rename edits the title where it stands: ⏎ saves, Esc cancels, a click elsewhere saves (the
//! Home row cancels, as Desktop's does). Double-clicking a tab and clicking a root session's
//! header title start it, and ⌃R does for the open session. Delete asks first.

#![forbid(unsafe_code)]

mod bytes;
pub mod copy;
pub mod delete;
pub mod export;
pub mod generate_title;
pub mod host;
mod markdown;
pub mod preferences;
pub mod rename;
pub mod rename_dialog;
pub mod unread;
pub mod view;

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_ui::keymap::{BROWSER_RELOAD_PAGE, Bind};
use opencode_ui::popup::{self, Menu};
use rune::machine::Seq;
use rune::{El, Key, KeyEvent, PointerPress, PopupAnchor, TextEdit, Tx};

pub use delete::{ask_delete, ask_delete_on, cancel_delete, delete_session, poll_delete, send_delete, send_deletes, undelete};
pub use export::{export_session_on, exporting};
pub use host::{HostAction, HostDeliverer, MenuPick, Offered, SaveFileDone, SessionMarks, SessionMenuHost, TabSummary};
pub use rename::{begin_rename, finish_rename, poll_rename, rename_session};
pub use rename_dialog::{cancel as close_rename_dialog, open as open_rename_dialog};

use host::on_server;

/// Overlay stack identifier for the session rename dialog (`opencode_kernel::OverlayStack`).
pub const RENAME_OVERLAY_ID: &str = "dialog.session_rename";

/// Overlay stack identifier for the session delete confirmation dialog (`opencode_kernel::OverlayStack`).
pub const DELETE_OVERLAY_ID: &str = "dialog.session_delete";

/// Where a session's title is drawn: each has its own menu and its own blur rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Tab,
    Row,
    Header,
}

/// What a menu is about: a session (a draft, for a draft's tab) on its server. Its actions run
/// on that server whichever one the window works against, as Desktop's run on the tab's or
/// row's own server context (`tab-nav.tsx:103-104`).
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub id: String,
    pub server: ServerKey,
    pub spot: Spot,
}

impl Target {
    /// `id` on `host`'s currently checked-out server.
    pub fn active(host: &dyn SessionMenuHost, id: &str, spot: Spot) -> Target {
        Target::on(&host.active_server(), id, spot)
    }

    /// `id` on `server`.
    pub fn on(server: &ServerKey, id: &str, spot: Spot) -> Target {
        Target { id: id.to_owned(), server: server.clone(), spot }
    }

    /// Whether `tab` is the tab this target names.
    pub fn matches_tab(&self, tab: &TabSummary) -> bool {
        tab.id == self.id && (tab.is_draft || tab.server == self.server)
    }

    /// The tab a tab's target names.
    pub fn tab(&self, host: &dyn SessionMenuHost) -> Option<TabSummary> {
        host.tabs().into_iter().find(|t| self.matches_tab(t))
    }
}

/// Display title for `s`: its title, or Desktop's localized untitled fallback when empty.
pub fn title_of(s: &SessionInfo) -> String {
    if s.title.is_empty() {
        opencode_i18n::t!("rune.session.untitled").into()
    } else {
        s.title.to_string()
    }
}

#[derive(Default)]
pub struct Menus {
    pub(crate) exports: export::Exports,
    pub(crate) unread_generation: u64,
    pub(crate) preferences_generation: u64,
    /// The menu showing now, so its row draws marked.
    pub on: Option<Target>,
    /// The title being edited (`rename`), its field's text, and its save.
    pub(crate) rename: rename::Edit,
    pub edit: TextEdit,
    pub(crate) save: rename::Save,
    /// The save this window stopped waiting for and already said so (session, title): its late
    /// failure says nothing more.
    pub(crate) gave_up: Option<(String, String)>,
    pub(crate) seq: Seq,
    /// The sessions whose generated title is being asked for (`generate_title`).
    pub(crate) generating: generate_title::Generating,
    /// The inbox's and the project sidebar's Rename dialog, and its field.
    pub(crate) dialog: rename_dialog::State,
    pub dialog_edit: TextEdit,
    /// Delete's confirmation.
    pub(crate) delete: delete::Delete,
    /// Deletes sent (their undo toast went), until the server answers.
    pub(crate) sent: delete::Sent,
    /// The storybook's drawn menu lights this item.
    pub hot: Option<String>,
}

impl Menus {
    /// The title being edited.
    pub fn renaming(&self) -> Option<Target> {
        match &self.rename {
            rename::Edit::Arming { target, .. } | rename::Edit::Editing { target, .. } => Some(target.clone()),
            rename::Edit::Idle => None,
        }
    }

    /// Whether `session` on `server` waits for a title the server is generating.
    pub fn generating(&self, server: &ServerKey, session: &str) -> bool {
        self.generating.has(server, session)
    }

    /// Whether any in-flight delete on `server` references a session in `gone`.
    pub fn has_sent_delete(&self, server: &ServerKey, gone: &[String]) -> bool {
        self.sent.has_match(server, gone)
    }

    /// Drops matching `(server, gone)` sessions from in-flight deletes.
    pub fn prune_sent_deletes(&mut self, server: &ServerKey, gone: &[String]) {
        self.sent.prune(server, gone);
    }

    /// Whether `t`'s title is being edited.
    pub fn renames(&self, t: &Target) -> bool {
        matches!(&self.rename, rename::Edit::Arming { target, .. } | rename::Edit::Editing { target, .. } if target == t)
    }

    /// The session Delete's confirmation is for, while it shows.
    pub fn confirming(&self) -> Option<String> {
        self.asked().map(|a| a.session.clone())
    }

    /// What Delete's confirmation asks about, while it shows: the session, its server, its title.
    pub fn asked(&self) -> Option<&delete::Asked> {
        match &self.delete {
            delete::Delete::Confirming { asked } => Some(asked),
            delete::Delete::Closed => None,
        }
    }

    /// Whether the Rename dialog is currently open (editing or saving).
    pub fn rename_dialog_open(&self) -> bool {
        !matches!(self.dialog, rename_dialog::State::Closed)
    }

    /// Whether an export is currently running for `(server, id)`.
    pub fn exporting(&self, server: &ServerKey, id: &str) -> bool {
        self.exports.is_exporting(server, id)
    }

    /// Current manual-unread hydration generation observed by this window.
    pub fn unread_generation(&self) -> u64 {
        self.unread_generation
    }

    /// Current per-session preferences hydration generation observed by this window.
    pub fn preferences_generation(&self) -> u64 {
        self.preferences_generation
    }

}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: &'static str,
    pub title: String,
    pub enabled: bool,
    /// Destructive: Desktop's critical ink.
    pub danger: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Item(Item),
    Sep,
    /// Host-provided item row (`pin_menu_extra` / `tab_menu_extra`).
    Extra(popup::Item),
    /// Host-provided submenu row (`Add to group`, `Copy`, `Export`).
    Sub { id: String, title: String, enabled: bool, menu: Menu },
}

fn item(id: &'static str, title: impl Into<String>, enabled: bool) -> Line {
    Line::Item(Item { id, title: title.into(), enabled, danger: false })
}

fn mute_line(server: &ServerKey, id: &str) -> Line {
    let muted = preferences::muted(server, id);
    item(
        "mute-toggle",
        if muted { opencode_i18n::t!("sidebar.recent.unmute") } else { opencode_i18n::t!("sidebar.recent.mute") },
        true,
    )
}

/// Mute or Unmute session audio, once one of the session's browser pages made sound.
fn audio_line(host: &dyn SessionMenuHost, server: &ServerKey, id: &str) -> Option<Line> {
    let muted = host.browser_audio(server, id)?;
    Some(item(
        "audio-toggle",
        if muted { opencode_i18n::t!("rune.browser.audio.unmuteSession") } else { opencode_i18n::t!("rune.browser.audio.muteSession") },
        true,
    ))
}

/// A word with Desktop's trailing ellipsis for an item that asks first ("Delete…").
fn asks(word: &str) -> String {
    format!("{word}\u{2026}")
}

/// The tabs Close other tabs and Close tabs below count and close for tab `t`: the ones its strip
/// shows, in the strip's order (`tab-strip.tsx:946-954`), or every tab when the strip does not
/// show `t` itself.
fn closable(host: &dyn SessionMenuHost, t: &Target) -> Vec<TabSummary> {
    let shown = host.strip_tabs();
    if shown.iter().any(|x| t.matches_tab(x)) { shown } else { host.tabs() }
}

/// Plugin `session.row` items for `session_id`, ready to insert into a popup menu.
/// Call while checked out on the target session's server.
pub fn plugin_items(host: &dyn SessionMenuHost, session_id: &str) -> Vec<popup::Item> {
    if session_id.is_empty() {
        return Vec::new();
    }
    host.session_row_menu_items(session_id)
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

/// Leading separator and [`plugin_items`] as [`Line::Extra`] rows, or empty when none exist.
/// Call while checked out on the target session's server.
pub fn plugin_lines(host: &dyn SessionMenuHost, session_id: &str) -> Vec<Line> {
    let items = plugin_items(host, session_id);
    if items.is_empty() {
        Vec::new()
    } else {
        std::iter::once(Line::Sep).chain(items.into_iter().map(Line::Extra)).collect()
    }
}

/// Mark read / Mark unread row for `t`, without evaluating plugin menu predicates.
pub fn read_toggle_line(host: &dyn SessionMenuHost, t: &Target) -> Option<Line> {
    if host.menus().unread_generation == 0 || t.spot == Spot::Header {
        return None;
    }
    let here = t.server == host.active_server();
    let known = here.then(|| host.session(&t.id)).flatten();
    if t.spot == Spot::Row && known.is_none() {
        return None;
    }
    let read = if let Some(info) = known {
        let root = host.root_of(&info.id);
        let marks = host.session_marks(root);
        (!marks.busy && !marks.attention && (marks.unread || info.idle.is_some())).then_some(marks.unread)
    } else {
        host.checkout_read_menu(&t.server, &t.id)
    }?;
    Some(if read {
        item("read", opencode_i18n::t!("session.markRead"), true)
    } else {
        item("unread", opencode_i18n::t!("session.markUnread"), true)
    })
}

fn shows_plugins(host: &dyn SessionMenuHost, t: &Target) -> bool {
    if t.id.is_empty() {
        return false;
    }
    match t.spot {
        Spot::Tab => !t.tab(host).is_some_and(|x| x.is_draft),
        Spot::Row => t.server == host.active_server() && host.session(&t.id).is_some(),
        Spot::Header => t.server == host.active_server() && host.session(&t.id).is_some_and(|i| i.parent.is_none()),
    }
}

/// The menu for `t`, as Desktop lists it. A tab's Rename and Delete wait for its session to
/// load, and its Close other tabs and Close tabs to the right for tabs to close; a subagent's
/// header has no menu. Interactive menus should call [`open_lines`] so plugin predicates run
/// under `t.server` when `t` targets a parked server.
pub fn lines(host: &dyn SessionMenuHost, t: &Target) -> Vec<Line> {
    lines_inner(host, t, (t.server != host.active_server()).then(Vec::new))
}

/// [`lines`] for opening an interactive menu, evaluating plugin `session.row` items once while
/// checked out on `t.server` so plugin lookups (such as `Sessions.Get`) target that server.
pub fn open_lines(host: &mut dyn SessionMenuHost, t: &Target) -> Vec<Line> {
    let plugins = if shows_plugins(host, t) {
        on_server(host, &t.server, |h| plugin_lines(h, &t.id)).unwrap_or_default()
    } else {
        Vec::new()
    };
    lines_inner(host, t, Some(plugins))
}

fn lines_inner(host: &dyn SessionMenuHost, t: &Target, plugins: Option<Vec<Line>>) -> Vec<Line> {
    // The session is known once its own server has it: live on the server the window works
    // against, as of its last checkout on another (`props.session` from the tab's server).
    let tabs = if t.spot == Spot::Tab { host.tabs() } else { Vec::new() };
    let tab = (t.spot == Spot::Tab).then(|| tabs.iter().find(|x| t.matches_tab(x))).flatten();
    let here = t.server == host.active_server();
    let known = here.then(|| host.session(&t.id)).flatten();
    let known_elsewhere = !here && host.checkout_known(&t.server, &t.id);
    let draft = tab.is_some_and(|x| x.is_draft);
    // Root sessions archive on their own; a subagent follows its root (`inbox/archive.rs`).
    let archivable = known.is_some_and(|i| i.parent.is_none() && !i.is_archived());
    match t.spot {
        Spot::Tab => {
            let uid = tab.map(|x| x.uid.as_str()).unwrap_or_default();
            let shown = closable(host, t);
            let at = shown.iter().position(|x| x.uid == uid);
            let known = known.is_some() || known_elsewhere;
            let close = [
                item("close", opencode_i18n::t!("common.closeTab"), true),
                item("close-others", opencode_i18n::t!("common.closeOtherTabs"), shown.iter().any(|x| x.uid != uid)),
                // Side tabs run down the sidebar; horizontal tabs invert under RTL (`TabCloseMenuItems`, `tab-nav.tsx:52-58`).
                item(
                    "close-right",
                    if host.layout_has_sidebar() {
                        opencode_i18n::t!("common.closeTabsBelow")
                    } else if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
                        opencode_i18n::t!("common.closeTabsToLeft")
                    } else {
                        opencode_i18n::t!("common.closeTabsToRight")
                    },
                    at.is_some_and(|i| i + 1 < shown.len()),
                ),
            ];
            let extra = host.tab_menu_extra(uid);
            // A draft has no session to rename or delete: only the close items (`DraftTabItem`).
            if draft {
                let sep = (!extra.is_empty()).then_some(Line::Sep);
                return extra.into_iter().chain(sep).chain(close).collect();
            }
            // `tab-nav.tsx:667-695` (opencode#66576, opencode#67748): Rename, Regenerate title, extras, Mark read/unread, Mute/Unmute, ---, Copy >, Export..., ---, Close..., ---, Delete...
            let regenerating = host.menus().generating(&t.server, &t.id);
            let copy_sub = copy::submenu(host, &t.server, &t.id);
            [
                item("rename", opencode_i18n::t!("common.rename"), known && !regenerating),
            ]
            .into_iter()
            .chain(extra)
            .chain(read_toggle_line(host, t))
            .chain((!t.id.is_empty()).then(|| mute_line(&t.server, &t.id)))
            .chain(audio_line(host, &t.server, &t.id))
            .chain([Line::Sep])
            .chain(copy_sub)
            .chain([export::submenu(known && !exporting(host, &t.server, &t.id))])
            .chain(plugins.unwrap_or_else(|| plugin_lines(host, &t.id)))
            .chain([Line::Sep])
            .chain(close)
            .chain([
                Line::Sep,
                item("archive", opencode_i18n::t!("common.archive"), archivable),
                item("delete", asks(opencode_i18n::t!("common.delete")), known),
            ])
            .collect()
        }
        Spot::Row | Spot::Header if known.is_none_or(|i| i.parent.is_some() && t.spot == Spot::Header) => vec![],
        Spot::Header => {
            let regenerating = host.menus().generating(&t.server, &t.id);
            [
                item("rename", opencode_i18n::t!("common.rename"), !regenerating),
            ]
            .into_iter()
            .chain(host.pin_menu_extra(&t.server, &t.id))
            .chain([export::submenu(!exporting(host, &t.server, &t.id))])
            .chain(plugins.unwrap_or_else(|| plugin_lines(host, &t.id)))
            .chain([Line::Sep, item("archive", opencode_i18n::t!("common.archive"), archivable)])
            .chain([Line::Sep, item("delete", asks(opencode_i18n::t!("common.delete")), true)])
            .collect()
        }
        Spot::Row => {
            // `home/sessions/view.tsx:924-942`, `project-session-row.tsx:214-230` (opencode#66576, opencode#67748):
            // Rename, Regenerate title, Mark read/unread, Mute/Unmute, ---, Copy >, Export..., ---, Delete...
            let regenerating = host.menus().generating(&t.server, &t.id);
            let copy_sub = copy::submenu(host, &t.server, &t.id);
            [
                item("rename", opencode_i18n::t!("common.rename"), !regenerating),
            ]
            .into_iter()
            .chain(read_toggle_line(host, t))
            .chain((!t.id.is_empty()).then(|| mute_line(&t.server, &t.id)))
            .chain(audio_line(host, &t.server, &t.id))
            .chain([Line::Sep])
            .chain(copy_sub)
            .chain([export::submenu(!exporting(host, &t.server, &t.id))])
            .chain(plugins.unwrap_or_else(|| plugin_lines(host, &t.id)))
            .chain([Line::Sep, item("archive", opencode_i18n::t!("common.archive"), archivable)])
            .chain([Line::Sep, item("delete", asks(opencode_i18n::t!("common.delete")), true)])
            .collect()
        }
    }
}

/// `lines` as the menu that shows them.
pub fn menu(lines: &[Line]) -> Menu {
    lines.iter().fold(Menu::new(opencode_i18n::t!("command.category.session")).min_width(160.0), |m, l| match l {
        Line::Item(i) => m.item(popup::Item::new(i.id, i.title.clone()).enabled(i.enabled).danger(i.danger)),
        Line::Sep => m.separator(),
        Line::Extra(i) => m.item(i.clone()),
        Line::Sub { id, title, enabled, menu } => m.submenu_enabled(id.clone(), title.clone(), *enabled, menu.clone()),
    })
}

/// Ensures manual unread marks and per-session preferences are hydrated from the boot packet or
/// full storage and synced into this window's `Menus` generations before reading menu rows.
pub fn hydrate(host: &mut dyn SessionMenuHost) -> bool {
    unread::poll(host) | preferences::poll(host)
}

/// Opens `t`'s menu at `at`, marking its row until it closes. A Home row being renamed keeps
/// the plain field, as Desktop keeps the native menu there.
pub fn open(host: &mut dyn SessionMenuHost, t: Target, at: impl Into<PopupAnchor>, tx: &mut Tx) {
    open_at(host, t, at.into(), false, tx);
}

/// [`open`], its Rename opening the Rename dialog (`RenameDialog`) where Desktop's does.
pub fn open_dialog(host: &mut dyn SessionMenuHost, t: Target, at: impl Into<PopupAnchor>, tx: &mut Tx) {
    open_at(host, t, at.into(), true, tx);
}

/// [`open`] for a Home row: Open and Open in background lead the menu (`home/sessions/view.tsx`
/// `HomeSessionRow`, upstream #65209 and #65212).
pub fn open_home(host: &mut dyn SessionMenuHost, t: Target, at: impl Into<PopupAnchor>, tx: &mut Tx) {
    let lead = vec![
        item("open", opencode_i18n::t!("common.open"), true),
        item("open-background", opencode_i18n::t!("home.sessions.openInBackground"), true),
        Line::Sep,
    ];
    open_with(host, t, at.into(), false, lead, tx);
}

/// Non-generic core behind [`open`] and [`open_dialog`].
pub fn open_at(host: &mut dyn SessionMenuHost, t: Target, at: PopupAnchor, dialog: bool, tx: &mut Tx) {
    open_with(host, t, at, dialog, Vec::new(), tx);
}

fn open_with(host: &mut dyn SessionMenuHost, t: Target, at: PopupAnchor, dialog: bool, lead: Vec<Line>, tx: &mut Tx) {
    if host.menus().renaming().is_some_and(|r| r.spot == Spot::Row) {
        return;
    }
    hydrate(host);
    let mut items = open_lines(host, &t);
    if !items.is_empty() {
        items.splice(0..0, lead);
    }
    if items.is_empty() {
        return;
    }
    finish_rename(host, true);
    host.menus_mut().on = Some(t.clone());
    tx.instant();
    // The header's "…" opens 6 under it (`message-timeline.tsx`: `gutter={6}`), as wide as its
    // rows (`w-max`, `min-width: 0`), each 30 from its end (`session-identity-header.css:1`).
    let dots = t.spot == Spot::Header && matches!(at, PopupAnchor::Key(_));
    let built = if dots {
        menu(&items).gap(6.0).item_end(30.0).min_width(0.0).hug()
    } else if t.spot == Spot::Row && !dialog {
        // home/sessions/view.tsx: Menu.Trigger is a size-px span placed at the press.
        menu(&items).pointer_trigger()
    } else {
        menu(&items)
    };
    host.open_popup(
        built,
        at,
        tx,
        Box::new(move |h, picked, tx| {
            h.menus_mut().on = None;
            tx.instant();
            match picked {
                Some("rename") if dialog => rename_dialog::open(h, &t),
                Some(id) => run(h, &t, id, tx),
                None => {}
            }
        }),
    );
}

/// A right-click on `e` opens `t`'s menu.
pub fn on<H: SessionMenuHost + 'static>(e: El, t: Target) -> El {
    e.on_secondary_press(move |s: &mut H, press: PointerPress, tx: &mut Tx| open(s, t.clone(), press, tx))
}

/// [`on`] for a Home row: its menu leads with Open and Open in background.
pub fn on_home<H: SessionMenuHost + 'static>(e: El, t: Target) -> El {
    e.on_secondary_press(move |s: &mut H, press: PointerPress, tx: &mut Tx| open_home(s, t.clone(), press, tx))
}

/// [`on`] for a project sidebar's session row (`project-session-row.tsx:185-197`): Rename opens
/// the dialog.
pub fn on_dialog<H: SessionMenuHost + 'static>(e: El, t: Target) -> El {
    e.on_secondary_press(move |s: &mut H, press: PointerPress, tx: &mut Tx| open_dialog(s, t.clone(), press, tx))
}

/// Runs the menu item `id` on `t`.
pub fn run(host: &mut dyn SessionMenuHost, t: &Target, id: &str, tx: &mut Tx) {
    if let Some(item_key) = id.strip_prefix("plugin:") {
        let _ = on_server(host, &t.server, |h| h.run_session_row_menu_item(item_key, &t.id, tx));
        return;
    }
    if copy::run(host, &t.server, &t.id, id, tx) {
        return;
    }
    if let Some(format) = export::format(id) {
        export::export_session_as(host, &t.server, &t.id, format);
        return;
    }
    if host.run_pin_menu_extra(&t.server, &t.id, id, tx) {
        return;
    }
    if t.spot == Spot::Tab
        && let Some(tab) = t.tab(host)
        && host.run_tab_menu_extra(&tab.uid, id, tx)
    {
        return;
    }
    match id {
        "open" => host.open_session(&t.server, &t.id, tx),
        "open-background" => host.open_session_in_background(&t.server, &t.id),
        "audio-toggle" => {
            if let Some(muted) = host.browser_audio(&t.server, &t.id) {
                host.set_browser_muted(&t.server, &t.id, !muted);
            }
        }
        "mute-toggle" => preferences::update(host, preferences::Kind::Muted, &t.server, &t.id, !preferences::muted(&t.server, &t.id)),
        "rename" => begin_rename(host, t),
        "regenerate-title" => generate_title::regenerate(host, &t.server, &t.id),
        "close" => {
            if let Some(tab) = t.tab(host) {
                host.close_tab(&tab.uid, tx);
            }
        }
        "close-others" | "close-right" => {
            let tabs = closable(host, t);
            let at = tabs.iter().position(|x| t.matches_tab(x)).unwrap_or(0);
            let keep = tabs.get(at).map(|x| x.uid.as_str());
            let gone: Vec<String> = tabs
                .iter()
                .enumerate()
                .filter(|(i, x)| Some(x.uid.as_str()) != keep && (id == "close-others" || *i > at))
                .map(|(_, x)| x.uid.clone())
                .collect();
            // The page's own tab is among the closed: the page goes to the tab the menu was on
            // (official `packages/app/src/shell/tabs/tabs.tsx:671-680`), not to a neighbour of
            // each closed tab in turn, which may be a tab the strip does not show.
            if let Some(keep) = keep
                && host.shown_tab().is_some_and(|shown| gone.contains(&shown))
            {
                host.show_tab(keep, tx);
            }
            for g in gone {
                host.close_tab(&g, tx);
            }
        }
        "archive" => host.archive_session(&t.server, &t.id, tx),
        "unarchive" => host.unarchive_session(&t.server, &t.id),
        "duplicate" => host.duplicate_session(&t.server, &t.id, tx),
        "read" | "unread" => {
            let _ = on_server(host, &t.server, |h| {
                if id == "read" {
                    unread::read(h, &t.id);
                } else {
                    let root = h.root_of(&t.id).to_owned();
                    unread::set(h, &t.server, &root, true);
                }
            });
        }
        "delete" => {
            ask_delete_on(host, &t.server, &t.id);
            if tx.system_screen_reader() && let Some(asked) = host.menus().asked() {
                let title = opencode_i18n::t!("session.delete.title");
                let confirm = opencode_i18n::t!("session.delete.confirm", name = asked.title.as_str());
                let msg = if confirm.starts_with(title) { confirm } else { format!("{title}. {confirm}") };
                tx.announce(msg, rune::LiveRegion::Assertive);
            }
        }
        _ => {}
    }
}

/// The server answered a rename, a delete, an archive or a restore this window sent
/// (`client.session.write`).
pub fn session_write_replied(host: &mut dyn SessionMenuHost, data: &serde_json::Value, error: Option<WireError>, tx: &mut Tx) {
    let session = data["sessionID"].as_str().unwrap_or_default().to_owned();
    let ok = data["ok"].as_bool() == Some(true);
    // What the machines below keep of a failure (an inline note); the toast is said from the
    // typed error itself, once, at the end.
    let why = error.as_ref().map(|e| host.format_wire_error("", e)).unwrap_or_default();
    let why = why.as_str();
    match data["kind"].as_str() {
        Some("rename") => {
            let title = data["title"].as_str().unwrap_or_default().to_owned();
            // An empty title was the ask to generate one: no edit or dialog waits on it.
            if title.is_empty() {
                return generate_title::replied(host, &session, error);
            }
            // The reply comes in on its own server, checked out for it (`servers::runtime::poll`).
            let server = host.active_server();
            let current = host.session(&session).map(|i| i.title.clone());
            // The server's words are shown at the end; a failure without any is the edit's to say.
            let said = if why.is_empty() { rename::Why::Unsaid } else { rename::Why::Refused };
            // A save this window already gave up on (and said so) says nothing more when it fails late.
            if host.menus().gave_up.as_ref().is_some_and(|(s, t)| *s == session && *t == title) {
                host.menus_mut().gave_up = None;
                if !ok {
                    rename::dispatch(
                        host,
                        rename::Event::Replied { session: &session, server: &server, title: &title, ok, current: current.as_deref() },
                        said,
                    );
                    return;
                }
            }
            rename::dispatch(
                host,
                rename::Event::Replied { session: &session, server: &server, title: &title, ok, current: current.as_deref() },
                said,
            );
            let draft = host.menus().dialog_edit.text.clone();
            rename_dialog::dispatch(
                host,
                rename_dialog::Event::Replied { session: &session, server: &server, title: &title, ok, draft: &draft },
                said,
            );
        }
        Some("delete") => {
            let server = host.active_server();
            delete::sent_event(host, delete::SentEvent::Replied { session, server, ok }, why, tx);
        }
        Some("archive") => host.on_archive_replied(session, ok, tx),
        Some("unarchive") => host.on_unarchive_replied(session, ok, why, tx),
        _ => {}
    }
    match (error, data["kind"].as_str()) {
        // Desktop's title for a refused rename, archive or restore is `common.requestFailed`, the
        // server's words under it (`shell/titlebar/tab-nav.tsx:354-357`, `project-session-row.tsx:
        // 276-279`, `session/timeline/controller.tsx:480-482`,
        // `session/commands/use-session-commands.tsx:367`, `:383`).
        (Some(e), Some("rename" | "archive" | "unarchive")) => host.toast_wire_error_titled(opencode_i18n::t!("common.requestFailed"), e),
        (Some(e), _) => host.toast_wire_error(e),
        (None, _) => {}
    }
}

/// ⌃R renames the open session; Esc and ⏎ end an edit; Esc closes Delete's confirmation or the
/// Rename dialog.
pub fn key(host: &mut dyn SessionMenuHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if host.menus().confirming().is_some() {
        if ev.key == Key::Escape {
            cancel_delete(host, tx);
            return true;
        }
        return false;
    }
    if host.menus().rename_dialog_open() {
        if host.menus().dialog_edit.is_composing() {
            return false;
        }
        if ev.key == Key::Escape {
            rename_dialog::cancel(host, tx);
            return true;
        }
        return false;
    }
    if host.menus().renaming().is_some() {
        if host.menus().edit.is_composing() {
            return false;
        }
        match ev.key {
            Key::Escape => finish_rename(host, false),
            Key::Enter if !ev.mods.shift => finish_rename(host, true),
            _ => return false,
        }
        tx.instant();
        return true;
    }
    // Off macOS ⌃R is Ctrl+R, the Browser's reload; a focused pane keeps it, as Desktop's
    // `session.rename` skips plugin panes.
    let pane_owns = host.side_focused() && BROWSER_RELOAD_PAGE.matches_tx(ev, tx);
    if !Bind::Rename.matches_tx(ev, tx) || pane_owns || host.stage_active() {
        return false;
    }
    let Some(id) = host.active_session_id().map(str::to_owned) else {
        return false;
    };
    if host.session(&id).is_none_or(|i| i.parent.is_some()) {
        return false;
    }
    tx.instant();
    let server = host.active_server();
    let target = Target::on(&server, &id, Spot::Header);
    if host.is_narrow() {
        rename_dialog::open(host, &target);
    } else {
        begin_rename(host, &target);
    }
    true
}
