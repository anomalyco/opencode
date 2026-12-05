//! Model picker for users without a connected provider.

use opencode_api::generated::ModelInfoStatus;
use opencode_local::model_pref::Model;
use opencode_ui::fuzzy;
use opencode_ui::select::{ActionRun, SelectAction};

use crate::dialogs::model::{self, is_free};
use crate::local::Local;
use crate::prelude::*;

pub fn show(local: &Rc<Local>) {
    let weak = Rc::downgrade(local);
    local.dialogs.replace(
        bind!(weak, |local, cx| {
            // Favoriting does not reorder the list until the dialog is reopened.
            let favorites: Vec<String> = local.favorite().iter().map(Model::key).collect();
            let recent: Vec<String> = local.recent().iter().map(Model::key).collect();
            let marker = cx.theme.text.formfield.selected;
            let options: select::Options<Model> =
                Rc::new(bind!(local, |local, query: &str| options(&local, query, &favorites, &recent, marker)));
            let mut props = SelectProps::dynamic("Free models", options.clone());
            props.description = Some("Connect a provider for access to more models".to_owned());
            props.flat = true;
            props.skip_filter = true;
            props.current = local.standard();
            props.on_select =
                Some(Rc::new(bind!(local, |local, option: &SelectOption<Model>| model::choose(&local, &option.value))));
            let connect = Rc::new(bind!(local, |local| model::connect(&local)));
            let favorite_title = bind!(local, |local, option: Option<&SelectOption<Model>>| {
                let favorite = option.is_some_and(|option| local.favorite().contains(&option.value));
                String::from(if favorite { "unfavorite" } else { "favorite" })
            }, else String::from("favorite"));
            props.actions = vec![
                SelectAction {
                    run: ActionRun::Dialog(connect),
                    ..SelectAction::new("model.dialog.provider", "connect provider", |_| {})
                },
                SelectAction {
                    title: Rc::new(favorite_title),
                    ..SelectAction::new("model.dialog.favorite", "favorite", {
                        bind!(local, |local, option| local.toggle_favorite(&option.value))
                    })
                },
            ];
            let (view, handle) = select::select(cx, props);
            cx.on_close(local.subscribe(move || handle.set_options(options(&handle.filter()))));
            view
        }, else View::new(&cx.app)),
        None,
        DialogOptions::default(),
    );
}

fn options(
    local: &Local,
    query: &str,
    favorites: &[String],
    recent: &[String],
    marker: Color,
) -> Vec<SelectOption<Model>> {
    let favorite_now = local.favorite();
    let all: Vec<SelectOption<Model>> = local.models(|models| {
        models
            .iter()
            .filter(|model| !matches!(model.status, ModelInfoStatus::Deprecated) && is_free(model))
            // A model's faster and slower speeds are chosen with the speed selector.
            .filter(|model| !crate::local::is_speed_in(models, model))
            .map(|model| {
                let value = Model::new(&model.provider_id.0, &model.id);
                let mut option = SelectOption::new(model.name.clone(), value.clone());
                if favorite_now.contains(&value) {
                    option.footer = Some("*".to_owned());
                    option.footer_fg = Some(marker);
                }
                option.detail = Some(model::detail(model, false));
                option
            })
            .collect()
    });
    let favored = |option: &SelectOption<Model>| !favorites.contains(&option.value.key());
    let needle = query.trim();
    if !needle.is_empty() {
        let scores = vec![std::cell::Cell::new(0.0); all.len()];
        let record = |keys: &[f64; 1], _: f64, index: usize| {
            scores[index].set(keys[0]);
            keys[0]
        };
        let mut matches =
            fuzzy::go_scored(needle, &all, |option| [Some(option.title.as_str())], record, 0.0, usize::MAX);
        // fuzzysort returns equal scores in heap order; keep the server's order, which is newest first.
        matches.sort_by(|&a, &b| scores[b].get().total_cmp(&scores[a].get()).then(a.cmp(&b)));
        let mut found: Vec<SelectOption<Model>> = matches.into_iter().map(|index| all[index].clone()).collect();
        found.sort_by_key(favored);
        return found;
    }
    // Favorites first, then most recently used, then the server's order.
    let rank =
        |option: &SelectOption<Model>| recent.iter().position(|key| *key == option.value.key()).unwrap_or(usize::MAX);
    let mut sorted = all;
    sorted.sort_by_key(rank);
    sorted.sort_by_key(favored);
    sorted
}
