//! Keyboard navigation and shortcuts inside the open model preset menu
//! (`packages/app/src/providers/models/preset-menu.tsx` `onKeyDown`, `opencode#69456`).

use rune::{Key, KeyEvent, KeyPlatform, Tx};

use super::actions::{
    apply_preset, flip_speed, move_highlight, next_provider, open_speeds, remove_active_preset,
    reorder_active_preset, set_effort, set_speed, set_view, toggle_favorite_row,
};
use super::state::{Entry, PresetView, SpeedEvent, SpeedMenu, active_row, effective_view, entries};
use super::{effort_scale, ordered_speeds, step_effort};
use crate::pickers::{PickerHost, Pickers, menu};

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
        Key::Text(_) => tx
            .key_base()
            .is_some_and(|c| c.to_ascii_lowercase() == lower),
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
    ('1'..='9')
        .contains(&ch)
        .then(|| (ch as u8 - b'0') as usize)
}

#[derive(Clone, Copy)]
enum KeyAction {
    Pass,
    Consume,
    PickNumber(usize),
    ToggleView,
    ToggleFavorite,
    Reorder(i32),
    ToggleSpeedMenu,
    FlipSpeed,
    ClearSearch,
    CloseEscape,
    MoveHighlight(i32),
    PickActive,
    NextProvider,
    StepEffort(i32),
    RemoveActive,
}

#[inline(never)]
fn classify_key(pk: &Pickers, ev: &KeyEvent, tx: &Tx) -> KeyAction {
    let mod_down = is_mod(ev, tx);
    let any_mod = ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo;

    // Mod+1..9 picks the numbered row and closes immediately.
    if mod_down
        && !ev.mods.alt
        && !ev.mods.shift
        && let Some(num) = digit_key(ev, tx)
    {
        return KeyAction::PickNumber(num);
    }

    // Mod+Enter toggles between Favorites and All views.
    if mod_down && !ev.mods.alt && !ev.mods.shift && ev.key == Key::Enter {
        return KeyAction::ToggleView;
    }

    // Mod+F stars or unstars the active row.
    if mod_down && !ev.mods.alt && !ev.mods.shift && letter_key(ev, tx, 'f') {
        return KeyAction::ToggleFavorite;
    }

    // Alt+Up / Alt+Down reorders a preset within its account group.
    let alt_only = ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.logo;
    if alt_only && matches!(ev.key, Key::Up | Key::Down) {
        return KeyAction::Reorder(if ev.key == Key::Down { 1 } else { -1 });
    }

    // Alt+F toggles fast speed; Alt+Shift+F opens/closes the speed submenu.
    if alt_only && letter_key(ev, tx, 'f') {
        return if ev.mods.shift {
            KeyAction::ToggleSpeedMenu
        } else {
            KeyAction::FlipSpeed
        };
    }

    if any_mod {
        return KeyAction::Pass;
    }

    // Escape clears a search query first, before closing the menu.
    if ev.key == Key::Escape {
        return if !pk.search.text.is_empty() {
            KeyAction::ClearSearch
        } else {
            KeyAction::CloseEscape
        };
    }

    if matches!(ev.key, Key::Down | Key::Up) {
        return KeyAction::MoveHighlight(if ev.key == Key::Down { 1 } else { -1 });
    }

    if ev.key == Key::Enter {
        return KeyAction::PickActive;
    }

    // Tab cycles the provider serving the active preset row.
    if ev.key == Key::Tab {
        return if !ev.mods.shift {
            KeyAction::NextProvider
        } else {
            KeyAction::Consume
        };
    }

    // Left/Right step effort when the search caret is at the edge it points toward (RTL-aware).
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let up = if rtl { Key::Left } else { Key::Right };
    let down = if rtl { Key::Right } else { Key::Left };
    if ev.key == up || ev.key == down {
        let len = pk.search.text.len();
        let at_end = pk.search.anchor == len && pk.search.focus == len;
        let at_start = pk.search.anchor == 0 && pk.search.focus == 0;
        if (ev.key == up && at_end) || (ev.key == down && at_start) {
            return KeyAction::StepEffort(if ev.key == up { 1 } else { -1 });
        }
    }

    // Backspace with empty search in Favorites removes the active preset.
    if ev.key == Key::Backspace
        && pk.search.text.is_empty()
        && effective_view(pk) == PresetView::Presets
    {
        return KeyAction::RemoveActive;
    }

    KeyAction::Pass
}

#[inline(never)]
fn clear_search(pk: &mut Pickers, tx: &mut Tx) {
    pk.search.text.clear();
    pk.search.set_selection(0, 0);
    pk.preset_menu.active.clear();
    pk.preset_menu.speed_menu.step(SpeedEvent::Close);
    tx.scroll_to_y("model-presets-scroll", 0.0);
}

#[inline(never)]
fn step_speed_menu(pk: &mut Pickers, ev: &KeyEvent, offered: &[super::Speed], tx: &mut Tx) -> bool {
    if !matches!(ev.key, Key::Down | Key::Up) {
        return false;
    }
    let speeds = ordered_speeds(offered);
    let delta = if ev.key == Key::Down { 1 } else { -1 };
    let last = speeds.len().saturating_sub(1);
    let menu = &mut pk.preset_menu.speed_menu;
    menu.step(SpeedEvent::Move { delta, last });
    if let SpeedMenu::Open(index) = *menu {
        tx.scroll_into_view_in(
            "speed-options",
            super::tune::option_key(speeds[index].as_deref()),
        );
    }
    true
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

    // The model command closes the menu it opened.
    if crate::keymap::Bind::Model.matches_tx(ev, tx) {
        s.close_picker_with(menu::CloseReason::Escape, tx);
        return true;
    }

    let any_mod = ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo;
    // While the speed submenu is open, arrows, Enter, and Escape stay in it.
    if let SpeedMenu::Open(speed_idx) = s.pickers().preset_menu.speed_menu
        && !any_mod
    {
        // A catalog refresh can remove the submenu while search still has focus.
        let offered = active_row(s)
            .map(|row| s.pickers().speeds_for(&row.model.key))
            .unwrap_or_default();
        if offered.len() < 2 {
            open_speeds(s, false);
        } else if ev.key == Key::Escape {
            open_speeds(s, false);
            return true;
        } else if ev.key == Key::Enter {
            let speeds = ordered_speeds(&offered);
            if let Some(chosen) = speeds.get(speed_idx) {
                set_speed(s, chosen.clone(), false);
            } else {
                // A vanished tier isn't a selection of Standard.
                open_speeds(s, false);
            }
            return true;
        } else if step_speed_menu(s.pickers_mut(), ev, &offered, tx) {
            return true;
        }
    }

    match classify_key(s.pickers(), ev, tx) {
        KeyAction::Pass => false,
        KeyAction::Consume => true,
        KeyAction::PickNumber(num) => {
            let picked = entries(s).into_iter().find_map(|entry| match entry {
                Entry::Row {
                    row,
                    number: Some(n),
                    ..
                } if n == num => Some(row.preset),
                _ => None,
            });
            if let Some(preset) = picked {
                apply_preset(s, &preset);
                s.close_picker_with(menu::CloseReason::Picked, tx);
            }
            true
        }
        KeyAction::ToggleView => {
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
            true
        }
        KeyAction::ToggleFavorite => {
            if let Some(id) = active_row(s).map(|r| r.id) {
                toggle_favorite_row(s, &id, tx);
            }
            true
        }
        KeyAction::Reorder(delta) => {
            reorder_active_preset(s, delta, tx);
            true
        }
        KeyAction::ToggleSpeedMenu => {
            let was_open = s.pickers().preset_menu.speed_menu.is_open();
            open_speeds(s, !was_open);
            true
        }
        KeyAction::FlipSpeed => {
            flip_speed(s, false);
            true
        }
        KeyAction::ClearSearch => {
            clear_search(s.pickers_mut(), tx);
            true
        }
        KeyAction::CloseEscape => {
            s.close_picker_with(menu::CloseReason::Escape, tx);
            true
        }
        KeyAction::MoveHighlight(delta) => {
            move_highlight(s, delta, tx);
            true
        }
        KeyAction::PickActive => {
            let preset = if s.pickers().search.preedit().is_none() {
                active_row(s).map(|r| r.preset)
            } else {
                None
            };
            if let Some(preset) = preset {
                apply_preset(s, &preset);
                s.close_picker_with(menu::CloseReason::Picked, tx);
            }
            true
        }
        KeyAction::NextProvider => {
            next_provider(s);
            true
        }
        KeyAction::StepEffort(delta) => {
            let stepped = active_row(s).and_then(|row| {
                let scale = effort_scale(row.model.variants.iter().map(String::as_str));
                let next = step_effort(
                    &scale,
                    &row.model.variants,
                    row.preset.variant.as_deref(),
                    delta,
                );
                (next != row.preset.variant).then_some(next)
            });
            if let Some(next) = stepped {
                set_effort(s, next, false);
            }
            true
        }
        KeyAction::RemoveActive => {
            remove_active_preset(s);
            true
        }
    }
}
