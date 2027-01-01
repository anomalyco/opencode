//! The connect dialog's steps that only a write reaches, as scenes (`--scene connect-models`):
//! a run that can't write still shows them. Each sets the step as the simulated server leaves
//! it: Simulated connected with its models, GitHub Copilot's device sign-in refused by the
//! simulated network, and Poe's browser sign-in waiting. The `-long` ones fill a step past the
//! dialog's height: 25 models, and an error many lines long.

use std::rc::Rc;

use opencode_kit::integration::{Authorization, Method, MethodKind};

use super::dialog::{ReturnTo, Step};
use super::machine::{Catalog, Paste, Retry, Sel, Signin, State};
use crate::App;

fn oauth(id: &str, label: &str) -> Method { Method { kind: MethodKind::Oauth, id: Some(id.into()), label: Some(label.into()), form: vec![] } }
fn api_key_method() -> Method { Method { id: Some("api".into()), kind: MethodKind::Key, label: Some("API key".into()), form: vec![] } }
fn sel(method: Method) -> Sel { Sel { attempt: 2, catalog: Rc::new(Catalog { integration: None, methods: vec![method] }), method: 0, answer: None } }
fn connect(state: State) -> Step { Step::Connect { back: ReturnTo::Picker, copied: None, connect: state } }

fn console_catalog() -> (Method, Method, Rc<Catalog>) {
    let (device, key) = (oauth("device", "Sign in with OpenCode"), api_key_method());
    let catalog = Rc::new(Catalog { integration: None, methods: vec![device.clone(), key.clone()] });
    (device, key, catalog)
}

fn browser_auth(attempt: &str, url: &str, instructions: &str, paste: bool, notice: Option<&str>) -> Authorization {
    Authorization {
        attempt: attempt.into(),
        url: url.into(),
        instructions: instructions.into(),
        code: false,
        paste,
        notice: notice.map(str::to_owned),
        created: 0,
        expires: 0,
    }
}

fn scene_model(provider: &str, group: &str, id: &str, name: &str, free: bool, latest: bool) -> crate::pickers::Model {
    crate::pickers::Model::new(provider, id, group, name)
        .with_free(free)
        .with_latest(latest)
        .with_tools(true)
}

fn preview_usage_limit(s: &mut App, workspace: bool, status: super::CopyStatus) {
    crate::scenes::open_scene(s);
    super::usage_limit::preview(s, workspace, status);
}

/// 25 models from Drive, the first of them picked.
fn long_models(s: &mut App) {
    s.composer_ext.pickers.catalog.mutate_models(|models| {
        models.retain(|m| m.provider() != "drive");
        models.extend((1..=25).map(|i| scene_model("drive", "Drive", &format!("model-{i}"), &format!("Drive Model {i}"), false, false)));
    });
    super::preview_step(s, "drive", Step::Models);
}

/// Single-provider models scene: keeps live Drive models when present, or seeds sample ones for fixture runs.
fn single_models(s: &mut App) {
    if !s.composer_ext.pickers.catalog.models.iter().any(|m| m.provider() == "drive") {
        s.composer_ext.pickers.catalog.mutate_models(|models| {
            models.extend([
                scene_model("drive", "Drive", "simulated", "Drive Simulated", false, false),
                scene_model("drive", "Drive", "fast", "Drive Fast", false, false),
            ]);
        });
    }
    super::preview_step(s, "drive", Step::Models);
}

/// Multi-provider Console workspace models (tests sticky provider headers + prefix strip).
fn multi_models(s: &mut App) {
    use opencode_feature_connect::{ProviderInfo, seed_catalogs};
    use opencode_kit::integration::Integration;
    seed_catalogs(
        s,
        vec![Integration { id: "opencode".into(), name: "OpenCode".into(), ..Default::default() }],
        vec![
            ProviderInfo { id: "ws-openai".into(), name: "Acme / OpenAI".into(), integration: Some("opencode".into()) },
            ProviderInfo { id: "ws-anthropic".into(), name: "Acme / Anthropic".into(), integration: Some("opencode".into()) },
        ],
    );
    s.composer_ext.pickers.catalog.mutate_models(|models| {
        models.extend([
            scene_model("ws-openai", "Acme / OpenAI", "gpt-5", "GPT-5", false, false),
            scene_model("ws-anthropic", "Acme / Anthropic", "claude-sonnet", "Claude Sonnet", false, false),
        ]);
    });
    super::preview_step(s, "opencode", Step::Models);
}

/// Anthropic and Claude Agent, both still to connect: the list shows one row for the two.
fn anthropic_and_claude(s: &mut App) {
    use opencode_feature_connect::seed_catalogs;
    use opencode_kit::integration::Integration;
    let claude = Method { kind: MethodKind::External, id: Some("claude-login".into()), label: Some("Claude Agent".into()), form: vec![] };
    let integration = |id: &str, name: &str, method| Integration { id: id.into(), name: name.into(), methods: vec![method], ..Default::default() };
    seed_catalogs(s, vec![integration("anthropic", "Anthropic", api_key_method()), integration("claude-agent", "Claude Agent", claude)], vec![]);
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("connect-list-grouped", |s| {
        anthropic_and_claude(s);
        super::open(s, None, false, &mut rune::Tx::default());
    }),
    ("connect-group", |s| {
        anthropic_and_claude(s);
        super::open(s, Some("anthropic"), false, &mut rune::Tx::default());
    }),
    ("connect-models", single_models),
    ("connect-models-multi", multi_models),
    ("connect-models-long", long_models),
    ("connect-failed-long", |s| {
        let error = (1..=30).map(|i| format!("at frame {i}: ECONNREFUSED 127.0.0.1:{}", 4000 + i)).collect::<Vec<_>>().join("\n");
        super::preview_step(s, "github-copilot", connect(State::Failed(sel(oauth("device", "Login with GitHub Copilot")), error, Retry::Start)));
    }),
    ("connect-failed", |s| {
        let error = "ECONNREFUSED: Unable to connect. Is the computer able to access the url?".to_owned();
        super::preview_step(s, "github-copilot", connect(State::Failed(sel(oauth("device", "Login with GitHub Copilot")), error, Retry::Start)));
    }),
    ("connect-load-failed", |s| {
        let error = "Location not found: /home/user/project".to_owned();
        super::preview_step(s, "github-copilot", connect(State::LoadFailed { attempt: 0, error }));
    }),
    ("connect-console-start", |s| {
        let (_, _, catalog) = console_catalog();
        super::preview_step(s, "opencode", connect(State::Choosing { attempt: 1, catalog }));
    }),
    ("connect-console-key", |s| {
        let (_, key, catalog) = console_catalog();
        let sel = Sel { attempt: 1, catalog, method: 1, answer: None };
        super::preview_step(s, "opencode", connect(State::Entering(sel, Signin::Key(key), None)));
    }),
    ("connect-console-signin", |s| {
        let (method, _, catalog) = console_catalog();
        let sel = Sel { attempt: 1, catalog, method: 0, answer: None };
        let auth = browser_auth("con_console", "https://opencode.ai/console/device?user_code=ABCD-1234", "Confirm this code in your browser: ABCD-1234", false, None);
        super::preview_step(s, "opencode", connect(State::Waiting(sel, Signin::Browser { method, auth, failed: false, paste: Paste::Unsupported })));
    }),
    ("connect-console-signin-failed", |s| {
        let (method, _, catalog) = console_catalog();
        let sel = Sel { attempt: 1, catalog, method: 0, answer: None };
        let auth = browser_auth("con_console", "https://opencode.ai/console/device?user_code=ABCD-1234", "Confirm this code in your browser: ABCD-1234", false, None);
        super::preview_step(s, "opencode", connect(State::Waiting(sel, Signin::Browser { method, auth, failed: true, paste: Paste::Unsupported })));
    }),
    // An unfunded workspace with no Go and no providers of its own: after the sign-in's
    // re-sync, OpenCode lists only free models (opencode-console#10374).
    ("connect-console-unfunded", |s| {
        use opencode_feature_connect::{CatalogRead, ConnectReply, SyncAfter, apply_reply};
        use opencode_kit::integration::{Connection, Integration};
        let method = oauth("device", "Sign in with OpenCode");
        let signin = Signin::Key(method.clone());
        super::preview_step(s, "opencode", connect(State::Refreshing(sel(method), signin)));
        let credential = Connection { credential: true, id: "cred-personal".into(), label: "Personal".into(), method: "oauth".into(), status: None, identity: None };
        let read = CatalogRead {
            integrations: Some(vec![Integration { id: "opencode".into(), name: "OpenCode".into(), connections: vec![credential], ..Default::default() }]),
            providers: Some(serde_json::json!([{ "id": "opencode", "name": "Personal / OpenCode", "integrationID": "opencode" }])),
            models: Some(serde_json::json!([
                { "id": "big-pickle", "providerID": "opencode", "name": "Big Pickle", "cost": [{ "input": 0.0 }] },
                { "id": "minimax-free", "providerID": "opencode", "name": "MiniMax M2.5 Free", "cost": [{ "input": 0.0 }] },
            ])),
            agents: None,
        };
        let after = SyncAfter::RefreshConnection { dir: None, provider: "opencode".into(), session: 1, attempt: 2, tries: Some(20) };
        apply_reply(s, ConnectReply::CatalogsSynced { dir: None, read, after }, &mut rune::Tx::default());
    }),
    ("connect-browser", |s| {
        let method = oauth("poe", "Login with Poe (browser)");
        let auth = browser_auth("con_parity", "https://poe.com/oauth/authorize?response_type=code&scope=apikey%3Acreate", "Complete authorization in your browser. This window will close automatically.", false, None);
        super::preview_step(s, "poe", connect(State::Waiting(sel(method.clone()), Signin::Browser { method, auth, failed: false, paste: Paste::Unsupported })));
    }),
    ("connect-browser-device", |s| {
        use opencode_feature_connect::seed_catalogs;
        use opencode_kit::integration::Integration;
        let method = oauth("device", "Login with GitHub Copilot");
        seed_catalogs(s, vec![Integration { id: "github-copilot".into(), name: "GitHub Copilot".into(), methods: vec![method.clone()], ..Default::default() }], vec![]);
        let auth = browser_auth("con_copilot", "https://github.com/login/device", "Enter code: ABCD-1234", false, None);
        super::preview_step(s, "github-copilot", connect(State::Waiting(sel(method.clone()), Signin::Browser { method, auth, failed: false, paste: Paste::Unsupported })));
    }),
    ("connect-browser-paste", |s| {
        use opencode_feature_connect::ConnectHost;
        let method = oauth("google", "Sign in with Google (AI Ultra)");
        let auth = browser_auth("con_paste", "https://accounts.google.com/o/oauth2/v2/auth", "Complete Google sign-in in your browser.", true, None);
        super::preview_step(s, "google-ai-plan", connect(State::Waiting(sel(method.clone()), Signin::Browser { method, auth, failed: false, paste: Paste::Editing { open: Some(true), error: None } })));
        if let Some(open) = s.connect_mut().dialog_mut() {
            open.entry.text = "http://127.0.0.1:8080/callback?code=4/0AbCdEf".into();
        }
    }),
    ("connect-signin-notice", |s| {
        let method = oauth("google", "Sign in with Google (AI Ultra)");
        let auth = browser_auth(
            "con_notice",
            "https://accounts.google.com/o/oauth2/v2/auth",
            "Complete Google sign-in in your browser.",
            true,
            Some("Requests on your Google AI Ultra plan follow Google's Unpaid Services Terms: Google logs prompts, code and responses to improve its models, including through human review. https://ai.google.dev/gemini-api/terms#unpaid-services"),
        );
        super::preview_step(s, "google-ai-plan", connect(State::Waiting(sel(method.clone()), Signin::Browser { method, auth, failed: false, paste: Paste::Editing { open: None, error: None } })));
    }),
    ("connect-signin-notice-links", |s| {
        let method = oauth("browser", "Sign in");
        let auth = browser_auth(
            "con_notice_links",
            "https://acme.example/oauth/authorize",
            "Complete sign-in in your browser.",
            false,
            Some("Acme logs requests for review. https://acme.example/terms Plan limits also apply. https://acme.example/limits Ask your admin to raise them."),
        );
        super::preview_step(s, "acme-terms", connect(State::Waiting(sel(method.clone()), Signin::Browser { method, auth, failed: false, paste: Paste::Unsupported })));
    }),
    ("chatgpt-usage-limit", |s| preview_usage_limit(s, false, super::CopyStatus::Idle)),
    ("chatgpt-workspace-usage-limit", |s| preview_usage_limit(s, true, super::CopyStatus::Idle)),
    ("chatgpt-workspace-usage-limit-copied", |s| preview_usage_limit(s, true, super::CopyStatus::Copied)),
    ("chatgpt-workspace-usage-limit-failed", |s| preview_usage_limit(s, true, super::CopyStatus::Failed)),
    ("connect-list", |s| {
        use opencode_feature_connect::seed_catalogs;
        use opencode_kit::integration::Integration;
        let item = |id: &str, name: &str| Integration { id: id.into(), name: name.into(), methods: vec![api_key_method()], ..Default::default() };
        seed_catalogs(s, vec![item("opencode", "OpenCode"), item("openai", "OpenAI"), item("anthropic", "Anthropic"), item("google", "Google"), item("github-copilot", "GitHub Copilot")], vec![]);
        super::open(s, None, false, &mut rune::Tx::default());
    }),
    ("unpaid-models", |s| {
        crate::scenes::open_scene(s);
        s.composer_ext.pickers.catalog.set_provider_order(vec!["opencode".into()]);
        s.composer_ext.pickers.catalog.set_models(vec![
            scene_model("opencode", "OpenCode", "big-pickle", "Big Pickle (free)", true, true),
            scene_model("opencode", "OpenCode", "minimax-free", "MiniMax M2.5 Free", true, false),
        ]);
        super::unpaid::preview(s);
    }),
    ("unpaid-models-connected", |s| {
        use opencode_feature_connect::seed_catalogs;
        use opencode_kit::integration::{Connection, Integration};
        crate::scenes::open_scene(s);
        let cred = Connection { credential: true, id: "cred-personal".into(), label: "Personal".into(), method: "oauth".into(), status: None, identity: None };
        let item = |id: &str, name: &str, connections| Integration { id: id.into(), name: name.into(), connections, methods: vec![api_key_method()], ..Default::default() };
        seed_catalogs(s, vec![item("opencode", "OpenCode", vec![cred]), item("openai", "OpenAI", vec![]), item("anthropic", "Anthropic", vec![]), item("google", "Google", vec![]), item("github-copilot", "GitHub Copilot", vec![])], vec![]);
        s.composer_ext.pickers.catalog.set_provider_order(vec!["opencode".into()]);
        s.composer_ext.pickers.catalog.set_models(vec![
            scene_model("opencode", "OpenCode", "big-pickle", "Big Pickle (free)", true, true),
            scene_model("opencode", "OpenCode", "minimax-free", "MiniMax M2.5 Free", true, false),
        ]);
        super::unpaid::preview(s);
    }),
]);
