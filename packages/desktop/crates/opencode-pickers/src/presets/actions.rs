//! Mutating actions for the model preset menu
//! (`packages/app/src/providers/models/preset-menu.tsx`, `opencode#69456`).

pub(super) mod ops;

use rune::Tx;

use super::Preset;
use super::state::RowKind;
use crate::PickerHost;

/// Initializes highlight and settles saved presets when opening the preset menu.
#[inline]
pub fn init_open<S: PickerHost>(s: &mut S) {
    ops::init_open(s);
}

/// Applies `preset` (model + speed + effort) to the active session/draft selection.
#[inline]
pub fn apply_preset<S: PickerHost>(s: &mut S, preset: &Preset) {
    ops::apply_preset(s, preset);
}

/// Switches to favorite `number` (1-based, `Alt+1..9`).
#[inline]
pub fn switch_to_slot<S: PickerHost>(s: &mut S, number: usize) {
    ops::switch_to_slot(s, number);
}

#[inline]
pub fn highlight_row<S: PickerHost>(s: &mut S, id: String, tx: &mut Tx) {
    ops::highlight_row(s.pickers_mut(), id, tx);
}

#[inline]
pub fn move_highlight<S: PickerHost>(s: &mut S, delta: i32, tx: &mut Tx) {
    ops::move_highlight(s, delta, tx);
}

#[inline]
pub fn adjust_row<S: PickerHost>(
    s: &mut S,
    row_id: &str,
    kind: RowKind,
    cur_preset: &Preset,
    next: Preset,
    apply_now: bool,
) {
    ops::adjust_row(s, row_id, kind, cur_preset, next, apply_now);
}

#[inline]
pub fn set_effort<S: PickerHost>(s: &mut S, variant: String, apply_now: bool) {
    ops::set_effort(s, variant, apply_now);
}

#[inline]
pub fn set_speed<S: PickerHost>(s: &mut S, speed: Option<String>, apply_now: bool) {
    ops::set_speed(s, speed, apply_now);
}

#[inline]
pub fn flip_speed<S: PickerHost>(s: &mut S, apply_now: bool) {
    ops::flip_speed(s, apply_now);
}

#[inline]
pub fn open_speeds<S: PickerHost>(s: &mut S, open: bool) {
    ops::open_speeds(s, open);
}

#[inline]
pub fn next_provider<S: PickerHost>(s: &mut S) {
    ops::next_provider(s);
}

#[inline]
pub fn toggle_favorite_row<S: PickerHost>(s: &mut S, row_id: &str, tx: &mut Tx) {
    ops::toggle_favorite_row(s, row_id, tx);
}

/// Folds an account's models shut, or lists them again.
#[inline]
pub fn toggle_fold<S: PickerHost>(s: &mut S, account: &str, tx: &mut Tx) {
    ops::toggle_fold(s, account, tx);
}

#[inline]
pub fn reorder_active_preset<S: PickerHost>(s: &mut S, delta: i32, tx: &mut Tx) {
    ops::reorder_active_preset(s, delta, tx);
}

/// Pointer click on a row: closes if already active & current, else applies and stays open for tuning.
#[inline]
pub fn choose_row<S: PickerHost>(s: &mut S, row_id: &str, tx: &mut Tx) {
    ops::choose_row(s, row_id, tx);
}
