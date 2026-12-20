//! Non-generic model preset menu actions and state accessors compiled once inside
//! `opencode-pickers` behind [`PresetOps`].

use opencode_kit::model::Model;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::Tx;

use super::super::list::CATALOG;
use super::super::state::{
    Entry, Row, RowKind, SpeedEvent, ValidPreset, active_row_in, current_model_inner,
    current_preset_inner, entries_inner, is_favorite_model, listed_models, model_account_name,
    own_id, presets_list_inner, rows_from_entries, valid_presets_inner,
};
use super::super::{Preset, ordered_speeds, same_models, same_preset, toggle_speed};
use crate::{Effort, Kind, PickerHost, Pickers, Selection, menu};

/// Dyn-compatible host boundary for non-`El` preset menu helpers in `presets::{actions, keys, state}`.
///
/// Read-only methods inspect `PickerHost::pickers` without calling `pickers_mut` so tracked-state
/// cells stay clean until a mutation actually happens.
pub(in super::super) trait PresetOps: 'static {
    fn pickers(&self) -> &Pickers;
    fn pickers_mut(&mut self) -> &mut Pickers;
    fn selection(&self) -> Selection;
    fn commit_selection(&mut self, selected: Selection, kind: Kind);
    fn close_picker_with(&mut self, reason: menu::CloseReason, tx: &mut Tx);
    fn recent_at_open(&self) -> Vec<String>;
    fn nudge_preset(&mut self, index: usize, delta: i32, tx: &mut Tx);
}

const _: Option<&dyn PresetOps> = None;

impl<S: PickerHost> PresetOps for S {
    fn pickers(&self) -> &Pickers {
        <S as PickerHost>::pickers(self)
    }

    fn pickers_mut(&mut self) -> &mut Pickers {
        <S as PickerHost>::pickers_mut(self)
    }

    fn selection(&self) -> Selection {
        <S as PickerHost>::selection(self)
    }

    fn commit_selection(&mut self, selected: Selection, kind: Kind) {
        <S as PickerHost>::commit_selection(self, selected, kind);
    }

    fn close_picker_with(&mut self, reason: menu::CloseReason, tx: &mut Tx) {
        <S as PickerHost>::close_picker_with(self, reason, tx);
    }

    fn recent_at_open(&self) -> Vec<String> {
        super::super::list::recent_at_open(self)
    }

    fn nudge_preset(&mut self, index: usize, delta: i32, tx: &mut Tx) {
        super::super::reorder::nudge(self, index, delta, tx);
    }
}

#[inline(never)]
pub(in super::super) fn current_model(s: &dyn PresetOps) -> Option<&Model> {
    current_model_inner(s.pickers(), &s.selection().model)
}

#[inline(never)]
pub(in super::super) fn current_preset(s: &dyn PresetOps) -> Option<Preset> {
    current_preset_inner(s.pickers(), &s.selection().model)
}

#[inline(never)]
pub(in super::super) fn presets_list(s: &dyn PresetOps) -> Vec<Preset> {
    let agent = s.selection().agent;
    presets_list_inner(s.pickers(), &agent)
}

#[inline(never)]
pub(in super::super) fn valid_presets(s: &dyn PresetOps) -> Vec<ValidPreset<'_>> {
    let agent = s.selection().agent;
    valid_presets_inner(s.pickers(), &agent)
}

#[inline(never)]
pub(in super::super) fn entries(s: &dyn PresetOps) -> Vec<Entry<'_>> {
    let pk = s.pickers();
    let sel = s.selection();
    let valid = valid_presets_inner(pk, &sel.agent);
    entries_inner(pk, &sel.agent, &sel.model, valid)
}

#[inline(never)]
pub(in super::super) fn rows(s: &dyn PresetOps) -> Vec<Row<'_>> {
    rows_from_entries(entries(s))
}

#[inline(never)]
pub(in super::super) fn active_row(s: &dyn PresetOps) -> Option<Row<'_>> {
    let list = entries(s);
    active_row_in(&list, &s.pickers().preset_menu.active).cloned()
}

fn pick_initial_active(cur: Option<&Preset>, list: &[Row<'_>]) -> String {
    list.iter()
        .find(|r| same_preset(Some(&r.preset), cur))
        .or_else(|| list.iter().find(|r| r.kind == RowKind::Model))
        .map(|r| r.id.clone())
        .unwrap_or_default()
}

#[inline(never)]
pub(super) fn init_open(s: &mut dyn PresetOps) {
    if s.pickers().presets_store.saved().is_none() {
        let initial = presets_list(s);
        s.pickers_mut().presets_store.save(initial);
    }
    s.pickers_mut().preset_menu.reset();
    super::super::details::dismiss(s.pickers_mut());
    let recent = s.recent_at_open();
    s.pickers_mut().preset_menu.recent = recent;
    let start = {
        let ro: &dyn PresetOps = s;
        let cur = current_preset(ro);
        let list = rows(ro);
        pick_initial_active(cur.as_ref(), &list)
    };
    s.pickers_mut().preset_menu.active = start;
}

fn prepare_apply_preset(pk: &mut Pickers, preset: &Preset, selected: &mut Selection) -> bool {
    let std_key = preset.key();
    let target_key = pk
        .speed_model_key(&std_key, preset.speed.as_deref())
        .unwrap_or_else(|| std_key.clone());
    let Some(m) = pk.catalog.models.find_key(&target_key) else {
        return false;
    };
    let variant = m
        .resolve_effort(preset.variant.as_deref())
        .unwrap_or_default()
        .to_owned();
    m.provider().clone_into(&mut selected.model.provider);
    m.id().clone_into(&mut selected.model.id);
    pk.prefs.set_speed(&std_key, preset.speed.as_deref());
    pk.prefs.set_variant(&std_key, &variant);
    selected.model.variant = variant;
    selected.effort = Effort::Chosen;
    pk.prefs.picked(&std_key);
    true
}

#[inline(never)]
pub(in super::super) fn apply_preset(s: &mut dyn PresetOps, preset: &Preset) {
    let mut selected = s.selection();
    if prepare_apply_preset(s.pickers_mut(), preset, &mut selected) {
        s.commit_selection(selected, Kind::Model);
    }
}

#[inline(never)]
pub(super) fn switch_to_slot(s: &mut dyn PresetOps, number: usize) {
    let preset = number
        .checked_sub(1)
        .and_then(|i| valid_presets(s).get(i).map(|v| v.preset.clone()));
    if let Some(preset) = preset {
        apply_preset(s, &preset);
    }
}

#[inline(never)]
pub(super) fn highlight_row(pk: &mut Pickers, id: String, tx: &mut Tx) {
    let pm = &mut pk.preset_menu;
    pm.active = id;
    pm.speed_menu.step(SpeedEvent::Close);
    with_prefixed_key("model-presets-row-", &pm.active, |row| {
        tx.scroll_into_view_in("model-presets-scroll", row);
    });
}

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

#[inline(never)]
pub(in super::super) fn move_highlight(s: &mut dyn PresetOps, delta: i32, tx: &mut Tx) {
    let next_id = {
        let ro: &dyn PresetOps = s;
        let list = rows(ro);
        let cur_id = active_row(ro).map(|r| r.id);
        step_highlight_id(&list, cur_id.as_deref(), delta)
    };
    if let Some(next_id) = next_id {
        highlight_row(s.pickers_mut(), next_id, tx);
    }
}

#[inline(never)]
pub(super) fn adjust_row(
    s: &mut dyn PresetOps,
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
                    if !list.iter().any(|p| p.same_model(cur_preset))
                        && is_favorite_model(pk, cur_preset)
                    {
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

#[inline(never)]
pub(in super::super) fn set_effort(s: &mut dyn PresetOps, variant: String, apply_now: bool) {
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

#[inline(never)]
pub(in super::super) fn set_speed(s: &mut dyn PresetOps, speed: Option<String>, apply_now: bool) {
    let info = {
        let ro: &dyn PresetOps = s;
        active_row(ro).and_then(|row| {
            if let Some(sp) = &speed
                && !ro
                    .pickers()
                    .speeds_for(&row.model.key)
                    .iter()
                    .any(|x| x.id == *sp)
            {
                return None;
            }
            Some((row.id, row.kind, row.preset))
        })
    };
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

#[inline(never)]
pub(in super::super) fn flip_speed(s: &mut dyn PresetOps, apply_now: bool) {
    let next = {
        let ro: &dyn PresetOps = s;
        active_row(ro).and_then(|row| {
            let offered = ro.pickers().speeds_for(&row.model.key);
            let target = toggle_speed(&offered)?;
            Some(if row.preset.speed.is_some() {
                None
            } else {
                Some(target)
            })
        })
    };
    if let Some(next_speed) = next {
        set_speed(s, next_speed, apply_now);
    }
}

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

#[inline(never)]
pub(in super::super) fn open_speeds(s: &mut dyn PresetOps, open: bool) {
    let next_idx = if !open {
        None
    } else {
        let ro: &dyn PresetOps = s;
        active_row(ro).and_then(|row| speed_menu_open_index(ro.pickers(), &row))
    };
    s.pickers_mut()
        .preset_menu
        .speed_menu
        .step(next_idx.map_or(SpeedEvent::Close, SpeedEvent::OpenAt));
}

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
    let variant = target
        .resolve_effort(row.preset.variant.as_deref())
        .map(str::to_owned);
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

#[inline(never)]
pub(in super::super) fn next_provider(s: &mut dyn PresetOps) {
    let change = {
        let ro: &dyn PresetOps = s;
        active_row(ro).and_then(|row| next_provider_plan(ro.pickers(), &row))
    };
    if let Some((id, kind, cur, next)) = change {
        s.pickers_mut()
            .preset_menu
            .speed_menu
            .step(SpeedEvent::Close);
        adjust_row(s, &id, kind, &cur, next, false);
    }
}

#[inline(never)]
pub(in super::super) fn toggle_favorite_row(s: &mut dyn PresetOps, row_id: &str, tx: &mut Tx) {
    let info = {
        let ro: &dyn PresetOps = s;
        rows(ro).into_iter().find(|r| r.id == row_id).map(|r| {
            let tid = r.tweak_id().to_owned();
            let group = model_account_name(ro.pickers(), r.model);
            (r.kind, r.model.key.to_string(), r.preset, tid, group)
        })
    };
    let Some((kind, item_key, preset, tid, group)) = info else {
        return;
    };
    // The row moves between Favorites and its group, so its card would be left beside another.
    super::super::details::dismiss(s.pickers_mut());
    if s.pickers().search.text.trim().is_empty() {
        return toggle_favorite_in_list(s, row_id, kind, &item_key, preset, &tid, &group, tx);
    }
    match kind {
        RowKind::Preset(index) => {
            unfavorite_at(s, index);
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

/// Stars or unstars a row of the one list (`super::super::list`), keeping the highlight where the
/// person is. A model's row among its account's models stays in place and takes the highlight with
/// it; a Recent row moves up to the end of Favorites and the highlight follows it; a favorite that
/// is unstarred leaves the list's top, and the highlight takes the row that moves into its place.
#[allow(clippy::too_many_arguments)]
fn toggle_favorite_in_list(
    s: &mut dyn PresetOps,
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
        tx.keep_on_screen(super::super::view::heading_key(group));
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
        with_prefixed_key("model-presets-row-", &next, |row| {
            tx.scroll_into_view_in("model-presets-scroll", row);
        });
    }
    s.pickers_mut().preset_menu.active = next;
}

fn favorite_at(s: &mut dyn PresetOps, preset: Preset) {
    let mut list = presets_list(s);
    let pk = s.pickers_mut();
    let key = preset.key();
    let already = is_favorite_model(pk, &preset);
    list.push(preset);
    pk.preset_menu.speed_menu.step(SpeedEvent::Close);
    pk.presets_store.save(list);
    if !already {
        pk.toggle_favorite_key(&key);
    }
}

fn unfavorite_at(s: &mut dyn PresetOps, index: usize) {
    let list = presets_list(s);
    let pk = s.pickers_mut();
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

#[inline(never)]
pub(in super::super) fn remove_active_preset(s: &mut dyn PresetOps) {
    let plan = {
        let ro: &dyn PresetOps = s;
        let list = rows(ro);
        let row = active_row(ro);
        row.as_ref().and_then(|r| pick_remove_plan(&list, r))
    };
    let Some((index, next_id)) = plan else { return };
    unfavorite_at(s, index);
    s.pickers_mut().preset_menu.active = next_id;
}

#[inline(never)]
pub(in super::super) fn reorder_active_preset(s: &mut dyn PresetOps, delta: i32, tx: &mut Tx) {
    let index = active_row(s).and_then(|row| match row.kind {
        RowKind::Preset(index) if !row.is_catalog_row() => Some(index),
        _ => None,
    });
    if let Some(index) = index {
        s.nudge_preset(index, delta, tx);
    }
}

#[inline(never)]
pub(super) fn choose_row(s: &mut dyn PresetOps, row_id: &str, tx: &mut Tx) {
    let plan = {
        let ro: &dyn PresetOps = s;
        let Some(row) = rows(ro).into_iter().find(|r| r.id == row_id) else {
            return;
        };
        let is_active = active_row(ro).is_some_and(|a| a.id == row.id);
        let is_cur = same_preset(Some(&row.preset), current_preset(ro).as_ref());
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
