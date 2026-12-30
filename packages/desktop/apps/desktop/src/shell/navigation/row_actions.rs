//! Inline row action buttons and session context menu for New navigation rows
//! (`packages/app/src/shell/navigation/row-actions.tsx`, `opencode#67793`).

use opencode_feature_settings::new_navigation::{HideAction, RowAction};
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use rune::{El, Tx, el, icon, row};
use rune_theme_opencode::icons as ic;

use super::view_model::{SessionRow, Status};
use crate::App;
use crate::session_menu::{Spot, Target};
use crate::tabs::pins::{self, PinRef};

pub(crate) const ACTION_BTN: f32 = 22.0;
pub(crate) const ACTION_GAP: f32 = 2.0;
const ACTION_CLEAR_GAP: f32 = 4.0;
pub(super) const ROW_END_PAD: f32 = 6.0;
/// The last action centres on the 16 pt status column, so it reaches this far past it.
pub(super) const STATUS_OVERHANG: f32 = (ACTION_BTN - 16.0) * 0.5;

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

/// The session an action button acts on: a Recent row's, or a side tab's in the Sidebar sorted by Manual.
pub(crate) struct ActionRow<'a> {
    pub server: &'a opencode_kit::servers::ServerKey,
    pub id: &'a str,
    pub uid: &'a str,
    pub activity: i64,
    pub pinned: bool,
    pub unread: bool,
    /// Neither archived nor shown again from the archive: Hide applies.
    pub hideable: bool,
    /// In the Hidden section: Hide's button shows it again instead.
    pub unhide: bool,
    /// In the Hidden section or archived on the server.
    pub closed: bool,
}

impl<'a> ActionRow<'a> {
    pub(super) fn of(sr: &'a SessionRow) -> Self {
        Self {
            server: &sr.session.server,
            id: sr.session.id.as_str(),
            uid: sr.uid(),
            activity: sr.session.activity,
            pinned: sr.pinned,
            unread: sr.status == Status::Unread,
            hideable: !sr.archived && !sr.session.archived,
            unhide: ArchiveAction::for_row(sr) == ArchiveAction::ShowAgain,
            closed: sr.archived || sr.session.archived,
        }
    }
}

fn action_visible(row: &ActionRow<'_>, act: RowAction) -> bool {
    match act {
        RowAction::HideUntilReply => row.hideable,
        RowAction::Archive => !row.closed,
        RowAction::Pin | RowAction::MarkRead => true,
    }
}

pub(crate) fn visible_action_count(row: &ActionRow<'_>, actions: &[RowAction]) -> usize {
    actions.iter().filter(|&&a| action_visible(row, a)).count() + usize::from(row.closed)
}

/// Restores a locally hidden row: clears the host hide preference and asks Simple Archive to
/// drop any of its own hidden record (and ownership) for the session.
pub(super) fn restore_local(s: &mut App, server: &opencode_kit::servers::ServerKey, id: &str, tx: &mut Tx) {
    super::hide::unhide(s, server, id);
    let _ = crate::plugin_host::run_slash(s, "simple-archive.restore-session", id, tx);
}

pub(crate) fn actions_clear(count: usize) -> f32 {
    if count == 0 { 0.0 } else { count as f32 * ACTION_BTN + (count - 1) as f32 * ACTION_GAP + ACTION_CLEAR_GAP }
}

/// Desktop's `pin` glyph (`packages/ui/src/icons/catalog.ts`).
pub(crate) static PIN: rune::Icon = rune::Icon {
    name: "pin",
    view: 16.0,
    body: r#"<path d="M9.5 2.5L13.5 6.5M10.5 3.5L7.5 6.5H5.5L9.5 10.5V8.5L12.5 5.5M7.5 8.5L2.5 13.5" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

/// Hide-until-reply glyph (eye with diagonal slash, matching `packages/ui/src/icons/catalog.ts` eye).
pub(crate) static EYE_OFF: rune::Icon = rune::Icon {
    name: "eye-off",
    view: 16.0,
    body: r#"<path d="M2.5 2.5L13.5 13.5M6.3 6.3A2 2 0 0 0 9.7 9.7M4.2 5.4C2.9 6.2 2 7.1 1.5 8C2.5 9.5 4.5 12 8 12C9.2 12 10.3 11.7 11.2 11.1M7 4.1C7.3 4 7.7 4 8 4C11.5 4 13.5 6.5 14.5 8C14.1 8.6 13.5 9.3 12.8 10" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

/// Archive box glyph, matching the Archive action's mark.
pub(crate) static ARCHIVE: rune::Icon = rune::Icon {
    name: "archive",
    view: 16.0,
    body: r#"<path d="M2.5 5.5H13.5V13H2.5ZM1.5 3H14.5V5.5H1.5ZM6 8.25H10" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/> "#,
};

/// Shows a hidden session again (`packages/ui/src/icons/catalog.ts` eye).
pub(crate) static EYE: rune::Icon = rune::Icon {
    name: "eye",
    view: 16.0,
    body: r#"<path d="M1.5 8C2.5 6.5 4.5 4 8 4C11.5 4 13.5 6.5 14.5 8C13.5 9.5 11.5 12 8 12C4.5 12 2.5 9.5 1.5 8ZM10 8A2 2 0 1 1 6 8A2 2 0 0 1 10 8Z" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

/// Resolves the live `recent_page` activity time (derived from `time.idle`) for `(server, id)` at
/// click time so cached sidebar rows never write a stale build-time `hidden_at` timestamp into
/// "Hide until reply".
pub(super) fn live_activity(s: &mut App, server: &opencode_kit::servers::ServerKey, id: &str, fallback: i64) -> i64 {
    crate::servers::runtime::with_server(s, server, |s| {
        s.session_untracked(id)
            .or_else(|| s.inbox_archived().iter().find(|a| a.id == id))
            .map(|i| s.recent_page.time(i))
    })
    .flatten()
    .unwrap_or(fallback)
}

const HOUR_MS: i64 = 60 * 60 * 1000;

/// Hide's choices: for a while, until the agent replies, or for good.
const HIDE_FOR: [(&str, i64); 4] = [("1h", HOUR_MS), ("4h", 4 * HOUR_MS), ("1d", 24 * HOUR_MS), ("1w", 7 * 24 * HOUR_MS)];

/// The Hide submenu; picks come back as `hide:<choice>`. Standing on its own (`verb`), each
/// choice says Hide so the menu reads as what it does.
pub(crate) fn hide_menu(title: &str, verb: bool) -> Menu {
    let labels = if verb {
        [t!("rune.navigation.hide.verb.1h"), t!("rune.navigation.hide.verb.4h"), t!("rune.navigation.hide.verb.1d"), t!("rune.navigation.hide.verb.1w")]
    } else {
        [t!("rune.navigation.hide.1h"), t!("rune.navigation.hide.4h"), t!("rune.navigation.hide.1d"), t!("rune.navigation.hide.1w")]
    };
    let (reply, forever) = if verb {
        (t!("rune.navigation.hide.verb.reply"), t!("rune.navigation.hide.verb.forever"))
    } else {
        (t!("rune.navigation.hide.reply"), t!("rune.navigation.hide.forever"))
    };
    HIDE_FOR
        .iter()
        .zip(labels)
        .fold(Menu::new(title).min_width(160.0), |m, ((id, _), label)| {
            m.item(Item::new(format!("hide:{id}"), label))
        })
        .separator()
        .item(Item::new("hide:reply", reply))
        .item(Item::new("hide:forever", forever))
}

/// Hides `(server, id)` on a middle click: uses the configured quick-hide choice when the Hide
/// row action is enabled with a specific choice, otherwise hides until the next reply.
pub(crate) fn quick_hide(s: &mut App, server: &opencode_kit::servers::ServerKey, id: &str, activity: i64, tx: &mut Tx) {
    tx.instant();
    let before = (*s.route).clone();
    let nav = &s.settings.new_navigation;
    let picked = if nav.row_actions.contains(&RowAction::HideUntilReply) {
        match nav.hide_action {
            HideAction::Hour => "hide:1h",
            HideAction::FourHours => "hide:4h",
            HideAction::Day => "hide:1d",
            HideAction::Week => "hide:1w",
            HideAction::Forever => "hide:forever",
            HideAction::Reply | HideAction::Ask => "hide:reply",
        }
    } else {
        "hide:reply"
    };
    apply_hide(s, server, id, activity, picked, tx);
    super::archive::animate_unless_switched(s, &before, tx);
}

/// Applies a `hide:<choice>` pick to `(server, id)`; `false` when `picked` isn't one.
pub(crate) fn apply_hide(s: &mut App, server: &opencode_kit::servers::ServerKey, id: &str, activity: i64, picked: &str, tx: &mut Tx) -> bool {
    let Some(choice) = picked.strip_prefix("hide:") else { return false };
    pins::unpin_session(s, id);
    super::archive::select_next_if_current(s, &crate::tabs::session_uid(server, id), tx);
    match choice {
        "reply" => {
            let live = live_activity(s, server, id, activity);
            // Hiding until the next reply settles the current run as read. Only a new terminal
            // idle mark (activity > hidden_at) or a request brings the session back, as unread.
            crate::servers::runtime::with_server(s, server, |s| {
                crate::session_menu::unread::read(s, id);
            });
            crate::session_menu::preferences::hide_until_reply(s, server, id, live);
        }
        "forever" => crate::session_menu::preferences::update(s, crate::session_menu::preferences::Kind::Hidden, server, id, true),
        other => {
            if let Some((_, ms)) = HIDE_FOR.iter().find(|(c, _)| *c == other) {
                let until = s.now_minute_ms() + ms;
                crate::session_menu::preferences::hide_until(s, server, id, until);
            }
        }
    }
    true
}

pub(super) fn inline_actions(p: &Pal, sr: &SessionRow, actions: &[RowAction], always_show: bool, lane_h: f32) -> Option<El> {
    // Pin out of flow at the end of the first line, the last button centred on the status column,
    // so 22 pt buttons never grow the row or move the columns they cover.
    let pinned = action_bar(p, &ActionRow::of(sr), actions)?.pin(None, Some((lane_h - ACTION_BTN) * 0.5), Some(-STATUS_OVERHANG), None);
    Some(if always_show { pinned } else { pinned.group_opacity(0.0, 1.0) })
}

/// The enabled actions' buttons in a row, laid out in flow for the caller to place.
pub(crate) fn action_bar(p: &Pal, target: &ActionRow<'_>, actions: &[RowAction]) -> Option<El> {
    let mut bar = row().key("nav-actions").gap(ACTION_GAP).center_y();
    let mut count = 0usize;
    for &act in actions {
        if !action_visible(target, act) {
            continue;
        }
        count += 1;
        let (srv, id, activity, pinned, unread, unhide) = (target.server.clone(), target.id.to_owned(), target.activity, target.pinned, target.unread, target.unhide);
        let (glyph, label) = match act {
            RowAction::Pin => (&PIN, if pinned { t!("navigation.rowAction.undo.pin") } else { t!("navigation.rowAction.pin") }),
            RowAction::MarkRead => (&ic::CHECK, if unread { t!("navigation.rowAction.markRead") } else { t!("navigation.rowAction.undo.markRead") }),
            RowAction::HideUntilReply if unhide => (&EYE, t!("sidebar.recent.unhide")),
            RowAction::HideUntilReply => (&EYE_OFF, t!("rune.navigation.rowAction.hide")),
            RowAction::Archive => (&ARCHIVE, t!("navigation.rowAction.archive")),
        };
        let btn_key = format!("nav-act-{}-{}", act.name(), target.uid);
        let anchor = btn_key.clone();
        let btn = el()
            .key(btn_key)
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
                    RowAction::Pin => {
                        let r = PinRef::new(srv.clone(), id.clone());
                        pins::update(s, |d| if pinned { d.unpin(&r) } else { d.pin(r) });
                    }
                    RowAction::MarkRead => {
                        let target = Target::on(&srv, &id, Spot::Row);
                        crate::session_menu::run(s, &target, if unread { "read" } else { "unread" }, tx);
                    }
                    RowAction::Archive => {
                        crate::servers::runtime::with_server(s, &srv, |s| s.archive_session(&id, tx));
                    }
                    RowAction::HideUntilReply if unhide => super::hide::unhide(s, &srv, &id),
                    RowAction::HideUntilReply if s.settings.new_navigation.hide_action != HideAction::Ask => {
                        let picked = format!("hide:{}", s.settings.new_navigation.hide_action.name());
                        apply_hide(s, &srv, &id, activity, &picked, tx);
                    }
                    RowAction::HideUntilReply => {
                        let (srv, id) = (srv.clone(), id.clone());
                        let menu = hide_menu(t!("rune.navigation.rowAction.hide"), false);
                        popup::open_drawn(s, menu, anchor.clone(), tx, move |s: &mut App, picked, tx| {
                            let Some(picked) = picked else { return };
                            tx.instant();
                            let before = (*s.route).clone();
                            apply_hide(s, &srv, &id, activity, picked, tx);
                            super::archive::animate_unless_switched(s, &before, tx);
                        });
                        return;
                    }
                }
                super::archive::animate_unless_switched(s, &before, tx);
            })
            .child(icon(glyph, 13.0).color(p.icon_muted));
        bar = bar.child(btn);
    }
    if target.closed {
        count += 1;
        let (srv, id, unhide) = (target.server.clone(), target.id.to_owned(), target.unhide);
        let label = if unhide { t!("sidebar.recent.unhide") } else { t!("command.session.unarchive") };
        bar = bar.child(
            el()
                .key(format!("nav-act-restore-{}", target.uid))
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
                    if unhide {
                        restore_local(s, &srv, &id, tx);
                    } else {
                        crate::servers::runtime::with_server(s, &srv, |s| s.unarchive_session(&id));
                    }
                    super::archive::animate_unless_switched(s, &before, tx);
                })
                .child(icon(&ic::OUTLINE_RESET, 13.0).color(p.icon_muted)),
        );
    }
    (count > 0).then_some(bar)
}

/// Compact menu for a hidden or archived session: rename, copy, export, plugin items
/// (Change Project), pin, unhide/unarchive, and delete.
fn open_hidden_session_menu(
    s: &mut App,
    server: &opencode_kit::servers::ServerKey,
    id: &str,
    server_archived: bool,
    press: rune::PointerPress,
    tx: &mut Tx,
) {
    crate::session_menu::hydrate(s);
    let target = Target::on(server, id, Spot::Row);
    let regenerating = s.kernel.slots.get(&crate::session_menu::MENUS).generating(server, id);
    let (copy_sub, plugins) = crate::servers::runtime::with_server(s, server, |s| {
        (
            crate::session_menu::copy::submenu(s, server, id),
            crate::session_menu::plugin_items(s, id),
        )
    })
    .unwrap_or_default();
    let pinned = pins::state(s).doc.is_pinned_on(server, id);
    let mut menu = Menu::new(t!("command.category.session"))
        .min_width(160.0)
        .item(Item::new("rename", t!("common.rename")).enabled(!regenerating));
    if let Some(crate::session_menu::Line::Sub { id: sid, title, enabled, menu: sub }) = copy_sub {
        menu = menu.submenu_enabled(sid, title, enabled, sub);
    }
    if let crate::session_menu::Line::Sub { id: sid, title, enabled, menu: sub } =
        crate::session_menu::export::submenu(!s.exporting(server, id))
    {
        menu = menu.submenu_enabled(sid, title, enabled, sub);
    }
    if !plugins.is_empty() {
        menu = menu.items(plugins);
    }
    menu = menu
        .item(Item::new("pin", if pinned { t!("sidebar.recent.unpin") } else { t!("sidebar.recent.pin") }))
        .item(Item::new(
            "restore",
            if server_archived {
                t!("sidebar.inbox.unarchive")
            } else {
                t!("sidebar.recent.unhide")
            },
        ))
        .item(Item::new("delete", format!("{}\u{2026}", t!("common.delete"))).danger(true));
    let (srv, sid) = (server.clone(), id.to_owned());
    s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = Some(target.clone());
    tx.instant();
    popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
        s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = None;
        tx.instant();
        let Some(picked) = picked else { return };
        let before = (*s.route).clone();
        match picked {
            "rename" => s.open_rename_dialog(&target),
            "pin" => {
                let r = PinRef::new(srv.clone(), sid.clone());
                pins::update(s, |d| if pinned { d.unpin(&r) } else { d.pin(r) });
            }
            "restore" => {
                if server_archived {
                    crate::servers::runtime::with_server(s, &srv, |s| s.unarchive_session(&sid));
                } else {
                    restore_local(s, &srv, &sid, tx);
                }
            }
            "delete" => s.ask_delete_on(&srv, &sid),
            other => crate::session_menu::run(s, &target, other, tx),
        }
        super::archive::animate_unless_switched(s, &before, tx);
    });
}

/// Opens the native hidden-session menu from the Simple Archive hidden pane's context click.
pub(crate) fn open_hidden_session_menu_from_plugin(s: &mut App, input: &str, tx: &mut Tx) {
    let mut parts = input.split('\t');
    let (Some(server), Some(id), Some(kind), Some(x), Some(y)) =
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return;
    };
    let (Ok(x), Ok(y)) = (x.parse::<f32>(), y.parse::<f32>()) else { return };
    let server = opencode_kit::servers::ServerKey::new(server);
    open_hidden_session_menu(s, &server, id, kind == "archived", rune::PointerPress { x, y }, tx);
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
    if archived {
        return open_hidden_session_menu(s, server, id, archive_action == ArchiveAction::Unarchive, press, tx);
    }
    crate::session_menu::hydrate(s);
    let target = Target::on(server, id, Spot::Row);
    let regenerating = s.kernel.slots.get(&crate::session_menu::MENUS).generating(server, id);
    let (read, copy_sub, plugins) = crate::servers::runtime::with_server(s, server, |s| {
        (
            crate::session_menu::read_toggle_line(s, &target).and_then(|line| match line {
                crate::session_menu::Line::Item(i) => Some(Item::new(i.id, i.title)),
                _ => None,
            }),
            crate::session_menu::copy::submenu(s, server, id),
            crate::session_menu::plugin_items(s, id),
        )
    })
    .unwrap_or_default();
    let muted = crate::session_menu::preferences::muted(server, id);
    // Rename, Copy and Export first, then everything else.
    let mut menu = Menu::new(t!("command.category.session")).item(Item::new("rename", t!("common.rename")).enabled(!regenerating));
    if let Some(crate::session_menu::Line::Sub { id: sid, title, enabled, menu: sub }) = copy_sub {
        menu = menu.submenu_enabled(sid, title, enabled, sub);
    }
    if let crate::session_menu::Line::Sub { id: sid, title, enabled, menu: sub } =
        crate::session_menu::export::submenu(!s.exporting(server, id))
    {
        menu = menu.submenu_enabled(sid, title, enabled, sub);
    }
    menu = menu
        .separator()
        .item(Item::new("pin", if pinned { t!("sidebar.recent.unpin") } else { t!("sidebar.recent.pin") }));
    // Rune-only (`pin_drag.rs`): official Recent's pinned rows offer these (`sidebar.recent.moveUp`).
    if let Some((at, count)) = super::pin_drag::position(s, server, id).filter(|&(_, count)| count > 1) {
        menu = menu
            .item(Item::new("pin-up", t!("sidebar.recent.moveUp")).enabled(at > 0))
            .item(Item::new("pin-down", t!("sidebar.recent.moveDown")).enabled(at + 1 < count));
    }
    if !pinned && !archived && !id.is_empty() {
        menu = menu.submenu("sec:add", t!("rune.sections.addTo"), crate::view::sidebar::sections::session_add_to(s, uid));
    }
    if !plugins.is_empty() {
        menu = menu.items(plugins);
    }
    menu = menu
        .items(read)
        .items((!id.is_empty()).then(|| Item::new("mute", if muted { t!("sidebar.recent.unmute") } else { t!("sidebar.recent.mute") })));
    if archive_action == ArchiveAction::ShowAgain {
        menu = menu.item(Item::new("unhide", t!("sidebar.recent.unhide")));
    }
    match archive_action {
        ArchiveAction::Archive => menu = menu.item(Item::new("archive", t!("navigation.rowAction.archive"))),
        ArchiveAction::Unarchive => menu = menu.item(Item::new("unarchive", t!("sidebar.inbox.unarchive"))),
        _ => {}
    }
    if !archived {
        menu = menu.submenu("hide", t!("rune.navigation.rowAction.hide"), hide_menu(t!("rune.navigation.rowAction.hide"), false));
    }
    menu = menu.item(Item::new("delete", format!("{}\u{2026}", t!("common.delete"))).danger(true));
    let (srv, sid, suid) = (server.clone(), id.to_owned(), uid.to_owned());
    s.finish_rename(true);
    s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = Some(target.clone());
    tx.instant();
    popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
        s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = None;
        tx.instant();
        let Some(picked) = picked else { return };
        let before = (*s.route).clone();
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
            "unhide" => restore_local(s, &srv, &sid, tx),
            "archive" => {
                crate::servers::runtime::with_server(s, &srv, |s| s.archive_session(&sid, tx));
            }
            "unarchive" => {
                crate::servers::runtime::with_server(s, &srv, |s| s.unarchive_session(&sid));
            }
            hide if apply_hide(s, &srv, &sid, activity, hide, tx) => {}
            section if section.starts_with("sec:") && crate::view::sidebar::sections::run_session_menu(s, &suid, section, tx) => {}
            "delete" => s.ask_delete_on(&srv, &sid),
            other => crate::session_menu::run(s, &target, other, tx),
        }
        super::archive::animate_unless_switched(s, &before, tx);
    });
}
