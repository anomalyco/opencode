//! A new session in a new worktree, as Desktop's new-session page makes one: New worktree in
//! the location dialog's worktree step (`new-session/location/dialog.tsx`), the branch it
//! starts from beside it (`new-session/workspace/selector.tsx`), and on Send the worktree
//! (`POST /api/worktree` from the project's checkout, `workspaces/create.ts`) and then the
//! session in it (`new-session/composer-adapter.ts`).

mod reclaim;
mod typeahead;

use std::collections::{HashMap, HashSet};

use opencode_kit::client::{Prompt, Request, Write};
use opencode_kit::model::{Project, project_git, project_sandboxes, set_project_sandboxes};
use opencode_kit::path;
use opencode_search::query::{Highlight, HighlightEvent};
use opencode_ui::dialog as dlg;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::style::UI;
use rune::{Align, Color, El, Key, KeyEvent, Side, TextEdit, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

/// Which checkout Settings › Worktree says a new draft of the current project uses
/// (`workspaces.worktree`); a draft in the server's default directory uses its folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DraftWorktree {
    #[default]
    Default,
    New,
    LastUsed,
}

/// Object-safe host boundary for new-worktree draft selection, worktree inventory, and the branch picker.
pub trait NewWorktreeHost {
    fn new_worktree(&self) -> &NewWorktree;
    fn new_worktree_mut(&mut self) -> &mut NewWorktree;

    /// Active draft tab ID when the window is on a draft route; `None` otherwise.
    fn draft_id(&self) -> Option<&str>;
    /// Current draft directory (or last picked default directory off a draft).
    fn draft_dir(&self) -> &str;
    /// Updates the draft directory (`App::set_draft_dir`).
    fn set_draft_dir(&mut self, directory: String);
    /// Project owning the active draft, if any.
    fn draft_project(&self) -> Option<&Project>;

    fn projects(&self) -> &[Project];
    fn project(&self, id: &str) -> Option<&Project>;
    fn project_at(&self, dir: &str) -> Option<&Project>;
    fn touch_project(&mut self, id: &str);

    fn checkout_branch(&self, _dir: &str) -> Option<&str> { None }
    fn enqueue_branch_dir(&mut self, _directory: String) {}
    fn settings_open(&self) -> bool { false }
    fn project_switcher_open(&self) -> bool { false }
    fn is_stage(&self) -> bool { false }

    fn set_composer_focused(&mut self, focused: bool);
    fn open_git_location(&mut self, base: bool, tx: &mut Tx);
    fn mark_worktree_onboarding_used(&mut self) {}
    fn invalidate_session_search(&mut self) {}

    fn draft_worktree(&self) -> DraftWorktree { DraftWorktree::Default }
    fn last_used_destination(&self, _project_id: &str) -> Option<&str> { None }
    fn set_last_used_destination(&mut self, _project_id: String, _place: &str) {}

    /// Dispatches a server read request (`Worktrees`, `Projects`, `Branches`) when live.
    fn send_request(&self, req: Request);
}

#[derive(Default)]
pub struct NewWorktree {
    /// Drafts that start in a new worktree, by tab id, with the branch picked to start it from
    /// (`None`: the checkout's current branch).
    drafts: HashMap<String, Option<String>>,
    /// Each project's worktree inventory (`/api/worktree`), its own checkout left out.
    listed: HashMap<String, path::Directories>,
    /// Those of them OpenCode made, with a `strategy` (`managedWorkspaceDirectories`).
    managed: HashMap<String, Vec<String>>,
    /// The existing worktree a draft of each project last ran in, where Cycle session location
    /// goes after New worktree (`state.existing` in `workspace/controller.ts`).
    existing: HashMap<String, String>,
    /// `(server, target)` pairs for which worktree refresh or draft location resolution ran.
    refreshed: HashSet<(String, String)>,
    pub picker: BranchPicker,
}

impl NewWorktree {
    pub fn is_listed(&self, project: &str) -> bool {
        self.listed.contains_key(project)
    }

    /// Whether `dir` (trimmed) is in `project`'s loaded worktree inventory.
    pub fn has_listed_worktree(&self, project: &str, dir: &str) -> bool {
        self.listed.get(project).is_some_and(|dirs| dirs.contains(dir))
    }

    pub fn has_refreshed(&self, server: &str, target: &str) -> bool {
        self.refreshed.iter().any(|(s, t)| s == server && t == target)
    }

    pub fn mark_refreshed(&mut self, server: &str, target: &str) -> bool {
        !self.has_refreshed(server, target)
            && self.refreshed.insert((server.to_owned(), target.to_owned()))
    }

    pub fn forget_refreshed(&mut self, server: &str) {
        self.refreshed.retain(|(s, _)| s != server);
    }

    /// Approximate heap bytes owned by this server's worktree inventory and branch picker.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .drafts
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<Option<String>>() + 1)
            .saturating_add(
                self.listed
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<path::Directories>() + 1),
            )
            .saturating_add(
                self.managed
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<Vec<String>>() + 1),
            )
            .saturating_add(
                self.existing
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<String>() + 1),
            )
            .saturating_add(
                self.refreshed
                    .capacity()
                    .saturating_mul(size_of::<(String, String)>() + 1),
            )
            .saturating_add(self.picker.estimated_bytes());
        for (k, v) in &self.drafts {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(v.as_ref().map_or(0, String::capacity));
        }
        for (k, dirs) in &self.listed {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(dirs.estimated_bytes());
        }
        for (k, list) in &self.managed {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(list.capacity().saturating_mul(size_of::<String>()));
            for d in list {
                total = total.saturating_add(d.capacity());
            }
        }
        for (k, v) in &self.existing {
            total = total.saturating_add(k.capacity()).saturating_add(v.capacity());
        }
        for (s, t) in &self.refreshed {
            total = total.saturating_add(s.capacity()).saturating_add(t.capacity());
        }
        total
    }
}

/// Where the open draft's session starts, as `cycleNewSessionWorktree` steps through it.
#[derive(Clone, Debug, PartialEq)]
enum Place {
    /// The project's own checkout (`main`).
    Checkout,
    /// A new worktree (`create`).
    New,
    Existing(String),
}

/// The branch a new worktree starts from: Desktop's `Typeahead` in a popover under the
/// `from <branch>` trigger (`new-session/workspace/branch-machine.ts`, `selector.tsx`). Every
/// open revalidates the checkout's list while the last one stays on screen; each typed query
/// asks the server (`GET /api/vcs/branch`, 50 at most), so a branch past the first 50 is found
/// by typing ([`typeahead`]). Escape or a pick hands focus back to the composer; a press
/// outside leaves it where it landed.
#[derive(Default)]
pub struct BranchPicker {
    popover: Popover,
    pub search: TextEdit,
    /// The checkout whose branches it lists.
    directory: String,
    /// The checkout's whole list as last listed (`initial`), for the next open.
    listed: Option<Vec<String>>,
    typeahead: typeahead::Typeahead,
    /// The lit row: the first until one's chosen, held while it's listed (`controller.ts`).
    active: Highlight,
}

/// `BranchPickerState`'s `popover`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Popover {
    #[default]
    Closed,
    Open,
}

/// Why the picker closed: Escape and a pick give the composer focus (`focus.composer`), a press
/// outside doesn't (`popover: "outside"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Close {
    Keys,
    Outside,
}

impl BranchPicker {
    pub fn is_open(&self) -> bool {
        self.popover == Popover::Open
    }

    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .search
            .text
            .capacity()
            .saturating_add(self.directory.capacity())
            .saturating_add(self.typeahead.estimated_bytes());
        if let Some(list) = &self.listed {
            total = total.saturating_add(list.capacity().saturating_mul(size_of::<String>()));
            for b in list {
                total = total.saturating_add(b.capacity());
            }
        }
        total
    }

    /// True when the branch picker popover is open or its typeahead machine has a pending timer.
    pub fn needs_poll(&self) -> bool {
        self.is_open() || self.typeahead.pending()
    }

    fn close(&mut self) {
        self.popover = Popover::Closed;
        self.search = TextEdit::new("");
        self.active.clear();
        let _ = self.typeahead.step(typeahead::Event::Closed);
    }

    /// The rows, and whether they are stale (dimmed while a query the rows don't match waits).
    fn rows(&self) -> (Vec<String>, bool) {
        (self.typeahead.shown.clone(), self.typeahead.stale)
    }
}

const TRIGGER: &str = "location-branch";
// NUL is not valid in a git ref, so the checkout row has its own stable typeahead key.
const CHECKOUT: &str = "\0checkout";

/// The open draft starts its session in a new worktree. Only where its folder can have one:
/// Desktop resolves the destination to the local checkout whenever the folder isn't Git
/// (`resolveNewSessionWorktree({ enabled: visible() })`, `new-session/workspace/controller.ts`),
/// so Settings › Worktree's New worktree never sends `POST /api/worktree` from a plain folder.
pub fn draft_creates(host: &dyn NewWorktreeHost) -> bool {
    host.draft_id().is_some_and(|id| host.new_worktree().drafts.contains_key(id)) && draft_git(host)
}

/// The open draft's folder is a Git checkout: its project is Git, or `/api/vcs` gave it a
/// branch (`resolveNewSessionGit`, `new-session/workspace/controller.ts`).
fn draft_git(host: &dyn NewWorktreeHost) -> bool {
    host.draft_project().is_some_and(|p| project_git(&p.id)) || host.checkout_branch(host.draft_dir()).is_some()
}

/// The checkout a new worktree's base branch comes from: the draft project's checkout, falling
/// back to the draft folder (`start_write` creates new worktrees from the project checkout).
pub fn source_dir(host: &dyn NewWorktreeHost) -> &str {
    host.draft_project().map_or_else(|| host.draft_dir(), |p| p.directory.as_str())
}

/// The branch the open draft's new worktree starts from, once one is picked.
pub fn draft_base(host: &dyn NewWorktreeHost) -> Option<&str> {
    let id = host.draft_id()?;
    host.new_worktree().drafts.get(id)?.as_deref()
}

pub fn set_draft_base(host: &mut dyn NewWorktreeHost, base: Option<String>) {
    let Some(id) = host.draft_id().map(str::to_owned) else { return };
    if let Some(selected) = host.new_worktree_mut().drafts.get_mut(&id) {
        *selected = base;
    }
}

/// New worktree in the location dialog: the session will start in a new worktree of
/// `project`, from its checkout's current branch.
pub fn choose_new_worktree(host: &mut dyn NewWorktreeHost, project: &str, directory: String) {
    host.set_draft_dir(directory);
    host.mark_worktree_onboarding_used();
    if let Some(id) = host.draft_id().map(str::to_owned) {
        host.new_worktree_mut().drafts.insert(id, None);
    }
    let dir = host.draft_dir().to_owned();
    note_destination(host, &dir, "workspace");
    host.touch_project(project);
}

/// The new-session page's location keys, while a draft is open and no dialog is:
/// Choose base branch (`selector.tsx`, a new worktree's), Choose worktree (`view.tsx`)
/// and Cycle session location (`new-session/commands.tsx`), each only where Desktop
/// enables it.
pub fn draft_location_key(host: &mut dyn NewWorktreeHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if host.draft_id().is_none() || host.settings_open() || host.project_switcher_open() {
        return false;
    }
    let Some(project) = host.draft_project().filter(|p| project_git(&p.id)).map(|p| (p.id.clone(), p.directory.clone())) else {
        return false;
    };
    let base = Bind::BranchChoose.matches_tx(ev, tx);
    if base || Bind::LocationSelect.matches_tx(ev, tx) {
        host.open_git_location(base, tx);
        return true;
    }
    if Bind::LocationCycle.matches_tx(ev, tx) {
        tx.instant();
        cycle_location(host, &project.0, project.1);
        return true;
    }
    false
}

/// The project's checkout, then New worktree, then the worktree last used if the inventory
/// still has it, then the checkout again (`cycleNewSessionWorktree`).
fn cycle_location(host: &mut dyn NewWorktreeHost, project: &str, root: String) {
    let place = draft_place(host, project, &root);
    if let Place::Existing(dir) = &place {
        note_existing_worktree(host, project, dir.clone());
    }
    let existing = host
        .new_worktree()
        .existing
        .get(project)
        .filter(|d| project_worktrees(host, project, &root).iter().any(|w| path::same(path::trim(w), path::trim(d))))
        .cloned();
    // A new target closes the picker (`retarget`).
    if host.new_worktree().picker.is_open() {
        host.new_worktree_mut().picker.close();
    }
    match (place, existing) {
        (Place::Checkout, _) => choose_new_worktree(host, project, root),
        (Place::New, Some(dir)) => host.set_draft_dir(dir),
        (Place::New, None) | (Place::Existing(_), _) => host.set_draft_dir(root),
    }
}

fn draft_place(host: &dyn NewWorktreeHost, project: &str, root: &str) -> Place {
    let dir = host.draft_dir();
    if draft_creates(host) {
        return Place::New;
    }
    if project_worktrees(host, project, root).iter().any(|w| path::same(path::trim(w), path::trim(dir))) {
        return Place::Existing(dir.to_owned());
    }
    Place::Checkout
}

/// A draft of `project` runs in its existing worktree `dir`: Cycle session location comes
/// back to it after New worktree.
pub fn note_existing_worktree(host: &mut dyn NewWorktreeHost, project: &str, dir: String) {
    host.new_worktree_mut().existing.insert(project.to_owned(), dir);
}

/// Remembers where a session of the project at `dir` last started (`workspaces.lastUsed`).
pub fn note_destination(host: &mut dyn NewWorktreeHost, dir: &str, place: &str) {
    let Some(id) = host.project_at(dir).map(|p| p.id.clone()) else { return };
    if host.last_used_destination(&id) != Some(place) {
        host.set_last_used_destination(id, place);
    }
}

/// A new draft starts where Settings › Worktree says: its folder, a new worktree, or wherever
/// its project's last session started.
pub fn apply_default_destination(host: &mut dyn NewWorktreeHost) {
    let Some(id) = host.draft_id().map(str::to_owned) else { return };
    let dir = host.draft_dir().to_owned();
    let Some(project_id) = host.project_at(&dir).map(|p| p.id.clone()) else { return };
    let new = match host.draft_worktree() {
        DraftWorktree::New => true,
        DraftWorktree::Default => false,
        DraftWorktree::LastUsed => host.last_used_destination(&project_id) == Some("workspace"),
    };
    if new {
        host.new_worktree_mut().drafts.insert(id, None);
    }
}

/// The open draft goes back to starting where its folder is.
pub fn forget_new_worktree(host: &mut dyn NewWorktreeHost) {
    if let Some(id) = host.draft_id().map(str::to_owned) {
        host.new_worktree_mut().drafts.remove(&id);
    }
}

/// The write that starts session `session` from the open draft: in a new worktree of its
/// project when the draft says so, else in its folder.
pub fn start_write(host: &dyn NewWorktreeHost, session: String, prompt: Prompt) -> Write {
    match host.draft_project().filter(|_| draft_creates(host)) {
        Some(project) => Write::StartInNewWorktree {
            session,
            project: project.id.clone(),
            from: project.directory.clone(),
            branch: draft_base(host).map(str::to_owned),
            prompt,
        },
        None => Write::StartAs { session, directory: host.draft_dir().to_owned(), prompt },
    }
}

/// Every folder other than its checkout that a session of `project` can run in: the
/// server's inventory, then the project's sandboxes (`workspaceSelectionDirectories`).
pub fn project_worktrees(host: &dyn NewWorktreeHost, project: &str, root: &str) -> Vec<String> {
    let listed = host.new_worktree().listed.get(project).map(|dirs| dirs.as_slice()).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    // Keep first occurrence/order and `path::same` semantics, including Unix case, without
    // comparing each worktree with the whole prefix. The header asks for this union too.
    let mut seen: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
    for dir in listed.iter().cloned().chain(project_sandboxes(project)) {
        let trimmed = path::trim(&dir);
        if path::same(trimmed, path::trim(root)) { continue; }
        let key: Vec<u8> = trimmed.bytes().map(|b| if b == b'\\' { b'/' } else { b.to_ascii_lowercase() }).collect();
        let candidates = seen.entry(key).or_default();
        if candidates.iter().any(|&i| path::same(path::trim(&out[i]), trimmed)) { continue; }
        candidates.push(out.len());
        out.push(dir);
    }
    out
}

/// The worktrees OpenCode made for `project`, as last listed.
pub fn managed_worktrees(host: &dyn NewWorktreeHost, project: &str) -> Vec<String> {
    host.new_worktree().managed.get(project).cloned().unwrap_or_default()
}

/// An exact worktree in inventory order and server spelling, without building the picker.
pub fn worktree_at(host: &dyn NewWorktreeHost, project: &str, dir: &str) -> Option<String> {
    host.new_worktree().listed.get(project).and_then(|dirs| dirs.get(dir)).map(str::to_owned)
        .or_else(|| opencode_kit::project::project_sandbox_at(project, dir))
}

/// Membership doesn't need the picker's owned, deduplicated list.
pub fn has_worktree_at(host: &dyn NewWorktreeHost, project: &Project, dir: &str) -> bool {
    let root = path::trim(&project.directory);
    let dir = path::trim(dir.trim());
    // Membership follows the same inventory union as `workspaceSelectionDirectories`
    // (packages/app/src/workspaces/paths.ts), without cloning it for every session watcher.
    if path::same(dir, root) { return false; }
    host.new_worktree().listed.get(&project.id).is_some_and(|dirs| dirs.contains(dir))
        || opencode_kit::project::project_has_sandbox(&project.id, dir)
}

/// Asks the server for `project`'s worktrees (the worktree step opening, or one changing).
pub fn list_worktrees(host: &dyn NewWorktreeHost, project: &str) {
    let Some(root) = host.project(project).map(|p| p.directory.clone()) else { return };
    host.send_request(Request::Worktrees { project: project.to_owned(), root });
}

pub fn worktrees_listed(host: &mut dyn NewWorktreeHost, project: String, directories: Vec<String>, managed: Vec<String>) {
    // Match official `withWorktreeInventory` (`packages/app/src/workspaces/inventory.ts:17-27`):
    // project metadata arrives without worktrees, so the loaded `/api/worktree` inventory supplies
    // `project_sandboxes` for the session header, location card, and saved boot list.
    set_project_sandboxes(&project, directories.clone());
    host.new_worktree_mut().managed.insert(project.clone(), managed);
    host.new_worktree_mut().listed.insert(project, directories.into());
    host.invalidate_session_search();
}

pub fn worktree_updated(host: &dyn NewWorktreeHost, project: &str) {
    list_worktrees(host, project);
    host.send_request(Request::Projects);
}

pub fn branches_listed(
    host: &mut dyn NewWorktreeHost,
    directory: &str,
    search: &str,
    generation: u64,
    branches: Option<Vec<String>>,
) -> bool {
    let picker = &mut host.new_worktree_mut().picker;
    if !picker.is_open()
        || directory != picker.directory
        || !picker.typeahead.accepts_reply(search, generation, branches.is_some())
    {
        return false;
    }
    picker.typeahead.step(typeahead::Event::Answered { query: search, generation, items: branches.clone() });
    if search.is_empty() && let Some(list) = branches {
        picker.typeahead.step(typeahead::Event::Synced(&list));
        picker.listed = Some(list);
    }
    let keys: Vec<&str> = picker.typeahead.shown.iter().map(String::as_str).collect();
    picker.active.step(HighlightEvent::Rows(&keys));
    true
}

/// Opens the branch picker on the open draft's checkout.
pub fn open_branch_picker(host: &mut dyn NewWorktreeHost, tx: &mut Tx) {
    tx.instant();
    let directory = source_dir(host).to_owned();
    host.enqueue_branch_dir(directory.clone());
    let effects = {
        let picker = &mut host.new_worktree_mut().picker;
        // A new checkout drops the last one's list (`retarget`).
        if picker.directory != directory {
            picker.listed = None;
            picker.directory = directory;
        }
        picker.popover = Popover::Open;
        picker.search = TextEdit::new("");
        picker.search.focused = true;
        picker.active.clear();
        let initial = picker.listed.clone();
        picker.typeahead.step(typeahead::Event::Opened { initial: initial.as_deref(), failed: false, now: tx.clock() })
    };
    host.set_composer_focused(false);
    branch_effects(host, effects, tx);
}

pub fn close_branch_picker(host: &mut dyn NewWorktreeHost, tx: &mut Tx) {
    close_branch_picker_for(host, Close::Keys, tx);
}

fn close_branch_picker_for(host: &mut dyn NewWorktreeHost, why: Close, tx: &mut Tx) {
    tx.instant();
    host.new_worktree_mut().picker.close();
    if why == Close::Keys && !host.is_stage() {
        host.set_composer_focused(true);
    }
}

/// The typeahead's timers.
pub fn poll_branch_picker(host: &mut dyn NewWorktreeHost, now: f64, tx: &mut Tx) -> bool {
    if !host.new_worktree().picker.typeahead.pending() {
        return false;
    }
    let (before, effects, after) = {
        let ta = &mut host.new_worktree_mut().picker.typeahead;
        let before = ta.phase.clone();
        let effects = ta.step(typeahead::Event::Tick { now });
        (before, effects, ta.phase.clone())
    };
    branch_effects(host, effects, tx);
    before != after
}

fn branch_effects(host: &dyn NewWorktreeHost, effects: rune::machine::Effects<typeahead::Effect>, tx: &mut Tx) {
    for effect in effects {
        match effect {
            typeahead::Effect::WakeAt(due) => tx.wake_at(due),
            typeahead::Effect::Request { query, generation } => ask_branches(host, query, generation),
        }
    }
}

/// Asks the server for the checkout's branches matching `search`.
fn ask_branches(host: &dyn NewWorktreeHost, search: String, generation: u64) {
    let directory = host.new_worktree().picker.directory.clone();
    host.send_request(Request::Branches { directory, search, generation });
}

fn branch_rows(host: &dyn NewWorktreeHost) -> Vec<String> {
    let picker = &host.new_worktree().picker;
    let mut rows = picker.rows().0;
    if picker.search.text.is_empty() {
        rows.insert(0, CHECKOUT.to_owned());
    }
    rows
}

fn active_branch(host: &dyn NewWorktreeHost, rows: &[String]) -> Option<String> {
    host.new_worktree().picker.active.resolve(rows.iter().map(String::as_str))
}

fn choose_branch(host: &mut dyn NewWorktreeHost, branch: String, tx: &mut Tx) {
    if branch == CHECKOUT {
        if let Some(dir) = host.draft_project().map(|p| p.directory.clone()) {
            host.set_draft_dir(dir);
        }
    } else if let Some(id) = host.draft_id().map(str::to_owned) {
        host.new_worktree_mut().drafts.insert(id, Some(branch));
    }
    close_branch_picker(host, tx);
}

fn branch_picker_key(host: &mut dyn NewWorktreeHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if host.new_worktree().picker.search.is_composing() {
        return false;
    }
    let rows = branch_rows(host);
    let at = active_branch(host, &rows).and_then(|a| rows.iter().position(|r| *r == a));
    if ev.key == Key::Escape {
        close_branch_picker(host, tx);
        return true;
    }
    if let Some(step) = opencode_ui::popover::nav_step_tx(ev, false, tx) {
        if rows.is_empty() {
            return false;
        }
        tx.instant();
        let i = opencode_ui::popover::cycle(rows.len(), at, step);
        tx.scroll_into_view_in("branch-picker-scroll", format!("branch-{}", rows[i]));
        host.new_worktree_mut().picker.active.set(rows[i].clone());
        return true;
    }
    match ev.key {
        Key::Enter => {
            // The user's choice never rests on a row the pending query hasn't confirmed.
            if let Some(i) = at.filter(|&i| rows[i] == CHECKOUT || !host.new_worktree().picker.typeahead.stale) {
                choose_branch(host, rows[i].clone(), tx);
            }
        }
        _ => return false,
    }
    true
}

fn branch_search_changed(host: &mut dyn NewWorktreeHost, tx: &mut Tx) {
    tx.instant();
    let effects = {
        let picker = &mut host.new_worktree_mut().picker;
        let input = picker.search.text.clone();
        let effects = picker.typeahead.step(typeahead::Event::Input { input: &input, now: tx.clock() });
        let keys: Vec<&str> = picker.typeahead.shown.iter().map(String::as_str).collect();
        picker.active.step(HighlightEvent::Rows(&keys));
        effects
    };
    branch_effects(host, effects, tx);
}

fn toggle_branch_picker(host: &mut dyn NewWorktreeHost, tx: &mut Tx) {
    if host.new_worktree().picker.is_open() {
        close_branch_picker(host, tx);
    } else {
        open_branch_picker(host, tx);
    }
}

fn clear_branch_search(host: &mut dyn NewWorktreeHost, tx: &mut Tx) {
    let picker = &mut host.new_worktree_mut().picker;
    picker.search = TextEdit::new("");
    picker.search.focused = true;
    branch_search_changed(host, tx);
}

fn hover_branch(host: &mut dyn NewWorktreeHost, branch: &str, inside: bool, tx: &mut Tx) {
    if inside {
        tx.instant();
        host.new_worktree_mut().picker.active.step(HighlightEvent::Pointer(branch.to_owned()));
    }
}

fn close_branch_picker_outside(host: &mut dyn NewWorktreeHost, tx: &mut Tx) {
    close_branch_picker_for(host, Close::Outside, tx);
}

/// Display state for the new-worktree trigger when no explicit base branch is selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerBranch<'a> {
    /// Initial VCS lookup is in flight within the placeholder grace period.
    Pending,
    /// Initial VCS lookup exceeded the placeholder delay; render the skeleton pill.
    Skeleton,
    /// Settled on a branch name or concrete ref (such as `HEAD`).
    Branch(&'a str),
    /// Settled without a branch and not detached (lookup failed or non-git).
    Unresolved,
}

fn trigger_shell(host: &dyn NewWorktreeHost, p: &Pal, current: TriggerBranch<'_>) -> El {
    let open = host.new_worktree().picker.is_open();
    let display = draft_base(host).map_or(current, TriggerBranch::Branch);
    let label = match display {
        TriggerBranch::Branch(branch) => Some(opencode_i18n::t!("session.new.workspace.fromBranch", branch = branch)),
        TriggerBranch::Unresolved => Some(opencode_i18n::t!("rune.branch.choose").to_owned()),
        TriggerBranch::Pending | TriggerBranch::Skeleton => None,
    };
    let skeleton = matches!(display, TriggerBranch::Skeleton)
        .then(|| el().key("branch-skeleton").size(48.0, 8.0).radius(4.0).fill(p.layer2).a11y_hidden());
    let el = row()
        .key(TRIGGER).role("button").label_static(opencode_i18n::t!("rune.branch.choose")).expanded(open)
        .focus_inset(p)
        .hover_group().h(28.0).max_w(220.0).shrink().min_w(0.0).px(6.0).gap(6.0).center_y().radius(4.0)
        .fill(if open { p.pressed } else { Color::TRANSPARENT })
        .hover(if open { Color::TRANSPARENT } else { p.hover })
        .busy(matches!(display, TriggerBranch::Skeleton))
        .child(icon(&ic::BRANCH_OUT, 16.0).color(p.icon_muted))
        .children(label.map(|label| text(label).font(UI).color(if open { p.text } else { p.muted }).group_color(p.text).truncate_fade()))
        .children(skeleton)
        .child(icon(&ic::CHEVRON_DOWN, 14.0).ml(-2.0).color(p.icon_muted));
    if open {
        return el;
    }
    // Two commands, each with its shortcut: Choose worktree, then Choose branch (official
    // `new-session/workspace/selector.tsx` `BaseBranchPicker`, opencode#66097).
    el.help(opencode_i18n::t!("session.location.worktree")).help_keys(Bind::LocationSelect.keycaps())
        .help_row(opencode_i18n::t!("command.session.branch.choose")).help_keys(Bind::BranchChoose.keycaps())
}

/// The branch beside a new worktree (`selector.tsx:159-176`): `from <branch>` after the
/// branch-out glyph and before a small chevron, muted until the pointer is over it or its
/// picker is open, its 4 pt corners lit with the hover overlay (the pressed one while open).
pub fn trigger<H: NewWorktreeHost + 'static>(s: &H, p: &Pal, current: TriggerBranch<'_>) -> El {
    trigger_shell(s, p, current).on_press(|s: &mut H, tx: &mut Tx| toggle_branch_picker(s, tx))
}

fn picker_row_shell(p: &Pal, b: &str, active: Option<&str>, stale: bool, selected: Option<&str>, checkout_branch: &str) -> El {
    let checkout = b == CHECKOUT;
    let title = if checkout { opencode_i18n::t!("session.new.workspace.useMainCheckout") } else { b };
    row()
        .key(format!("branch-{b}")).role("option").label(title.to_owned())
        .w_full().h(28.0).px(8.0).gap(8.0).center_y().radius(4.0)
        .fill(if active == Some(b) { p.hover } else { Color::TRANSPARENT })
        // Rows the pending query hasn't confirmed (`opacity-50`).
        .opacity(if stale { 0.5 } else { 1.0 })
        .child(if checkout { text(title.to_owned()).font(UI).color(p.text).truncate() }
            else { text(title.to_owned()).font(UI).color(p.text).shrink().min_w(0.0).truncate() })
        .children(checkout.then(|| text(checkout_branch.to_owned()).font(UI).color(p.muted).shrink().min_w(0.0).truncate()))
        .child(rune::spacer())
        .children((selected == Some(b)).then(|| icon(&ic::CHECK, 14.0).color(p.icon_muted)))
}

/// The open picker under its trigger, and the layer that closes it.
pub fn picker<H: NewWorktreeHost + 'static>(s: &H, p: &Pal) -> Option<[El; 2]> {
    let host: &dyn NewWorktreeHost = s;
    if !host.new_worktree().picker.is_open() || host.draft_id().is_none() {
        return None;
    }
    let picker = &host.new_worktree().picker;
    let rows = branch_rows(host);
    let stale = picker.typeahead.stale;
    let active = active_branch(host, &rows);
    let source = source_dir(host);
    let checkout_branch = host.checkout_branch(source).unwrap_or("");
    let selected = draft_base(host).map(str::to_owned).or_else(|| host.checkout_branch(source).map(str::to_owned));
    // The search row: 32 tall, 12 in and 8 from the end, the glyph 8 before the field.
    let input = dlg::compact_search_field_colored(&picker.search, p, "branch-picker-input", opencode_i18n::t!("session.new.workspace.branch.search.placeholder"), p.faint)
        .on_edit(|s: &mut H| &mut s.new_worktree_mut().picker.search)
        .on_input_change(|s: &mut H, tx: &mut Tx| branch_search_changed(s, tx))
        .on_input_key(|s: &mut H, ev, tx| branch_picker_key(s, ev, tx));
    let clear = (!picker.search.text.is_empty()).then(|| {
        dlg::compact_icon_button(p, "branch-picker-clear", opencode_i18n::t!("ui.list.clearFilter"), icon(&ic::CIRCLE_XMARK, 14.0).color(p.icon_faint))
            .focus_inset(p)
            .on_press(|s: &mut H, tx: &mut Tx| clear_branch_search(s, tx))
    });
    let search = dlg::compact_search_row("branch-picker-search", dlg::SearchRowMetrics { h: 32.0, pl: 12.0, pr: 8.0, gap: 8.0 }, icon(&ic::MAGNIFYING_GLASS, 14.0).color(p.icon_muted), input, clear);
    let mut list = col().key("branch-picker-rows").w_full().padding(4.0);
    let list_h = 8.0 + if rows.is_empty() { 36.0 } else { 28.0 * rows.len() as f32 };
    if rows.is_empty() {
        let words = if picker.typeahead.failed() { opencode_i18n::t!("rune.branch.loadFailed") } else { opencode_i18n::t!("palette.empty") };
        list = list.child(row().key("branch-picker-empty").h(36.0).mx(4.0).px(8.0).py(4.0).center_y().child(text(words).font(UI).color(p.faint)));
    }
    for b in &rows {
        let (pick, hover) = (b.clone(), b.clone());
        list = list.child(
            picker_row_shell(p, b, active.as_deref(), stale, selected.as_deref(), checkout_branch)
                .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| hover_branch(s, &hover, inside, tx))
                .on_press(move |s: &mut H, tx: &mut Tx| choose_branch(s, pick.clone(), tx)),
        );
    }
    // `w-[243px] rounded-lg bg-layer-01`, `--v2-elevation-floating`, 4 pt under the trigger.
    let surface = col()
        .key("branch-picker")
        .role("dialog")
        .label_static(opencode_i18n::t!("rune.branch.choose"))
        .focus_return(TRIGGER)
        .on_escape(|s: &mut H, tx: &mut Tx| close_branch_picker(s, tx))
        .modal_tx(true, |s: &mut H, tx: &mut Tx| {
            close_branch_picker_outside(s, tx)
        })
        .w(243.0).radius(8.0).fill(p.layer1).elevate(p.floating).clip_soft(0.0)
        .transition(Transition::none()).motion(rune::Spring::NONE)
        .on_press(|_: &mut H| {})
        .child(search)
        .child(el().key("branch-picker-divider").h(0.5).w_full().fill(p.border))
        // The location dialog's `MenuScroll` (`new-session/location/dialog.tsx:335`).
        .child(opencode_ui::scroller::scroller("branch-picker-scroll").bar(opencode_ui::scroller::Bar::MenuScroll).build::<H>(p, col().w_full().h(list_h.min(224.0)), list));
    let scrim = el()
        .key("branch-picker-scrim").a11y_hidden().absolute(0.0, 0.0).w_full().h_full().transition(Transition::none())
        .on_background_press(|s: &mut H, tx: &mut Tx| close_branch_picker_outside(s, tx));
    Some([scrim, surface.anchored_fit(TRIGGER.to_owned(), Side::Bottom, Align::Start, 4.0)])
}
