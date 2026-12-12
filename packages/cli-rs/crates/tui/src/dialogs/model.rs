//! Model selection, favorites, and usage alerts.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use opencode_api::generated::{ModelInfo, ModelInfoStatus, ProviderInfo};
use opencode_api::js::locale_compare;
use opencode_local::model_pref::Model;
use opencode_ui::dialog::DIALOG_LIST_INSET;
use opencode_ui::fuzzy;
use opencode_ui::keymap::Slash;
use opencode_ui::motion::Spinner;
use opencode_ui::select::{ActionRun, SelectAction};

use crate::local::{Local, ModelIndex};
use crate::prelude::*;

pub fn is_free(model: &ModelInfo) -> bool {
    !model.cost.is_empty() && model.cost.iter().all(|cost| cost.input == 0.0)
}

/// IDs of OpenCode's pay-as-you-go models that OpenCode Go also serves (`balanceTwins` in
/// `packages/util/src/go-models.ts`).
fn balance_twins(models: &[ModelInfo]) -> HashSet<&str> {
    let go: HashSet<&str> = models
        .iter()
        .filter(|model| !matches!(model.status, ModelInfoStatus::Deprecated) && model.provider_id.0 == "opencode-go")
        .map(|model| model.id.as_str())
        .collect();
    models
        .iter()
        .filter(|model| {
            !matches!(model.status, ModelInfoStatus::Deprecated)
                && model.provider_id.0 == "opencode"
                && !is_free(model)
                && go.contains(model.id.as_str())
        })
        .map(|model| model.id.as_str())
        .collect()
}

fn with_balance(text: Option<&str>, bills_balance: bool) -> Option<String> {
    match (text.filter(|text| !text.is_empty()), bills_balance) {
        (Some(text), true) => Some(format!("{text} · uses balance")),
        (None, true) => Some("Pay as you go · uses balance".to_owned()),
        (text, false) => text.map(str::to_owned),
    }
}

/// Lists each Go model directly ahead of its OpenCode copy where a list holds both, keeping every other position
/// (`goFirst` in `packages/util/src/go-models.ts`).
fn go_first<T>(items: Vec<T>, ref_of: impl Fn(&T) -> (&str, &str)) -> Vec<T> {
    let mut index: HashMap<(&str, &str), usize> = HashMap::new();
    for (position, item) in items.iter().enumerate() {
        let key = ref_of(item);
        if matches!(key.0, "opencode" | "opencode-go") {
            index.insert(key, position);
        }
    }
    if index.len() < 2 {
        return items;
    }
    let ranks: Vec<(usize, bool)> = items
        .iter()
        .enumerate()
        .map(|(position, item)| {
            let (provider, model) = ref_of(item);
            let twin = match provider {
                "opencode" => index.get(&("opencode-go", model)).copied(),
                "opencode-go" => index.get(&("opencode", model)).copied(),
                _ => None,
            };
            (twin.map_or(position, |twin| position.min(twin)), provider != "opencode-go")
        })
        .collect();
    drop(index);
    let mut ranked: Vec<(T, (usize, bool))> = items.into_iter().zip(ranks).collect();
    ranked.sort_by_key(|entry| entry.1);
    ranked.into_iter().map(|(item, _)| item).collect()
}

/// An option of the model list before it becomes a select row.
struct Row {
    value: Model,
    provider_name: String,
    title: String,
    category: Option<String>,
    favorite: bool,
    free: bool,
    bills_balance: bool,
    /// A favorite when the dialog opened: first among search results (`prioritizeFavorites`).
    priority: bool,
    /// The position in the recent models, or `usize::MAX`: ranks search results.
    recent: usize,
    /// The line of facts shown under the list while the row is highlighted (`facts`).
    facts: String,
    /// The model's variant IDs.
    variants: Vec<String>,
    /// The model's family and its title without version numbers: the newer and older versions of a model share it.
    version: Option<String>,
}

impl Row {
    fn provider_id(&self) -> &str {
        &self.value.provider_id
    }

    fn provider_name(&self) -> &str {
        &self.provider_name
    }
}

/// The model list of one catalog: built when the dialog opens and again when the catalog, the favorites or the
/// recents change, and searched on each keystroke.
struct Catalog {
    connected: bool,
    favorites: Vec<SelectOption<Model>>,
    recents: Vec<SelectOption<Model>>,
    /// Every row, in list order.
    rows: Vec<Row>,
    /// The rows' titles, categories, model IDs and provider IDs, prepared for search.
    targets: fuzzy::Targets<4>,
    /// The rows' provider names and IDs, for the left side of a `provider/model` search.
    providers: fuzzy::Targets<2>,
    /// The variant a search names for each model it lists, which Enter sets with the model.
    picked: RefCell<Vec<(Model, String)>>,
    current: Option<Model>,
    /// The groups whose older versions show, by category; kept while the dialog is open.
    expanded: Rc<RefCell<HashSet<String>>>,
    muted: Color,
    marker: Color,
}

/// The provider order, copied from the desktop app's `popularProviders`
/// (`packages/app/src/providers/catalog/order.ts`); other providers follow by name.
const POPULAR_PROVIDERS: &[&str] = &[
    "opencode-go",
    "opencode",
    "google-ai-plan",
    "openai",
    "anthropic",
    "claude-agent",
    "github-copilot",
    "google",
    "openrouter",
    "vercel",
];

/// The tier of a search match, best first: the lowercase `search` names the
/// row's provider (its name or ID starts with it); the title starts with it, or each of its words starts a title word;
/// the title contains it once punctuation and spaces are dropped; any other match.
fn tier(row: &Row, search: &str) -> u8 {
    if [row.provider_name(), row.provider_id()].iter().any(|name| name.to_lowercase().starts_with(search)) {
        return 0;
    }
    let title = row.title.to_lowercase();
    let words = title.split(|c: char| !c.is_alphanumeric() && c != '.').filter(|word| !word.is_empty());
    if title.starts_with(search)
        || search.split_whitespace().all(|part| words.clone().any(|word| word.starts_with(part)))
    {
        return 1;
    }
    let squash = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    if squash(&title).contains(&squash(search)) {
        return 2;
    }
    3
}

/// How long the list of a just-connected integration says its models are loading before it says it is empty.
const DISCOVERY: Duration = Duration::from_secs(10);

pub fn show(local: &Rc<Local>, integration: Option<String>) {
    if !local.connected() && integration.is_none() {
        crate::dialogs::free_models::show(local);
        return;
    }
    // Right after a sign-in, some providers are still discovering their models, such as a LiteLLM proxy's
    // deployments, so an empty list says it is loading for a while before saying it is empty.
    let discovering = integration.is_some().then(|| local.app.now() + DISCOVERY);
    open(local, integration, String::new(), discovering);
}

/// The options the model dialog lists for `query` when it opens now; for tests.
pub fn options(local: &Local, query: &str) -> Vec<SelectOption<Model>> {
    Catalog::new(local, None, &local.favorite(), Color::TRANSPARENT).options(query)
}

/// `discovering` is when the list stops saying its models are loading; it holds when the dialog opens again.
fn open(local: &Rc<Local>, integration: Option<String>, filter: String, discovering: Option<Instant>) {
    local.dialogs.replace(
        bind!(local, |local, cx| {
            build(cx, &local, integration.clone(), &filter, discovering)
        }, else View::new(&cx.app)),
        None,
        // The line of facts under the list fits on one line at Large, so the list does not move as the highlight does.
        DialogOptions::new(DialogSize::Large),
    );
}

fn build(
    cx: &Rc<opencode_ui::dialog::DialogCx>,
    local: &Rc<Local>,
    integration: Option<String>,
    filter: &str,
    discovering: Option<Instant>,
) -> View {
    // Favoriting does not reorder the list until the dialog is reopened, which a build in a new theme is not.
    let favorites = Rc::new(local.favorite());
    let saved = favorites.clone();
    let favorites_at_open = cx.keep(move || saved.clone()).unwrap_or(favorites);
    let (marker, muted) = (cx.theme.text.formfield.selected, cx.theme.text.muted);
    let catalog: Rc<RefCell<Option<Catalog>>> = Rc::default();
    let expanded: Rc<RefCell<HashSet<String>>> = Rc::default();
    let options: select::Options<Model> = {
        let (integration, catalog, expanded) = (integration.clone(), catalog.clone(), expanded.clone());
        Rc::new(bind!(local, |local, query: &str| {
            let mut catalog = catalog.borrow_mut();
            let catalog = catalog.get_or_insert_with(|| {
                Catalog::new(&local, integration.as_deref(), &favorites_at_open, marker)
                    .expanding(expanded.clone(), muted)
            });
            catalog.options(query)
        }))
    };
    // The select's handle, for Enter on a `+N more` row, which lists the group's older versions in place.
    let select: Rc<RefCell<Option<select::Select<Model>>>> = Rc::default();
    let title = integration
        .as_deref()
        .and_then(|id| local.integration(id))
        .filter(|item| !item.name.is_empty())
        .map_or("Select model".to_owned(), |item| item.name);
    let connected = local.connected();
    let mut props = SelectProps::dynamic(title, options.clone());
    props.flat = true;
    props.skip_filter = true;
    props.current = local.current();
    props.search_in_title = true;
    props.title_placeholder = Some("Search models".to_owned());
    props.on_select = Some(Rc::new({
        let (catalog, select, options) = (catalog.clone(), select.clone(), options.clone());
        bind!(local, |local, option: &SelectOption<Model>| {
            if option.value.model_id.is_empty() {
                expanded.borrow_mut().insert(option.value.provider_id.clone());
                let handle = select.borrow().clone();
                if let Some(handle) = handle {
                    handle.set_options(options(&handle.filter()));
                }
                return;
            }
            let picked = catalog.borrow().as_ref().and_then(|catalog| {
                catalog
                    .picked
                    .borrow()
                    .iter()
                    .find(|(model, _)| *model == option.value)
                    .map(|(_, variant)| variant.clone())
            });
            match picked {
                Some(variant) => choose_variant(&local, &option.value, &variant),
                None => choose(&local, &option.value),
            }
        })
    }));
    let connect = Rc::new(bind!(local, |local| connect(&local)));
    let provider_title = if connected { "connect integration" } else { "view all integrations" };
    let favorite_title = bind!(local, |local, option: Option<&SelectOption<Model>>| {
        let favorite = option.is_some_and(|option| local.is_favorite(&option.value));
        String::from(if favorite { "unfavorite" } else { "favorite" })
    }, else String::from("favorite"));
    props.actions = vec![
        SelectAction {
            run: ActionRun::Dialog(connect),
            ..SelectAction::new("model.dialog.provider", provider_title, |_| {})
        },
        SelectAction {
            title: Rc::new(favorite_title),
            ..SelectAction::new("model.dialog.favorite", "Favorite", {
                // A `+N more` row is no model.
                bind!(local, |local, option: &SelectOption<Model>| if !option.value.model_id.is_empty() {
                    local.toggle_favorite(&option.value)
                })
            })
        },
    ];
    props.empty_view = Some(Rc::new({
        let app = cx.app.clone();
        move || {
            let row = View::new(&app).padding_x(DIALOG_LIST_INSET);
            if discovering.is_some_and(|until| app.now() < until) {
                row.add(&Spinner::new(&app).color(muted).label("Loading models…"));
            } else {
                row.add(&Text::new(&app, "No items available").fg(muted));
            }
            row.as_any()
        }
    }));
    let (view, handle) = select::select(cx, props);
    select.replace(Some(handle.clone()));
    if let Some(left) = discovering.and_then(|until| until.checked_duration_since(cx.app.now())) {
        let timer = cx.app.set_timeout(left, {
            let handle = handle.clone();
            move |_| handle.reload()
        });
        let app = cx.app.clone();
        cx.on_close(Disposer::new(move || {
            app.cancel_timer(timer);
        }));
    }
    // `on_select` holds `select`; closing takes the select out, which ends the cycle.
    cx.on_close(opentui::keymap::Disposer::new(move || drop(select.take())));
    if !filter.is_empty() && !cx.rebuilt() {
        handle.set_filter(filter);
    }

    // Refresh the rows as the catalog, the favorites, or the connections change. When the connected state would
    // change the footer, the dialog opens again with the same filter.
    let reopened = Rc::new(Cell::new(false));
    cx.on_close(local.subscribe(bind!(local, |local| {
        if reopened.get() {
            return;
        }
        if local.connected() != connected {
            reopened.set(true);
            let integration = integration.clone();
            let again = local.clone();
            let filter = handle.filter();
            local.app.defer(move |_| open(&again, integration, filter, discovering));
            return;
        }
        catalog.take();
        handle.set_options(options(&handle.filter()));
    })));
    view
}

impl Catalog {
    fn new(local: &Local, integration: Option<&str>, favorites_at_open: &[Model], marker: Color) -> Self {
        let index = local.model_index();
        local
            .providers(|providers| Self::of(local, index.as_deref(), providers, integration, favorites_at_open, marker))
    }

    fn of(
        local: &Local,
        index: Option<&ModelIndex>,
        providers: &[ProviderInfo],
        integration: Option<&str>,
        favorites_at_open: &[Model],
        marker: Color,
    ) -> Self {
        let connected = local.connected();
        let sections = connected && integration.is_none();
        fn key(item: &Model) -> (&str, &str) {
            (item.provider_id.as_str(), item.model_id.as_str())
        }
        let favorites: Vec<Model> = if connected { go_first(favorites_at_open.to_vec(), key) } else { Vec::new() };
        let favorite_now = local.favorite();
        let recents = local.recent();
        let favorites_set: HashSet<(&str, &str)> = favorites.iter().map(key).collect();
        let favorite_now_set: HashSet<(&str, &str)> = favorite_now.iter().map(key).collect();
        let priority_set: HashSet<(&str, &str)> = favorites_at_open.iter().map(key).collect();
        let providers_by_id: HashMap<&str, &ProviderInfo> =
            providers.iter().map(|provider| (provider.id.0.as_str(), provider)).collect();
        let provider_of = |id: &str| providers_by_id.get(id).copied();
        let provider_name = |id: &str| provider_of(id).map_or_else(|| id.to_owned(), |provider| provider.name.clone());
        let all_models = index.map(ModelIndex::models).unwrap_or_default();
        // With Go connected, OpenCode's pay-as-you-go copy of a Go model says that it bills the balance.
        let balance = balance_twins(all_models);
        let bills_balance =
            |model: &ModelInfo| model.provider_id.0 == "opencode" && balance.contains(model.id.as_str());
        let section = |items: &[Model], category: &str| -> Vec<SelectOption<Model>> {
            if !sections {
                return Vec::new();
            }
            let Some(index) = index else { return Vec::new() };
            items
                .iter()
                .filter_map(|item| {
                    let model = index.get(&item.provider_id, &item.model_id)?;
                    let mut option = SelectOption::new(model.name.clone(), Model::new(&model.provider_id.0, &model.id))
                        .category(category);
                    option.description = with_balance(Some(&provider_name(&model.provider_id.0)), bills_balance(model));
                    marked(&mut option, favorite_now_set.contains(&key(item)), marker);
                    Some(option)
                })
                .collect()
        };
        let favorite_options = section(&favorites, "Favorites");
        let recent_items: Vec<Model> =
            go_first(recents.clone(), key).into_iter().filter(|item| !favorites_set.contains(&key(item))).collect();
        let recent_options = section(&recent_items, "Recent");

        // OpenCode's own free models get their own group at the end of the list instead of joining "OpenCode".
        let free_group =
            |model: &ModelInfo| integration.is_none() && model.provider_id.0 == "opencode" && is_free(model);
        let mut rows: Vec<Row> = all_models
            .iter()
            .filter(|model| !matches!(model.status, ModelInfoStatus::Deprecated))
            .filter(|model| {
                integration.is_none_or(|id| {
                    model.provider_id.0 == id
                        || provider_of(&model.provider_id.0)
                            .and_then(|provider| provider.integration_id.as_ref())
                            .is_some_and(|item| item.0 == id)
                })
            })
            .map(|model| {
                let model_key = (model.provider_id.0.as_str(), model.id.as_str());
                let name = provider_name(&model.provider_id.0);
                Row {
                    value: Model::new(&model.provider_id.0, &model.id),
                    provider_name: name.clone(),
                    title: model.name.clone(),
                    category: connected.then(|| if free_group(model) { "Free".to_owned() } else { name }),
                    favorite: favorite_now_set.contains(&model_key),
                    free: is_free(model),
                    bills_balance: bills_balance(model),
                    priority: priority_set.contains(&model_key),
                    recent: recents.iter().position(|item| key(item) == model_key).unwrap_or(usize::MAX),
                    facts: facts(model),
                    variants: model.variants.iter().map(|variant| variant.id.clone()).collect(),
                    version: model.family.as_ref().map(|family| format!("{family}\n{}", unversioned(&model.name))),
                }
            })
            .collect();
        if connected {
            let rank = |row: &Row| {
                POPULAR_PROVIDERS.iter().position(|id| *id == row.provider_id()).unwrap_or(POPULAR_PROVIDERS.len())
            };
            rows.sort_by(|a, b| {
                rank(a).cmp(&rank(b)).then_with(|| locale_compare(a.provider_name(), b.provider_name()))
            });
        } else {
            rows.sort_by_key(|row| !row.free);
        }
        let targets = fuzzy::Targets::new(&rows, |row| {
            let ids = [row.value.model_id.as_str(), row.provider_id()].map(Some);
            [Some(row.title.as_str()), row.category.as_deref(), ids[0], ids[1]]
        });
        let providers = fuzzy::Targets::new(&rows, |row| [Some(row.provider_name()), Some(row.provider_id())]);
        Self {
            connected,
            favorites: favorite_options,
            recents: recent_options,
            rows,
            targets,
            providers,
            picked: RefCell::default(),
            current: local.current(),
            expanded: Rc::default(),
            muted: Color::TRANSPARENT,
            marker,
        }
    }

    /// The indexes of the rows matching `needle`, best first; equal scores keep list order, which is newest first per
    /// provider. A search with `/` matches a model in either reading: the whole
    /// search against its ID, which may hold a slash itself (`x-ai/grok-4.7` on OpenRouter), or the provider's name or
    /// ID before the first `/` and the model's title or ID after it, where an empty side matches every row.
    fn search(&self, needle: &str) -> Vec<usize> {
        let scores = vec![std::cell::Cell::new(0.0_f64); self.rows.len()];
        let keep = |index: usize, score: f64| {
            scores[index].set(scores[index].get().max(score));
            score
        };
        let go = |search: &str, score: &dyn Fn(&[f64; 4], f64, usize) -> f64| {
            fuzzy::go_prepared(search, &self.targets, |keys, total, index| score(keys, total, index), 0.0, usize::MAX)
        };
        let mut matches = match needle.split_once('/') {
            None => go(needle, &|_, total, index| keep(index, total)),
            Some((provider, model)) => {
                let mut found = go(needle, &|keys, _, index| keep(index, keys[2]));
                let of_provider: HashSet<usize> = match provider.trim() {
                    "" => (0..self.rows.len()).collect(),
                    provider => fuzzy::go_prepared(provider, &self.providers, |_, score, _| score, 0.0, usize::MAX)
                        .into_iter()
                        .collect(),
                };
                found.extend(match model.trim() {
                    "" => of_provider.into_iter().collect(),
                    model => go(model, &|keys, _, index| {
                        keep(index, if of_provider.contains(&index) { keys[0].max(keys[2]) } else { 0.0 })
                    }),
                });
                found.sort_unstable();
                found.dedup();
                found
            }
        };
        // fuzzysort returns equal scores in heap order.
        matches.sort_by(|&a, &b| scores[b].get().total_cmp(&scores[a].get()).then(a.cmp(&b)));
        matches
    }

    /// A search of several words where one names a variant of the models the others find: those
    /// models, the variant, and the other words.
    fn variant_search(&self, needle: &str) -> Option<(Vec<usize>, String, String)> {
        let words: Vec<&str> = needle.split_whitespace().collect();
        if words.len() < 2 {
            return None;
        }
        words.iter().enumerate().find_map(|(at, word)| {
            let rest = words.iter().enumerate().filter(|(other, _)| *other != at).map(|(_, word)| *word);
            let rest = rest.collect::<Vec<_>>().join(" ");
            let found: Vec<usize> = self
                .search(&rest)
                .into_iter()
                .filter(|&index| self.rows[index].variants.iter().any(|variant| variant.eq_ignore_ascii_case(word)))
                .collect();
            (!found.is_empty()).then(|| (found, word.to_lowercase(), rest))
        })
    }

    fn options(&self, query: &str) -> Vec<SelectOption<Model>> {
        self.picked.borrow_mut().clear();
        let needle = query.trim();
        if !needle.is_empty() {
            let (matches, variant, needle) = match self.variant_search(needle) {
                Some((found, variant, rest)) => (found, Some(variant), rest),
                None => (self.search(needle), None, needle.to_owned()),
            };
            let needle = needle.as_str();
            let search = needle.split_once('/').map_or(needle, |(_, model)| model.trim()).to_lowercase();
            let mut keyed: Vec<(u8, bool, usize, usize)> = matches
                .into_iter()
                .map(|index| {
                    let row = &self.rows[index];
                    (tier(row, &search), !row.priority, row.recent, index)
                })
                .collect();
            keyed.sort_unstable();
            let matches: Vec<usize> = keyed
                .chunk_by(|a, b| (a.0, a.1) == (b.0, b.1))
                .flat_map(|bucket| {
                    go_first(bucket.iter().map(|entry| (entry.3, &self.rows[entry.3])).collect(), |&(_, row)| {
                        (row.provider_id(), row.value.model_id.as_str())
                    })
                    .into_iter()
                    .map(|(index, _)| index)
                })
                .collect();
            return matches
                .into_iter()
                .map(|index| {
                    let row = &self.rows[index];
                    // Search results name the provider inline. Without a category, the trailing slot keeps the
                    // favorite marker instead of falling back to the provider name.
                    let mut option = SelectOption::new(row.title.clone(), row.value.clone());
                    option.description = with_balance(Some(&row.provider_name), row.bills_balance);
                    marked(&mut option, row.favorite, self.marker);
                    let named = variant
                        .as_ref()
                        .and_then(|variant| row.variants.iter().find(|id| id.eq_ignore_ascii_case(variant)).cloned());
                    if let Some(named) = named {
                        self.picked.borrow_mut().push((row.value.clone(), named));
                    }
                    with_facts(&mut option, row);
                    option
                })
                .collect();
        }
        let whitespace = !query.is_empty();
        let option = |row: &Row| {
            let mut option = SelectOption::new(row.title.clone(), row.value.clone());
            option.category = row.category.clone();
            option.description = with_balance(None, row.bills_balance);
            if whitespace {
                option.search_description = with_balance(Some(&row.provider_name), row.bills_balance);
                option.search_footer = Some(if row.favorite { "*".to_owned() } else { String::new() });
            }
            marked(&mut option, row.favorite, self.marker);
            with_facts(&mut option, row);
            option
        };
        if !self.connected {
            let mut rows: Vec<&Row> = self.rows.iter().collect();
            rows.sort_by_key(|row| !row.priority);
            return rows.into_iter().map(option).collect();
        }
        // A model under Favorites or Recent stays in its provider group too.
        let (free, paid): (Vec<&Row>, Vec<&Row>) =
            self.rows.iter().partition(|row| row.category.as_deref() == Some("Free"));
        // A deprecated favorite has no row, and keeps its provider inline.
        let pinned = |mut option: SelectOption<Model>| {
            if let Some(row) = self.rows.iter().find(|row| row.value == option.value) {
                with_facts(&mut option, row);
            }
            option
        };
        self.favorites
            .iter()
            .chain(&self.recents)
            .cloned()
            .map(pinned)
            .chain(self.collapsed(paid, option))
            .chain(self.collapsed(free, option))
            .collect()
    }
}

impl Catalog {
    /// Shares `expanded` across the catalogs of one dialog, and draws a collapsed row in `muted`.
    fn expanding(mut self, expanded: Rc<RefCell<HashSet<String>>>, muted: Color) -> Self {
        self.expanded = expanded;
        self.muted = muted;
        self
    }

    /// Each group shows the newest version of a model and one muted `+N more` row at its end for the
    /// rest, until Enter on that row expands the group. The current, favorite and recent models always show.
    fn collapsed(&self, rows: Vec<&Row>, option: impl Fn(&Row) -> SelectOption<Model>) -> Vec<SelectOption<Model>> {
        let mut newest = HashSet::new();
        let mut hidden = 0;
        let mut options = Vec::new();
        for (at, row) in rows.iter().enumerate() {
            let category = row.category.clone().unwrap_or_default();
            let kept = row.favorite
                || row.recent != usize::MAX
                || self.current.as_ref() == Some(&row.value)
                || self.expanded.borrow().contains(&category);
            // Rows are newest first, so the first of a version group is its newest.
            let first = row.version.as_ref().is_none_or(|version| newest.insert((row.provider_id(), version)));
            if kept || first {
                options.push(option(row));
            } else {
                hidden += 1;
            }
            if hidden > 0 && rows.get(at + 1).is_none_or(|next| next.category != row.category) {
                let title = format!("+{hidden} more");
                let mut older = SelectOption::new(title.clone(), Model::new(&category, ""));
                older.category = row.category.clone();
                older.title_spans = Some(vec![(title, Some(self.muted))]);
                options.push(older);
                hidden = 0;
            }
        }
        options
    }
}

/// The row's facts show under the list while it is highlighted.
fn with_facts(option: &mut SelectOption<Model>, row: &Row) {
    option.detail = Some(select::Detail::Text(row.facts.clone()));
}

/// `title` without its version numbers, so that `GPT-6.2 Sol` and `GPT-6.1 Sol` read the same while `gpt-oss-20b` and
/// `gpt-oss-120b` do not: a number goes unless a letter or digit follows it.
fn unversioned(title: &str) -> String {
    let chars: Vec<char> = title.to_lowercase().chars().collect();
    let mut kept = String::new();
    let mut at = 0;
    while at < chars.len() {
        if !chars[at].is_ascii_digit() {
            kept.push(chars[at]);
            at += 1;
            continue;
        }
        let start = at;
        while chars
            .get(at)
            .is_some_and(|c| c.is_ascii_digit() || (*c == '.' && chars.get(at + 1).is_some_and(char::is_ascii_digit)))
        {
            at += 1;
        }
        if chars.get(at).is_some_and(|c| c.is_alphanumeric()) {
            kept.extend(&chars[start..at]);
        }
    }
    kept.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The line of facts shown under the list for the highlighted model, each only when the model has it: the context window, the price in dollars per million input and output tokens (or `Free`),
/// the release month, and `beta` or `alpha` from the status.
fn facts(model: &ModelInfo) -> String {
    let context = (model.limit.context > 0).then(|| format!("{} context", tokens(model.limit.context)));
    let price = match model.cost.first() {
        _ if is_free(model) => Some("Free".to_owned()),
        Some(cost) => Some(format!("${}/${} per 1M tokens", dollars(cost.input), dollars(cost.output))),
        None => None,
    };
    // Release dates are days, so the month is read in UTC.
    let released = model.time.released as i64;
    let month = (released > 0).then(|| {
        let date = opencode_util::time::Date::from_days(released.div_euclid(86_400_000));
        format!("{} {}", opencode_util::time::MONTHS[date.month as usize - 1], date.year)
    });
    let tag = match model.status {
        ModelInfoStatus::Beta => Some("beta".to_owned()),
        ModelInfoStatus::Alpha => Some("alpha".to_owned()),
        _ => None,
    };
    [context, price, month, tag].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// Marks a favorite in the trailing slot, which only marks favorites.
fn marked(option: &mut SelectOption<Model>, favorite: bool, marker: Color) {
    if favorite {
        option.footer = Some("*".to_owned());
        option.footer_fg = Some(marker);
    }
}

/// `ModelDetail`: the selected model's price (unless `price` is false), input modalities, context window, and
/// reasoning support, below the list. Only the free models picker shows it.
pub fn detail(model: &ModelInfo, price: bool) -> select::Detail {
    let model = model.clone();
    select::Detail::View(Rc::new(move |cx| {
        let (app, theme) = (&cx.app, &cx.theme);
        let cost = if is_free(&model) {
            "Free".to_owned()
        } else {
            model
                .cost
                .first()
                .map_or(String::new(), |cost| format!("${}/${}", dollars(cost.input), dollars(cost.output)))
        };
        let mut facts: Vec<String> = vec![
            model.capabilities.input.iter().map(|value| modality(value)).collect::<Vec<_>>().join(", "),
            tokens(model.limit.context),
        ];
        if !model.variants.is_empty() {
            facts.push("Reasoning".to_owned());
        }
        let list = |items: Vec<String>| {
            let spans: Vec<Span> = items
                .into_iter()
                .filter(|item| !item.is_empty())
                .enumerate()
                .flat_map(|(index, item)| {
                    let separator = (index > 0).then(|| " · ".fg(theme.neutral().step(400)));
                    separator.into_iter().chain([item.fg(theme.text.muted)])
                })
                .collect();
            Text::new(app, spans).wrap(WrapMode::None).shrink(0.0)
        };
        let row = View::new(app).row().gap(2).justify(Justify::SpaceBetween);
        if price {
            row.add(&Text::new(app, cost.as_str()).fg(theme.text.muted).wrap(WrapMode::None));
        } else {
            row.justify(Justify::Start);
        }
        row.add(&list(facts));
        row.as_any()
    }))
}

fn dollars(value: f64) -> String {
    format!("{}", (value * 100.0).round() / 100.0)
}

fn modality(value: &str) -> String {
    if value == "pdf" {
        return "PDF".to_owned();
    }
    let mut chars = value.chars();
    chars.next().map_or(String::new(), |first| first.to_uppercase().chain(chars).collect())
}

fn tokens(value: i64) -> String {
    if value >= 1_000_000 {
        return format!("{}M", (value as f64 / 100_000.0).round() / 10.0);
    }
    if value >= 1_000 {
        return format!("{}K", (value as f64 / 1_000.0).round());
    }
    value.to_string()
}

/// Models to select right after a sign-in instead of opening the picker; the same table as the TypeScript clients.
const SIGN_IN_DEFAULTS: &[(&str, &str, &str)] = &[("google-ai-plan", "gemini-4-hydrogen", "high")];

/// `openAfterSignIn`: selects the provider's recommended model, or lists the models the integration just connected.
pub fn show_after_sign_in(local: &Rc<Local>, integration: Option<String>) {
    let preset = integration.as_deref().and_then(|id| SIGN_IN_DEFAULTS.iter().find(|(provider, ..)| *provider == id));
    let Some(&(provider, model_id, variant)) = preset else { return show(local, integration) };
    let model = Model::new(provider, model_id);
    let Some(info) = local.model_info(&model) else { return show(local, integration) };
    local.set(&model, true);
    if info.variants.iter().any(|item| item.id == variant) {
        local.set_variant(Some(variant));
    }
    local.dialogs.clear();
}

/// `DialogModel`'s `select`: selects the model, then offers its variants unless the current one still applies.
pub fn choose(local: &Rc<Local>, model: &Model) {
    local.set(model, true);
    let variants = local.variants();
    let current = local.variant();
    if current.is_some_and(|current| variants.contains(&current)) {
        local.dialogs.clear();
        return;
    }
    if !variants.is_empty() {
        crate::dialogs::variant::show(local);
        return;
    }
    local.dialogs.clear();
}

/// Selects `model` and `variant` in one step, without the variant dialog.
fn choose_variant(local: &Rc<Local>, model: &Model, variant: &str) {
    local.set(model, true);
    local.set_variant(Some(variant));
    local.dialogs.clear();
}

pub fn connect(local: &Rc<Local>) {
    crate::dialogs::integration::show(local, Some(crate::dialogs::integration::show_models()));
}

pub fn install(tui: &Rc<Tui>) {
    let local = tui.local.clone();
    let command = |id: &str, run: fn(&Rc<Local>)| {
        TuiCommand::new(id, bind!(local, |local, _, _| run(&local))).bind(Bind::Off).group("Agent")
    };
    let slash = |name: &str, aliases: &[&str]| Slash::new(name).aliases(aliases.iter().copied());
    let commands = vec![
        command("model.list", |local| show(local, None))
            .title("Switch model")
            .palette()
            .suggested(opentui::keymap::Condition::Always)
            .slash(slash("models", &[])),
        command("model.cycle_recent", |local| local.cycle(1)).title("Model cycle"),
        command("model.cycle_recent_reverse", |local| local.cycle(-1)).title("Model cycle reverse"),
        command("model.cycle_favorite", |local| local.cycle_favorite(1)).title("Favorite cycle"),
        command("model.cycle_favorite_reverse", |local| local.cycle_favorite(-1)).title("Favorite cycle reverse"),
        command("agent.list", crate::dialogs::agent::show).title("Switch agent").palette().slash(slash("agents", &[])),
        command("usage.show", crate::dialogs::usage::show).title("View usage").palette().slash(slash("usage", &[])),
        command("agent.cycle", |local| local.move_agent(1)).title("Agent cycle"),
        command("variant.cycle", |local| local.cycle_variant()).title("Variant cycle").palette(),
        command("variant.list", |local| {
            if local.variants().is_empty() {
                local.toasts.show(
                    ToastOptions::new(Variant::Info, "The current model does not support any variants.")
                        .title("No variants available"),
                );
                return;
            }
            crate::dialogs::variant::show(local);
        })
        .title("Switch model variant")
        .palette_when(opentui::keymap::Condition::when(bind!(local, |local| !local.variants().is_empty())))
        .slash(slash("variants", &["thinking", "effort"])),
        command("agent.cycle.reverse", |local| local.move_agent(-1)).title("Agent cycle reverse"),
    ];
    let names: Vec<String> = commands.iter().filter_map(|command| command.id.clone()).collect();
    let layers = [KeymapLayer::global(commands), KeymapLayer::default().bindings(names)];
    for layer in layers {
        match tui.keymap.layer(layer) {
            Ok(disposer) => local.layers.borrow_mut().push(disposer),
            Err(error) => log::error!("model keymap layer: {error}"),
        }
    }
    let listener = local.subscribe(bind!(local, |local| {
        local.load_served_usage();
        usage_alerts(&local);
    }));
    local.layers.borrow_mut().push(listener);
    local.load();
}

/// Apply startup agent and model choices when their catalogs and saved preferences are available.
pub fn startup(local: &Rc<Local>, agent: Option<String>, model: Option<Model>) {
    if agent.is_none() && model.is_none() {
        return;
    }
    local.startup_agent.replace(agent.clone());
    local.startup_model.replace(model.clone());
    let pending = Rc::new(RefCell::new(Some((agent, model))));
    let listener: Rc<RefCell<Option<Disposer>>> = Rc::default();
    let apply = {
        let pending = pending.clone();
        let listener = listener.clone();
        bind!(local, |local| {
            if !local.ready() || !local.catalog_ready() || local.agents().is_empty() {
                return;
            }
            let Some((agent, model)) = pending.borrow_mut().take() else { return };
            drop(listener.borrow_mut().take());
            if let Some(agent) = agent {
                local.set_agent(&agent);
            }
            // A session opened at startup keeps its own model; the flag still updates recents.
            match model {
                Some(model) if local.route().is_some() => local.add_recent_valid(&model),
                Some(model) => local.set(&model, true),
                None => {}
            }
        })
    };
    *listener.borrow_mut() = Some(local.subscribe(apply.clone()));
    apply();
}

/// Warn once per model as it approaches and reaches a limit.
pub fn usage_alerts(local: &Local) {
    use crate::dialogs::usage::{Level, format_dollars, format_reset, level};
    if local.route().is_none() {
        return;
    }
    let Some((model, usage)) = local.current_usage() else { return };
    let level = level(&usage, &model);
    if level == Level::Plenty {
        return;
    }
    let reached = level == Level::Reached;
    let key = format!("{}/{}:{}", model.provider_id.0, model.id, if reached { "reached" } else { "low" });
    if !local.warned.borrow_mut().insert(key) {
        return;
    }
    let toast = if reached {
        ToastOptions::new(Variant::Error, format!("Resets {}", format_reset(usage.resets_at)))
            .title(format!("{} limit reached", model.name))
            .action("Switch model", bind!(local.this, |local| show(&local, None)))
    } else {
        ToastOptions::new(
            Variant::Warning,
            format!("{} left · resets {}", format_dollars(usage.left), format_reset(usage.resets_at)),
        )
        .title(format!("Running low on {}", model.name))
        .action("View usage", bind!(local.this, |local| crate::dialogs::usage::show(&local)))
    };
    local.toasts.show(toast);
}

/// The agent and model the prompt shows and submits: what the user chose here (`useLocal`), once this
/// state has its catalog.
pub fn prompt_selection(tui: &Tui) -> Option<crate::prompt::metadata::Selection> {
    let local = &tui.local;
    let agent = local.agent().filter(|_| local.catalog_ready())?;
    let model = local.selection().map(|selection| crate::prompt::metadata::Choice {
        provider_id: selection.model.provider_id,
        model_id: selection.model.model_id,
        variant: selection.variant,
    });
    Some(crate::prompt::metadata::Selection { agent, model })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_info(provider: &str, id: &str, free: bool, status: &str) -> ModelInfo {
        let input = if free { 0.0 } else { 1.0 };
        serde_json::from_value(serde_json::json!({
            "id": id,
            "modelID": id,
            "providerID": provider,
            "name": id,
            "status": status,
            "enabled": true,
            "capabilities": { "input": ["text"], "output": ["text"], "tools": true },
            "cost": [{ "input": input, "output": input * 3.0, "cache": { "read": 0.0, "write": 0.0 } }],
            "limit": { "context": 1000, "output": 1000 },
            "time": { "released": 0 },
            "variants": [],
        }))
        .unwrap()
    }

    #[test]
    fn balance_twins_marks_only_active_paid_opencode_copies_of_go_models() {
        let models = [
            model_info("opencode", "deepseek-v4.1-flash", false, "active"),
            model_info("opencode", "claude-sonnet-5", false, "active"),
            model_info("opencode", "glm-5.3", true, "active"),
            model_info("opencode", "old-zen", false, "deprecated"),
            model_info("opencode", "old-go", false, "active"),
            model_info("opencode-go", "deepseek-v4.1-flash", false, "active"),
            model_info("opencode-go", "glm-5.3", false, "active"),
            model_info("opencode-go", "old-zen", false, "active"),
            model_info("opencode-go", "old-go", false, "deprecated"),
        ];
        assert_eq!(balance_twins(&models), HashSet::from(["deepseek-v4.1-flash"]));

        let without_go = [
            model_info("opencode", "deepseek-v4.1-flash", false, "active"),
            model_info("deepseek", "deepseek-v4.1-flash", false, "active"),
        ];
        assert!(balance_twins(&without_go).is_empty());
    }

    #[test]
    fn with_balance_formats_inline_and_group_labels() {
        assert_eq!(with_balance(None, true).as_deref(), Some("Pay as you go · uses balance"));
        assert_eq!(with_balance(Some(""), true).as_deref(), Some("Pay as you go · uses balance"));
        assert_eq!(with_balance(Some("OpenCode"), true).as_deref(), Some("OpenCode · uses balance"));
        assert_eq!(with_balance(None, false), None);
        assert_eq!(with_balance(Some("OpenCode"), false).as_deref(), Some("OpenCode"));
    }

    #[test]
    fn go_first_pairs_go_ahead_of_opencode_without_disturbing_other_rows() {
        fn pair<'a>(item: &'a (&str, &str)) -> (&'a str, &'a str) {
            *item
        }
        let unmatched = vec![("opencode", "kimi-k3"), ("opencode-go", "glm-5.3")];
        assert_eq!(go_first(unmatched.clone(), pair), unmatched);

        // Exhaustive over all 24 permutations of one twin pair plus two unrelated models.
        let mut perms = vec![Vec::new()];
        for item in [("opencode", "m"), ("opencode-go", "m"), ("openai", "a"), ("anthropic", "b")] {
            perms = perms
                .into_iter()
                .flat_map(|perm| {
                    (0..=perm.len()).map(move |at| {
                        let mut next = perm.clone();
                        next.insert(at, item);
                        next
                    })
                })
                .collect();
        }
        for perm in perms {
            let earliest = perm.iter().position(|item| item.1 == "m").unwrap();
            let out = go_first(perm.clone(), pair);
            assert_eq!(out[earliest], ("opencode-go", "m"), "{perm:?} -> {out:?}");
            assert_eq!(out[earliest + 1], ("opencode", "m"), "{perm:?} -> {out:?}");
            assert!(
                out.iter().filter(|item| item.1 != "m").eq(perm.iter().filter(|item| item.1 != "m")),
                "{perm:?} -> {out:?}"
            );
        }
    }
}
