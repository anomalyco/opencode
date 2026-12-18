//! ⇧⌘O ("Search projects"), Desktop's project and worktree switcher (`new-session/location/dialog.tsx`),
//! which the new-session page's project and worktree buttons open too.
//!
//! Lists this client's recent/used projects first, then any other server projects (`Other projects`),
//! a Git project's worktrees behind its chevron (its checkout, New worktree, then the server's
//! inventory), and `+ Add project` (`⌘O`) last. Selecting a project updates the open draft's
//! folder on a New Session page, or opens a new session in that project from anywhere else.

pub mod branches;
mod location;
pub mod servers;
pub mod view;

use std::cell::{Cell, RefCell};

use opencode_i18n::t;
use opencode_kit::model::{Project, project_git};
use opencode_kit::servers::ServerKey;
use opencode_search::query::{Highlight, HighlightEvent};
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use rune::machine::{Attempt, Seq};
use rune::{El, Key, KeyEvent, PointerEvent, TextEdit, Tx};
use rune_kit::search::{FoldScratch, FoldSearcher};

pub use branches::{List as BranchList, apply_answer as apply_branch_answer, open_git_location};
pub use servers::{Kind as ServerKind, Listed as ListedServer, poll};
pub use view::view;

use crate::entries::move_for;
use crate::{PROJECT_OVERLAY_ID, search_fold, step_list_nav};

/// Object-safe host boundary for the project, worktree, server, and base-branch location switcher.
pub trait ProjectSwitcherHost: opencode_kernel::AppEnv + opencode_kernel::AppOverlays {
    fn project_switcher(&self) -> &ProjectSwitcher;
    fn project_switcher_mut(&mut self) -> &mut ProjectSwitcher;

    // Projects & worktrees on the active server
    fn project(&self, id: &str) -> Option<&Project>;
    fn used_projects(&self) -> Vec<&Project>;
    fn other_projects(&self) -> Vec<&Project>;
    fn project_worktrees(&self, id: &str, root: &str) -> Vec<String>;

    // Route & draft state
    fn is_draft_route(&self) -> bool;
    fn offers_scratch(&self) -> bool;
    fn choose_scratch(&mut self, tx: &mut Tx);
    fn is_stage(&self) -> bool { false }
    fn open_draft_tab(&mut self, tx: &mut Tx);
    fn set_composer_focused(&mut self, focused: bool);
    /// Focuses the composer after picking a project/worktree when appropriate.
    fn auto_focus_composer(&mut self, tx: &mut Tx);
    fn draft_base(&self) -> Option<&str> { None }
    fn draft_creates(&self) -> bool { false }
    fn draft_project(&self) -> Option<&Project> { None }
    /// The folder the open draft runs in, which the worktree step checks (`currentDestination`).
    fn draft_dir(&self) -> Option<&str> { None }
    fn open_branch_picker(&mut self, _tx: &mut Tx) {}
    fn close_branch_picker(&mut self, _tx: &mut Tx) {}
    fn choose_new_worktree(&mut self, project_id: &str, directory: String);
    fn set_draft_base(&mut self, base: Option<String>);
    fn set_draft_dir(&mut self, directory: String);
    fn note_existing_worktree(&mut self, project_id: &str, directory: String);
    fn touch_project(&mut self, project_id: &str);
    fn sort_projects(&mut self);
    fn open_project_dir(&mut self, directory: &str, open_session: bool, tx: &mut Tx);
    fn open_project_dialog(&mut self, tx: &mut Tx);

    // Branch cache & async branch search
    fn enqueue_branch_dir(&mut self, _directory: String) {}
    fn checkout_branch(&self, _directory: &str) -> Option<&str> { None }
    /// Starts an off-thread `/api/vcs/branches` search on `server` (`None` = active server) and
    /// delivers the result via [`apply_branch_answer`]. Returns `false` if offline/unavailable.
    fn fetch_branches(&mut self, _server: Option<&ServerKey>, _directory: String, _query: String, _attempt: Attempt) -> bool { false }

    // Multi-server
    fn active_server(&self) -> ServerKey { ServerKey::sidecar() }
    /// Reads all ready, healthy servers when more than one is listed (`Vec::new()` for a single server).
    fn read_listed_servers(&mut self, _drilled_project: Option<&str>) -> Vec<servers::Listed> { Vec::new() }
    /// Non-swapping 64-bit stamp of every input read by [`Self::read_listed_servers`], letting
    /// [`poll`] skip server swaps and deep clones while nothing changed (`None` disables skipping).
    fn listed_servers_stamp(&self, _drilled: Option<&str>) -> Option<u64> { None }
    /// Requests the worktree inventory (and enqueues checkout branch lookup) for `project_id` on `server`.
    fn list_worktrees_on(&mut self, _server: Option<&ServerKey>, _project_id: &str) {}
    /// Moves the active draft or opens a new session in `directory` on `server`.
    fn select_server_location(&mut self, _server: &ServerKey, _directory: String, _tx: &mut Tx) {}
    /// Opens the remote folder picker on `server` for adding a project there.
    fn pick_remote_project_folder(&mut self, _server: &ServerKey, _title: String, _tx: &mut Tx) {}

    // Lifecycle, overlays, visuals & shortcuts
    /// Prepares the shell before opening the project switcher (closes pickers, switcher, settings,
    /// home menu, blurs composer/search) and returns whether composer focus should be restored.
    fn before_project_switcher_open(&mut self) -> bool {
        false
    }
    /// Restores composer focus after closing the project switcher when `restore_composer` is true.
    fn after_project_switcher_close(&mut self, _restore_composer: bool) {}
    fn project_badge(&self, p: &Pal, project: Option<&Project>, name: &str) -> El;
    fn handle_shortcut(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool {
        false
    }
    /// The row picked in a dialog opened on one project's worktrees alone
    /// ([`open_worktree_dialog`]'s `onSelect`).
    fn worktree_picked(&mut self, _pick: WorktreePick, _tx: &mut Tx) {}
}

/// What the dialog is open for (`useNewSessionLocationDialog`, `useWorktreeDialog`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Purpose {
    /// A new session's project and worktree.
    #[default]
    NewSession,
    /// One project's worktree step on its own, with no way back to the projects; the pick goes
    /// to the host. `omit` is a folder that can't be chosen, such as a session's missing one.
    Worktree { omit: String },
}

/// A pick in a dialog opened on one project's worktrees alone (`useWorktreeDialog`'s `"create"`,
/// or `"main"` and a worktree as their folders).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreePick {
    /// New worktree.
    Create,
    /// The project's own checkout, or one of its worktrees.
    Directory(String),
}

/// The dialog's step (`LocationDialogState.type`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum StepMode {
    #[default]
    Projects,
    Others,
    /// Add project with several servers: which one (`servers`).
    Servers,
    /// A project's worktrees, on `server` (None: the window's); `direct` when the dialog opened
    /// on them.
    Worktrees { project: String, server: Option<ServerKey>, direct: bool, base: Option<String> },
    Branches { project: String, server: Option<ServerKey>, direct: bool, directory: String, list: branches::List },
}

/// State that exists only while the project/worktree/branch switcher dialog is open
/// (`new-session/location/dialog.tsx`, `new-session/location/machine.ts`).
#[derive(Clone, Debug)]
pub struct OpenState {
    pub mode: StepMode,
    /// The steps to step back through, innermost last.
    pub(crate) history: Vec<location::Frame>,
    /// The lit row: the first until one's chosen, which holds while the step lists it
    /// (`dialog.tsx:212-217`); typing keeps it.
    pub(crate) active: Highlight,
    /// The pointer's last point on a row: only a pointer that moved takes one (`dialog.tsx:395-399`).
    /// Held in a `Cell` so moving within the already-active row does not bump the switcher slot.
    pub(crate) pointer: Cell<Option<[f32; 2]>>,
    pub(crate) restore_composer: bool,
    /// Every ready server's projects, when more than one is listed (`servers.rs`).
    pub(crate) servers: Vec<servers::Listed>,
    /// Stamp of the last [`ProjectSwitcherHost::read_listed_servers`] snapshot (`Cell` so recording
    /// a matching stamp in [`poll`] does not bump the switcher slot).
    pub(crate) servers_stamp: Cell<Option<u64>>,
    /// Cached filtered rows for [`StepMode::Branches`], cleared on list or step transitions.
    pub(crate) branch_rows: RefCell<Option<branches::RowCache>>,
    pub(crate) purpose: Purpose,
}

/// Modal lifecycle of [`ProjectSwitcher`]: step, history, highlight, pointer, focus-return origin,
/// and listed servers live only while the dialog is open (`new-session/location/dialog.tsx`).
#[derive(Clone, Debug, Default)]
pub enum ProjectSwitcherState {
    #[default]
    Closed,
    Open(Box<OpenState>),
}

pub(crate) enum LifecycleEvent {
    Open { restore_composer: bool, servers: Vec<servers::Listed>, servers_stamp: Option<u64> },
    Close,
}

impl ProjectSwitcherState {
    pub fn is_open(&self) -> bool { matches!(self, Self::Open(_)) }

    pub fn mode(&self) -> Option<&StepMode> { self.open_state().map(|open| &open.mode) }

    pub(crate) fn open_state(&self) -> Option<&OpenState> {
        match self { Self::Open(open) => Some(open), Self::Closed => None }
    }

    pub(crate) fn open_state_mut(&mut self) -> Option<&mut OpenState> {
        match self { Self::Open(open) => Some(open), Self::Closed => None }
    }

    /// Transitions between `Closed` and `Open`, returning the open state's `restore_composer`
    /// flag when closing from `Open`.
    pub(crate) fn step(&mut self, event: LifecycleEvent) -> Option<bool> {
        match event {
            LifecycleEvent::Open { restore_composer, servers, servers_stamp } => {
                if self.is_open() {
                    return None;
                }
                *self = Self::Open(Box::new(OpenState {
                    mode: StepMode::Projects,
                    history: Vec::new(),
                    active: Highlight::default(),
                    pointer: Cell::new(None),
                    restore_composer,
                    servers,
                    servers_stamp: Cell::new(servers_stamp),
                    branch_rows: RefCell::new(None),
                    purpose: Purpose::NewSession,
                }));
                None
            }
            LifecycleEvent::Close => match std::mem::take(self) {
                Self::Open(open) => Some(open.restore_composer),
                Self::Closed => None,
            },
        }
    }
}

#[derive(Default)]
pub struct ProjectSwitcher {
    pub state: ProjectSwitcherState,
    pub search: TextEdit,
    pub(crate) branch_requests: Seq,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// `server`: another server's (None: the window's own).
    Project { id: String, directory: String, used: bool, drillable: bool, server: Option<ServerKey> },
    Worktree { project_id: String, directory: String, main: bool, server: Option<ServerKey> },
    /// New worktree: the session starts in a worktree made from the project's checkout.
    Create { project_id: String, directory: String, server: Option<ServerKey> },
    Branch,
    Other { count: usize },
    Add,
    NoProject,
    /// A server Add project adds to (the Servers step).
    Server { key: ServerKey },
}

#[derive(Clone, Debug)]
pub struct SwitcherRow {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub section: &'static str,
    pub kind: RowKind,
}

/// Query folded once under the active locale for a full filter pass, reusing scratch buffers.
pub(super) struct QueryMatcher {
    searcher: Option<(FoldSearcher, FoldScratch)>,
}

impl QueryMatcher {
    pub(super) fn new(query: &str) -> Self {
        let trimmed = query.trim();
        let searcher = (!trimmed.is_empty()).then(|| (FoldSearcher::new(search_fold(), trimmed), FoldScratch::new()));
        Self { searcher }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.searcher.is_none()
    }

    pub(super) fn matches_any(&mut self, fields: &[&str]) -> bool {
        let Some((searcher, scratch)) = &mut self.searcher else { return true };
        fields.iter().any(|f| searcher.contains(f, scratch))
    }
}

impl ProjectSwitcher {
    pub fn is_open(&self) -> bool {
        self.state.is_open()
    }

    pub fn mode(&self) -> Option<&StepMode> {
        self.state.mode()
    }

    pub fn activate(&mut self, key: String) {
        if let Some(open) = self.state.open_state_mut() {
            open.active.set(key);
        }
    }

    pub fn query(&self) -> &str {
        self.search.text.trim()
    }

    pub fn restore_composer(&self) -> bool {
        self.state.open_state().is_some_and(|open| open.restore_composer)
    }

    pub(crate) fn servers(&self) -> &[servers::Listed] {
        self.state.open_state().map_or(&[], |open| open.servers.as_slice())
    }
}

pub fn rows(host: &dyn ProjectSwitcherHost) -> Vec<SwitcherRow> {
    rows_slice(host).into_vec()
}

pub(super) fn rows_slice(host: &dyn ProjectSwitcherHost) -> branches::CachedRows {
    let ps = host.project_switcher();
    let Some(open) = ps.state.open_state() else {
        return branches::CachedRows::Owned(Vec::new());
    };
    let q = ps.query();
    if let StepMode::Branches { list, .. } = &open.mode {
        return branches::rows_cached(&open.branch_rows, list, q);
    }
    let mut rows = step_rows(host, open, q);
    // A folder that can't be chosen is left out; New worktree stays (`dialog.tsx`'s `omit`).
    if let Purpose::Worktree { omit } = &open.purpose {
        rows.retain(|r| !matches!(&r.kind, RowKind::Worktree { directory, .. } if same_directory(directory, omit)));
    }
    branches::CachedRows::Owned(rows)
}

/// `sameDirectory` (`packages/util/src/path.ts:51-74`, matching `opencode_servers::home::same_directory_key`):
/// zero-allocation for POSIX and ASCII Windows/UNC paths; preserves literal POSIX trailing `\`,
/// appends `/` to bare ASCII drive roots, and folds case only on Windows drive (`^[a-z]:/`) and UNC (`//`).
pub(super) fn same_directory(a: &str, b: &str) -> bool {
    fn parse(path: &str) -> (&str, bool, bool, bool) {
        let sep = path.as_bytes().get(1) == Some(&b':') || path.starts_with("\\\\");
        let trimmed = if sep { path.trim_end_matches(['/', '\\']) } else { path.trim_end_matches('/') };
        let root = trimmed.is_empty() && (path.starts_with('/') || (sep && path.starts_with('\\')));
        let tb = trimmed.as_bytes();
        let (body, slash) = if root { ("/", false) } else { (trimmed, tb.len() == 2 && tb[0].is_ascii_alphabetic() && tb[1] == b':') };
        let bb = body.as_bytes();
        let is_sep = |c: u8| c == b'/' || (sep && c == b'\\');
        let drive = bb.len() >= 2 && bb[0].is_ascii_alphabetic() && bb[1] == b':' && (slash || bb.get(2).copied().is_some_and(is_sep));
        (body, slash, sep, drive || (bb.len() >= 2 && is_sep(bb[0]) && is_sep(bb[1])))
    }
    fn at(s: &[u8], i: usize, sep: bool, fold: bool) -> u8 {
        let c = match s.get(i).copied().unwrap_or(b'/') { b'\\' if sep => b'/', other => other };
        if fold { c.to_ascii_lowercase() } else { c }
    }
    fn norm(s: &str, slash: bool, sep: bool, fold: bool) -> String {
        let mut out = if sep { s.replace('\\', "/") } else { s.to_owned() };
        if slash { out.push('/'); }
        if fold { out.to_lowercase() } else { out }
    }
    let ((ab, aslash, asep, afold), (bb, bslash, bsep, bfold)) = (parse(a), parse(b));
    if (!afold || ab.is_ascii()) && (!bfold || bb.is_ascii()) {
        let len = ab.len() + usize::from(aslash);
        return len == bb.len() + usize::from(bslash) && (0..len).all(|i| at(ab.as_bytes(), i, asep, afold) == at(bb.as_bytes(), i, bsep, bfold));
    }
    norm(ab, aslash, asep, afold) == norm(bb, bslash, bsep, bfold)
}

fn step_rows(host: &dyn ProjectSwitcherHost, open: &OpenState, q: &str) -> Vec<SwitcherRow> {
    if !open.servers.is_empty() {
        return match &open.mode {
            StepMode::Worktrees { project, server, .. } => {
                let server = server.clone().unwrap_or_else(|| host.active_server());
                branches::worktree_rows(host, servers::worktree_rows(host, &server, project), q)
            }
            StepMode::Servers => servers::server_rows(host, q),
            mode => servers::project_rows(host, q, *mode == StepMode::Others),
        };
    }
    match &open.mode {
        StepMode::Branches { list, .. } => branches::rows(list, q),
        StepMode::Servers => Vec::new(),
        StepMode::Worktrees { project: pid, .. } => {
            let Some(project) = host.project(pid) else { return Vec::new() };
            let dirs = host.project_worktrees(&project.id, &project.directory);
            branches::worktree_rows(host, servers::build_worktree_rows(project, dirs, None), q)
        }
        StepMode::Others => {
            let mut matcher = QueryMatcher::new(q);
            host.other_projects()
                .into_iter()
                .filter(|p| matcher.matches_any(&[&p.name, &p.directory]))
                .map(|p| project_row_item(p, false))
                .collect()
        }
        StepMode::Projects => {
            let mut matcher = QueryMatcher::new(q);
            let others = host.other_projects();
            let other_count = others.len();
            let mut out: Vec<SwitcherRow> = host
                .used_projects()
                .into_iter()
                .filter(|p| matcher.matches_any(&[&p.name, &p.directory]))
                .map(|p| project_row_item(p, true))
                .collect();
            if !q.is_empty() {
                out.extend(others.into_iter().filter(|p| matcher.matches_any(&[&p.name, &p.directory])).map(|p| project_row_item(p, false)));
            }
            servers::push_project_footer_rows(host, &mut out, &mut matcher, other_count);
            out
        }
    }
}

pub fn active(host: &dyn ProjectSwitcherHost, rows: &[SwitcherRow]) -> Option<String> {
    let open = host.project_switcher().state.open_state()?;
    open.active.resolve(rows.iter().map(|r| r.key.as_str()))
}

pub fn toggle(host: &mut dyn ProjectSwitcherHost, tx: &mut Tx) {
    tx.instant();
    if host.project_switcher().is_open() {
        close(host, true);
        return;
    }
    // Outside a new session's page it opens one and searches there, so the pick is that
    // draft's project (`titlebar.tsx:478-492`); the page's own command searches in place.
    if !host.is_draft_route() && !host.is_stage() {
        host.open_draft_tab(tx);
        if !opencode_ui::style::touch_controls() {
            host.set_composer_focused(true);
        }
    }
    open_with_focus(host, tx.focused().map(str::to_owned));
}

pub fn open(host: &mut dyn ProjectSwitcherHost) {
    open_with_focus(host, None);
}

pub fn open_with_focus(host: &mut dyn ProjectSwitcherHost, return_focus: Option<String>) {
    if host.project_switcher().is_open() {
        return;
    }
    let restore = host.before_project_switcher_open();
    let pre = host.listed_servers_stamp(None);
    let (listed, servers_stamp) = servers::read_stamped(host, None, pre);
    {
        let ps = host.project_switcher_mut();
        ps.state.step(LifecycleEvent::Open { restore_composer: restore, servers: listed, servers_stamp });
        ps.search = TextEdit::new("");
        ps.search.focused = true;
    }
    host.on_overlay_opened(PROJECT_OVERLAY_ID, return_focus);
}

fn open_worktrees_inner(
    host: &mut dyn ProjectSwitcherHost,
    project: &str,
    history: Vec<location::Frame>,
    purpose: Purpose,
    base: Option<String>,
    tx: &mut Tx,
) {
    open_with_focus(host, tx.focused().map(str::to_owned));
    host.list_worktrees_on(None, project);
    tx.instant();
    if let Some(open) = host.project_switcher_mut().state.open_state_mut() {
        open.history = history;
        open.purpose = purpose;
        open.mode = StepMode::Worktrees { project: project.to_owned(), server: None, direct: true, base };
        open.servers_stamp.set(None);
        *open.branch_rows.get_mut() = None;
    }
}

/// Opens the dialog on `project`'s worktrees, Choose worktree's way
/// (`createLocationDialogState(drilled)`): Escape there closes it, and ← or Backspace with
/// nothing typed step back to the projects with `project` lit.
pub fn open_worktrees(host: &mut dyn ProjectSwitcherHost, project: &str, tx: &mut Tx) {
    let base = host.draft_base().map(str::to_owned);
    let history = vec![location::Frame { mode: StepMode::Projects, query: String::new(), active: Some(format!("project:{project}")) }];
    open_worktrees_inner(host, project, history, Purpose::NewSession, base, tx);
}

/// Opens `project`'s worktree step on its own, with no way back to the projects
/// (`useWorktreeDialog`, `createLocationDialogState(drilled, only)`): the row picked goes to
/// [`ProjectSwitcherHost::worktree_picked`], and `omit` is left out of the rows.
pub fn open_worktree_dialog(host: &mut dyn ProjectSwitcherHost, project: &str, omit: String, tx: &mut Tx) {
    open_worktrees_inner(host, project, Vec::new(), Purpose::Worktree { omit }, None, tx);
}

pub fn close(host: &mut dyn ProjectSwitcherHost, restore: bool) {
    if !host.project_switcher().is_open() {
        return;
    }
    let should_restore = {
        let ps = host.project_switcher_mut();
        let Some(restore_composer) = ps.state.step(LifecycleEvent::Close) else {
            return;
        };
        ps.search.focused = false;
        ps.search.cancel_composition();
        restore && restore_composer
    };
    host.after_project_switcher_close(should_restore);
    host.on_overlay_closed(PROJECT_OVERLAY_ID);
}

/// Steps into `project_id`'s worktrees (a Git project's), asking the server for them.
pub fn drill_worktrees(host: &mut dyn ProjectSwitcherHost, project_id: &str, tx: &mut Tx) {
    drill_server_worktrees(host, None, project_id, format!("project:{project_id}"), tx);
}

/// A row's chevron: steps into `project_id`'s worktrees on `server`; `key` is lit again on
/// the way back.
pub(crate) fn drill_server_worktrees(host: &mut dyn ProjectSwitcherHost, server: Option<ServerKey>, project_id: &str, key: String, tx: &mut Tx) {
    if !host.project_switcher().is_open() || (server.is_none() && !drillable(host, project_id)) {
        return;
    }
    host.list_worktrees_on(server.as_ref(), project_id);
    location_event(host, location::Event::Drilled { project: project_id.to_owned(), server, active: Some(key) }, tx);
}

pub fn back(host: &mut dyn ProjectSwitcherHost, tx: &mut Tx) {
    location_event(host, location::Event::Back, tx);
}

/// Runs `event` through the step machine and its effects; true when it took the key.
pub(super) fn location_event(host: &mut dyn ProjectSwitcherHost, event: location::Event, tx: &mut Tx) -> bool {
    if !host.project_switcher().is_open() {
        return false;
    }
    let (effects, handled) = {
        let ps = host.project_switcher_mut();
        let Some(open) = ps.state.open_state_mut() else {
            return false;
        };
        let had_drilled = servers::drilled_project(&open.mode).map(str::to_owned);
        let prev_mode = std::mem::discriminant(&open.mode);
        let out = location::step(&mut open.mode, &ps.search.text, &mut open.history, event);
        if servers::drilled_project(&open.mode) != had_drilled.as_deref() {
            open.servers_stamp.set(None);
        }
        if std::mem::discriminant(&open.mode) != prev_mode {
            *open.branch_rows.get_mut() = None;
        }
        out
    };
    for effect in effects {
        tx.instant();
        match effect {
            location::Effect::Query(query) => {
                let ps = host.project_switcher_mut();
                ps.search = TextEdit::new(&query);
                ps.search.anchor = query.len();
                ps.search.focus = query.len();
            }
            location::Effect::Focus(lit) => {
                let ps = host.project_switcher_mut();
                if let Some(open) = ps.state.open_state_mut() {
                    ps.search.focused = true;
                    match lit {
                        Some(key) => open.active.set(key),
                        None => open.active.clear(),
                    }
                }
            }
            location::Effect::Close => close(host, true),
            location::Effect::CreateFrom { project, server, directory, branch } => {
                close(host, false);
                if let Some(server) = server.filter(|k| *k != host.active_server()) {
                    host.select_server_location(&server, directory.clone(), tx);
                }
                host.choose_new_worktree(&project, directory);
                host.set_draft_base(Some(branch));
                host.auto_focus_composer(tx);
            }
        }
    }
    handled
}

pub fn choose(host: &mut dyn ProjectSwitcherHost, key: &str, tx: &mut Tx) {
    let Some(row) = rows_slice(host).iter().find(|r| r.key == key).cloned() else { return };
    // One project's worktrees alone: the pick is the host's, whatever page is open.
    if matches!(host.project_switcher().state.open_state().map(|open| &open.purpose), Some(Purpose::Worktree { .. })) {
        let pick = match row.kind {
            RowKind::Create { .. } => WorktreePick::Create,
            RowKind::Worktree { directory, .. } => WorktreePick::Directory(directory),
            _ => return,
        };
        tx.instant();
        close(host, false);
        return host.worktree_picked(pick, tx);
    }
    let worktree = matches!(row.kind, RowKind::Worktree { main: false, .. });
    let base = match host.project_switcher().mode() {
        Some(StepMode::Worktrees { base, .. }) => base.clone(),
        _ => None,
    };
    let active_server = host.active_server();
    // Another server's row: the new session moves there first (`selectProject`).
    let elsewhere = match &row.kind {
        RowKind::Project { server: Some(k), .. } | RowKind::Worktree { server: Some(k), .. } | RowKind::Create { server: Some(k), .. } if *k != active_server => Some(k.clone()),
        _ => None,
    };
    if let Some(server) = elsewhere {
        let (RowKind::Project { directory, .. } | RowKind::Worktree { directory, .. } | RowKind::Create { directory, .. }) = &row.kind else {
            return;
        };
        tx.instant();
        close(host, false);
        host.select_server_location(&server, directory.clone(), tx);
        if !matches!(row.kind, RowKind::Project { .. }) {
            // The worktree step's own choices (New worktree, a worktree) run there now.
            choose_here(host, row, worktree, base, tx);
            return;
        }
        host.auto_focus_composer(tx);
        return;
    }
    choose_here(host, row, worktree, base, tx);
}

fn choose_here(host: &mut dyn ProjectSwitcherHost, row: SwitcherRow, worktree: bool, base: Option<String>, tx: &mut Tx) {
    match row.kind {
        RowKind::Branch => {
            location_event(host, location::Event::BranchChosen(row.title), tx);
        }
        RowKind::Other { .. } => {
            let lit = active(host, &rows_slice(host));
            location_event(host, location::Event::Others { active: lit }, tx);
        }
        RowKind::Add => add_project(host, tx),
        RowKind::NoProject => host.choose_scratch(tx),
        RowKind::Server { key } => {
            tx.instant();
            close(host, false);
            host.pick_remote_project_folder(&key, t!("command.project.open").to_owned(), tx);
        }
        RowKind::Create { project_id, directory, .. } => {
            tx.instant();
            close(host, false);
            if !host.is_draft_route() {
                host.open_draft_tab(tx);
            }
            host.choose_new_worktree(&project_id, directory);
            host.set_draft_base(base);
            host.sort_projects();
            host.auto_focus_composer(tx);
        }
        RowKind::Project { id, directory, .. } | RowKind::Worktree { project_id: id, directory, .. } => {
            tx.instant();
            host.enqueue_branch_dir(directory.clone());
            if worktree {
                host.note_existing_worktree(&id, directory.clone());
            }
            host.touch_project(&id);
            host.sort_projects();
            close(host, false);
            if host.is_draft_route() {
                host.set_draft_dir(directory);
                host.auto_focus_composer(tx);
            } else {
                host.open_project_dir(&directory, true, tx);
            }
        }
    }
}

/// Add project. With several servers it asks which one first (`choosesServer`).
fn add_project(host: &mut dyn ProjectSwitcherHost, tx: &mut Tx) {
    if host.project_switcher().servers().is_empty() {
        host.open_project_dialog(tx);
    } else {
        location_event(host, location::Event::Servers { active: Some("+add".into()) }, tx);
    }
}

pub fn key(host: &mut dyn ProjectSwitcherHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !host.project_switcher().is_open() {
        return false;
    }
    if host.project_switcher().search.is_composing() {
        return false;
    }
    // ⌘O is Add project here, as Desktop binds `project.open` while this dialog shows. One that
    // lists a single project's worktrees has no projects to open one from, and leaves it to the app.
    let only = matches!(host.project_switcher().state.open_state().map(|open| &open.purpose), Some(Purpose::Worktree { .. }));
    if !only && Bind::OpenProject.matches_tx(ev, tx) {
        add_project(host, tx);
        return true;
    }
    if !only && matches!(host.project_switcher().mode(), Some(StepMode::Projects | StepMode::Others)) && host.offers_scratch() {
        if Bind::NoProject.matches_tx(ev, tx) && host.project_switcher().mode() == Some(&StepMode::Projects) {
            host.choose_scratch(tx);
            return true;
        }
        // Keep unused numbers in the picker rather than switching tabs behind it.
        if let Some(index) = Bind::tab_at(ev, tx) {
            let list_rows = rows_slice(host);
            if let Some(row) = list_rows.get(index) && matches!(row.kind, RowKind::Project { .. }) {
                choose(host, &row.key, tx);
            }
            return true;
        }
    }
    let (text_len, at_end, at_start) = {
        let search = &host.project_switcher().search;
        let len = search.text.len();
        (len, search.anchor == len && search.focus == len, search.anchor == 0 && search.focus == 0)
    };
    let plain = !ev.mods.shift && !ev.mods.cmd && !ev.mods.alt;
    // Right to left, ← goes forward (`machine.ts:152-153`).
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let pressed = match ev.key {
        Key::Right if plain => if rtl { location::Pressed::Backward } else { location::Pressed::Forward },
        Key::Left if plain => if rtl { location::Pressed::Forward } else { location::Pressed::Backward },
        Key::Backspace => location::Pressed::Backspace,
        Key::Escape => location::Pressed::Escape,
        _ => location::Pressed::Other,
    };
    if pressed != location::Pressed::Other {
        let list_rows = rows_slice(host);
        if pressed == location::Pressed::Forward && at_end && active(host, &list_rows).as_deref() == Some("base") {
            choose(host, "base", tx);
            return true;
        }
        let multi = !host.project_switcher().servers().is_empty();
        let lit = active(host, &list_rows).and_then(|a| list_rows.iter().find(|r| r.key == a)).map(|r| match &r.kind {
            RowKind::Project { id, drillable: d, server: Some(server), .. } => location::Lit::Project { drillable: *d, key: r.key.clone(), id: id.clone(), server: Some(server.clone()) },
            RowKind::Project { id, .. } => location::Lit::Project { drillable: drillable(host, id), key: r.key.clone(), id: id.clone(), server: None },
            RowKind::Other { .. } => location::Lit::Other,
            RowKind::Add if multi => location::Lit::Add,
            _ => location::Lit::Row,
        });
        let k = location::KeyDown { key: pressed, at_start, at_end, empty: text_len == 0, active: lit };
        if let Some(location::Lit::Project { id, drillable: true, server, .. }) = &k.active
            && pressed == location::Pressed::Forward
            && at_end
        {
            let (id, server) = (id.clone(), server.clone());
            host.list_worktrees_on(server.as_ref(), &id);
        }
        if location_event(host, location::Event::Key(k), tx) {
            return true;
        }
    }

    if let Some(mv) = move_for(ev, tx) {
        let list_rows = rows_slice(host);
        let lit = active(host, &list_rows);
        if let Some((_, key)) = step_list_nav(list_rows.as_slice(), lit.as_deref(), mv, "project-switcher-scroll", "psw-", |r| &r.key, |r| r.section, tx) {
            host.project_switcher_mut().activate(key);
        }
        return true;
    }

    match ev.key {
        Key::Enter if !ev.mods.shift => {
            let list_rows = rows_slice(host);
            if let Some(key) = active(host, &list_rows) {
                choose(host, &key, tx);
            }
            true
        }
        Key::Escape => {
            tx.instant();
            close(host, true);
            true
        }
        _ => false,
    }
}

fn project_row_item(p: &Project, used: bool) -> SwitcherRow {
    servers::build_project_row(p, format!("project:{}", p.id), used, project_git(&p.id), None)
}

/// A Git project steps into its worktrees (`dialog.tsx:185`), as does one the server already
/// knows worktrees of.
fn drillable(host: &dyn ProjectSwitcherHost, project_id: &str) -> bool {
    project_git(project_id) || host.project(project_id).is_some_and(|p| !host.project_worktrees(project_id, &p.directory).is_empty())
}

// --- Thin non-generic callback helpers invoked by `project/view.rs` ---

pub(crate) fn key_or_shortcut(host: &mut dyn ProjectSwitcherHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    key(host, ev, tx) || host.handle_shortcut(ev, tx)
}

pub(crate) fn branch_search(host: &mut dyn ProjectSwitcherHost, tx: &mut Tx) {
    branches::search(host, tx);
}

pub(crate) fn row_pointer_move(host: &mut dyn ProjectSwitcherHost, key: &str, ev: PointerEvent, tx: &mut Tx) {
    let at = [ev.window_x, ev.window_y];
    let take = host.project_switcher().state.open_state().is_some_and(|open| {
        open.pointer.replace(Some(at)) != Some(at) && !open.active.pointed(key)
    });
    if !take {
        return tx.live_only();
    }
    if let Some(open) = host.project_switcher_mut().state.open_state_mut() {
        open.active.step(HighlightEvent::Pointer(key.to_owned()));
    }
    tx.instant();
}
