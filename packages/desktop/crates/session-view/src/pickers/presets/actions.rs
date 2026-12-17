//! Mutating actions for the experimental model preset menu
//! (`packages/app/src/providers/models/preset-menu.tsx`, `opencode#69456`).

use rune::Tx;

use super::list::CATALOG;
use super::state::{
    PresetView, Row, RowKind, SpeedEvent, active_row, current_preset, effective_view,
    is_favorite_model, listed_models, own_id, presets_list, rows, valid_presets,
};
use super::{Preset, ordered_speeds, same_models, same_preset, toggle_speed};
use crate::pickers::{Effort, Kind, PickerHost, Pickers, Selection, menu};

#[inline(never)]
fn pick_initial_active(cur: Option<&Preset>, list: &[Row<'_>]) -> String {
    list.iter()
        .find(|r| same_preset(Some(&r.preset), cur))
        .or_else(|| list.iter().find(|r| r.kind == RowKind::Model))
        .map(|r| r.id.clone())
        .unwrap_or_default()
}

/// Initializes highlight and settles saved presets when opening the preset menu.
pub fn init_open<S: PickerHost>(s: &mut S) {
    if s.pickers().presets_store.saved().is_none() {
        let initial = presets_list(s);
        s.pickers_mut().presets_store.save(initial);
    }
    s.pickers_mut().preset_menu.reset();
    if s.picker_presets_single_list() {
        let recent = super::list::recent_at_open(s);
        s.pickers_mut().preset_menu.recent = recent;
    }
    let start = {
        let cur = current_preset(s);
        let list = rows(s);
        pick_initial_active(cur.as_ref(), &list)
    };
    s.pickers_mut().preset_menu.active = start;
}

#[inline(never)]
fn prepare_apply_preset(pk: &mut Pickers, preset: &Preset, selected: &mut Selection) -> bool {
    let std_key = preset.key();
    let target_key = pk
        .speed_model_key(&std_key, preset.speed.as_deref())
        .unwrap_or_else(|| std_key.clone());
    let Some(m) = pk.catalog.models.find_key(&target_key) else { return false };
    let variant = m.resolve_effort(preset.variant.as_deref()).unwrap_or_default().to_owned();
    m.provider().clone_into(&mut selected.model.provider);
    m.id().clone_into(&mut selected.model.id);
    pk.prefs.set_speed(&std_key, preset.speed.as_deref());
    pk.prefs.set_variant(&std_key, &variant);
    selected.model.variant = variant;
    selected.effort = Effort::Chosen;
    pk.prefs.picked(&std_key);
    true
}

/// Applies `preset` (model + speed + effort) to the active session/draft selection.
pub fn apply_preset<S: PickerHost>(s: &mut S, preset: &Preset) {
    let mut selected = s.selection();
    if prepare_apply_preset(s.pickers_mut(), preset, &mut selected) {
        s.commit_selection(selected, Kind::Model);
    }
}

/// Switches to favorite `number` (1-based, `Alt+1..9`).
pub fn switch_to_slot<S: PickerHost>(s: &mut S, number: usize) {
    let preset = number
        .checked_sub(1)
        .and_then(|i| valid_presets(s).get(i).map(|v| v.preset.clone()));
    if let Some(preset) = preset {
        apply_preset(s, &preset);
    }
}

#[inline(never)]
fn highlight_row_inner(pk: &mut Pickers, id: String, tx: &mut Tx) {
    let row = format!("model-presets-row-{id}");
    let pm = &mut pk.preset_menu;
    pm.active = id;
    pm.speed_menu.step(SpeedEvent::Close);
    tx.scroll_into_view_in("model-presets-scroll", row);
}

pub fn highlight_row<S: PickerHost>(s: &mut S, id: String, tx: &mut Tx) {
    highlight_row_inner(s.pickers_mut(), id, tx);
}

#[inline(never)]
fn step_highlight_id(list: &[Row<'_>], cur_id: Option<&str>, delta: i32) -> Option<String> {
    if list.is_empty() {
        return None;
    }
    let at = cur_id
        .and_then(|id| list.iter().position(|r| r.id == id))
        .unwrap_or(0) as i32;
    let next = (at + delta).clamp(0, (list.len() - 1) as i32) as usize;
    Some(list[next].id.clone())
}

pub fn move_highlight<S: PickerHost>(s: &mut S, delta: i32, tx: &mut Tx) {
    let next_id = {
        let list = rows(s);
        let cur_id = active_row(s).map(|r| r.id);
        step_highlight_id(&list, cur_id.as_deref(), delta)
    };
    if let Some(next_id) = next_id {
        highlight_row_inner(s.pickers_mut(), next_id, tx);
    }
}

#[inline(never)]
fn reset_view_state(pk: &mut Pickers, next: PresetView, tx: &mut Tx) {
    pk.preset_menu.view = next;
    pk.preset_menu.active.clear();
    pk.preset_menu.speed_menu.step(SpeedEvent::Close);
    pk.search.text.clear();
    pk.search.set_selection(0, 0);
    pk.search.focused = true;
    tx.scroll_to_y("model-presets-scroll", 0.0);
}

pub fn set_view<S: PickerHost>(s: &mut S, next: PresetView, tx: &mut Tx) {
    let prev_key = active_row(s).map(|r| r.model.key.to_string());
    reset_view_state(s.pickers_mut(), next, tx);
    let same_id = prev_key.and_then(|key| {
        rows(s)
            .into_iter()
            .find(|r| r.model.key.as_ref() == key)
            .map(|r| r.id)
    });
    if let Some(id) = same_id {
        highlight_row_inner(s.pickers_mut(), id, tx);
    }
}

pub fn adjust_row<S: PickerHost>(
    s: &mut S,
    row_id: &str,
    kind: RowKind,
    cur_preset: &Preset,
    next: Preset,
    apply_now: bool,
) {
    let in_use = same_preset(Some(cur_preset), current_preset(s).as_ref());
    match kind {
        RowKind::Preset(idx) => {
            let mut list = presets_list(s);
            if let Some(slot) = list.get_mut(idx) {
                *slot = next.clone();
                // `nextProvider` (packages/app/src/providers/models/preset-menu.tsx)
                // changes the favorite's model key. Keep the membership list in sync
                // or presets_list filters the replacement out on the next frame.
                let pk = s.pickers_mut();
                if !cur_preset.same_model(&next) {
                    if !list.iter().any(|p| p.same_model(cur_preset)) && is_favorite_model(pk, cur_preset) {
                        pk.toggle_favorite_key(&cur_preset.key());
                    }
                    if !is_favorite_model(pk, &next) {
                        pk.toggle_favorite_key(&next.key());
                    }
                }
                pk.presets_store.save(list);
            }
        }
        RowKind::Model => {
            let tid = own_id(row_id).to_owned();
            s.pickers_mut().preset_menu.tweak.insert(tid, next.clone());
        }
    }
    if apply_now || in_use {
        apply_preset(s, &next);
    }
}

pub fn set_effort<S: PickerHost>(s: &mut S, variant: String, apply_now: bool) {
    let info = active_row(s).and_then(|row| {
        if !row.model.effort_levels().any(|v| v == variant) {
            return None;
        }
        Some((row.id, row.kind, row.preset))
    });
    let Some((id, kind, cur)) = info else { return };
    let next = Preset {
        variant: Some(variant),
        ..cur.clone()
    };
    adjust_row(s, &id, kind, &cur, next, apply_now);
}

pub fn set_speed<S: PickerHost>(s: &mut S, speed: Option<String>, apply_now: bool) {
    let info = active_row(s).and_then(|row| {
        if let Some(sp) = &speed
            && !s
                .pickers()
                .speeds_for(&row.model.key)
                .iter()
                .any(|x| x.id == *sp)
        {
            return None;
        }
        Some((row.id, row.kind, row.preset))
    });
    let Some((id, kind, cur)) = info else { return };
    s.pickers_mut()
        .preset_menu
        .speed_menu
        .step(SpeedEvent::Close);
    let next = Preset {
        speed,
        ..cur.clone()
    };
    adjust_row(s, &id, kind, &cur, next, apply_now);
}

pub fn flip_speed<S: PickerHost>(s: &mut S, apply_now: bool) {
    let next = active_row(s).and_then(|row| {
        let offered = s.pickers().speeds_for(&row.model.key);
        let target = toggle_speed(&offered)?;
        Some(if row.preset.speed.is_some() {
            None
        } else {
            Some(target)
        })
    });
    if let Some(next_speed) = next {
        set_speed(s, next_speed, apply_now);
    }
}

#[inline(never)]
fn speed_menu_open_index(pk: &Pickers, row: &Row<'_>) -> Option<usize> {
    let offered = pk.speeds_for(&row.model.key);
    if offered.is_empty() {
        return None;
    }
    let order = ordered_speeds(&offered);
    Some(
        order
            .iter()
            .position(|sp| *sp == row.preset.speed)
            .unwrap_or(0),
    )
}

pub fn open_speeds<S: PickerHost>(s: &mut S, open: bool) {
    let next_idx = if !open {
        None
    } else {
        active_row(s).and_then(|row| speed_menu_open_index(s.pickers(), &row))
    };
    s.pickers_mut()
        .preset_menu
        .speed_menu
        .step(next_idx.map_or(SpeedEvent::Close, SpeedEvent::OpenAt));
}

#[inline(never)]
fn next_provider_plan(pk: &Pickers, row: &Row<'_>) -> Option<(String, RowKind, Preset, Preset)> {
    // A row among an account's models is that provider's own row.
    if row.kind == RowKind::Model || row.is_catalog_row() {
        return None;
    }
    let catalog = listed_models(pk);
    let peers = same_models(row.model, &catalog);
    if peers.len() < 2 {
        return None;
    }
    let cur_idx = peers
        .iter()
        .position(|m| m.key == row.model.key)
        .unwrap_or(0);
    let target = peers[(cur_idx + 1) % peers.len()];
    let variant = target.resolve_effort(row.preset.variant.as_deref()).map(str::to_owned);
    let speed = row
        .preset
        .speed
        .as_ref()
        .filter(|sp| pk.speeds_for(&target.key).iter().any(|x| x.id == **sp))
        .cloned();
    let next = Preset {
        provider_id: target.provider().to_owned(),
        model_id: target.id().to_owned(),
        variant,
        speed,
    };
    Some((row.id.clone(), row.kind, row.preset.clone(), next))
}

pub fn next_provider<S: PickerHost>(s: &mut S) {
    let change = active_row(s).and_then(|row| next_provider_plan(s.pickers(), &row));
    if let Some((id, kind, cur, next)) = change {
        s.pickers_mut()
            .preset_menu
            .speed_menu
            .step(SpeedEvent::Close);
        adjust_row(s, &id, kind, &cur, next, false);
    }
}

pub fn toggle_favorite_row<S: PickerHost>(s: &mut S, row_id: &str, tx: &mut Tx) {
    let info = rows(s).into_iter().find(|r| r.id == row_id).map(|r| {
        let tid = r.tweak_id().to_owned();
        let group = super::state::model_account_name(s.pickers(), r.model);
        (r.kind, r.model.key.to_string(), r.preset, tid, group)
    });
    let Some((kind, item_key, preset, tid, group)) = info else {
        return;
    };
    if s.picker_presets_single_list() && effective_view(s.pickers()) == PresetView::Presets {
        return toggle_favorite_in_list(s, row_id, kind, &item_key, preset, &tid, &group, tx);
    }
    match kind {
        RowKind::Preset(index) => {
            unfavorite_at(s, index);
            if effective_view(s.pickers()) == PresetView::Presets {
                return;
            }
            let next_id = rows(s)
                .into_iter()
                .find(|r| r.model.key.as_ref() == item_key)
                .map(|r| r.id);
            if let Some(id) = next_id {
                s.pickers_mut().preset_menu.active = id;
            }
        }
        RowKind::Model => {
            let index = presets_list(s).len();
            favorite_at(s, preset);
            let pm = &mut s.pickers_mut().preset_menu;
            pm.tweak.remove(&tid);
            pm.active = format!("preset:{index}");
        }
    }
}

#[inline(never)]
fn pick_toggle_list_next(
    list: &[Row<'_>],
    in_catalog: bool,
    model_key: &str,
    kind: RowKind,
    place: usize,
) -> String {
    let same = list
        .iter()
        .find(|r| r.is_catalog_row() == in_catalog && r.model.key.as_ref() == model_key);
    let fallback = list.get(place.min(list.len().saturating_sub(1)));
    let pick = match kind {
        // Unstarred at the top: its model may not be listed there any more.
        RowKind::Preset(_) if !in_catalog => fallback,
        _ => same.or(fallback),
    };
    pick.map(|r| r.id.clone()).unwrap_or_default()
}

/// Stars or unstars a row of the one list (`super::list`), keeping the highlight where the person
/// is. A model's row among its account's models stays in place and takes the highlight with it;
/// a Recent row moves up to the end of Favorites and the highlight follows it; a favorite that is
/// unstarred leaves the list's top, and the highlight takes the row that moves into its place.
#[allow(clippy::too_many_arguments)]
fn toggle_favorite_in_list<S: PickerHost>(
    s: &mut S,
    row_id: &str,
    kind: RowKind,
    model_key: &str,
    preset: Preset,
    tid: &str,
    group: &str,
    tx: &mut Tx,
) {
    let in_catalog = row_id.starts_with(CATALOG);
    // Starring a model among its account's models adds a row to Favorites, above it: the list
    // holds its account's heading where it is, so the row stays under the pointer.
    if in_catalog {
        tx.keep_on_screen(super::view::heading_key(group));
    }
    let place = rows(s).iter().position(|r| r.id == row_id).unwrap_or(0);
    match kind {
        RowKind::Preset(index) => unfavorite_at(s, index),
        RowKind::Model => {
            favorite_at(s, preset);
            s.pickers_mut().preset_menu.tweak.remove(tid);
        }
    }
    let next = {
        let list = rows(s);
        pick_toggle_list_next(&list, in_catalog, model_key, kind, place)
    };
    if !in_catalog && !next.is_empty() {
        tx.scroll_into_view_in("model-presets-scroll", format!("model-presets-row-{next}"));
    }
    s.pickers_mut().preset_menu.active = next;
}

#[inline(never)]
fn favorite_at_inner(pk: &mut Pickers, mut list: Vec<Preset>, preset: Preset) {
    let key = preset.key();
    let already = is_favorite_model(pk, &preset);
    list.push(preset);
    pk.preset_menu.speed_menu.step(SpeedEvent::Close);
    pk.presets_store.save(list);
    if !already {
        pk.toggle_favorite_key(&key);
    }
}

fn favorite_at<S: PickerHost>(s: &mut S, preset: Preset) {
    let list = presets_list(s);
    favorite_at_inner(s.pickers_mut(), list, preset);
}

#[inline(never)]
fn unfavorite_at_inner(pk: &mut Pickers, list: Vec<Preset>, index: usize) {
    let Some(removed) = list.get(index).cloned() else {
        return;
    };
    let rest: Vec<Preset> = list
        .into_iter()
        .enumerate()
        .filter_map(|(i, p)| (i != index).then_some(p))
        .collect();
    let still_has = rest.iter().any(|p| p.same_model(&removed));
    let key = removed.key();
    let was_fav = is_favorite_model(pk, &removed);
    pk.preset_menu.speed_menu.step(SpeedEvent::Close);
    pk.presets_store.save(rest);
    if !still_has && was_fav {
        pk.toggle_favorite_key(&key);
    }
}

fn unfavorite_at<S: PickerHost>(s: &mut S, index: usize) {
    let list = presets_list(s);
    unfavorite_at_inner(s.pickers_mut(), list, index);
}

#[inline(never)]
fn pick_remove_plan(list: &[Row<'_>], row: &Row<'_>) -> Option<(usize, String)> {
    let RowKind::Preset(index) = row.kind else {
        return None;
    };
    // The one list: Backspace takes a favorite out of Favorites, not a model out of its account.
    if row.is_catalog_row() {
        return None;
    }
    let place = list.iter().position(|r| r.id == row.id).unwrap_or(0);
    let next_id = match list
        .get(place + 1)
        .or_else(|| place.checked_sub(1).and_then(|i| list.get(i)))
    {
        Some(Row {
            kind: RowKind::Preset(ni),
            ..
        }) => {
            format!("preset:{}", if *ni > index { *ni - 1 } else { *ni })
        }
        Some(n) => n.id.clone(),
        None => String::new(),
    };
    Some((index, next_id))
}

pub fn remove_active_preset<S: PickerHost>(s: &mut S) {
    let plan = {
        let list = rows(s);
        let row = active_row(s);
        row.as_ref().and_then(|r| pick_remove_plan(&list, r))
    };
    let Some((index, next_id)) = plan else { return };
    unfavorite_at(s, index);
    s.pickers_mut().preset_menu.active = next_id;
}

pub fn reorder_active_preset<S: PickerHost>(s: &mut S, delta: i32, tx: &mut Tx) {
    let Some(row) = active_row(s) else { return };
    if let RowKind::Preset(index) = row.kind
        && !row.is_catalog_row()
    {
        super::reorder::nudge(s, index, delta, tx);
    }
}

/// Pointer click on a row: closes if already active & current, else applies and stays open for tuning.
pub fn choose_row<S: PickerHost>(s: &mut S, row_id: &str, tx: &mut Tx) {
    let plan = {
        let Some(row) = rows(s).into_iter().find(|r| r.id == row_id) else {
            return;
        };
        let is_active = active_row(s).is_some_and(|a| a.id == row.id);
        let is_cur = same_preset(Some(&row.preset), current_preset(s).as_ref());
        (is_active && is_cur, row.id, row.preset)
    };
    if plan.0 {
        s.close_picker_with(menu::CloseReason::Picked, tx);
        return;
    }
    {
        let pm = &mut s.pickers_mut().preset_menu;
        pm.active = plan.1;
        pm.speed_menu.step(SpeedEvent::Close);
    }
    apply_preset(s, &plan.2);
}
