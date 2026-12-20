//! Settings › Orchestrator and its Experimental switch: the built-in `orchestrator` agent
//! (`packages/core/src/plugin/orchestrator.ts`), switched by global `experimental.orchestrator`
//! and given its worker by `agents.orchestrator.experimental.subagent_model`. The page is in the
//! rail while the server lists the agent, as Roles is while Model roles is on.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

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
use serde_json::json;

use super::{Page, header_with, page_with, revealable};
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};

pub mod wire;

const CTRL: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);

pub const AGENT: &str = "orchestrator";
/// The worker the menu recommends, from OpenCode Go and then OpenCode Zen.
const RECOMMENDED: [(&str, &str); 2] = [("opencode-go", "deepseek-v4.1-flash"), ("opencode", "deepseek-v4.1-flash")];
pub const GO: &str = "opencode-go";
const INHERIT: &str = "inherit";
pub const WORKER_TARGET: &str = "settings-orchestrator-worker";
/// How long a switch waits for the server's agent list to follow its config: Core re-reads
/// agents on `config.updated` by itself, a moment after the write.
const SETTLE_STEP: Duration = Duration::from_millis(250);
const SETTLE_STEPS: u32 = 24;
/// Frames the worker menu waits for its page to be laid out before giving up.
const MENU_FRAMES: u8 = 30;

/// `agents.orchestrator.experimental.subagent_model` as the config sets it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Worker {
    /// Unset: Core picks the worker (`orchestrator.ts`), or the main model when it has none.
    #[default]
    Automatic,
    /// `"inherit"`: Same as main model.
    Inherit,
    /// A `provider/model[#variant]` reference.
    Model(String),
}

/// The `orchestrator` agent as `/api/agent` lists it, its models as `provider/model`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Agent {
    pub model: Option<String>,
    /// The worker it resolved; `None` until `/api/agent` was read, or when it has none.
    pub worker: Option<String>,
}

/// One server's Orchestrator: its global config (`GET /api/config`) and its agent, as the
/// composer's agent list or `GET /api/agent` last showed it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The config was read: until then `explicit`, `configured` and `worker` are unknown.
    pub read: bool,
    /// `experimental.orchestrator` when the config sets it.
    pub explicit: Option<bool>,
    /// Whether the config has an `agents.orchestrator` entry of its own.
    pub configured: bool,
    pub worker: Worker,
    /// The agent, while the server lists it.
    pub agent: Option<Agent>,
}

/// The Experimental switch's save: it shows what was asked for until the server's agent list
/// follows, or the attempt fails. A newer toggle supersedes an older one's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Save {
    #[default]
    Idle,
    Saving { server: ServerKey, on: bool, attempt: u64 },
}

pub enum SaveEvent {
    Toggle { server: ServerKey, on: bool, attempt: u64 },
    Saved { attempt: u64 },
}

/// Steps the switch's save; `false` when a `Saved` answers an attempt a newer one replaced.
pub fn step(state: &mut Save, event: SaveEvent) -> bool {
    match event {
        SaveEvent::Toggle { server, on, attempt } => {
            *state = Save::Saving { server, on, attempt };
            true
        }
        SaveEvent::Saved { attempt } => {
            let current = matches!(state, Save::Saving { attempt: a, .. } if *a == attempt);
            if current {
                *state = Save::Idle;
            }
            current
        }
    }
}

/// The worker write in flight: only its failure puts `previous` back.
#[derive(Clone, Debug)]
pub struct WorkerSave {
    pub server: ServerKey,
    pub attempt: u64,
    pub previous: Worker,
}

/// Per-server snapshots and the writes in flight.
#[derive(Default)]
pub struct State {
    pub by_server: HashMap<ServerKey, Snapshot>,
    pub save: Save,
    pub worker_save: Option<WorkerSave>,
    /// A toast's Choose worker model: the menu opens once Settings shows the page.
    pub menu_requested: bool,
    /// Servers this window read for the ready notice (or is reading), each once.
    pub notice_read: HashSet<ServerKey>,
    attempts: u64,
}

impl State {
    fn next_attempt(&mut self) -> u64 {
        self.attempts += 1;
        self.attempts
    }
}

#[derive(Clone, Debug)]
pub enum Request {
    /// Reads the config, and `/api/agent` at `dir` (the server's default location when `None`)
    /// too when `agent`, for the resolved worker.
    Load { key: ServerKey, agent: bool, dir: Option<String> },
    SetEnabled { key: ServerKey, on: bool, attempt: u64 },
    /// Writes `subagent_model`: `"inherit"` or a `provider/model` reference.
    SetWorker { key: ServerKey, reference: String, attempt: u64 },
}

#[derive(Clone, Debug)]
pub enum SaveError {
    Wire(WireError),
    /// `OPENCODE_FLAGS` or a project's config decides instead.
    Overridden,
    /// The write was saved but the agent list didn't follow in time.
    Unchanged,
}

#[derive(Clone, Debug)]
pub enum Reply {
    /// `agent` is `None` when `/api/agent` wasn't read (or failed), `Some(None)` when it doesn't
    /// list the agent.
    Loaded { key: ServerKey, config: Option<Snapshot>, agent: Option<Option<Agent>> },
    EnabledSaved { key: ServerKey, on: bool, attempt: u64, outcome: Result<(), SaveError>, config: Option<Snapshot>, agent: Option<Option<Agent>> },
    WorkerSaved { key: ServerKey, attempt: u64, failed: Option<WireError> },
}

/// Reads `server`'s Orchestrator: its config, and its agent at `dir` too when `agent`. Settings
/// reads the default location, as the composer's agent list does while Settings is open.
pub fn load(s: &mut dyn SettingsHost, key: ServerKey, agent: bool, dir: Option<String>) {
    s.spawn_job(SettingsJob::ForServer { server: key.clone(), request: SettingsRequest::Orchestrator(Request::Load { key, agent, dir }) });
}

/// Reads the active server's config, for the Experimental page's row.
pub fn load_active(s: &mut dyn SettingsHost) {
    let key = s.active_server_key();
    load(s, key, false, None);
}

/// Shows Settings › Orchestrator: the worker menu lists the server's models.
pub fn show(s: &mut dyn SettingsHost) {
    s.sync_catalogs(None);
    let key = s.settings_pages().server.key.clone();
    load(s, key, true, None);
}

/// Whether Settings shows `server`'s Experimental or Orchestrator page now.
fn shown(s: &dyn SettingsHost, server: &ServerKey) -> Option<Page> {
    let page = super::resolved_page(s);
    let on = match page {
        // Experimental isn't a per-server page: it shows the active server.
        Page::Experimental => s.active_server_key() == *server,
        Page::Orchestrator => s.settings_pages().server.key == *server,
        _ => false,
    };
    (s.settings_open() && on).then_some(page)
}

/// The composer installed the active server's agent list: Orchestrator is there while it lists
/// the agent, with `model`. Nothing is read for a server that never had it; a page that shows
/// it is read again when it comes or goes.
pub fn on_agents_changed(s: &mut dyn SettingsHost, listed: bool, model: Option<String>) {
    let key = s.active_server_key();
    let known = s.settings_pages().orchestrator.by_server.get(&key);
    if known.is_none() && !listed {
        return;
    }
    let prev = known.and_then(|snap| snap.agent.clone());
    // The worker Core resolves follows the main model: it's read again when the model changes.
    let worker = prev.as_ref().filter(|a| a.model == model).and_then(|a| a.worker.clone());
    let next = listed.then_some(Agent { model, worker });
    if known.is_some() && next == prev {
        return;
    }
    s.settings_pages_mut().orchestrator.by_server.entry(key.clone()).or_default().agent = next;
    reload_shown(s, key);
}

fn reload_shown(s: &mut dyn SettingsHost, key: ServerKey) {
    if let Some(page) = shown(s, &key) {
        load(s, key, page == Page::Orchestrator, None);
    }
}

/// `config.updated`: the worker or the switch may have changed, which only a page showing them
/// reads again.
pub fn on_config_updated(s: &mut dyn SettingsHost) {
    let key = s.active_server_key();
    reload_shown(s, key);
}

pub async fn execute(srv: &Server, request: Request) -> Reply {
    match request {
        Request::Load { key, agent, dir } => {
            let config = read_config(srv).await;
            let agent = if agent { read_agent(srv, dir.as_deref()).await } else { None };
            Reply::Loaded { key, config, agent }
        }
        Request::SetEnabled { key, on, attempt } => {
            let (outcome, agent) = set_enabled(srv, on).await;
            Reply::EnabledSaved { key, on, attempt, outcome, config: read_config(srv).await, agent }
        }
        Request::SetWorker { key, reference, attempt } => {
            let body = json!({ "agents": { "orchestrator": { "experimental": { "subagent_model": reference } } } });
            let failed = srv.write("PATCH", "/api/experimental/config", Some(body)).await.err();
            Reply::WorkerSaved { key, attempt, failed }
        }
    }
}

/// Writes `experimental.orchestrator` and waits for `/api/agent` to follow: Core adds or removes
/// the agent on `config.updated`, so nothing is reloaded.
async fn set_enabled(srv: &Server, on: bool) -> (Result<(), SaveError>, Option<Option<Agent>>) {
    if let Err(e) = srv.write("PATCH", "/api/experimental/config", Some(json!({ "experimental": { "orchestrator": on } }))).await {
        return (Err(SaveError::Wire(e)), read_agent(srv, None).await);
    }
    let mut agent = None;
    let mut overridden = 0;
    for step in 0..SETTLE_STEPS {
        if step > 0 {
            opencode_kit::async_task::sleep_async(SETTLE_STEP).await;
        }
        agent = read_agent(srv, None).await;
        if agent.as_ref().is_some_and(|a| a.is_some() == on) {
            return (Ok(()), agent);
        }
        // The flag follows the write at once unless something else sets it: two reads that
        // disagree with it (a step apart, past a slow reload) mean it's overridden.
        if (step < 2 || overridden > 0) && overrides(srv, on).await {
            overridden += 1;
            if overridden == 2 {
                return (Err(SaveError::Overridden), agent);
            }
        }
    }
    let outcome = if overrides(srv, on).await { SaveError::Overridden } else { SaveError::Unchanged };
    (Err(outcome), agent)
}

/// Whether the server's `orchestrator` flag disagrees with `on`.
async fn overrides(srv: &Server, on: bool) -> bool {
    matches!(srv.flags(None).await, FlagsOutcome::Loaded { flags, .. } if (flags.get(AGENT).copied() == Some(true)) != on)
}

async fn read_config(srv: &Server) -> Option<Snapshot> {
    srv.get_json_with("/api/config", wire::parse_config_bytes).await.ok().flatten()
}

async fn read_agent(srv: &Server, dir: Option<&str>) -> Option<Option<Agent>> {
    srv.get_json_with(&opencode_kit::integration::with_location_query("/api/agent", dir), |b| wire::parse_agent_bytes(b).map(Some)).await.ok().flatten()
}

/// Puts a read into `key`'s snapshot. A worker write in flight keeps the worker it shows.
fn merge(st: &mut State, key: &ServerKey, config: Option<Snapshot>, agent: Option<Option<Agent>>) {
    if config.is_none() && agent.is_none() {
        return;
    }
    let writing = st.worker_save.as_ref().is_some_and(|w| w.server == *key);
    let snap = st.by_server.entry(key.clone()).or_default();
    if let Some(config) = config {
        let worker = if writing { std::mem::take(&mut snap.worker) } else { config.worker };
        *snap = Snapshot { read: true, worker, agent: snap.agent.take(), ..config };
    }
    if let Some(agent) = agent {
        snap.agent = agent;
    }
}

pub fn apply(host: &mut dyn SettingsHost, reply: Reply, tx: &mut Tx) {
    tx.instant();
    match reply {
        Reply::Loaded { key, config, agent } => {
            let read_agent = agent.is_some();
            merge(&mut host.settings_pages_mut().orchestrator, &key, config, agent);
            if read_agent {
                host.on_orchestrator_loaded(&key, tx);
            }
        }
        Reply::EnabledSaved { key, on, attempt, outcome, config, agent } => {
            let st = &mut host.settings_pages_mut().orchestrator;
            if !step(&mut st.save, SaveEvent::Saved { attempt }) {
                return;
            }
            merge(st, &key, config, agent);
            match outcome {
                Ok(()) => host.on_orchestrator_changed(&key, Some(on), tx),
                Err(e) => {
                    host.on_orchestrator_changed(&key, None, tx);
                    let title = t!("common.requestFailed").into();
                    match e {
                        SaveError::Wire(e) => host.toast_failed_wire(title, &e),
                        SaveError::Overridden => host.toast_fail(title, t!("rune.settings.experimental.row.orchestrator.overridden").into()),
                        SaveError::Unchanged => host.toast_fail(title, t!("rune.settings.experimental.row.orchestrator.unchanged").into()),
                    }
                }
            }
        }
        Reply::WorkerSaved { key, attempt, failed } => {
            let st = &mut host.settings_pages_mut().orchestrator;
            let Some(save) = st.worker_save.take_if(|w| w.attempt == attempt) else { return };
            let Some(e) = failed else { return };
            if let Some(snap) = st.by_server.get_mut(&key) {
                snap.worker = save.previous;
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
    if let Save::Saving { server: saving, on, .. } = &s.settings_pages().orchestrator.save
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
/// does; offline scenes show it too) and the server's flag is on, or the config sets it either
/// way (so a stable build with nothing set sees no change, and turning it off can be undone).
pub fn row_visible(s: &dyn SettingsHost) -> bool {
    let key = s.active_server_key();
    editable(s) && (s.orchestrator_flag(&key) == Some(true) || snapshot(s, &key).is_some_and(|snap| snap.explicit.is_some()))
}

/// Whether this window may change Orchestrator: it can write the server's config, or it's an
/// offline scene (which writes nothing).
fn editable(s: &dyn SettingsHost) -> bool {
    s.can_write() || !s.is_live()
}

/// Whether the active server has OpenCode Go models.
pub fn has_go(s: &dyn SettingsHost) -> bool {
    s.models().iter().any(|m| m.provider() == GO)
}

/// Free OpenCode models never do the hands-on work; other providers' free (local) models may.
fn listed(m: &Model) -> bool {
    !(matches!(m.provider(), "opencode" | GO) && (m.free() || !m.paid() || m.id().ends_with("-free")))
}

/// `provider/model`, without a `#variant`.
fn base(reference: &str) -> &str {
    reference.split_once('#').map_or(reference, |(base, _)| base)
}

fn find<'a>(s: &'a dyn SettingsHost, reference: &str) -> Option<&'a Model> {
    let (provider, id) = base(reference).split_once('/')?;
    s.models().iter().find(|m| m.provider() == provider && m.id() == id)
}

/// A model's display name, or the reference when the catalog doesn't have it.
pub fn model_name(s: &dyn SettingsHost, reference: &str) -> String {
    find(s, reference).map_or_else(|| reference.to_owned(), |m| m.name.to_string())
}

/// What the worker trigger shows: the provider (when a model is picked) and the label.
fn label(s: &dyn SettingsHost, snap: Option<&Snapshot>) -> (Option<String>, String) {
    match snap.map(|snap| (&snap.worker, snap.agent.as_ref().and_then(|a| a.worker.as_deref()))) {
        Some((Worker::Model(v), _)) => match find(s, v) {
            Some(m) => (Some(m.group.to_string()), m.name.to_string()),
            None => (None, v.clone()),
        },
        Some((Worker::Automatic, Some(resolved))) => {
            let (provider, model) = match find(s, resolved) {
                Some(m) => (m.group.to_string(), m.name.to_string()),
                None => base(resolved).split_once('/').map_or_else(|| (String::new(), resolved.to_owned()), |(p, m)| (p.to_owned(), m.to_owned())),
            };
            (None, t!("rune.settings.orchestrator.worker.automatic", model = model, provider = provider))
        }
        _ => (None, t!("rune.settings.orchestrator.worker.inherit").to_owned()),
    }
}

/// Whether the worker is the main model: set so, or unset with no worker of Core's own.
fn same_as_main(snap: &Snapshot) -> bool {
    snap.worker == Worker::Inherit || (snap.worker == Worker::Automatic && snap.agent.as_ref().is_some_and(|a| a.worker.is_none()))
}

fn menu(s: &dyn SettingsHost) -> Menu {
    let snap = snapshot(s, &s.settings_pages().server.key).cloned().unwrap_or_default();
    let checked = |value: &str| matches!(&snap.worker, Worker::Model(v) if base(v) == value);
    let mut menu = Menu::new(t!("rune.settings.orchestrator.worker.title").to_owned())
        .align(Align::End)
        .gap(4.0)
        .min_width(320.0)
        .item(Item::new(INHERIT, t!("rune.settings.orchestrator.worker.inherit")).checked(same_as_main(&snap)));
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
    // Every other connected model, a submenu per provider (as Roles lists them).
    let mut others = false;
    for (provider, items) in super::models::group_models(s.models(), "") {
        let items: Vec<&Model> = items.into_iter().filter(|m| listed(m) && !recommended.iter().any(|r| r.key == m.key)).collect();
        let Some(first) = items.first() else { continue };
        let title = first.group.to_string();
        let mut sub = Menu::new(title.clone());
        for m in items {
            let value = [m.provider(), "/", m.id()].concat();
            sub = sub.item(Item::new(["m/", value.as_str()].concat(), m.name.to_string()).checked(checked(&value)));
        }
        if !others {
            menu = menu.separator();
            others = true;
        }
        menu = menu.submenu(format!("orchestrator-worker-{provider}"), title, sub);
    }
    menu
}

fn pick(s: &mut dyn SettingsHost, id: &str) {
    if !s.can_write() {
        return;
    }
    let (value, reference) = match id.strip_prefix("m/") {
        Some(reference) => (Worker::Model(reference.to_owned()), reference.to_owned()),
        None => (Worker::Inherit, INHERIT.to_owned()),
    };
    let key = s.settings_pages().server.key.clone();
    let st = &mut s.settings_pages_mut().orchestrator;
    let snap = st.by_server.entry(key.clone()).or_default();
    // Picking what it already is writes nothing; "Same as main model" already is an unset
    // worker's behavior when Core has none to add.
    if snap.worker == value || (value == Worker::Inherit && same_as_main(snap)) {
        return;
    }
    let previous = std::mem::replace(&mut snap.worker, value);
    let previous = match st.worker_save.take() {
        Some(save) if save.server == key => save.previous,
        _ => previous,
    };
    let attempt = st.next_attempt();
    st.worker_save = Some(WorkerSave { server: key.clone(), attempt, previous });
    s.spawn_job(SettingsJob::ForServer { server: key.clone(), request: SettingsRequest::Orchestrator(Request::SetWorker { key, reference, attempt }) });
}

/// Opens the worker menu on the Orchestrator page.
pub fn open_menu<H: SettingsHost + PopupHost + 'static>(s: &mut H, tx: &mut Tx) {
    if !editable(s) {
        return;
    }
    let menu = menu(s);
    popup::open(s, menu, WORKER_TARGET.to_owned(), tx, |s: &mut H, picked, tx| {
        let Some(id) = picked else { return };
        tx.instant();
        pick(s, id);
    });
}

/// Opens the worker menu a toast asked for ([`State::menu_requested`]) once Settings is open,
/// from the Settings chunk's poll so the menu's code stays in it.
pub fn poll<H: SettingsHost + PopupHost + 'static>(s: &mut H, tx: &mut Tx) -> bool {
    if !s.settings_pages().orchestrator.menu_requested {
        return false;
    }
    s.settings_pages_mut().orchestrator.menu_requested = false;
    if s.settings_open() {
        open_menu_when_shown::<H>(tx, 0);
    }
    false
}

/// Opens the worker menu once the Orchestrator page that anchors it is laid out (a frame or two
/// after Settings opens on it, or its chunk loads), unless Settings moved on meanwhile.
pub fn open_menu_when_shown<H: SettingsHost + PopupHost + 'static>(tx: &mut Tx, frames: u8) {
    tx.read_layout(WORKER_TARGET, move |s: &mut H, rect, tx| {
        if !s.settings_open() || super::resolved_page(s) != Page::Orchestrator {
            return;
        }
        if rect.is_some() {
            return open_menu(s, tx);
        }
        if frames < MENU_FRAMES {
            tx.wake_after(Duration::ZERO);
            open_menu_when_shown::<H>(tx, frames + 1);
        }
    });
}

fn toggle(host: &mut dyn SettingsHost) {
    if !host.can_write() {
        return;
    }
    let server = host.active_server_key();
    let on = !present(host, &server);
    let st = &mut host.settings_pages_mut().orchestrator;
    let attempt = st.next_attempt();
    step(&mut st.save, SaveEvent::Toggle { server: server.clone(), on, attempt });
    host.spawn_job(SettingsJob::ForServer { server: server.clone(), request: SettingsRequest::Orchestrator(Request::SetEnabled { key: server, on, attempt }) });
}

/// Settings › Experimental › Orchestrator, a switch like the others.
#[inline]
pub fn experimental_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let control = crate::switch(p, "orchestrator-switch", present(s, &s.active_server_key())).on_press(|s: &mut H| toggle(s));
    experimental_row_with(p, control)
}

#[inline(never)]
fn experimental_row_with(p: &Pal, control: El) -> El {
    crate::setting(
        p,
        "settings-orchestrator",
        t!("rune.settings.experimental.row.orchestrator.title"),
        t!("rune.settings.experimental.row.orchestrator.description"),
        control,
    )
}

/// Settings › Orchestrator: the worker model, and a note on where the main model comes from.
#[inline]
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let trigger = trigger(s, p, s.popup().open_at(WORKER_TARGET)).menu_button(WORKER_TARGET, |s: &mut H, tx: &mut Tx| open_menu(s, tx));
    view_with(s, p, trigger, super::servers::switcher(s, p))
}

#[inline(never)]
fn trigger(s: &dyn SettingsHost, p: &Pal, open: bool) -> El {
    let (provider, value) = label(s, snapshot(s, &s.settings_pages().server.key));
    let mut shown = row().center_y().gap(4.0).shrink().min_w(0.0);
    if let Some(provider) = &provider {
        shown = shown.child(text(provider.clone()).font(CTRL).color(p.faint).truncate()).child(text("/").font(CTRL).color(p.faint));
    }
    let spoken = match &provider {
        Some(provider) => format!("{provider} / {value}"),
        None => value.clone(),
    };
    row()
        .key(WORKER_TARGET)
        .role("button")
        .label(format!("{}: {spoken}", t!("rune.settings.orchestrator.worker.title")))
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
        .child(shown.child(text(value).font(CTRL).color(p.text).truncate()))
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted))
}

#[inline(never)]
fn view_with(s: &dyn SettingsHost, p: &Pal, trigger: El, switcher: Option<El>) -> El {
    let mut control = row().key("settings-orchestrator-worker-control").min_w(0.0).shrink().center_y().child(trigger);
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
    let header = header_with(p, t!("rune.settings.orchestrator.title"), t!("rune.settings.orchestrator.description"), switcher);
    page_with(p, "settings-orchestrator-page", header, body, false)
}
