//! Inline row action buttons and session context menu for New navigation rows
//! (`packages/app/src/shell/navigation/row-actions.tsx`, `opencode#67793`).

use std::rc::Rc;

use opencode_feature_settings::new_navigation::RowAction;
use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use rune::{El, Tx, el, icon, row};
use rune_theme_opencode::icons as ic;

use super::groups::{self, nav_key};
use super::row::BUSY_GLYPH;
use super::view_model::{ListView, Row, SessionRow, Status};
use crate::App;
use crate::session_menu::{Spot, Target};
use crate::tabs::pins::{self, PinRef};

const ACTION_BTN: f32 = 22.0;
const ACTION_ICON: f32 = 13.0;
const ACTION_GAP: f32 = 2.0;
const ACTION_CLEAR_GAP: f32 = 4.0;
pub(super) const ROW_END_PAD: f32 = 6.0;
/// How far right of the row's end padding the action bar sits, so the archive glyph lines up
/// optically with the busy spinner (`status_mark`, `BUSY_GLYPH` centred in a 16 pt cell). Both
/// ink 1/16 short of their box edge (the radar dots and the archive path each span 1..15 of 16),
/// so the first terms put their ink edges flush; the archive's solid lid reads heavier than the
/// spinner's faint outer dots, so it sits `OPTICAL_INSET` further in.
pub(super) const ACTION_END_SHIFT: f32 =
    (ACTION_BTN - ACTION_ICON) / 2.0 + ACTION_ICON / 16.0 - (16.0 - BUSY_GLYPH) / 2.0 - BUSY_GLYPH / 16.0 - OPTICAL_INSET;
const OPTICAL_INSET: f32 = 1.0;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum ArchiveAction {
    None,
    Archive,
    Unarchive,
    ShowAgain,
}

impl ArchiveAction {
    pub(super) fn for_row(sr: &SessionRow, enabled: bool) -> Self {
        if enabled {
            if sr.session.archived {
                return if sr.session.parent_id.is_none() { Self::Unarchive } else { Self::None };
            }
            if sr.session.hidden || sr.hidden_until_reply {
                return Self::ShowAgain;
            }
        }
        if sr.session.parent_id.is_some() {
            if sr.can_archive() { Self::ShowAgain } else { Self::None }
        } else if sr.archived {
            if sr.session.archived { Self::Unarchive } else { Self::ShowAgain }
        } else {
            Self::Archive
        }
    }
}

fn visible_actions<'a>(sr: &'a SessionRow, actions: &'a [RowAction], enabled: bool) -> impl Iterator<Item = RowAction> + 'a {
    let order = if enabled { &RowAction::CANONICAL[..] } else { actions };
    order.iter().copied().filter(move |&act| {
        if enabled && !actions.contains(&act) && !(sr.pinned && act == RowAction::Pin) {
            return false;
        }
        match act {
            RowAction::HideUntilReply => !sr.archived && !sr.session.archived
                && !(enabled && (sr.surfaced || sr.hidden_until_reply || sr.session.hidden)),
            RowAction::Archive => ArchiveAction::for_row(sr, enabled) != ArchiveAction::None,
            RowAction::Pin | RowAction::MarkRead => true,
        }
    })
}

pub(super) fn visible_action_count(sr: &SessionRow, actions: &[RowAction], enabled: bool) -> usize {
    visible_actions(sr, actions, enabled).count()
}

pub(super) fn actions_clear(count: usize) -> f32 {
    if count == 0 { 0.0 } else { count as f32 * ACTION_BTN + (count - 1) as f32 * ACTION_GAP + ACTION_CLEAR_GAP }
}

/// Desktop's `pin` glyph (`packages/ui/src/icons/catalog.ts`).
static PIN: rune::Icon = rune::Icon {
    name: "pin",
    view: 16.0,
    body: r#"<path d="M9.5 2.5L13.5 6.5M10.5 3.5L7.5 6.5H5.5L9.5 10.5V8.5L12.5 5.5M7.5 8.5L2.5 13.5" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

/// Hide-until-reply glyph (eye with diagonal slash, matching `packages/ui/src/icons/catalog.ts` eye).
static EYE_OFF: rune::Icon = rune::Icon {
    name: "eye-off",
    view: 16.0,
    body: r#"<path d="M2.5 2.5L13.5 13.5M6.3 6.3A2 2 0 0 0 9.7 9.7M4.2 5.4C2.9 6.2 2 7.1 1.5 8C2.5 9.5 4.5 12 8 12C9.2 12 10.3 11.7 11.2 11.1M7 4.1C7.3 4 7.7 4 8 4C11.5 4 13.5 6.5 14.5 8C14.1 8.6 13.5 9.3 12.8 10" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

fn unread(sr: &SessionRow) -> bool {
    matches!(sr.session.status, Status::Unread | Status::Failed) || matches!(sr.status, Status::Unread | Status::Failed)
}

fn session_row<'a>(view: &'a ListView, uid: &str) -> Option<&'a SessionRow> {
    view.sections.iter().flat_map(|sec| &sec.rows).find_map(|row| match row {
        Row::Session(sr) if sr.uid() == uid => Some(sr),
        _ => None,
    })
}

/// Keep keyboard focus in the virtualized list, even if a move puts the row behind a collapsed header.
pub(super) fn recover_focus(s: &App, uid: Option<&str>, tx: &mut Tx) {
    if let Some(uid) = uid {
        let (_, view) = super::cached_view(s);
        if let Some(row) = view.sections.iter().flat_map(|sec| &sec.rows).find(|row| row.uid() == uid) {
            super::list::reveal(s, uid, tx);
            tx.focus_when_shown(row.element_key(), true);
            return;
        }
    }
    tx.focus("nav-new", true);
}

impl App {
    /// Capture the rendered order: the delete handler has already removed the session
    /// from the server snapshot by the time it asks the shell to close its tabs.
    pub(crate) fn nav_delete_order(&self, tx: &Tx) -> Option<Rc<[String]>> {
        if !self.settings.new_navigation.enabled
            || self.nav_surface() != crate::tabs::actions::NavSurface::Sessions
            || !(tx.by_keys() || tx.focus_visible())
        {
            return None;
        }
        super::state(self).view_cache.borrow().as_ref().map(|v| Rc::clone(&v.list.order))
    }

    pub(crate) fn nav_focus_after_delete(&self, before: Option<Rc<[String]>>, tx: &mut Tx) {
        let Some(before) = before else { return };
        let (_, view) = super::cached_view(self);
        let remaining: rustc_hash::FxHashSet<_> = view.order.iter().map(String::as_str).collect();
        let Some(at) = before.iter().position(|uid| !remaining.contains(uid.as_str())) else { return };
        let next = before[at + 1..].iter().chain(before[..at].iter().rev())
            .find(|uid| remaining.contains(uid.as_str()));
        recover_focus(self, next.map(String::as_str), tx);
    }
}

#[derive(Clone, Copy)]
enum Action {
    Archive,
    Restore,
    ShowAgain,
    Pin,
    Unpin,
    Read,
    Unread,
    Hide,
}

impl Action {
    fn announce(self, title: &str, tx: &mut Tx) {
        let message = match self {
            Self::Archive => t!("navigation.announce.archived", title = title),
            Self::Restore | Self::ShowAgain => t!("navigation.announce.restored", title = title),
            Self::Pin => t!("navigation.announce.pinned", title = title),
            Self::Unpin => t!("navigation.announce.unpinned", title = title),
            Self::Read => t!("navigation.announce.markedRead", title = title),
            Self::Unread => t!("navigation.announce.markedUnread", title = title),
            Self::Hide => t!("navigation.announce.hidden", title = title),
        };
        tx.announce(message, rune::LiveRegion::Polite);
    }
}

fn run(s: &mut App, server: &ServerKey, id: &str, uid: &str, activity: i64, action: Action, tx: &mut Tx) {
    let enabled = s.settings.new_navigation.enabled;
    let view = enabled.then(|| super::cached_view(s).1);
    let keyboard = enabled && (tx.by_keys() || tx.focus_visible());
    let next = view.as_ref().filter(|_| keyboard).and_then(|v| super::archive::next_after_removal(v, uid));
    match action {
        Action::Archive => {
            super::archive::select_next_if_current(s, uid, tx);
            crate::servers::runtime::with_server(s, server, |s| s.archive_session(id, tx));
        }
        Action::Restore => {
            crate::servers::runtime::with_server(s, server, |s| s.restore_nav_session(id, tx));
        }
        Action::ShowAgain => {
            if !s.sidebar_inbox.moves.pending(server, id) {
                super::hide::restore(s, server, id);
            }
        }
        Action::Pin | Action::Unpin => {
            let r = PinRef::new(server.clone(), id.to_owned());
            pins::update(s, |d| if matches!(action, Action::Unpin) { d.unpin(&r) } else { d.pin(r) });
        }
        Action::Read | Action::Unread => {
            let target = Target::on(server, id, Spot::Row);
            crate::session_menu::run(s, &target, if matches!(action, Action::Read) { "read" } else { "unread" }, tx);
        }
        Action::Hide => {
            super::archive::select_next_if_current(s, uid, tx);
            let live = super::hide::live_activity(s, server, id, activity);
            crate::session_menu::preferences::hide_until_reply(s, server, id, live);
        }
    }
    if let Some(row) = view.as_ref().and_then(|v| session_row(v, uid)) {
        action.announce(&row.session.title, tx);
    }
    if keyboard {
        let moved = matches!(action, Action::Archive | Action::Hide);
        let keep = !moved && session_row(&super::cached_view(s).1, uid).is_some();
        recover_focus(s, if keep { Some(uid) } else { next.as_deref() }, tx);
    }
}

pub(super) fn inline_actions(p: &Pal, sr: &SessionRow, actions: &[RowAction], always_show: bool, end_pad: f32, enabled: bool) -> Option<El> {
    let mut bar = row().key("nav-actions").gap(ACTION_GAP).center_y();
    let mut count = 0usize;
    let archive_act = ArchiveAction::for_row(sr, enabled);
    let mark_read = if enabled { unread(sr) } else { sr.status == Status::Unread };
    for act in visible_actions(sr, actions, enabled) {
        count += 1;
        let (srv, id, uid, activity, pinned) = (
            sr.session.server.clone(),
            sr.session.id.clone(),
            sr.uid().to_owned(),
            sr.session.activity,
            sr.pinned,
        );
        let (glyph, label) = match act {
            RowAction::Archive => (
                &ic::ARCHIVE,
                if enabled && archive_act == ArchiveAction::ShowAgain {
                    t!("sidebar.recent.unhide")
                } else if matches!(archive_act, ArchiveAction::Unarchive | ArchiveAction::ShowAgain) {
                    t!("navigation.rowAction.undo.archive")
                } else {
                    t!("navigation.rowAction.archive")
                },
            ),
            RowAction::Pin => (&PIN, if pinned { t!("navigation.rowAction.undo.pin") } else { t!("navigation.rowAction.pin") }),
            RowAction::MarkRead => (&ic::CHECK, if mark_read { t!("navigation.rowAction.markRead") } else { t!("navigation.rowAction.undo.markRead") }),
            RowAction::HideUntilReply => (&EYE_OFF, t!("navigation.rowAction.hideUntilReply")),
        };
        let btn = el()
            .key(format!("nav-act-{}-{}", act.name(), sr.uid()))
            .role("button")
            .label_static(label)
            .help(label)
            .focusable(true)
            .size(ACTION_BTN, ACTION_BTN)
            .radius(4.0)
            .center()
            .focus_inset(p)
            .hover(p.layer2)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                let before = (*s.route).clone();
                let action = match act {
                    RowAction::Archive => match archive_act {
                        ArchiveAction::Unarchive => Action::Restore,
                        ArchiveAction::ShowAgain => Action::ShowAgain,
                        ArchiveAction::Archive => Action::Archive,
                        ArchiveAction::None => return,
                    },
                    RowAction::Pin if pinned => Action::Unpin,
                    RowAction::Pin => Action::Pin,
                    RowAction::MarkRead => {
                        let read = if enabled { mark_read } else { crate::session_menu::unread::manual(s, &srv, &id) };
                        if read { Action::Read } else { Action::Unread }
                    }
                    RowAction::HideUntilReply => Action::Hide,
                };
                run(s, &srv, &id, &uid, activity, action, tx);
                super::archive::animate_unless_switched(s, &before, tx);
            })
            .child(icon(glyph, ACTION_ICON).color(p.icon_muted));
        bar = bar.child(btn);
    }
    if count == 0 {
        return None;
    }
    // Always pin out of flow so 22 pt action buttons never expand a 28 pt single-line row
    // (`py(6.0)` -> 34 pt) when the context menu opens or on touch/no-hover devices.
    let pinned = bar.pin(None, Some(0.0), Some(end_pad), Some(0.0));
    Some(if always_show { pinned } else { pinned.group_opacity(0.0, 1.0) })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn open_session_menu(
    s: &mut App,
    server: &opencode_kit::servers::ServerKey,
    id: &str,
    uid: &str,
    activity: i64,
    pinned: bool,
    archived: bool,
    archive_action: ArchiveAction,
    press: rune::PointerPress,
    tx: &mut Tx,
) {
    crate::session_menu::hydrate(s);
    let enabled = s.settings.new_navigation.enabled;
    let view = enabled.then(|| super::cached_view(s).1);
    let sr = view.as_ref().and_then(|v| session_row(v, uid));
    let away = archived || enabled && matches!(archive_action, ArchiveAction::Unarchive | ArchiveAction::ShowAgain)
        || sr.is_some_and(|r| r.session.archived || r.surfaced || r.session.hidden || r.hidden_until_reply);
    let target = Target::on(server, id, Spot::Row);
    let key = nav_key(server, id);
    let regenerating = s.kernel.slots.get(&crate::session_menu::MENUS).generating(server, id);
    let subagent = crate::servers::runtime::with_server(s, server, |s| s.session(id).is_some_and(|i| i.parent.is_some())).unwrap_or(false);
    let read = crate::servers::runtime::with_server(s, server, |s| {
        // Read and unread both act on the family root, including its idle mark and manual override.
        let root_target = enabled.then(|| Target::on(server, s.root_of(id), Spot::Row));
        crate::session_menu::lines(s, root_target.as_ref().unwrap_or(&target)).into_iter().find_map(|line| match line {
            crate::session_menu::Line::Item(i) if matches!(i.id, "read" | "unread") => Some(Item::new(i.id, i.title)),
            _ => None,
        })
    })
    .flatten();
    let copy_sub = crate::servers::runtime::with_server(s, server, |s| crate::session_menu::copy::submenu(s, server, id)).flatten();
    let muted = crate::session_menu::preferences::muted(server, id);
    let mut menu = Menu::new(t!("command.category.session"))
        .item(Item::new("rename", t!("common.rename")).enabled(!regenerating))
        .item(Item::new("regenerate-title", t!("common.regenerateTitle")).enabled(!subagent && !regenerating))
        .item(Item::new("pin", if pinned { t!("sidebar.recent.unpin") } else { t!("sidebar.recent.pin") }));
    // Rune-only (`pin_drag.rs`): official Recent's pinned rows offer these (`sidebar.recent.moveUp`).
    if let Some((at, count)) = super::pin_drag::position(s, server, id).filter(|&(_, count)| count > 1) {
        menu = menu
            .item(Item::new("pin-up", t!("sidebar.recent.moveUp")).enabled(at > 0))
            .item(Item::new("pin-down", t!("sidebar.recent.moveDown")).enabled(at + 1 < count));
    }
    for line in groups::group_menu_lines(s, &key) {
        if let crate::session_menu::Line::Sub { id: sid, title, menu: sub } = line {
            menu = menu.submenu(sid, title, sub);
        }
    }
    menu = menu
        .items(read)
        .items((!id.is_empty()).then(|| Item::new("mute", if muted { t!("sidebar.recent.unmute") } else { t!("sidebar.recent.mute") })))
        .separator();
    if let Some(crate::session_menu::Line::Sub { id: sid, title, menu: sub }) = copy_sub {
        menu = menu.submenu(sid, title, sub);
    }
    let archive_item = match archive_action {
        ArchiveAction::None => None,
        ArchiveAction::Archive => Some(Item::new("archive", t!("common.archive"))),
        ArchiveAction::ShowAgain if enabled => Some(Item::new("unarchive", t!("sidebar.recent.unhide"))),
        ArchiveAction::Unarchive | ArchiveAction::ShowAgain => Some(Item::new("unarchive",
            if enabled { t!("navigation.rowAction.undo.archive") } else { t!("sidebar.inbox.unarchive") },
        )),
    };
    menu = menu
        .item(Item::new("export", format!("{}\u{2026}", t!("common.export"))).enabled(!s.exporting(server, id)))
        .separator()
        .items((!away).then(|| Item::new("hide-until-reply", t!("navigation.rowAction.hideUntilReply"))))
        .items(archive_item)
        .item(Item::new("delete", format!("{}\u{2026}", t!("common.delete"))).danger(true));
    let (srv, sid, row_uid) = (server.clone(), id.to_owned(), uid.to_owned());
    s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = Some(target.clone());
    tx.instant();
    popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
        s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = None;
        tx.instant();
        let Some(picked) = picked else { return };
        let before = (*s.route).clone();
        if groups::run_group_menu(s, &key, picked, tx) {
            super::archive::animate_unless_switched(s, &before, tx);
            return;
        }
        match picked {
            "rename" => s.open_rename_dialog(&target),
            "pin" => run(s, &srv, &sid, &row_uid, activity, if pinned { Action::Unpin } else { Action::Pin }, tx),
            "read" => run(s, &srv, &sid, &row_uid, activity, Action::Read, tx),
            "unread" => run(s, &srv, &sid, &row_uid, activity, Action::Unread, tx),
            "pin-up" => super::pin_drag::move_by(s, &srv, &sid, -1),
            "pin-down" => super::pin_drag::move_by(s, &srv, &sid, 1),
            "mute" => crate::session_menu::preferences::update(
                s,
                crate::session_menu::preferences::Kind::Muted,
                &srv,
                &sid,
                !muted,
            ),
            "hide-until-reply" => run(s, &srv, &sid, &row_uid, activity, Action::Hide, tx),
            "archive" => {
                if archive_action == ArchiveAction::Archive {
                    run(s, &srv, &sid, &row_uid, activity, Action::Archive, tx);
                }
            }
            "unarchive" => match archive_action {
                ArchiveAction::Unarchive => run(s, &srv, &sid, &row_uid, activity, Action::Restore, tx),
                ArchiveAction::ShowAgain => run(s, &srv, &sid, &row_uid, activity, Action::ShowAgain, tx),
                ArchiveAction::Archive | ArchiveAction::None => {}
            },
            "delete" => s.ask_delete_on(&srv, &sid),
            other => crate::session_menu::run(s, &target, other, tx),
        }
        super::archive::animate_unless_switched(s, &before, tx);
    });
}
