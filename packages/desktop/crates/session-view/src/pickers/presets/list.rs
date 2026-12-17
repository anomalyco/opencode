//! The preset menu as one list (Settings › Experimental › Model favorites in one list, Rune's own
//! and not Desktop's): Favorites, then Recent, then every model by who it is paid to, with no
//! Favorites and All views to switch between. Desktop's menu (`preset-menu.tsx`, `opencode#69456`)
//! opens on a Favorites view that holds one or two rows for most people and whose heading stops
//! being true once anything else is shown under it. Here each heading says what is under it, and
//! nothing is a view away. A search lists what it finds as Desktop's does (`super::state`).

use std::collections::HashSet;

use super::state::{
    Entry, Row, RowKind, ValidPreset, by_provider, catalog_offers_speeds, catalog_row, current_preset,
    group_rows, integration_of, listed_models, model_account, model_account_name, model_row,
    renumber_search,
};
use super::{provider_display_name, same_preset};
use crate::pickers::PickerHost;

/// What starts the id of a row in the account groups. A favorite or a recent model has a row
/// there too, in its place among its account's models, so starring one moves nothing below.
pub const CATALOG: &str = "all:";

/// Recent rows: few enough that the first account's models show under them without scrolling.
const RECENT_ROWS: usize = 3;

/// The models Recent lists, as the menu opens: the model in use when no favorite is it, then the
/// models used last that are not starred.
pub fn recent_at_open<S: PickerHost>(s: &S) -> Vec<String> {
    let pk = s.pickers();
    let favorites = super::state::valid_presets(s);
    let now = current_preset(s);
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

/// The list with nothing typed: Favorites, Recent, then every model by account.
pub(super) fn entries<'a, S: PickerHost>(s: &'a S, valid: &[ValidPreset<'a>]) -> Vec<Entry<'a>> {
    let pk = s.pickers();
    let agent = s.picker_selection().agent;
    let now = current_preset(s);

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
        // Starred since the menu opened, it has moved up to Favorites. The model in use stays
        // while no favorite is it at this effort and speed, as Desktop keeps a row for it.
        if favorites.iter().any(|f| f.model.key == model.key) && !(in_use && !in_favorites) {
            continue;
        }
        let mut row = model_row(pk, &agent, model, pk.prefs.speed(key).map(str::to_owned));
        if in_use
            && !pk.preset_menu.tweak.contains_key(&row.id)
            && let Some(now) = &now
        {
            row.preset = now.clone();
        }
        recent.push(row);
    }

    // Favorites and Recent carry no account headings, so two rows there that share a model's name
    // say what tells them apart: who is paid, or who serves it when that is the same.
    let top: Vec<&Row<'a>> = favorites.iter().chain(&recent).collect();
    let apart = |row: &Row<'a>| -> Option<String> {
        let twin = top.iter().find(|other| other.id != row.id && other.model.name == row.model.name)?;
        Some(if model_account(pk, twin.model) != model_account(pk, row.model) {
            model_account_name(pk, row.model)
        } else {
            provider_display_name(&row.model.group, integration_of(pk, row.model))
        })
    };
    let hosts: Vec<Option<String>> = top.iter().map(|row| apart(row)).collect();
    let (favorite_hosts, recent_hosts) = hosts.split_at(favorites.len());

    let mut out: Vec<Entry<'a>> = Vec::new();
    let mut section = |label: &str, rows: Vec<Row<'a>>, hosts: &[Option<String>]| {
        if rows.is_empty() {
            return;
        }
        out.push(Entry::Heading { label: label.to_owned(), count: None });
        for (row, host) in rows.into_iter().zip(hosts) {
            out.push(Entry::Row { row, number: None, host: host.clone() });
        }
    };
    section(opencode_i18n::t!("model.presets.view.presets"), favorites, favorite_hosts);
    section(opencode_i18n::t!("dialog.model.recent"), recent, recent_hosts);

    if catalog_offers_speeds(pk) && !pk.presets_store.speeds_noted() {
        out.push(Entry::Moved);
    }
    // Every model in its account's own order (no favorite leads its group, as one does in
    // Desktop's All view), so the groups stay as they are when a model is starred. An offer shows
    // as the tag on its row: an "On offer" group here would stand between a person's own models
    // and the rest.
    let mut listed = by_provider(pk, &[], listed_models(pk));
    // OpenCode's free models last, as the model dialog lists them (`opencode#66847`): their
    // provider is the Console's own, whose first model by name would else decide which leads.
    listed.sort_by_key(|model| model.free());
    let models: Vec<Row<'a>> = listed
        .into_iter()
        .map(|model| {
            let mut row = catalog_row(pk, &agent, valid, model, None);
            row.id = format!("{CATALOG}{}", row.id);
            row
        })
        .collect();
    out.extend(group_rows(pk, valid, models, true));

    // ⌘1 to ⌘9 are the first nine rows, whatever they are, as in a search.
    renumber_search(out)
}