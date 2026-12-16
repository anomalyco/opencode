//! Home across servers (`home/model.ts`, `home/projects/controller.tsx`,
//! `home/sessions/load-machine.ts`):
//! - **Selection:** which server Home focuses and which of its used projects is selected, run by
//!   MS-1's [`opencode_kit::servers::home`] machine against the servers Home lists. The window
//!   works against the selected server while Home shows (`servers::runtime::desired`).
//! - **Servers:** each listed server's name, badge, health and used projects, read once a poll
//!   ([`Home::servers`]) for the projects column, and each one's collapse state and whether it's
//!   hidden from Home, kept for every window in the app's database (Desktop's global `home.servers`
//!   and `server.hidden`), as is the selection (`layout.home.selection`).
//! - **Session list:** the focused server's list phase, run by the [`home_load`] machine: its
//!   placeholder rows while the server connects, its Unreachable, Signed out and Incompatible
//!   states, and a list already shown staying while its server is away.

mod navigation;
mod polling;

pub(crate) use navigation::note_project_opened;
pub use navigation::{add, focus, note_project_open_failed, selected, selected_checkout, selected_id, selection, server, show, toggle};
pub use navigation::{add, focus, is_verifying, note_project_open_failed, note_worktrees_listed, selected, selected_directory, selected_id, selection, server, show, toggle};
pub use polling::{list_view, poll, retry};

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_platform::storage;
use opencode_servers::ServerConn;
use opencode_servers::health::{self as server_health, Health};
use opencode_servers::home::{self as machine, Selection};
use opencode_servers::home_load;
use rune::machine::Attempt;
use rune::{TextEdit, Tx};
use serde_json::{Map, Value, json};

use crate::host::{ListedServer, ProjectsHost, storage_update_host};

/// One server as Home's projects column shows it.
#[derive(Clone, Debug)]
pub struct ServerView {
    pub key: ServerKey,
    pub conn: ServerConn,
    /// `servers.label`.
    pub label: String,
    pub health: Option<Health>,
    /// Its used projects, most recently active first.
    pub projects: Vec<Project>,
    /// Its first reads landed.
    pub loaded: bool,
}

impl ServerView {
    pub fn healthy(&self) -> bool { server_health::is_healthy(self.health.as_ref()) }
    pub fn failed(&self) -> bool { server_health::is_failed(self.health.as_ref()) }
    pub fn incompatible(&self) -> bool { server_health::is_incompatible(self.health.as_ref()) }

    /// Its plugin asks for a sign-in, or an added server rejects its saved one (`signInRequired`).
    pub fn sign_in_required(&self) -> bool {
        match &self.conn {
            ServerConn::Plugin { status, .. } => status.http().is_none() && self.health == Some(Health::Auth),
            ServerConn::Http { .. } => server_health::is_unauthorized(self.health.as_ref()),
            ServerConn::Sidecar { .. } => false,
        }
    }

    /// Its plugin is starting it (`connecting`).
    pub fn connecting(&self) -> bool {
        matches!(&self.conn, ServerConn::Plugin { .. }) && self.health == Some(Health::Starting)
    }
}

/// Project-navigation browser modal state (`home/projects/{landing,start,browse-view}.tsx`).
#[derive(Default)]
pub enum Browser {
    #[default]
    Closed,
    Projects { search: TextEdit, selected: usize, restore_focus: Option<String>, restore_composer: bool },
    History { search: TextEdit, server: ServerKey, project: Project, sessions: Vec<(String, String)>, selected: usize, restore_focus: Option<String>, restore_composer: bool },
}

/// An armed `home_load` timer and the event it steps when it fires.
#[derive(Clone, Debug, Default, PartialEq)]
enum Armed {
    #[default]
    Idle,
    At { due: f64, event: home_load::Event },
}

/// The project add Home asked a server for, until its project shows among the server's used ones
/// (`project.add` → `project.added`).
#[derive(Clone, Debug, Default, PartialEq)]
enum Adding {
    #[default]
    Idle,
    Waiting { attempt: Attempt, server: ServerKey, directory: String },
    Landed { attempt: Attempt, server: ServerKey, directory: String, checkout: Option<String> },
    Landed { attempt: Attempt, server: ServerKey, project_id: String, directory: String },
}

/// `home/projects/landing.tsx` restores once per visit. A slow or failed session open
/// must not enqueue the same navigation on every poll.
#[derive(Default, PartialEq)]
enum Landing {
    #[default]
    Away,
    Visited,
}

/// A window's Home.
#[derive(Default)]
pub struct Home {
    pub last_project: Option<(ServerKey, String)>,
    pub browser: Browser,
    landing: Landing,
    machine: machine::State,
    load: home_load::State,
    timers: [Armed; 3],
    adding: Adding,
    /// The servers Home lists, as of the last poll.
    pub servers: Vec<ServerView>,
    /// The store's version the machine last read.
    seen: u64,
    /// `(full, topology)` stamps as of the last [`navigation::sync`]; `None` before the first sync.
    sync_stamp: Option<(u64, u64)>,
    /// `(server, project_id)` pairs whose worktree listing failed while connected, skipped during
    /// pending-inventory verification so cold-start restore advances without retrying in a loop.
    worktrees_failed: BTreeSet<(ServerKey, String)>,
    /// Most recent async worktree-list outcome matching the machine's in-flight `Listing` attempt,
    /// drained on the next top-level [`navigation::sync`] (safe when notified from background polls).
    worktrees_settled: Option<(Attempt, bool)>,
}

/// What every window shares, saved in Desktop's global keys.
#[derive(Default)]
struct Store {
    hydrated: bool,
    selection: Selection,
    collapsed: BTreeMap<ServerKey, bool>,
    hidden: BTreeSet<ServerKey>,
    version: u64,
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::default());
}

/// Desktop's global keys: `layout.home.selection`, `home.servers.collapsed` and `server.hidden`.
pub const GLOBAL: &str = "opencode.global.dat";

fn parse_store(read: impl Fn(&str, &str) -> Option<Value>) -> Store {
    let json = |key: &str| read(GLOBAL, key).unwrap_or(Value::Null);
    let (layout, servers, server) = (json("layout"), json("home.servers"), json("server"));
    let key = |v: &Value| v.as_str().filter(|k| !k.is_empty()).map(ServerKey::new);
    let sel = &layout["home"]["selection"];
    let selection = Selection::new(key(&sel["server"]), sel["directory"].as_str().map(str::to_owned))
        .with_checkout(sel["checkout"].as_str().map(str::to_owned));
    let collapsed = servers["collapsed"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, b)| Some((ServerKey::new(k), b.as_bool()?)))
        .collect();
    let hidden = server["hidden"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, b)| b.as_bool() == Some(true))
        .map(|(k, _)| ServerKey::new(k))
        .collect();
    Store { hydrated: true, selection, collapsed, hidden, version: 0 }
}

fn hydrate_store(read: impl Fn(&str, &str) -> Option<Value>) {
    if STORE.with_borrow(|st| st.hydrated) {
        return;
    }
    let loaded = parse_store(read);
    STORE.with_borrow_mut(|st| {
        if !st.hydrated {
            let version = st.version.wrapping_add(1);
            *st = Store { version, ..loaded };
        }
    });
}

fn ensure_hydrated_ops() {
    if storage::is_configured() {
        hydrate_store(storage::read_json);
    }
}

fn ensure_hydrated_host(host: &dyn ProjectsHost) {
    if storage::is_configured() {
        hydrate_store(storage::read_json);
    } else {
        hydrate_store(|ns, k| host.storage_read_json(ns, k));
    }
}

enum StoreTarget<'a> {
    Ops,
    Host(&'a mut dyn ProjectsHost),
}

fn update_store_key(target: &mut StoreTarget<'_>, key: &str, f: impl FnOnce(&mut Map<String, Value>)) {
    match target {
        StoreTarget::Ops => storage::update_json(GLOBAL, key, f),
        StoreTarget::Host(host) => storage_update_host(*host, GLOBAL, key, f),
    }
}

/// Each part goes to its own key; a part that didn't change writes nothing.
fn write_store(mut target: StoreTarget<'_>, f: impl FnOnce(&mut Store)) {
    match &target {
        StoreTarget::Ops => ensure_hydrated_ops(),
        StoreTarget::Host(host) => ensure_hydrated_host(*host),
    }
    let (selection, collapsed, hidden) = STORE.with_borrow_mut(|s| {
        f(s);
        s.version += 1;
        let selection = json!({
            "server": s.selection.server.as_ref().map(ServerKey::as_str),
            "directory": s.selection.directory,
            "checkout": s.selection.checkout,
        });
        let collapsed: Map<String, Value> = s.collapsed.iter().map(|(k, b)| (k.as_str().to_owned(), json!(b))).collect();
        let hidden: Map<String, Value> = s.hidden.iter().map(|k| (k.as_str().to_owned(), json!(true))).collect();
        (selection, collapsed, hidden)
    });
    let attended = match &target {
        StoreTarget::Ops => storage::attended(),
        StoreTarget::Host(host) => host.attended(),
    };
    if !attended {
        return;
    }
    update_store_key(&mut target, "layout", |m| {
        if let Some(home) = m.entry("home").or_insert_with(|| json!({})).as_object_mut() {
            home.insert("selection".into(), selection);
        }
    });
    update_store_key(&mut target, "home.servers", |m| {
        m.insert("collapsed".into(), Value::Object(collapsed));
    });
    update_store_key(&mut target, "server", |m| {
        m.insert("hidden".into(), Value::Object(hidden));
    });
}

/// Monotonic version of Home's shared store (server hide/collapse/selection) for view caches.
pub fn store_version() -> u64 {
    ensure_hydrated_ops();
    STORE.with_borrow(|s| (u64::from(s.hydrated) << 63) | (s.version & ((1 << 63) - 1)))
}

/// The servers hidden from Home ("Hide from project list").
pub fn hidden() -> BTreeSet<ServerKey> {
    ensure_hydrated_ops();
    STORE.with_borrow(|s| s.hidden.clone())
}

pub fn set_hidden(key: &ServerKey, hide: bool) {
    write_store(StoreTarget::Ops, |s| {
        if hide { s.hidden.insert(key.clone()); } else { s.hidden.remove(key); }
    });
}

/// Server `key`'s projects are collapsed on Home (`home.servers.collapsed`).
pub fn collapsed(key: &ServerKey) -> bool {
    ensure_hydrated_ops();
    STORE.with_borrow(|s| s.collapsed.get(key).copied().unwrap_or(false))
}

/// The collapse chevron: only a healthy server with projects toggles.
pub fn toggle_collapsed(key: &ServerKey, tx: &mut Tx) {
    tx.instant();
    write_store(StoreTarget::Ops, |s| {
        let next = !s.collapsed.get(key).copied().unwrap_or(false);
        s.collapsed.insert(key.clone(), next);
    });
}

/// The servers Home lists: those not hidden from it, and when every one is, the app's own anyway
/// (`resolveVisibleServers`).
pub fn visible_servers(host: &dyn ProjectsHost) -> Vec<ListedServer> {
    ensure_hydrated_host(host);
    let all = host.listed_servers();
    let hidden = STORE.with_borrow(|s| s.hidden.clone());
    let shown: Vec<ListedServer> = all.iter().filter(|e| !hidden.contains(&e.key())).cloned().collect();
    if !shown.is_empty() || all.is_empty() {
        return shown;
    }
    all.into_iter().take(1).collect()
}
