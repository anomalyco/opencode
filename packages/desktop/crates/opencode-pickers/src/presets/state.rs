//! State, list derivation, and row actions for the model preset menu
//! (`packages/app/src/providers/models/preset-menu.tsx`, `opencode#69456`).

use std::collections::hash_map::Entry as MapEntry;

use opencode_kit::model::{Model, ModelRef};
use rustc_hash::{FxHashMap, FxHashSet};

use super::actions::ops;
use super::free::{free_row, is_free_model};
use super::{
    Offer, OfferFilter, PRESET_SLOTS, Preset, account_name, account_of_str, offer_of, offer_query,
    provider_display_name, speed_for, speed_query,
};
use crate::{PickerHost, Pickers, search};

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
    pub(super) drag: super::reorder::State,
    pub active: String,
    pub tweak: FxHashMap<String, Preset>,
    pub(super) speed_menu: SpeedMenu,
    /// The one list's Recent models (`super::list`), as they stood when the menu opened: a click
    /// applies a row with the menu open, and the rows must not move under the pointer.
    pub recent: Vec<String>,
}

impl PresetMenuState {
    pub fn reset(&mut self) {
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

/// The account copy and the original favorite or recent row share effort and speed edits.
pub fn own_id(id: &str) -> &str {
    id.strip_prefix(super::list::CATALOG).unwrap_or(id)
}

impl Row<'_> {
    pub fn tweak_id(&self) -> &str {
        own_id(&self.id)
    }

    /// A row of the one list's account groups, below its Favorites and Recent.
    pub fn is_catalog_row(&self) -> bool {
        self.id.starts_with(super::list::CATALOG)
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

pub(super) fn model_account_str<'a>(pk: &Pickers, m: &'a Model) -> &'a str {
    account_of_str(m.provider(), integration_of(pk, m), m.free())
}

/// Account key (`"go"`, `"console"`, `"free"`, or provider id) for a catalog model.
pub fn model_account(pk: &Pickers, m: &Model) -> String {
    model_account_str(pk, m).to_owned()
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

pub(super) fn current_model_inner<'a>(pk: &'a Pickers, sel: &ModelRef) -> Option<&'a Model> {
    let std_key = pk.standard_key(&sel.key());
    pk.catalog.models.find_key(&std_key)
}

/// Standard catalog model for the current selection.
#[inline]
pub fn current_model<S: PickerHost>(s: &S) -> Option<&Model> {
    ops::current_model(s)
}

pub(super) fn current_preset_inner(pk: &Pickers, sel: &ModelRef) -> Option<Preset> {
    let std_key = pk.standard_key(&sel.key());
    let model = pk.catalog.models.find_key(&std_key)?;
    let variant = crate::normalized_variant(&sel.variant);
    Some(Preset {
        provider_id: model.provider().to_owned(),
        model_id: model.id().to_owned(),
        variant: (!variant.is_empty()).then(|| variant.to_owned()),
        speed: pk.speed_of(&sel.key()).map(str::to_owned),
    })
}

/// Current selection as a `Preset`.
#[inline]
pub fn current_preset<S: PickerHost>(s: &S) -> Option<Preset> {
    ops::current_preset(s)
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

pub(super) fn presets_list_inner(pk: &Pickers, agent: &str) -> Vec<Preset> {
    let mut saved: Vec<Preset> = pk
        .presets_store
        .saved()
        .unwrap_or(&[])
        .iter()
        .map(|p| resolve_preset(pk, p))
        .filter(|p| is_favorite_model(pk, p))
        .collect();
    let mut seen_favs: FxHashSet<String> = FxHashSet::default();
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
#[inline]
pub fn presets_list<S: PickerHost>(s: &S) -> Vec<Preset> {
    ops::presets_list(s)
}

pub(super) fn valid_presets_inner<'a>(pk: &'a Pickers, agent: &str) -> Vec<ValidPreset<'a>> {
    presets_list_inner(pk, agent)
        .into_iter()
        .enumerate()
        .filter_map(|(index, mut preset)| {
            // The same favorite can appear under multiple headings. Resolve its local
            // edits by slot before deriving either the row's model or its settings.
            if pk.embedded_scope().is_some()
                && let Some(local) = pk.preset_menu.tweak.get(&format!("preset:{index}"))
            {
                preset.clone_from(local);
            }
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
        .collect()
}

/// Visible favorites in saved order, regardless of provider.
#[inline]
pub fn valid_presets<S: PickerHost>(s: &S) -> Vec<ValidPreset<'_>> {
    ops::valid_presets(s)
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

type ProviderOrder<'a> = (FxHashMap<&'a str, usize>, FxHashMap<&'a str, usize>);

fn provider_order<'a>(pk: &Pickers, valid: &[ValidPreset<'a>]) -> ProviderOrder<'a> {
    let mut account_rank: FxHashMap<&'a str, usize> = FxHashMap::default();
    let mut valid_place: FxHashMap<&'a str, usize> = FxHashMap::default();
    for (idx, v) in valid.iter().enumerate() {
        let next = account_rank.len();
        account_rank
            .entry(model_account_str(pk, v.model))
            .or_insert(next);
        valid_place.entry(v.model.key.as_ref()).or_insert(idx);
    }
    (account_rank, valid_place)
}

fn cmp_models(a: &Model, b: &Model) -> std::cmp::Ordering {
    crate::host::cmp_provider_rank(a, b)
        .then_with(|| rune::text::compare_names(&a.name, &b.name))
}

fn sort_by_provider<'a, T>(
    pk: &Pickers,
    valid: &[ValidPreset<'a>],
    mut items: Vec<T>,
    model_of: impl Fn(&T) -> &'a Model,
) -> Vec<T> {
    if items.len() <= 1 {
        return items;
    }
    if valid.is_empty() {
        items.sort_by(|a, b| cmp_models(model_of(a), model_of(b)));
        return items;
    }
    let (account_rank, valid_place) = provider_order(pk, valid);
    let missing_account = account_rank.len();
    let missing_place = valid.len();
    let mut keyed: Vec<(usize, usize, T)> = items
        .into_iter()
        .map(|item| {
            let m = model_of(&item);
            let rank = account_rank
                .get(model_account_str(pk, m))
                .copied()
                .unwrap_or(missing_account);
            let place = valid_place
                .get(m.key.as_ref())
                .copied()
                .unwrap_or(missing_place);
            (rank, place, item)
        })
        .collect();
    keyed.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| cmp_models(model_of(&a.2), model_of(&b.2)))
    });
    keyed.into_iter().map(|(_, _, item)| item).collect()
}

pub(super) fn by_provider<'a>(
    pk: &Pickers,
    valid: &[ValidPreset<'a>],
    items: Vec<&'a Model>,
) -> Vec<&'a Model> {
    sort_by_provider(pk, valid, items, |m| *m)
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

pub(super) fn group_rows<'a>(pk: &Pickers, rows: Vec<Row<'a>>) -> Vec<Entry<'a>> {
    let total = rows.len();
    let mut index: FxHashMap<&'a str, usize> = FxHashMap::default();
    let mut groups: Vec<(Vec<Row<'a>>, &'a str, bool)> = Vec::new();
    for row in rows {
        let acc = model_account_str(pk, row.model);
        let provider = row.model.provider();
        match index.entry(acc) {
            MapEntry::Occupied(entry) => {
                let (bucket, first_provider, mixed) = &mut groups[*entry.get()];
                if provider != *first_provider {
                    *mixed = true;
                }
                bucket.push(row);
            }
            MapEntry::Vacant(entry) => {
                entry.insert(groups.len());
                groups.push((vec![row], provider, false));
            }
        }
    }
    let mut out = Vec::with_capacity(total + groups.len());
    for (group, _, mixed) in groups {
        if let Some(first) = group.first() {
            out.push(Entry::Heading {
                label: model_account_name(pk, first.model),
            });
        }
        for row in group {
            let host = mixed
                .then(|| provider_display_name(&row.model.group, integration_of(pk, row.model)));
            out.push(Entry::Row { row, number: None, host });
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

pub(super) fn number_rows(entries: Vec<Entry<'_>>) -> Vec<Entry<'_>> {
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

fn format_row_id(prefix: &str, kind: &str, tail: &str) -> String {
    let mut id = String::with_capacity(prefix.len() + kind.len() + tail.len());
    id.push_str(prefix);
    id.push_str(kind);
    id.push_str(tail);
    id
}

fn model_row_with_prefix<'a>(
    pk: &Pickers,
    agent: &str,
    model: &'a Model,
    speed: Option<String>,
    prefix: &str,
) -> Row<'a> {
    let id = format_row_id(prefix, "model:", &model.key);
    let preset = if pk.preset_menu.tweak.is_empty() {
        None
    } else {
        pk.preset_menu.tweak.get(&id[prefix.len()..]).cloned()
    }
    .unwrap_or_else(|| {
        let eff = pk.inherited_effort(agent, &model.key);
        Preset {
            provider_id: model.provider().to_owned(),
            model_id: model.id().to_owned(),
            variant: model.resolve_effort(Some(&eff)).map(str::to_owned),
            speed,
        }
    });
    Row { kind: RowKind::Model, id, preset, model }
}

/// A model's own row: the changes made to it while the menu is open, else the effort last used
/// with it.
pub(super) fn model_row<'a>(
    pk: &Pickers,
    agent: &str,
    model: &'a Model,
    speed: Option<String>,
) -> Row<'a> {
    model_row_with_prefix(pk, agent, model, speed, "")
}

/// A model's row in a list of models: its preset when it has one (at the speed asked for), else
/// the model, with `prefix` prepended to `row.id` (e.g. `super::list::CATALOG`).
pub(super) fn catalog_row_with_prefix<'a>(
    pk: &Pickers,
    agent: &str,
    valid: &[ValidPreset<'a>],
    model: &'a Model,
    speed: Option<String>,
    prefix: &str,
    current: Option<&Preset>,
) -> Row<'a> {
    if let Some(entry) = valid
        .iter()
        .find(|v| v.model.key == model.key && (speed.is_none() || v.preset.speed == speed))
    {
        if !pk.preset_menu.tweak.is_empty() {
            let id = format_row_id(prefix, "model:", &model.key);
            if let Some(tweaked) = pk.preset_menu.tweak.get(&id[prefix.len()..]) {
                return Row { kind: RowKind::Model, id, preset: tweaked.clone(), model };
            }
        }
        return Row {
            kind: RowKind::Preset(entry.index),
            id: format!("{prefix}preset:{}", entry.index),
            preset: entry.preset.clone(),
            model: entry.model,
        };
    }
    // Only the embedded draft remembers its selection; no preference is written.
    if pk.embedded_scope().is_some()
        && let Some(now) = current.filter(|c| c.model_id == model.id() && c.provider_id == model.provider())
    {
        let id = format_row_id(prefix, "model:", &model.key);
        let mut preset = pk.preset_menu.tweak.get(&id[prefix.len()..]).unwrap_or(now).clone();
        if speed.is_some() { preset.speed = speed; }
        return Row { kind: RowKind::Model, id, preset, model };
    }
    model_row_with_prefix(pk, agent, model, speed, prefix)
}

/// A model's row in a list of models: its preset when it has one (at the speed asked for), else
/// the model.
pub(super) fn catalog_row<'a>(
    pk: &Pickers,
    agent: &str,
    valid: &[ValidPreset<'a>],
    model: &'a Model,
    speed: Option<String>,
    current: Option<&Preset>,
) -> Row<'a> {
    catalog_row_with_prefix(pk, agent, valid, model, speed, "", current)
}

pub(super) fn entries_inner<'a>(
    pk: &'a Pickers,
    agent: &str,
    sel: &ModelRef,
    valid: Vec<ValidPreset<'a>>,
) -> Vec<Entry<'a>> {
    let query = pk.search.text.trim();
    let current = current_preset_inner(pk, sel);
    let catalog_row =
        |model: &'a Model, speed: Option<String>| catalog_row(pk, agent, &valid, model, speed, current.as_ref());

    if !query.is_empty() {
        let (asked_offer, offer_text) = offer_query(query);
        if let Some(filter) = asked_offer {
            let match_text = |m: &Model| {
                if offer_text.is_empty() {
                    Some(true)
                } else {
                    let fields = [m.name.as_ref(), m.id(), m.group.as_ref()];
                    search::score(&offer_text, &fields).map(search::named)
                }
            };
            let offer_row = |model: &'a Model, speed: Option<String>| {
                if filter == OfferFilter::Free {
                    free_row(pk, agent, &valid, model, speed, current.as_ref())
                } else {
                    catalog_row(model, speed)
                }
            };
            let offers = offers_list(pk, &valid);
            let mut seen: FxHashSet<&'a str> = FxHashSet::default();
            let mut raw_hits: Vec<(Row<'a>, bool)> = offers
                .into_iter()
                .filter(|e| match filter {
                    OfferFilter::Free => e.offer.free,
                    OfferFilter::Discount => e.offer.until.is_some(),
                    OfferFilter::Any => true,
                })
                .filter_map(|e| {
                    if filter == OfferFilter::Free {
                        seen.insert(e.model.key.as_ref());
                    }
                    match_text(e.model).map(|named| (offer_row(e.model, e.speed), named))
                })
                .collect();
            if filter == OfferFilter::Free {
                for model in pk.catalog.models.iter() {
                    if model.is_speed()
                        || !(pk.visible(model) || pk.discoverable_in_search(model))
                        || !is_free_model(pk, model)
                        || !seen.insert(model.key.as_ref())
                    {
                        continue;
                    }
                    if let Some(named) = match_text(model) {
                        raw_hits.push((offer_row(model, None), named));
                    }
                }
            }
            let hits: Vec<Row<'_>> = keep_named(raw_hits);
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
            out.extend(number_rows(group_rows(pk, sorted_hits)));
            return out;
        }

        let (asked_speeds, speed_text) = speed_query(query);
        let matched: Vec<(&'a Model, Option<String>, bool)> = pk
            .catalog
            .models
            .iter()
            .filter(|m| !m.is_speed() && pk.visible(m))
            .filter_map(|model| {
                let fields = [model.name.as_ref(), model.id(), model.group.as_ref()];
                let whole = search::score(query, &fields).map(search::named);
                if whole == Some(true) {
                    return Some((model, None, true));
                }
                // The model at the speed asked for, when the rest of the query finds it.
                let at_speed = asked_speeds
                    .and_then(|ids| speed_for(ids, &pk.speeds_for(&model.key)))
                    .and_then(|sp| {
                        let named = speed_text.is_empty()
                            || search::named(search::score(&speed_text, &fields)?);
                        Some((model, Some(sp), named))
                    });
                match at_speed {
                    Some((m, sp, true)) => Some((m, sp, true)),
                    other => other.or_else(|| whole.map(|_| (model, None, false))),
                }
            })
            .collect();
        let has_named_visible = matched.iter().any(|(_, _, named)| *named);
        let hidden: Vec<&'a Model> = pk
            .catalog
            .models
            .iter()
            .filter(|m| pk.discoverable_in_search(m))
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
            .collect();
        let hidden_hits: Vec<Row<'a>> = by_provider(pk, &valid, hidden)
            .into_iter()
            .map(|model| catalog_row(model, None))
            .collect();
        let build_rows = |items: Vec<(&'a Model, Option<String>)>| -> Vec<Row<'a>> {
            sort_by_provider(pk, &valid, items, |item| item.0)
                .into_iter()
                .map(|(model, speed)| catalog_row(model, speed))
                .collect()
        };
        let hits: Vec<Row<'a>> = if has_named_visible {
            let mut out = build_rows(
                matched
                    .into_iter()
                    .filter_map(|(model, speed, named)| named.then_some((model, speed)))
                    .collect(),
            );
            out.extend(hidden_hits);
            out
        } else if !hidden_hits.is_empty() {
            hidden_hits
        } else {
            build_rows(
                matched
                    .into_iter()
                    .map(|(model, speed, _)| (model, speed))
                    .collect(),
            )
        };
        let speed_count = hits.iter().filter(|r| r.preset.speed.is_some()).count();
        let rows = number_rows(group_rows(pk, hits));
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

    super::list::entries(pk, agent, current, &valid)
}

/// Complete ordered list of entries (notes, headings, rows) shown in the preset menu.
#[inline]
pub fn entries<'a, S: PickerHost>(s: &'a S) -> Vec<Entry<'a>> {
    ops::entries(s)
}

pub(super) fn rows_from_entries<'a>(entries: Vec<Entry<'a>>) -> Vec<Row<'a>> {
    entries
        .into_iter()
        .filter_map(|e| match e {
            Entry::Row { row, .. } => Some(row),
            _ => None,
        })
        .collect()
}

#[inline]
pub fn rows<S: PickerHost>(s: &S) -> Vec<Row<'_>> {
    ops::rows(s)
}

#[inline(never)]
pub(super) fn active_row_in<'a, 'b>(entries: &'a [Entry<'b>], wanted: &str) -> Option<&'a Row<'b>> {
    let mut first = None;
    for entry in entries {
        if let Entry::Row { row, .. } = entry {
            if row.id == wanted {
                return Some(row);
            }
            if first.is_none() {
                first = Some(row);
            }
        }
    }
    first
}

#[inline]
pub fn active_row<S: PickerHost>(s: &S) -> Option<Row<'_>> {
    ops::active_row(s)
}
