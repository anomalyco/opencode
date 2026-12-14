//! The model each agent last had, so switching back to an agent brings its model back. Desktop
//! reference: an open session's `choices` (`providers/models/selection-machine.ts`
//! `editSelection`) and a new session's draft's `remembered` (`composer/selection.ts`), which
//! the draft hands to the session it starts (`new-session/composer-adapter.ts`
//! `choices: model.remembered()`, `selection.tsx` `promote`).
//!
//! The two remember differently. A session keeps what the agent it leaves showed, with the
//! effort it showed. A draft keeps only a model that was picked for the agent, with no effort
//! of its own: an agent nobody picked a model for comes back to its own model, the config's, a
//! recent one or the first, as they are then.

use std::collections::hash_map::Entry;
use std::sync::Arc;

use opencode_kit::json::lenient::{KeyStr, lenient_arms};
use opencode_kit::model::ModelRef;
use rune::Tracked;
use rustc_hash::FxHashMap;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};

use super::{Effort, Pickers, normalized_variant, same_model};

/// The scope of the picks of a page that is neither a session nor a draft tab
/// ([`super::PickerHost::picker_scope`]). Each draft tab keeps its own picks under its own id,
/// as Desktop's drafts do (`composer/persistence.tsx`: the tab's own composer state;
/// `selection.tsx`: "A draft's selection is this provider's own, so two drafts on one workspace
/// choose independently").
pub const DRAFT: &str = "draft";

/// Which field of the session's durable selection a server event reported
/// (`packages/app/src/providers/models/selection-machine.ts` `commit.reconciled` `kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedKind { Agent, Model }

/// A `session.agent.selected` or `session.model.selected` event applied to the server's copy,
/// carrying the event kind, whether the payload carried durable data, and the resulting durable
/// selection.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectedEvent {
    pub kind: SelectedKind,
    pub durable: Selection,
    pub has_durable: bool,
}

/// An agent and its model. `effort` says whether the model's `variant` was chosen or is the one
/// the model inherits.
#[derive(Clone, Debug, PartialEq)]
pub struct Selection { pub model: ModelRef, pub agent: String, pub effort: Effort }

/// The durable `(agent, model)` a submitted prompt asked the server to switch to
/// (`packages/app/src/providers/models/selection-machine.ts` `CommitTarget`).
#[derive(Clone, Debug, PartialEq)]
pub struct CommitTarget {
    pub agent: String,
    pub model: ModelRef,
}

impl CommitTarget {
    fn matches_model(&self, durable: &ModelRef) -> bool {
        !durable.id.is_empty() && same_model(&self.model, durable)
    }

    fn matches_durable(&self, agent: &str, model: &ModelRef) -> bool {
        !self.agent.is_empty() && agent == self.agent && self.matches_model(model)
    }

    fn matches_kind(&self, kind: SelectedKind, agent: &str, model: &ModelRef) -> bool {
        match kind {
            SelectedKind::Agent => !self.agent.is_empty() && agent == self.agent,
            SelectedKind::Model => self.matches_model(model),
        }
    }
}

struct SelectionEntry {
    pick: Arc<Selection>,
    /// The commit currently awaiting the server's `session.*.selected` echo.
    awaiting: Option<CommitTarget>,
    /// A superseded, cancelled, or off-screen commit whose delayed echo must not clear a newer pick.
    ignored: Option<CommitTarget>,
}

enum ReconcileAction {
    None,
    Remove,
    ReleaseToOverride(CommitTarget),
}

/// Picks by session ("draft" for a new one), each installed as its own edit: picking again
/// starts a new one even when it revisits the same model and effort, so a send can release the
/// edit it carried and leave a later pick, or the same pick again, alone.
#[derive(Default)]
pub struct Selections(FxHashMap<String, SelectionEntry>);

impl Selections {
    pub fn insert(&mut self, scope: String, pick: Selection) {
        let pick = Arc::new(pick);
        match self.0.entry(scope) {
            Entry::Occupied(mut slot) => {
                let prev = slot.get_mut();
                let ignored = prev.awaiting.take().or_else(|| prev.ignored.take());
                *prev = SelectionEntry { pick, awaiting: None, ignored };
            }
            Entry::Vacant(slot) => {
                slot.insert(SelectionEntry { pick, awaiting: None, ignored: None });
            }
        }
    }

    pub fn get(&self, scope: &str) -> Option<&Selection> {
        self.0.get(scope).map(|e| e.pick.as_ref())
    }

    pub fn remove(&mut self, scope: &str) {
        self.0.remove(scope);
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        fn target_bytes(t: &CommitTarget) -> usize {
            t.agent
                .capacity()
                .saturating_add(t.model.id.capacity())
                .saturating_add(t.model.provider.capacity())
                .saturating_add(t.model.variant.capacity())
        }
        let mut total = self
            .0
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<SelectionEntry>() + 1);
        for (scope, e) in &self.0 {
            total = total
                .saturating_add(scope.capacity())
                .saturating_add(size_of::<Selection>())
                .saturating_add(e.pick.agent.capacity())
                .saturating_add(e.pick.model.id.capacity())
                .saturating_add(e.pick.model.provider.capacity())
                .saturating_add(e.pick.model.variant.capacity())
                .saturating_add(e.awaiting.as_ref().map_or(0, target_bytes))
                .saturating_add(e.ignored.as_ref().map_or(0, target_bytes));
        }
        total
    }

    /// The edit a prompt carries, for its admission to release: only when the prompt names the
    /// agent or model this session's pick holds. A pick that chose no effort holds its model at
    /// whichever effort the prompt went out with.
    pub fn submitted(&self, scope: &str, agent: Option<&str>, model: Option<&ModelRef>) -> Option<Arc<Selection>> {
        let pick = &self.0.get(scope)?.pick;
        let holds = |m: &ModelRef| {
            m.id == pick.model.id
                && m.provider == pick.model.provider
                && (pick.effort == Effort::Inherited || normalized_variant(&m.variant) == normalized_variant(&pick.model.variant))
        };
        ((agent.is_some() || model.is_some())
            && agent.is_none_or(|a| a == pick.agent)
            && model.is_none_or(holds))
            .then(|| Arc::clone(pick))
    }

    /// Marks `target` as the in-flight commit awaiting echo for `scope`, preserving any prior
    /// awaiting target as `ignored` so its delayed echo cannot clear the newer commit.
    pub fn track_commit(&mut self, scope: &str, target: CommitTarget) {
        let Some(entry) = self.0.get_mut(scope) else { return };
        if let Some(prev) = entry.awaiting.replace(target) {
            entry.ignored = Some(prev);
        }
    }

    /// Moves an awaiting commit to `ignored` when the send is cancelled or dropped without
    /// reaching admission (`selection-machine.ts` `commit.cancelled`).
    pub fn cancel_commit(&mut self, scope: &str, edit: &Arc<Selection>) {
        if let Some(entry) = self.0.get_mut(scope)
            && Arc::ptr_eq(&entry.pick, edit)
            && let Some(target) = entry.awaiting.take()
        {
            entry.ignored = Some(target);
        }
    }

    /// The edit `edit` is still the one held: the server runs with it, so it goes and the
    /// session follows changes made elsewhere. A later pick stays, even one that chose the same
    /// model again.
    pub fn admitted(&mut self, scope: &str, edit: &Arc<Selection>) -> bool {
        if !self.0.get(scope).is_some_and(|held| Arc::ptr_eq(&held.pick, edit)) {
            return false;
        }
        self.0.remove(scope);
        true
    }

    fn plan_reconcile(
        &self,
        scope: &str,
        event: &SelectedEvent,
        durable_agent: &str,
        visible: bool,
        resolved: &Selection,
    ) -> ReconcileAction {
        let Some(entry) = self.0.get(scope) else { return ReconcileAction::None };
        let durable_model = &event.durable.model;

        if let Some(target) = &entry.awaiting {
            if target.matches_durable(durable_agent, durable_model) {
                if visible && resolved.agent == target.agent && same_model(&resolved.model, &target.model) {
                    return ReconcileAction::Remove;
                }
                return ReconcileAction::ReleaseToOverride(target.clone());
            }
            if target.matches_kind(event.kind, durable_agent, durable_model) {
                return ReconcileAction::None;
            }
            if entry.ignored.as_ref().is_some_and(|ign| ign.matches_kind(event.kind, durable_agent, durable_model)) {
                return ReconcileAction::None;
            }
            if !event.has_durable {
                return ReconcileAction::None;
            }
            return ReconcileAction::Remove;
        }

        if entry.ignored.as_ref().is_some_and(|ign| ign.matches_kind(event.kind, durable_agent, durable_model)) {
            return ReconcileAction::None;
        }
        if !event.has_durable {
            return ReconcileAction::None;
        }
        ReconcileAction::Remove
    }

    fn release_to_override(&mut self, scope: &str, target: CommitTarget) {
        if let Some(entry) = self.0.get_mut(scope) {
            entry.awaiting = None;
            entry.ignored = Some(target);
        }
    }
}

/// A model an agent had, and whether its effort was chosen (`selection-machine.ts`
/// `ModelChoice`).
#[derive(Clone, Debug, PartialEq)]
pub struct Choice { pub model: ModelRef, pub effort: Effort }

impl Choice {
    /// Desktop's stored `ModelChoice` (`selection.tsx` `ModelChoiceSchema`).
    fn to_json(&self) -> Value {
        let variant = match (self.effort, self.model.variant.as_str()) {
            (Effort::Inherited, _) => json!({ "type": "inherit" }),
            (Effort::Chosen, "" | "default") => json!({ "type": "default" }),
            (Effort::Chosen, name) => json!({ "type": "named", "value": name }),
        };
        json!({ "providerID": self.model.provider, "modelID": self.model.id, "variant": variant })
    }

    fn from_json(v: &Value) -> Option<Choice> {
        let (variant, effort) = match v["variant"]["type"].as_str() {
            Some("named") => (normalized_variant(v["variant"]["value"].as_str().unwrap_or("")), Effort::Chosen),
            Some("default") => ("", Effort::Chosen),
            _ => ("", Effort::Inherited),
        };
        let id = v["modelID"].as_str().filter(|s| !s.is_empty())?.to_owned();
        let provider = v["providerID"].as_str().filter(|s| !s.is_empty())?.to_owned();
        let model = ModelRef { id, provider, variant: variant.to_owned() };
        Some(Choice { model, effort })
    }
}

impl Pickers {
    /// What the session `scope` keeps across a relaunch, in Desktop's shape (`selection.tsx`
    /// `writeStored`, `selection-machine.ts` `persistedSelection`): its pick while the server
    /// does not run with it, and the model each agent last had. None when it holds neither.
    pub fn stored(&self, scope: &str) -> Option<Value> {
        let pick = self.selections.get(scope);
        let choices: Map<String, Value> = self.choices.get(scope).into_iter().flatten().map(|(agent, c)| (agent.clone(), c.to_json())).collect();
        if pick.is_none() && choices.is_empty() {
            return None;
        }
        let mut entry = Map::new();
        if let Some(pick) = pick {
            entry.insert("agent".into(), json!(pick.agent));
            entry.insert("choice".into(), Choice { model: pick.model.clone(), effort: pick.effort }.to_json());
        }
        entry.insert("choices".into(), Value::Object(choices));
        Some(Value::Object(entry))
    }

    /// Takes what [`Self::stored`] kept for the session `scope` (`selection.tsx` `readStored`).
    pub fn restore(&mut self, scope: &str, entry: &Value) {
        let choices: std::collections::HashMap<String, Choice> = entry["choices"].as_object().into_iter().flatten()
            .filter_map(|(agent, c)| Some((agent.clone(), Choice::from_json(c)?))).collect();
        if !choices.is_empty() {
            self.choices.insert(scope.to_owned(), choices);
        }
        if let (Some(agent), Some(choice)) = (entry["agent"].as_str(), Choice::from_json(&entry["choice"])) {
            self.selections.insert(scope.to_owned(), Selection { model: choice.model, agent: agent.to_owned(), effort: choice.effort });
        }
    }

    /// Streams `rune.model-selection` JSON directly into [`Self::choices`] and
    /// [`Self::selections`] with zero intermediate `serde_json::Value` / `IndexMap` allocations.
    pub fn restore_json_str(&mut self, raw: &str) {
        let Ok(RestoredScopes(scopes)) = serde_json::from_str::<RestoredScopes>(raw) else {
            return;
        };
        for (scope, entry) in scopes {
            let has_selection = entry.agent.is_some() && entry.choice.is_some();
            if !entry.choices.is_empty() {
                if has_selection {
                    self.choices.insert(scope.clone(), entry.choices);
                } else {
                    self.choices.insert(scope, entry.choices);
                    continue;
                }
            }
            if let (Some(agent), Some(choice)) = (entry.agent, entry.choice) {
                self.selections.insert(
                    scope,
                    Selection { model: choice.model, agent, effort: choice.effort },
                );
            }
        }
    }

    /// The session `scope` is deleted: its picks go (`selection-machine.ts` `session.deleted`).
    pub fn forget_session(&mut self, scope: &str) {
        self.selections.remove(scope);
        self.choices.remove(scope);
        self.last_switched.remove(scope);
    }

    /// A model was picked for the draft's agent: the draft remembers it, with no effort of its
    /// own (`composer/selection.ts` `remembered`: `variant: INHERIT_VARIANT`).
    pub(crate) fn remember_draft_pick(&mut self, draft: &str, pick: &Selection) {
        let choice = Choice { model: ModelRef { variant: String::new(), ..pick.model.clone() }, effort: Effort::Inherited };
        self.choices.entry(draft.to_owned()).or_default().insert(pick.agent.clone(), choice);
    }

    /// A pick made outside the pickers (a model connected or offered in a dialog) for `scope`,
    /// a `draft`'s or a session's.
    pub fn pick(&mut self, scope: String, pick: Selection, draft: bool) {
        if draft { self.remember_draft_pick(&scope, &pick); }
        self.selections.insert(scope, pick);
    }

    /// The draft `draft` became the session `id`: the models picked for its agents go with the
    /// session (`selection.tsx` `promote`; official's test "new-session drafts remember each
    /// agent's model and hand off inactive choices").
    pub fn promote_draft(&mut self, draft: &str, id: &str) {
        if let Some(choices) = self.choices.remove(draft).filter(|c| !c.is_empty()) {
            self.choices.insert(id.to_owned(), choices);
        }
    }

    /// The session `id` could not start and its draft `draft` is back: its agents' models with it.
    pub fn demote_session(&mut self, id: &str, draft: &str) {
        if let Some(choices) = self.choices.remove(id) {
            self.choices.insert(draft.to_owned(), choices);
        }
    }

    /// Reconciles any local override for `scope` against a `session.agent.selected` or
    /// `session.model.selected` event (`packages/app/src/providers/models/selection-machine.ts`
    /// `commit.reconciled`): releases stale overrides on external switches (preserving per-agent
    /// `choices` memory) while ignoring partial echoes of an in-flight commit or delayed echoes
    /// of a superseded commit. Returns `true` when the persisted selection for `scope` changed.
    pub fn reconcile_selection(
        &mut self,
        scope: &str,
        event: &SelectedEvent,
        durable_agent: &str,
        visible: bool,
    ) -> bool {
        let Some(held) = Tracked::untracked(&self.state).selections.get(scope).cloned() else {
            return false;
        };
        let resolved = self.resolve_selection(held);
        let action = Tracked::untracked(&self.state)
            .selections
            .plan_reconcile(scope, event, durable_agent, visible, &resolved);
        match action {
            ReconcileAction::None => false,
            ReconcileAction::Remove => {
                self.state.selections.remove(scope);
                true
            }
            ReconcileAction::ReleaseToOverride(target) => {
                self.state.selections.release_to_override(scope, target);
                false
            }
        }
    }
}

/// Zero-allocation strict JSON drain rejecting lone surrogates and out-of-range numbers.
struct StrictIgnored;

impl<'de> Deserialize<'de> for StrictIgnored {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictIgnored, StrictIgnored);
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
        }
        d.deserialize_any(V)
    }
}

struct StrictLenientString(Option<String>);

impl<'de> Deserialize<'de> for StrictLenientString {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictLenientString;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(StrictLenientString(None)) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(StrictLenientString(Some(v.to_owned()))) }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> { Ok(StrictLenientString(Some(v))) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictLenientString(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictLenientString(None))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Clone, Copy, Default)]
enum VariantKind {
    #[default]
    Inherit,
    Default,
    Named,
}

struct StrictVariantKind(VariantKind);

impl<'de> Deserialize<'de> for StrictVariantKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictVariantKind;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictVariantKind(VariantKind::Inherit)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictVariantKind(VariantKind::Inherit)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(StrictVariantKind(VariantKind::Inherit)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(StrictVariantKind(VariantKind::Inherit)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(StrictVariantKind(VariantKind::Inherit)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(StrictVariantKind(VariantKind::Inherit)) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                let kind = match v {
                    "named" => VariantKind::Named,
                    "default" => VariantKind::Default,
                    _ => VariantKind::Inherit,
                };
                Ok(StrictVariantKind(kind))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictVariantKind(VariantKind::Inherit))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictVariantKind(VariantKind::Inherit))
            }
        }
        d.deserialize_any(V)
    }
}
struct WireVariant(String, Effort);

impl<'de> Deserialize<'de> for WireVariant {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireVariant, WireVariant(String::new(), Effort::Inherited));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(WireVariant(String::new(), Effort::Inherited))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut kind = VariantKind::Inherit;
                let mut value = None;
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "type" => kind = map.next_value::<StrictVariantKind>()?.0,
                        "value" => value = map.next_value::<StrictLenientString>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                let out = match kind {
                    VariantKind::Named => {
                        WireVariant(normalized_variant(value.as_deref().unwrap_or("")).to_owned(), Effort::Chosen)
                    }
                    VariantKind::Default => WireVariant(String::new(), Effort::Chosen),
                    VariantKind::Inherit => WireVariant(String::new(), Effort::Inherited),
                };
                Ok(out)
            }
        }
        d.deserialize_any(V)
    }
}

struct WireChoice(Option<Choice>);

impl<'de> Deserialize<'de> for WireChoice {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireChoice, WireChoice(None));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(WireChoice(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut id = None;
                let mut provider = None;
                let mut variant = WireVariant(String::new(), Effort::Inherited);
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "modelID" => id = map.next_value::<StrictLenientString>()?.0,
                        "providerID" => provider = map.next_value::<StrictLenientString>()?.0,
                        "variant" => variant = map.next_value::<WireVariant>()?,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                let Some(id) = id.filter(|s| !s.is_empty()) else {
                    return Ok(WireChoice(None));
                };
                let Some(provider) = provider.filter(|s| !s.is_empty()) else {
                    return Ok(WireChoice(None));
                };
                let model = ModelRef { id, provider, variant: variant.0 };
                Ok(WireChoice(Some(Choice { model, effort: variant.1 })))
            }
        }
        d.deserialize_any(V)
    }
}

struct WireChoicesMap(std::collections::HashMap<String, Choice>);

impl<'de> Deserialize<'de> for WireChoicesMap {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireChoicesMap, WireChoicesMap(std::collections::HashMap::new()));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(WireChoicesMap(std::collections::HashMap::new()))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = std::collections::HashMap::with_capacity(map.size_hint().unwrap_or(0));
                while let Some(agent) = map.next_key::<String>()? {
                    match map.next_value::<WireChoice>()?.0 {
                        Some(choice) => {
                            out.insert(agent, choice);
                        }
                        None => {
                            out.remove(&agent);
                        }
                    }
                }
                Ok(WireChoicesMap(out))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct RestoredScope {
    agent: Option<String>,
    choice: Option<Choice>,
    choices: std::collections::HashMap<String, Choice>,
}

impl<'de> Deserialize<'de> for RestoredScope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(RestoredScope, RestoredScope::default());
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(RestoredScope::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = RestoredScope::default();
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "agent" => out.agent = map.next_value::<StrictLenientString>()?.0,
                        "choice" => out.choice = map.next_value::<WireChoice>()?.0,
                        "choices" => out.choices = map.next_value::<WireChoicesMap>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_any(V)
    }
}

struct RestoredScopes(FxHashMap<String, RestoredScope>);

impl<'de> Deserialize<'de> for RestoredScopes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(RestoredScopes, RestoredScopes(FxHashMap::default()));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(RestoredScopes(FxHashMap::default()))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = FxHashMap::with_capacity_and_hasher(
                    map.size_hint().unwrap_or(0),
                    Default::default(),
                );
                while let Some((scope, entry)) = map.next_entry::<String, RestoredScope>()? {
                    out.insert(scope, entry);
                }
                Ok(RestoredScopes(out))
            }
        }
        d.deserialize_any(V)
    }
}
