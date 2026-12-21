//! Keyboard navigation for pickers and the model effort flyout.

use opencode_ui::popover::{Nav, cycle, nav_tx};
use rune::{Ime, Key, KeyEvent, Tx};

use super::{PickerHost, ops};
use crate::{ADD_PROJECT_KEY, Kind, hover, menu};

#[inline]
pub(super) fn picker_keys<S: PickerHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    picker_keys_ops(s, ev, tx)
}

#[inline]
pub(super) fn picker_ime<S: PickerHost>(s: &mut S, ime: &Ime, tx: &mut Tx) -> bool {
    picker_ime_ops(s, ime, tx)
}

#[inline(never)]
fn picker_ime_ops(s: &mut dyn ops::HostOps, ime: &Ime, tx: &mut Tx) -> bool {
    let (model_open, was_composing, has_flyout_option) = {
        let pk = s.pickers();
        let has_opt = pk.hover.option().is_some()
            && pk.hover.flyout_model().is_some_and(|id| pk.catalog.models.find_first_key(id).is_some());
        (pk.open() == Some(Kind::Model), pk.hover.is_composing(), has_opt)
    };
    let flyout_active =
        model_open && has_flyout_option && !s.picker_uses_presets() && !s.picker_uses_drawer(Kind::Model);
    if !was_composing && !flyout_active {
        return false;
    }
    match ime {
        Ime::Enabled => false,
        Ime::Disabled => {
            if was_composing {
                s.pickers_mut().hover.set_ime_preedit("");
                tx.instant();
                return true;
            }
            false
        }
        Ime::Preedit(text, ..) => {
            // Keep focus on `#effort-flyout` while composing so Rune's IME sync (`focus_moved`)
            // and the web `AppCursor` bridge do not cancel the in-flight composition, and mirror
            // preedit in `Hover::ime_preedit` because `sync_input_focus` cancels compositions on
            // unfocused bound `TextEdit` fields.
            if !flyout_active {
                if text.is_empty() && was_composing {
                    s.pickers_mut().hover.set_ime_preedit("");
                    tx.instant();
                }
                return was_composing;
            }
            let next = (!text.is_empty()).then_some(text.as_str());
            if s.pickers().hover.ime_preedit() != next {
                s.pickers_mut().hover.set_ime_preedit(text);
                tx.instant();
                return true;
            }
            !text.is_empty()
        }
        Ime::Commit(text) => {
            if was_composing {
                s.pickers_mut().hover.set_ime_preedit("");
            }
            if text.is_empty() || !model_open {
                if was_composing {
                    tx.instant();
                }
                return was_composing;
            }
            let changed = {
                let pk = s.pickers_mut();
                let before = pk.search.text.clone();
                pk.search.ime(ime);
                let changed = pk.search.text != before;
                if changed {
                    pk.query_changed();
                }
                changed
            };
            let had_text = text.chars().any(|c| !c.is_control());
            if flyout_active && (changed || had_text) {
                s.flyout_event(hover::machine::Event::Keyboard { id: None }, tx);
                s.pickers_mut().hover.suppress_reopen();
                s.pickers_mut().search.focused = true;
                tx.focus("picker-search", false);
            }
            if was_composing || changed || (flyout_active && had_text) {
                tx.instant();
            }
            was_composing || changed || flyout_active
        }
        Ime::Select(_) => {
            if flyout_active {
                s.pickers_mut().search.ime(ime);
                tx.instant();
                return true;
            }
            was_composing
        }
    }
}

#[inline(never)]
fn picker_keys_ops(s: &mut dyn ops::HostOps, ev: &KeyEvent, tx: &mut Tx) -> bool {
    use opencode_ui::keymap::base::Bind;
    // A second model shortcut should close the side picker even from its search field.
    if s.pickers().embedded_scope().is_some() && Bind::Model.matches_tx(ev, tx) {
        s.close_picker_with(menu::CloseReason::Escape, tx);
        return true;
    }
    if let Some(open) = s.pickers().open() {
        if open == Kind::Model && s.picker_uses_presets() {
            return s.preset_key(ev, tx);
        }
        if open == Kind::Model && s.pickers().embedded_scope().is_none() && s.header_menu_key(ev, tx) { return true; }
        let in_drawer = open == Kind::Model && s.picker_uses_drawer(Kind::Model);
        // The narrow/mobile drawer never renders the effort flyout.
        if open == Kind::Model && !in_drawer && flyout_key(s, ev, tx) { return true; }
        let is_space = matches!(&ev.key, Key::Text(t) if t == " ") && ev.mods == Default::default();
        match nav_tx(ev, tx) {
            Some(Nav::Close) => s.close_picker_with(menu::CloseReason::Escape, tx),
            // In the model dialog Tab moves on to Connect and Manage, as Desktop's does.
            Some(Nav::Leave) if open == Kind::Model => return false,
            Some(Nav::Leave) => s.close_picker_with(menu::CloseReason::Tab, tx),
            Some(Nav::Step(step)) => {
                if s.pickers().search.is_composing() || s.pickers().hover.is_composing() { return false; }
                let items = s.picker_items();
                if !items.is_empty() {
                    if open == Kind::Model {
                        let visible: Vec<&str> = {
                            let pk = s.pickers();
                            items
                                .iter()
                                .filter(|i| !in_drawer || super::drawer_item_visible(pk, i))
                                .map(|i| i.key.as_str())
                                .collect()
                        };
                        if !visible.is_empty() {
                            let active = s.picker_active();
                            let at = visible.iter().position(|k| Some(*k) == active.as_deref());
                            let key = visible[cycle(visible.len(), at, step)].to_owned();
                            if !in_drawer {
                                s.flyout_event(hover::machine::Event::Highlight { id: &key, option: None }, tx);
                            }
                            s.pickers_mut().hover.navigated = true;
                            let scroller = if in_drawer { "picker-drawer-scroll" } else { "picker-scroll" };
                            tx.scroll_into_view_in(scroller, format!("option-{key}"));
                            s.pickers_mut().activate(key);
                        }
                    } else {
                        let keys: Vec<String> = items.iter().map(|i| i.key.clone()).collect();
                        let eff = menu::step(&mut s.pickers_mut().menu, menu::Event::Step { step, items: &keys });
                        s.apply_menu_effect(eff, tx);
                    }
                }
            }
            Some(Nav::Choose) if s.pickers().search.preedit().is_none() => {
                if let Some(key) = s.picker_active() { s.choose_picker_tx(&key, tx); }
            }
            Some(Nav::Choose) => {}
            None if is_space && open != Kind::Model => {
                if let Some(key) = s.picker_active() { s.choose_picker_tx(&key, tx); }
            }
            None if matches!(ev.key, Key::Home | Key::End) && ev.mods == Default::default() && open != Kind::Model => {
                let keys: Vec<String> = s.picker_items().iter().map(|i| i.key.clone()).collect();
                let eff = menu::step(&mut s.pickers_mut().menu, menu::Event::Jump { last: ev.key == Key::End, items: &keys });
                s.apply_menu_effect(eff, tx);
            }
            None if opencode_ui::keymap::base::Bind::Favorite.matches_tx(ev, tx) && open == Kind::Model => {
                if let Some(key) = s.picker_active() { s.toggle_favorite(&key, false); }
                s.model_list_keyed();
            }
            // As in Desktop's list: ← → change the lit model's effort, or while searching edit
            // the query until the arrows have moved through the results (`select-dialog.tsx:897-908`).
            None if matches!(ev.key, Key::Left | Key::Right) && ev.mods == Default::default()
                && open == Kind::Model && !in_drawer && (s.pickers().search.text.is_empty() || s.pickers().hover.navigated) => {
                let Some(key) = s.picker_active() else { return false };
                // Right to left, ← is forward (`select-dialog.tsx:904`).
                let step = match (ev.key == Key::Right, opencode_i18n::direction()) {
                    (true, opencode_i18n::Direction::Ltr) | (false, opencode_i18n::Direction::Rtl) => 1,
                    (false, opencode_i18n::Direction::Ltr) | (true, opencode_i18n::Direction::Rtl) => -1,
                };
                if step < 0 {
                    if s.step_effort(&key, step) {
                        s.model_list_keyed();
                        return true;
                    }
                    return false;
                }
                s.flyout_event(hover::machine::Event::Highlight { id: &key, option: Some(0) }, tx);
            }
            // Add project (`project.open`, which Desktop binds while its location dialog shows).
            None if open == Kind::Project && opencode_ui::keymap::base::Bind::OpenProject.matches_tx(ev, tx) => s.picker_choose_project(ADD_PROJECT_KEY, tx),
            None => return open != Kind::Model,
        }
        return true;
    }
    // A focused trigger opens its list on the arrows too, as Kobalte's `MenuTrigger.onKeyDown`
    // does (`ArrowDown` focuses the first row, `ArrowUp` the last).
    let toolbar_focus = [Kind::Agent, Kind::Model, Kind::Effort, Kind::Speed].into_iter().find(|k| tx.focused() == Some(k.key()));
    if matches!(ev.key, Key::Down | Key::Up) && ev.mods == Default::default()
        && let Some(kind) = toolbar_focus {
        let entry = if ev.key == Key::Up { menu::EntryFocus::Last } else { menu::EntryFocus::First };
        s.open_picker_with(kind, menu::Gesture::Keyboard(entry), tx);
        return true;
    }
    if Bind::Model.matches_tx(ev, tx) { s.open_picker_with(Kind::Model, menu::Gesture::Keyboard(menu::EntryFocus::First), tx); return true; }
    let cycle = match () {
        _ if Bind::Agent.matches_tx(ev, tx) && s.picker_agent_enabled() => Some((Kind::Agent, false)),
        _ if Bind::AgentBack.matches_tx(ev, tx) && s.picker_agent_enabled() => Some((Kind::Agent, true)),
        _ if Bind::Variant.matches_tx(ev, tx) && s.has_effort() => Some((Kind::Effort, false)),
        _ => None,
    };
    if let Some((kind, backwards)) = cycle {
        s.cycle_picker(kind, backwards, tx);
        return true;
    }
    false
}

#[inline(never)]
fn flyout_key(s: &mut dyn ops::HostOps, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.pickers().hover.is_composing() || s.pickers().search.is_composing() { return false; }
    let Some(index) = s.pickers().hover.option() else { return false };
    let Some(id) = s.pickers().hover.flyout_model().map(str::to_owned) else { return false };
    let Some(model) = s.pickers().catalog.models.find_first_key(&id) else { return false };
    let favorite = s.pickers().embedded_scope().is_none();
    let count = model.effort_levels().count() + 1 + usize::from(favorite);
    let backward = if opencode_i18n::direction() == opencode_i18n::Direction::Ltr { Key::Left } else { Key::Right };
    let option = match &ev.key {
        Key::Down => (index + 1) % count,
        Key::Up => (index + count - 1) % count,
        key if *key == backward || *key == Key::Escape => {
            // Close the flyout (`State::Closed` with `Input::Keyboard`) while keeping the picker
            // open and suppressing automatic reopen until selection moves or the pointer
            // hovers/scrolls; `flyout_event_ops` returns focus to `#picker-search`.
            s.flyout_event(hover::machine::Event::Keyboard { id: None }, tx);
            s.pickers_mut().hover.suppress_reopen();
            return true;
        }
        Key::Enter => {
            if favorite && index == count - 1 { s.toggle_favorite(&id, false); s.model_flyout_dismissed(tx); }
            else {
                let effort = index.checked_sub(1).and_then(|i| model.effort_levels().nth(i)).unwrap_or_default().to_owned();
                s.choose_effort(&id, &effort, tx);
            }
            return true;
        }
        _ => return false,
    };
    s.flyout_event(hover::machine::Event::Highlight { id: &id, option: Some(option) }, tx);
    true
}
