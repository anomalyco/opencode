//! A limited project group's Show more / Show less footer.

use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{El, Tx, el, row, text};

use super::super::cached_view;
use super::super::state_mut;
use super::super::view_model::{MORE_H, Section};
use super::SCROLL_KEY;
use crate::App;
use crate::view::UI_MED;
use crate::view::sidebar::section_head;

fn toggle_project_more(s: &mut App, id: &str, key: &str, was_all: bool, tx: &mut Tx) {
    let focused = tx.focused() == Some(key);
    let before: Vec<String> = if focused && !was_all {
        let (_, view) = cached_view(s);
        view.sections
            .iter()
            .find(|sec| sec.id == id)
            .map(|sec| sec.rows.iter().map(|row| row.uid().to_owned()).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    tx.instant();
    let show_all = &mut state_mut(s).project_show_all;
    if was_all {
        show_all.remove(id);
    } else {
        show_all.insert(id.to_owned());
    }
    if !focused {
        return;
    }
    if was_all {
        tx.scroll_into_view_in(SCROLL_KEY, key.to_owned());
        tx.focus_when_shown(key.to_owned(), true);
    } else if !before.is_empty() {
        let (_, view) = cached_view(s);
        let first_new = view.sections.iter().find(|sec| sec.id == id).and_then(|sec| {
            sec.rows.iter().find(|row| !before.iter().any(|uid| uid == row.uid()))
        });
        if let Some(row) = first_new {
            tx.scroll_into_view_in(SCROLL_KEY, row.vkey(id));
            tx.focus_when_shown(row.element_key(), true);
        }
    }
}

pub(super) fn project_more(p: &Pal, sec: &Section) -> El {
    let Some(more) = sec.more.as_deref() else { return el() };
    let label = if more.all {
        t!("ui.common.showLess").to_owned()
    } else {
        t!("ui.markdownMedia.more", count = more.hidden)
    };
    let id = sec.id.clone();
    let key: Rc<str> = Rc::from(more.key.as_ref());
    let press_key = Rc::clone(&key);
    let was_all = more.all;
    row()
        .key(key.as_ref())
        .role("button")
        .label(label.clone())
        .w_full()
        .h(MORE_H)
        .pl(section_head::PAD_START + section_head::GROUP_INDENT)
        .pr(8.0)
        .center_y()
        .radius(6.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| toggle_project_more(s, &id, &press_key, was_all, tx))
        .child(section_head::fade(text(label).font(UI_MED).color(p.muted), UI_MED))
}
