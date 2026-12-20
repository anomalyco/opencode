//! Origin-scoped pending request types, validation predicates, and replay helpers for
//! `#[rune::split("workspace_tools")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::sync::Weak;

use opencode_kernel::AppOverlays;
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use rune::{Key, KeyEvent, Tracked, Tx};

use super::WorkspaceToolsModule;
use crate::projects::HOME_STATE;
use crate::projects::home::Browser;
use crate::servers::runtime::{active, desired, same_peer_key, signed_out, with_server_no_snap};
use crate::settings::SETTINGS_SCREEN;
use crate::view::home::browse;
use crate::{App, Route, Source};

/// Maximum entries retained per background stash (`u32` bitmask in [`DropFlags`]).
pub(super) const MAX_STASHED: usize = 32;
pub(super) const WORKTREE_PICKER_OVERLAY_ID: &str = "overlay.worktree_picker";
pub(super) const BRANCH_TRIGGER: &str = "location-branch";

/// Route-independent server checkout identity and connection generation (`token_alive() &&
/// same_peer_key`), preserving the exact original requested key alongside the resolved checkout key
/// so deferred actions never rewrite keys to aliases or execute across a server switch,
/// reconnect/refit, peer removal, rekey, or sign-out.
#[derive(Clone)]
pub(super) struct ServerOrigin {
    pub(super) requested: ServerKey,
    resolved: ServerKey,
    base: Option<String>,
    token: Weak<()>,
}

impl ServerOrigin {
    fn capture_checked_out(s: &App, requested: ServerKey, resolved: ServerKey) -> Self {
        let base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.clone()),
            Source::Fixture => None,
        };
        Self { requested, resolved, base, token: s.server_jobs_token() }
    }

    pub(super) fn capture_active(s: &App) -> Self {
        let cur = s.checkout.active_untracked().clone();
        Self::capture_checked_out(s, cur.clone(), cur)
    }

    pub(super) fn capture_for(s: &mut App, server: &ServerKey) -> Option<Self> {
        if signed_out(server) {
            return None;
        }
        let resolved = s.checkout.resolve_server(server)?;
        if signed_out(&resolved) || !same_peer_key(server, &resolved) || *server != resolved {
            return None;
        }
        let requested = server.clone();
        if *s.checkout.active_untracked() == resolved {
            return Some(Self::capture_checked_out(s, requested, resolved));
        }
        let resolved_copy = resolved.clone();
        with_server_no_snap(s, &resolved, move |app| {
            Self::capture_checked_out(app, requested, resolved_copy)
        })
    }

    pub(super) fn token_alive(&self) -> bool {
        self.token.upgrade().is_some()
    }

    pub(super) fn is_live_and_signed_in(&self) -> bool {
        self.token_alive()
            && !signed_out(&self.requested)
            && !signed_out(&self.resolved)
            && self.requested == self.resolved
            && same_peer_key(&self.requested, &self.resolved)
    }

    pub(super) fn matches_active(&self, s: &App) -> bool {
        let cur = s.checkout.active_untracked();
        if !self.is_live_and_signed_in() || signed_out(cur) {
            return false;
        }
        let cur_base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.as_str()),
            Source::Fixture => None,
        };
        cur_base.map(|b| b.trim_end_matches('/'))
            == self.base.as_deref().map(|b| b.trim_end_matches('/'))
            && *cur == self.requested
            && *cur == self.resolved
            && same_peer_key(&self.resolved, cur)
    }

    pub(super) fn matches_server(&self, s: &mut App) -> bool {
        if !self.is_live_and_signed_in() {
            return false;
        }
        let Some(current) = s.checkout.resolve_server(&self.requested) else {
            return false;
        };
        if signed_out(&current)
            || current != self.requested
            || current != self.resolved
            || !same_peer_key(&self.requested, &current)
        {
            return false;
        }
        if *s.checkout.active_untracked() == current {
            self.matches_active(s)
        } else {
            with_server_no_snap(s, &current, |app| self.matches_active(app)).unwrap_or(false)
        }
    }
}

fn active_draft_dir(s: &App, tracked: bool) -> Option<String> {
    let route = if tracked { &*s.route } else { Tracked::untracked(&s.route) };
    let Route::Draft(id) = route else { return None };
    let tabs = if tracked { &*s.tabs } else { Tracked::untracked(&s.tabs) };
    let dir = tabs.iter().find(|t| t.is_draft() && t.id == *id).map_or_else(
        || if tracked { s.default_dir.as_str() } else { Tracked::untracked(&s.default_dir).as_str() },
        |t| t.directory.as_str(),
    );
    Some(dir.to_owned())
}

fn active_session_dir(s: &App, tracked: bool) -> Option<String> {
    let route = if tracked { &*s.route } else { Tracked::untracked(&s.route) };
    let Route::Session { server, id } = route else { return None };
    if *server != *s.checkout.active_untracked() {
        return None;
    }
    s.session_untracked(id)
        .map(|info| info.directory.as_str())
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
}

fn is_settings_open(s: &App, tracked: bool) -> bool {
    if tracked {
        s.settings_open()
    } else {
        s.kernel.slots.try_untracked(&SETTINGS_SCREEN).is_some_and(|st| st.is_open())
    }
}

pub(super) struct UiOrigin {
    server: ServerKey,
    server_origin: Option<ServerOrigin>,
    route: Route,
    nav_index: usize,
    settings_open: bool,
    draft_dir: Option<String>,
    session_dir: Option<String>,
}

impl UiOrigin {
    pub(super) fn capture_active(s: &mut App) -> Box<Self> {
        s.sync_history();
        let origin = ServerOrigin::capture_active(s);
        let server = origin.requested.clone();
        Box::new(Self {
            server,
            server_origin: Some(origin),
            route: Tracked::untracked(&s.route).clone(),
            nav_index: Tracked::untracked(&s.nav).index(),
            settings_open: is_settings_open(s, false),
            draft_dir: active_draft_dir(s, false),
            session_dir: active_session_dir(s, false),
        })
    }

    /// Captures the window's page-level UI origin even when `browse::history` is invoked inside a
    /// temporary `runtime::with_server` checkout targeting a parked server. Returns whether `s` is
    /// currently checked out on a different server than `page_server`.
    pub(super) fn capture_for_browse(s: &mut App) -> (Box<Self>, bool) {
        s.sync_history();
        let page_server = {
            let _paused = rune::tracked::Paused::new();
            if s.live() { desired(s) } else { s.checkout.active_untracked().clone() }
        };
        let temp_swapped = *s.checkout.active_untracked() != page_server;
        let server_origin = ServerOrigin::capture_for(s, &page_server);
        let origin = Box::new(Self {
            server: page_server,
            server_origin,
            route: Tracked::untracked(&s.route).clone(),
            nav_index: Tracked::untracked(&s.nav).index(),
            settings_open: is_settings_open(s, false),
            draft_dir: active_draft_dir(s, false),
            session_dir: active_session_dir(s, false),
        });
        (origin, temp_swapped)
    }

    pub(super) fn matches(&self, s: &App, tracked: bool) -> bool {
        if tracked {
            let _src = &*s.source;
            let _act = active(s);
        }
        let server_ok = match self.server_origin.as_ref() {
            Some(origin) => origin.matches_active(s),
            None => *s.checkout.active_untracked() == self.server,
        };
        if !server_ok {
            return false;
        }
        let same_route =
            if tracked { *s.route == self.route } else { *Tracked::untracked(&s.route) == self.route };
        let nav_index = if tracked { s.nav.index() } else { Tracked::untracked(&s.nav).index() };
        same_route
            && nav_index == self.nav_index
            && is_settings_open(s, tracked) == self.settings_open
            && active_draft_dir(s, tracked) == self.draft_dir
            && active_session_dir(s, tracked) == self.session_dir
    }
}

pub(super) struct PendingDraft {
    pub(super) server_origin: ServerOrigin,
    pub(super) draft_id: String,
    pub(super) base: Option<String>,
}

pub(super) struct PendingWorktrees {
    pub(super) server_origin: ServerOrigin,
    pub(super) project: String,
    pub(super) directories: Vec<String>,
    pub(super) managed: Vec<String>,
}

pub(super) struct PendingExisting {
    pub(super) server_origin: ServerOrigin,
    pub(super) project: String,
    pub(super) dir: String,
}

pub(super) struct SyncState {
    pub(super) drafts: Vec<PendingDraft>,
    pub(super) worktrees: Vec<PendingWorktrees>,
    pub(super) existing: Vec<PendingExisting>,
}

pub(super) struct PendingBranchPicker {
    pub(super) ui: Box<UiOrigin>,
    pub(super) server_origin: ServerOrigin,
    pub(super) draft_id: String,
    pub(super) restore_composer: bool,
}

pub(super) struct StaleBranchPicker {
    pub(super) ui: Box<UiOrigin>,
    pub(super) restore_composer: bool,
}

pub(super) enum BrowseRequest {
    Projects,
    History {
        server_origin: ServerOrigin,
        server: ServerKey,
        project: Project,
    },
}

impl BrowseRequest {
    fn server_alive(&self) -> bool {
        match self {
            Self::Projects => true,
            Self::History { server_origin, .. } => server_origin.is_live_and_signed_in(),
        }
    }
}

pub(super) struct PendingBrowse {
    pub(super) ui: Box<UiOrigin>,
    pub(super) request: BrowseRequest,
}

pub(super) struct StaleBrowse {
    pub(super) ui: Box<UiOrigin>,
}

pub(super) struct PendingCycle {
    pub(super) ui: Box<UiOrigin>,
    pub(super) server_origin: ServerOrigin,
    pub(super) draft_id: String,
    pub(super) event: Box<KeyEvent>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct DropFlags {
    pub(super) dead_drafts: u32,
    pub(super) dead_worktrees: u32,
    pub(super) dead_existing: u32,
    pub(super) branch_picker: bool,
    pub(super) stale_branch_picker: bool,
    pub(super) browse: bool,
    pub(super) stale_browse: bool,
    pub(super) cycle: bool,
    pub(super) orphan_browse: bool,
}

impl DropFlags {
    pub(super) fn any(self) -> bool {
        self.dead_drafts != 0
            || self.dead_worktrees != 0
            || self.dead_existing != 0
            || self.branch_picker
            || self.stale_branch_picker
            || self.browse
            || self.stale_browse
            || self.cycle
            || self.orphan_browse
    }
}

pub(super) fn surface_is_clear(s: &App) -> bool {
    !Tracked::untracked(&s.popup).is_open() && s.kernel.overlays.top().is_none()
}

pub(super) fn surface_clear_for(s: &App, own_id: &'static str) -> bool {
    !Tracked::untracked(&s.popup).is_open()
        && s.kernel.overlays.top().is_none_or(|entry| entry.id == own_id)
}

pub(super) fn browser_is_open(s: &App, tracked: bool) -> bool {
    if tracked {
        !matches!(s.kernel.slots.get(&HOME_STATE).browser, Browser::Closed)
    } else {
        s.kernel
            .slots
            .try_untracked(&HOME_STATE)
            .is_some_and(|h| !matches!(h.browser, Browser::Closed))
    }
}

fn browser_matches_request(s: &App, req: &BrowseRequest, tracked: bool) -> bool {
    let matches_browser = |browser: &Browser| match (req, browser) {
        (BrowseRequest::Projects, Browser::Projects { .. }) => true,
        (
            BrowseRequest::History { server, project, .. },
            Browser::History { server: cur_srv, project: cur_proj, .. },
        ) => cur_srv == server && cur_proj.id == project.id,
        _ => false,
    };
    if tracked {
        matches_browser(&s.kernel.slots.get(&HOME_STATE).browser)
    } else {
        s.kernel
            .slots
            .try_untracked(&HOME_STATE)
            .is_some_and(|h| matches_browser(&h.browser))
    }
}

fn on_draft(s: &App, draft_id: &str, tracked: bool) -> bool {
    let route = if tracked { &*s.route } else { Tracked::untracked(&s.route) };
    matches!(route, Route::Draft(id) if id.as_str() == draft_id)
}

pub(super) fn draft_valid(s: &App, item: &PendingDraft) -> bool {
    item.server_origin.is_live_and_signed_in()
        && (on_draft(s, &item.draft_id, false)
            || Tracked::untracked(&s.tabs).iter().any(|t| t.is_draft() && t.id == item.draft_id))
}

/// Temporary popups or overlays defer replay rather than permanently invalidating queued UI items.
pub(super) fn branch_picker_valid(s: &App, item: &PendingBranchPicker, tracked: bool) -> bool {
    item.ui.matches(s, tracked)
        && item.server_origin.is_live_and_signed_in()
        && on_draft(s, &item.draft_id, tracked)
}

pub(super) fn stale_branch_picker_valid(s: &App, item: &StaleBranchPicker, tracked: bool) -> bool {
    item.ui.matches(s, tracked)
}

pub(super) fn browse_valid(s: &App, item: &PendingBrowse, tracked: bool) -> bool {
    item.ui.matches(s, tracked)
        && item.request.server_alive()
        && browser_matches_request(s, &item.request, tracked)
}

pub(super) fn stale_browse_valid(s: &App, item: &StaleBrowse, tracked: bool) -> bool {
    item.ui.matches(s, tracked) && browser_is_open(s, tracked)
}

pub(super) fn cycle_valid(s: &App, item: &PendingCycle) -> bool {
    item.ui.matches(s, false)
        && item.server_origin.is_live_and_signed_in()
        && on_draft(s, &item.draft_id, false)
}

fn run_on_server(s: &mut App, origin: &ServerOrigin, f: impl FnOnce(&mut App)) -> bool {
    if !origin.matches_server(s) {
        return false;
    }
    if *s.checkout.active_untracked() == origin.requested {
        f(s);
        true
    } else {
        with_server_no_snap(s, &origin.requested, f).is_some()
    }
}

pub(super) fn replay_sync_state(s: &mut App, m: WorkspaceToolsModule, sync: SyncState) -> bool {
    let mut changed = false;
    for draft in sync.drafts {
        if !draft_valid(s, &draft) {
            continue;
        }
        let PendingDraft { server_origin, draft_id, base } = draft;
        changed |= run_on_server(s, &server_origin, |app| {
            (m.restore_pending_draft)(app, &draft_id, base);
        });
    }
    for listed in sync.worktrees {
        let PendingWorktrees { server_origin, project, directories, managed } = listed;
        changed |= run_on_server(s, &server_origin, |app| {
            (m.worktrees_listed)(app, project, directories, managed);
        });
    }
    for existing in sync.existing {
        let PendingExisting { server_origin, project, dir } = existing;
        changed |= run_on_server(s, &server_origin, |app| {
            (m.note_existing_worktree)(app, &project, dir);
        });
    }
    changed
}

pub(super) fn replay_branch_picker(
    s: &mut App,
    m: WorkspaceToolsModule,
    item: PendingBranchPicker,
    tx: &mut Tx,
) -> bool {
    AppOverlays::on_overlay_closed(s, WORKTREE_PICKER_OVERLAY_ID);
    if !item.ui.matches(s, false)
        || !item.server_origin.matches_active(s)
        || !on_draft(s, &item.draft_id, false)
    {
        return false;
    }
    (m.open_branch_picker)(s, tx);
    true
}

pub(super) fn replay_browse(
    s: &mut App,
    m: WorkspaceToolsModule,
    item: PendingBrowse,
    tx: &mut Tx,
) -> bool {
    if !item.ui.matches(s, false) || !browser_matches_request(s, &item.request, false) {
        browse::close_unloaded_silent(s);
        return false;
    }
    match item.request {
        BrowseRequest::Projects => {
            (m.browse_open)(s, tx);
            true
        }
        BrowseRequest::History { server_origin, server, project } => {
            if !server_origin.matches_server(s) {
                browse::close_unloaded_silent(s);
                return false;
            }
            (m.browse_history)(s, &server, &project, tx);
            true
        }
    }
}

pub(super) fn replay_cycle(
    s: &mut App,
    m: WorkspaceToolsModule,
    item: PendingCycle,
    tx: &mut Tx,
) -> bool {
    if !cycle_valid(s, &item) || !item.server_origin.matches_active(s) {
        return false;
    }
    (m.draft_location_key)(s, &item.event, tx)
}

pub(super) fn consumes_pending_key(ev: &KeyEvent, tx: &Tx, buttons: &[&str]) -> bool {
    let on_btn = tx.focused().is_some_and(|k| buttons.contains(&k));
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
    match &ev.key {
        Key::Enter => !(ev.mods.alt || ev.mods.logo) && !(on_btn && plain && !ev.mods.shift),
        Key::Text(txt) => plain && !(on_btn && txt == " ") && txt.chars().any(|c| !c.is_control()),
        _ => false,
    }
}

pub(super) fn hash_str(value: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for b in value.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub(super) fn upsert_capped<T>(items: &mut Vec<T>, item: T, same: impl Fn(&T, &T) -> bool) {
    if let Some(slot) = items.iter_mut().find(|cur| same(cur, &item)) {
        *slot = item;
        return;
    }
    if items.len() >= MAX_STASHED {
        let _evicted = items.remove(0);
    }
    items.push(item);
}

pub(super) fn retain_mask<T>(items: &mut Vec<T>, dead_mask: u32) -> bool {
    if dead_mask == 0 {
        return false;
    }
    let before = items.len();
    let mut idx = 0usize;
    items.retain(|_| {
        let keep = idx >= MAX_STASHED || (dead_mask & (1u32 << idx)) == 0;
        idx += 1;
        keep
    });
    items.len() != before
}
