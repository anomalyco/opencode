//! State, list derivation, and row actions for the experimental model preset menu
//! (`packages/app/src/providers/models/preset-menu.tsx`, `opencode#69456`).

use std::collections::{HashMap, HashSet};

use opencode_kit::model::{Model, ModelRef};

use super::{
    Offer, OfferFilter, PRESET_SLOTS, Preset, account_name, account_of, offer_of, offer_query,
    provider_display_name, same_preset, speed_for, speed_query,
};
use crate::pickers::{PickerHost, Pickers, search};

/// Rows the "On offer" group shows in All view before searching for "free" or "deals".
const OFFER_ROWS: usize = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PresetView {
    #[default]
    Presets,
    All,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) enum SpeedMenu {
    #[default]
    Closed,
    Open(usize),
}

pub(super) enum SpeedEvent {
    OpenAt(usize),
    Move { delta: isize, last: usize },
    Close,
}

impl SpeedMenu {
    pub(super) fn is_open(self) -> bool {
        matches!(self, Self::Open(_))
    }

    pub(super) fn step(&mut self, event: SpeedEvent) {
        *self = match (*self, event) {
            (_, SpeedEvent::Close) | (Self::Closed, SpeedEvent::Move { .. }) => Self::Closed,
            (_, SpeedEvent::OpenAt(index)) => Self::Open(index),
            (Self::Open(index), SpeedEvent::Move { delta, last }) => {
                Self::Open(index.saturating_add_signed(delta).min(last))
            }
        };
    }
}

/// Ephemeral UI state while the composer preset menu is open.
#[derive(Clone, Debug, Default)]
pub struct PresetMenuState {
    pub view: PresetView,
    pub(super) drag: super::reorder::State,
    pub active: String,
    pub tweak: HashMap<String, Preset>,
    pub(super) speed_menu: SpeedMenu,
    /// The one list's Recent models (`super::list`), as they stood when the menu opened: a click
    /// applies a row with the menu open, and the rows must not move under the pointer.
    pub recent: Vec<String>,
}

impl PresetMenuState {
    pub fn reset(&mut self) {
        self.view = PresetView::Presets;
        self.drag = Default::default();
        self.active.clear();
        self.tweak.clear();
        self.speed_menu.step(SpeedEvent::Close);
        self.recent.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Preset(usize),
    Model,
}

#[derive(Clone)]
pub struct Row<'a> {
    pub kind: RowKind,
    pub id: String,
    pub preset: Preset,
    pub model: &'a Model,
}

/// A row's id without what marks it as another row's copy: "On offer"'s rows, and the one list's
/// rows by account (`super::list::CATALOG`).
pub fn own_id(id: &str) -> &str {
    id.strip_prefix("offer:")
        .or_else(|| id.strip_prefix(super::list::CATALOG))
        .unwrap_or(id)
}

impl Row<'_> {
    pub fn tweak_id(&self) -> &str {
        own_id(&self.id)
    }

    /// A row of the one list's account groups, below its Favorites and Recent.
    pub fn is_catalog_row(&self) -> bool {
        self.id.starts_with(super::list::CATALOG)
    }

    pub fn is_offer_row(&self) -> bool {
        self.id.starts_with("offer:")
    }
}

pub enum Entry<'a> {
    Row {
        row: Row<'a>,
        number: Option<usize>,
        host: Option<String>,
    },
    Heading {
        label: String,
        count: Option<usize>,
    },
    Moved,
    Found {
        speed: String,
        count: usize,
    },
    Offered {
        free: bool,
        count: usize,
    },
}

#[derive(Clone)]
pub struct ValidPreset<'a> {
    pub preset: Preset,
    pub model: &'a Model,
    pub index: usize,
}

pub struct OfferEntry<'a> {
    pub model: &'a Model,
    pub speed: Option<String>,
    pub offer: Offer,
}

/// Integration ID for a model's provider.
pub fn integration_of<'a>(pk: &'a Pickers, m: &Model) -> Option<&'a str> {
    pk.catalog
        .provider_integrations
        .get(m.provider())
        .map(String::as_str)
}

/// Account key (`"go"`, `"console"`, `"free"`, or provider id) for a catalog model.
pub fn model_account(pk: &Pickers, m: &Model) -> String {
    account_of(m.provider(), integration_of(pk, m), m.free())
}

/// Account heading label for a catalog model.
pub fn model_account_name(pk: &Pickers, m: &Model) -> String {
    account_name(m.provider(), &m.group, integration_of(pk, m), m.free())
}

/// Visible non-speed catalog models.
pub fn listed_models(pk: &Pickers) -> Vec<&Model> {
    pk.catalog
        .models
        .iter()
        .filter(|m| !m.is_speed() && pk.visible(m))
        .collect()
}

/// Whether any visible model offers non-standard speeds.
pub fn catalog_offers_speeds(pk: &Pickers) -> bool {
    listed_models(pk)
        .iter()
        .any(|m| !pk.speeds_for(&m.key).is_empty())
}

#[inline(never)]
fn current_model_inner<'a>(pk: &'a Pickers, sel: &ModelRef) -> Option<&'a Model> {
    let std_key = pk.standard_key(&sel.key());
    pk.catalog.models.find_key(&std_key)
}

/// Standard catalog model for the current selection.
pub fn current_model<S: PickerHost>(s: &S) -> Option<&Model> {
    current_model_inner(s.pickers(), &s.picker_selection().model)
}

#[inline(never)]
pub(super) fn preset_for(pk: &Pickers, sel: &ModelRef) -> Option<Preset> {
    let std_key = pk.standard_key(&sel.key());
    let model = pk.catalog.models.find_key(&std_key)?;
    let variant = crate::pickers::normalized_variant(&sel.variant);
    Some(Preset {
        provider_id: model.provider().to_owned(),
        model_id: model.id().to_owned(),
        variant: (!variant.is_empty()).then(|| variant.to_owned()),
        speed: pk.speed_of(&sel.key()).map(str::to_owned),
    })
}

/// Current selection as a `Preset`.
pub fn current_preset<S: PickerHost>(s: &S) -> Option<Preset> {
    preset_for(s.pickers(), &s.picker_selection().model)
}

/// Resolves a preset whose `model_id` names a speed variant into `(standard_model, speed)`.
fn resolve_preset(pk: &Pickers, preset: &Preset) -> Preset {
    let key = preset.key();
    if pk
        .catalog
        .models
        .find_key(&key)
        .is_some_and(|m| !m.is_speed())
    {
        return preset.clone();
    }
    let std_key = pk.standard_key(&key);
    let Some(speed) = pk.speed_of(&key) else {
        return preset.clone();
    };
    let Some((prov, model_id)) = std_key.split_once(':') else {
        return preset.clone();
    };
    Preset {
        provider_id: prov.to_owned(),
        model_id: model_id.to_owned(),
        variant: preset.variant.clone(),
        speed: Some(speed.to_owned()),
    }
}

pub(super) fn is_favorite_model(pk: &Pickers, preset: &Preset) -> bool {
    let target = preset.key();
    pk.prefs
        .favorites
        .iter()
        .any(|k| pk.standard_key(k) == target)
}

#[inline(never)]
fn presets_list_inner(pk: &Pickers, agent: &str) -> Vec<Preset> {
    let mut saved: Vec<Preset> = pk
        .presets_store
        .saved()
        .unwrap_or(&[])
        .iter()
        .map(|p| resolve_preset(pk, p))
        .filter(|p| is_favorite_model(pk, p))
        .collect();
    let mut seen_favs: HashSet<String> = HashSet::new();
    for raw_key in &pk.prefs.favorites {
        let std_key = pk.standard_key(raw_key);
        if !seen_favs.insert(std_key.clone()) {
            continue;
        }
        let Some((prov, id)) = std_key.split_once(':') else {
            continue;
        };
        if saved
            .iter()
            .any(|p| p.provider_id == prov && p.model_id == id)
        {
            continue;
        }
        let eff = pk.inherited_effort(agent, &std_key);
        let variant = (!eff.is_empty()).then_some(eff);
        let speed = pk.favorite_speed(&std_key);
        saved.push(Preset {
            provider_id: prov.to_owned(),
            model_id: id.to_owned(),
            variant,
            speed,
        });
    }
    saved
}

/// All saved favorites with their effort & speed, merging in models starred elsewhere in the app.
pub fn presets_list<S: PickerHost>(s: &S) -> Vec<Preset> {
    let agent = s.picker_selection().agent;
    presets_list_inner(s.pickers(), &agent)
}

#[inline(never)]
fn valid_presets_inner<'a>(
    pk: &'a Pickers,
    agent: &str,
    single_list: bool,
) -> Vec<ValidPreset<'a>> {
    let entries: Vec<ValidPreset<'_>> = presets_list_inner(pk, agent)
        .into_iter()
        .enumerate()
        .filter_map(|(index, mut preset)| {
            let model = pk
                .catalog
                .models
                .find_key(&preset.key())
                .filter(|m| !m.is_speed() && pk.prefs.visibility(&m.key) != Some(false))?;
            preset.variant = model.resolve_effort(preset.variant.as_deref()).map(str::to_owned);
            Some(ValidPreset {
                preset,
                model,
                index,
            })
        })
        .collect();
    // The one list shows favorites in the order they were saved, with no account headings.
    if single_list {
        return entries;
    }
    let mut accounts: Vec<String> = Vec::new();
    for e in &entries {
        let acc = model_account(pk, e.model);
        if !accounts.contains(&acc) {
            accounts.push(acc);
        }
    }
    let mut out = Vec::with_capacity(entries.len());
    for acc in accounts {
        for e in &entries {
            if model_account(pk, e.model) == acc {
                out.push(e.clone());
            }
        }
    }
    out
}

/// Presets whose model is in the catalog, grouped by `account_of` in first-appearance order.
pub fn valid_presets<S: PickerHost>(s: &S) -> Vec<ValidPreset<'_>> {
    let agent = s.picker_selection().agent;
    valid_presets_inner(s.pickers(), &agent, s.picker_presets_single_list())
}

/// Offer for a model at `speed` (speed promotion while at a speed, else model's own offer).
pub fn row_offer(pk: &Pickers, model: &Model, speed: Option<&str>) -> Option<Offer> {
    if let Some(sp) = speed {
        let offered = pk.speeds_for(&model.key);
        if let Some(promo) = offered
            .iter()
            .find(|s| s.id == sp)
            .and_then(|s| s.promotion.as_ref())
            && promo.factor < 1.0
        {
            return Some(Offer {
                free: promo.factor == 0.0,
                off: 1.0 - promo.factor,
                until: Some(promo.until.clone()),
            });
        }
        return None;
    }
    offer_of(model.free(), pk.catalog.models.promotion(&model.key))
}

pub(super) fn by_provider<'a>(
    pk: &Pickers,
    valid: &[ValidPreset<'a>],
    mut items: Vec<&'a Model>,
) -> Vec<&'a Model> {
    let mut order: Vec<String> = Vec::new();
    for v in valid {
        let acc = model_account(pk, v.model);
        if !order.contains(&acc) {
            order.push(acc);
        }
    }
    let rank = |m: &Model| {
        let acc = model_account(pk, m);
        order.iter().position(|a| a == &acc).unwrap_or(order.len())
    };
    let place = |m: &Model| {
        valid
            .iter()
            .position(|v| v.model.key == m.key)
            .unwrap_or(valid.len())
    };
    items.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| place(a).cmp(&place(b)))
            .then_with(|| {
                crate::pickers::host::provider_rank(a).cmp(&crate::pickers::host::provider_rank(b))
            })
            .then_with(|| rune::text::compare_names(&a.name, &b.name))
    });
    items
}

fn offers_list<'a>(pk: &'a Pickers, valid: &[ValidPreset<'a>]) -> Vec<OfferEntry<'a>> {
    let mut out: Vec<OfferEntry<'a>> = by_provider(pk, valid, listed_models(pk))
        .into_iter()
        .filter_map(|model| {
            if let Some(own) = offer_of(model.free(), pk.catalog.models.promotion(&model.key)) {
                return Some(OfferEntry {
                    model,
                    speed: None,
                    offer: own,
                });
            }
            let speeds = pk.speeds_for(&model.key);
            let sp = speeds
                .iter()
                .find(|s| s.promotion.as_ref().is_some_and(|p| p.factor < 1.0))?;
            let offer = row_offer(pk, model, Some(&sp.id))?;
            Some(OfferEntry {
                model,
                speed: Some(sp.id.clone()),
                offer,
            })
        })
        .collect();
    out.sort_by_key(|e| e.offer.until.is_none());
    out
}

fn preset_number(valid: &[ValidPreset<'_>], row: &Row<'_>) -> Option<usize> {
    let RowKind::Preset(idx) = row.kind else {
        return None;
    };
    let place = valid.iter().position(|e| e.index == idx)?;
    (place < PRESET_SLOTS).then_some(place + 1)
}

pub(super) fn group_rows<'a>(
    pk: &Pickers,
    valid: &[ValidPreset<'a>],
    rows: Vec<Row<'a>>,
    counts: bool,
) -> Vec<Entry<'a>> {
    let mut accounts: Vec<String> = Vec::new();
    for r in &rows {
        let acc = model_account(pk, r.model);
        if !accounts.contains(&acc) {
            accounts.push(acc);
        }
    }
    let mut out = Vec::new();
    for acc in accounts {
        let group: Vec<Row<'a>> = rows
            .iter()
            .filter(|r| model_account(pk, r.model) == acc)
            .cloned()
            .collect();
        let providers: HashSet<&str> = group.iter().map(|r| r.model.provider()).collect();
        let mixed = providers.len() > 1;
        if let Some(first) = group.first() {
            out.push(Entry::Heading {
                label: model_account_name(pk, first.model),
                count: counts.then_some(group.len()),
            });
        }
        for row in group {
            let number = preset_number(valid, &row);
            let host = mixed
                .then(|| provider_display_name(&row.model.group, integration_of(pk, row.model)));
            out.push(Entry::Row { row, number, host });
        }
    }
    out
}

/// A search's hits, each with whether Desktop's own search finds it (`matchesModelSearch` in
/// `providers/models/search.ts`: the query inside a name, an id or a provider). Those list alone.
/// A model that only has the query's letters in order (`opencode_search::model_search`, a slip of
/// the fingers) lists when nothing else does: this list keeps its providers' order, so it has no
/// bottom to rank such a model to, and "glm" listed a Gemini among the GLMs.
fn keep_named<T>(hits: Vec<(T, bool)>) -> Vec<T> {
    let any_named = hits.iter().any(|(_, named)| *named);
    hits.into_iter()
        .filter(|(_, named)| *named || !any_named)
        .map(|(hit, _)| hit)
        .collect()
}

pub(super) fn renumber_search(entries: Vec<Entry<'_>>) -> Vec<Entry<'_>> {
    let mut slot = 0usize;
    entries
        .into_iter()
        .map(|entry| match entry {
            Entry::Row { row, host, .. } => {
                slot += 1;
                Entry::Row {
                    row,
                    number: (slot <= PRESET_SLOTS).then_some(slot),
                    host,
                }
            }
            other => other,
        })
        .collect()
}

pub fn effective_view(pk: &Pickers) -> PresetView {
    if !pk.search.text.trim().is_empty() {
        PresetView::All
    } else {
        pk.preset_menu.view
    }
}

/// A model's own row: the changes made to it while the menu is open, else the effort last used
/// with it.
pub(super) fn model_row<'a>(
    pk: &Pickers,
    agent: &str,
    model: &'a Model,
    speed: Option<String>,
) -> Row<'a> {
    let id = format!("model:{}", model.key);
    let preset = pk.preset_menu.tweak.get(&id).cloned().unwrap_or_else(|| {
        let eff = pk.inherited_effort(agent, &model.key);
        Preset {
            provider_id: model.provider().to_owned(),
            model_id: model.id().to_owned(),
            variant: model.resolve_effort(Some(&eff)).map(str::to_owned),
            speed,
        }
    });
    Row {
        kind: RowKind::Model,
        id,
        preset,
        model,
    }
}

/// A model's row in a list of models: its preset when it has one (at the speed asked for), else
/// the model.
pub(super) fn catalog_row<'a>(
    pk: &Pickers,
    agent: &str,
    valid: &[ValidPreset<'a>],
    model: &'a Model,
    speed: Option<String>,
) -> Row<'a> {
    let id = format!("model:{}", model.key);
    if !pk.preset_menu.tweak.contains_key(&id)
        && let Some(entry) = valid
            .iter()
            .find(|v| v.model.key == model.key && (speed.is_none() || v.preset.speed == speed))
    {
        return Row {
            kind: RowKind::Preset(entry.index),
            id: format!("preset:{}", entry.index),
            preset: entry.preset.clone(),
            model: entry.model,
        };
    }
    model_row(pk, agent, model, speed)
}

#[inline(never)]
fn entries_inner<'a>(
    pk: &'a Pickers,
    agent: &str,
    sel: &ModelRef,
    valid: Vec<ValidPreset<'a>>,
) -> Vec<Entry<'a>> {
    let query = pk.search.text.trim();
    let model_row = |model: &'a Model, speed: Option<String>| model_row(pk, agent, model, speed);
    let catalog_row =
        |model: &'a Model, speed: Option<String>| catalog_row(pk, agent, &valid, model, speed);

    if !query.is_empty() {
        let (asked_offer, offer_text) = offer_query(query);
        if let Some(filter) = asked_offer {
            let offers = offers_list(pk, &valid);
            let hits: Vec<Row<'_>> = keep_named(
                offers
                    .into_iter()
                    .filter(|e| match filter {
                        OfferFilter::Free => e.offer.free,
                        OfferFilter::Discount => e.offer.until.is_some(),
                        OfferFilter::Any => true,
                    })
                    .filter_map(|e| {
                        let named = offer_text.is_empty()
                            || search::named(search::score(
                                &offer_text,
                                &[e.model.name.as_ref(), e.model.id(), e.model.group.as_ref()],
                            )?);
                        Some((catalog_row(e.model, e.speed), named))
                    })
                    .collect(),
            );
            let count = hits.len();
            let ordered_models = by_provider(pk, &valid, hits.iter().map(|r| r.model).collect());
            let mut sorted_hits = Vec::with_capacity(hits.len());
            for m in ordered_models {
                for r in &hits {
                    if r.model.key == m.key && !sorted_hits.iter().any(|x: &Row<'_>| x.id == r.id) {
                        sorted_hits.push(r.clone());
                    }
                }
            }
            let mut out = vec![Entry::Offered {
                free: filter == OfferFilter::Free,
                count,
            }];
            out.extend(renumber_search(group_rows(pk, &valid, sorted_hits, true)));
            return out;
        }

        let (asked_speeds, speed_text) = speed_query(query);
        let raw_hits: Vec<(Row<'_>, bool)> = by_provider(pk, &valid, listed_models(pk))
            .into_iter()
            .filter_map(|model| {
                let fields = [model.name.as_ref(), model.id(), model.group.as_ref()];
                let whole = search::score(query, &fields).map(search::named);
                if whole == Some(true) {
                    return Some((catalog_row(model, None), true));
                }
                // The model at the speed asked for, when the rest of the query finds it.
                let at_speed = asked_speeds
                    .and_then(|ids| speed_for(ids, &pk.speeds_for(&model.key)))
                    .and_then(|sp| {
                        let named = speed_text.is_empty()
                            || search::named(search::score(&speed_text, &fields)?);
                        Some((catalog_row(model, Some(sp)), named))
                    });
                match at_speed {
                    Some((row, true)) => Some((row, true)),
                    other => other.or_else(|| whole.map(|_| (catalog_row(model, None), false))),
                }
            })
            .collect();
        let has_named_visible = raw_hits.iter().any(|(_, named)| *named);
        let hidden: Vec<&Model> = pk
            .catalog
            .models
            .iter()
            .filter(|m| pk.discoverable_in_search(m))
            .collect();
        let hidden_hits: Vec<Row<'_>> = if hidden.is_empty() {
            Vec::new()
        } else {
            by_provider(pk, &valid, hidden)
                .into_iter()
                .filter(|model| {
                    if has_named_visible {
                        search::score(query, &[model.name.as_ref(), model.id()])
                            .is_some_and(search::named)
                    } else {
                        search::score(
                            query,
                            &[model.name.as_ref(), model.id(), model.group.as_ref()],
                        )
                        .is_some_and(search::named)
                    }
                })
                .map(|model| catalog_row(model, None))
                .collect()
        };
        let hits: Vec<Row<'_>> = if has_named_visible {
            let mut out = keep_named(raw_hits);
            out.extend(hidden_hits);
            out
        } else if !hidden_hits.is_empty() {
            hidden_hits
        } else {
            keep_named(raw_hits)
        };
        let speed_count = hits.iter().filter(|r| r.preset.speed.is_some()).count();
        let rows = renumber_search(group_rows(pk, &valid, hits, true));
        if let Some(ids) = asked_speeds {
            let mut out = vec![Entry::Found {
                speed: ids[0].to_owned(),
                count: speed_count,
            }];
            out.extend(rows);
            return out;
        }
        return rows;
    }

    if pk.preset_menu.view == PresetView::All {
        let mut out = Vec::new();
        if catalog_offers_speeds(pk) && !pk.presets_store.speeds_noted() {
            out.push(Entry::Moved);
        }
        let offers = offers_list(pk, &valid);
        if !offers.is_empty() {
            out.push(Entry::Heading {
                label: opencode_i18n::t!("model.presets.offers").to_owned(),
                count: Some(offers.len()),
            });
            for entry in offers.into_iter().take(OFFER_ROWS) {
                let mut row = catalog_row(entry.model, entry.speed);
                let number = preset_number(&valid, &row);
                row.id = format!("offer:{}", row.id);
                out.push(Entry::Row {
                    row,
                    number,
                    host: Some(model_account_name(pk, entry.model)),
                });
            }
        }
        let all_rows: Vec<Row<'_>> = by_provider(pk, &valid, listed_models(pk))
            .into_iter()
            .map(|m| catalog_row(m, None))
            .collect();
        out.extend(group_rows(pk, &valid, all_rows, true));
        return out;
    }

    let mut rows: Vec<Row<'_>> = valid
        .iter()
        .map(|entry| Row {
            kind: RowKind::Preset(entry.index),
            id: format!("preset:{}", entry.index),
            preset: entry.preset.clone(),
            model: entry.model,
        })
        .collect();
    if let (Some(now), Some(item)) = (preset_for(pk, sel), current_model_inner(pk, sel))
        && !rows
            .iter()
            .any(|r| same_preset(Some(&r.preset), Some(&now)))
    {
        let mut row = model_row(item, now.speed.clone());
        if !pk.preset_menu.tweak.contains_key(&row.id) {
            row.preset = now;
        }
        rows.push(row);
    }
    let accounts: HashSet<String> = rows.iter().map(|r| model_account(pk, r.model)).collect();
    let grouped = group_rows(pk, &valid, rows, false);
    if accounts.len() > 1 {
        grouped
    } else {
        grouped
            .into_iter()
            .filter(|e| !matches!(e, Entry::Heading { .. }))
            .collect()
    }
}

/// Complete ordered list of entries (notes, headings, rows) shown in the preset menu.
pub fn entries<'a, S: PickerHost>(s: &'a S) -> Vec<Entry<'a>> {
    let pk = s.pickers();
    let sel = s.picker_selection();
    let single_list = s.picker_presets_single_list();
    let valid = valid_presets_inner(pk, &sel.agent, single_list);
    if pk.search.text.trim().is_empty() && single_list {
        return super::list::entries(s, &valid);
    }
    entries_inner(pk, &sel.agent, &sel.model, valid)
}

#[inline(never)]
fn rows_from_entries<'a>(entries: Vec<Entry<'a>>) -> Vec<Row<'a>> {
    entries
        .into_iter()
        .filter_map(|e| match e {
            Entry::Row { row, .. } => Some(row),
            _ => None,
        })
        .collect()
}

pub fn rows<S: PickerHost>(s: &S) -> Vec<Row<'_>> {
    rows_from_entries(entries(s))
}

#[inline(never)]
fn active_row_from<'a>(list: Vec<Row<'a>>, wanted: &str) -> Option<Row<'a>> {
    list.iter()
        .find(|r| r.id == wanted)
        .cloned()
        .or_else(|| list.into_iter().next())
}

pub fn active_row<S: PickerHost>(s: &S) -> Option<Row<'_>> {
    active_row_from(rows(s), &s.pickers().preset_menu.active)
}
