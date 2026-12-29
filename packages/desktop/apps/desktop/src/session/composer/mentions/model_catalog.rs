use opencode_feature_mentions::CatalogStamp;
use opencode_kit::model::Model;
use rune::Tracked;

use crate::App;

pub(super) fn stamp(app: &App) -> Option<CatalogStamp> {
    let subagents = app.settings.subagent_model_mentions();
    if !subagents && !app.settings.catalog_mentions() {
        return None;
    }
    let pickers = &app.composer_ext.pickers;
    Tracked::token(&pickers.catalog).record();
    Some(CatalogStamp {
        subagents,
        id: Tracked::id(&pickers.catalog),
        version: Tracked::version(&pickers.catalog),
        visibility: subagents.then(|| pickers.model_visibility_stamp()),
    })
}

pub(super) fn models(app: &App, subagents: bool) -> Box<dyn Iterator<Item = &Model> + '_> {
    let pickers = &app.composer_ext.pickers;
    Box::new(pickers.catalog.models.iter().filter(move |model| {
        !subagents || (!model.is_speed() && pickers.visible(model))
    }))
}
