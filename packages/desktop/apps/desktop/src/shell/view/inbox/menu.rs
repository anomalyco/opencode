//! The Inbox's right-click menus: the Working section's placement menu and a card's
//! (`inbox.tsx:930-945`).

use super::*;
use crate::popup::{self, Item, Menu};

/// The Working section's menu: where Working sessions go (`sidebar.inbox.working.placement`).
pub(super) fn open_working_menu(s: &mut App, at: rune::PointerPress, tx: &mut Tx) {
    let placed = s.kernel.slots.get(&crate::restore::RESTORE).inbox.working_placement;
    let option = |at: WorkingPlacement, label: &str| Item::new(at.name(), label).radio(placed == at);
    let places = Menu::new(t!("sidebar.inbox.working.placement"))
        .item(option(WorkingPlacement::Shelf, t!("sidebar.inbox.working.shelf")))
        .item(option(WorkingPlacement::Inline, t!("sidebar.inbox.working.inline")));
    let menu = Menu::new(t!("sidebar.inbox.section.working")).submenu("working", t!("sidebar.inbox.working.placement"), places);
    tx.instant();
    popup::open(s, menu, at, tx, |s: &mut App, picked, tx| {
        let at = match picked {
            Some("shelf") => WorkingPlacement::Shelf,
            Some("inline") => WorkingPlacement::Inline,
            _ => return,
        };
        tx.instant();
        s.place_inbox_working(at);
    });
}

/// A card's right-click menu: Pin (or Unpin), Rename, Export…, the read mark, Snooze, Archive (or
/// Unarchive), then Delete…, each on the card's server.
pub(super) fn open_menu(s: &mut App, key: &str, archived: bool, at: rune::PointerPress, tx: &mut Tx) {
    crate::session_menu::hydrate(s);
    let (server, id) = s.inbox_target(key);
    let pin = PinRef::new(server.clone(), id.clone());
    let pinned = pins::state(s).doc.is_pinned(&pin);
    let target = crate::session_menu::Target::on(&server, &id, crate::session_menu::Spot::Row);
    let read = crate::servers::runtime::with_server(s, &server, |s| crate::session_menu::lines(s, &target).into_iter().find_map(|line| match line {
        crate::session_menu::Line::Item(i) if matches!(i.id, "read" | "unread") => Some(Item::new(i.id, i.title)),
        _ => None,
    })).flatten();
    // `inbox.tsx:930-945` (opencode#66576, opencode#67748): Rename, Regenerate title, Pin/Unpin, Mark read/unread, ---, Copy >, Export..., ---, Archive/Unarchive, Delete...
    let regenerating = s.kernel.slots.get(&crate::session_menu::MENUS).generating(&server, &id);
    let subagent = crate::servers::runtime::with_server(s, &server, |s| s.session(&id).is_some_and(|i| i.parent.is_some())).unwrap_or(false);
    let copy_sub = crate::servers::runtime::with_server(s, &server, |s| crate::session_menu::copy::submenu(s, &server, &id)).flatten();
    let mut menu = Menu::new(t!("command.category.session"))
        .item(Item::new("rename", t!("common.rename")).enabled(!regenerating))
        .item(Item::new("regenerate-title", t!("common.regenerateTitle")).enabled(!subagent && !regenerating))
        .item(Item::new("pin", if pinned { t!("sidebar.recent.unpin") } else { t!("sidebar.recent.pin") }))
        .items(read)
        .separator();
    if let Some(crate::session_menu::Line::Sub { id: sub_id, title, menu: sub }) = copy_sub {
        menu = menu.submenu(sub_id, title, sub);
    }
    menu = menu
        .item(Item::new("export", format!("{}\u{2026}", t!("common.export"))).enabled(!s.exporting(&server, &id)))
        .separator();
    if !archived && !subagent && crate::session::inbox::snooze::enabled(s, &server) {
        if s.inbox_entry_of(&server, &id).is_some_and(|e| e.session.is_snoozed(*s.now_ms)) {
            menu = menu.item(Item::new("unsnooze", t!("rune.tabs.snooze.unsnooze")));
        }
        menu = menu.submenu("snooze", t!("rune.tabs.snooze"), crate::tabs::snooze::presets_menu(s.now_minute_ms()));
    }
    let menu = menu
        .item(if archived { Item::new("unarchive", t!("sidebar.inbox.unarchive")) } else { Item::new("archive", t!("common.archive")) })
        .item(Item::new("delete", format!("{}…", t!("common.delete"))));
    let key = key.to_owned();
    tx.instant();
    popup::open(s, menu, at, tx, move |s: &mut App, picked, tx| {
        tx.instant();
        match picked {
            // Pins are shared with the other sidebar layouts (`usePins`).
            Some("pin") => pins::update(s, |doc| if pinned { doc.unpin(&pin) } else { doc.pin(pin) }),
            Some("rename") => s.open_rename_dialog(&target),
            Some(action @ ("regenerate-title" | "export" | "read" | "unread")) => crate::session_menu::run(s, &target, action, tx),
            Some(action) if action.starts_with("copy:") => crate::session_menu::run(s, &target, action, tx),
            Some("unsnooze") => s.on_inbox_row(&key, |s, id| s.unsnooze_session(id)),
            Some("archive") => s.on_inbox_row(&key, |s, id| s.archive_session(id, tx)),
            Some("unarchive") => s.on_inbox_row(&key, |s, id| s.unarchive_session(id)),
            Some("delete") => {
                let (server, id) = s.inbox_target(&key);
                s.ask_delete_on(&server, &id);
            }
            Some(action) => {
                if let Some(preset) = crate::tabs::snooze::For::from_id(action) {
                    s.on_inbox_row(&key, |s, id| s.snooze_session(id, preset.until(*s.now_ms), tx));
                }
            }
            None => {}
        }
    });
}
