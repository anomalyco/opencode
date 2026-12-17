//! Inline row action buttons and session context menu for New navigation rows
//! (`packages/app/src/shell/navigation/row-actions.tsx`, `opencode#67793`).

use opencode_feature_settings::new_navigation::RowAction;
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use rune::{El, Tx, el, icon, row};
use rune_theme_opencode::icons as ic;

use super::groups::{self, nav_key};
use super::view_model::{SessionRow, Status};
use crate::App;
use crate::session_menu::{Spot, Target};
use crate::tabs::pins::{self, PinRef};

const ACTION_BTN: f32 = 22.0;
const ACTION_GAP: f32 = 2.0;
const ACTION_CLEAR_GAP: f32 = 4.0;
pub(super) const ROW_END_PAD: f32 = 6.0;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum ArchiveAction {
    None,
    Archive,
    Unarchive,
    ShowAgain,
}

impl ArchiveAction {
    pub(super) fn for_row(sr: &SessionRow) -> Self {
        if sr.session.parent_id.is_some() {
            if sr.can_archive() { Self::ShowAgain } else { Self::None }
        } else if sr.archived {
            if sr.session.archived { Self::Unarchive } else { Self::ShowAgain }
        } else {
            Self::Archive
        }
    }
}

fn action_visible(sr: &SessionRow, act: RowAction) -> bool {
    match act {
        RowAction::HideUntilReply => !sr.archived && !sr.session.archived,
        RowAction::Archive => ArchiveAction::for_row(sr) != ArchiveAction::None,
        RowAction::Pin | RowAction::MarkRead => true,
    }
}

pub(super) fn visible_action_count(sr: &SessionRow, actions: &[RowAction]) -> usize {
    actions.iter().filter(|&&a| action_visible(sr, a)).count()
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

/// Resolves the live `recent_page.time` for `(server, id)` at click time so cached sidebar rows
/// never write a stale build-time `hidden_at` timestamp into "Hide until reply".
fn live_activity(s: &mut App, server: &opencode_kit::servers::ServerKey, id: &str, fallback: i64) -> i64 {
    crate::servers::runtime::with_server(s, server, |s| {
        s.session_untracked(id)
            .or_else(|| s.inbox_archived().iter().find(|a| a.id == id))
            .map(|i| s.recent_page.time(i))
    })
    .flatten()
    .unwrap_or(fallback)
}

pub(super) fn inline_actions(p: &Pal, sr: &SessionRow, actions: &[RowAction], always_show: bool, end_pad: f32) -> Option<El> {
    let mut bar = row().key("nav-actions").gap(ACTION_GAP).center_y();
    let mut count = 0usize;
    let archive_act = ArchiveAction::for_row(sr);
    for &act in actions {
        if !action_visible(sr, act) {
            continue;
        }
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
                if matches!(archive_act, ArchiveAction::Unarchive | ArchiveAction::ShowAgain) {
                    t!("navigation.rowAction.undo.archive")
                } else {
                    t!("navigation.rowAction.archive")
                },
            ),
            RowAction::Pin => (&PIN, if pinned { t!("navigation.rowAction.undo.pin") } else { t!("navigation.rowAction.pin") }),
            RowAction::MarkRead => (&ic::CHECK, if sr.status == Status::Unread { t!("navigation.rowAction.markRead") } else { t!("navigation.rowAction.undo.markRead") }),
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
                match act {
                    RowAction::Archive => match archive_act {
                        ArchiveAction::Unarchive => {
                            crate::session_menu::preferences::show_again(s, &srv, &id);
                            crate::servers::runtime::with_server(s, &srv, |s| s.unarchive_session(&id));
                        }
                        ArchiveAction::ShowAgain => {
                            crate::session_menu::preferences::show_again(s, &srv, &id);
                        }
                        ArchiveAction::Archive => {
                            super::archive::select_next_if_current(s, &uid, tx);
                            crate::servers::runtime::with_server(s, &srv, |s| s.archive_session(&id, tx));
                        }
                        ArchiveAction::None => {}
                    }
                    RowAction::Pin => {
                        let r = PinRef::new(srv.clone(), id.clone());
                        pins::update(s, |d| if pinned { d.unpin(&r) } else { d.pin(r) });
                    }
                    RowAction::MarkRead => {
                        let target = Target::on(&srv, &id, Spot::Row);
                        let cmd = if crate::session_menu::unread::manual(s, &srv, &id) { "read" } else { "unread" };
                        crate::session_menu::run(s, &target, cmd, tx);
                    }
                    RowAction::HideUntilReply => {
                        super::archive::select_next_if_current(s, &uid, tx);
                        let live = live_activity(s, &srv, &id, activity);
                        crate::session_menu::preferences::hide_until_reply(s, &srv, &id, live);
                    }
                }
                super::archive::animate_unless_switched(s, &before, tx);
            })
            .child(icon(glyph, 13.0).color(p.icon_muted));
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
    let target = Target::on(server, id, Spot::Row);
    let key = nav_key(server, id);
    let regenerating = s.kernel.slots.get(&crate::session_menu::MENUS).generating(server, id);
    let subagent = crate::servers::runtime::with_server(s, server, |s| s.session(id).is_some_and(|i| i.parent.is_some())).unwrap_or(false);
    let read = crate::servers::runtime::with_server(s, server, |s| {
        crate::session_menu::lines(s, &target).into_iter().find_map(|line| match line {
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
        ArchiveAction::Unarchive | ArchiveAction::ShowAgain => Some(Item::new("unarchive", t!("sidebar.inbox.unarchive"))),
    };
    menu = menu
        .item(Item::new("export", format!("{}\u{2026}", t!("common.export"))).enabled(!s.exporting(server, id)))
        .separator()
        .items((!archived).then(|| Item::new("hide-until-reply", t!("navigation.rowAction.hideUntilReply"))))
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
            "pin" => {
                let r = PinRef::new(srv.clone(), sid.clone());
                pins::update(s, |d| if pinned { d.unpin(&r) } else { d.pin(r) });
            }
            "pin-up" => super::pin_drag::move_by(s, &srv, &sid, -1),
            "pin-down" => super::pin_drag::move_by(s, &srv, &sid, 1),
            "mute" => crate::session_menu::preferences::update(
                s,
                crate::session_menu::preferences::Kind::Muted,
                &srv,
                &sid,
                !muted,
            ),
            "hide-until-reply" => {
                super::archive::select_next_if_current(s, &row_uid, tx);
                let live = live_activity(s, &srv, &sid, activity);
                crate::session_menu::preferences::hide_until_reply(s, &srv, &sid, live);
            }
            "archive" => {
                if archive_action == ArchiveAction::Archive {
                    super::archive::select_next_if_current(s, &row_uid, tx);
                    crate::servers::runtime::with_server(s, &srv, |s| s.archive_session(&sid, tx));
                }
            }
            "unarchive" => match archive_action {
                ArchiveAction::Unarchive => {
                    crate::session_menu::preferences::show_again(s, &srv, &sid);
                    crate::servers::runtime::with_server(s, &srv, |s| s.unarchive_session(&sid));
                }
                ArchiveAction::ShowAgain => {
                    crate::session_menu::preferences::show_again(s, &srv, &sid);
                }
                ArchiveAction::Archive | ArchiveAction::None => {}
            }
            "delete" => s.ask_delete_on(&srv, &sid),
            other => crate::session_menu::run(s, &target, other, tx),
        }
        super::archive::animate_unless_switched(s, &before, tx);
    });
}
