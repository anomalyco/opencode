//! Model selection, favorites, and usage alerts.

use std::collections::{HashMap, HashSet};

use opencode_api::generated::{ModelInfo, ModelInfoStatus, ProviderInfo};
use opencode_api::js::locale_compare;
use opencode_local::model_pref::Model;
use opencode_ui::fuzzy;
use opencode_ui::keymap::Slash;
use opencode_ui::select::{ActionRun, SelectAction};

use crate::local::{Local, ModelIndex};
use crate::prelude::*;

pub fn is_free(model: &ModelInfo) -> bool {
    !model.cost.is_empty() && model.cost.iter().all(|cost| cost.input == 0.0)
}

/// An option of the model list before it becomes a select row.
struct Row {
    value: Model,
    provider_name: String,
    title: String,
    category: Option<String>,
    favorite: bool,
    free: bool,
    /// Shown in the Favorites or Recent section, so left out of the provider groups below them.
    pinned: bool,
    /// A favorite when the dialog opened: first among search results (`prioritizeFavorites`).
    priority: bool,
    /// The position in the recent models, or `usize::MAX`: ranks search results under the `model-picker` experiment.
    recent: usize,
    /// The line of facts shown under the list while the row is highlighted (`facts`).
    facts: String,
    /// The model's variant IDs.
    variants: Vec<String>,
    /// With the experiment, the saved variant of the current or a recent model, shown beside its title.
    saved: Option<String>,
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
    /// Whether the list shows the Favorites and Recent sections while the filter is empty.
    sections: bool,
    favorites: Vec<SelectOption<Model>>,
    recents: Vec<SelectOption<Model>>,
    /// Every row, in list order.
    rows: Vec<Row>,
    /// The rows' titles and categories, prepared for search; with the `model-picker` experiment also their model and
    /// provider IDs.
    targets: fuzzy::Targets<4>,
    /// The rows' provider names and IDs, for the left side of a `provider/model` search.
    providers: fuzzy::Targets<2>,
    /// The `model-picker` experiment is on.
    experiment: bool,
    /// With the experiment, the width of the rows' provider column.
    provider_width: Option<u32>,
    /// The variant a search names for each model it lists, which Enter sets with the model.
    picked: RefCell<Vec<(Model, String)>>,
    /// Both experiments are on: older versions collapse into one row per group.
    collapse: bool,
    current: Option<Model>,
    /// The groups whose older versions show, by category; kept while the dialog is open.
    expanded: Rc<RefCell<HashSet<String>>>,
    muted: Color,
    marker: Color,
}

/// `sortModelOptions`: OpenCode Go, then OpenCode, then by provider name, free models first; stable otherwise.
fn sort_rows<R: std::borrow::Borrow<Row>>(rows: &mut [R], grouped: bool) {
    rows.sort_by(|a, b| {
        let (a, b) = (a.borrow(), b.borrow());
        let provider = if grouped {
            (b.provider_id() == "opencode-go")
                .cmp(&(a.provider_id() == "opencode-go"))
                .then((b.provider_id() == "opencode").cmp(&(a.provider_id() == "opencode")))
        } else {
            std::cmp::Ordering::Equal
        };
        let name =
            if grouped { locale_compare(a.provider_name(), b.provider_name()) } else { std::cmp::Ordering::Equal };
        provider.then(name).then(b.free.cmp(&a.free))
    });
}

/// The provider order of the `model-picker` experiment, copied from the desktop app's `popularProviders`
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

/// The tier of a search match under the `model-picker` experiment, best first: the lowercase `search` names the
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

pub fn show(local: &Rc<Local>, integration: Option<String>) {
    if !local.connected() && integration.is_none() {
        crate::dialogs::free_models::show(local);
        return;
    }
    open(local, integration, String::new());
}

/// The options the model dialog lists for `query` when it opens now; for tests.
pub fn options(local: &Local, query: &str) -> Vec<SelectOption<Model>> {
    Catalog::new(local, None, &local.favorite(), Color::TRANSPARENT).options(query)
}

fn open(local: &Rc<Local>, integration: Option<String>, filter: String) {
    local.dialogs.replace(
        bind!(local, |local, cx| {
            build(cx, &local, integration.clone(), &filter)
        }, else View::new(&cx.app)),
        None,
        // The `model-picker` experiment's rows carry a provider column, and a line of facts follows the list: Large
        // fits long provider names beside titles with a variant, and the whole line of facts.
        DialogOptions::new(if local.experiment("model-picker") { DialogSize::Large } else { DialogSize::Medium }),
    );
}

fn build(cx: &Rc<opencode_ui::dialog::DialogCx>, local: &Rc<Local>, integration: Option<String>, filter: &str) -> View {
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
    // The select's handle, for Enter on an `N older` row, which lists the group's older versions in place.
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
    props.current = local.standard();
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
                // An `N older` row is no model.
                bind!(local, |local, option: &SelectOption<Model>| if !option.value.model_id.is_empty() {
                    local.toggle_favorite(&option.value)
                })
            })
        },
    ];
    let (view, handle) = select::select(cx, props);
    select.replace(Some(handle.clone()));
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
            local.app.defer(move |_| open(&again, integration, filter));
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
        let favorites: Vec<Model> = if connected { favorites_at_open.to_vec() } else { Vec::new() };
        let favorite_now = local.favorite();
        let recents = local.recent();
        fn key(item: &Model) -> (&str, &str) {
            (item.provider_id.as_str(), item.model_id.as_str())
        }
        let favorites_set: HashSet<(&str, &str)> = favorites.iter().map(key).collect();
        let favorite_now_set: HashSet<(&str, &str)> = favorite_now.iter().map(key).collect();
        let priority_set: HashSet<(&str, &str)> = favorites_at_open.iter().map(key).collect();
        let recents_set: HashSet<(&str, &str)> = recents.iter().map(key).collect();
        let providers_by_id: HashMap<&str, &ProviderInfo> =
            providers.iter().map(|provider| (provider.id.0.as_str(), provider)).collect();
        let provider_of = |id: &str| providers_by_id.get(id).copied();
        let provider_name = |id: &str| provider_of(id).map_or_else(|| id.to_owned(), |provider| provider.name.clone());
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
                        .description(provider_name(&model.provider_id.0))
                        .category(category);
                    marked(&mut option, favorite_now_set.contains(&key(item)), marker);
                    Some(option)
                })
                .collect()
        };
        let favorite_options = section(&favorites, "Favorites");
        let recent_items: Vec<Model> =
            recents.iter().filter(|item| !favorites_set.contains(&key(item))).cloned().collect();
        let recent_options = section(&recent_items, "Recent");

        // OpenCode's own free models get their own group at the end of the list instead of joining "OpenCode".
        let free_group =
            |model: &ModelInfo| integration.is_none() && model.provider_id.0 == "opencode" && is_free(model);
        let mut rows: Vec<Row> = index
            .map(ModelIndex::models)
            .unwrap_or_default()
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
            // A model's faster and slower speeds are chosen with the speed selector.
            .filter(|model| index.is_none_or(|index| !index.is_speed(model)))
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
                    pinned: favorites_set.contains(&model_key) || recents_set.contains(&model_key),
                    priority: priority_set.contains(&model_key),
                    recent: recents.iter().position(|item| key(item) == model_key).unwrap_or(usize::MAX),
                    facts: facts(model),
                    variants: model.variants.iter().map(|variant| variant.id.clone()).collect(),
                    saved: None,
                    version: model.family.as_ref().map(|family| format!("{family}\n{}", unversioned(&model.name))),
                }
            })
            .collect();
        let experiment = local.experiment("model-picker");
        if experiment {
            let current = local.standard();
            for row in rows.iter_mut().filter(|row| row.recent != usize::MAX || current.as_ref() == Some(&row.value)) {
                row.saved = local.saved_variant(&row.value).filter(|variant| row.variants.contains(variant));
            }
        }
        if experiment && connected {
            let rank = |row: &Row| {
                POPULAR_PROVIDERS.iter().position(|id| *id == row.provider_id()).unwrap_or(POPULAR_PROVIDERS.len())
            };
            rows.sort_by(|a, b| {
                rank(a).cmp(&rank(b)).then_with(|| locale_compare(a.provider_name(), b.provider_name()))
            });
        } else {
            sort_rows(&mut rows, connected);
        }
        let targets = fuzzy::Targets::new(&rows, |row| {
            let ids = [row.value.model_id.as_str(), row.provider_id()].map(|id| experiment.then_some(id));
            [Some(row.title.as_str()), row.category.as_deref(), ids[0], ids[1]]
        });
        let providers = fuzzy::Targets::new(&rows, |row| [Some(row.provider_name()), Some(row.provider_id())]);
        // Each column as wide as its longest text, up to a cap; a column no row fills takes no room.
        // The provider column is as wide as the longest provider name, so that names such as `Anomaly / OpenCode Go`
        // show whole, up to a cap that leaves the title room.
        let provider_width = experiment
            .then(|| rows.iter().map(|row| row.provider_name().chars().count()).max().unwrap_or(0).min(32) as u32);
        Self {
            connected,
            sections,
            favorites: favorite_options,
            recents: recent_options,
            rows,
            targets,
            providers,
            experiment,
            provider_width,
            picked: RefCell::default(),
            collapse: experiment && local.experiment("model-picker-collapse"),
            current: local.standard(),
            expanded: Rc::default(),
            muted: Color::TRANSPARENT,
            marker,
        }
    }

    /// The indexes of the rows matching `needle`, best first; equal scores keep list order, which is newest first per
    /// provider. With the `model-picker` experiment, a search with `/` matches a model in either reading: the whole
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
        let mut matches = match needle.split_once('/').filter(|_| self.experiment) {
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

    /// With the experiment, a search of several words where one names a variant of the models the others find: those
    /// models, the variant, and the other words.
    fn variant_search(&self, needle: &str) -> Option<(Vec<usize>, String, String)> {
        let words: Vec<&str> = needle.split_whitespace().collect();
        if !self.experiment || words.len() < 2 {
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
            let (mut matches, variant, needle) = match self.variant_search(needle) {
                Some((found, variant, rest)) => (found, Some(variant), rest),
                None => (self.search(needle), None, needle.to_owned()),
            };
            let needle = needle.as_str();
            if self.experiment {
                let search = needle.split_once('/').map_or(needle, |(_, model)| model.trim()).to_lowercase();
                matches.sort_by_cached_key(|&index| {
                    let row = &self.rows[index];
                    (tier(row, &search), !row.priority, row.recent, index)
                });
            }
            let mut results: Vec<&Row> = matches.into_iter().map(|index| &self.rows[index]).collect();
            if !self.experiment {
                sort_rows(&mut results, false);
                results.sort_by_key(|row| !row.priority);
            }
            return results
                .into_iter()
                .map(|row| {
                    // Search results name the provider inline. Without a category, the trailing slot keeps the
                    // favorite marker instead of falling back to the provider name.
                    let mut option = SelectOption::new(row.title.clone(), row.value.clone());
                    option.description = Some(row.provider_name.clone());
                    marked(&mut option, row.favorite, self.marker);
                    let named = variant
                        .as_ref()
                        .and_then(|variant| row.variants.iter().find(|id| id.eq_ignore_ascii_case(variant)).cloned());
                    if let Some(named) = &named {
                        self.picked.borrow_mut().push((row.value.clone(), named.clone()));
                    }
                    self.columns(&mut option, row, named.as_deref());
                    option
                })
                .collect();
        }
        let whitespace = !query.is_empty();
        let option = |row: &Row| {
            let mut option = SelectOption::new(row.title.clone(), row.value.clone());
            option.category = row.category.clone();
            if whitespace {
                option.search_description = Some(row.provider_name.clone());
                option.search_footer = Some(if row.favorite { "*".to_owned() } else { String::new() });
            }
            marked(&mut option, row.favorite, self.marker);
            self.columns(&mut option, row, None);
            // Under its provider's header a row does not repeat the provider.
            if option.category.as_deref() == Some(row.provider_name()) {
                option.columns.clear();
            }
            option
        };
        if !self.connected {
            let mut rows: Vec<&Row> = self.rows.iter().collect();
            rows.sort_by_key(|row| !row.priority);
            return rows.into_iter().map(option).collect();
        }
        // With the experiment, a model under Favorites or Recent stays in its provider group too.
        let listed = self.rows.iter().filter(|row| !self.sections || !row.pinned || self.experiment);
        let (free, paid): (Vec<&Row>, Vec<&Row>) = listed.partition(|row| row.category.as_deref() == Some("Free"));
        // A deprecated favorite has no row, and keeps its provider inline.
        let pinned = |mut option: SelectOption<Model>| {
            if let Some(row) = self.rows.iter().find(|row| row.value == option.value) {
                self.columns(&mut option, row, None);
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

    /// With both experiments, each group shows the newest version of a model and one `N older` row at its end for the
    /// rest, until Enter on that row expands the group. The current, favorite and recent models always show.
    fn collapsed(&self, rows: Vec<&Row>, option: impl Fn(&Row) -> SelectOption<Model>) -> Vec<SelectOption<Model>> {
        let mut newest = HashSet::new();
        let mut hidden = 0;
        let mut options = Vec::new();
        for (at, row) in rows.iter().enumerate() {
            let category = row.category.clone().unwrap_or_default();
            let kept = !self.collapse
                || row.favorite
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
                let title = format!("{hidden} older");
                let mut older = SelectOption::new(title.clone(), Model::new(&category, ""));
                older.category = row.category.clone();
                older.title_spans = Some(vec![(title, Some(self.muted))]);
                options.push(older);
                hidden = 0;
            }
        }
        options
    }

    /// With the experiment, moves the provider out of the description into a column, the facts under the list, and shows
    /// `variant` (or the saved one) beside the title.
    fn columns(&self, option: &mut SelectOption<Model>, row: &Row, variant: Option<&str>) {
        let Some(width) = self.provider_width else { return };
        if let Some(variant) = variant.or(row.saved.as_deref()) {
            option.title = format!("{} · {variant}", row.title);
        }
        option.description = None;
        option.search_description = None;
        option.columns = vec![select::Column { text: row.provider_name().to_owned(), width }];
        option.detail = Some(select::Detail::Text(row.facts.clone()));
    }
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

/// The line of facts shown under the list for the highlighted model under the `model-picker` experiment, each only
/// when the model has it: the context window, the price in dollars per million input and output tokens (or `Free`),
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

/// Selects `model` and `variant` in one step, without the variant dialog (the `model-picker` experiment).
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
    let has_speeds = opentui::keymap::Condition::when(bind!(local, |local| !local.speeds().is_empty()));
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
        // Only for a model that has other speeds, so nothing about speeds shows for the rest.
        command("speed.cycle", |local| local.cycle_speed()).title("Speed cycle").palette().enabled(has_speeds.clone()),
        command("speed.list", crate::dialogs::speed::show)
            .title("Switch model speed")
            .palette()
            .enabled(has_speeds)
            .slash(slash("speed", &["fast"])),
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
