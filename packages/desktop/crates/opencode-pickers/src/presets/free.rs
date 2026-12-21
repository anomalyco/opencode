//! Free-model matching and row construction for the preset menu's `"free"` filter.

use opencode_kit::model::Model;

use super::state::{Row, RowKind, ValidPreset, catalog_row, integration_of, model_row, row_offer};
use super::{Payer, Preset, payer_of};
use crate::Pickers;

/// Whether `text` contains `"free"` as an ASCII case-insensitive standalone word.
fn has_free_word(text: &str) -> bool {
    text.as_bytes()
        .split(|b| !b.is_ascii_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case(b"free"))
}

fn is_free_eligible(pk: &Pickers, model: &Model) -> bool {
    !model.paid()
        && payer_of(model.provider(), integration_of(pk, model), model.free()) != Payer::Plan
}

fn has_zero_cost(pk: &Pickers, model: &Model) -> bool {
    pk.catalog
        .input_costs
        .get(model.key.as_ref())
        .is_some_and(|&c| c == 0.0)
}

/// Non-offer models matched by `"free"`: explicitly zero-priced across all tiers outside
/// flat-rate plans, or non-paid non-plan models whose name or ID contains `"free"` as a word.
pub(super) fn is_free_model(pk: &Pickers, model: &Model) -> bool {
    is_free_eligible(pk, model)
        && (has_zero_cost(pk, model) || has_free_word(&model.name) || has_free_word(model.id()))
}

fn speed_is_free(pk: &Pickers, model: &Model, speed: &str) -> bool {
    row_offer(pk, model, Some(speed)).is_some_and(|o| o.free)
        || pk
            .speed_model_key(&model.key, Some(speed))
            .and_then(|key| pk.catalog.models.find_key(&key))
            .is_some_and(|v| {
                (!v.paid() && v.free()) || (is_free_eligible(pk, v) && has_zero_cost(pk, v))
            })
}

/// Builds a row for a `"free"` match without inheriting a paid speed from a saved favorite or
/// an in-menu tweak; falls back to a favorite at `speed` or a model row at `speed`.
/// `current` supplies the originating editor's settings for `model` among `agent`'s
/// available presets `valid` in picker state `pk`.
pub(super) fn free_row<'a>(
    pk: &Pickers,
    agent: &str,
    valid: &[ValidPreset<'a>],
    model: &'a Model,
    speed: Option<String>,
    current: Option<&Preset>,
) -> Row<'a> {
    let row = catalog_row(pk, agent, valid, model, speed.clone(), current);
    if row.preset.speed == speed
        || row
            .preset
            .speed
            .as_deref()
            .is_some_and(|sp| speed_is_free(pk, model, sp))
    {
        return row;
    }
    if let Some(entry) = valid
        .iter()
        .find(|v| v.model.key == model.key && v.preset.speed == speed)
    {
        return Row {
            kind: RowKind::Preset(entry.index),
            id: format!("preset:{}", entry.index),
            preset: entry.preset.clone(),
            model: entry.model,
        };
    }
    let mut fallback = model_row(pk, agent, model, None);
    fallback.preset.speed = speed;
    fallback
}
