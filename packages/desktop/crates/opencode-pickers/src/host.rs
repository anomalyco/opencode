//! What a host tells the pickers, and what they do with it: the selection, the lists, picking,
//! and the keys.

mod keys;
mod models;
mod selection;

use opencode_kit::model::{ModelRef, capitalize, effort_label};
use opencode_ui::palette::Pal;
use opencode_ui::popover::{self as pop, cycle};
use rune::{El, Ime, KeyEvent, Side, TextEdit, Tx};
use rune_knobs::Knobs;

use super::hover::ModelHover;
use super::{ADD_PROJECT_KEY, Effort, Item, Kind, ModelAction, PickerItems, Pickers, Selection, hover, menu};

pub(super) use models::cmp_provider_rank;

mod ops {
    use opencode_kit::model::ModelRef;
    use rune::{KeyEvent, TextEdit, Tx};

    use super::PickerHost;
    use crate::{
        EffortFlyout, Kind, ModelHover, PickerItems, Pickers, Selection, hover, menu, presets,
        workspace,
    };

    /// Dyn-compatible host boundary for outlined non-`El` helpers in `host`, `host::keys`, and
    /// `host::selection`.
    ///
    /// Kept inside a private submodule so `host` and its children reference `ops::HostOps` without
    /// bringing the trait into scope, avoiding `E0034` ambiguity with [`PickerHost`].
    pub(super) trait HostOps: 'static {
        fn pickers(&self) -> &Pickers;
        fn pickers_mut(&mut self) -> &mut Pickers;
        fn composer_edit_mut(&mut self) -> &mut TextEdit;
        fn selection(&self) -> Selection;
        /// Store `selection` in the secondary composer identified by `scope`.
        fn picker_commit_embedded(&mut self, scope: &str, selection: &Selection);
        fn picker_project_current(&self) -> String;
        fn picker_items(&self) -> PickerItems;
        fn picker_show_agent(&self) -> bool;
        fn picker_scope(&self) -> String;
        fn picker_draft(&self) -> bool;
        fn picker_running(&self) -> Option<Selection>;
        fn picker_fallback_model(&self) -> Option<ModelRef>;
        fn picker_changed(&mut self, scope: &str);
        fn commit_selection(&mut self, selected: Selection, kind: Kind);
        fn picker_uses_drawer(&self, kind: Kind) -> bool;
        fn picker_menu_scroll_key(&self) -> &'static str;
        fn picker_uses_presets(&self) -> bool;
        fn picker_agent_enabled(&self) -> bool;
        fn has_effort(&self) -> bool;
        fn picker_active(&self) -> Option<String>;
        fn step_effort(&mut self, key: &str, step: i64) -> bool;
        fn toggle_favorite(&mut self, key: &str, by_pointer: bool);
        fn apply_menu_effect(&mut self, effect: menu::Effect, tx: &mut Tx);
        fn open_picker_with(&mut self, kind: Kind, gesture: menu::Gesture, tx: &mut Tx);
        fn close_picker_with(&mut self, reason: menu::CloseReason, tx: &mut Tx);
        fn choose_picker_tx(&mut self, key: &str, tx: &mut Tx);
        fn cycle_picker(&mut self, kind: Kind, backwards: bool, tx: &mut Tx);
        fn picker_choose_project(&mut self, key: &str, tx: &mut Tx);
        fn preset_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool;
        fn header_menu_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool;
        fn flyout_event(&mut self, event: hover::machine::Event<'_>, tx: &mut Tx);
        fn model_list_keyed(&mut self);
        fn model_flyout_dismissed(&mut self, tx: &mut Tx);
        fn choose_effort(&mut self, key: &str, effort: &str, tx: &mut Tx);
    }

    const _: Option<&dyn HostOps> = None;

    impl<S: PickerHost> HostOps for S {
        fn pickers(&self) -> &Pickers { <S as PickerHost>::pickers(self) }
        fn pickers_mut(&mut self) -> &mut Pickers { <S as PickerHost>::pickers_mut(self) }
        fn composer_edit_mut(&mut self) -> &mut TextEdit { <S as PickerHost>::composer_edit_mut(self) }
        /// Forward `selection` only to the editor that opened this picker, identified by `scope`.
        fn picker_commit_embedded(&mut self, scope: &str, selection: &Selection) {
            <S as PickerHost>::picker_commit_embedded(self, scope, selection);
        }
        fn selection(&self) -> Selection { <S as PickerHost>::picker_selection(self) }
        fn picker_project_current(&self) -> String { <S as PickerHost>::picker_project_current(self) }
        fn picker_items(&self) -> PickerItems { <S as PickerHost>::picker_items(self) }
        fn picker_show_agent(&self) -> bool { <S as PickerHost>::picker_show_agent(self) }
        fn picker_scope(&self) -> String { <S as PickerHost>::picker_scope(self) }
        fn picker_draft(&self) -> bool { <S as PickerHost>::picker_draft(self) }
        fn picker_running(&self) -> Option<Selection> { <S as PickerHost>::picker_running(self) }
        fn picker_fallback_model(&self) -> Option<ModelRef> { <S as PickerHost>::picker_fallback_model(self) }
        fn picker_changed(&mut self, scope: &str) { <S as PickerHost>::picker_changed(self, scope); }
        fn commit_selection(&mut self, selected: Selection, kind: Kind) { <S as PickerHost>::commit_selection(self, selected, kind); }
        fn picker_uses_drawer(&self, kind: Kind) -> bool { <S as PickerHost>::picker_uses_drawer(self, kind) }
        fn picker_menu_scroll_key(&self) -> &'static str { <S as PickerHost>::picker_menu_scroll_key(self) }
        fn picker_uses_presets(&self) -> bool { <S as PickerHost>::picker_uses_presets(self) }
        fn picker_agent_enabled(&self) -> bool { <S as PickerHost>::picker_agent_enabled(self) }
        fn has_effort(&self) -> bool { <S as PickerHost>::has_effort(self) }
        fn picker_active(&self) -> Option<String> { <S as PickerHost>::picker_active(self) }
        fn step_effort(&mut self, key: &str, step: i64) -> bool { <S as PickerHost>::step_effort(self, key, step) }
        fn toggle_favorite(&mut self, key: &str, by_pointer: bool) { <S as PickerHost>::toggle_favorite(self, key, by_pointer); }
        fn apply_menu_effect(&mut self, effect: menu::Effect, tx: &mut Tx) { <S as PickerHost>::apply_menu_effect(self, effect, tx); }
        fn open_picker_with(&mut self, kind: Kind, gesture: menu::Gesture, tx: &mut Tx) { <S as PickerHost>::open_picker_with(self, kind, gesture, tx); }
        fn close_picker_with(&mut self, reason: menu::CloseReason, tx: &mut Tx) { <S as PickerHost>::close_picker_with(self, reason, tx); }
        fn choose_picker_tx(&mut self, key: &str, tx: &mut Tx) { <S as PickerHost>::choose_picker_tx(self, key, tx); }
        fn cycle_picker(&mut self, kind: Kind, backwards: bool, tx: &mut Tx) { <S as PickerHost>::cycle_picker(self, kind, backwards, tx); }
        fn picker_choose_project(&mut self, key: &str, tx: &mut Tx) { <S as PickerHost>::picker_choose_project(self, key, tx); }
        fn preset_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool { presets::keys::handle(self, ev, tx) }
        fn header_menu_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool { workspace::header_menu_key(self, ev, tx) }
        fn flyout_event(&mut self, event: hover::machine::Event<'_>, tx: &mut Tx) { <S as ModelHover>::flyout_event(self, event, tx); }
        fn model_list_keyed(&mut self) { <S as ModelHover>::model_list_keyed(self); }
        fn model_flyout_dismissed(&mut self, tx: &mut Tx) { <S as ModelHover>::model_flyout_dismissed(self, tx); }
        fn choose_effort(&mut self, key: &str, effort: &str, tx: &mut Tx) { <S as EffortFlyout>::choose_effort(self, key, effort, tx); }
    }
}

#[inline(never)]
fn picker_current_ops(s: &dyn ops::HostOps, kind: Kind) -> String {
    let sel = s.selection();
    match kind {
        Kind::Model => sel.model.key(),
        Kind::Agent => sel.agent,
        Kind::Effort => if sel.model.variant.is_empty() { "default".into() } else { sel.model.variant },
        Kind::Speed => s.pickers().speed_of(&sel.model.key()).unwrap_or("standard").to_owned(),
        Kind::Project => s.picker_project_current(),
    }
}

/// Whether a model item is currently shown inside the narrow/mobile model picker drawer
/// (which omits Favorites/Recent and hides models under collapsed providers while not searching).
pub(super) fn drawer_item_visible(pk: &Pickers, item: &Item) -> bool {
    if item.group == crate::FAVORITES || item.group == crate::RECENT {
        return false;
    }
    !pk.search.text.trim().is_empty() || !pk.collapsed_providers.contains(&item.group)
}

#[inline(never)]
fn picker_active_ops(s: &dyn ops::HostOps) -> Option<String> {
    let items = s.picker_items();
    let pk = s.pickers();
    if pk.open() == Some(Kind::Model) {
        if s.picker_uses_drawer(Kind::Model) {
            pk.active.resolve(items.iter().filter(|i| drawer_item_visible(pk, i)).map(|i| i.key.as_str()))
        } else {
            pk.active.resolve(items.iter().map(|i| i.key.as_str()))
        }
    } else {
        pk.menu.menu_active().filter(|k| items.iter().any(|i| i.key == *k)).map(str::to_owned)
    }
}

#[inline(never)]
fn apply_menu_effect_ops(s: &mut dyn ops::HostOps, effect: menu::Effect, tx: &mut Tx) {
    match effect {
        menu::Effect::None => {}
        menu::Effect::FocusModelSearch => {
            s.pickers_mut().search.focused = true;
            if s.pickers().embedded_scope().is_none() { s.composer_edit_mut().focused = false; }
        }
        menu::Effect::Focus { key, ring, scroll_option } => {
            if s.pickers().embedded_scope().is_none() { s.composer_edit_mut().focused = false; }
            if let Some(opt) = scroll_option { tx.scroll_into_view_in(s.picker_menu_scroll_key(), format!("option-{opt}")); }
            tx.focus(key, ring);
        }
        menu::Effect::ReturnTrigger { key, ring } => {
            if key == Kind::Agent.key() && !s.picker_show_agent() {
                s.composer_edit_mut().focused = true;
            } else {
                if s.pickers().embedded_scope().is_none() { s.composer_edit_mut().focused = false; }
                tx.return_focus(key, ring);
            }
        }
        menu::Effect::ReturnEmbedded { key, ring } => tx.return_focus(key, ring),
        menu::Effect::FocusComposer => s.composer_edit_mut().focused = true,
        menu::Effect::LeaveFocus => s.composer_edit_mut().focused = false,
    }
}

/// Host hooks for the agent, model and effort pickers. The provided methods are the pickers'
/// behaviour; a host overrides only the hooks above them.
pub trait PickerHost: Sized + 'static {
    fn knobs(&self) -> &Knobs;
    fn composer_edit_mut(&mut self) -> &mut TextEdit;
    /// The host renders the touch actions below the window, independently of the editor.
    fn picker_docked_actions(&self) -> bool { false }
    /// The host's localized budget label and whether the model has reached its cap.
    fn model_budget(&self, _key: &str) -> Option<(String, bool)> { None }
    /// Remaining budget in US dollars for `key` (`provider:id`), for the composer model trigger badge (`opencode#66845`).
    fn model_budget_left(&self, _key: &str) -> Option<f64> { None }
    /// OpenCode workspace header data (active sign-in accounts, Go badge, Go usage meter) for the
    /// model picker (`opencode#66848`, `opencode#66849`).
    fn picker_workspace_header(&self) -> Option<super::WorkspaceHeaderInfo> { None }
    /// Switches the active OpenCode account from the model picker's account menu (`opencode#66848`).
    fn picker_activate_account(&mut self, _account_id: &str, _label: &str, _tx: &mut Tx) {}
    /// Opens Connect for OpenCode from the model picker (`accounts == false`: Add account;
    /// `accounts == true`: Manage accounts, `opencode#66848`).
    fn picker_connect_opencode(&mut self, _accounts: bool, _tx: &mut Tx) {}
    /// Opens the Usage dialog from the Go usage meter popover (`opencode#66849`).
    fn picker_view_usage(&mut self, _tx: &mut Tx) {}
    /// Current wall-clock timestamp in Unix milliseconds (for formatting Go usage reset countdowns).
    fn picker_now_ms(&self) -> i64 { super::wall_ms() }
    fn pickers(&self) -> &Pickers;
    fn pickers_mut(&mut self) -> &mut Pickers;

    /// Where picks are kept: the open session's id, a new session's draft's own id, or "draft".
    fn picker_scope(&self) -> String;
    /// A new session, which starts with what the toolbar shows.
    fn picker_draft(&self) -> bool { false }
    /// What the server last said the open session runs with (either part may be empty).
    fn picker_running(&self) -> Option<Selection>;
    /// Whether the open session has a staged revert (`packages/app/src/composer/submit.ts`
    /// `applySelection`: committing a revert can move the session's model, so it must be re-applied).
    fn picker_reverted(&self) -> bool { false }
    /// The model when neither the session nor its agent names one.
    fn picker_fallback_model(&self) -> Option<ModelRef> { None }
    /// On a subagent's page: its session id and what it runs with. A reply to it always names
    /// its agent and model, so it carries on as itself.
    fn picker_subagent(&self) -> Option<(String, Selection)> { None }
    /// The picks kept for `scope` changed: a host that keeps them across a relaunch writes
    /// them (`selection-machine.ts` `persist.write`).
    fn picker_changed(&mut self, _scope: &str) {}
    /// Stores the full `selection` for the embedded composer identified by `scope`.
    /// Hosts that do not render embedded controls have no secondary draft to update.
    fn picker_commit_embedded(&mut self, _scope: &str, _selection: &Selection) {}
    /// Whether switching agents is enabled by host settings (`general.showCustomAgents`).
    fn picker_agent_enabled(&self) -> bool { true }
    /// Whether the toolbar shows the agent's picker (`packages/app/src/composer/model.ts`
    /// `agentOptions`, `packages/app/src/composer/editor/editor.tsx`): shown whenever agent
    /// switching is enabled and selectable agents are present (including `Build`), on a subagent
    /// page, or while the agent menu is already open.
    fn picker_show_agent(&self) -> bool {
        self.picker_subagent().is_some()
            || (self.picker_agent_enabled() && (!self.pickers().catalog.agents.is_empty()
                || self.pickers().menu.open_for(Kind::Agent, &menu::Target::Main)))
    }
    /// Whether `kind` opens as a bottom-sheet drawer instead of a desktop dialog or popover.
    /// Narrow viewports use drawers for all composer pickers (except projects); touch composers
    /// also open the agent picker in a drawer on wider viewports (`opencode#62332`).
    fn picker_uses_drawer(&self, kind: Kind) -> bool {
        kind != Kind::Project
            && (opencode_ui::style::narrow() || (kind == Kind::Agent && self.picker_docked_actions()))
    }
    /// Scroll viewport key for the open picker (`drawer::menu_scroll_key` when shown in a drawer).
    #[inline]
    fn picker_menu_scroll_key(&self) -> &'static str {
        match self.pickers().open() {
            Some(k) if self.picker_uses_drawer(k) => crate::drawer::menu_scroll_key(k),
            _ => "picker-scroll",
        }
    }
    /// A key the model search field doesn't use, for the host's own shortcuts.
    fn picker_search_key(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool { false }

    /// Called before reading or mutating model preferences (such as opening the model picker or
    /// directly cycling effort/speed) so hosts with deferred preference hydration can load first.
    fn picker_prepare_prefs(&mut self) {}
    /// Lets a live host refresh a partial list or notify plugins without delaying the dialog or its input.
    fn picker_model_opening(&mut self, _tx: &mut Tx) {}
    /// Lets a live host sync or retry the active workspace's agent catalog before listing agents.
    fn picker_agent_opening(&mut self, _tx: &mut Tx) {}

    /// The buttons beside the model search, in order: Manage models opens here; a host that can
    /// connect a provider puts Connect first.
    fn picker_model_actions(&self) -> Vec<ModelAction> { vec![ModelAction::Manage] }
    /// Connect was pressed; the list has closed.
    fn picker_model_action(&mut self, _action: ModelAction, _tx: &mut Tx) {}
    /// Opens the unpaid free-model dialog (`DialogSelectModelUnpaid`, `#64927`) when no paid
    /// provider is connected; returns `true` when the host handled the open.
    fn picker_open_unpaid(&mut self, _tx: &mut Tx) -> bool { false }
    /// Whether the model preset menu stands in for the model dialog (`opencode#69456`).
    fn picker_model_presets(&self) -> bool { false }
    /// Whether the open model overlay renders the preset popover rather than `DialogSelectModel`:
    /// provider-filtered opens (`opencode#69823`) always use the full searchable dialog.
    fn picker_uses_presets(&self) -> bool {
        self.picker_model_presets() && self.pickers().provider_filter.is_none()
    }
    /// Reveal the numbered shortcuts while the platform modifier is held.
    fn picker_number_hints(&self) -> bool { false }
    /// The side of its trigger the preset menu opens on: under a new session's composer, which
    /// sits high on its page with the room below it, and above the composer docked under a
    /// session.
    fn picker_presets_side(&self) -> Side { if self.picker_draft() { Side::Bottom } else { Side::Top } }
    /// A provider's mark beside its name in the narrow window's model drawer.
    fn picker_provider_mark(&self, _p: &Pal, _provider: &str) -> Option<El> { None }
    /// The project picker's rows (a host without one lists none).
    fn picker_projects(&self) -> Vec<Item> { Vec::new() }
    fn picker_project_current(&self) -> String { String::new() }
    fn picker_choose_project(&mut self, _key: &str, _tx: &mut Tx) {}
    fn picker_project_lead(&self, _p: &Pal, _key: &str, _label: &str) -> Option<El> { None }

    /// What the session runs with now: the agent and model the server last said, or for a new
    /// session the first agent with its configured model. A model the server did not name
    /// runs with the effort it inherits (`selection-machine.ts` `selectVariant`).
    fn durable(&self) -> Selection {
        let pk = self.pickers();
        let info = self.picker_running();
        let agent = pk.effective_agent(info.as_ref().map_or("", |i| i.agent.as_str()), self.picker_agent_enabled()).to_owned();
        if let Some(model) = info.map(|i| i.model).filter(|m| !m.id.is_empty()) {
            return self.with_inherited(Selection { model, agent, effort: Effort::Chosen });
        }
        let model = pk
            .catalog
            .agent_models
            .get(&agent)
            .filter(|m| !pk.models_loaded() || pk.is_model_available(m))
            .cloned()
            .map(|m| pk.with_remembered_speed(m))
            .or_else(|| self.picker_fallback_model())
            .unwrap_or_default();
        self.with_inherited(Selection { model, agent, effort: Effort::Inherited })
    }

    fn selection(&self) -> Selection {
        match self.pickers().selections.get(&self.picker_scope()) {
            Some(pick) => self.with_inherited(pick.clone()),
            None => self.durable(),
        }
    }

    /// Returns the selection being edited in the open picker. The routed toolbar and
    /// its outgoing prompts continue to use `selection()` even while another editor owns it.
    fn picker_selection(&self) -> Selection {
        match self.pickers().menu.target() {
            menu::Target::Main => self.selection(),
            menu::Target::Embedded { selection, .. } => selection.as_ref().clone(),
        }
    }

    /// `pick` with the effort its model inherits now, when it chose none: the saved effort
    /// and the configured one may have changed since it was kept (`composer/selection.ts`
    /// `variant.current`).
    fn with_inherited(&self, pick: Selection) -> Selection {
        let mut pick = self.pickers().resolve_selection(pick);
        // Only the Model favorites composer turns an implicit effort into a concrete choice.
        // The classic picker (including provider-filtered opens) keeps its Default entry.
        if opencode_kit::model::is_default_effort(&pick.model.variant)
            && self.picker_uses_presets()
            && let Some(level) = self.pickers().catalog.models.find_key(&pick.model.key()).and_then(|m| m.starting_effort())
        {
            level.clone_into(&mut pick.model.variant);
        }
        pick
    }

    /// What the next prompt switches the session to (`packages/app/src/composer/submit.ts`
    /// `applySelection`): compares the composer's displayed selection against what the server
    /// actually stores on the session (`picker_running`), never against client-side fallback
    /// defaults (`durable`). When the server session has no model pinned (`session.model = null`),
    /// differs from the composer, has a staged revert, or lags a recent switch from this client,
    /// the composer's selection goes out so the server pins and runs the exact model shown.
    fn picked_choice(&self) -> (Option<String>, Option<ModelRef>) {
        if let Some((id, info)) = self.picker_subagent() {
            let picked = self.pickers().selections.get(&id);
            let agent = picked.map(|p| p.agent.clone()).unwrap_or(info.agent);
            let model = picked.map(|p| p.model.clone()).unwrap_or(info.model);
            return (Some(agent).filter(|a| !a.is_empty()), Some(model).filter(|m| !m.id.is_empty()));
        }
        let scope = self.picker_scope();
        let draft = self.picker_draft();
        let pk = self.pickers();
        let has_override = pk.selections.get(&scope).is_some();
        let picked = self.selection();
        if draft {
            // Omit the client fallback before `/api/agent` lands so the server applies its
            // configured `default_agent` instead of pinning `build`
            // (`packages/app/src/providers/models/agent.ts:5-7`).
            let agent = (!picked.agent.is_empty() && (has_override || !pk.catalog.agents.is_empty())).then(|| picked.agent.clone());
            let model = (!picked.model.id.is_empty()).then(|| picked.model.clone());
            return (agent, model);
        }
        let running = self.picker_running();
        let running_agent = running.as_ref().map(|i| i.agent.as_str()).filter(|a| !a.is_empty());
        let running_model = running.as_ref().map(|i| &i.model).filter(|m| !m.id.is_empty());
        let agent = match running_agent {
            Some(cur) => (picked.agent != cur && !picked.agent.is_empty()).then(|| picked.agent.clone()),
            None => (!picked.agent.is_empty() && (has_override || !pk.catalog.agents.is_empty())).then(|| picked.agent.clone()),
        };
        // Nothing picked here: the session goes on with its own model and effort. The Model
        // favorites composer shows a session on its model's default effort at the model's
        // starting effort (`with_inherited`), which is only a label and never switches it.
        // A switch awaiting its `session.model.selected` echo (`last_switched`) is preserved when
        // nothing new is picked, while `model_matches` still compares against `running_model` so a
        // failed switch (where `last_switched` was recorded before acceptance) is retried.
        let switched = pk.last_switched.get(&scope);
        let wanted = match switched.or(running_model) {
            Some(cur) if !has_override => cur.clone(),
            _ => picked.model,
        };
        let model_matches = running_model.is_some_and(|cur| super::same_model(cur, &wanted));
        let lag = switched.is_some_and(|last| !super::same_model(last, &wanted));
        let model = (agent.is_some() || self.picker_reverted() || !model_matches || lag)
            .then_some(wanted)
            .filter(|m| !m.id.is_empty());
        (agent, model)
    }

    fn picker_items_for(&self, kind: Kind) -> PickerItems {
        self.picker_items_for_selection(kind, &self.picker_selection())
    }

    /// Lists options for `kind` using the incoming composer's `selection`, including
    /// when the menu has yet to open and needs its first or last keyboard entry.
    fn picker_items_for_selection(&self, kind: Kind, selection: &Selection) -> PickerItems {
        let pk = self.pickers();
        match kind {
            Kind::Model => pk.cached_model_items(
                &selection.model.provider,
                &selection.model.id,
                || models::model_items(pk, &selection.model.key()),
            ),
            Kind::Agent => PickerItems::from_vec(
                pk.catalog.agents.iter().map(|a| Item::new(a.clone(), capitalize(a))).collect(),
            ),
            Kind::Effort => {
                let variants = pk.catalog.models.find_first_ref(&selection.model.provider, &selection.model.id);
                if self.picker_uses_presets() {
                    let levels = variants.into_iter().flat_map(|m| m.effort_levels());
                    return PickerItems::from_vec(levels.map(|v| Item::new(v.to_owned(), effort_label(v))).collect());
                }
                PickerItems::from_vec(
                    std::iter::once(Item::new("default", opencode_i18n::t!("common.default")))
                        .chain(variants.into_iter().flat_map(|m| &m.variants).map(|v| Item::new(v.clone(), effort_label(v))))
                        .collect(),
                )
            }
            Kind::Speed => PickerItems::from_vec(
                super::presets::ordered_speeds(&pk.speeds_for(&selection.model.key()))
                    .into_iter()
                    .map(|sp| match sp {
                        None => Item::new("standard", opencode_i18n::t!("composer.speed.standard")),
                        Some(id) => Item::new(id.clone(), id),
                    })
                    .collect(),
            ),
            Kind::Project => PickerItems::from_vec(self.picker_projects()),
        }
    }

    fn picker_items(&self) -> PickerItems {
        self.pickers().open().map_or_else(PickerItems::empty, |kind| self.picker_items_for(kind))
    }

    /// The effort the model `key` would run with if picked now: "" for its default, or none
    /// when it has no efforts to choose.
    fn model_effort(&self, key: &str) -> Option<String> {
        let pk = self.pickers();
        let m = pk.catalog.models.find_first_key(key).filter(|m| !m.variants.is_empty())?;
        let s = self.picker_selection();
        // Speed variants share a row with their base model. The embedded draft's
        // effort for that row is independent of the saved model preference.
        let current = (s.model.id == m.id() && s.model.provider == m.provider())
            || (pk.embedded_scope().is_some() && pk.standard_key(&s.model.key()) == key);
        let effort = pk.staged.get(key).cloned()
            .or_else(|| current.then(|| s.model.variant.clone()))
            // Any other model's is the one it would inherit (`select-dialog.tsx` `variant`).
            .unwrap_or_else(|| pk.inherited_effort(&s.agent, &m.key));
        // A session can say "default" for no choice, as the effort trigger reads it.
        Some(if effort == "default" { String::new() } else { effort })
    }

    /// Moves the model `key`'s staged effort `step` along Default and its efforts; false when it
    /// has none.
    fn step_effort(&mut self, key: &str, step: i64) -> bool {
        let Some(now) = self.model_effort(key) else { return false };
        let Some(m) = self.pickers().catalog.models.find_first_key(key) else { return false };
        let options: Vec<String> = std::iter::once(String::new()).chain(m.variants.iter().cloned()).collect();
        let at = options.iter().position(|v| *v == now);
        let next = options[cycle(options.len(), at, step)].clone();
        self.pickers_mut().stage_effort(key, &next);
        true
    }

    /// Stars or unstars a model (⌘F on the highlighted row, or Favorite in its flyout).
    fn toggle_favorite(&mut self, key: &str, by_pointer: bool) {
        if self.pickers().embedded_scope().is_some() { return; }
        let pk = self.pickers_mut();
        pk.toggle_favorite_key(key);
        // The row moves between groups; the highlight goes with it, and typing still searches.
        // From the keys the list follows the row to its new place; a press in the flyout
        // leaves the list where it is, as a row the pointer lit is not scrolled to when the
        // list reorders (official `search-list.tsx` `setActive(key, "pointer")`, opencode#65649).
        if by_pointer { pk.point(key.to_owned()) } else { pk.activate(key.to_owned()) }
        let focused = pk.open() == Some(Kind::Model);
        pk.search.focused = focused;
    }

    /// Whether the selected model has an effort to choose: Desktop shows the picker (with
    /// "Default" for no choice) for any model that has variants.
    fn has_effort(&self) -> bool {
        let m = self.selection().model;
        self.pickers().catalog.models.find_first_ref(&m.provider, &m.id).is_some_and(|x| !x.variants.is_empty())
    }

    fn has_speeds(&self) -> bool { !self.pickers().speeds_for(&self.selection().model.key()).is_empty() }
    fn has_faster_speed(&self) -> bool { self.pickers().speeds_for(&self.selection().model.key()).iter().any(|sp| sp.faster) }
    fn current_speed(&self) -> Option<String> { self.pickers().speed_of(&self.selection().model.key()).map(str::to_owned) }
    fn toggle_fast_speed(&mut self) {
        let key = self.picker_selection().model.key();
        let speeds = self.pickers().speeds_for(&key);
        let next = if self.pickers().speed_of(&key).is_some() { Some("standard".to_owned()) } else { super::presets::toggle_speed(&speeds) };
        if let Some(id) = next { self.apply_selection_for(Kind::Speed, &id); }
    }

    #[inline]
    fn picker_current(&self, kind: Kind) -> String {
        picker_current_ops(self, kind)
    }

    #[inline]
    fn picker_active(&self) -> Option<String> {
        picker_active_ops(self)
    }

    #[inline]
    fn apply_menu_effect(&mut self, effect: menu::Effect, tx: &mut Tx) {
        apply_menu_effect_ops(self, effect, tx);
    }

    fn open_picker_with(&mut self, kind: Kind, gesture: menu::Gesture, tx: &mut Tx) {
        self.open_picker_for(menu::Target::Main, kind, gesture, tx);
    }

    /// Opens the `kind` picker for composer `target`. The initiating `gesture` sets
    /// keyboard entry and focus rings; `tx` carries focus and catalog refresh requests.
    fn open_picker_for(&mut self, target: menu::Target, kind: Kind, gesture: menu::Gesture, tx: &mut Tx) {
        if target.scope().is_some() && kind == Kind::Project { return; }
        if self.pickers().menu.open_for(kind, &target) {
            self.close_picker_with(menu::CloseReason::Escape, tx);
            return;
        }
        if self.pickers().open().is_some() && self.pickers().embedded_scope() != target.scope() {
            self.close_picker_with(menu::CloseReason::Replaced, tx);
        }
        self.picker_prepare_prefs();
        if kind == Kind::Model
            && target.scope().is_none()
            && !self.pickers().has_paid_provider()
            && self.picker_open_unpaid(tx)
        {
            return;
        }
        if kind == Kind::Agent {
            self.picker_agent_opening(tx);
        }
        let item_keys: Vec<String> = if menu::MenuKind::from_kind(kind).is_some() {
            let items = match &target {
                menu::Target::Main => self.picker_items_for(kind),
                menu::Target::Embedded { selection, .. } => self.picker_items_for_selection(kind, selection),
            };
            items.iter().map(|i| i.key.clone()).collect()
        } else {
            Vec::new()
        };
        let use_presets = self.picker_model_presets();
        let pk = self.pickers_mut();
        let was_filtered = pk.provider_filter.take().is_some();
        let eff = menu::step(&mut pk.menu, menu::Event::Open { target, kind, gesture, items: &item_keys });
        if was_filtered || pk.open() != Some(Kind::Model) || use_presets {
            pk.clear_items_cache();
        }
        *pk.search = TextEdit::new("");
        pk.search.focused = false;
        pk.staged.clear();
        pk.collapsed_providers.clear();
        pk.hover = hover::Hover::fresh();
        pk.header_menu.close();
        if pk.open() == Some(Kind::Model) {
            pk.active.clear();
        }
        self.apply_menu_effect(eff, tx);
        if kind == Kind::Model {
            self.picker_model_opening(tx);
            if self.picker_model_presets() {
                super::presets::actions::init_open(self);
            }
        }
        if self.pickers().open() == Some(Kind::Model) && !self.picker_model_presets()
            && let Some(key) = self.picker_active()
        {
            self.flyout_event(hover::machine::Event::Highlight { id: &key, option: None }, tx);
        }
    }

    fn open_picker(&mut self, kind: Kind) { self.open_picker_with(kind, menu::Gesture::Keyboard(menu::EntryFocus::First), &mut Tx::default()); }

    /// Opens `DialogSelectModel` filtered to `provider` (`DialogSelectModel provider="..."`,
    /// `opencode#69823`), bypassing the unpaid free-model dialog and preset popover.
    fn open_model_picker_for_provider(&mut self, provider: &str, tx: &mut Tx) {
        self.picker_prepare_prefs();
        if self.pickers().open().is_some() {
            self.close_picker_with(menu::CloseReason::Replaced, tx);
        }
        let pk = self.pickers_mut();
        pk.provider_filter = Some(provider.to_owned());
        pk.clear_items_cache();
        let eff = menu::step(
            &mut pk.menu,
            menu::Event::Open {
                target: menu::Target::Main,
                kind: Kind::Model,
                gesture: menu::Gesture::Keyboard(menu::EntryFocus::First),
                items: &[],
            },
        );
        *pk.search = TextEdit::new("");
        pk.search.focused = false;
        pk.staged.clear();
        pk.collapsed_providers.clear();
        pk.hover = hover::Hover::fresh();
        pk.header_menu.close();
        pk.active.clear();
        self.apply_menu_effect(eff, tx);
        self.picker_model_opening(tx);
        if self.pickers().open() == Some(Kind::Model)
            && let Some(key) = self.picker_active()
        {
            self.flyout_event(hover::machine::Event::Highlight { id: &key, option: None }, tx);
        }
        tx.instant();
    }

    fn close_picker_with(&mut self, reason: menu::CloseReason, tx: &mut Tx) {
        if self.pickers().is_closed_clean() {
            self.pickers().clear_items_cache();
            return;
        }
        let pk = self.pickers_mut();
        if pk.embedded_scope().is_some() {
            pk.staged.clear();
            pk.preset_menu.reset();
        }
        pk.clear_items_cache();
        let eff = {
            let st = &mut *pk.state;
            st.provider_filter = None;
            st.collapsed_providers.clear();
            st.collapsed_providers.shrink_to(0);
            let eff = menu::step(&mut st.menu, menu::Event::Close(reason));
            st.hover = hover::Hover::fresh();
            st.header_menu.close();
            eff
        };
        let search = &mut *pk.search;
        search.focused = false;
        search.cancel_composition();
        search.break_history_group();
        self.apply_menu_effect(eff, tx);
    }

    fn close_picker(&mut self, restore: bool) {
        self.close_picker_with(if restore { menu::CloseReason::Escape } else { menu::CloseReason::Replaced }, &mut Tx::default());
    }

    /// Dismisses only the picker belonging to `scope` when its composer is removed.
    /// Focus stays with the host rather than returning to a disappearing trigger.
    fn close_embedded_picker(&mut self, scope: &str) {
        if self.pickers().embedded_scope() == Some(scope) {
            self.close_picker(false);
        }
    }

    fn hover_picker_option(&mut self, key: String, tx: &mut Tx) {
        let eff = menu::step(&mut self.pickers_mut().menu, menu::Event::Hover(key));
        self.apply_menu_effect(eff, tx);
    }

    fn apply_selection_for(&mut self, kind: Kind, key: &str) -> bool {
        selection::apply(self, kind, key)
    }

    fn commit_selection(&mut self, selected: Selection, kind: Kind) {
        selection::commit(self, selected, kind);
    }

    fn choose_picker(&mut self, key: &str) { self.choose_picker_tx(key, &mut Tx::default()); }

    fn choose_picker_tx(&mut self, key: &str, tx: &mut Tx) {
        let Some(kind) = self.pickers().open() else { return };
        // Never accept a stale, filtered-out item or a non-option (including empty results).
        if !self.picker_items().iter().any(|i| i.key == key) { return; }
        if kind == Kind::Project {
            if key != ADD_PROJECT_KEY { self.close_picker_with(menu::CloseReason::Picked, tx); }
            self.picker_choose_project(key, tx);
            return;
        }
        if !self.apply_selection_for(kind, key) { return; }
        tx.color_motion(rune::Spring::NONE);
        self.close_picker_with(menu::CloseReason::Picked, tx);
    }

    /// A picker's keys. Opening it (unless it has an entrance to play) and moving in it land in
    /// the keystroke. (Not closing: an instant unmount of the focused search field drops the focus
    /// handed back to the composer.)
    fn picker_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let was = self.pickers().open();
        let used = keys::picker_keys(self, ev, tx);
        if used && self.pickers().open().is_some() {
            let open = self.pickers().open();
            if open == was || open == Some(Kind::Model) { tx.instant(); } else { pop::motion::opening(self.knobs(), tx); }
        } else if used && was.is_some() {
            // The trigger lets go of its open look at once, as Desktop's button-v2 has no transition.
            tx.color_motion(rune::Spring::NONE);
        }
        used
    }

    /// Routes app-level IME events to `#picker-search` while `#effort-flyout` holds focus (or
    /// while a composition that started there is still open).
    fn picker_ime(&mut self, ime: &Ime, tx: &mut Tx) -> bool {
        keys::picker_ime(self, ime, tx)
    }

    /// ⌘. and ⇧⌘D: the next (or previous) agent or variant, picked directly without opening the
    /// menu or moving keyboard focus (`composer/commands.tsx:152-160`).
    fn cycle_picker(&mut self, kind: Kind, backwards: bool, tx: &mut Tx) {
        self.picker_prepare_prefs();
        if kind == Kind::Agent {
            self.picker_agent_opening(tx);
        }
        let items = self.picker_items_for(kind);
        if items.is_empty() { return; }
        let cur = self.picker_current(kind);
        let at = items.iter().position(|i| i.key == cur);
        let next = if kind == Kind::Effort && at.is_none() && !backwards && self.picker_uses_presets() {
            0
        } else {
            cycle(items.len(), at, if backwards { -1 } else { 1 })
        };
        let next = items[next].key.clone();
        self.apply_selection_for(kind, &next);
    }
}
