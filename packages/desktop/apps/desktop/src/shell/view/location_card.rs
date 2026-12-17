//! The location card the header's location opens (`SessionLocation`'s `Menu.Content`): the
//! project, the workspace (with the Session details plugin's Move session to), the branch and the
//! folder as submenus (Copy branch name, Open in terminal; Copy path, Reveal, Open in), the
//! session's changes, the server when it isn't this computer's only one, and Edit project.

use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientU64, lenient_arms, strict_drain_map, strict_drain_seq,
};
use opencode_kit::project::{VCS_TIMEOUT, parse_vcs_bytes};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHashMap;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use super::location::TRIGGER;
use crate::App;
use crate::jobs::Apply;
use crate::popup::{self, Item, Menu};
use opencode_i18n::t;

/// Hard LRU cap on cached location-card folder branches across servers.
const MAX_LOCATION_BRANCHES: usize = 128;

fn branch_key(server: &ServerKey, dir: &str) -> (ServerKey, String) {
    (server.clone(), opencode_servers::home::same_directory_key(dir))
}

struct BranchEntry {
    branch: Option<String>,
    last_used: u64,
}

/// Each folder's branch, once read (`None` for a folder that isn't on one), and the recovery
/// dialog for a new worktree the session didn't move into.
#[derive(Default)]
pub struct Location {
    branches: FxHashMap<(ServerKey, String), BranchEntry>,
    clock: u64,
    changes: Changes,
    pub(super) recovery: Option<super::move_recovery::Recovery>,
    recovery_gen: u64,
}

impl Location {
    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    pub(super) fn next_recovery_gen(&mut self) -> u64 {
        self.recovery_gen = self.recovery_gen.wrapping_add(1);
        self.recovery_gen
    }

    fn insert_branch(
        &mut self,
        key: (ServerKey, String),
        branch: Option<String>,
        protected: &[Option<(ServerKey, String)>],
    ) {
        let tick = self.next_tick();
        self.branches.insert(key.clone(), BranchEntry { branch, last_used: tick });
        while self.branches.len() > MAX_LOCATION_BRANCHES {
            let Some(victim) = self.branches.iter()
                .filter(|(k, _)| **k != key && !protected.iter().any(|p| p.as_ref() == Some(*k)))
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            else { break };
            self.branches.remove(&victim);
        }
    }

    fn touch_branch(&mut self, key: &(ServerKey, String)) {
        let tick = self.next_tick();
        if let Some(entry) = self.branches.get_mut(key) {
            entry.last_used = tick;
        }
    }

    fn shrink_branches(&mut self) -> bool {
        if self.branches.is_empty() {
            if self.branches.capacity() > 0 { self.branches.shrink_to_fit(); return true; }
            return false;
        }
        if self.branches.capacity() > self.branches.len().max(16).saturating_mul(2) {
            let len = self.branches.len();
            self.branches.shrink_to(len);
            return true;
        }
        false
    }

    pub(crate) fn active_reading_key(&self) -> Option<(&ServerKey, &str)> {
        match &self.changes {
            Changes::Reading(srv, dir) => Some((srv, dir.as_str())),
            _ => None,
        }
    }

    pub(crate) fn active_reading_dir(&self) -> Option<&str> {
        self.active_reading_key().map(|(_, dir)| dir)
    }

    pub(crate) fn has_server(&self, server: &ServerKey) -> bool {
        self.branches.keys().any(|(srv, _)| srv == server)
            || self.changes.server() == Some(server)
            || self.recovery.as_ref().is_some_and(|r| r.server == *server)
    }

    /// Drops all cached location-card state belonging to removed server `server`.
    /// Returns `true` when an open move-recovery dialog for `server` was cleared so the caller
    /// can close [`super::move_recovery::OVERLAY_ID`] on the overlay stack.
    #[must_use]
    pub(crate) fn forget_server(&mut self, server: &ServerKey) -> bool {
        self.branches.retain(|(srv, _), _| srv != server);
        if self.changes.server() == Some(server) {
            self.changes = Changes::Closed;
        }
        let was_recovery_open = if self.recovery.as_ref().is_some_and(|r| r.server == *server) {
            self.recovery.take().is_some_and(|r| r.is_open())
        } else {
            false
        };
        let _ = self.shrink_branches();
        was_recovery_open
    }

    /// Untracked pre-check whether maintenance pruning would drop dead server/directory entries or slack.
    pub(crate) fn has_prunable(
        &self,
        keep_server: &dyn Fn(&ServerKey) -> bool,
        keep_dir: &dyn Fn(&ServerKey, &str) -> bool,
    ) -> bool {
        let slack = (self.branches.is_empty() && self.branches.capacity() > 0)
            || self.branches.capacity() > self.branches.len().max(16).saturating_mul(2);
        let reading = self.active_reading_key().map(|(srv, dir)| (srv, opencode_servers::home::same_directory_key(dir)));
        slack
            || self.branches.keys().any(|(srv, norm)| {
                !keep_server(srv)
                    || (!keep_dir(srv, norm) && !reading.as_ref().is_some_and(|(rs, rd)| *rs == srv && rd == norm))
            })
    }

    /// Prunes cached location-card branches for removed servers and inactive directories, then shrinks slack.
    pub(crate) fn prune_maintenance(
        &mut self,
        keep_server: &dyn Fn(&ServerKey) -> bool,
        keep_dir: &dyn Fn(&ServerKey, &str) -> bool,
    ) -> bool {
        let before = self.branches.len();
        let reading = self.active_reading_key().map(|(srv, dir)| (srv.clone(), opencode_servers::home::same_directory_key(dir)));
        self.branches.retain(|(srv, norm), _| {
            keep_server(srv)
                && (keep_dir(srv, norm) || reading.as_ref().is_some_and(|(rs, rd)| rs == srv && rd == norm))
        });
        let removed = self.branches.len() != before;
        let shrunk = self.shrink_branches();
        removed || shrunk
    }
}

#[cfg(feature = "perf-monitor")]
impl Location {
    /// Approximate heap bytes retained by cached folder branches, active working-tree diff
    /// reads, and move-recovery state, deduplicating shared `ServerKey` `Arc<str>`s.
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        let cap = self.branches.capacity();
        let table = if cap == 0 {
            0
        } else {
            let raw = cap.saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
            raw.checked_next_power_of_two()
                .unwrap_or(raw)
                .saturating_mul(size_of::<((ServerKey, String), BranchEntry)>().saturating_add(1))
                .saturating_add(16)
        };
        let mut add_srv = |srv: &ServerKey| {
            if !srv.0.is_empty() && seen_bytes.insert(std::sync::Arc::as_ptr(&srv.0).cast::<()>().addr()) {
                srv.0.len()
            } else {
                0
            }
        };
        let mut total = table;
        for ((srv, dir), entry) in &self.branches {
            total = total
                .saturating_add(add_srv(srv))
                .saturating_add(dir.capacity())
                .saturating_add(entry.branch.as_ref().map_or(0, String::capacity));
        }
        match &self.changes {
            Changes::Closed => {}
            Changes::Reading(srv, dir) | Changes::Ready(srv, dir, ..) | Changes::Failed(srv, dir) => {
                total = total.saturating_add(add_srv(srv)).saturating_add(dir.capacity());
            }
        }
        if let Some(rec) = &self.recovery {
            total = total.saturating_add(add_srv(&rec.server)).saturating_add(rec.estimated_bytes());
        }
        total
    }
}

/// Returns the currently open location card's `(server, session_dir)` and `(server, project_root)`
/// branch keys so LRU eviction never drops the card on screen.
fn open_card_keys(s: &App) -> [Option<(ServerKey, String)>; 2] {
    if !s.popup.open_at(TRIGGER) {
        return [None, None];
    }
    let crate::Route::Session { id, .. } = rune::Tracked::untracked(&s.route) else {
        return [None, None];
    };
    let Some(info) = s.session_untracked(id) else {
        return [None, None];
    };
    let server = crate::servers::runtime::active(s);
    let dir = rune::Tracked::untracked(&s.queue.starts).directory(&info.id).unwrap_or(&info.directory);
    let dir_key = branch_key(server, dir);
    let root_key = s.project_for_session_in(info, dir).map(|p| branch_key(server, &p.directory));
    [Some(dir_key), root_key]
}

/// Keeps cached location-card branches current when `vcs.branch.updated` arrives.
pub(crate) fn branch_updated(s: &mut App, server: &ServerKey, dir: &str, branch: Option<String>) {
    let key = branch_key(server, dir);
    if rune::Tracked::untracked(&s.location).branches.contains_key(&key) {
        let tick = s.location.next_tick();
        if let Some(slot) = s.location.branches.get_mut(&key) {
            slot.branch = branch;
            slot.last_used = tick;
        }
    }
}

/// Streams `(file_count, additions, deletions)` from `/api/vcs/diff?mode=working&context=0&…`
/// while draining `"patch"` / `"before"` / `"after"` via `StrictIgnored` (zero DOM / patch strings).
fn parse_diff_summary_bytes(bytes: &[u8]) -> Result<Option<(usize, u32, u32)>, String> {
    opencode_kit::json::from_slice::<WireDiffSummaryEnvelope>(bytes)
        .map(|v| v.0)
        .map_err(|e| e.to_string())
}

struct WireDiffRow(u32, u32);

impl<'de> Deserialize<'de> for WireDiffRow {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireDiffRow, WireDiffRow(0, 0));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<WireDiffRow, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireDiffRow(0, 0))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireDiffRow, A::Error> {
                let (mut additions, mut deletions) = (None, None);
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "additions" => additions = map.next_value::<StrictLenientU64>()?.0,
                        "deletions" => deletions = map.next_value::<StrictLenientU64>()?.0,
                        _ => { map.next_value::<StrictIgnored>()?; }
                    }
                }
                Ok(WireDiffRow(additions.unwrap_or(0) as u32, deletions.unwrap_or(0) as u32))
            }
        }
        d.deserialize_any(V)
    }
}

struct StrictDiffSummarySeq(Option<(usize, u32, u32)>);

impl<'de> Deserialize<'de> for StrictDiffSummarySeq {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictDiffSummarySeq, StrictDiffSummarySeq(None));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<StrictDiffSummarySeq, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictDiffSummarySeq(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<StrictDiffSummarySeq, A::Error> {
                let (mut count, mut additions, mut deletions) = (0usize, 0u32, 0u32);
                while let Some(WireDiffRow(a, d)) = seq.next_element::<WireDiffRow>()? {
                    count = count.saturating_add(1);
                    additions = additions.saturating_add(a);
                    deletions = deletions.saturating_add(d);
                }
                Ok(StrictDiffSummarySeq(Some((count, additions, deletions))))
            }
        }
        d.deserialize_any(V)
    }
}

struct WireDiffSummaryEnvelope(Option<(usize, u32, u32)>);

impl<'de> Deserialize<'de> for WireDiffSummaryEnvelope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireDiffSummaryEnvelope, WireDiffSummaryEnvelope(None));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WireDiffSummaryEnvelope, A::Error> {
                let (mut count, mut additions, mut deletions) = (0usize, 0u32, 0u32);
                while let Some(WireDiffRow(a, d)) = seq.next_element::<WireDiffRow>()? {
                    count = count.saturating_add(1);
                    additions = additions.saturating_add(a);
                    deletions = deletions.saturating_add(d);
                }
                Ok(WireDiffSummaryEnvelope(Some((count, additions, deletions))))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireDiffSummaryEnvelope, A::Error> {
                let mut data = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" { data = map.next_value::<StrictDiffSummarySeq>()?.0; }
                    else { map.next_value::<StrictIgnored>()?; }
                }
                Ok(WireDiffSummaryEnvelope(data))
            }
        }
        d.deserialize_any(V)
    }
}

/// The location menu's working-tree count is ungrouped, independent of the Review tab's scope.
#[derive(Default)]
enum Changes {
    #[default]
    Closed,
    Reading(ServerKey, String),
    Ready(ServerKey, String, usize, u32, u32),
    Failed(ServerKey, String),
}

impl Changes {
    fn server(&self) -> Option<&ServerKey> {
        match self {
            Self::Closed => None,
            Self::Reading(srv, _) | Self::Ready(srv, ..) | Self::Failed(srv, _) => Some(srv),
        }
    }
}

/// Opens the location card for the routed session, and reads the branches it shows: its
/// folder's, and its project root's for a folder on none.
pub(super) fn open_card(s: &mut App, tx: &mut Tx) {
    tx.instant();
    if s.popup.open_at(TRIGGER) {
        return popup::dismiss(s, tx);
    }
    let crate::Route::Session { id, .. } = &*s.route else { return };
    let Some(info) = s.session(id).cloned() else { return };
    let session_dir = s.queue.starts.directory(&info.id).unwrap_or(&info.directory).to_owned();
    if opencode_kit::path::is_scratch(&session_dir) {
        return show(s, &info, tx);
    }
    let server = crate::servers::runtime::active(s).clone();
    // The changes row keeps the session's changes fresh while the card shows, and Move session
    // to lists the project's worktrees as they are now.
    if s.live() {
        let srv_key = server.clone();
        let dir = session_dir.clone();
        s.location.changes = Changes::Reading(srv_key.clone(), dir.clone());
        s.job(move |srv| {
            let path = format!("/api/vcs/diff?mode=working&context=0&location%5Bdirectory%5D={}", crate::switcher::encode(&dir));
            let answer = srv
                .get_json_within_with(&path, VCS_TIMEOUT, parse_diff_summary_bytes)
                .ok()
                .flatten();
            Box::new(move |s: &mut App, tx: &mut Tx| {
                if matches!(&s.location.changes, Changes::Reading(k, p) if *k == srv_key && p == &dir) {
                    s.location.changes = match answer {
                        Some((count, a, d)) => Changes::Ready(srv_key.clone(), dir, count, a, d),
                        None => Changes::Failed(srv_key.clone(), dir),
                    };
                    reshow(s, &srv_key, tx);
                }
            }) as Apply
        });
    } else {
        s.ensure_session_review(&info.id);
    }
    let resolved = s.project_for_session_in(&info, &session_dir).cloned();
    if let Some(proj) = resolved.as_ref().filter(|p| p.id != "global") {
        s.list_worktrees(&proj.id);
    }
    show(s, &info, tx);
    let root = resolved.map(|p| p.directory);
    for dir in std::iter::once(session_dir).chain(root) {
        let key = branch_key(&server, &dir);
        if s.location.branches.contains_key(&key) {
            s.location.touch_branch(&key);
            continue;
        }
        let srv_key = server.clone();
        s.job(move |srv| {
            let path = format!("/api/vcs?location%5Bdirectory%5D={}", crate::switcher::encode(&dir));
            let vcs = srv
                .get_json_within_with(&path, VCS_TIMEOUT, parse_vcs_bytes)
                .ok();
            Box::new(move |s: &mut App, tx: &mut Tx| {
                let Some((branch, detached)) = vcs else { return };
                s.sidebar_inbox.branches.updated_vcs(&srv_key, &dir, branch.clone(), detached);
                let protected = open_card_keys(s);
                s.location.insert_branch(branch_key(&srv_key, &dir), branch, &protected);
                reshow(s, &srv_key, tx);
            }) as Apply
        });
    }
}

/// Draws the open card again with what it's learned.
fn reshow(s: &mut App, server: &ServerKey, tx: &mut Tx) {
    if s.popup.open_at(TRIGGER)
        && let crate::Route::Session { id, server: route_server, .. } = &*s.route
        && route_server == server
        && *crate::servers::runtime::active(s) == *server
        && let Some(info) = s.session(id).cloned()
    {
        tx.instant();
        show(s, &info, tx);
    }
}

fn show(s: &mut App, info: &opencode_kit::model::SessionInfo, tx: &mut Tx) {
    let server = crate::servers::runtime::active(s);
    let dir = s.queue.starts.directory(&info.id).unwrap_or(&info.directory).to_owned();
    let dir_key = branch_key(server, &dir);
    let project = s.project_for_session_in(info, &dir).cloned();
    let name = crate::view::project_or_dir(project.as_ref(), &dir);
    let sid = info.id.clone();
    let projectless = opencode_kit::path::is_scratch(&dir);
    let git = !projectless && (project.as_ref().is_some_and(|p| opencode_kit::model::project_git(&p.id))
        || s.location.branches.get(&dir_key).is_some_and(|e| e.branch.is_some()));
    let worktree = super::location::worktree_name(s, project.as_ref(), &dir);
    let child = info.parent.is_some();
    let can_move_other = !projectless && !child
        && crate::session::meta::flags::server_flag_state(s, server, "move_session_project") == Some(true);

    let mut menu = Menu::new(name.clone()).width(320.0).card();
    let mut head = Item::new("project", name.clone()).medium().enabled(project.is_some());
    if let Some(p) = &project {
        head = head.project(p.directory.clone());
    }
    menu = menu.item(head);

    if projectless && !child {
        let projects = crate::projects::unique_projects(s);
        let mut targets = Menu::new(t!("plugin.details.move.menu")).min_width(200.0);
        for project in &projects {
            targets = targets.item(Item::new(format!("move-to:{}", project.directory), project.name.clone())
                .icon(&ic::FOLDER).enabled(!s.busy(&sid)));
        }
        if !projects.is_empty() {
            menu = menu.submenu_icon("move-project", t!("plugin.details.move.menu"), &ic::FOLDER, targets);
        }
    }
    let workspace_row = worktree.is_some() || git;
    if workspace_row || (can_move_other && project.is_some()) {
        let (glyph, label) = match &worktree {
            Some(w) => (&ic::OUTLINE_WORKTREE, w.clone()),
            None => (&ic::MONITOR, t!("plugin.details.workspace.local").to_owned()),
        };
        // Session details' workspace row: where a root session can move (a subagent's only tells).
        menu = match &project {
            Some(p) if !child => menu.submenu_icon("workspace", label, glyph, move_menu(s, p, &dir, info, workspace_row, can_move_other)),
            _ => menu.item(Item::new("workspace", label).icon(glyph).detail()),
        };
    }

    let branch = s.location.branches.get(&dir_key).and_then(|e| e.branch.clone());
    if git {
        menu = match &branch {
            Some(b) => {
                let mut sub = Menu::new(b.clone()).min_width(172.0).item(Item::new("copy-branch", t!("session.location.copyBranch")).icon(&ic::OUTLINE_COPY));
                // The terminal plugin's row (`session.location.branch.menu`).
                if s.live_terminals().is_none_or(|(_, observer)| !observer) {
                    sub = sub.item(Item::new("open-terminal", t!("plugin.terminal.location.open")).icon(&ic::OUTLINE_CONSOLE));
                }
                menu.submenu_icon("branch", b.clone(), &ic::BRANCH, sub)
            }
            None => {
                let base = project
                    .as_ref()
                    .filter(|p| opencode_servers::home::same_directory_key(&p.directory) != dir_key.1)
                    .and_then(|p| s.location.branches.get(&branch_key(server, &p.directory)).and_then(|e| e.branch.clone()));
                let line = match base {
                    Some(base) => format!("{} \u{b7} {}", t!("plugin.details.noBranch"), t!("plugin.details.basedOn", branch = base)),
                    None => t!("plugin.details.noBranch").to_owned(),
                };
                menu.item(Item::new("no-branch", line).icon(&ic::BRANCH).detail())
            }
        };
    }

    // Session details' changes row (`session.location.menu`): picking it opens the review.
    if git {
        menu = menu.item(changes_row(s, server, &dir, &sid));
    }

    menu = menu.separator();
    if let crate::Source::Live { server, .. } = &*s.source
        && !server.is_local()
    {
        menu = menu.item(Item::new("server", server.base.clone()).icon(&ic::SERVER).detail());
    }
    let mut folder = Menu::new(dir.clone()).item(Item::new("copy-path", t!("session.location.copyPath")).icon(&ic::OUTLINE_COPY));
    if matches!(&*s.source, crate::Source::Live { server, .. } if server.is_local()) {
        folder = folder.item(Item::new("reveal", reveal_label()).icon(&ic::OUTLINE_ARROW_UP_RIGHT));
    }
    // The file plugin's row (`session.location.path.menu`): Open in the chosen app.
    if let Some((_, label)) = crate::open_in::current_non_finder(s) {
        folder = folder.item(Item::new("open-in", t!("plugin.file.open.ariaLabel", app = label)).icon(&ic::OUTLINE_ARROW_UP_RIGHT));
    }
    if projectless {
        menu = menu.submenu_icon("path", t!("desktop.dialog.files"), &ic::FOLDER, folder);
    } else {
        menu = menu.submenu_path("path", dir.clone(), &ic::FOLDER, folder)
            .separator().item(Item::new("settings", t!("dialog.project.edit.title")).icon(&ic::SETTINGS_GEAR).enabled(project.is_some()));
    }

    let project_id = project.as_ref().map(|p| p.id.clone());
    let root = project.as_ref().map(|p| p.directory.clone());
    popup::open_drawn(s, menu, TRIGGER, tx, move |s, picked, tx| match picked {
        Some("project") => {
            let server = crate::servers::runtime::active(s).clone();
            if let Some(proj) = project.as_ref() {
                return super::home::browse::history(s, &server, proj, tx);
            }
            s.open_session_search(tx);
        }
        Some("copy-branch") => copied(s, branch.as_deref().unwrap_or_default(), tx),
        Some("open-terminal") => s.create_terminal_tab(None, tx),
        Some("changes") => s.show_review(&sid, tx),
        Some("copy-path") => copied(s, &dir, tx),
        Some("reveal") => {
            if let Err(e) = reveal_target(s, &dir).and_then(|t| reveal(&t)) {
                crate::status_toast::fail(s, t!("common.requestFailed"), e);
            }
        }
        Some("open-in") => {
            if let Some((app, _)) = crate::open_in::current_non_finder(s) {
                s.open_in_app(&app, "", false);
            }
        }
        Some("settings") => match root.as_deref() {
            Some(dir) => s.edit_project(dir, tx),
            None => {
                tx.instant();
                s.open_settings();
            }
        },
        Some("move-choose") => move_choose(s, &sid, tx),
        Some(id) if id.starts_with("move-") => move_session(s, &sid, &dir, project_id.as_deref(), root.as_deref(), id),
        _ => {}
    });
}

/// The changes row: "N Changed files" and its lines, "No changes", or "Loading changes…".
fn changes_row(s: &App, server: &ServerKey, dir: &str, sid: &str) -> Item {
    let item = |title: &str| Item::new("changes", title.to_owned()).icon(&ic::REVIEW);
    if s.live() {
        return match &s.location.changes {
            Changes::Ready(k, p, 0, ..) if k == server && p == dir => item(t!("plugin.details.noChanges")),
            Changes::Ready(k, p, n, a, d) if k == server && p == dir => {
                let (n, a, d) = (*n, *a, *d);
                item(&opencode_i18n::plural!("ui.sessionTurn.diffs.changed", n)).diff(a, d)
            }
            Changes::Failed(k, p) if k == server && p == dir => item(t!("rune.review.readFailed")),
            _ => item(t!("plugin.details.loadingChanges")),
        };
    }
    match s.kernel.slots.get(&crate::review::REVIEW).sessions.get(sid) {
        Some(r) if r.load.ready() && r.meta.is_empty() => item(t!("plugin.details.noChanges")),
        Some(r) if r.load.ready() => {
            let (added, removed) = r.totals();
            let n = r.meta.len();
            item(&opencode_i18n::plural!("ui.sessionTurn.diffs.changed", n)).diff(added, removed)
        }
        _ => item(t!("plugin.details.loadingChanges")),
    }
}

/// Session details' Move session to (`SessionWorkspaceMenu`): the project's root, a new
/// worktree, and its other worktrees; disabled while the session runs. With the
/// `move_session_project` flag, also another known project on this server or a safe folder pick,
/// and a note that the files stay in the original folder.
fn move_menu(s: &App, project: &opencode_kit::model::Project, dir: &str, info: &opencode_kit::model::SessionInfo, workspace_row: bool, move_other: bool) -> Menu {
    let running = s.busy(&info.id);
    let norm = |d: &str| d.trim_end_matches(['/', '\\']).replace('\\', "/");
    let mut menu = Menu::new(t!("plugin.details.move.menu"))
        .min_width(200.0)
        .width(if move_other { 240.0 } else { 200.0 })
        .group(t!("plugin.details.move.menu"));
    if workspace_row {
        if norm(&project.directory) != norm(dir) {
            menu = menu.item(Item::new("move-local", t!("plugin.details.workspace.local")).icon(&ic::MONITOR).enabled(!running));
        }
        menu = menu.item(Item::new("move-new", t!("plugin.details.workspace.new")).icon(&ic::PLUS).enabled(!running));
        // The server's worktree inventory, as Desktop lists it when the menu opens (`list-worktrees`).
        let worktrees: Vec<String> = s.project_worktrees(&project.id, &project.directory).into_iter().filter(|w| norm(w) != norm(dir)).collect();
        // The existing worktrees in a submenu of their own, flush against its row (`Menu.Sub gutter={0}`).
        if !worktrees.is_empty() {
            let mut existing = Menu::new(t!("plugin.details.workspace.existing")).min_width(200.0).width(200.0).gap(0.0);
            for w in worktrees {
                let name = opencode_kit::path::basename(w.trim_end_matches(['/', '\\'])).to_owned();
                existing = existing.item(Item::new(format!("move-to:{w}"), name).icon(&ic::OUTLINE_WORKTREE).enabled(!running));
            }
            menu = menu.submenu_icon("move-existing", t!("plugin.details.workspace.existing"), &ic::OUTLINE_WORKTREE, existing);
        }
    }
    if move_other {
        let current_key = opencode_servers::home::same_directory_key(dir);
        let root_key = opencode_servers::home::same_directory_key(&project.directory);
        let targets: Vec<_> = crate::projects::unique_projects(s)
            .into_iter()
            .filter(|other| {
                if other.id == "global" || other.id == project.id || other.directory.is_empty() || opencode_kit::path::is_scratch(&other.directory) {
                    return false;
                }
                let key = opencode_servers::home::same_directory_key(&other.directory);
                key != current_key && key != root_key
            })
            .collect();
        if workspace_row {
            menu = menu.separator();
        }
        if !targets.is_empty() {
            let mut list = Menu::new(t!("home.projects")).min_width(200.0).width(200.0);
            for other in targets {
                list = list.item(Item::new(format!("move-to:{}", other.directory), other.name.clone())
                    .project(other.directory.clone())
                    .enabled(!running));
            }
            menu = menu.submenu_icon("move-project", t!("home.projects"), &ic::FOLDER, list);
        }
        menu = menu
            .item(Item::new("move-choose", t!("desktop.dialog.chooseFolder")).icon(&ic::FOLDER).enabled(!running))
            .separator()
            .item(Item::new("move-note", t!("rune.location.filesStay")).detail());
    }
    menu
}

/// Moves session `sid` where `pick` says: the project's root, a new worktree made from
/// `project.canonical` (resolving `dir` via `/api/location` when project metadata isn't loaded,
/// matching `packages/gui-plugins/src/details/workspace-menu.tsx:343-349`), or an existing
/// worktree or project. Failures appear in a toast or the new-worktree recovery dialog.
fn move_session(s: &mut App, sid: &str, dir: &str, project: Option<&str>, root: Option<&str>, pick: &str) {
    let server = crate::servers::runtime::active(s).clone();
    let (sid, dir) = (sid.to_owned(), dir.to_owned());
    let project = project.filter(|p| !p.is_empty()).map(str::to_owned);
    let root = root.filter(|r| !r.is_empty()).map(str::to_owned);
    let target = match pick {
        "move-local" => root.clone(),
        "move-new" => None,
        other => other.strip_prefix("move-to:").map(str::to_owned),
    };
    if pick != "move-new" && target.is_none() {
        return;
    }
    s.job(move |srv| {
        let (project_id, moved) = match target {
            Some(t) => (project.unwrap_or_default(), srv.move_session(&sid, &t).map(|_| None)),
            None => {
                let resolved = match (project, root) {
                    (Some(pid), Some(canonical)) => Ok((pid, canonical)),
                    (pid, canonical) => srv.resolve_location(&dir).map(|loc| {
                        let pid = pid.unwrap_or(loc.project_id);
                        let from = canonical.unwrap_or(loc.canonical);
                        (pid, from)
                    }),
                };
                match resolved {
                    Ok((pid, from)) => {
                        let res = srv.create_worktree(&pid, &from, None).map(Some);
                        (pid, res)
                    }
                    Err(e) => (String::new(), Err(e)),
                }
            }
        };
        Box::new(move |s: &mut App, _tx: &mut Tx| match moved {
            Ok(Some(created)) => super::move_recovery::move_into(s, server, sid, project_id, created),
            Ok(None) => {}
            Err(e) => crate::status_toast::fail(s, t!("plugin.details.move.failed"), e),
        }) as Apply
    });
}

/// Move session to › Choose a folder: the safe folder picker for the active server (this
/// computer's folder dialog, or the server's own browser).
fn move_choose(s: &mut App, sid: &str, tx: &mut Tx) {
    let server = crate::servers::runtime::active(s).clone();
    let target_server = server.clone();
    let session = sid.to_owned();
    let picked: crate::projects::remote_picker::OnPick = std::rc::Rc::new(move |h: &mut dyn crate::projects::ProjectsHost, directory: String, _tx: &mut Tx| {
        h.move_session_picked(&target_server, &session, directory);
    });
    crate::projects::remote_picker::pick_settling(s, &server, t!("desktop.dialog.chooseFolder").to_owned(), tx, picked, None);
}

/// The folder picked for the location card's Move session to › Choose a folder: ignore a pick
/// from another server or session that is no longer a root session, or a scratch, same or busy
/// target.
pub(crate) fn move_picked(s: &mut App, server: &ServerKey, sid: &str, directory: String) {
    if crate::servers::runtime::active(s) != server || s.busy(sid) {
        return;
    }
    let Some(info) = s.session(sid) else { return };
    if info.parent.is_some() {
        return;
    }
    let current = s.queue.starts.directory(&info.id).unwrap_or(&info.directory);
    let target = opencode_kit::path::trim(&directory);
    if target.is_empty() || opencode_kit::path::is_scratch(target) || opencode_kit::path::is_scratch(current) {
        return;
    }
    if opencode_servers::home::same_directory_key(target) == opencode_servers::home::same_directory_key(current) {
        return;
    }
    let current = current.to_owned();
    move_session(s, sid, &current, None, None, &format!("move-to:{target}"));
}

fn copied(s: &mut App, value: &str, tx: &mut Tx) {
    tx.copy(value.to_owned());
    crate::status_toast::succeed(s, t!("common.copied"), value);
}

/// The folder's row in the card (Desktop's `fileManagerApp(os).actionLabel`).
#[cfg(target_os = "windows")]
pub(crate) fn reveal_label() -> &'static str {
    opencode_i18n::t!("session.header.reveal.fileExplorer")
}
#[cfg(target_os = "macos")]
pub(crate) fn reveal_label() -> &'static str {
    opencode_i18n::t!("session.header.reveal.finder")
}
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(crate) fn reveal_label() -> &'static str {
    opencode_i18n::t!("session.header.reveal.containingFolder")
}

/// Error string returned by [`reveal`] when a verified local path does not exist on disk,
/// so callers never need to touch `Path::exists()` on a refused UNC/mapped/reparse path.
pub(crate) const MISSING_DIR_ERR: &str = "Path doesn't exist";

/// The folder Reveal shows for workspace `dir`: its root as pinned at start-up (the real folder
/// behind a symlink or junction). A root that couldn't be pinned then says so, and that its links
/// are refused until the app restarts; a missing folder still reaches `reveal`'s own message.
pub(crate) fn reveal_target(s: &App, dir: &str) -> Result<String, String> {
    if !s.can_reveal_outside() {
        return Ok(dir.to_owned());
    }
    match s.pinned_local_root(dir) {
        Some(root) => Ok(root),
        None if !std::path::Path::new(dir).exists() => Ok(dir.to_owned()),
        None => Err(t!("rune.files.root.refused").to_owned()),
    }
}

/// Shows folder `dir` in the system's file manager; a headless run opens nothing. Verifies local
/// fixed drive / `MNT_LOCAL`, non-`subst`-UNC, zero symlinks/reparse points, directory kind, and
/// non-bundle on macOS BEFORE touching disk, then reveals via `browser_policy::reveal_in_file_manager`
/// (never spawns bare `explorer.exe <path>` or `/usr/bin/open <path>`).
pub(crate) fn reveal(dir: &str) -> Result<(), String> {
    if crate::headless() {
        return Ok(());
    }
    let verified = browser_policy::verify_local_path(dir).map_err(|e| match e {
        browser_policy::LocalPathError::NotFound => MISSING_DIR_ERR.to_owned(),
        other => other.to_string(),
    })?;
    if !verified.is_dir || browser_policy::is_macos_bundle(&verified.path) {
        return Err("Path is not a local folder".into());
    }
    harness_log::reveal(&verified.path).map(|_| ()).map_err(|e| e.to_string())
}
