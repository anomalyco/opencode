//! Favorites, Recent, then every model by account. Keep them together so the full catalog
//! is reachable without switching views (`packages/app/src/providers/models/preset-menu.tsx`).

use std::collections::HashSet;

use super::actions::ops;
use super::state::{
    Entry, Heading, Row, RowKind, ValidPreset, by_provider, catalog_row_with_prefix, group_rows, listed_models,
    model_row,
};
use super::{Preset, same_preset};
use crate::fold::{self, Fold};
use crate::{PickerHost, Pickers};

/// What starts the id of a row in the account groups. A favorite or a recent model has a row
/// there too, in its place among its account's models, so starring one moves nothing below.
pub const CATALOG: &str = "all:";

/// Recent rows: few enough that the first account's models show under them without scrolling.
const RECENT_ROWS: usize = 3;

#[inline(never)]
fn recent_at_open_ops(s: &dyn ops::PresetOps) -> Vec<String> {
    let pk = s.pickers();
    let favorites = ops::valid_presets(s);
    let now = ops::current_preset(s);
    let starred: HashSet<&str> = favorites.iter().map(|f| f.model.key.as_ref()).collect();
    let mut out: Vec<String> = Vec::with_capacity(RECENT_ROWS);
    if let Some(now) = &now
        && !favorites.iter().any(|f| same_preset(Some(&f.preset), Some(now)))
    {
        out.push(now.key());
    }
    for key in &pk.prefs.recent {
        if out.len() >= RECENT_ROWS {
            break;
        }
        let key = pk.standard_key(key);
        let listed = pk.catalog.models.find_key(&key).is_some_and(|m| !m.is_speed() && pk.visible(m));
        if listed && !starred.contains(key.as_str()) && !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

/// The models Recent lists, as the menu opens: the model in use when no favorite is it, then the
/// models used last that are not starred.
#[inline]
pub fn recent_at_open<S: PickerHost>(s: &S) -> Vec<String> {
    recent_at_open_ops(s)
}

/// The list with nothing typed: Favorites, Recent, then every model by account.
pub(super) fn entries<'a>(
    pk: &'a Pickers,
    agent: &str,
    now: Option<Preset>,
    valid: &[ValidPreset<'a>],
) -> Vec<Entry<'a>> {
    let favorites: Vec<Row<'a>> = valid
        .iter()
        .map(|entry| Row {
            kind: RowKind::Preset(entry.index),
            id: format!("preset:{}", entry.index),
            preset: entry.preset.clone(),
            model: entry.model,
        })
        .collect();
    let in_favorites = now.as_ref().is_some_and(|now| favorites.iter().any(|f| same_preset(Some(&f.preset), Some(now))));

    let mut recent: Vec<Row<'a>> = Vec::new();
    for key in &pk.preset_menu.recent {
        let Some(model) = pk.catalog.models.find_key(key).filter(|m| !m.is_speed()) else { continue };
        let in_use = now.as_ref().is_some_and(|now| now.key() == *key);
        if !in_use && !pk.visible(model) {
            continue;
        }
        // Starred since the menu opened, it has moved up to Favorites. The model in use stays
        // while no favorite is it at this effort and speed, as Desktop keeps a row for it.
        if favorites.iter().any(|f| f.model.key == model.key) && !(in_use && !in_favorites) {
            continue;
        }
        let mut row = model_row(pk, agent, model, pk.prefs.speed(key).map(str::to_owned));
        if in_use
            && !pk.preset_menu.tweak.contains_key(&row.id)
            && let Some(now) = &now
        {
            row.preset = now.clone();
        }
        recent.push(row);
    }

    let mut out = Vec::new();
    if !favorites.is_empty() {
        out.push(Entry::Section {
            heading: Heading::Favorites,
            label: opencode_i18n::t!("model.presets.view.presets").to_owned(),
            fold: Fold::Fixed,
            count: favorites.len(),
            rows: favorites,
        });
    }
    if !recent.is_empty() {
        out.push(Entry::Section {
            heading: Heading::Recent,
            label: opencode_i18n::t!("dialog.model.recent").to_owned(),
            fold: Fold::Fixed,
            count: recent.len(),
            rows: recent,
        });
    }

    // Keep account groups stable when starring a model. Offers appear on their own rows.
    let mut listed = by_provider(pk, &[], listed_models(pk));
    // OpenCode's free models last, as the model dialog lists them (`opencode#66847`): their
    // provider is the Console's own, whose first model by name would else decide which leads.
    listed.sort_by_key(|model| model.free());
    let models: Vec<Row<'a>> = listed
        .into_iter()
        .map(|model| catalog_row_with_prefix(pk, agent, valid, model, None, CATALOG))
        .collect();
    let mut accounts = group_rows(pk, models);
    for entry in &mut accounts {
        if let Entry::Section { heading: Heading::Account(id), fold, rows, .. } = entry {
            *fold = fold::of(pk, id);
            // The keys, the numbers and the highlight only know listed rows.
            if *fold == Fold::Shut {
                rows.clear();
            }
        }
    }
    out.extend(accounts);

    out
}
