//! What a host tells the pickers, and what they do with it: the selection, the lists, picking,
//! and the keys.

use opencode_kit::model::{ModelRef, capitalize, effort_label};
use rune::{El, Key, KeyEvent, TextEdit, Tx};

use super::{ADD_PROJECT_KEY, Choice, Effort, FAVORITES, FREE, Item, Kind, Model, ModelAction, PickerItems, Pickers, RECENT, Selection, hover, menu, search};
use super::order::{collapse_aliases, dedup_aliases, newest_first, same_name};
use super::hover::ModelHover;
use crate::composer::ComposerHost;
use crate::palette::Pal;
use crate::popover::{self as pop, Nav, cycle, nav_tx};

/// Host hooks for the agent, model and effort pickers. The provided methods are the pickers'
/// behaviour; a host overrides only the hooks above them.
pub trait PickerHost: ComposerHost {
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
    /// Whether switching agents is enabled by host settings (`general.showCustomAgents`).
    fn picker_agent_enabled(&self) -> bool { true }
    /// Whether the toolbar shows the agent's picker (`packages/app/src/composer/model.ts`
    /// `agentOptions`, `packages/app/src/composer/editor/editor.tsx`): shown whenever agent
    /// switching is enabled and selectable agents are present (including `Build`), on a subagent
    /// page, or while the agent menu is already open.
    fn picker_show_agent(&self) -> bool {
        self.picker_subagent().is_some()
            || (self.picker_agent_enabled() && (!self.pickers().catalog.agents.is_empty() || self.pickers().open() == Some(Kind::Agent)))
    }
    /// A key the model search field doesn't use, for the host's own shortcuts.
    fn picker_search_key(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool { false }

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
    /// Whether the experimental model preset menu stands in for the model dialog (`opencode#69456`).
    fn picker_model_presets(&self) -> bool { false }
    /// Whether the preset menu is one list (`presets::list`), with no Favorites and All views.
    fn picker_presets_single_list(&self) -> bool { false }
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
            return Selection { model, agent, effort: Effort::Chosen };
        }
        let model = pk.catalog.agent_models.get(&agent).cloned().or_else(|| self.picker_fallback_model()).unwrap_or_default();
        self.with_inherited(Selection { model, agent, effort: Effort::Inherited })
    }

    fn selection(&self) -> Selection {
        match self.pickers().selections.get(&self.picker_scope()) {
            Some(pick) => self.with_inherited(pick.clone()),
            None => self.durable(),
        }
    }

    /// `pick` with the effort its model inherits now, when it chose none: the saved effort
    /// and the configured one may have changed since it was kept (`composer/selection.ts`
    /// `variant.current`).
    fn with_inherited(&self, pick: Selection) -> Selection {
        self.pickers().resolve_selection(pick)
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
        let model_matches = running_model.is_some_and(|cur| super::same_model(cur, &picked.model));
        let lag = pk.last_switched.get(&scope).is_some_and(|last| !super::same_model(last, &picked.model));
        let model = (agent.is_some() || self.picker_reverted() || !model_matches || lag)
            .then(|| picked.model.clone())
            .filter(|m| !m.id.is_empty());
        (agent, model)
    }

    fn picker_items_for(&self, kind: Kind) -> PickerItems {
        let selection = self.selection();
        let pk = self.pickers();
        match kind {
            Kind::Model => pk.cached_model_items(
                &selection.model.provider,
                &selection.model.id,
                || model_items(pk, &selection.model.key()),
            ),
            Kind::Agent => PickerItems::from_vec(
                pk.catalog.agents.iter().map(|a| Item::new(a.clone(), capitalize(a))).collect(),
            ),
            Kind::Effort => {
                let variants = pk.catalog.models.iter().find(|m| m.id() == selection.model.id && m.provider() == selection.model.provider);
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
        let m = pk.catalog.models.iter().find(|m| m.key.as_ref() == key).filter(|m| !m.variants.is_empty())?;
        let s = self.selection();
        let current = s.model.id == m.id() && s.model.provider == m.provider();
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
        let Some(m) = self.pickers().catalog.models.iter().find(|m| m.key.as_ref() == key) else { return false };
        let options: Vec<String> = std::iter::once(String::new()).chain(m.variants.iter().cloned()).collect();
        let at = options.iter().position(|v| *v == now);
        let next = options[cycle(options.len(), at, step)].clone();
        self.pickers_mut().stage_effort(key, &next);
        true
    }

    /// Stars or unstars a model (⌘F on the highlighted row, or Favorite in its flyout).
    fn toggle_favorite(&mut self, key: &str, by_pointer: bool) {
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
        self.pickers().catalog.models.iter().find(|x| x.id() == m.id && x.provider() == m.provider).is_some_and(|x| !x.variants.is_empty())
    }

    fn has_speeds(&self) -> bool { !self.pickers().speeds_for(&self.selection().model.key()).is_empty() }
    fn has_faster_speed(&self) -> bool { self.pickers().speeds_for(&self.selection().model.key()).iter().any(|sp| sp.faster) }
    fn current_speed(&self) -> Option<String> { self.pickers().speed_of(&self.selection().model.key()).map(str::to_owned) }
    fn toggle_fast_speed(&mut self) {
        let speeds = self.pickers().speeds_for(&self.selection().model.key());
        let next = if self.current_speed().is_some() { Some("standard".to_owned()) } else { super::presets::toggle_speed(&speeds) };
        if let Some(id) = next { self.apply_selection_for(Kind::Speed, &id); }
    }

    fn picker_current(&self, kind: Kind) -> String {
        let s = self.selection();
        match kind {
            Kind::Model => s.model.key(),
            Kind::Agent => s.agent,
            Kind::Effort => if s.model.variant.is_empty() { "default".into() } else { s.model.variant },
            Kind::Speed => self.pickers().speed_of(&s.model.key()).unwrap_or("standard").to_owned(),
            Kind::Project => self.picker_project_current(),
        }
    }

    fn picker_active(&self) -> Option<String> {
        let items = self.picker_items();
        let pk = self.pickers();
        if pk.open() == Some(Kind::Model) {
            pk.active.resolve(items.iter().map(|i| i.key.as_str()))
        } else {
            pk.menu.menu_active().filter(|k| items.iter().any(|i| i.key == *k)).map(str::to_owned)
        }
    }

    fn apply_menu_effect(&mut self, effect: menu::Effect, tx: &mut Tx) {
        match effect {
            menu::Effect::None => {}
            menu::Effect::FocusModelSearch => {
                self.pickers_mut().search.focused = true;
                self.composer_edit_mut().focused = false;
            }
            menu::Effect::Focus { key, ring, scroll_option } => {
                self.composer_edit_mut().focused = false;
                if let Some(opt) = scroll_option { tx.scroll_into_view_in("picker-scroll", format!("option-{opt}")); }
                tx.focus(key, ring);
            }
            menu::Effect::ReturnTrigger { key, ring } => {
                if key == Kind::Agent.key() && !self.picker_show_agent() {
                    self.composer_edit_mut().focused = true;
                } else {
                    self.composer_edit_mut().focused = false;
                    tx.return_focus(key, ring);
                }
            }
            menu::Effect::FocusComposer => self.composer_edit_mut().focused = true,
            menu::Effect::LeaveFocus => self.composer_edit_mut().focused = false,
        }
    }

    fn open_picker_with(&mut self, kind: Kind, gesture: menu::Gesture, tx: &mut Tx) {
        let opening_model = kind == Kind::Model && self.pickers().open() != Some(Kind::Model);
        let opening_agent = kind == Kind::Agent && self.pickers().open() != Some(Kind::Agent);
        if opening_model
            && !self.pickers().has_paid_provider()
            && self.pickers().catalog.models.iter().any(|m| m.free())
            && self.picker_open_unpaid(tx)
        {
            return;
        }
        if opening_agent {
            self.picker_agent_opening(tx);
        }
        let item_keys: Vec<String> = if menu::MenuKind::from_kind(kind).is_some() {
            self.picker_items_for(kind).iter().map(|i| i.key.clone()).collect()
        } else {
            Vec::new()
        };
        let use_presets = self.picker_model_presets();
        let pk = self.pickers_mut();
        let eff = menu::step(&mut pk.menu, menu::Event::Open { kind, gesture, items: &item_keys });
        if pk.open() != Some(Kind::Model) || use_presets {
            pk.clear_items_cache();
        }
        pk.search = TextEdit::new("");
        pk.search.focused = false;
        pk.staged.clear();
        pk.hover = hover::Hover::fresh();
        pk.header_menu.close();
        if pk.open() == Some(Kind::Model) {
            pk.active.clear();
        }
        self.apply_menu_effect(eff, tx);
        if opening_model {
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

    fn close_picker_with(&mut self, reason: menu::CloseReason, tx: &mut Tx) {
        let pk = self.pickers_mut();
        pk.clear_items_cache();
        let eff = menu::step(&mut pk.menu, menu::Event::Close(reason));
        pk.hover = hover::Hover::fresh();
        pk.header_menu.close();
        pk.search.focused = false;
        pk.search.cancel_composition();
        pk.search.break_history_group();
        self.apply_menu_effect(eff, tx);
    }

    fn close_picker(&mut self, restore: bool) {
        self.close_picker_with(if restore { menu::CloseReason::Escape } else { menu::CloseReason::Replaced }, &mut Tx::default());
    }

    fn hover_picker_option(&mut self, key: String, tx: &mut Tx) {
        let eff = menu::step(&mut self.pickers_mut().menu, menu::Event::Hover(key));
        self.apply_menu_effect(eff, tx);
    }

    fn apply_selection_for(&mut self, kind: Kind, key: &str) -> bool {
        let mut selected = self.selection();
        let session = self.picker_scope();
        let draft = self.picker_draft();
        // An open session's selection owns the effort it shows, whatever is saved or
        // configured later (`selection.tsx` `set`); a draft's goes on inheriting until one is
        // chosen (`composer/selection.ts` `set`).
        if !draft { selected.effort = Effort::Chosen; }
        // What an agent that names no model runs with (`composer/selection.ts` `key`).
        let fallback = (kind == Kind::Agent).then(|| self.picker_fallback_model()).flatten();
        let pk = self.pickers_mut();
        match kind {
            Kind::Model => {
                let resolved_key = pk.remembered_speed_key(key);
                let Some(m) = pk.catalog.models.find_key(&resolved_key) else { return false };
                let std_key = pk.standard_key(&resolved_key);
                let prev_std = pk.standard_key(&selected.model.key());
                let same = prev_std == std_key;
                // Copies only the two fields it needs into the selection's own buffers, not the
                // whole catalog `Model` (name, variants, key).
                m.id().clone_into(&mut selected.model.id);
                m.provider().clone_into(&mut selected.model.provider);
                pk.prefs.picked(&std_key);
                let staged = pk.staged.get(key).cloned();
                match staged {
                    Some(staged) => {
                        pk.prefs.set_variant(&std_key, &staged);
                        selected.model.variant = staged;
                        selected.effort = Effort::Chosen;
                    }
                    None if same => {}
                    None => selected.effort = Effort::Inherited,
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
                        if let Some(m) = pk.catalog.agent_models.get(key).cloned().or(fallback) {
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
                pk.prefs.set_variant(&std_key, &selected.model.variant);
            }
            Kind::Speed => {
                let sp = (key != "standard").then_some(key);
                let Some(target) = pk.speed_model_key(&selected.model.key(), sp) else { return false };
                let Some(m) = pk.catalog.models.find_key(&target) else { return false };
                m.id().clone_into(&mut selected.model.id);
                m.provider().clone_into(&mut selected.model.provider);
                let std_key = pk.standard_key(&target);
                pk.prefs.set_speed(&std_key, sp);
            }
            Kind::Project => return false,
        }
        self.commit_selection(selected, kind);
        true
    }

    fn commit_selection(&mut self, mut selected: Selection, kind: Kind) {
        let session = self.picker_scope();
        let draft = self.picker_draft();
        let pk = self.pickers_mut();
        if selected.effort == Effort::Inherited {
            selected.model.variant = pk.inherited_effort(&selected.agent, &selected.model.key());
            if !draft { selected.effort = Effort::Chosen; }
        }
        if draft && kind != Kind::Agent { pk.remember_draft_pick(&session, &selected); }
        let running = self.picker_running();
        let pk = self.pickers_mut();
        let matches_server = !draft
            && running.as_ref().is_some_and(|cur| {
                !cur.agent.is_empty()
                    && cur.agent == selected.agent
                    && !cur.model.id.is_empty()
                    && super::same_model(&cur.model, &selected.model)
            })
            && !pk.last_switched.get(&session).is_some_and(|last| !super::same_model(last, &selected.model));
        if matches_server { pk.selections.remove(&session); } else { pk.selections.insert(session.clone(), selected); }
        self.picker_changed(&session);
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
        let used = picker_keys(self, ev, tx);
        if used && self.pickers().open().is_some() {
            let open = self.pickers().open();
            if open == was || open == Some(Kind::Model) { tx.instant(); } else { pop::motion::opening(self.knobs(), tx); }
        } else if used && was.is_some() {
            // The trigger lets go of its open look at once, as Desktop's button-v2 has no transition.
            tx.color_motion(rune::Spring::NONE);
        }
        used
    }

    /// ⌘. and ⇧⌘D: the next (or previous) agent or variant, picked directly without opening the
    /// menu or moving keyboard focus (`composer/commands.tsx:152-160`).
    fn cycle_picker(&mut self, kind: Kind, backwards: bool, tx: &mut Tx) {
        if kind == Kind::Agent {
            self.picker_agent_opening(tx);
        }
        let items = self.picker_items_for(kind);
        if items.is_empty() { return; }
        let cur = self.picker_current(kind);
        let at = items.iter().position(|i| i.key == cur);
        let next = items[cycle(items.len(), at, if backwards { -1 } else { 1 })].key.clone();
        self.apply_selection_for(kind, &next);
    }
}

/// Groups `models` by provider id in the order each provider first appears.
fn group_by_provider<'a>(models: impl IntoIterator<Item = &'a Model>) -> Vec<(String, Vec<&'a Model>)> {
    let mut out: Vec<(String, Vec<&'a Model>)> = Vec::new();
    for m in models {
        match out.iter_mut().find(|(p, _)| p.as_str() == m.provider()) {
            Some((_, list)) => list.push(m),
            None => out.push((m.provider().to_owned(), vec![m])),
        }
    }
    out
}

/// The model list, as Desktop's (`packages/app/src/providers/models/picker-sections.ts`
/// `pickerSections`, `select-dialog.tsx`): with no search, Favorites then Recent lead it, each
/// only when it has a model (with their provider after the name), and their models leave their
/// provider's group, so none is listed twice. Console workspace providers list together at the
/// first managed provider's position (even when a search hides the workspace root). Free models
/// leave their provider for a group of their own, always last (both when browsing and searching).
///
/// A search lists what it finds best first (an exact field match, then prefix, substring, or
/// letters in order, with the newest model breaking ties), each provider's models together:
/// [`search::score`] finds a typo as well as a word (t1389), and one model under two ids is
/// listed once.
///
/// With no search, each provider's shown models go newest first and the providers in Desktop's
/// order (`select-dialog.tsx:85-98`, `:496`): its popular ones first, then the rest by name.
fn model_items(pk: &Pickers, current: &str) -> Vec<Item> {
    // Rows are grouped by the provider's id; the header says its name as sent.
    let item = |m: &Model, group: &str, heading: &str, note: bool| Item {
        key: m.key.to_string(), label: m.name.to_string(), group: group.to_owned(), heading: heading.to_owned(),
        note: if note { m.group.to_string() } else { String::new() }, free: m.free(), latest: m.latest(),
        workspace: None,
    };
    let current = &pk.standard_key(current);
    let searching = !pk.search.text.trim().is_empty();
    let (favorites, recent, raw_groups) = if searching {
        let hits = pk.catalog.models.iter()
            .filter(|m| !m.is_speed() && pk.visible(m))
            .filter_map(|m| {
                let fields = [m.name.as_ref(), m.group.as_ref(), m.provider(), m.id()];
                search::score(&pk.search.text, &fields).map(|score| (score, m))
            });
        let mut kept: Vec<(usize, i64, &Model)> = collapse_aliases(hits, current, &pk.prefs)
            .into_iter()
            .enumerate()
            .map(|(seq, (score, m))| (seq, score, m))
            .collect();
        kept.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| newest_first(a.2, b.2)).then_with(|| a.0.cmp(&b.0)));
        (Vec::new(), Vec::new(), group_by_provider(kept.into_iter().map(|(_, _, m)| m)))
    } else {
        let prefs = &pk.prefs;
        let find = |k: &str| {
            let std_key = pk.standard_key(k);
            pk.catalog.models.find_key(&std_key).filter(|m| !m.is_speed() && pk.visible(m))
        };
        let cur = find(current);
        let favorites = dedup_aliases(prefs.favorites.iter().filter_map(|k| find(k)), current, prefs);
        let recent = dedup_aliases(
            prefs.recent.iter()
                .filter_map(|k| find(k))
                .filter(|m| !favorites.iter().any(|f| same_name(m, f)))
                .map(|m| cur.filter(|c| same_name(m, c)).unwrap_or(m)),
            current,
            prefs,
        );
        let mut rest: Vec<(usize, &Model)> = dedup_aliases(
            pk.catalog.models.iter()
                .filter(|m| !m.is_speed() && pk.visible(m) && !favorites.iter().chain(&recent).any(|x| same_name(m, x))),
            current,
            prefs,
        )
        .into_iter()
        .enumerate()
        .collect();
        rest.sort_unstable_by(|&(ia, a), &(ib, b)| cmp_provider_rank(a, b).then_with(|| newest_first(a, b)).then_with(|| ia.cmp(&ib)));
        (favorites, recent, group_by_provider(rest.into_iter().map(|(_, m)| m)))
    };

    let split = opencode_kit::model::split_free_models(raw_groups);
    let managed = pk.console_provider_ids();
    let first_managed = split.groups.iter().position(|g| managed.contains(&g.category));

    let mut out: Vec<Item> = favorites.iter().map(|m| item(m, FAVORITES, opencode_i18n::t!("dialog.model.favorites"), true))
        .chain(recent.iter().map(|m| item(m, RECENT, opencode_i18n::t!("dialog.model.recent"), true)))
        .collect();
    let mut push_group = |g: &opencode_kit::model::ModelGroup<'_>| {
        out.extend(g.items.iter().map(|m| item(m, m.provider(), &m.group, false)));
    };
    for (idx, group) in split.groups.iter().enumerate() {
        if !managed.contains(&group.category) { push_group(group); }
        else if Some(idx) == first_managed { split.groups.iter().filter(|g| managed.contains(&g.category)).for_each(&mut push_group); }
    }
    if let Some(free) = split.free {
        let heading = opencode_i18n::t!("dialog.model.group.free");
        out.extend(free.items.into_iter().map(|m| item(m, FREE, heading, false)));
    }
    super::workspace::apply_workspace_grouping(pk, out)
}

/// Desktop's `popularProviders` (`providers/catalog/order.ts`), which lead the list in this order.
// `packages/app/src/providers/catalog/order.ts` (`opencode#66736`).
const POPULAR: [&str; 10] = ["opencode-go", "opencode", "google-ai-plan", "openai", "anthropic", "claude-agent", "github-copilot", "google", "openrouter", "vercel"];

fn cmp_fold(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a.as_bytes().iter().map(u8::to_ascii_lowercase).cmp(b.as_bytes().iter().map(u8::to_ascii_lowercase));
    }
    a.to_lowercase().cmp(&b.to_lowercase())
}

pub(super) fn cmp_provider_rank(a: &Model, b: &Model) -> std::cmp::Ordering {
    let pa = POPULAR.iter().position(|p| *p == a.provider()).unwrap_or(POPULAR.len());
    let pb = POPULAR.iter().position(|p| *p == b.provider()).unwrap_or(POPULAR.len());
    pa.cmp(&pb).then_with(|| if pa == POPULAR.len() { cmp_fold(&a.group, &b.group) } else { std::cmp::Ordering::Equal })
}

/// Where a model's provider goes: a popular one by its place, the rest after them by name.
pub(super) fn provider_rank(m: &Model) -> (usize, String) {
    match POPULAR.iter().position(|p| *p == m.provider()) {
        Some(at) => (at, String::new()),
        None => (POPULAR.len(), m.group.to_lowercase()),
    }
}

fn picker_keys<S: PickerHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(open) = s.pickers().open() {
        if open == Kind::Model && s.picker_model_presets() {
            return super::presets::keys::handle(s, ev, tx);
        }
        if open == Kind::Model && super::workspace::header_menu_key(s, ev, tx) { return true; }
        if open == Kind::Model && flyout_key(s, ev, tx) { return true; }
        let is_space = matches!(&ev.key, Key::Text(t) if t == " ") && ev.mods == Default::default();
        match nav_tx(ev, tx) {
            Some(Nav::Close) => s.close_picker_with(menu::CloseReason::Escape, tx),
            // In the model dialog Tab moves on to Connect and Manage, as Desktop's does.
            Some(Nav::Leave) if open == Kind::Model => return false,
            Some(Nav::Leave) => s.close_picker_with(menu::CloseReason::Tab, tx),
            Some(Nav::Step(step)) => {
                if s.pickers().search.is_composing() { return false; }
                let items = s.picker_items();
                if !items.is_empty() {
                    if open == Kind::Model {
                        let active = s.picker_active();
                        let at = items.iter().position(|i| Some(&i.key) == active.as_ref());
                        let key = items[cycle(items.len(), at, step)].key.clone();
                        s.flyout_event(hover::machine::Event::Highlight { id: &key, option: None }, tx);
                        s.pickers_mut().hover.navigated = true;
                        tx.scroll_into_view_in("picker-scroll", format!("option-{key}"));
                        s.pickers_mut().activate(key);
                    } else {
                        let keys: Vec<String> = items.iter().map(|i| i.key.clone()).collect();
                        let eff = menu::step(&mut s.pickers_mut().menu, menu::Event::Step { step, items: &keys });
                        s.apply_menu_effect(eff, tx);
                    }
                }
            }
            Some(Nav::Choose) if s.pickers().search.preedit().is_none() => {
                if let Some(key) = s.picker_active() { s.choose_picker_tx(&key, tx); }
            }
            Some(Nav::Choose) => {}
            None if is_space && open != Kind::Model => {
                if let Some(key) = s.picker_active() { s.choose_picker_tx(&key, tx); }
            }
            None if matches!(ev.key, Key::Home | Key::End) && ev.mods == Default::default() && open != Kind::Model => {
                let keys: Vec<String> = s.picker_items().iter().map(|i| i.key.clone()).collect();
                let eff = menu::step(&mut s.pickers_mut().menu, menu::Event::Jump { last: ev.key == Key::End, items: &keys });
                s.apply_menu_effect(eff, tx);
            }
            None if crate::keymap::Bind::Favorite.matches_tx(ev, tx) && open == Kind::Model => {
                if let Some(key) = s.picker_active() { s.toggle_favorite(&key, false); }
                s.model_list_keyed();
            }
            // As in Desktop's list: ← → change the lit model's effort, or while searching edit
            // the query until the arrows have moved through the results (`select-dialog.tsx:897-908`).
            None if matches!(ev.key, Key::Left | Key::Right) && ev.mods == Default::default()
                && open == Kind::Model && (s.pickers().search.text.is_empty() || s.pickers().hover.navigated) => {
                let Some(key) = s.picker_active() else { return false };
                // Right to left, ← is forward (`select-dialog.tsx:904`).
                let step = match (ev.key == Key::Right, opencode_i18n::direction()) {
                    (true, opencode_i18n::Direction::Ltr) | (false, opencode_i18n::Direction::Rtl) => 1,
                    (false, opencode_i18n::Direction::Ltr) | (true, opencode_i18n::Direction::Rtl) => -1,
                };
                if step < 0 {
                    if s.step_effort(&key, step) {
                        s.model_list_keyed();
                        return true;
                    }
                    return false;
                }
                s.flyout_event(hover::machine::Event::Highlight { id: &key, option: Some(0) }, tx);
            }
            // Add project (`project.open`, which Desktop binds while its location dialog shows).
            None if open == Kind::Project && crate::keymap::Bind::OpenProject.matches_tx(ev, tx) => s.picker_choose_project(ADD_PROJECT_KEY, tx),
            None => return open != Kind::Model,
        }
        return true;
    }
    // A focused trigger opens its list on the arrows too, as Kobalte's `MenuTrigger.onKeyDown`
    // does (`ArrowDown` focuses the first row, `ArrowUp` the last).
    let toolbar_focus = [Kind::Agent, Kind::Model, Kind::Effort, Kind::Speed].into_iter().find(|k| tx.focused() == Some(k.key()));
    if matches!(ev.key, Key::Down | Key::Up) && ev.mods == Default::default()
        && let Some(kind) = toolbar_focus {
        let entry = if ev.key == Key::Up { menu::EntryFocus::Last } else { menu::EntryFocus::First };
        s.open_picker_with(kind, menu::Gesture::Keyboard(entry), tx);
        return true;
    }
    use crate::keymap::Bind;
    if Bind::Model.matches_tx(ev, tx) { s.open_picker_with(Kind::Model, menu::Gesture::Keyboard(menu::EntryFocus::First), tx); return true; }
    let cycle = match () {
        _ if Bind::Agent.matches_tx(ev, tx) && s.picker_agent_enabled() => Some((Kind::Agent, false)),
        _ if Bind::AgentBack.matches_tx(ev, tx) && s.picker_agent_enabled() => Some((Kind::Agent, true)),
        _ if Bind::Variant.matches_tx(ev, tx) && s.has_effort() => Some((Kind::Effort, false)),
        _ => None,
    };
    if let Some((kind, backwards)) = cycle {
        s.cycle_picker(kind, backwards, tx);
        return true;
    }
    false
}

fn flyout_key<S: PickerHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    use super::flyout::EffortFlyout;
    let Some(index) = s.pickers().hover.option() else { return false };
    let Some(id) = s.pickers().hover.flyout_model().map(str::to_owned) else { return false };
    let Some(model) = s.pickers().catalog.models.iter().find(|m| m.key.as_ref() == id) else { return false };
    let count = model.variants.len() + 2;
    let backward = if opencode_i18n::direction() == opencode_i18n::Direction::Ltr { Key::Left } else { Key::Right };
    let option = match &ev.key {
        Key::Down => Some((index + 1) % count),
        Key::Up => Some((index + count - 1) % count),
        key if *key == backward || *key == Key::Escape => None,
        Key::Enter => {
            if index == count - 1 { s.toggle_favorite(&id, false); s.model_flyout_dismissed(tx); }
            else {
                let effort = index.checked_sub(1).and_then(|i| model.variants.get(i)).cloned().unwrap_or_default();
                s.choose_effort(&id, &effort, tx);
            }
            return true;
        }
        _ => return false,
    };
    s.flyout_event(hover::machine::Event::Highlight { id: &id, option }, tx);
    true
}

