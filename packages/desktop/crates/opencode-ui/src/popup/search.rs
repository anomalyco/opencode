//! A searchable drawn menu's field (`recently-closed-search`).

use rune::{El, Key, TextEdit, TextStyle, Tx, el, row};
use rune_theme_opencode::icons as ic;
use crate::focus::FocusExt as _;
use crate::palette::{Pal, kit};

use super::PopupHost;
use super::keys::key;
use super::state::{choose, query_changed, refresh};

/// A searchable menu's field and the 4 pt around it (`recently-closed-search m-1`): Desktop's
/// 28 pt `TextInput` with the magnifying glass, clear until hovered, focused or typed in, where it
/// takes the hover wash, and its clear button once there's a query.
pub(super) const SEARCH_H: f32 = 28.0 + 8.0;

pub(super) fn search_field<S: PopupHost + 'static>(s: &S, p: &Pal, placeholder: &str) -> El {
    if let Some(field) = s.popup().shown.as_ref().and_then(|m| m.search.as_ref()).and_then(|x| x.field.clone()) {
        return edit_field(s, p, placeholder, field);
    }
    let k = kit(p);
    let edit = &s.popup().query;
    let typed = !edit.text.is_empty();
    let search_label = if placeholder.is_empty() {
        opencode_i18n::t!("common.search.placeholder")
    } else {
        placeholder
    };
    let input = crate::style::field(edit, INPUT)
        .key("popup-search-input")
        .label(search_label.to_owned())
        .single_line()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(p.text)
        .placeholder(placeholder.to_owned(), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .on_edit(|s: &mut S| &mut s.popup_mut().query)
        .on_input_change(|s: &mut S, _: &mut Tx| query_changed(s))
        .on_input_key(|s: &mut S, ev, tx: &mut Tx| {
            matches!(ev.key, Key::Up | Key::Down | Key::Escape | Key::Tab | Key::PageUp | Key::PageDown) && key(s, ev, tx)
        })
        .on_submit(|s: &mut S, tx: &mut Tx| {
            refresh(s);
            if let Some(n) = s.popup().shown.as_ref().and_then(|m| m.active) {
                choose(s, n, tx);
            }
        });
    let mut field = row()
        .key("popup-search")
        .role("search")
        .label(search_label.to_owned())
        .w_full()
        .h(28.0)
        .pl(8.0)
        .pr(8.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .hover(if typed || edit.focused { rune::Color::TRANSPARENT } else { p.hover })
        .child(rune::icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted))
        .child(input);
    if typed || edit.focused {
        field = field.fill(p.hover);
    }
    if edit.focused {
        field = field.border(1.0, k.c.border_focus);
    }
    if typed {
        field = field.child(
            el().key("popup-search-clear")
                .role("button")
                .label_static(opencode_i18n::t!("common.clear"))
                .size(16.0, 16.0)
                .radius(4.0)
                .center()
                .focus_inset(p)
                .hover_group()
                .on_press(|s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    let query = &mut s.popup_mut().query;
                    *query = TextEdit::new("");
                    query.focused = true;
                    query_changed(s);
                })
                .child(rune::icon(&ic::CIRCLE_XMARK, 16.0).color(p.icon_faint).group_color(p.icon)),
        );
    }
    row().key("popup-search-wrap").w_full().padding(4.0).child(field)
}

/// The search field's text: 13/440, the compact line height.
const INPUT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);

/// [`super::open_with_field`]'s field: Desktop's bare `TextInput` in the group menu
/// (`pinned-group-name`: 28 tall, transparent, no shadow and no ring, the full width), its lead
/// before the text, each edit handed to the menu's `changed`.
fn edit_field<S: PopupHost + 'static>(s: &S, p: &Pal, label: &str, field: super::Field<S>) -> El {
    let changed = field.changed.clone();
    let input = crate::style::field(&s.popup().query, INPUT)
        .key("popup-field-input")
        .label(label.to_owned())
        .single_line()
        .dir(rune::Direction::Auto)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(p.text)
        .placeholder(label.to_owned(), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .on_edit(|s: &mut S| &mut s.popup_mut().query)
        .on_input_change(move |s: &mut S, tx: &mut Tx| {
            let text = s.popup().query.text.clone();
            changed(s, &text, tx);
            refresh(s);
        })
        .on_input_key(|s: &mut S, ev, tx: &mut Tx| {
            matches!(ev.key, Key::Up | Key::Down | Key::Escape | Key::Tab | Key::PageUp | Key::PageDown) && key(s, ev, tx)
        });
    let line = row()
        .key("popup-field")
        .w_full()
        .h(28.0)
        .pl(8.0)
        .pr(6.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .child((field.lead)(s, p))
        .child(input);
    row().key("popup-search-wrap").w_full().padding(4.0).child(line)
}
