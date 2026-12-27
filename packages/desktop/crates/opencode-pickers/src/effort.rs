//! Which effort ("variant") a model runs with when nobody chose one. Desktop reference:
//! `providers/models/variant.ts` (`resolveModelVariant`, `getConfiguredAgentVariant`),
//! `providers/models/models.tsx` (`getVariant`), and the two places that ask them: a new
//! session's draft (`composer/selection.ts` `variant`) and an open session
//! (`providers/models/selection.tsx` `variant`).

use opencode_kit::model::ModelRef;

use super::Pickers;

/// What a selection says about its model's effort (`variant.ts` `VariantSelection`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Effort {
    /// One was chosen, or the server names it: the model's `variant`, "" for Default.
    #[default]
    Chosen,
    /// None was chosen: the model runs with the effort saved for it, else the one its agent
    /// or the config names. The selection's `variant` is what that came to when it was kept;
    /// [`super::PickerHost::selection`] reads it again.
    Inherited,
}

impl Pickers {
    /// The effort the agent `agent` names for the model `key` (or its standard base model), else
    /// the config's (`variant.ts` `getConfiguredAgentVariant`).
    fn configured_effort(&self, agent: &str, key: &str, standard_key: &str) -> Option<&str> {
        let names = |m: &&ModelRef| !m.variant.is_empty() && (super::model_key_eq(m, key) || super::model_key_eq(m, standard_key));
        let cat = &*self.catalog;
        [cat.agent_models.get(agent), cat.configured.as_ref()].into_iter().flatten().find(names).map(|m| m.variant.as_str())
    }

    /// Borrowed form of [`Self::inherited_effort`] with zero heap allocations.
    pub(crate) fn inherited_effort_ref(&self, agent: &str, key: &str) -> &str {
        let Some(m) = self.catalog.models.find_key(key).filter(|m| !m.variants.is_empty()) else { return "" };
        let base_key = self.standard_key_ref(key);
        let configured = self.configured_effort(agent, key, base_key);
        let saved = self.prefs.variant(base_key).or_else(|| self.prefs.variant(key)).or_else(|| {
            configured
                .is_none()
                .then(|| {
                    self.catalog
                        .models
                        .speed_indices_for_base(base_key)
                        .iter()
                        .filter_map(|&i| self.catalog.models.get(i as usize))
                        .find_map(|sib| self.prefs.variant(&sib.key))
                })
                .flatten()
        });
        saved
            .or(configured)
            .filter(|v| *v != "default" && m.variants.iter().any(|x| x.as_str() == *v))
            .unwrap_or_default()
    }

    /// The effort the model `key` runs with under `agent` when none was chosen, "" for its
    /// default (`variant.ts` `resolveModelVariant` + `models.tsx` `getVariant`): checks the
    /// standard model's saved variant, then `key`, then configured effort, then sibling speeds when
    /// no configured effort exists.
    pub(crate) fn inherited_effort(&self, agent: &str, key: &str) -> String {
        self.inherited_effort_ref(agent, key).to_owned()
    }
}
