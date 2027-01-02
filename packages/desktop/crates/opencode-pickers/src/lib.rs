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

#![forbid(unsafe_code)]

mod cache;
pub mod choices;
mod chrome;
pub mod dialog;
pub mod drawer;
pub mod effort;
pub mod flyout;
pub mod go_badge;
pub mod go_meter;
mod host;
pub mod hover;
mod items_cache;
pub mod knobs;
pub mod manage;
pub use opencode_ui::provider_mark as mark;
pub mod menu;
mod order;
mod parse_stream;
pub mod prefs;
pub mod presets;
pub mod provider_box;
pub use opencode_search::model_search as search;
mod shared;
pub mod view;
pub mod workspace;

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

pub use opencode_kit::model::{AttachmentInput, Model};
use opencode_kit::model::ModelRef;
use opencode_ui::popover::Highlight;
use rune::{TextEdit, Tracked};
use serde_json::Value;

pub use choices::{Choice, CommitTarget, DRAFT, SelectedEvent, SelectedKind, Selection, Selections};
pub use effort::Effort;
pub use flyout::EffortFlyout;
pub use go_meter::{GoMeterStatus, GoRow, GoUsage, GoWindow, GoWindowKind};
pub use host::PickerHost;
pub use hover::ModelHover;
pub use items_cache::{PickerItems, PickerItemsIntoIter};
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

#[derive(Clone, Default)]
pub struct Item {
    pub key: String,
    pub label: String,
    /// The group's identity, which keeps its rows under one header: a provider's id, or
    /// Favorites and Recent.
    pub group: String,
    /// What the header says where that differs from the identity: a provider's name.
    pub heading: String,
    /// Faint after the label: a model's id where another model of its provider has the same name,
    /// and its provider in Favorites and Recent.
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
    /// Each agent's configured model (`/api/agent`'s `model`), which it switches to when picked.
    pub agent_models: SharedAgentModels,
    /// Whether an authoritative live `/api/model` response has installed into this catalog at
    /// least once (remains `false` for the provisional 16-model startup snapshot so fast sends and
    /// labels never falsely treat uncached models as unavailable before the server answers).
    pub(crate) models_loaded: bool,
    /// Whether the active directory's provider/model catalogs are currently refreshing or the
    /// server link is not online, so uncached models keep their display name instead of flashing
    /// `{{model}} (unavailable)`.
    pub(crate) catalog_settling: bool,
    /// Per-server bounded LRU of pre-parsed catalog slices keyed by `content_id`.
    pub(crate) cache: cache::ParsedCache,
}

pub struct Target {
    pub scope: String,
    pub selection: Selection,
}

/// Window-scoped composer picker UI state (open overlay, highlight, picks, hover, prefs).
#[derive(Default)]
pub struct PickersState {
    /// The non-routed composer that opened this overlay, cleared on close.
    pub target: Option<Box<Target>>,
    /// Open popover menu from the model picker's OpenCode header (Account switcher or Go usage).
    pub header_menu: workspace::HeaderMenu,
    /// Explicit state machine for the open overlay (`Closed | Model | Menu`).
    pub menu: menu::State,
    /// Optional provider id restricting the open model dialog (`DialogSelectModel provider="..."`,
    /// `opencode#69823`). Cleared on close and normal opens.
    pub provider_filter: Option<String>,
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
    /// Saved presets for the model preset menu (`model.presets`).
    pub presets_store: ModelPresetsStore,
    /// Manage models, while it's open.
    pub manage: Option<manage::Manage>,
    /// Provider groups folded shut in the narrow/mobile model picker drawer (cleared on close).
    pub collapsed_providers: HashSet<String>,
    /// A hand on the narrow/mobile picker drawer's handle ([`opencode_ui::sheet::Pull`]).
    pub drawer_pull: opencode_ui::sheet::Pull,
    /// Memoized model-picker items (`Rc<[Item]>`), cleared on close so zero bytes stay retained.
    pub(crate) items_cache: items_cache::ModelItemsCache,
}

/// Per-server [`PickerCatalog`], live search input, ephemeral preset-menu state, and window-scoped
/// [`PickersState`], split into separate [`Tracked`] cells so per-server checkout swaps trade
/// [`Self::catalog`] with `std::mem::swap`, and rapid search edits or preset-menu updates only bump
/// [`Self::search`] or [`Self::preset_menu`] without invalidating [`PickersState`] readers.
#[derive(Default)]
pub struct Pickers {
    /// Server-scoped catalog swapped whole-cell across server checkouts.
    pub catalog: Tracked<PickerCatalog>,
    /// Live search query for the open model picker or preset menu.
    pub search: Tracked<TextEdit>,
    /// Open state of the model preset menu.
    pub preset_menu: Tracked<presets::state::PresetMenuState>,
    /// The details card beside the preset menu, in a cell of its own: the pointer crossing rows
    /// changes it, and the list doesn't read it.
    pub preset_details: Tracked<presets::details::Card>,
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

/// Formats `"{provider}:{id}"` on the stack without allocating when `<= 128` bytes; falls back
/// to a heap `String` for keys exceeding 128 bytes.
#[inline]
fn with_model_key<R>(provider: &str, id: &str, f: impl FnOnce(&str) -> R) -> R {
    let len = provider.len() + 1 + id.len();
    if len <= 128 {
        let mut buf = [0u8; 128];
        buf[..provider.len()].copy_from_slice(provider.as_bytes());
        buf[provider.len()] = b':';
        buf[provider.len() + 1..len].copy_from_slice(id.as_bytes());
        if let Ok(key) = std::str::from_utf8(&buf[..len]) {
            return f(key);
        }
    }
    let mut owned = String::with_capacity(len);
    owned.push_str(provider);
    owned.push(':');
    owned.push_str(id);
    f(&owned)
}

#[inline]
pub(crate) fn model_key_eq(m: &ModelRef, key: &str) -> bool {
    key.len() == m.provider.len() + 1 + m.id.len()
        && key.as_bytes()[m.provider.len()] == b':'
        && key.starts_with(m.provider.as_str())
        && key.ends_with(m.id.as_str())
}

fn wall_ms() -> i64 {
    // opencode-pickers does not depend on opencode-platform; rune::time::SystemTime is wasm32-safe for model release age checks.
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

    /// Clears the cached local switch for `session` once the server reports its durable model
    /// (`packages/app/src/composer/submit.ts` `clearSwitchedModel`).
    pub fn clear_switched(&mut self, session: &str) {
        if Tracked::untracked(&self.state).last_switched.contains_key(session) {
            self.last_switched.remove(session);
        }
    }

    /// Resolves the effective effort variant matching [`PickerHost::with_inherited`] as a borrowed
    /// slice (zero-allocation when `"{provider}:{id}"` is `<= 128` bytes; falls back to a heap
    /// `String` via `with_model_key` for longer keys).
    pub fn resolve_variant_ref<'a>(
        &'a self,
        agent: &str,
        provider: &str,
        id: &str,
        variant: &'a str,
        effort: Effort,
        uses_presets: impl FnOnce() -> bool,
    ) -> &'a str {
        let mut variant = if effort == Effort::Inherited {
            with_model_key(provider, id, |key| self.inherited_effort_ref(agent, key))
        } else {
            variant
        };
        if opencode_kit::model::is_default_effort(variant)
            && uses_presets()
            && let Some(level) = self.catalog.models.find_ref(provider, id).and_then(|m| m.starting_effort())
        {
            variant = level;
        }
        variant
    }

    /// Resolves `pick` with its model's inherited effort when none was explicitly chosen.
    pub fn resolve_selection(&self, mut pick: Selection) -> Selection {
        if pick.effort == Effort::Inherited {
            pick.model.variant = self.inherited_effort(&pick.agent, &pick.model.key());
        }
        pick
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

    pub(crate) fn toggle_favorite_key(&mut self, key: &str) {
        let std_key = self.standard_key(key);
        let map: HashMap<String, String> = self.prefs.favorites.iter().map(|k| (k.clone(), self.standard_key(k))).collect();
        self.prefs.toggle_favorite_standard(&std_key, |k| map.get(k).cloned().unwrap_or_else(|| k.to_owned()));
    }

    /// Which picker overlay is currently open (`None` when `State::Closed`).
    pub fn open(&self) -> Option<Kind> {
        self.menu.kind()
    }

    /// True when the picker overlay and its transient close-reset fields are already cleared,
    /// checked untracked so no-op `close_picker` calls (e.g. on tab switch) skip `Tracked` bumps
    /// and `model_prefs::ensure_loaded`.
    pub(crate) fn is_closed_clean(&self) -> bool {
        let st = Tracked::untracked(&self.state);
        let search = Tracked::untracked(&self.search);
        matches!(st.menu, menu::State::Closed)
            && st.target.is_none()
            && st.provider_filter.is_none()
            && st.collapsed_providers.is_empty()
            && st.collapsed_providers.capacity() == 0
            && matches!(st.drawer_pull, opencode_ui::sheet::Pull::Rest)
            && !st.header_menu.is_open()
            && !search.focused
            && !search.is_composing()
    }

    pub fn load(&mut self, fixture: &Value) {
        {
            let cat = &mut *self.catalog;
            cat.cache = cache::ParsedCache::default();
            let parsed = parse_stream::parse_fixture_models_value(&fixture["models"]);
            cat.set_models_arc(Arc::new(parsed));
        }
        // A fixture may name its providers too, as the server's `/api/provider` does.
        self.load_providers(&fixture["providers"]);
        let (agents, agent_models) = parse_stream::parse_fixture_agents_value(&fixture["agents"]);
        let cat = &mut *self.catalog;
        cat.set_agents_arc(Arc::new(shared::ParsedAgents { agents, agent_models }));
    }

    /// The server's `/api/provider`: the name a model's group header says, where `/api/model`
    /// only names the provider by id. A provider the list leaves out, or names as its id, keeps
    /// its id; the groups stay keyed by the id. A list that names nothing leaves
    /// the headers as they are, and a fixture may give one too.
    pub fn load_providers(&mut self, providers: &Value) {
        let (names, order, integrations) = parse_stream::parse_providers_value(providers);
        self.install_uncached_providers(names, order, integrations);
    }

    pub(crate) fn install_uncached_providers(
        &mut self,
        names: HashMap<String, String>,
        order: Box<[String]>,
        integrations: HashMap<String, String>,
    ) {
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
        self.catalog.models_loaded = true;
        self.load_agents(agents);
    }

    pub fn load_models(&mut self, models: &Value) {
        let now = wall_ms();
        let cat = &mut *self.catalog;
        let p_cid = cat.cache.active_providers;
        let parsed = parse_stream::parse_models_value(models, &cat.providers, now, p_cid);
        cat.set_models_arc(Arc::new(parsed));
        cat.cache.active_models = 0;
        cat.cache.active_models_providers = p_cid;
    }

    pub fn load_agents(&mut self, agents: &Value) {
        let (agents, agent_models) = parse_stream::parse_agents_value(agents);
        let cat = &mut *self.catalog;
        cat.set_agents_arc(Arc::new(shared::ParsedAgents { agents, agent_models }));
        cat.cache.active_agents = 0;
    }

    /// The server's `/api/config` documents: the last that names a `model` decides, as
    /// "provider/model" or `{ providerID, model, variant }` (`configured.ts`).
    pub fn load_config(&mut self, config: &Value) {
        let configured = parse_stream::parse_config_value(config);
        let cat = &mut *self.catalog;
        cat.configured = configured;
        cat.cache.active_config = 0;
    }

    /// Whether any connected provider beyond keyless free OpenCode Zen models is available
    /// (`providers/catalog/providers.ts:96-109`).
    pub fn has_paid_provider(&self) -> bool {
        let cat = &*self.catalog;
        if cat.provider_order.is_empty() {
            return cat.models.has_any_paid();
        }
        cat.provider_order.iter().any(|id| id != "opencode")
            || cat.models.has_non_free_for_provider("opencode")
    }

    /// Desktop's model when neither the session nor its agent names one (`selection.tsx:366-404`):
    /// the configured model, else the most recent pick, else the first model of the first
    /// connected provider (preferring non-speed entries), each only while a connected provider
    /// lists it, with its remembered speed applied.
    pub fn fallback_model(&self) -> Option<ModelRef> {
        self.fallback_model_ref().map(|(provider, id, variant)| ModelRef {
            id: id.to_owned(),
            provider: provider.to_owned(),
            variant: variant.to_owned(),
        })
    }

    /// Borrowed `(provider, id, variant)` form of [`Self::fallback_model`] (zero-allocation when
    /// `"{provider}:{id}"` is `<= 128` bytes; falls back to a heap `String` via `with_model_key`
    /// for longer keys).
    pub fn fallback_model_ref(&self) -> Option<(&str, &str, &str)> {
        fn pick(m: &Model) -> (&str, &str, &str) {
            (m.provider(), m.id(), "")
        }
        let cat = &*self.catalog;
        let connected = |provider: &str| cat.provider_order.is_empty() || cat.provider_order.iter().any(|p| p == provider);
        let configured = cat
            .configured
            .as_ref()
            .filter(|c| connected(&c.provider) && cat.models.find_first_ref(&c.provider, &c.id).is_some())
            .map(|c| (c.provider.as_str(), c.id.as_str(), c.variant.as_str()));
        configured
            .or_else(|| {
                self.prefs
                    .recent
                    .iter()
                    .find_map(|k| {
                        let std_key = self.standard_key_ref(k);
                        cat.models.find_key(std_key).filter(|m| connected(m.provider()))
                    })
                    .map(pick)
            })
            .or_else(|| match cat.provider_order.is_empty() {
                true => cat.models.iter().find(|m| !m.is_speed()).or_else(|| cat.models.first()).map(pick),
                false => cat.provider_order.iter().find_map(|p| cat.models.first_for_provider(p.as_str())).map(pick),
            })
            .map(|(provider, id, variant)| {
                let (provider, id) = self.remembered_speed_parts(provider, id);
                (provider, id, variant)
            })
    }

    /// Lights the row `key` (Desktop's `list.setActive`).
    pub fn activate(&mut self, key: String) {
        self.active.set(key);
    }

    /// The pointer moved onto row `key` (`list-machine.ts` `pointer.move`).
    pub fn point(&mut self, key: String) {
        self.active.step(opencode_ui::popover::HighlightEvent::Pointer(key));
    }

    /// The search's text changed: a new query lights its first row (`list-machine.ts`
    /// `query.change`, whose answer opens on `keys[0]`).
    pub fn query_changed(&mut self) {
        self.active.step(opencode_ui::popover::HighlightEvent::QueryChanged);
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
        self.prefs.visibility(&m.key).unwrap_or(!m.hidden())
    }

    /// Whether a default-collapsed model (`!visible(m)`) may still be discovered by an explicit
    /// picker search: only active catalog models not explicitly hidden in Manage models.
    pub(crate) fn discoverable_in_search(&self, m: &Model) -> bool {
        !m.is_speed() && m.hidden() && self.prefs.visibility(&m.key).is_none()
    }

    /// What the selected model reads itself (Desktop's `composer/attachments/destination.ts`).
    pub fn attachment_input(&self, m: &ModelRef) -> AttachmentInput {
        self.attachment_input_for_server(m, None)
    }

    /// A live server must also support the provider's audio protocol.
    pub fn attachment_input_for_server(&self, m: &ModelRef, version: Option<&str>) -> AttachmentInput {
        let mut image = false;
        let mut pdf = false;
        let mut audio = false;
        self.catalog.models.for_each_ref(&m.provider, &m.id, |x| {
            image |= x.inputs.supports_image();
            pdf |= x.inputs.supports_pdf();
            audio |= x.supports_audio_on(version);
        });
        AttachmentInput { image, pdf, audio }
    }

    /// Borrowed form of [`Self::standard_key`] with zero heap allocations.
    pub(crate) fn standard_key_ref<'a>(&'a self, key: &'a str) -> &'a str {
        if let Some(sp) = self.catalog.models.speed(key)
            && let Some((prov, _)) = key.split_once(':')
            && let Some(base) = self.catalog.models.find_ref(prov, &sp.base)
        {
            return &base.key;
        }
        key
    }

    /// The standard catalog key (`provider:base_id`) standing in for `key` when `key` is a speed variant.
    pub fn standard_key(&self, key: &str) -> String {
        self.standard_key_ref(key).to_owned()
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

    /// Borrowed `(provider, id)` form of [`Self::with_remembered_speed`] (zero-allocation when
    /// `"{provider}:{id}"` is `<= 128` bytes; falls back to a heap `String` via `with_model_key`
    /// for longer keys).
    pub fn remembered_speed_parts<'a>(&'a self, provider: &'a str, id: &'a str) -> (&'a str, &'a str) {
        let model = with_model_key(provider, id, |key| {
            if self.speed_of(key).is_some() {
                return self.catalog.models.find_key(key);
            }
            if let Some(target) = self.prefs.speed(key) {
                let base_key = self.standard_key_ref(key);
                if let Some(found) = self
                    .catalog
                    .models
                    .speed_indices_for_base(base_key)
                    .iter()
                    .filter_map(|&i| self.catalog.models.get(i as usize))
                    .find(|item| self.catalog.models.speed(&item.key).is_some_and(|sp| sp.id == target))
                {
                    return self.catalog.models.find_key(&found.key);
                }
            }
            self.catalog.models.find_key(key)
        });
        match model {
            Some(m) => (m.provider(), m.id()),
            None => (provider, id),
        }
    }

    /// Applies the speed last remembered for `model` when `model` itself is not a speed variant,
    /// preserving `model.variant`.
    pub fn with_remembered_speed(&self, mut model: ModelRef) -> ModelRef {
        let resolved = self.remembered_speed_key(&model.key());
        if let Some(m) = self.catalog.models.find_key(&resolved) {
            m.id().clone_into(&mut model.id);
            m.provider().clone_into(&mut model.provider);
        }
        model
    }

    /// Speed a favorite was originally starred at (for legacy speed-variant favorites).
    pub fn favorite_speed(&self, std_key: &str) -> Option<String> {
        self.prefs.favorites.iter().find(|k| self.standard_key_ref(k) == std_key)
            .and_then(|saved| self.speed_of(saved)).map(str::to_owned)
    }

    /// Whether an authoritative live `/api/model` response has installed into this catalog.
    #[inline]
    pub fn models_loaded(&self) -> bool {
        self.catalog.models_loaded
    }

    /// Whether the active directory's provider/model catalogs are currently refreshing or the
    /// server link is not online.
    #[inline]
    pub fn catalog_settling(&self) -> bool {
        self.catalog.catalog_settling
    }

    /// Updates `catalog_settling` only when the value flips so steady frames skip `Tracked` bumps.
    pub fn set_catalog_settling(&mut self, settling: bool) {
        if self.catalog_untracked().catalog_settling != settling {
            self.catalog.catalog_settling = settling;
        }
    }

    /// Whether `m` is currently listed in the loaded catalog for a connected provider.
    pub fn is_model_available(&self, m: &ModelRef) -> bool {
        if m.id.is_empty() || m.provider.is_empty() {
            return false;
        }
        let cat = &*self.catalog;
        let connected = cat.provider_order.is_empty() || cat.provider_order.iter().any(|p| p == m.provider.as_str());
        connected && cat.models.find_ref(&m.provider, &m.id).is_some()
    }

    /// Display label for `m` (`packages/app/src/composer/composer.tsx:72-78`): `"Select model"`
    /// when empty, its catalog name when available, `"<id> (unavailable)"` once the catalog has
    /// loaded and settled without it, or a formatted fallback while loading/reconnecting.
    pub fn model_name(&self, m: &ModelRef) -> String {
        if m.id.is_empty() {
            return opencode_i18n::t!("dialog.model.select.title").to_owned();
        }
        let cat = &*self.catalog;
        let connected = cat.provider_order.is_empty()
            || cat.provider_order.iter().any(|p| p == m.provider.as_str());
        if (connected || cat.catalog_settling)
            && let Some(x) = with_model_key(&m.provider, &m.id, |k| cat.models.find_key(self.standard_key_ref(k)))
        {
            return x.name.to_string();
        }
        if cat.models_loaded && !cat.catalog_settling {
            return opencode_i18n::t!("dialog.model.unavailable", model = m.id);
        }
        m.display()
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

pub(crate) fn tight_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    out.push_str(s);
    out
}

pub(crate) fn intern_group<S: BuildHasher>(
    cache: &mut HashMap<String, opencode_kit::model::ModelGroupName, S>,
    label: &str,
) -> opencode_kit::model::ModelGroupName {
    if let Some(shared) = cache.get(label) {
        return shared.clone();
    }
    let shared = opencode_kit::model::ModelGroupName::new(label);
    cache.insert(label.to_owned(), shared.clone());
    shared
}

fn intern_model_groups(models: &mut [Model], names: &HashMap<String, String>) {
    let mut cache: HashMap<String, opencode_kit::model::ModelGroupName> =
        HashMap::with_capacity(names.len().max(8));
    for m in models {
        let label = names.get(m.provider()).map_or(m.provider(), String::as_str);
        m.group = intern_group(&mut cache, label);
    }
}
