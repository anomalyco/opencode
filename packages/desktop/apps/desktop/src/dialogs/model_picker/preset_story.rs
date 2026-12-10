//! The storybook's `Pickers/Model presets`: the experimental preset menu
//! (`session_view::pickers::presets`, Settings › Experimental › Model presets) over a catalog
//! shaped like a Console workspace's: one model served by several of its providers, OpenCode's
//! free models, OpenCode Go and a Claude plan beside it, with speeds and offers. Each variant is a
//! state of the menu: its favorites (several, one beside another model in use, none), every
//! model, and searches whose rows name who serves them, a slip of the fingers, what's free and a
//! speed. R replays. `Pickers/Model presets, one list` is the same catalog as the one list
//! (`presets::list`, Settings › Experimental › Model favorites in one list): a new user, one
//! favorite beside another model in use, several favorites and its searches (a name, what's free,
//! what's discounted).

use crate::pickers::PickerHost as _;
use rune::Play;
use serde_json::{Value, json};

use crate::App;
use crate::pickers::Kind;
use crate::pickers::presets::Preset;
use crate::pickers::presets::actions::{apply_preset, open_speeds, set_view};
use crate::pickers::presets::state::PresetView;
use crate::stories::{Story, Trigger, replay};

const KEYS: &[Trigger] = &[replay(open)];

const VARIANTS: &[(&str, usize)] = &[
    ("Favorites", 0),
    ("One favorite, another in use", 1),
    ("No favorites", 2),
    ("All", 3),
    ("Search, several providers", 4),
    ("Search, a slip", 5),
    ("Search, free", 6),
    ("Search, a speed", 7),
    ("Speeds", 8),
];

fn efforts(names: &[&str]) -> Value {
    names.iter().map(|id| json!({ "id": id })).collect()
}

fn model(id: &str, provider: &str, name: &str, family: &str, input: f64, levels: &[&str]) -> Value {
    json!({ "id": id, "providerID": provider, "name": name, "family": family, "variants": efforts(levels), "cost": [{ "input": input }] })
}

/// `base` at another speed, as `/api/model` lists it: a model of its own that names its base.
fn at_speed(base: &Value, speed: &str, faster: bool, factor: f64) -> Value {
    let mut m = base.clone();
    let id = base["id"].as_str().unwrap_or_default();
    m["id"] = json!(format!("{id}-{speed}"));
    m["cost"] = json!([{ "input": base["cost"][0]["input"].as_f64().unwrap_or(1.0) * factor }]);
    m["speed"] = json!({ "base": id, "id": speed, "faster": faster });
    m
}

fn offered(mut m: Value, factor: f64, until: &str) -> Value {
    m["promotion"] = json!({ "factor": factor, "until": until });
    m
}

fn catalog() -> (Value, Value) {
    const FIVE: &[&str] = &["low", "medium", "high", "xhigh", "max"];
    const THREE: &[&str] = &["low", "high", "max"];
    const NONE: &[&str] = &[];
    // Claude Agent's models as its server lists them: under Claude Code's own ids, an alias
    // ("fable") or a full id ("claude-fable-5"), with no family (`claude-agent/provider.ts`).
    let agent_opus = model("opus", "claude-agent", "Opus 5.5", "", 0.0, FIVE);
    let sol = model("gpt-6.2-sol", "opencode", "GPT-6.2 Sol", "gpt", 2.0, FIVE);
    let models = json!([
        model("fable", "claude-agent", "Fable 5.2", "", 0.0, FIVE),
        model("claude-fable-5", "claude-agent", "Fable 5", "", 0.0, FIVE),
        agent_opus,
        at_speed(&agent_opus, "fast", true, 2.0),
        model("sonnet", "claude-agent", "Sonnet 5.5", "", 0.0, FIVE),
        model("claude-opus-5-5", "opencode", "Claude Opus 5.5", "claude-opus", 5.0, FIVE),
        offered(model("gemini-4-neon", "opencode", "Gemini 4 Neon", "gemini", 2.5, &["low", "medium", "high"]), 0.5, "2027-01-01"),
        sol,
        at_speed(&sol, "flex", false, 0.5),
        at_speed(&sol, "fast", true, 2.0),
        offered(at_speed(&sol, "ultrafast", true, 6.0), 0.5, "2027-03-01"),
        model("glm-5.3", "opencode", "GLM-5.3", "glm", 1.0, THREE),
        model("glm-5.3-air", "opencode", "GLM-5.3 Air", "glm", 0.3, THREE),
        model("deepseek-v4.1-flash", "opencode", "DeepSeek V4.1 Flash", "deepseek", 0.3, THREE),
        model("deepseek-v4.1-flash-free", "opencode", "DeepSeek V4.1 Flash Free", "deepseek", 0.0, THREE),
        model("big-pickle", "opencode", "Big Pickle", "pickle", 0.0, NONE),
        model("flint-1.1-free", "opencode", "Flint 1.1 Free", "flint", 0.0, NONE),
        model("nimbus-3-free", "opencode", "Nimbus 3 Free", "nimbus", 0.0, NONE),
        model("quartz-mini-free", "opencode", "Quartz Mini Free", "quartz", 0.0, NONE),
        model("ember-2-free", "opencode", "Ember 2 Free", "ember", 0.0, NONE),
        model("tundra-free", "opencode", "Tundra Free", "tundra", 0.0, NONE),
        model("deepseek-v4.1-flash", "console-deepseek", "DeepSeek V4.1 Flash", "deepseek", 0.3, THREE),
        model("deepseek-v4-pro", "console-deepseek", "DeepSeek V4 Pro", "deepseek", 1.0, THREE),
        model("deepseek-v4p1-flash", "console-fireworks-ai", "DeepSeek V4.1 Flash", "deepseek", 0.3, THREE),
        model("glm-5p3", "console-fireworks-ai", "GLM-5.3", "glm", 1.0, THREE),
        model("glm-5p3-turbo", "console-fireworks-ai", "GLM-5.3 Turbo", "glm", 1.5, THREE),
        // Its letters hold "glm" in order: a search for GLM used to list it among them.
        model("gemini-2.5-flash", "console-google", "Gemini 2.5 Flash", "gemini", 2.0, &["low", "high"]),
        model("glm-5.3", "console-manhattan-glm", "GLM-5.3", "glm", 1.0, THREE),
        model("glm-5.3", "console-z-ai", "GLM-5.3", "glm", 1.0, THREE),
        model("glm-5.4", "console-z-ai", "GLM-5.4", "glm", 1.2, THREE),
        model("kimi-k3", "opencode-go", "Kimi K3", "kimi", 1.0, &["none", "high"]),
        offered(model("glm-5.3", "opencode-go", "GLM-5.3", "glm", 1.0, &["none", "high"]), 0.0, "2026-12-14"),
    ]);
    let providers = json!([
        { "id": "claude-agent", "name": "Claude Agent" },
        { "id": "opencode", "name": "Anomaly / OpenCode API", "integrationID": "opencode" },
        { "id": "opencode-go", "name": "Anomaly / OpenCode Go", "integrationID": "opencode" },
        { "id": "console-deepseek", "name": "Anomaly / DeepSeek", "integrationID": "opencode" },
        { "id": "console-fireworks-ai", "name": "Anomaly / Fireworks AI", "integrationID": "opencode" },
        { "id": "console-google", "name": "Anomaly / Google", "integrationID": "opencode" },
        { "id": "console-manhattan-glm", "name": "Anomaly / Manhattan GLM-5.3", "integrationID": "opencode" },
        { "id": "console-z-ai", "name": "Anomaly / Z.AI", "integrationID": "opencode" },
    ]);
    (models, providers)
}

fn preset(provider: &str, id: &str, variant: &str) -> Preset {
    Preset { provider_id: provider.into(), model_id: id.into(), variant: Some(variant.into()), speed: None }
}

const LIST_VARIANTS: &[(&str, usize)] = &[
    ("New user", 2),
    ("One favorite, another in use", 1),
    ("Favorites", 0),
    ("Search", 4),
    ("Search, free", 6),
    ("Search, discounted", 10),
];

fn open(s: &mut App, play: &mut Play<App>) {
    open_as(s, play, false);
}

fn open_list(s: &mut App, play: &mut Play<App>) {
    open_as(s, play, true);
}

fn open_as(s: &mut App, _: &mut Play<App>, one_list: bool) {
    s.finish_stream();
    s.settings.model_presets = Some(true);
    s.settings.model_presets_list = Some(one_list);
    let (models, providers) = catalog();
    let pk = &mut s.composer_ext.pickers;
    pk.load_live(&models, &json!([{ "id": "build" }]));
    pk.load_providers(&providers);
    pk.prefs = Default::default();
    pk.presets_store = Default::default();
    let variant = *s.fixture_run.variant;
    let fable = preset("claude-agent", "fable", "high");
    let console_opus = preset("opencode", "claude-opus-5-5", "high");
    let favorites: Vec<Preset> = match variant {
        1 => vec![fable.clone()],
        2 => Vec::new(),
        _ => vec![
            fable.clone(),
            Preset { speed: Some("fast".into()), ..preset("claude-agent", "opus", "high") },
            console_opus.clone(),
            preset("opencode", "gemini-4-neon", "medium"),
            preset("console-z-ai", "glm-5.4", "high"),
            preset("opencode-go", "kimi-k3", "high"),
        ],
    };
    let pk = &mut s.composer_ext.pickers;
    pk.prefs.favorites = favorites.iter().map(Preset::key).collect();
    pk.presets_store.save(favorites);
    // The model in use: a favorite, or beside the favorites when it is not one.
    apply_preset(s, if matches!(variant, 1 | 2) { &console_opus } else { &fable });
    // What was used before it, for the one list's Recent. A new user has used nothing else.
    if variant != 2 {
        let used = ["claude-agent:sonnet", "opencode:gpt-6.2-sol", "console-z-ai:glm-5.3", "opencode-go:kimi-k3"];
        s.composer_ext.pickers.prefs.recent.extend(used.map(str::to_owned));
    }
    s.composer.focused = false;
    s.open_picker(Kind::Model);
    let mut tx = rune::Tx::default();
    let search = |s: &mut App, query: &str| {
        let pk = &mut s.composer_ext.pickers;
        pk.search = rune::TextEdit::new(query);
        pk.search.focused = true;
        pk.preset_menu.active.clear();
    };
    match variant {
        3 => set_view(s, PresetView::All, &mut tx),
        4 => search(s, "glm"),
        5 => search(s, "gemiin"),
        6 => search(s, "free"),
        7 => search(s, "fast"),
        10 => search(s, "discounted"),
        8 => {
            set_view(s, PresetView::All, &mut tx);
            s.composer_ext.pickers.preset_menu.active = "model:opencode:gpt-6.2-sol".into();
            open_speeds(s, true);
        }
        _ => {}
    }
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::composer("Pickers/Model presets", KEYS).variants(VARIANTS),
    Story::composer("Pickers/Model presets, one list", &[replay(open_list)]).variants(LIST_VARIANTS),
]);