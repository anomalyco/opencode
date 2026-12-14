//! Keyboard navigation and shortcuts inside the open model preset menu
//! (`packages/app/src/providers/models/preset-menu.tsx` `onKeyDown`, `opencode#69456`).

use rune::{Key, KeyEvent, KeyPlatform, Tx};

use super::actions::{
    apply_preset, flip_speed, move_highlight, next_provider, open_speeds, remove_active_preset,
    reorder_active_preset, set_effort, set_speed, set_view, toggle_favorite_row,
};
use super::state::{Entry, PresetView, SpeedEvent, SpeedMenu, active_row, effective_view, entries};
use super::{effort_scale, ordered_speeds, step_effort};
use crate::pickers::{PickerHost, menu};

/// Whether the platform's primary shortcut modifier is held without the other primary/meta key:
/// `⌘` without Control on macOS, `Ctrl` without Super/Win elsewhere. Rune reports `mods.cmd`
/// alongside `mods.logo` on macOS and alongside `mods.ctrl` on Windows/Linux (and `logo || ctrl`
/// on web), so non-macOS must reject `logo` rather than `cmd`.
fn is_mod(ev: &KeyEvent, tx: &Tx) -> bool {
    let m = ev.mods;
    if tx.key_platform() == KeyPlatform::Mac {
        (m.cmd || m.logo) && !m.ctrl
    } else {
        (m.ctrl || m.cmd) && !m.logo
    }
}

fn letter_key(ev: &KeyEvent, tx: &Tx, target: char) -> bool {
    let lower = target.to_ascii_lowercase();
    match &ev.key {
        Key::Command(c) => c.to_ascii_lowercase() == lower,
        Key::Text(t) if t.len() == 1 && t.as_bytes()[0].to_ascii_lowercase() == lower as u8 => true,
        Key::Text(_) => tx.key_base().is_some_and(|c| c.to_ascii_lowercase() == lower),
        _ => false,
    }
}

fn digit_key(ev: &KeyEvent, tx: &Tx) -> Option<usize> {
    let ch = match &ev.key {
        Key::Command(c) => Some(*c),
        Key::Text(t) if t.len() == 1 => t.chars().next(),
        Key::Text(_) => tx.key_base(),
        _ => None,
    }?;
    ('1'..='9').contains(&ch).then(|| (ch as u8 - b'0') as usize)
}

/// Handles a key press while the experimental model preset menu is open.
pub fn handle<S: PickerHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // The grip leaves focus in search. Don't let a shortcut change the list or the preset
    // under a held pointer. Rune normally handles Escape itself via a cancelled drag.
    if s.pickers().preset_menu.drag.engaged() {
        if ev.key == Key::Escape {
            s.pickers_mut().preset_menu.drag.cancel();
        }
        return true;
    }
    if s.pickers().search.is_composing() {
        return false;
    }
    let mod_down = is_mod(ev, tx);
    let any_mod = ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo;

    // The model command closes the menu it opened.
    if crate::keymap::Bind::Model.matches_tx(ev, tx) {
        s.close_picker_with(menu::CloseReason::Escape, tx);
        return true;
    }

    // While the speed submenu is open, arrows (and ⌃N/⌃P on macOS), Enter, and Escape stay in it.
    if let SpeedMenu::Open(speed_idx) = s.pickers().preset_menu.speed_menu {
        let step = crate::popover::nav_step_tx(ev, false, tx);
        if step.is_some() || !any_mod {
            // A catalog refresh can remove the submenu while search still has focus.
            let offered = active_row(s).map(|row| s.pickers().speeds_for(&row.model.key)).unwrap_or_default();
            if offered.len() < 2 {
                open_speeds(s, false);
            } else {
                let speeds = ordered_speeds(&offered);
                if let Some(delta) = step {
                    let last = speeds.len().saturating_sub(1);
                    let menu = &mut s.pickers_mut().preset_menu.speed_menu;
                    menu.step(SpeedEvent::Move { delta: delta as isize, last });
                    if let SpeedMenu::Open(index) = *menu {
                        tx.scroll_into_view_in("speed-options", super::tune::option_key(speeds[index].as_deref()));
                    }
                    return true;
                }
                match ev.key {
                    Key::Enter => {
                        if let Some(chosen) = speeds.get(speed_idx) {
                            set_speed(s, chosen.clone(), false);
                        } else {
                            // A vanished tier isn't a selection of Standard.
                            open_speeds(s, false);
                        }
                        return true;
                    }
                    Key::Escape => {
                        open_speeds(s, false);
                        return true;
                    }
                    _ => {}
                }
            }
        }
    }

    // Mod+1..9 picks the numbered row and closes immediately.
    if mod_down
        && !ev.mods.alt
        && !ev.mods.shift
        && let Some(num) = digit_key(ev, tx)
    {
        let picked = entries(s).into_iter().find_map(|entry| match entry {
            Entry::Row { row, number: Some(n), .. } if n == num => Some(row.preset),
            _ => None,
        });
        if let Some(preset) = picked {
            apply_preset(s, &preset);
            s.close_picker_with(menu::CloseReason::Picked, tx);
        }
        return true;
    }

    // Mod+Enter toggles between Favorites and All views.
    if mod_down && !ev.mods.alt && !ev.mods.shift && ev.key == Key::Enter {
        // The one list has no other view.
        if s.picker_presets_single_list() {
            return true;
        }
        let next = if effective_view(s.pickers()) == PresetView::All {
            PresetView::Presets
        } else {
            PresetView::All
        };
        set_view(s, next, tx);
        return true;
    }

    // Mod+F stars or unstars the active row.
    if mod_down && !ev.mods.alt && !ev.mods.shift && letter_key(ev, tx, 'f') {
        let active_id = active_row(s).map(|r| r.id);
        if let Some(id) = active_id {
            toggle_favorite_row(s, &id, tx);
        }
        return true;
    }

    // Alt+Up / Alt+Down reorders a preset within its account group.
    let alt_only = ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.logo;
    if alt_only && matches!(ev.key, Key::Up | Key::Down) {
        let delta = if ev.key == Key::Down { 1 } else { -1 };
        reorder_active_preset(s, delta, tx);
        return true;
    }

    // Alt+F toggles fast speed; Alt+Shift+F opens/closes the speed submenu.
    if alt_only && letter_key(ev, tx, 'f') {
        if ev.mods.shift {
            let was_open = s.pickers().preset_menu.speed_menu.is_open();
            open_speeds(s, !was_open);
        } else {
            flip_speed(s, false);
        }
        return true;
    }

    if let Some(delta) = crate::popover::nav_step_tx(ev, false, tx) {
        move_highlight(s, delta as i32, tx);
        return true;
    }

    if any_mod {
        return false;
    }

    // Escape clears a search query first, before closing the menu.
    if ev.key == Key::Escape {
        if !s.pickers().search.text.is_empty() {
            let pk = s.pickers_mut();
            pk.search.text.clear();
            pk.search.set_selection(0, 0);
            pk.preset_menu.active.clear();
            pk.preset_menu.speed_menu.step(SpeedEvent::Close);
            tx.scroll_to_y("model-presets-scroll", 0.0);
        } else {
            s.close_picker_with(menu::CloseReason::Escape, tx);
        }
        return true;
    }

    if ev.key == Key::Enter {
        let preset = if s.pickers().search.preedit().is_none() {
            active_row(s).map(|r| r.preset)
        } else {
            None
        };
        if let Some(preset) = preset {
            apply_preset(s, &preset);
            s.close_picker_with(menu::CloseReason::Picked, tx);
        }
        return true;
    }

    // Tab cycles the provider serving the active preset row.
    if ev.key == Key::Tab {
        if !ev.mods.shift {
            next_provider(s);
        }
        return true;
    }

    // Left/Right step effort when the search caret is at the edge it points toward (RTL-aware).
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let up = if rtl { Key::Left } else { Key::Right };
    let down = if rtl { Key::Right } else { Key::Left };
    if ev.key == up || ev.key == down {
        let search = &s.pickers().search;
        let len = search.text.len();
        let at_end = search.anchor == len && search.focus == len;
        let at_start = search.anchor == 0 && search.focus == 0;
        if (ev.key == up && at_end) || (ev.key == down && at_start) {
            let delta = if ev.key == up { 1 } else { -1 };
            let stepped = active_row(s).and_then(|row| {
                let scale = effort_scale(row.model.variants.iter().map(String::as_str));
                let next = step_effort(&scale, &row.model.variants, row.preset.variant.as_deref(), delta);
                (next != row.preset.variant).then_some(next)
            });
            if let Some(next) = stepped {
                set_effort(s, next, false);
            }
            return true;
        }
    }

    // Backspace with empty search in Favorites removes the active preset.
    if ev.key == Key::Backspace
        && s.pickers().search.text.is_empty()
        && effective_view(s.pickers()) == PresetView::Presets
    {
        remove_active_preset(s);
        return true;
    }

    false
}
