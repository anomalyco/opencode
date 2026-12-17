use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use opencode_ui::tab::TabExt;
use rune::{Color, El, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::super::{drafts, view_model::DraftRow};
use crate::App;
use crate::view::{UI, UI_MED};

pub(super) fn render_draft_row(s: &App, p: &Pal, d: &DraftRow, pos: usize, size: usize) -> El {
    // Keep the fixed-height wrapper on both selected and inactive rows so `nav-draft-{id}` keeps one path.
    let wrap = col().key(format!("nav-draft-wrap-{}", d.draft.id)).w_full().h(28.0);
    if d.selected
        && !s.settings_open()
        && let Some(slot) = s.kernel.slots.try_untracked(&crate::view::COMPOSER_EDITOR_REGION)
    {
        let uid = d.uid.as_str().to_owned();
        let id = d.draft.id.as_ref().to_owned();
        return wrap.retained(&slot.sidebar_draft_region, move |s: &App, cx: &mut rune::Cx<App>| {
            let p = &crate::view::WindowPalette::sync_retained(s, cx);
            let title = crate::tabs::draft_title(drafts::draft_text_untracked(s, &id));
            crate::view::note_draft_title_rendered(s, &id);
            render_draft_row_inner(s, p, &uid, &id, title, true, pos, size)
        });
    }
    let title = crate::tabs::draft_title(Some(&d.draft.preview));
    wrap.child(render_draft_row_inner(s, p, d.uid.as_str(), d.draft.id.as_ref(), title, d.selected, pos, size))
}

#[allow(clippy::too_many_arguments)]
fn render_draft_row_inner(s: &App, p: &Pal, uid: &str, id: &str, title: String, selected: bool, pos: usize, size: usize) -> El {
    let hint = super::shortcut(s, uid);
    let enabled = s.settings.new_navigation.enabled;
    let touch = enabled && session_view::style::hover_none();
    let draft_key = format!("nav-draft-{id}");
    let ver = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            (uid, id, title.as_str(), selected, pos, size, enabled, hint, touch),
        )
            .hash(&mut h);
        h.finish()
    };
    rune::memo(draft_key.as_str(), ver, || {
        let open = uid.to_owned();
        let face = if let Some(number) = hint {
            crate::icons::shortcut_badge(p, number)
        } else if enabled {
            icon(&ic::EDIT, 16.0).color(p.icon_muted)
        } else {
            icon(&ic::EDIT, 14.0).color(p.icon_muted)
        };
        let label = |title| text(title)
            .font(if selected { UI_MED } else { UI })
            .color(p.text)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .dir(rune::Direction::Auto);
        let title_node = if enabled && !touch {
            super::hover_swap("draft-title", label(title.clone()).truncate(), label(title.clone()).truncate_fade_width(16.0 / 13.0), 22.0)
        } else {
            label(title.clone()).truncate()
        };
        let draft = row()
            .key(draft_key.clone())
            .role("button")
            .label(title)
            .focus_selected(selected)
            .position_in_set(pos, size)
            .w_full()
            .h(28.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .clip_x()
            .fill(if selected { p.pressed } else { Color::TRANSPARENT })
            .hover(if selected { p.pressed } else { p.hover })
            .focus_inset(p)
            .on_press(move |s: &mut App, tx: &mut Tx| s.select_tab(&open, tx))
            .child(face)
            .child(title_node);
        if !enabled { return draft; }
        let close = t!("command.tab.close");
        let (middle, menu, button) = (uid.to_owned(), uid.to_owned(), uid.to_owned());
        let action = el().key(format!("nav-draft-close-{id}")).role("button").label_static(close).help(close)
            .focusable(true).focus_inset(p).pin(None, Some(3.0), Some(4.0), None).size(22.0, 22.0).radius(4.0).center().hover(p.layer2)
            .on_press(move |s: &mut App, tx: &mut Tx| drafts::close(s, &button, tx))
            .child(icon(&ic::CLOSE, 16.0).color(p.icon_muted));
        draft.hover_group_focus()
            .pr(if touch { 30.0 } else { 8.0 })
            .closable_tab(move |s: &mut App, tx| drafts::close(s, &middle, tx))
            .on_secondary_press(move |s: &mut App, press, tx| {
                let uid = menu.clone();
                let menu = Menu::new(t!("command.category.session")).item(Item::new("close", close));
                popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
                    if picked == Some("close") { drafts::close(s, &uid, tx); }
                });
            })
            .child(if touch { action } else { action.group_opacity(0.0, 1.0) })
    })
}
