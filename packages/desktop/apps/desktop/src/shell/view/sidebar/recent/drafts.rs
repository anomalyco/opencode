//! Drafts section shown above Pinned and Recent in the Recent and Consolidated List sidebars
//! (`inbox.tsx` `drafts`, `opencode#65525`).

use rune_kit::shell::{TabItem, TabOrientation, TabStrip};

use super::super::recent_view;
use super::super::rows::section_title;
use super::super::selection;
use super::super::*;
use crate::popup::{self, Item, Menu};
use crate::session_menu::{Spot, Target};
use opencode_i18n::t;

/// The open draft and every other draft tab still holding content, newest first.
pub(super) fn draft_tabs(s: &App) -> Vec<&crate::tabs::Tab> {
    crate::view::inbox::draft_ids(s)
        .into_iter()
        .filter_map(|id| s.tabs.iter().find(|t| t.is_draft() && t.id == id))
        .collect()
}

/// The Drafts group shown above Pinned and Recent while any draft is open or holds content.
pub(super) fn drafts_section(s: &App, p: &Pal, drafts: &[&crate::tabs::Tab], consolidated: bool, nav_order: &[String]) -> El {
    col()
        .key("recent-drafts")
        .role("group")
        .label(t!("sidebar.inbox.section.drafts"))
        .w_full()
        .gap(8.0)
        .pb(10.0)
        .child(section_title(p, "recent-drafts-title", t!("sidebar.inbox.section.drafts")))
        .child(drafts_strip(s, p, drafts, consolidated, nav_order))
}

fn drafts_strip(s: &App, p: &Pal, drafts: &[&crate::tabs::Tab], consolidated: bool, nav_order: &[String]) -> El {
    let selected = match &*s.route {
        crate::Route::Draft(id) if !s.settings_open() => Some(id.as_str()),
        _ => None,
    };
    let view = recent_view::current(s);
    let row_h = if consolidated && view.metadata { 48.0 } else { 31.0 };
    let h = rune::memo::layout_with("recent-draft-tabs-list", |r| r[3]).unwrap_or(drafts.len() as f32 * row_h);
    let touch = session_view::style::touch_controls();
    let box_el = col().key("recent-draft-tabs-box").w_full().h(h);
    if let Some(active) = selected
        && drafts.iter().any(|t| t.id == active)
        && let Some(slot) = s.kernel.slots.try_untracked(&crate::view::COMPOSER_EDITOR_REGION)
    {
        let active_id = active.to_owned();
        let nav_head: Vec<String> = nav_order.iter().take(9).cloned().collect();
        return box_el.retained(&slot.sidebar_draft_region, move |s: &App, cx: &mut rune::Cx<App>| {
            let p = &crate::view::WindowPalette::sync_retained(s, cx);
            let drafts = draft_tabs(s);
            if drafts.iter().any(|t| t.id == active_id) {
                crate::view::note_draft_title_rendered(s, &active_id);
            }
            build_drafts_strip(s, p, &drafts, consolidated, &nav_head, touch)
        });
    }
    box_el.child(build_drafts_strip(s, p, drafts, consolidated, nav_order, touch))
}

fn build_drafts_strip(
    s: &App,
    p: &Pal,
    drafts: &[&crate::tabs::Tab],
    consolidated: bool,
    nav_order: &[String],
    touch: bool,
) -> El {
    let here = crate::servers::runtime::active(s);
    let selected = match &*s.route {
        crate::Route::Draft(id) if !s.settings_open() => Some(id.as_str()),
        _ => None,
    };
    let show_hints = crate::tab_hints::shown(s);
    let view = recent_view::current(s);
    let sel_on = selection::enabled(s);
    let sel_mod = selection::mod_held(s);
    let sel_active = selection::is_active(s);
    let items = drafts.iter().map(|tab| {
        let uid = tab.uid();
        let active_tab = selected == Some(uid.as_str());
        let shortcut = nav_order.iter().take(9).position(|u| u == &uid).map(|i| i + 1);
        let title = crate::tabs::draft_title(crate::view::inbox::draft_text_untracked(s, &tab.id));
        let sel_key = ["tab:", uid.as_str()].concat();
        let multi_selected = sel_on && selection::is_selected(s, &sel_key);
        let mut item = TabItem::new(uid.clone(), title).closable(true).marked(multi_selected);
        item = match shortcut {
            Some(n) => item.avatar(crate::view::tab_strip::draft_avatar(p, active_tab, n, show_hints)),
            None => item.icon(&crate::view::tab_strip::DRAFT_PENCIL),
        };
        if consolidated && view.metadata {
            let project = if tab.server == *here { s.project_at(&tab.directory) } else { s.checkout.project(&tab.server, &tab.id) };
            let name = project_or_dir(project, &tab.directory);
            if !name.is_empty() {
                item = item.subtitle(name);
            }
        }
        let target = Target::on(&tab.server, &tab.id, Spot::Row);
        if let Some(field) = crate::session_menu_view::field(s, p, &target, UI_MED) {
            item = item.editor(field);
        }
        let menu_uid = uid;
        item.decorate(move |slot, _| {
            let slot = if sel_mod { slot.press_on_down() } else { slot };
            slot.on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
                if selection::handle_context_menu(s, &sel_key, press, tx) {
                    return;
                }
                open_draft_menu(s, &menu_uid, press, tx);
            })
        })
    });
    let strip_key = "recent-draft-tabs";
    TabStrip::new(strip_key, TabOrientation::Vertical)
        .words(crate::view::tab_strip::tab_words())
        .tabs(items)
        .active(selected)
        .fill(p.bg_deep)
        .close_icon(&ic::XMARK_SMALL)
        .busy_indicator(|k| session_view::style::tab_busy_glyph(k, 14.0))
        .label(t!("sidebar.inbox.section.drafts"))
        .on_select(|s: &mut App, id, tx| {
            if selection::handle_press(s, &["tab:", id].concat(), tx) {
                return;
            }
            s.select_tab(id, tx);
        })
        .on_close(|s: &mut App, id, tx| s.close_tab(id, tx))
        .select_on_drag_start(!touch && !sel_active)
        .build(&crate::palette::kit(p))
}

fn open_draft_menu(s: &mut App, uid: &str, press: rune::PointerPress, tx: &mut Tx) {
    let uid = uid.to_owned();
    tx.instant();
    popup::open(
        s,
        Menu::new(t!("sidebar.inbox.section.drafts")).item(Item::new("discard", t!("sidebar.inbox.discardDraft"))),
        press,
        tx,
        move |s: &mut App, picked, tx| {
            if picked == Some("discard") {
                tx.instant();
                s.close_tab(&uid, tx);
            }
        },
    );
}