//! Settings › Orchestrator and its Experimental switch: the built-in `orchestrator` agent
//! (`packages/core/src/plugin/orchestrator.ts`), switched by global `experimental.orchestrator`
//! and given its worker by `agents.orchestrator.experimental.subagent_model`. The page is in the
//! rail while the server lists the agent, as Roles is while Model roles is on.

use std::collections::HashMap;

use opencode_i18n::t;
use opencode_kit::client::{FlagsOutcome, Server};
use opencode_kit::model::Model;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use rune::{Align, Color, El, TextStyle, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::{Value, json};

use super::{header_with, page_with, revealable};
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};

const CTRL: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);

pub const AGENT: &str = "orchestrator";
/// The worker the menu recommends, from OpenCode Go and then OpenCode Zen.
const RECOMMENDED: [(&str, &str); 2] = [("opencode-go", "deepseek-v4.1-flash"), ("opencode", "deepseek-v4.1-flash")];
const GO: &str = "opencode-go";
const INHERIT: &str = "inherit";
pub const WORKER_TARGET: &str = "settings-orchestrator-worker";

/// `agents.orchestrator.experimental.subagent_model` as the config sets it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Worker {
    /// Unset: Core picks the worker (`orchestrator.ts`), or the main model when it has none.
    #[default]
    Automatic,
    /// `"inherit"`: Same as main model.
    Inherit,
    /// A `provider/model` reference.
    Model(String),
}

/// The `orchestrator` agent as `/api/agent` lists it, its models as `provider/model`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Agent {
    pub model: Option<String>,
    pub worker: Option<String>,
}

/// One server's Orchestrator, from `GET /api/config` and `GET /api/agent`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// `experimental.orchestrator` when the config sets it.
    pub explicit: Option<bool>,
    /// Whether the config has an `agents.orchestrator` entry of its own.
    pub configured: bool,
    pub worker: Worker,
    /// The agent, while the server lists it.
    pub agent: Option<Agent>,
}

/// The Experimental switch's save: it shows what was asked for until the server answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Save {
    #[default]
    Idle,
    Saving { server: ServerKey, on: bool },
}

pub enum SaveEvent {
    Toggle { server: ServerKey, on: bool },
    Saved { server: ServerKey },
}

pub fn step(state: &mut Save, event: SaveEvent) {
    match event {
        SaveEvent::Toggle { server, on } => *state = Save::Saving { server, on },
        SaveEvent::Saved { server } => {
            if matches!(state, Save::Saving { server: s, .. } if *s == server) {
                *state = Save::Idle;
            }
        }
    }
}

/// Per-server snapshots and the switch's save.
#[derive(Default)]
pub struct State {
    pub by_server: HashMap<ServerKey, Snapshot>,
    pub save: Save,
}

#[derive(Clone, Debug)]
pub enum Request {
    Load { key: ServerKey },
    SetEnabled { key: ServerKey, on: bool },
    SetWorker { key: ServerKey, value: Worker, previous: Worker },
}

#[derive(Clone, Debug)]
pub enum SaveError {
    Wire(WireError),
    /// `OPENCODE_FLAGS` or a project's config decides instead.
    Overridden,
}

#[derive(Clone, Debug)]
pub enum Reply {
    Loaded { key: ServerKey, snapshot: Option<Snapshot> },
    EnabledSaved { key: ServerKey, on: bool, outcome: Result<(), SaveError>, snapshot: Option<Snapshot> },
    WorkerSaved { key: ServerKey, previous: Worker, failed: Option<WireError> },
}

/// Reads `server`'s Orchestrator again.
pub fn load(s: &mut dyn SettingsHost, key: ServerKey) {
    s.spawn_job(SettingsJob::ForServer { server: key.clone(), request: SettingsRequest::Orchestrator(Request::Load { key }) });
}

/// Reads the active server's Orchestrator, for the Experimental page.
pub fn load_active(s: &mut dyn SettingsHost) {
    let key = s.active_server_key();
    load(s, key);
}

/// Shows Settings › Orchestrator: the worker menu lists the server's models.
pub fn show(s: &mut dyn SettingsHost) {
    s.sync_catalogs(None);
    let key = s.settings_pages().server.key.clone();
    load(s, key);
}

/// The active server's agent list changed: reads its Orchestrator when the agent came or went.
pub fn on_agents_changed(s: &mut dyn SettingsHost, present: bool) {
    let key = s.active_server_key();
    let known = s.settings_pages().orchestrator.by_server.get(&key).map(|snap| snap.agent.is_some());
    if known != Some(present) {
        load(s, key);
    }
}

/// `config.updated`: the worker or the switch may have changed.
pub fn on_config_updated(s: &mut dyn SettingsHost) {
    let key = s.active_server_key();
    if s.settings_pages().orchestrator.by_server.contains_key(&key) {
        load(s, key);
    }
}

pub async fn execute(srv: &Server, request: Request) -> Reply {
    match request {
        Request::Load { key } => Reply::Loaded { key, snapshot: read(srv).await },
        Request::SetEnabled { key, on } => {
            let outcome = match srv.write("PATCH", "/api/experimental/config", Some(json!({ "experimental": { "orchestrator": on } }))).await {
                Err(e) => Err(SaveError::Wire(e)),
                Ok(_) => match srv.write("POST", "/api/location/reload", None).await {
                    Err(e) => Err(SaveError::Wire(e)),
                    Ok(_) => match srv.flags(None).await {
                        FlagsOutcome::Loaded { flags, .. } if (flags.get(AGENT).copied() == Some(true)) != on => Err(SaveError::Overridden),
                        _ => Ok(()),
                    },
                },
            };
            Reply::EnabledSaved { key, on, outcome, snapshot: read(srv).await }
        }
        Request::SetWorker { key, value, previous } => {
            let model = match &value {
                Worker::Automatic => Value::Null,
                Worker::Inherit => Value::String(INHERIT.to_owned()),
                Worker::Model(m) => Value::String(m.clone()),
            };
            let body = json!({ "agents": { "orchestrator": { "experimental": { "subagent_model": model } } } });
            let failed = srv.write("PATCH", "/api/experimental/config", Some(body)).await.err();
            Reply::WorkerSaved { key, previous, failed }
        }
    }
}

async fn read(srv: &Server) -> Option<Snapshot> {
    let config = srv.get_json_with("/api/config", |b| Ok(serde_json::from_slice::<Value>(b).ok())).await.ok().flatten()?;
    let agents = srv.get_json_with("/api/agent", |b| Ok(serde_json::from_slice::<Value>(b).ok())).await.ok().flatten()?;
    Some(parse(&config, &agents))
}

/// The global config documents (up to the first directory, as Roles reads them) and the
/// `orchestrator` entry of `/api/agent`'s `data`.
fn parse(config: &Value, agents: &Value) -> Snapshot {
    let mut snap = Snapshot::default();
    for entry in config.as_array().into_iter().flatten() {
        match entry["type"].as_str() {
            Some("directory") => break,
            Some("document") => {}
            _ => continue,
        }
        let info = &entry["info"];
        if let Some(on) = info["experimental"][AGENT].as_bool() {
            snap.explicit = Some(on);
        }
        let own = &info["agents"][AGENT];
        if own.is_object() {
            snap.configured = true;
        }
        match &own["experimental"]["subagent_model"] {
            Value::String(v) if v == INHERIT => snap.worker = Worker::Inherit,
            Value::String(v) if !v.is_empty() => snap.worker = Worker::Model(v.clone()),
            Value::Object(m) => {
                if let (Some(p), Some(id)) = (m.get("providerID").and_then(Value::as_str), m.get("model").and_then(Value::as_str)) {
                    snap.worker = Worker::Model([p, "/", id].concat());
                }
            }
            _ => {}
        }
    }
    snap.agent = agents["data"].as_array().into_iter().flatten().find(|a| a["id"].as_str() == Some(AGENT)).map(|a| Agent {
        model: model_ref(&a["model"]),
        worker: model_ref(&a["experimental"]["subagent_model"]),
    });
    snap
}

fn model_ref(v: &Value) -> Option<String> {
    Some([v["providerID"].as_str()?, "/", v["id"].as_str()?].concat())
}

pub fn apply(host: &mut dyn SettingsHost, reply: Reply, tx: &mut Tx) {
    tx.instant();
    match reply {
        Reply::Loaded { key, snapshot } => {
            let Some(snapshot) = snapshot else { return };
            host.settings_pages_mut().orchestrator.by_server.insert(key.clone(), snapshot);
            host.on_orchestrator_loaded(&key, tx);
        }
        Reply::EnabledSaved { key, on, outcome, snapshot } => {
            step(&mut host.settings_pages_mut().orchestrator.save, SaveEvent::Saved { server: key.clone() });
            if let Some(snapshot) = snapshot {
                host.settings_pages_mut().orchestrator.by_server.insert(key.clone(), snapshot);
            }
            match outcome {
                Ok(()) => host.on_orchestrator_changed(&key, Some(on), tx),
                Err(SaveError::Overridden) => {
                    host.on_orchestrator_changed(&key, None, tx);
                    host.toast_fail(t!("common.requestFailed").into(), t!("rune.settings.experimental.row.orchestrator.overridden").into());
                }
                Err(SaveError::Wire(e)) => {
                    host.on_orchestrator_changed(&key, None, tx);
                    host.toast_failed_wire(t!("common.requestFailed").into(), &e);
                }
            }
        }
        Reply::WorkerSaved { key, previous, failed } => {
            let Some(e) = failed else { return };
            if let Some(snap) = host.settings_pages_mut().orchestrator.by_server.get_mut(&key) {
                snap.worker = previous;
            }
            host.toast_failed_wire(t!("common.requestFailed").into(), &e);
        }
    }
}

fn snapshot<'a>(s: &'a dyn SettingsHost, server: &ServerKey) -> Option<&'a Snapshot> {
    s.settings_pages().orchestrator.by_server.get(server)
}

/// Whether `server` has Orchestrator: the agent is listed, or the switch was just turned on.
pub fn present(s: &dyn SettingsHost, server: &ServerKey) -> bool {
    if let Save::Saving { server: saving, on } = &s.settings_pages().orchestrator.save
        && saving == server
    {
        return *on;
    }
    snapshot(s, server).is_some_and(|snap| snap.agent.is_some())
}

/// Whether the rail lists the Orchestrator page for the server the per-server pages show.
pub fn enabled(s: &dyn SettingsHost) -> bool {
    present(s, &s.settings_pages().server.key)
}

/// The Experimental row shows where this window can write the server's config (as MCP Apps'
/// does) and the server's flag is on, or the config sets it either way (so a stable build with
/// nothing set sees no change, and turning it off can be undone).
pub fn row_visible(s: &dyn SettingsHost) -> bool {
    let key = s.active_server_key();
    s.can_write() && (s.orchestrator_flag(&key) == Some(true) || snapshot(s, &key).is_some_and(|snap| snap.explicit.is_some()))
}

/// Whether `server` has OpenCode Go models.
pub fn has_go(s: &dyn SettingsHost) -> bool {
    s.models().iter().any(|m| m.provider() == GO)
}

/// Free OpenCode models never do the hands-on work; other providers' free (local) models may.
fn listed(m: &Model) -> bool {
    !(matches!(m.provider(), "opencode" | GO) && (m.free() || !m.paid() || m.id().ends_with("-free")))
}

fn find<'a>(s: &'a dyn SettingsHost, reference: &str) -> Option<&'a Model> {
    let (provider, id) = reference.split_once('/')?;
    s.models().iter().find(|m| m.provider() == provider && m.id() == id)
}

/// A model's display name, or the reference when the catalog doesn't have it.
pub fn model_name(s: &dyn SettingsHost, reference: &str) -> String {
    find(s, reference).map_or_else(|| reference.to_owned(), |m| m.name.to_string())
}

fn label(s: &dyn SettingsHost, snap: Option<&Snapshot>) -> String {
    match snap.map(|snap| (&snap.worker, snap.agent.as_ref().and_then(|a| a.worker.as_deref()))) {
        Some((Worker::Model(v), _)) => model_name(s, v),
        Some((Worker::Automatic, Some(resolved))) => match find(s, resolved) {
            Some(m) => t!("rune.settings.orchestrator.worker.automatic", model = m.name, provider = m.group),
            None => t!("rune.settings.orchestrator.worker.automatic", model = resolved, provider = resolved.split('/').next().unwrap_or_default()),
        },
        _ => t!("rune.settings.orchestrator.worker.inherit").to_owned(),
    }
}

fn menu(s: &dyn SettingsHost) -> Menu {
    let worker = snapshot(s, &s.settings_pages().server.key).map(|snap| snap.worker.clone()).unwrap_or_default();
    let checked = |value: &str| matches!(&worker, Worker::Model(v) if v == value);
    let mut menu = Menu::new(t!("rune.settings.orchestrator.worker.title").to_owned())
        .align(Align::End)
        .gap(4.0)
        .min_width(320.0)
        .item(Item::new(INHERIT, t!("rune.settings.orchestrator.worker.inherit")).checked(worker == Worker::Inherit));
    let recommended: Vec<&Model> = RECOMMENDED
        .into_iter()
        .filter_map(|(p, id)| s.models().iter().find(|m| m.provider() == p && m.id() == id && listed(m)))
        .collect();
    if !recommended.is_empty() {
        menu = menu.group(t!("rune.settings.orchestrator.worker.recommended"));
        for m in &recommended {
            let value = [m.provider(), "/", m.id()].concat();
            menu = menu.item(Item::new(["m/", value.as_str()].concat(), format!("{} · {}", m.name, m.group)).checked(checked(&value)));
        }
    }
    let shown = |m: &Model| listed(m) && !recommended.iter().any(|r| r.key == m.key);
    for (_, items) in super::models::group_models(s.models(), "") {
        let items: Vec<&Model> = items.into_iter().filter(|m| shown(m)).collect();
        let Some(first) = items.first() else { continue };
        menu = menu.group(first.group.to_string());
        for m in items {
            let value = [m.provider(), "/", m.id()].concat();
            menu = menu.item(Item::new(["m/", value.as_str()].concat(), m.name.to_string()).checked(checked(&value)));
        }
    }
    menu
}

fn pick(s: &mut dyn SettingsHost, id: &str) {
    let value = match id.strip_prefix("m/") {
        Some(reference) => Worker::Model(reference.to_owned()),
        None => Worker::Inherit,
    };
    let key = s.settings_pages().server.key.clone();
    let snap = s.settings_pages_mut().orchestrator.by_server.entry(key.clone()).or_default();
    if snap.worker == value {
        return;
    }
    let previous = std::mem::replace(&mut snap.worker, value.clone());
    s.spawn_job(SettingsJob::ForServer { server: key.clone(), request: SettingsRequest::Orchestrator(Request::SetWorker { key, value, previous }) });
}

/// Opens the worker menu on the Orchestrator page.
pub fn open_menu<H: SettingsHost + PopupHost + 'static>(s: &mut H, tx: &mut Tx) {
    let menu = menu(s);
    popup::open(s, menu, WORKER_TARGET.to_owned(), tx, |s: &mut H, picked, tx| {
        let Some(id) = picked else { return };
        tx.instant();
        pick(s, id);
    });
}

fn toggle(host: &mut dyn SettingsHost) {
    if !host.can_write() {
        return;
    }
    let server = host.active_server_key();
    let on = !present(host, &server);
    step(&mut host.settings_pages_mut().orchestrator.save, SaveEvent::Toggle { server: server.clone(), on });
    host.spawn_job(SettingsJob::ForServer { server: server.clone(), request: SettingsRequest::Orchestrator(Request::SetEnabled { key: server, on }) });
}

/// Settings › Experimental › Orchestrator, a switch like the others.
pub fn experimental_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let control = crate::switch(p, "orchestrator-switch", present(s, &s.active_server_key())).on_press(|s: &mut H| toggle(s));
    crate::setting(
        p,
        "settings-orchestrator",
        t!("rune.settings.experimental.row.orchestrator.title"),
        t!("rune.settings.experimental.row.orchestrator.description"),
        control,
    )
}

fn trigger<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, value: String) -> El {
    let open = s.popup().open_at(WORKER_TARGET);
    row()
        .key(WORKER_TARGET)
        .role("button")
        .label(format!("{}: {value}", t!("rune.settings.orchestrator.worker.title")))
        .expanded(open)
        .h(28.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .radius(6.0)
        .focus_default(p)
        .fill(if open { p.pressed } else { Color::TRANSPARENT })
        .hover(if open { p.pressed } else { p.layer2 })
        .press(p.pressed)
        .menu_button(WORKER_TARGET, |s: &mut H, tx: &mut Tx| open_menu(s, tx))
        .child(text(value).font(CTRL).color(p.text).truncate())
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted))
}

/// Settings › Orchestrator: the worker model, and a note on where the main model comes from.
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let value = label(s, snapshot(s, &s.settings_pages().server.key));
    let mut control = row().key("settings-orchestrator-worker-control").min_w(0.0).shrink().center_y().child(trigger(s, p, value));
    if !crate::rows_wrap() {
        control = control.max_w(400.0);
    }
    let worker = crate::setting(
        p,
        "settings-orchestrator-worker-row",
        t!("rune.settings.orchestrator.worker.title"),
        t!("rune.settings.orchestrator.worker.description"),
        control,
    );
    let body = col()
        .key("settings-orchestrator")
        .w_full()
        .gap(12.0)
        .child(crate::list(p, "settings-orchestrator-list", vec![revealable(s, p, "settings-orchestrator-worker-row", 20.0, worker)]))
        .child(text(t!("rune.settings.orchestrator.note")).key("settings-orchestrator-note").font(CTRL).color(p.muted).px(4.0).wrap());
    let header = header_with(p, t!("rune.settings.orchestrator.title"), t!("rune.settings.orchestrator.description"), super::servers::switcher(s, p));
    page_with(p, "settings-orchestrator-page", header, body, false)
}
