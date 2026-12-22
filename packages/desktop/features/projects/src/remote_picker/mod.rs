//! Choosing a folder on a server (`workspaces/selection/picker.tsx`, `dialog.tsx`, `domain.ts`):
//! this computer's folder dialog for the app's own server (and one on its loopback port), and
//! for any other server, whose folders aren't this computer's (WSL, SSH, another machine),
//! Desktop's `DirectoryPickerDialog`: a path field with suggestions, ~ / Root / Parent, the
//! server's recent projects, and its folders as a tree read through `/api/fs/list`, then Select
//! folder. The dialog closes, cancelling the pick, if its server goes.
//!
//! The dialog is a state machine ([`Tree`], [`Suggest`]): every listing carries its attempt, and
//! an answer for another changes nothing.

mod paths;
pub mod view;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use opencode_kit::client::Server;
use opencode_kit::model::{Project, parse_project, project_git};
use opencode_kit::servers::ServerKey;
use opencode_kit::servers::fs::{Kind, canonical, list_server_dir};
use rune::machine::{Attempt, Seq};
use rune::{FileDialogOptions, Key, KeyEvent, TextEdit, Tx};

pub(crate) use paths::infer_home;
pub use paths::{display, parent_of, root_of, shorten};
use paths::{is_windows_drive, is_windows_path, resolve, split_typed};

use crate::host::{ProjectsHost, on_server};
use crate::jobs::{ProjectsJob, RemoteRequest};
use crate::{REMOTE_PICKER_OVERLAY_ID, clean_dir};

/// What runs with the folder picked.
pub type OnPick = Rc<dyn Fn(&mut dyn ProjectsHost, String, &mut Tx)>;
/// What runs when a pick ends with nothing.
pub type OnCancel = Rc<dyn Fn(&mut dyn ProjectsHost, &mut Tx)>;

/// The dialog's open/closed phase (`DirectoryPickerDialog`).
#[derive(Default)]
pub enum PickerState {
    #[default]
    Closed,
    Open(Box<Open>),
}

/// The remote directory picker dialog state.
#[derive(Default)]
pub struct Picker {
    pub state: PickerState,
}

impl Picker {
    pub fn is_open(&self) -> bool { matches!(self.state, PickerState::Open(_)) }
    pub fn open(&self) -> Option<&Open> { match &self.state { PickerState::Open(o) => Some(o), PickerState::Closed => None } }
    pub fn open_mut(&mut self) -> Option<&mut Open> { match &mut self.state { PickerState::Open(o) => Some(o), PickerState::Closed => None } }
    pub fn set_open(&mut self, open: Open) { self.state = PickerState::Open(Box::new(open)); }
    pub fn take_open(&mut self) -> Option<Box<Open>> {
        match std::mem::take(&mut self.state) { PickerState::Open(o) => Some(o), PickerState::Closed => None }
    }
}

pub struct Open {
    pub server: ServerKey,
    /// `None` only for the Linux local-filesystem fallback when no live server handle exists.
    conn: Option<Server>,
    pub title: String,
    /// The server's name, under the title (`directory-picker-subtitle`).
    pub subtitle: String,
    /// The server's home folder, for `~` (`sync.data.path.home`).
    pub home: String,
    /// Fixed server location resolved once via `GET /api/location` and reused for every
    /// `/api/fs/list` call (`packages/app/src/workspaces/selection/dialog.tsx:131-139, 255-278`).
    location: Option<String>,
    pub tree: Tree,
    pub input: TextEdit,
    pub suggest: Suggest,
    pub recent: Vec<Project>,
    /// Git projects the server knows, which their folders' rows mark.
    git: BTreeSet<String>,
    seq: Seq,
    on_pick: OnPick,
    on_cancel: Option<OnCancel>,
    /// Set to [`poll`] on open so `home::poll` avoids a static edge.
    pub(crate) poll_fn: fn(&mut dyn ProjectsHost, &mut Tx) -> bool,
}

/// One folder's children (`PickerNode`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Loading { attempt: Attempt },
    Loaded(Vec<Dir>),
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dir {
    pub name: String,
    pub absolute: String,
}

/// Boxed payload for [`Tree::Browsing`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowsingTree {
    pub root: String,
    pub nodes: BTreeMap<String, Node>,
    pub expanded: BTreeSet<String>,
    pub selected: Option<String>,
}

/// The folder tree (`tree-machine.ts`): where the server is, then a root and its folders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tree {
    /// Asking the server for its home and location.
    Locating { attempt: Attempt },
    Browsing(Box<BrowsingTree>),
    Failed,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Tree>() == 16);

/// The path field's suggestions (`combobox-machine.ts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Suggest {
    #[default]
    Closed,
    Searching { attempt: Attempt, prefix: String },
    Shown { items: Vec<String>, active: Option<usize> },
    MoreProjects { active: usize },
}

impl Tree {
    fn browsing(root: String, node: Node) -> Tree {
        let nodes = BTreeMap::from([(root.clone(), node)]);
        Tree::Browsing(Box::new(BrowsingTree { root, nodes, expanded: BTreeSet::new(), selected: None }))
    }

    /// The folder Select folder picks: the selected child (when loaded), else the root (when
    /// loaded). Returns `None` whenever the root or selected child failed or is still loading.
    pub fn result(&self) -> Option<&str> {
        let Tree::Browsing(b) = self else { return None };
        if !matches!(b.nodes.get(&b.root), Some(Node::Loaded(_))) {
            return None;
        }
        match b.selected.as_deref() {
            Some(sel) => matches!(b.nodes.get(sel), Some(Node::Loaded(_))).then_some(sel),
            None => Some(b.root.as_str()),
        }
    }
}

fn run_cancel(on_cancel: Option<&OnCancel>, host: &mut dyn ProjectsHost, tx: &mut Tx) {
    if let Some(cancel) = on_cancel { cancel(host, tx); }
}

fn install_open(host: &mut dyn ProjectsHost, open: Open, was_open: bool, return_focus: Option<String>) {
    host.remote_picker_mut().set_open(open);
    if !was_open { host.on_overlay_opened(REMOTE_PICKER_OVERLAY_ID, return_focus); }
}

fn step_index(current: Option<usize>, len: usize, ev: &KeyEvent, home_end: bool, tx: &Tx) -> Option<usize> {
    if len == 0 { return None; }
    Some(match opencode_ui::popover::nav_step_tx(ev, false, tx) {
        Some(step) if step > 0 => current.map_or(0, |i| (i + 1) % len),
        Some(_) => current.map_or(len - 1, |i| (i + len - 1) % len),
        None if home_end && ev.key == Key::Home => 0,
        None if home_end && ev.key == Key::End => len - 1,
        None => return None,
    })
}

/// Picks a folder on server `server`, then runs `on_pick` with it.
pub fn pick(host: &mut dyn ProjectsHost, server: &ServerKey, title: String, tx: &mut Tx, on_pick: OnPick) {
    pick_settling(host, server, title, tx, on_pick, None);
}

fn safe_local_dir(candidates: &[&str]) -> Option<std::path::PathBuf> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = candidates;
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        candidates
            .iter()
            .map(|d| d.trim())
            .filter(|d| !d.is_empty())
            .map(std::path::PathBuf::from)
            .find(|p| p.is_dir())
    }
}

fn is_portal_unavailable(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("xdg desktop portal")
        || lower.contains("xdg-desktop-portal")
        || lower.contains("org.freedesktop.portal")
        || lower.contains("portal filechooser")
}

/// Opens the in-app `DirectoryPickerDialog` for `server`. Returns `false` when no connection is
/// available and local-filesystem fallback is disallowed.
fn open_dialog(
    host: &mut dyn ProjectsHost,
    server: &ServerKey,
    title: String,
    allow_local_fs: bool,
    tx: &mut Tx,
    on_pick: OnPick,
    on_cancel: Option<OnCancel>,
) -> bool {
    let entry = host.listed_servers().into_iter().find(|e| e.key() == *server);
    let conn = entry
        .as_ref()
        .and_then(|e| host.server_client(&e.conn))
        .or_else(|| (host.active_server() == *server).then(|| host.live_server().cloned()).flatten());
    if conn.is_none() && !allow_local_fs {
        return false;
    }
    let (recent, git) = on_server(host, server, |h| {
        let mut seen = BTreeSet::new();
        // `[...projects.list(), ...sync.data.project]`: the server's projects in its own order, most
        // recently active first, then by id (`desc(time_active), asc(id)`, `sync.tsx:136-138`).
        let mut all: Vec<&Project> = h.projects().iter().collect();
        all.sort_unstable_by(|a, b| crate::cmp_projects(a, b));
        let recent = all.into_iter()
            .filter(|p| p.id != "global" && !p.directory.is_empty() && seen.insert(clean_dir(&p.directory)))
            .take(10).cloned().collect();
        let git = h.projects().iter().filter(|p| project_git(&p.id)).map(|p| canonical(&p.directory)).collect();
        (recent, git)
    })
    .unwrap_or_default();
    let was_open = host.remote_picker().is_open();
    // The pick this one takes the place of ends with nothing.
    if let Some(old) = host.remote_picker_mut().take_open() { run_cancel(old.on_cancel.as_ref(), host, tx); }
    let return_focus = tx.focused().map(str::to_owned);
    let subtitle = host.server_label_of(server);
    let mut seq = Seq::default();
    let attempt = seq.next();
    let mut input = TextEdit::new("");
    input.focused = true;
    host.project_state_mut().home_menu_open = false;
    let locate_job = match conn.clone() {
        Some(server_conn) => ProjectsJob::Remote { server: server_conn, request: RemoteRequest::Locate { attempt } },
        None => {
            let start = safe_local_dir(&[host.draft_dir(), host.home_dir()])
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "/".to_owned());
            let home = safe_local_dir(&[host.home_dir()])
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            ProjectsJob::Local {
                home,
                start,
                request: RemoteRequest::Locate { attempt },
            }
        }
    };
    install_open(host, Open {
        server: server.clone(), subtitle, conn, title, home: String::new(), location: None,
        tree: Tree::Locating { attempt }, input, suggest: Suggest::Closed, recent, git, seq, on_pick, on_cancel,
        poll_fn: poll,
    }, was_open, return_focus);
    host.spawn_job(locate_job);
    true
}

/// [`pick`], and `on_cancel` runs when the pick ends with nothing: Cancel, Escape, a press
/// outside, a folder dialog that failed, another pick taking its place, or its server going.
pub fn pick_settling(host: &mut dyn ProjectsHost, server: &ServerKey, title: String, tx: &mut Tx, on_pick: OnPick, on_cancel: Option<OnCancel>) {
    let entry = host.listed_servers().into_iter().find(|e| e.key() == *server);
    let own = host.own_server_base();
    // Browsers cannot expose filesystem paths through `Tx::open_folder`, so on `wasm32` always
    // use the in-app server directory picker even for a loopback/sidecar server.
    let local = !cfg!(target_arch = "wasm32")
        && (!host.is_live()
            || entry.as_ref().map_or_else(
                || server.is_sidecar() && own.as_deref().is_none_or(|url| url.is_empty() || opencode_kit::servers::loopback_origin(url).is_some()),
                |e| e.conn.local(own.as_deref()),
            ));
    tx.instant();
    if local {
        // Explicit existing local directory prevents Windows `IFileOpenDialog` from failing with
        // "Location is not available" on missing/OneDrive-redirected default Desktop folders.
        let directory = safe_local_dir(&[host.draft_dir(), host.home_dir()]);
        let options = FileDialogOptions { title: title.clone(), directory, ..Default::default() };
        let fallback_server = server.clone();
        let fallback_title = title;
        host.open_folder_dialog(options, tx, Box::new(move |h, result, tx| {
            match result {
                Ok(Some(path)) => return on_pick(h, clean_dir(&path.to_string_lossy()), tx),
                Ok(None) => {}
                Err(e) if cfg!(target_os = "linux") && is_portal_unavailable(&e) => {
                    if open_dialog(h, &fallback_server, fallback_title, true, tx, on_pick, on_cancel.clone()) {
                        return;
                    }
                    h.toast_fail(opencode_i18n::t!("rune.status.folderPickerFailed"), &e);
                }
                Err(e) => h.toast_fail(opencode_i18n::t!("rune.status.folderPickerFailed"), &e),
            }
            run_cancel(on_cancel.as_ref(), h, tx);
        }));
        return;
    }
    // Without a connection to it the picker would open on nothing: the pick ends there.
    if !open_dialog(host, server, title, false, tx, on_pick, on_cancel.clone()) {
        run_cancel(on_cancel.as_ref(), host, tx);
    }
}

/// Convenience wrapper around [`pick`] taking a closure directly.
pub fn pick_with(
    host: &mut dyn ProjectsHost,
    server: &ServerKey,
    title: String,
    tx: &mut Tx,
    on_pick: impl Fn(&mut dyn ProjectsHost, String, &mut Tx) + 'static,
) {
    pick(host, server, title, tx, Rc::new(on_pick));
}

/// Opens a static Storybook preview of the remote folder picker dialog (`remote-folders` scene).
pub fn open_preview(host: &mut dyn ProjectsHost) {
    let was_open = host.remote_picker().is_open();
    let root = "/workspace".to_owned();
    let recent: Vec<Project> = ["desktop", "docs", "runtime", "tools", "website"]
        .iter()
        .filter_map(|name| parse_project(&serde_json::json!({ "id": name, "canonical": format!("{root}/{name}") })))
        .collect();
    let dirs = recent.iter().map(|p| Dir { name: p.name.clone(), absolute: p.directory.clone() }).collect();
    let mut open = Open {
        server: host.active_server(), conn: Some(Server::anonymous("http://localhost")),
        title: opencode_i18n::t!("command.project.open").into(), subtitle: "Development server".into(),
        home: root.clone(), location: Some(root.clone()), tree: Tree::browsing(root.clone(), Node::Loaded(dirs)),
        recent, input: TextEdit::new(""), suggest: Suggest::Closed, git: BTreeSet::new(), seq: Seq::default(),
        on_pick: Rc::new(|h, dir, _| h.set_draft_dir(dir)), on_cancel: None, poll_fn: poll,
    };
    open.sync_input(&root);
    install_open(host, open, was_open, None);
}

/// The server said where it is: the tree opens on its home (`start`).
pub(crate) fn apply_located(
    host: &mut dyn ProjectsHost,
    attempt: Attempt,
    home: Option<String>,
    location: Option<String>,
    tx: &mut Tx,
) {
    let start = {
        let Some(o) = host.remote_picker_mut().open_mut() else { return };
        if o.tree != (Tree::Locating { attempt }) { return; }
        let loc = location.as_deref().map(str::trim).filter(|l| !l.is_empty()).map(canonical);
        o.location = location.as_deref().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned);
        o.home = home.map(|h| canonical(&h)).unwrap_or_default();
        // Local fallback (`conn == None`) prefers its validated existing `start` directory over `home`.
        let start = if o.conn.is_none() {
            loc.unwrap_or_else(|| o.home.clone())
        } else if o.home.is_empty() {
            loc.unwrap_or_default()
        } else {
            o.home.clone()
        };
        if start.is_empty() {
            o.tree = Tree::Failed;
            return tx.instant();
        }
        start
    };
    navigate(host, start, tx);
}

fn spawn_list_dirs(host: &mut dyn ProjectsHost, server: Option<Server>, location: Option<String>, dir: String, attempt: Attempt, fresh: bool) {
    let request = RemoteRequest::ListDirs { location, dir, attempt, fresh };
    match server {
        Some(server) => host.spawn_job(ProjectsJob::Remote { server, request }),
        None => host.spawn_job(ProjectsJob::Local {
            home: host.home_dir().to_owned(),
            start: host.draft_dir().to_owned(),
            request,
        }),
    }
}

/// The tree opens on `root`, which is selected (`navigate`).
pub fn navigate(host: &mut dyn ProjectsHost, root: String, tx: &mut Tx) {
    let (conn, location, root, attempt) = {
        let Some(o) = host.remote_picker_mut().open_mut() else { return };
        let attempt = o.seq.next();
        let root = canonical(&root);
        o.sync_input(&root);
        o.tree = Tree::browsing(root.clone(), Node::Loading { attempt });
        (o.conn.clone(), o.location.clone(), root, attempt)
    };
    tx.instant();
    spawn_list_dirs(host, conn, location, root, attempt, true);
}

/// A folder's row: it's selected, and opens or shuts; opening reads it once.
pub fn toggle(host: &mut dyn ProjectsHost, dir: &str, tx: &mut Tx) {
    let job = {
        let Some(o) = host.remote_picker_mut().open_mut() else { return };
        o.sync_input(dir);
        let Tree::Browsing(b) = &mut o.tree else { return };
        b.selected = Some(dir.to_owned());
        tx.instant();
        if b.expanded.remove(dir) {
            None
        } else {
            b.expanded.insert(dir.to_owned());
            let fresh = match b.nodes.get(dir) {
                None => Some(false),
                Some(Node::Failed) => Some(true),
                _ => None,
            };
            fresh.map(|fresh| {
                let attempt = o.seq.next();
                b.nodes.insert(dir.to_owned(), Node::Loading { attempt });
                (o.conn.clone(), o.location.clone(), dir.to_owned(), attempt, fresh)
            })
        }
    };
    if let Some((conn, location, dir, attempt, fresh)) = job { spawn_list_dirs(host, conn, location, dir, attempt, fresh); }
}

/// Lists subdirectories of `dir` under the fixed server `location` resolved on picker open,
/// varying only `path` so browsing folders never boots a new Location per directory
/// (`packages/app/src/workspaces/selection/dialog.tsx:131-139, 255-278`,
/// `packages/protocol/src/groups/fs.ts:53-66`).
pub(crate) async fn read_dirs(conn: &Server, location: Option<&str>, dir: &str, fresh: bool) -> Option<Vec<Dir>> {
    let listing = list_server_dir(conn, location.filter(|l| !l.is_empty()), dir, fresh).await.ok()?;
    let mut dirs: Vec<Dir> = listing
        .entries
        .into_iter()
        .filter(|e| e.kind == Kind::Directory)
        .map(|e| Dir { name: e.name, absolute: e.absolute })
        .collect();
    dirs.sort_unstable_by(|a, b| rune::text::compare_names(&a.name, &b.name));
    Some(dirs)
}

/// Lists subdirectories of local `dir` for the Linux `xdg-desktop-portal` fallback when no live
/// server handle is available.
pub(crate) fn read_local_dirs(dir: &str) -> Option<Vec<Dir>> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = dir;
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let entries = std::fs::read_dir(dir).ok()?;
        let mut dirs = Vec::new();
        for entry in entries.flatten() {
            let is_dir = entry
                .file_type()
                .is_ok_and(|ft| ft.is_dir() || (ft.is_symlink() && entry.path().is_dir()));
            if !is_dir {
                continue;
            }
            let absolute = canonical(&entry.path().to_string_lossy());
            let name = opencode_kit::path::basename(&absolute).to_owned();
            if !name.is_empty() {
                dirs.push(Dir { name, absolute });
            }
        }
        dirs.sort_unstable_by(|a, b| rune::text::compare_names(&a.name, &b.name));
        Some(dirs)
    }
}

pub(crate) fn apply_listed(
    host: &mut dyn ProjectsHost,
    dir: String,
    attempt: Attempt,
    dirs: Option<Vec<Dir>>,
    tx: &mut Tx,
) {
    let Some(o) = host.remote_picker_mut().open_mut() else { return };
    if let Suggest::Searching { attempt: a, prefix } = &o.suggest && *a == attempt {
        let prefix_lower = prefix.to_lowercase();
        let folder = prefix.is_empty();
        let items: Vec<String> = dirs.unwrap_or_default().into_iter()
            .filter(|d| starts_with_fold(&d.name, &prefix_lower))
            .take(5).map(|d| d.absolute).collect();
        o.suggest = if items.is_empty() { Suggest::Closed } else { Suggest::Shown { items, active: (!folder).then_some(0) } };
        return tx.instant();
    }
    let Tree::Browsing(b) = &mut o.tree else { return };
    if b.nodes.get(&dir) != Some(&Node::Loading { attempt }) { return; }
    b.nodes.insert(dir, dirs.map_or(Node::Failed, Node::Loaded));
    tx.instant();
}

/// `hay.to_lowercase().starts_with(prefix_lower)` for an already-lowercased `prefix_lower`:
/// zero-alloc ASCII prefix check or streaming `char::to_lowercase` (allocating only for `'Σ'`).
fn starts_with_fold(hay: &str, prefix_lower: &str) -> bool {
    if hay.is_ascii() && prefix_lower.is_ascii() {
        return hay.as_bytes().get(..prefix_lower.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix_lower.as_bytes()));
    }
    if hay.contains('Σ') {
        return hay.to_lowercase().starts_with(prefix_lower);
    }
    let mut chars = hay.chars().flat_map(char::to_lowercase);
    prefix_lower.chars().all(|c| chars.next() == Some(c))
}

/// The path field changed: its folder's matching folders are suggested.
pub fn typed(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    let job = {
        let Some(o) = host.remote_picker_mut().open_mut() else { return };
        tx.instant();
        let value = o.input.text.trim();
        if value.is_empty() {
            o.suggest = Suggest::Closed;
            return;
        }
        let (parent, prefix) = split_typed(value, &o.home, o.base_dir());
        if parent.is_empty() {
            o.suggest = Suggest::Closed;
            return;
        }
        let attempt = o.seq.next();
        o.suggest = Suggest::Searching { attempt, prefix };
        (o.conn.clone(), o.location.clone(), parent, attempt)
    };
    spawn_list_dirs(host, job.0, job.1, job.2, job.3, false);
}

enum InputAction {
    Choose(String),
    TabComplete(String),
    ClimbParent(String),
    Close,
}

/// The path field's keys: ↑ ↓ move through suggestions, Tab completes the highlighted (or first)
/// suggestion, Backspace on an empty field climbs to the parent folder, ↩ opens the highlighted
/// suggestion or typed path, Escape closes suggestions, then reverts or closes the dialog.
pub fn key(host: &mut dyn ProjectsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let plain = ev.mods == Default::default();
    let action = {
        let Some(o) = host.remote_picker_mut().open_mut() else { return false };
        if o.input.is_composing() { return false; }
        let is_nav = opencode_ui::popover::nav_step_tx(ev, false, tx).is_some();
        match (&mut o.suggest, &ev.key) {
            (Suggest::Shown { items, active }, _) if is_nav => {
                if let Some(next) = step_index(*active, items.len(), ev, false, tx) {
                    *active = Some(next);
                    tx.instant();
                }
                return true;
            }
            (Suggest::Shown { items, active }, Key::Tab) if plain => {
                let Some(path) = active.and_then(|i| items.get(i)).or_else(|| items.first()).cloned() else {
                    return false;
                };
                InputAction::TabComplete(path)
            }
            (_, Key::Backspace) if plain && o.input.text.is_empty() => {
                let Tree::Browsing(b) = &o.tree else { return false };
                let parent = parent_of(&b.root);
                if parent == b.root { return false; }
                InputAction::ClimbParent(parent)
            }
            (Suggest::Shown { items, active: Some(active) }, Key::Enter) => match items.get(*active).cloned() {
                Some(path) => InputAction::Choose(path),
                None => return true,
            },
            (Suggest::Shown { .. } | Suggest::MoreProjects { .. }, Key::Escape) => {
                o.close_suggest(tx);
                return true;
            }
            (_, Key::Enter) if !o.input.text.trim().is_empty() => {
                InputAction::Choose(resolve(o.input.text.trim(), &o.home, o.base_dir()))
            }
            (_, Key::Escape) => {
                if let Some(selected) = o.tree.result().map(str::to_owned)
                    && o.input.text != display(&selected, &o.home)
                {
                    o.sync_input(&selected);
                    tx.instant();
                    return true;
                }
                InputAction::Close
            }
            _ => return false,
        }
    };
    match action {
        InputAction::Choose(path) => choose_input(host, path, tx),
        InputAction::TabComplete(path) => {
            if let Some(o) = host.remote_picker_mut().open_mut() {
                let shown = display(&path, &o.home);
                let sep = if is_windows_path(&path) || is_windows_drive(&o.home) { '\\' } else { '/' };
                let completed = if shown.ends_with(['/', '\\']) { shown } else { format!("{shown}{sep}") };
                o.input.replace_text(&completed);
                o.input.anchor = completed.len();
                o.input.focus = completed.len();
                o.input.focused = true;
            }
            typed(host, tx);
        }
        InputAction::ClimbParent(parent) => navigate(host, parent, tx),
        InputAction::Close => close(host, tx),
    }
    true
}

/// A suggestion or a typed path: the tree opens on it (`directory.chosen`, `fromInput`).
pub fn choose_input(host: &mut dyn ProjectsHost, path: String, tx: &mut Tx) {
    if let Some(o) = host.remote_picker_mut().open_mut() {
        o.input = TextEdit::new("");
        o.input.focused = true;
    }
    navigate(host, path, tx);
}

/// Select folder: the pick ends with the verified loaded folder.
pub fn resolve_pick(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    let Some(o) = host.remote_picker_mut().take_open() else { return };
    let Some(path) = o.pickable() else {
        host.remote_picker_mut().state = PickerState::Open(o);
        return;
    };
    host.on_overlay_closed(REMOTE_PICKER_OVERLAY_ID);
    tx.instant();
    // The server's own separators: Windows drive and UNC paths in backslashes, as it lists them.
    let path = if is_windows_path(&path) { path.replace('/', "\\") } else { path };
    (o.on_pick)(host, path, tx);
}

/// Dismisses the topmost layer inside the remote picker: closes the `"More projects"` overflow
/// menu (returning focus to its trigger) or path suggestions first, then closes the dialog.
pub fn dismiss(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    if !host.remote_picker_mut().open_mut().is_some_and(|o| o.close_suggest(tx)) {
        close(host, tx);
    }
}

/// Cancel, Escape, or a press outside: the pick ends with nothing.
pub fn close(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    if let Some(o) = host.remote_picker_mut().take_open() {
        host.on_overlay_closed(REMOTE_PICKER_OVERLAY_ID);
        tx.instant();
        run_cancel(o.on_cancel.as_ref(), host, tx);
    }
}

/// Each poll: a picker whose server left the list closes (`picker.tsx:61-63`).
pub fn poll(host: &mut dyn ProjectsHost, tx: &mut Tx) -> bool {
    let Some(key) = host.remote_picker().open().map(|o| o.server.clone()) else { return false };
    if !host.is_live() || host.server_is_listed_in_runtime(&key) { return false; }
    close(host, tx);
    true
}

pub(crate) fn input_edit(host: &mut dyn ProjectsHost) -> Option<&mut TextEdit> {
    host.remote_picker_mut().open_mut().map(|o| &mut o.input)
}

/// Empties the path field, keeps focus on it, and dismisses suggestions (`showClearButton`).
pub(crate) fn clear_input(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    let Some(o) = host.remote_picker_mut().open_mut() else { return };
    o.input.replace_text("");
    o.input.focused = true;
    typed(host, tx);
}

/// Dialog-level keys for the remote picker's "More projects" overflow menu (`role="menu"`):
/// Down on `"More projects"` opens the menu; Up/Down/Home/End step `menuitem` rows, Enter/Space
/// opens the highlighted project, Tab closes the menu and lets focus advance, and Escape closes
/// the menu and returns focus to the `"More projects"` trigger.
pub fn overlay_key(host: &mut dyn ProjectsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let is_space = matches!(&ev.key, Key::Text(t) if t == " ") && ev.mods == Default::default();
    let chosen = {
        let Some(o) = host.remote_picker_mut().open_mut() else { return false };
        if matches!(o.suggest, Suggest::Closed)
            && ev.key == Key::Down
            && ev.mods == Default::default()
            && tx.focused() == Some("directory-picker-more-projects")
            && o.recent.len() > 3
        {
            o.open_more_projects(tx, true);
            return true;
        }
        if !o.input.focused
            && ev.key == Key::Backspace
            && ev.mods == Default::default()
            && !matches!(o.suggest, Suggest::MoreProjects { .. })
        {
            let Tree::Browsing(b) = &o.tree else { return false };
            let parent = parent_of(&b.root);
            if parent == b.root {
                return false;
            }
            Some(parent)
        } else {
            let Suggest::MoreProjects { active } = &mut o.suggest else { return false };
            let count = o.recent.len().saturating_sub(3);
            if count == 0 {
                o.suggest = Suggest::Closed;
                return false;
            }
            if let Some(next) = step_index(Some(*active), count, ev, true, tx) {
                *active = next;
                tx.instant();
                tx.focus(format!("more-project-{next}"), true);
                return true;
            }
            match &ev.key {
                Key::Tab => { o.suggest = Suggest::Closed; tx.instant(); return false; }
                Key::Escape => { o.close_suggest(tx); return true; }
                k if *k == Key::Enter || is_space => o.recent.get(3 + *active).map(|p| p.directory.clone()),
                _ => return false,
            }
        }
    };
    let Some(dir) = chosen else { return false };
    navigate(host, dir, tx);
    true
}

pub(crate) fn toggle_more_projects(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    let Some(o) = host.remote_picker_mut().open_mut() else { return };
    let open_more = !matches!(o.suggest, Suggest::MoreProjects { .. }) && o.recent.len() > 3;
    let focus_vis = tx.by_keys() || tx.focus_visible();
    if open_more {
        o.open_more_projects(tx, focus_vis);
    } else {
        o.suggest = Suggest::Closed;
        tx.instant();
        tx.focus("directory-picker-more-projects", focus_vis);
    }
}

impl Open {
    /// Verified folder Select folder can confirm: an active listed suggestion, or the loaded tree
    /// selection ([`Tree::result`]) when the path input has not diverged from it.
    pub fn pickable(&self) -> Option<String> {
        if let Suggest::Shown { items, active: Some(i) } = &self.suggest {
            return items.get(*i).cloned();
        }
        let tree_dir = self.tree.result()?;
        let typed = self.input.text.trim();
        if typed.is_empty() {
            return Some(tree_dir.to_owned());
        }
        let resolved = canonical(&resolve(typed, &self.home, tree_dir));
        opencode_kit::path::same(opencode_kit::path::trim(&resolved), opencode_kit::path::trim(tree_dir))
            .then(|| tree_dir.to_owned())
    }

    fn base_dir(&self) -> &str {
        self.tree
            .result()
            .or_else(|| (!self.home.is_empty()).then_some(self.home.as_str()))
            .or(self.location.as_deref())
            .unwrap_or("")
    }

    fn open_more_projects(&mut self, tx: &mut Tx, focus_visible: bool) {
        self.suggest = Suggest::MoreProjects { active: 0 };
        self.input.focused = false;
        tx.instant();
        tx.focus("more-project-0", focus_visible);
    }

    fn close_suggest(&mut self, tx: &mut Tx) -> bool {
        let focus_more = matches!(self.suggest, Suggest::MoreProjects { .. });
        if !focus_more && !matches!(self.suggest, Suggest::Shown { .. }) { return false; }
        self.suggest = Suggest::Closed;
        tx.instant();
        if focus_more { tx.focus("directory-picker-more-projects", true); }
        true
    }

    fn sync_input(&mut self, dir: &str) {
        let value = display(dir, &self.home);
        self.input = TextEdit::new(&value);
        self.input.anchor = value.len();
        self.input.focus = value.len();
        self.input.focused = true;
        self.suggest = Suggest::Closed;
    }

    /// The folder's row shows "git repo" (`renderRowDecoration`).
    pub fn git(&self, dir: &str) -> bool { self.git.contains(&canonical(dir)) }
}
