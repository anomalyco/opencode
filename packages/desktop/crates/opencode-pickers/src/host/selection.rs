//! Apply picker choices and persist the session or draft selection.

use super::{PickerHost, ops};
use crate::{Choice, Effort, Kind, Selection, same_model};

#[inline]
pub(super) fn apply(host: &mut impl PickerHost, kind: Kind, key: &str) -> bool {
    apply_ops(host, kind, key)
}

#[inline(never)]
fn apply_ops(host: &mut dyn ops::HostOps, kind: Kind, key: &str) -> bool {
    let mut selected = host.picker_selection();
    let embedded = host.pickers().target.is_some();
    let session = host.picker_scope();
    let draft = host.picker_draft();
    let uses_presets = host.picker_uses_presets();
    // An open session's selection owns the effort it shows, whatever is saved or
    // configured later (`selection.tsx` `set`); a draft's goes on inheriting until one is
    // chosen (`composer/selection.ts` `set`).
    if !draft { selected.effort = Effort::Chosen; }
    // What an agent that names no model runs with (`composer/selection.ts` `key`).
    let fallback = (kind == Kind::Agent).then(|| host.picker_fallback_model()).flatten();
    let pk = host.pickers_mut();
    match kind {
        Kind::Model => {
            let resolved_key = pk.remembered_speed_key(key);
            let Some(m) = pk.catalog.models.find_key(&resolved_key) else { return false };
            let std_key = pk.standard_key(&resolved_key);
            let prev_std = pk.standard_key(&selected.model.key());
            let same = prev_std == std_key;
            let carried = crate::normalized_variant(&selected.model.variant).to_owned();
            // Copies only the two fields it needs into the selection's own buffers, not the
            // whole catalog `Model` (name, variants, key).
            m.id().clone_into(&mut selected.model.id);
            m.provider().clone_into(&mut selected.model.provider);
            let staged = pk.staged.get(key).cloned();
            let saved = pk.inherited_effort(&selected.agent, &m.key);
            enum ModelEffort {
                Set(String),
                Inherited,
                Keep,
            }
            let plan = match staged {
                Some(staged) => ModelEffort::Set(m.clamp_effort(Some(&staged), !uses_presets).to_owned()),
                None if same => ModelEffort::Keep,
                None if !saved.is_empty() => ModelEffort::Inherited,
                None if m.default_variant().is_none() && !carried.is_empty() && m.supports_effort(&carried) => {
                    ModelEffort::Set(carried)
                }
                None => ModelEffort::Inherited,
            };
            if !embedded { pk.prefs.picked(&std_key); }
            match plan {
                ModelEffort::Set(variant) => {
                    if !embedded { pk.prefs.set_variant(&std_key, &variant); }
                    selected.model.variant = variant;
                    selected.effort = Effort::Chosen;
                }
                ModelEffort::Inherited => selected.effort = Effort::Inherited,
                ModelEffort::Keep => {}
            }
        }
        Kind::Agent => {
            // Picking the agent already shown changes nothing (`selection-machine.ts`
            // `editSelection`).
            if selected.agent == key { return true; }
            // In an open session the agent it leaves keeps the model and effort it showed,
            // for when it is picked again (`selection-machine.ts` `editSelection`). A draft
            // keeps only a model that was picked for the agent, which the pick remembered
            // (`composer/selection.ts`: the agent's `prompt.model`, none when nothing was).
            if !draft {
                let left = Choice { model: selected.model.clone(), effort: Effort::Chosen };
                pk.choices.entry(session.clone()).or_default().insert(selected.agent.clone(), left);
            }
            match pk.choices.get(&session).and_then(|c| c.get(key)).cloned() {
                // The model the agent last had here comes back as it was. One a draft
                // remembered has no effort of its own, also in the session the draft
                // started (`composer/selection.ts` `remembered`).
                Some(c) => {
                    selected.model = c.model;
                    selected.effort = if draft { Effort::Inherited } else { c.effort };
                }
                // An agent new here runs with its own model, else with the one a session
                // nobody chose a model for starts with: the config's, a recent one or the
                // first (`composer/selection.ts` `key`, `selection.tsx` `key`). The model
                // on screen was the other agent's, so it does not stay. No effort is chosen.
                None => {
                    let pk_ref: &crate::Pickers = pk;
                    if let Some(m) = pk_ref
                        .catalog
                        .agent_models
                        .get(key)
                        .filter(|m| !pk_ref.models_loaded() || pk_ref.is_model_available(m))
                        .cloned()
                        .map(|m| pk_ref.with_remembered_speed(m))
                        .or(fallback)
                    {
                        selected.model = m;
                        selected.effort = Effort::Inherited;
                    }
                }
            }
            selected.agent = key.into();
        }
        Kind::Effort => {
            selected.model.variant = if key == "default" { String::new() } else { key.into() };
            selected.effort = Effort::Chosen;
            let std_key = pk.standard_key(&selected.model.key());
            if !embedded { pk.prefs.set_variant(&std_key, &selected.model.variant); }
        }
        Kind::Speed => {
            let sp = (key != "standard").then_some(key);
            let Some(target) = pk.speed_model_key(&selected.model.key(), sp) else { return false };
            let Some(m) = pk.catalog.models.find_key(&target) else { return false };
            m.id().clone_into(&mut selected.model.id);
            m.provider().clone_into(&mut selected.model.provider);
            let std_key = pk.standard_key(&target);
            if !embedded { pk.prefs.set_speed(&std_key, sp); }
        }
        Kind::Project => return false,
    }
    host.commit_selection(selected, kind);
    true
}

#[inline]
pub(super) fn commit(host: &mut impl PickerHost, selected: Selection, kind: Kind) {
    commit_ops(host, selected, kind);
}

#[inline(never)]
fn commit_ops(host: &mut dyn ops::HostOps, mut selected: Selection, kind: Kind) {
    let session = host.picker_scope();
    let draft = host.picker_draft();
    let uses_presets = host.picker_uses_presets();
    let pk = host.pickers_mut();
    if selected.effort == Effort::Inherited {
        selected.model.variant = pk.inherited_effort(&selected.agent, &selected.model.key());
        if !draft { selected.effort = Effort::Chosen; }
    }
    if let Some(m) = pk.catalog.models.find_key(&selected.model.key()) {
        let clamped = m.clamp_effort(Some(&selected.model.variant), !uses_presets);
        if selected.model.variant != clamped {
            clamped.clone_into(&mut selected.model.variant);
        }
        debug_assert!(
            selected.model.variant.is_empty() || m.supports_effort(&selected.model.variant),
            "committed invalid effort {:?} for model {}",
            selected.model.variant,
            m.key,
        );
    }
    if let Some(target) = pk.target.as_mut() {
        target.selection.clone_from(&selected);
        let scope = target.scope.clone();
        host.picker_commit_embedded(&scope, selected.model);
        return;
    }
    if draft && kind != Kind::Agent { pk.remember_draft_pick(&session, &selected); }
    let running = host.picker_running();
    let pk = host.pickers_mut();
    let matches_server = !draft
        && running.as_ref().is_some_and(|cur| {
            !cur.agent.is_empty()
                && cur.agent == selected.agent
                && !cur.model.id.is_empty()
                && same_model(&cur.model, &selected.model)
        })
        && !pk.last_switched.get(&session).is_some_and(|last| !same_model(last, &selected.model));
    if matches_server { pk.selections.remove(&session); } else { pk.selections.insert(session.clone(), selected); }
    host.picker_changed(&session);
}
