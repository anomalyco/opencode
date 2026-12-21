//! A searchable drawn menu's field (`recently-closed-search`).

use crate::focus::FocusExt as _;
use crate::palette::{Pal, kit};
use rune::{El, Key, KeyEvent, TextEdit, TextStyle, Tx, el, row};
use rune_theme_opencode::icons as ic;

use super::PopupHost;
use super::keys::key;
use super::state::ops::{PopupOps, choose_at};
use super::state::{query_changed, refresh};

/// A searchable menu's field and the 4 pt around it (`recently-closed-search m-1`): Desktop's
/// 28 pt `TextInput` with the magnifying glass, clear until hovered, focused or typed in, where it
/// takes the hover wash, and its clear button once there's a query.
pub(super) const SEARCH_H: f32 = 28.0 + 8.0;

/// The search field's text: 13/440, the compact line height.
const INPUT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);

fn is_nav_key(ev: &KeyEvent, tx: &Tx) -> bool {
    crate::popover::nav_step_tx(ev, false, tx).is_some()
        || matches!(ev.key, Key::Escape | Key::Tab | Key::PageUp | Key::PageDown)
}

fn on_nav_key<S: PopupHost + 'static>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    !s.popup().query.is_composing() && is_nav_key(ev, tx) && key(s, ev, tx)
}

#[inline(never)]
fn submit_search(s: &mut dyn PopupOps, tx: &mut Tx) {
    s.refresh();
    if let Some(n) = s.shown().and_then(|m| m.active) {
        choose_at(s, 0, n, tx);
    }
}

#[inline(never)]
fn clear_query(query: &mut TextEdit, tx: &mut Tx) {
    tx.instant();
    *query = TextEdit::new("");
    query.focused = true;
}

fn search_label(placeholder: &str) -> &str {
    if placeholder.is_empty() { opencode_i18n::t!("common.search.placeholder") } else { placeholder }
}

#[inline(never)]
fn search_input_base(p: &Pal, edit: &TextEdit, placeholder: &str) -> El {
    crate::style::field(edit, INPUT)
        .key("popup-search-input")
        .label(search_label(placeholder).to_owned())
        .single_line()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(p.text)
        .placeholder(placeholder.to_owned(), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
}

#[inline(never)]
fn search_clear_button(p: &Pal) -> El {
    el().key("popup-search-clear")
        .role("button")
        .label_static(opencode_i18n::t!("common.clear"))
        .size(16.0, 16.0)
        .radius(4.0)
        .center()
        .focus_inset(p)
        .hover_group()
        .child(rune::icon(&ic::CIRCLE_XMARK, 16.0).color(p.icon_faint).group_color(p.icon))
}

#[inline(never)]
fn search_field_frame(
    p: &Pal,
    placeholder: &str,
    typed: bool,
    focused: bool,
    input: El,
    clear: Option<El>,
) -> El {
    let k = kit(p);
    let mut field = row()
        .key("popup-search")
        .role("search")
        .label(search_label(placeholder).to_owned())
        .w_full()
        .h(28.0)
        .pl(8.0)
        .pr(8.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .hover(if typed || focused { rune::Color::TRANSPARENT } else { p.hover })
        .child(rune::icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted))
        .child(input);
    if typed || focused {
        field = field.fill(p.hover);
    }
    if focused {
        field = field.border(1.0, k.c.border_focus);
    }
    if let Some(clear) = clear {
        field = field.child(clear);
    }
    row().key("popup-search-wrap").w_full().padding(4.0).child(field)
}

#[inline(never)]
pub(super) fn search_field<S: PopupHost + 'static>(s: &S, p: &Pal, placeholder: &str) -> El {
    if let Some(field) = s.popup().shown.as_ref().and_then(|m| m.search.as_ref()).and_then(|x| x.field.clone()) {
        return edit_field(s, p, placeholder, field);
    }
    let edit = &s.popup().query;
    let typed = !edit.text.is_empty();
    let input = search_input_base(p, edit, placeholder)
        .on_edit(|s: &mut S| &mut s.popup_mut().query)
        .on_input_change(|s: &mut S, _: &mut Tx| query_changed(s))
        .on_input_key(on_nav_key::<S>)
        .on_submit(|s: &mut S, tx: &mut Tx| submit_search(s, tx));
    let clear = typed.then(|| {
        search_clear_button(p).on_press(|s: &mut S, tx: &mut Tx| {
            clear_query(&mut s.popup_mut().query, tx);
            query_changed(s);
        })
    });
    search_field_frame(p, placeholder, typed, edit.focused, input, clear)
}

#[inline(never)]
fn edit_input_base(p: &Pal, edit: &TextEdit, label: &str) -> El {
    crate::style::field(edit, INPUT)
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
}

#[inline(never)]
fn edit_field_frame(lead: El, input: El) -> El {
    let line = row()
        .key("popup-field")
        .w_full()
        .h(28.0)
        .pl(8.0)
        .pr(6.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .child(lead)
        .child(input);
    row().key("popup-search-wrap").w_full().padding(4.0).child(line)
}

/// [`super::open_with_field`]'s field: Desktop's bare `TextInput` in the group menu
/// (`pinned-group-name`: 28 tall, transparent, no shadow and no ring, the full width), its lead
/// before the text, each edit handed to the menu's `changed`.
#[inline(never)]
fn edit_field<S: PopupHost + 'static>(s: &S, p: &Pal, label: &str, field: super::Field<S>) -> El {
    let changed = field.changed;
    let input = edit_input_base(p, &s.popup().query, label)
        .on_edit(|s: &mut S| &mut s.popup_mut().query)
        .on_input_change(move |s: &mut S, tx: &mut Tx| {
            let text = s.popup().query.text.clone();
            changed(s, &text, tx);
            refresh(s);
        })
        .on_input_key(on_nav_key::<S>);
    edit_field_frame((field.lead)(s, p), input)
}
