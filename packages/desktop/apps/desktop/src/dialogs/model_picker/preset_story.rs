//! Model favorites with a mix of providers, effort levels, speeds and offers.
//! Variants cover the unfiltered list, search, speed selection and the details card. R replays.

use crate::pickers::PickerHost as _;
use rune::Play;
use serde_json::{Value, json};

use crate::App;
use crate::pickers::Kind;
use crate::pickers::presets::Preset;
use crate::pickers::presets::actions::{apply_preset, open_speeds};
use crate::pickers::presets::details::Card;
use crate::stories::{Story, Trigger, replay};

const KEYS: &[Trigger] = &[replay(open)];

const VARIANTS: &[(&str, usize)] = &[
    ("Favorites", 0),
    ("One favorite, another in use", 1),
    ("No favorites", 2),
    ("Search, discounted", 3),
    ("Search, several providers", 4),
    ("Search, a slip", 5),
    ("Search, free", 6),
    ("Search, a speed", 7),
    ("Speeds", 8),
    ("Details", 9),
    ("Search, name before version", 10),
    ("Recent, free and paid", 11),
];

fn efforts(names: &[&str]) -> Value {
    names.iter().map(|id| json!({ "id": id })).collect()
}

fn model(id: &str, provider: &str, name: &str, family: &str, input: f64, levels: &[&str]) -> Value {
    json!({
        "id": id, "providerID": provider, "name": name, "family": family, "variants": efforts(levels), "cost": [{ "input": input }],
        "capabilities": { "tools": true, "input": ["text"], "output": ["text"] },
        "limit": { "context": 128_000, "output": 32_000 },
    })
}

/// `m` reading `inputs` besides text, with a context window of `context` tokens.
fn reads(mut m: Value, inputs: &[&str], context: u64) -> Value {
    m["capabilities"]["input"] = std::iter::once("text").chain(inputs.iter().copied()).collect();
    m["limit"]["context"] = json!(context);
    m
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
    // ("haiku") or a full id ("claude-haiku-4-5"), with no family (`claude-agent/provider.ts`).
    let agent_opus = reads(model("opus", "claude-agent", "Opus 4.1", "", 0.0, FIVE), &["image", "pdf"], 200_000);
    let flagship = reads(model("gpt-5", "opencode", "GPT-5", "gpt", 2.0, FIVE), &["image", "pdf"], 400_000);
    let models = json!([
        reads(model("haiku", "claude-agent", "Haiku 4.5", "", 0.0, FIVE), &["image", "pdf"], 200_000),
        reads(model("claude-haiku-4-5", "claude-agent", "Haiku 4.5", "", 0.0, FIVE), &["image", "pdf"], 200_000),
        agent_opus,
        at_speed(&agent_opus, "fast", true, 2.0),
        reads(model("sonnet", "claude-agent", "Sonnet 4.5", "", 0.0, FIVE), &["image", "pdf"], 200_000),
        reads(model("claude-opus-4-1", "opencode", "Claude Opus 4.1", "claude-opus", 5.0, FIVE), &["image", "pdf"], 200_000),
        offered(reads(model("gemini-2.5-pro", "opencode", "Gemini 2.5 Pro", "gemini", 2.5, &["low", "medium", "high"]), &["image", "pdf", "audio", "video"], 1_048_576), 0.5, "2027-01-01"),
        flagship,
        model("gpt-6.3-sol", "opencode", "GPT-6.3 Sol", "gpt-sol", 2.0, FIVE),
        model("gpt-5.6-sol", "opencode", "GPT-5.6 Sol", "gpt-sol", 2.0, FIVE),
        model("gpt-6.3-astra", "opencode", "GPT-6.3 Astra", "gpt-astra", 8.0, FIVE),
        at_speed(&flagship, "flex", false, 0.5),
        at_speed(&flagship, "fast", true, 2.0),
        offered(at_speed(&flagship, "ultrafast", true, 6.0), 0.5, "2027-03-01"),
        model("glm-4.5", "opencode", "GLM-4.5", "glm", 1.0, THREE),
        model("glm-4.5-air", "opencode", "GLM-4.5 Air", "glm", 0.3, THREE),
        model("deepseek-v3", "opencode", "DeepSeek V3", "deepseek", 0.3, THREE),
        model("deepseek-v3-free", "opencode", "DeepSeek V3 Free", "deepseek", 0.0, THREE),
        model("deepseek-v4.1-flash-free", "opencode", "DeepSeek V4.1 Flash 1214 Free", "deepseek", 0.0, THREE),
        model("deepseek-v4.1-flash", "console-fireworks-ai", "DeepSeek V4.1 Flash 1214", "deepseek", 0.3, THREE),
        model("deepseek-v4-flash", "console-deepseek", "DeepSeek V4 Flash Latest", "deepseek", 0.3, THREE),
        model("big-pickle", "opencode", "Big Pickle", "pickle", 0.0, NONE),
        model("flint-1.1-free", "opencode", "Flint 1.1 Free", "flint", 0.0, NONE),
        model("nimbus-3-free", "opencode", "Nimbus 3 (Free)", "nimbus", 0.0, NONE),
        model("quartz-mini-free", "opencode", "Quartz Mini Free", "quartz", 0.0, NONE),
        model("ember-2-free", "opencode", "Ember 2 Free", "ember", 0.0, NONE),
        model("tundra-free", "opencode", "Tundra Free", "tundra", 0.0, NONE),
        model("deepseek-v3", "console-deepseek", "DeepSeek V3", "deepseek", 0.3, THREE),
        model("deepseek-r1", "console-deepseek", "DeepSeek R1", "deepseek", 1.0, THREE),
        model("deepseek-v3-0324", "console-fireworks-ai", "DeepSeek V3", "deepseek", 0.3, THREE),
        model("glm-4p5", "console-fireworks-ai", "GLM-4.5", "glm", 1.0, THREE),
        model("glm-4p5-turbo", "console-fireworks-ai", "GLM-4.5 Turbo", "glm", 1.5, THREE),
        // Its letters hold "glm" in order: a search for GLM used to list it among them.
        reads(model("gemini-2.5-flash-mini", "console-google", "Gemini 2.5 Flash Mini", "gemini", 2.0, &["low", "high"]), &["image", "pdf", "audio", "video"], 1_048_576),
        model("glm-4.5", "console-manhattan-glm", "GLM-4.5", "glm", 1.0, THREE),
        model("glm-4.5", "console-z-ai", "GLM-4.5", "glm", 1.0, THREE),
        model("glm-4.6", "console-z-ai", "GLM-4.6", "glm", 1.2, THREE),
        reads(model("kimi-k2.5", "opencode-go", "Kimi K2.5", "kimi", 1.0, &["none", "high"]), &["image", "video"], 262_144),
        offered(model("glm-4.5", "opencode-go", "GLM-4.5", "glm", 1.0, &["none", "high"]), 0.0, "2026-12-14"),
    ]);
    let providers = json!([
        { "id": "claude-agent", "name": "Claude Agent" },
        { "id": "opencode", "name": "Anomaly / OpenCode API", "integrationID": "opencode" },
        { "id": "opencode-go", "name": "Anomaly / OpenCode Go", "integrationID": "opencode" },
        { "id": "console-deepseek", "name": "Anomaly / DeepSeek", "integrationID": "opencode" },
        { "id": "console-fireworks-ai", "name": "Anomaly / Fireworks AI", "integrationID": "opencode" },
        { "id": "console-google", "name": "Anomaly / Google", "integrationID": "opencode" },
        { "id": "console-manhattan-glm", "name": "Anomaly / Manhattan GLM-4.5 Dedicated Capacity", "integrationID": "opencode" },
        { "id": "console-z-ai", "name": "Anomaly / Z.AI", "integrationID": "opencode" },
    ]);
    (models, providers)
}

fn preset(provider: &str, id: &str, variant: &str) -> Preset {
    Preset { provider_id: provider.into(), model_id: id.into(), variant: Some(variant.into()), speed: None }
}

fn seed(s: &mut App) {
    s.finish_stream();
    let (models, providers) = catalog();
    let pk = &mut s.composer_ext.pickers;
    pk.load_live(&models, &json!([{ "id": "build" }]));
    pk.load_providers(&providers);
    pk.prefs = Default::default();
    pk.presets_store = Default::default();
    let variant = *s.fixture_run.variant;
    if variant == 11 {
        pk.prefs.set_variant("console-fireworks-ai:deepseek-v4.1-flash", "high");
        pk.prefs.set_variant("console-deepseek:deepseek-v4-flash", "high");
        pk.prefs.recent.extend(["console-fireworks-ai:deepseek-v4.1-flash", "console-deepseek:deepseek-v4-flash"].map(str::to_owned));
        apply_preset(s, &preset("opencode", "deepseek-v4.1-flash-free", "high"));
        return;
    }
    // Same model, different saved efforts. Leave Air and Turbo unset, as on first use.
    if variant != 2 {
        pk.prefs.set_variant("opencode:glm-4.5", "high");
        pk.prefs.set_variant("console-fireworks-ai:glm-4p5", "low");
        pk.prefs.set_variant("console-manhattan-glm:glm-4.5", "max");
        pk.prefs.set_variant("console-z-ai:glm-4.5", "high");
    }
    let haiku = preset("claude-agent", "haiku", "high");
    let console_opus = preset("opencode", "claude-opus-4-1", "high");
    let favorites: Vec<Preset> = match variant {
        1 => vec![haiku.clone()],
        2 => Vec::new(),
        _ => vec![
            haiku.clone(),
            Preset { speed: Some("fast".into()), ..preset("claude-agent", "opus", "high") },
            console_opus.clone(),
            preset("opencode", "gemini-2.5-pro", "medium"),
            preset("console-z-ai", "glm-4.6", "high"),
            preset("opencode-go", "kimi-k2.5", "high"),
        ],
    };
    let pk = &mut s.composer_ext.pickers;
    pk.prefs.favorites = favorites.iter().map(Preset::key).collect();
    pk.presets_store.save(favorites);
    // The model in use: a favorite, or beside the favorites when it is not one.
    apply_preset(s, if matches!(variant, 1 | 2) { &console_opus } else { &haiku });
    // A new user has no recent models.
    if variant != 2 {
        let used = ["claude-agent:sonnet", "opencode:gpt-5", "console-z-ai:glm-4.5", "opencode-go:kimi-k2.5"];
        s.composer_ext.pickers.prefs.recent.extend(used.map(str::to_owned));
    }
}

fn open(s: &mut App, _: &mut Play<App>) {
    seed(s);
    let variant = *s.fixture_run.variant;
    s.composer.focused = false;
    s.open_picker(Kind::Model);
    let search = |s: &mut App, query: &str| {
        let pk = &mut s.composer_ext.pickers;
        *pk.search = rune::TextEdit::new(query);
        pk.search.focused = true;
        pk.preset_menu.active.clear();
    };
    match variant {
        3 => search(s, "discounted"),
        4 => search(s, "glm"),
        5 => search(s, "gemiin"),
        6 => search(s, "free"),
        7 => search(s, "fast"),
        8 => {
            s.composer_ext.pickers.preset_menu.active = "model:opencode:gpt-5".into();
            open_speeds(s, true);
        }
        // Gemini 2.5 Pro, the favorite that reads everything.
        9 => *s.composer_ext.pickers.preset_details = Card::Shown { row: "preset:3".into() },
        10 => search(s, "sol6"),
        _ => {}
    }
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::composer("Pickers/Model presets", KEYS).variants(VARIANTS),
]);

// The same picker in a full fixture session, closed and ready to open from the composer.
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("model-presets", |s| {
        crate::scenes::open_scene(s);
        seed(s);
        apply_preset(s, &preset("opencode", "gpt-5", "high"));
    }),
]);
