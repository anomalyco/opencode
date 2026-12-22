//! Sidebar selection bar, bulk context menu, and bulk delete confirmation dialog
//! (`packages/app/src/shell/titlebar/sidebar-selection.tsx`, `opencode#69476`).

use opencode_i18n::{plural, t};
use opencode_ui::dialog::TITLE;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{self, Item, Menu, MenuButton as _};
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, danger_surface, dialog_card, dialog_window, sized_modal};
use rune::{Align, Cx, El, Icon, PopupAnchor, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use crate::App;

use super::actions;
use super::{SIDEBAR_SELECTION, clear, enabled, summary};

const COUNT_FONT: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0).features("\"tnum\"");
const MORE_KEY: &str = "sidebar-selection-more";
const HIDE_KEY: &str = "sidebar-selection-hide";

fn bar_button(p: &Pal, key: &str, label: &str, glyph: &'static Icon, disabled: bool, active: bool) -> El {
    let mut b = el()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .help(label.to_owned())
        .focusable(!disabled)
        .size(24.0, 24.0)
        .radius(4.0)
        .center()
        .focus_inset(p)
        .child(icon(glyph, 16.0).color(if disabled {
            p.icon_faint
        } else if active {
            p.icon
        } else {
            p.icon_muted
        }));
    if disabled {
        b = b.opacity(0.5);
    } else if active {
        b = b.fill(p.pressed);
    } else {
        b = b.hover(p.hover).press(p.pressed);
    }
    b
}

/// Renders `SidebarSelectionBar` below the sidebar list while at least one row is selected.
pub(crate) fn bar(s: &App, p: &Pal) -> Option<El> {
    if !enabled(s) {
        return None;
    }
    if !s.kernel.slots.get(&SIDEBAR_SELECTION).state.is_active() {
        return None;
    }
    let info = summary(s);
    if info.count == 0 {
        return None;
    }
    let count_label = plural!("sidebar.selection.count", info.count);
    let more_open = s.popup.open_at(MORE_KEY);

    let mut toolbar = row()
        .key("sidebar-selection-bar")
        .role("toolbar")
        .label(count_label.clone())
        .w_full()
        .h(32.0)
        .mt(4.0)
        .pl(10.0)
        .pr(4.0)
        .gap(4.0)
        .center_y()
        .radius(8.0)
        .fill(p.layer1)
        .border(1.0, p.border)
        .no_window_drag()
        .child(
            text(count_label)
                .key("count")
                .font(COUNT_FONT)
                .color(p.text)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate_fade_width(super::super::section_head::FADE / COUNT_FONT.size),
        );

    if !info.hideable.is_empty() {
        let hide_open = s.popup.open_at(HIDE_KEY);
        toolbar = toolbar.child(
            bar_button(p, HIDE_KEY, t!("rune.navigation.rowAction.hide"), &crate::shell::navigation::EYE_OFF, false, hide_open)
                .expanded(hide_open)
                .menu_button(HIDE_KEY.to_owned(), |s: &mut App, tx: &mut Tx| {
                    let menu = crate::shell::navigation::hide_menu(t!("rune.navigation.rowAction.hide"), true).above().align(Align::End).gap(6.0);
                    tx.instant();
                    popup::open_drawn(s, menu, PopupAnchor::Key(HIDE_KEY.to_owned()), tx, |s: &mut App, picked, tx| {
                        if let Some(picked) = picked {
                            actions::hide_selected(s, picked, tx);
                        }
                    });
                }),
        );
    }
    if !info.regenerable.is_empty() {
        let disabled = info.regenerating_all;
        let mut btn = bar_button(
            p,
            "sidebar-selection-regen",
            t!("sidebar.selection.regenerateTitles"),
            &ic::REFRESH,
            disabled,
            false,
        );
        if !disabled {
            btn = btn.on_press(|s: &mut App, tx: &mut Tx| actions::regenerate_selected_titles(s, tx));
        }
        toolbar = toolbar.child(btn);
    }

    let more_btn = bar_button(p, MORE_KEY, t!("sidebar.selection.more"), &ic::OUTLINE_DOTS, false, more_open)
        .expanded(more_open)
        .menu_button(MORE_KEY.to_owned(), |s: &mut App, tx: &mut Tx| {
            open_bulk_menu(s, PopupAnchor::Key(MORE_KEY.to_owned()), true, tx);
        });
    let clear_btn = bar_button(p, "sidebar-selection-clear", t!("sidebar.selection.clear"), &ic::CLOSE, false, false)
        .on_press(|s: &mut App, tx: &mut Tx| clear(s, tx));

    Some(toolbar.child(more_btn).child(clear_btn))
}

/// Builds and opens `SidebarBulkMenuItems` at `anchor`.
pub(crate) fn open_bulk_menu(s: &mut App, anchor: PopupAnchor, above: bool, tx: &mut Tx) {
    let info = summary(s);
    if info.count == 0 {
        return;
    }
    let count_label = plural!("sidebar.selection.count", info.count);
    let mut menu = Menu::new(count_label.clone()).min_width(180.0).group(count_label);
    if above {
        menu = menu.above().align(Align::End).gap(6.0);
    }

    let has_leading = !info.pin_targets.is_empty() || !info.mute_targets.is_empty() || !info.hideable.is_empty();
    if !info.pin_targets.is_empty() {
        let label = if info.all_pinned { t!("sidebar.recent.unpin") } else { t!("sidebar.recent.pin") };
        menu = menu.item(Item::new("pin", label));
    }
    if !info.mute_targets.is_empty() {
        let label = if info.all_muted { t!("sidebar.recent.unmute") } else { t!("sidebar.recent.mute") };
        menu = menu.item(Item::new("mute", label));
    }
    if !info.hideable.is_empty() {
        let hide = crate::shell::navigation::hide_menu(t!("rune.navigation.rowAction.hide"), false);
        menu = menu.submenu("hide", t!("rune.navigation.rowAction.hide"), hide);
    }

    if has_leading && !info.sessions.is_empty() {
        menu = menu.separator();
    }

    if !info.sessions.is_empty() {
        let regen_enabled = !info.regenerable.is_empty() && !info.regenerating_all;
        menu = menu.item(Item::new("regen", t!("sidebar.selection.regenerateTitles")).enabled(regen_enabled));
        if !info.unread.is_empty() {
            menu = menu.item(Item::new("read", t!("session.markRead")));
        } else if !info.mark_unread_targets.is_empty() {
            menu = menu.item(Item::new("unread", t!("session.markUnread")));
        }
        if !info.archivable.is_empty() {
            menu = menu.item(Item::new("archive", t!("common.archive")));
        }
        if info.hideable.is_empty() && !info.unarchivable.is_empty() {
            menu = menu.item(Item::new("unarchive", t!("sidebar.inbox.unarchive")));
        }
    }

    if !info.tabs.is_empty() {
        if has_leading || !info.sessions.is_empty() {
            menu = menu.separator();
        }
        menu = menu.item(Item::new("close-tabs", plural!("sidebar.selection.closeTabs", info.tabs.len())));
    }

    if !info.sessions.is_empty() {
        menu = menu
            .separator()
            .item(Item::new("delete", [t!("common.delete"), "\u{2026}"].concat()).danger(true));
    }

    tx.instant();
    let pick = |s: &mut App, picked: Option<&str>, tx: &mut Tx| match picked {
        Some("pin") => actions::toggle_pin_selected(s, tx),
        Some("mute") => actions::toggle_mute_selected(s, tx),
        Some("regen") => actions::regenerate_selected_titles(s, tx),
        Some("read") => actions::mark_selected_read(s, tx),
        Some("unread") => actions::mark_selected_unread(s, tx),
        Some(hide) if hide.starts_with("hide:") => actions::hide_selected(s, hide, tx),
        Some("archive") => actions::archive_selected(s, tx),
        Some("unarchive") => actions::unarchive_selected(s, tx),
        Some("close-tabs") => actions::close_selected_tabs(s, tx),
        Some("delete") => actions::confirm_delete_selected(s, tx),
        _ => {}
    };
    if above {
        popup::open_drawn(s, menu, anchor, tx, pick);
    } else {
        popup::open(s, menu, anchor, tx, pick);
    }
}

/// Renders `BulkDeleteSessionsDialog` (`<Dialog fit>`) while confirming a bulk session delete.
pub(crate) fn delete_dialog(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    let Some(targets) = &s.kernel.slots.get(&SIDEBAR_SELECTION).confirm_delete else {
        return vec![];
    };
    let count = targets.len();
    let p = &crate::palette::pal(s.dark(cx));
    let k = &kit(p);
    let title = plural!("sidebar.selection.delete.title", count);
    let confirm_text = plural!("sidebar.selection.delete.confirm", count);
    let button_label = plural!("sidebar.selection.delete.button", count);

    let cancel = button(t!("common.cancel"), ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| actions::cancel_delete(s, tx))
        .build(k)
        .key("bulk-delete-cancel")
        .autofocus();
    let delete = button(button_label, ButtonVariant::Danger)
        .on_press(|s: &mut App, tx: &mut Tx| actions::execute_delete_selected(s, tx))
        .build(k)
        .key("bulk-delete-confirm");
    let delete = danger_surface(p, delete);

    let card = dialog_card(p, DialogKind::Form)
        .key("bulk-delete-card")
        .role("dialog")
        .label(title.clone())
        .clip_soft(0.0)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| actions::cancel_delete(s, tx))
        .child(
            col()
                .key("bulk-delete-header")
                .w_full()
                .padding(16.0)
                .gap(4.0)
                .child(text(title).font(TITLE).color(p.text))
                .child(text(confirm_text).font(BODY).color(p.muted).wrap().w_full()),
        )
        .child(
            row()
                .key("bulk-delete-footer")
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .child(spacer())
                .child(cancel)
                .child(delete),
        );

    sized_modal(
        "bulk-delete",
        p,
        DialogSize::Normal,
        Fit::Content,
        dialog_window(cx, s.effective_zoom()),
        card,
    )
}
