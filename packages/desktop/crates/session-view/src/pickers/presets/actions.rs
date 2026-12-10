//! Mutating actions for the experimental model preset menu
//! (`packages/app/src/providers/models/preset-menu.tsx`, `opencode#69456`).

use rune::Tx;

use super::list::CATALOG;
use super::state::{
    PresetView, Row, RowKind, active_row, current_preset, effective_view, is_favorite_model,
    listed_models, model_account, own_id, presets_list, rows, valid_presets,
};
use super::{Preset, move_preset, ordered_speeds, same_models, same_preset, toggle_speed};
use crate::pickers::{Effort, Kind, PickerHost, menu};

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
        list.iter()
            .find(|r| same_preset(Some(&r.preset), cur.as_ref()))
            .or_else(|| list.iter().find(|r| r.kind == RowKind::Model))
            .map(|r| r.id.clone())
            .unwrap_or_default()
    };
    s.pickers_mut().preset_menu.active = start;
}

/// Applies `preset` (model + speed + effort) to the active session/draft selection.
pub fn apply_preset<S: PickerHost>(s: &mut S, preset: &Preset) {
    let std_key = preset.key();
    let target_key = s
        .pickers()
        .speed_model_key(&std_key, preset.speed.as_deref())
        .unwrap_or_else(|| std_key.clone());
    let variant = preset.variant.clone().unwrap_or_default();
    {
        let pk = s.pickers_mut();
        pk.prefs.set_speed(&std_key, preset.speed.as_deref());
        pk.prefs.set_variant(&std_key, &variant);
    }
    let mut selected = s.selection();
    let Some(m) = s.pickers().catalog.models.find_key(&target_key).cloned() else { return };
    m.provider().clone_into(&mut selected.model.provider);
    m.id().clone_into(&mut selected.model.id);
    selected.model.variant = variant;
    selected.effort = Effort::Chosen;
    s.pickers_mut().prefs.picked(&std_key);
    s.commit_selection(selected, Kind::Model);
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

pub fn highlight_row<S: PickerHost>(s: &mut S, id: String, tx: &mut Tx) {
    let row = format!("model-presets-row-{id}");
    let pm = &mut s.pickers_mut().preset_menu;
    pm.active = id;
    pm.speeds_open = None;
    tx.scroll_into_view_in("model-presets-scroll", row);
}

pub fn move_highlight<S: PickerHost>(s: &mut S, delta: i32, tx: &mut Tx) {
    let next_id = {
        let list = rows(s);
        if list.is_empty() {
            return;
        }
        let cur_id = active_row(s).map(|r| r.id);
        let at = cur_id.and_then(|id| list.iter().position(|r| r.id == id)).unwrap_or(0) as i32;
        let next = (at + delta).clamp(0, (list.len() - 1) as i32) as usize;
        list[next].id.clone()
    };
    highlight_row(s, next_id, tx);
}

pub fn set_view<S: PickerHost>(s: &mut S, next: PresetView, tx: &mut Tx) {
    let prev_key = active_row(s).map(|r| r.model.key.to_string());
    {
        let pk = s.pickers_mut();
        pk.preset_menu.view = next;
        pk.preset_menu.active.clear();
        pk.preset_menu.speeds_open = None;
        pk.search.text.clear();
        pk.search.set_selection(0, 0);
        pk.search.focused = true;
    }
    tx.scroll_to_y("model-presets-scroll", 0.0);
    let same_id = prev_key.and_then(|key| {
        rows(s)
            .into_iter()
            .find(|r| r.model.key.as_ref() == key)
            .map(|r| r.id)
    });
    if let Some(id) = same_id {
        highlight_row(s, id, tx);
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
                s.pickers_mut().presets_store.save(list);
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

pub fn set_effort<S: PickerHost>(s: &mut S, variant: Option<String>, apply_now: bool) {
    let info = active_row(s).and_then(|row| {
        if let Some(v) = &variant
            && !row.model.variants.iter().any(|x| x == v)
        {
            return None;
        }
        Some((row.id, row.kind, row.preset))
    });
    let Some((id, kind, cur)) = info else { return };
    let next = Preset { variant, ..cur.clone() };
    adjust_row(s, &id, kind, &cur, next, apply_now);
}

pub fn set_speed<S: PickerHost>(s: &mut S, speed: Option<String>, apply_now: bool) {
    let info = active_row(s).and_then(|row| {
        if let Some(sp) = &speed
            && !s.pickers().speeds_for(&row.model.key).iter().any(|x| x.id == *sp)
        {
            return None;
        }
        Some((row.id, row.kind, row.preset))
    });
    let Some((id, kind, cur)) = info else { return };
    s.pickers_mut().preset_menu.speeds_open = None;
    let next = Preset { speed, ..cur.clone() };
    adjust_row(s, &id, kind, &cur, next, apply_now);
}

pub fn flip_speed<S: PickerHost>(s: &mut S, apply_now: bool) {
    let next = active_row(s).and_then(|row| {
        let offered = s.pickers().speeds_for(&row.model.key);
        let target = toggle_speed(&offered)?;
        Some(if row.preset.speed.is_some() { None } else { Some(target) })
    });
    if let Some(next_speed) = next {
        set_speed(s, next_speed, apply_now);
    }
}

pub fn open_speeds<S: PickerHost>(s: &mut S, open: bool) {
    let next_idx = if !open {
        None
    } else {
        active_row(s).and_then(|row| {
            let offered = s.pickers().speeds_for(&row.model.key);
            if offered.len() < 2 {
                return None;
            }
            let order = ordered_speeds(&offered);
            Some(order.iter().position(|sp| *sp == row.preset.speed).unwrap_or(0))
        })
    };
    s.pickers_mut().preset_menu.speeds_open = next_idx;
}

pub fn next_provider<S: PickerHost>(s: &mut S) {
    let change = active_row(s).and_then(|row| {
        // A row among an account's models is that provider's own row.
        if row.kind == RowKind::Model || row.is_catalog_row() {
            return None;
        }
        let pk = s.pickers();
        let catalog = listed_models(pk);
        let peers = same_models(row.model, &catalog);
        if peers.len() < 2 {
            return None;
        }
        let cur_idx = peers.iter().position(|m| m.key == row.model.key).unwrap_or(0);
        let target = peers[(cur_idx + 1) % peers.len()];
        let variant = row
            .preset
            .variant
            .as_ref()
            .filter(|v| target.variants.iter().any(|x| x == *v))
            .cloned();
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
        Some((row.id, row.kind, row.preset, next))
    });
    if let Some((id, kind, cur, next)) = change {
        adjust_row(s, &id, kind, &cur, next, false);
    }
}

pub fn toggle_favorite_row<S: PickerHost>(s: &mut S, row_id: &str, tx: &mut Tx) {
    let info = rows(s)
        .into_iter()
        .find(|r| r.id == row_id)
        .map(|r| {
            let tid = r.tweak_id().to_owned();
            let group = super::state::model_account_name(s.pickers(), r.model);
            (r.kind, r.model.key.to_string(), r.preset, tid, group)
        });
    let Some((kind, item_key, preset, tid, group)) = info else { return };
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
        let same = list.iter().find(|r| r.is_catalog_row() == in_catalog && r.model.key.as_ref() == model_key);
        let fallback = list.get(place.min(list.len().saturating_sub(1)));
        let pick = match kind {
            // Unstarred at the top: its model may not be listed there any more.
            RowKind::Preset(_) if !in_catalog => fallback,
            _ => same.or(fallback),
        };
        pick.map(|r| r.id.clone()).unwrap_or_default()
    };
    if !in_catalog && !next.is_empty() {
        tx.scroll_into_view_in("model-presets-scroll", format!("model-presets-row-{next}"));
    }
    s.pickers_mut().preset_menu.active = next;
}

fn favorite_at<S: PickerHost>(s: &mut S, preset: Preset) {
    let mut list = presets_list(s);
    list.push(preset.clone());
    let key = preset.key();
    let already = is_favorite_model(s.pickers(), &preset);
    let pk = s.pickers_mut();
    pk.presets_store.save(list);
    if !already {
        pk.toggle_favorite_key(&key);
    }
}

fn unfavorite_at<S: PickerHost>(s: &mut S, index: usize) {
    let list = presets_list(s);
    let Some(removed) = list.get(index).cloned() else { return };
    let rest: Vec<Preset> = list.into_iter().enumerate().filter_map(|(i, p)| (i != index).then_some(p)).collect();
    let still_has = rest.iter().any(|p| p.same_model(&removed));
    let key = removed.key();
    let was_fav = is_favorite_model(s.pickers(), &removed);
    let pk = s.pickers_mut();
    pk.presets_store.save(rest);
    if !still_has && was_fav {
        pk.toggle_favorite_key(&key);
    }
}

pub fn remove_active_preset<S: PickerHost>(s: &mut S) {
    let plan = {
        let list = rows(s);
        let Some(row) = active_row(s) else { return };
        let RowKind::Preset(index) = row.kind else { return };
        // The one list: Backspace takes a favorite out of Favorites, not a model out of its account.
        if row.is_catalog_row() {
            return;
        }
        let place = list.iter().position(|r| r.id == row.id).unwrap_or(0);
        let next_id = match list.get(place + 1).or_else(|| place.checked_sub(1).and_then(|i| list.get(i))) {
            Some(Row { kind: RowKind::Preset(ni), .. }) => {
                format!("preset:{}", if *ni > index { *ni - 1 } else { *ni })
            }
            Some(n) => n.id.clone(),
            None => String::new(),
        };
        (index, next_id)
    };
    unfavorite_at(s, plan.0);
    s.pickers_mut().preset_menu.active = plan.1;
}

pub fn reorder_active_preset<S: PickerHost>(s: &mut S, delta: i32, tx: &mut Tx) {
    let plan = {
        let Some(row) = active_row(s) else { return };
        let RowKind::Preset(index) = row.kind else { return };
        if row.is_catalog_row() {
            return;
        }
        let single = s.picker_presets_single_list();
        let valid = valid_presets(s);
        let Some(pos) = valid.iter().position(|e| e.index == index) else { return };
        let target_pos = pos as i32 + delta;
        if target_pos < 0 || target_pos as usize >= valid.len() {
            return;
        }
        let target = &valid[target_pos as usize];
        let pk = s.pickers();
        // Under account headings a favorite moves only within its account; the one list has none.
        if !single && model_account(pk, target.model) != model_account(pk, row.model) {
            return;
        }
        let target_index = target.index;
        (move_preset(&presets_list(s), index, target_index), target_index)
    };
    s.pickers_mut().presets_store.save(plan.0);
    highlight_row(s, format!("preset:{}", plan.1), tx);
}

/// Pointer click on a row: closes if already active & current, else applies and stays open for tuning.
pub fn choose_row<S: PickerHost>(s: &mut S, row_id: &str, tx: &mut Tx) {
    let plan = {
        let Some(row) = rows(s).into_iter().find(|r| r.id == row_id) else { return };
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
        pm.speeds_open = None;
    }
    apply_preset(s, &plan.2);
}