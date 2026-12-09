//! The composer's agent, model and effort. Desktop reference: `DialogSelectModel`
//! (`providers/models/select-dialog.tsx`, [`dialog`]), ComposerEditorSelect and
//! `providers/models/selection.tsx`, with its model search in
//! `providers/models/search.ts` ([`search`]). A session runs with what the
//! server last said (`session.agent`, `session.model`); a pick is remembered per session and
//! rides on its next prompt, which switches the session first (`Server::send`). Once the server
//! says it runs with the pick, the memory goes, as Desktop's `reconcile` does.
//!
//! The state is [`Pickers`]; a host implements [`PickerHost`] for the session it shows, mounts
//! [`view::layer`] over its window and calls [`hover::poll`] each frame.

mod cache;
pub mod choices;
pub mod dialog;
pub mod drawer;
pub mod effort;
pub mod flyout;
pub mod go_badge;
pub mod go_meter;
mod host;
pub mod hover;
pub mod manage;
pub use opencode_ui::provider_mark as mark;
pub mod menu;
mod order;
pub mod prefs;
pub mod presets;
pub mod provider_box;
pub use opencode_search::model_search as search;
mod shared;
pub mod view;
pub mod workspace;

use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

pub use opencode_kit::model::{AttachmentInput, Model};
use opencode_kit::model::ModelRef;
use rune::{TextEdit, Tracked};
use serde_json::Value;

use crate::popover::Highlight;

pub use choices::{Choice, DRAFT};
pub use effort::Effort;
pub use flyout::EffortFlyout;
pub use go_meter::{GoMeterStatus, GoRow, GoUsage, GoWindow, GoWindowKind};
pub use host::PickerHost;
pub use hover::ModelHover;
pub use prefs::ModelPrefs;
pub use presets::store::ModelPresetsStore;
pub use shared::{
    SharedAgentModels, SharedAgents, SharedModelInputCosts, SharedModelLimits, SharedModelPaid,
    SharedModels, SharedProviderIntegrations, SharedProviderOrder, SharedProviders,
};
pub use workspace::{CONSOLE_INTEGRATION, WorkspaceAccount, WorkspaceHeaderInfo, WorkspaceRole};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind { Agent, Model, Effort, Speed, Project }

pub const ADD_PROJECT_KEY: &str = "+add";

/// The model list's buttons beside its search (`select-dialog.tsx:1010-1034`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelAction {
    /// `+`: Connect an integration.
    Connect,
    /// The sliders: Manage models.
    Manage,
}

impl ModelAction {
    pub fn label(self) -> &'static str {
        match self { Self::Connect => opencode_i18n::t!("command.provider.connect"), Self::Manage => opencode_i18n::t!("dialog.model.manage") }
    }
}

impl Kind {
    pub fn key(self) -> &'static str {
        match self { Self::Agent => "agent", Self::Model => "model", Self::Effort => "effort", Self::Speed => "speed", Self::Project => "project" }
    }

    /// Its trigger's and menu's name: Choose model, Choose agent, Choose model variant, Choose model speed.
    pub fn choose_label(self) -> &'static str {
        match self {
            Self::Agent => opencode_i18n::t!("ui.promptInput.chooseAgent"),
            Self::Model => opencode_i18n::t!("ui.promptInput.chooseModel"),
            Self::Effort => opencode_i18n::t!("ui.promptInput.chooseVariant"),
            Self::Speed => opencode_i18n::t!("ui.promptInput.chooseSpeed"),
            Self::Project => opencode_i18n::t!("session.new.project.trigger.tooltip"),
        }
    }
}

/// Normalizes a model variant (`""` and `"default"` both mean no variant chosen).
pub fn normalized_variant(variant: &str) -> &str {
    if variant == "default" { "" } else { variant }
}

/// Whether two model refs name the same provider, model id, and effort variant
/// (`packages/core/src/session/session.ts` `switchModel`: `variant ?? "default"`).
pub fn same_model(a: &ModelRef, b: &ModelRef) -> bool {
    a.id == b.id && a.provider == b.provider && normalized_variant(&a.variant) == normalized_variant(&b.variant)
}

/// An agent and its model. `effort` says whether the model's `variant` was chosen or is the one
/// the model inherits.
#[derive(Clone, Debug, PartialEq)]
pub struct Selection { pub model: ModelRef, pub agent: String, pub effort: Effort }

/// Picks by session ("draft" for a new one), each installed as its own edit: picking again
/// starts a new one even when it revisits the same model and effort, so a send can release the
/// edit it carried and leave a later pick, or the same pick again, alone.
#[derive(Default)]
pub struct Selections(HashMap<String, Arc<Selection>>);

impl Selections {
    pub fn insert(&mut self, scope: String, pick: Selection) {
        self.0.insert(scope, Arc::new(pick));
    }

    pub fn get(&self, scope: &str) -> Option<&Selection> {
        self.0.get(scope).map(Arc::as_ref)
    }

    pub fn remove(&mut self, scope: &str) {
        self.0.remove(scope);
    }

    /// The edit a prompt carries, for its admission to release: only when the prompt names the
    /// agent or model this session's pick holds. A pick that chose no effort holds its model at
    /// whichever effort the prompt went out with.
    pub fn submitted(&self, scope: &str, agent: Option<&str>, model: Option<&ModelRef>) -> Option<Arc<Selection>> {
        let pick = self.0.get(scope)?;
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

    /// The edit `edit` is still the one held: the server runs with it, so it goes and the
    /// session follows changes made elsewhere. A later pick stays, even one that chose the same
    /// model again.
    pub fn admitted(&mut self, scope: &str, edit: &Arc<Selection>) -> bool {
        if !self.0.get(scope).is_some_and(|held| Arc::ptr_eq(held, edit)) {
            return false;
        }
        self.0.remove(scope);
        true
    }
}

#[derive(Clone, Default)]
pub struct Item {
    pub key: String,
    pub label: String,
    /// The group's identity, which keeps its rows under one header: a provider's id, or
    /// Favorites and Recent.
    pub group: String,
    /// What the header says where that differs from the identity: a provider's name.
    pub heading: String,
    /// Faint after the label: a model's provider in Favorites and Recent.
    pub note: String,
    pub free: bool,
    pub latest: bool,
    /// Whether this row's section heads or follows inside the Console OpenCode group (`opencode#66848`).
    pub workspace: Option<WorkspaceRole>,
}

impl Item {
    pub fn new(key: impl Into<String>, label: impl Into<String>) -> Item {
        Item { key: key.into(), label: label.into(), ..Item::default() }
    }
}

pub const FAVORITES: &str = "Favorites";
pub const RECENT: &str = "Recent";
pub const FREE: &str = "Free";

/// Server-scoped picker catalog (models, providers, integrations, limits, pricing, config, and
/// agents). Active slices hold immutable `Arc` views directly so identical catalogs stay shared
/// across all simultaneously connected servers without cloning, and `limits`/`input_costs`/`paid`
/// read straight from the shared models slice with zero duplicate `HashMap<String, _>`s.
#[derive(Default)]
pub struct PickerCatalog {
    pub models: SharedModels,
    /// Provider names by id from the server's `/api/provider` (`console-openai-test` is
    /// "Anomaly / RITB"): what a model's group header says, and what a search matches.
    pub providers: SharedProviders,
    /// `/api/provider`'s ids in its order: the connected providers (`global-sync/utils.ts`
    /// `normalizeProviderList`).
    pub provider_order: SharedProviderOrder,
    /// Each provider's `integrationID` from `/api/provider`, used to group Console workspace
    /// providers together (`providers/catalog/console.ts` `consoleProviderGroup`).
    pub provider_integrations: SharedProviderIntegrations,
    /// The `model` the config names (`/api/config`, `configured.ts`).
    pub configured: Option<ModelRef>,
    /// Context windows in tokens by `provider:id`, backed by the shared models slice.
    pub limits: SharedModelLimits,
    /// Input token prices per 1M tokens by `provider:id` (`model.cost.input`, `usage/limits.ts`, `opencode#66845`).
    pub input_costs: SharedModelInputCosts,
    /// Models whose tokens cost money (any `cost` tier above 0), backed by the shared models slice.
    pub paid: SharedModelPaid,
    pub agents: SharedAgents,
    /// Whether `/api/agent` lists any explicitly custom (non-built-in) selectable agent.
    pub has_custom_agent: bool,
    /// Each agent's configured model (`/api/agent`'s `model`), which it switches to when picked.
    pub agent_models: SharedAgentModels,
    /// Per-server bounded LRU of pre-parsed catalog slices keyed by `content_id`.
    pub(crate) cache: cache::ParsedCache,
}

/// Window-scoped composer picker UI state (open overlay, search, highlight, picks, hover, prefs).
#[derive(Default)]
pub struct PickersState {
    /// Open popover menu from the model picker's OpenCode header (Account switcher or Go usage).
    pub header_menu: workspace::HeaderMenu,
    /// Explicit state machine for the open overlay (`Closed | Model | Menu`).
    pub menu: menu::State,
    pub search: TextEdit,
    pub(crate) active: Highlight,
    /// Picks by session id ("draft" for a new session), until the server runs with them.
    pub selections: Selections,
    /// Last model this client asked the server to switch each session to, until a matching
    /// `session.model.selected` echoes it (`packages/app/src/composer/submit.ts` `switched`).
    pub(crate) last_switched: HashMap<String, ModelRef>,
    /// The model each agent last had, by session ("draft" for a new one) then agent, so
    /// switching back to an agent brings its model back ([`choices`]).
    pub(crate) choices: HashMap<String, HashMap<String, Choice>>,

    /// Efforts chosen with ← → on a model's row in the open list, which picking it applies
    /// (Desktop's staged variant). Opening the list clears them.
    pub(crate) staged: HashMap<String, String>,
    /// The lit model's efforts beside its row: when they open on hover, and which option the
    /// pointer lights in them.
    pub hover: hover::Hover,
    pub prefs: ModelPrefs,
    /// Saved presets for the experimental model preset menu (`model.presets`).
    pub presets_store: ModelPresetsStore,
    /// Open state of the experimental model preset menu.
    pub preset_menu: presets::state::PresetMenuState,
    /// Manage models, while it's open.
    pub manage: Option<manage::Manage>,
    /// Whether the pointer is currently over the composer box (used to reveal the default effort
    /// chip without lighting on prompt keyboard focus, `editor.css:87`).
    pub composer_hovered: bool,
}

/// Per-server [`PickerCatalog`] and window-scoped [`PickersState`], split into two [`Tracked`]
/// cells so per-server checkout swaps trade [`Self::catalog`] with `std::mem::swap` without
/// bumping window-scoped picker UI state or itself.
#[derive(Default)]
pub struct Pickers {
    /// Server-scoped catalog swapped whole-cell across server checkouts.
    pub catalog: Tracked<PickerCatalog>,
    state: Tracked<PickersState>,
}

impl Deref for Pickers {
    type Target = PickersState;
    #[inline]
    fn deref(&self) -> &PickersState {
        &self.state
    }
}

impl DerefMut for Pickers {
    #[inline]
    fn deref_mut(&mut self) -> &mut PickersState {
        &mut self.state
    }
}

fn wall_ms() -> i64 {
    // session-view does not depend on opencode-platform; rune::time::SystemTime is wasm32-safe for model release age checks.
    #[allow(clippy::disallowed_methods)]
    rune::time::SystemTime::now().duration_since(rune::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl Pickers {
    /// Reads the server-scoped catalog without subscribing the enclosing `rune::region`.
    #[inline]
    pub fn catalog_untracked(&self) -> &PickerCatalog {
        Tracked::untracked(&self.catalog)
    }

    /// Records that this client sent `switchModel` for `session` to `model`
    /// (`packages/app/src/composer/submit.ts` `switched`).
    pub fn note_switched(&mut self, session: &str, model: ModelRef) {
        self.last_switched.insert(session.to_owned(), model);
    }

    /// Clears `last_switched` for `session` once the server echoes that same model.
    pub fn confirm_switched(&mut self, session: &str, model: &ModelRef) {
        if self.last_switched.get(session).is_some_and(|last| same_model(last, model)) {
            self.last_switched.remove(session);
        }
    }

    /// Resolves `pick` with its model's inherited effort when none was explicitly chosen.
    pub fn resolve_selection(&self, mut pick: Selection) -> Selection {
        if pick.effort == Effort::Inherited {
            pick.model.variant = self.inherited_effort(&pick.agent, &pick.model.key());
        }
        pick
    }

    /// Whether the catalog lists any explicitly custom (non-built-in) selectable agent
    /// (`packages/app/src/providers/models/agent.ts:1-3` `hasCustomAgent`,
    /// `packages/app/src/providers/models/selection.tsx:343`). V1 marks built-in agents
    /// `native: true` and config-defined agents `native: false`; V2 `/api/agent` omits `native`,
    /// where `build` and `plan` are the only built-in non-subagent, non-hidden agents
    /// (`packages/core/src/plugin/{agent,plan}.ts`).
    pub fn has_custom_agent(&self) -> bool {
        self.catalog.has_custom_agent
    }

    /// Whether the composer should show the agent selector for `scope` with server-confirmed
    /// `running` agent: when a custom agent exists, the agent menu is open, or the resolved active
    /// agent is non-default (such as `plan`) so the user can see it and switch back to `build`.
    pub fn should_show_agent(&self, scope: &str, running: Option<&str>) -> bool {
        if self.has_custom_agent() || self.open() == Some(Kind::Agent) {
            return true;
        }
        let picked = self.selections.get(scope).map(|p| p.agent.as_str()).filter(|a| !a.is_empty());
        let running = running.filter(|a| !a.is_empty());
        let default = self.catalog.agents.first().map_or("build", String::as_str);
        picked.or(running).unwrap_or(default) != "build"
    }

    /// A session need not name its agent, so a pick and the server's confirmation compare
    /// through the same default (`packages/app/src/providers/models/selection.tsx:425-430`,
    /// `packages/app/src/providers/models/agent.ts:5-7`). The server puts the configured
    /// `default_agent` first in `/api/agent` (`packages/core/src/agent.ts:53-70`), falling back
    /// to `build` and then the first selectable primary agent; when agent switching is disabled,
    /// `build` is preferred when available.
    pub fn effective_agent<'a>(&'a self, agent: &'a str, agent_enabled: bool) -> &'a str {
        if !agent.is_empty() {
            return agent;
        }
        let cat = &*self.catalog;
        if !agent_enabled && cat.agents.iter().any(|a| a == "build") {
            return "build";
        }
        cat.agents.first().map_or("build", String::as_str)
    }

    pub(crate) fn manage_search_mut(&mut self) -> Option<&mut TextEdit> {
        Tracked::untracked(&self.state).manage.as_ref()?;
        self.state.manage.as_mut().map(|m| &mut m.search)
    }

    /// Which picker overlay is currently open (`None` when `State::Closed`).
    pub fn open(&self) -> Option<Kind> {
        self.menu.kind()
    }

    pub fn load(&mut self, fixture: &Value) {
        {
            let cat = &mut *self.catalog;
            cat.cache = cache::ParsedCache::default();
            let mut groups: HashMap<String, Arc<str>> = HashMap::new();
            let mut variant_pool = Vec::new();
            let parsed: Vec<Model> = fixture["models"].as_array().into_iter().flatten().map(|v| {
                let s = |key: &str| tight_string(v[key].as_str().unwrap_or(""));
                let (id, provider) = (s("id"), s("provider"));
                let raw_group = v["group"].as_str().unwrap_or("");
                let group = groups.get(raw_group).cloned().unwrap_or_else(|| {
                    let g: Arc<str> = Arc::from(raw_group);
                    groups.insert(raw_group.to_owned(), Arc::clone(&g));
                    g
                });
                let variants = Model::intern_variants(
                    &mut variant_pool,
                    v["variants"].as_array().into_iter().flatten().filter_map(Value::as_str).map(tight_string).collect(),
                );
                Model {
                    key: format!("{provider}:{id}").into_boxed_str(),
                    id,
                    provider,
                    group,
                    name: s("name"),
                    variants,
                    hidden: false,
                    free: false,
                    latest: false,
                    paid: false,
                    released: v["time"]["released"].as_f64().map_or(0, |r| r as i64),
                    inputs: {
                        let input = &v["capabilities"]["input"];
                        let has = |kind: &str| input.as_array().map_or_else(|| input[kind].as_bool().unwrap_or(false), |list| list.iter().any(|x| x == kind));
                        Model::inputs_from_flags(has("text"), has("image"), has("pdf"), has("audio"), has("video"))
                    },
                    tools: v["capabilities"]["tools"].as_bool().unwrap_or(false),
                    is_speed: false,
                }
            }).collect();
            cat.set_models_arc(Arc::new(shared::ParsedModels::from_models_with_limits(parsed, &fixture["models"], 0)));
        }
        // A fixture may name its providers too, as the server's `/api/provider` does.
        self.load_providers(&fixture["providers"]);
        let agents: Vec<String> = fixture["agents"].as_array().into_iter().flatten().filter_map(Value::as_str).map(tight_string).collect();
        let has_custom_agent = agents.iter().any(|id| !is_builtin_agent(id));
        let cat = &mut *self.catalog;
        cat.set_agents_arc(Arc::new(shared::ParsedAgents { agents, agent_models: HashMap::new(), has_custom_agent }));
    }

    /// The server's `/api/provider`: the name a model's group header says, where `/api/model`
    /// only names the provider by id. A provider the list leaves out, or names as its id, keeps
    /// its id; the groups stay keyed by the id. A list that names nothing leaves
    /// the headers as they are, and a fixture may give one too.
    pub fn load_providers(&mut self, providers: &Value) {
        let (names, order, integrations) = parse_providers_parts(providers);
        let empty = names.is_empty();
        let cat = &mut *self.catalog;
        cat.set_providers_arc(Arc::new(shared::ParsedProviders {
            providers: names,
            provider_order: order,
            provider_integrations: integrations,
        }));
        cat.cache.active_providers = 0;
        if empty || cat.models.is_empty() {
            return;
        }
        // The provider list may land after the models do.
        let mut arc = cat.take_models_arc();
        let inner = Arc::make_mut(&mut arc);
        intern_model_groups(&mut inner.models, &cat.providers);
        inner.providers_cid = 0;
        cat.set_models_arc(arc);
        cat.cache.active_models_providers = 0;
    }

    /// The OpenCode integration's provider ids, by id over every provider so a search that hides
    /// `"opencode"` still keeps them together (`packages/app/src/providers/models/picker-sections.ts`).
    pub(crate) fn console_provider_ids(&self) -> HashSet<String> {
        workspace::console_provider_group(self).map(|g| g.provider_ids).unwrap_or_default()
    }

    /// The server's `/api/model` and `/api/agent` lists: variants are `{ id }` objects there.
    /// Deprecated models are left out, as Desktop leaves them out of its catalog.
    pub fn load_live(&mut self, models: &Value, agents: &Value) {
        self.load_models(models);
        self.load_agents(agents);
    }

    pub fn load_models(&mut self, models: &Value) {
        let now = wall_ms();
        let cat = &mut *self.catalog;
        let parsed = parse_model_list(models, &cat.providers, now);
        let p_cid = cat.cache.active_providers;
        cat.set_models_arc(Arc::new(shared::ParsedModels::from_models_with_limits(parsed, models, p_cid)));
        cat.cache.active_models = 0;
        cat.cache.active_models_providers = p_cid;
    }

    pub fn load_agents(&mut self, agents: &Value) {
        let (agents, agent_models, has_custom_agent) = parse_agents_parts(agents);
        let cat = &mut *self.catalog;
        cat.set_agents_arc(Arc::new(shared::ParsedAgents { agents, agent_models, has_custom_agent }));
        cat.cache.active_agents = 0;
    }

    /// The server's `/api/config` documents: the last that names a `model` decides, as
    /// "provider/model" or `{ providerID, model, variant }` (`configured.ts`).
    pub fn load_config(&mut self, config: &Value) {
        let configured = parse_config_value(config);
        let cat = &mut *self.catalog;
        cat.configured = configured;
        cat.cache.active_config = 0;
    }

    /// Whether any connected provider beyond keyless free OpenCode Zen models is available
    /// (`providers/catalog/providers.ts:96-109`).
    pub fn has_paid_provider(&self) -> bool {
        let cat = &*self.catalog;
        let connected = |id: &str| cat.provider_order.is_empty() || cat.provider_order.iter().any(|p| p == id);
        cat.provider_order.iter().any(|id| id != "opencode")
            || cat.models.iter().any(|m| connected(&m.provider) && (m.provider != "opencode" || !m.free))
    }

    /// Desktop's model when neither the session nor its agent names one (`selection.tsx:366-404`):
    /// the configured model, else the most recent pick, else the first model of the first
    /// connected provider, each only while a connected provider lists it.
    pub fn fallback_model(&self) -> Option<ModelRef> {
        let cat = &*self.catalog;
        let connected = |provider: &str| cat.provider_order.is_empty() || cat.provider_order.iter().any(|p| p == provider);
        let find = |provider: &str, id: &str| cat.models.iter().find(|m| m.provider == provider && m.id == id && connected(provider));
        let pick = |m: &Model| ModelRef { id: m.id.clone(), provider: m.provider.clone(), variant: String::new() };
        let configured = cat.configured.clone().filter(|c| find(&c.provider, &c.id).is_some());
        configured
            .or_else(|| self.prefs.recent.iter().find_map(|k| k.split_once(':').and_then(|(p, id)| find(p, id))).map(pick))
            .or_else(|| match cat.provider_order.is_empty() {
                true => cat.models.first().map(pick),
                false => cat.provider_order.iter().find_map(|p| cat.models.iter().find(|m| m.provider == *p)).map(pick),
            })
    }

    /// Reads `limit.context`, input pricing, and paid flags from a list of models, keyed by
    /// `provider` or `providerID`, updating the active models slice copy-on-write.
    pub fn load_limits(&mut self, models: &Value) {
        let cat = &mut *self.catalog;
        let mut arc = cat.take_models_arc();
        Arc::make_mut(&mut arc).accumulate_limits(models);
        cat.set_models_arc(arc);
        cat.cache.active_models = 0;
    }

    /// Lights the row `key` (Desktop's `list.setActive`).
    pub fn activate(&mut self, key: String) {
        self.active.set(key);
    }

    /// The pointer moved onto row `key` (`list-machine.ts` `pointer.move`).
    pub fn point(&mut self, key: String) {
        self.active.step(crate::popover::HighlightEvent::Pointer(key));
    }

    /// The search's text changed: a new query lights its first row (`list-machine.ts`
    /// `query.change`, whose answer opens on `keys[0]`).
    pub fn query_changed(&mut self) {
        self.active.step(crate::popover::HighlightEvent::QueryChanged);
        // Close any inline-portaled header menu so filtering out its trigger never leaves stale
        // menu state intercepting keyboard navigation or Escape.
        self.header_menu.close();
    }

    /// Picking the model `key` now runs it with `effort` ("" for its default).
    pub fn stage_effort(&mut self, key: &str, effort: &str) {
        self.staged.insert(key.to_owned(), effort.to_owned());
    }

    /// Whether the model is listed: as Manage models set it, else as Desktop lists it by default
    /// (`models.tsx:128-140`).
    pub fn visible(&self, m: &Model) -> bool {
        self.prefs.visibility(&m.key).unwrap_or(!m.hidden)
    }

    /// Whether the model reads images and PDFs itself (`capabilities.input`), as Desktop's composer
    /// asks the selected model (`destination.ts:25`, `session/composer/controller.ts:79`); neither
    /// for a model the server doesn't list.
    pub fn attachment_input(&self, m: &ModelRef) -> AttachmentInput {
        let models = &self.catalog.models;
        let mut image = false;
        let mut pdf = false;
        for x in models {
            if x.id == m.id && x.provider == m.provider {
                image |= x.inputs.supports_image();
                pdf |= x.inputs.supports_pdf();
            }
        }
        AttachmentInput { image, pdf }
    }

    /// The standard catalog key (`provider:base_id`) standing in for `key` when `key` is a speed variant.
    pub fn standard_key(&self, key: &str) -> String {
        if let Some(sp) = self.catalog.models.speed(key)
            && let Some((prov, _)) = key.split_once(':')
            && let Some(base) = self.catalog.models.find_ref(prov, &sp.base)
        {
            return base.key.to_string();
        }
        key.to_owned()
    }

    /// The speed ID `key` runs at, or `None` for its standard speed.
    pub fn speed_of(&self, key: &str) -> Option<&str> {
        let sp = self.catalog.models.speed(key)?;
        let (prov, _) = key.split_once(':')?;
        self.catalog.models.find_ref(prov, &sp.base)?;
        Some(sp.id.as_str())
    }

    /// Non-standard speeds offered for `key` (and its base model), with price factor and promotion.
    pub fn speeds_for(&self, key: &str) -> Vec<presets::Speed> {
        let base_key = self.standard_key(key);
        let base_cost = self.catalog.input_costs.get(&base_key).copied().filter(|&c| c > 0.0);
        self.catalog.models.speeds_for_base(&base_key).into_iter().filter_map(|item| {
            let sp = self.catalog.models.speed(&item.key)?;
            let factor = base_cost.zip(self.catalog.input_costs.get(item.key.as_ref()).copied().filter(|&c| c > 0.0)).map(|(b, c)| c / b);
            Some(presets::Speed { id: sp.id.clone(), faster: sp.faster, factor, promotion: self.catalog.models.promotion(&item.key).cloned() })
        }).collect()
    }

    /// Resolves `key` at `speed` (`None` for standard) to its catalog `provider:id` key.
    pub fn speed_model_key(&self, key: &str, speed: Option<&str>) -> Option<String> {
        let base_key = self.standard_key(key);
        let Some(target) = speed else { return Some(base_key); };
        self.catalog.models.speeds_for_base(&base_key).into_iter()
            .find(|item| self.catalog.models.speed(&item.key).is_some_and(|sp| sp.id == target))
            .map(|item| item.key.to_string())
    }

    /// Applies the speed last remembered for `key` when `key` itself is not a speed variant.
    pub fn remembered_speed_key(&self, key: &str) -> String {
        if self.speed_of(key).is_some() { return key.to_owned(); }
        self.prefs.speed(key).and_then(|sp| self.speed_model_key(key, Some(sp))).unwrap_or_else(|| key.to_owned())
    }

    /// Speed a favorite was originally starred at (for legacy speed-variant favorites).
    pub fn favorite_speed(&self, std_key: &str) -> Option<String> {
        self.prefs.favorites.iter().find(|k| self.standard_key(k) == std_key)
            .and_then(|saved| self.speed_of(saved)).map(str::to_owned)
    }

    pub fn model_name(&self, m: &ModelRef) -> String {
        let std_key = self.standard_key(&m.key());
        self.catalog.models.find_key(&std_key).map_or_else(|| m.display(), |x| x.name.clone())
    }

    /// The provider before the model's name in the composer (`composerProviderName`): its
    /// name, or its id when the server doesn't name it; none for OpenCode's own models.
    pub fn provider_label(&self, m: &ModelRef) -> Option<String> {
        if m.provider.is_empty() || m.provider == "opencode" {
            return None;
        }
        Some(self.catalog.providers.get(&m.provider).cloned().unwrap_or_else(|| m.provider.clone()))
    }
}

fn parse_providers_parts(
    providers: &Value,
) -> (HashMap<String, String>, Vec<String>, HashMap<String, String>) {
    let items = providers.as_array().map_or(&[][..], Vec::as_slice);
    let order = items.iter().filter_map(|p| p["id"].as_str()).map(str::to_owned).collect();
    let names = items.iter().filter_map(|p| {
        let (id, name) = (p["id"].as_str()?, p["name"].as_str()?);
        (!name.is_empty() && name != id).then(|| (id.to_owned(), name.to_owned()))
    }).collect();
    let integrations = items.iter().filter_map(|p| {
        let (id, integration) = (p["id"].as_str()?, p["integrationID"].as_str()?);
        (!integration.is_empty()).then(|| (id.to_owned(), integration.to_owned()))
    }).collect();
    (names, order, integrations)
}

fn tight_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    out.push_str(s);
    out
}

fn intern_group(cache: &mut HashMap<String, Arc<str>>, label: &str) -> Arc<str> {
    if let Some(shared) = cache.get(label) {
        return Arc::clone(shared);
    }
    let shared: Arc<str> = Arc::from(label);
    cache.insert(label.to_owned(), Arc::clone(&shared));
    shared
}

fn intern_model_groups(models: &mut [Model], names: &HashMap<String, String>) {
    let mut cache: HashMap<String, Arc<str>> = HashMap::with_capacity(names.len().max(8));
    for m in models {
        let label = names.get(&m.provider).map_or(m.provider.as_str(), String::as_str);
        m.group = intern_group(&mut cache, label);
    }
}

fn parse_model_list(models: &Value, names: &HashMap<String, String>, now: i64) -> Vec<Model> {
    let s = |v: &Value, key: &str| tight_string(v[key].as_str().unwrap_or(""));
    let listed: Vec<&Value> = models.as_array().into_iter().flatten()
        .filter(|v| v["enabled"].as_bool().unwrap_or(true) && v["status"].as_str() != Some("deprecated")).collect();
    let shown = shown_models(&listed, now);
    let mut groups: HashMap<String, Arc<str>> = HashMap::with_capacity(names.len().max(8));
    let mut variant_pool = Vec::new();
    listed.iter().map(|v| {
        let (id, provider) = (s(v, "id"), s(v, "providerID"));
        let key = format!("{provider}:{id}");
        let raw_name = v["name"].as_str().unwrap_or("");
        let latest = raw_name.contains("(latest)");
        let name = if latest { tight_string(raw_name.replace("(latest)", "").trim()) } else { tight_string(raw_name.trim()) };
        let group_label = names.get(&provider).map_or(provider.as_str(), String::as_str);
        let group = intern_group(&mut groups, group_label);
        let input = &v["capabilities"]["input"];
        let has_in = |kind: &str| input.as_array().map_or_else(|| input[kind].as_bool().unwrap_or(false), |list| list.iter().any(|x| x == kind));
        let variants = Model::intern_variants(
            &mut variant_pool,
            v["variants"].as_array().into_iter().flatten()
                .filter_map(|x| x["id"].as_str().or(x.as_str())).map(tight_string).collect(),
        );
        let hidden = !shown.contains(&key);
        Model {
            hidden,
            free: is_free(v),
            latest,
            paid: false,
            released: v["time"]["released"].as_f64().map_or(0, |r| r as i64),
            inputs: Model::inputs_from_flags(has_in("text"), has_in("image"), has_in("pdf"), has_in("audio"), has_in("video")),
            tools: v["capabilities"]["tools"].as_bool().unwrap_or(false),
            key: key.into_boxed_str(),
            id,
            group,
            provider,
            name,
            variants,
            is_speed: false,
        }
    }).collect()
}

fn is_builtin_agent(id: &str) -> bool {
    matches!(id, "build" | "plan")
}

fn parse_agents_parts(agents: &Value) -> (Vec<String>, HashMap<String, ModelRef>, bool) {
    let s = |v: &Value, key: &str| v[key].as_str().unwrap_or("").to_owned();
    let agents: Vec<&Value> = agents.as_array().into_iter().flatten()
        .filter(|a| a["mode"].as_str() != Some("subagent") && !a["hidden"].as_bool().unwrap_or(false)).collect();
    fn id_of(a: &Value) -> Option<&str> {
        a["id"].as_str().or_else(|| a["name"].as_str())
    }
    let list = agents.iter().copied().filter_map(id_of).map(str::to_owned).collect();
    let has_custom = agents.iter().any(|a| match a["native"].as_bool() {
        Some(native) => !native,
        None => id_of(a).is_some_and(|id| !is_builtin_agent(id)),
    });
    let agent_models = agents.iter().filter_map(|a| {
        let id = id_of(a)?;
        let m = &a["model"];
        let model = ModelRef { id: s(m, "id"), provider: s(m, "providerID"), variant: s(m, "variant") };
        (!model.id.is_empty()).then(|| (id.to_owned(), model))
    }).collect();
    (list, agent_models, has_custom)
}

fn parse_config_value(config: &Value) -> Option<ModelRef> {
    let list = config.as_array().or_else(|| config["data"].as_array());
    let last = list.into_iter().flatten().rfind(|e| e["type"] == "document" && !e["info"]["model"].is_null());
    last.map(|e| &e["info"]["model"]).and_then(|m| match m.as_str() {
        Some(s) => s.split_once('/').map(|(provider, id)| ModelRef { id: id.to_owned(), provider: provider.to_owned(), variant: String::new() }),
        None => Some(ModelRef {
            id: m["model"].as_str().unwrap_or("").to_owned(),
            provider: m["providerID"].as_str().unwrap_or("").to_owned(),
            variant: m["variant"].as_str().unwrap_or("").to_owned(),
        }),
    })
}

/// OpenCode's models that cost nothing (Desktop's `isFreeModel`): the untiered cost's input is 0.
fn is_free(m: &Value) -> bool {
    m["providerID"] == "opencode" && m["cost"].as_array().and_then(|c| c.iter().find(|c| c.get("tier").is_none()).or(c.first())).is_none_or(|c| c["input"].as_f64() == Some(0.0))
}

/// Desktop's default model list (`models.tsx:128-140` `visible`): each provider's newest model
/// in a family released in the last six months, OpenCode's free models, and models with no
/// release date. A search finds the rest. `time.released` 0 is no date
/// (`global-sync/utils.ts:122`), so a configured model the server knows no date for stays listed.
fn shown_models(models: &[&Value], now_ms: i64) -> HashSet<String> {
    const SIX_MONTHS: f64 = 6.0 * 30.436875 * 24.0 * 3600.0 * 1000.0;
    let key = |m: &Value| format!("{}:{}", m["providerID"].as_str().unwrap_or(""), m["id"].as_str().unwrap_or(""));
    let free = |m: &Value| is_free(m);
    let mut out = HashSet::new();
    let mut newest: HashMap<String, (i64, String)> = HashMap::new();
    for m in models {
        let Some(released) = m["time"]["released"].as_f64().filter(|r| *r != 0.0) else { out.insert(key(m)); continue };
        if free(m) { out.insert(key(m)); }
        if (now_ms as f64 - released).abs() >= SIX_MONTHS { continue; }
        let family = format!("{}/{}/{}", m["providerID"].as_str().unwrap_or(""), m["family"].as_str().unwrap_or(""), free(m));
        // A tie keeps the first listed.
        if newest.get(&family).is_none_or(|(t, _)| released as i64 > *t) {
            newest.insert(family, (released as i64, key(m)));
        }
    }
    out.extend(newest.into_values().map(|(_, k)| k));
    out
}
