//! Origin-scoped pending request types, validation predicates, and replay helpers for
//! `#[rune::split("workspace_tools")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::sync::Weak;

use opencode_kernel::AppOverlays;
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use rune::tracked::Paused;
use rune::{Key, KeyEvent, Tracked, Tx};

use super::vtable::WorkspaceToolsModule;
use crate::projects::HOME_STATE;
use crate::projects::home::Browser;
use crate::servers::runtime::{
    active, desired, listed, same_peer_key, signed_out, with_server_no_snap,
};
use crate::settings::SETTINGS_SCREEN;
use crate::view::home::browse;
use crate::{App, Route, Source};

pub(super) const WORKTREE_PICKER_OVERLAY_ID: &str = "overlay.worktree_picker";
pub(super) const BRANCH_TRIGGER: &str = "location-branch";

fn server_signed_out(key: &ServerKey) -> bool {
    if signed_out(key) {
        return true;
    }
    listed().iter().any(|entry| {
        same_peer_key(&entry.key, key) && (entry.signed_out || signed_out(&entry.key))
    })
}

/// Exact server checkout identity and connection generation (`token_alive() && Weak::ptr_eq &&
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

    pub(super) fn capture_for(s: &mut App, server: &ServerKey) -> Option<Self> {
        if server_signed_out(server) {
            return None;
        }
        let resolved = s.checkout.resolve_server(server)?;
        if server_signed_out(&resolved) || !same_peer_key(server, &resolved) || *server != resolved {
            return None;
        }
        let requested = server.clone();
        let origin = if *s.checkout.active_untracked() == resolved {
            Self::capture_checked_out(s, requested, resolved)
        } else {
            let resolved_copy = resolved.clone();
            with_server_no_snap(s, &resolved, move |app| {
                Self::capture_checked_out(app, requested, resolved_copy)
            })?
        };
        origin.token_alive().then_some(origin)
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
            && (self.base.is_none()
                || (!server_signed_out(&self.requested) && !server_signed_out(&self.resolved)))
    }

    pub(super) fn matches_active(&self, s: &App) -> bool {
        let cur = s.checkout.active_untracked();
        if !self.is_live_and_signed_in()
            || signed_out(cur)
            || (self.base.is_some() && server_signed_out(cur))
        {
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
            && Weak::ptr_eq(&self.token, &s.server_jobs_token())
    }

    pub(super) fn matches_shallow(&self, s: &App) -> bool {
        if !self.is_live_and_signed_in() {
            return false;
        }
        let Some(current) = s.checkout.resolve_server(&self.requested) else {
            return false;
        };
        if signed_out(&current)
            || (self.base.is_some() && server_signed_out(&current))
            || current != self.requested
            || current != self.resolved
            || !same_peer_key(&self.requested, &current)
        {
            return false;
        }
        *s.checkout.active_untracked() != current || self.matches_active(s)
    }

    pub(super) fn matches_server(&self, s: &mut App) -> bool {
        if !self.matches_shallow(s) {
            return false;
        }
        if *s.checkout.active_untracked() == self.requested {
            self.matches_active(s)
        } else {
            with_server_no_snap(s, &self.requested, |app| self.matches_active(app)) == Some(true)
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

pub(super) fn is_settings_open(s: &App, tracked: bool) -> bool {
    if tracked {
        s.settings_open()
    } else {
        s.kernel.slots.try_untracked(&SETTINGS_SCREEN).is_some_and(|st| st.is_open())
    }
}

/// Captures permanent UI/server origin for a deferred action. Temporary Settings visits and
/// permission/question docks are gated in [`surface_is_clear`] / [`surface_clear_for`] rather than
/// permanently invalidating queued items.
pub(super) struct UiOrigin {
    server: ServerOrigin,
    route: Route,
    nav_index: usize,
    draft_dir: Option<String>,
    session_dir: Option<String>,
}

impl UiOrigin {
    pub(super) fn capture_active(s: &mut App) -> Option<Box<Self>> {
        s.sync_history();
        let active_key = s.checkout.active_untracked().clone();
        let server = ServerOrigin::capture_for(s, &active_key)?;
        Some(Box::new(Self {
            server,
            route: Tracked::untracked(&s.route).clone(),
            nav_index: Tracked::untracked(&s.nav).index(),
            draft_dir: active_draft_dir(s, false),
            session_dir: active_session_dir(s, false),
        }))
    }

    /// Captures the window's page-level UI origin even when `browse::history` is invoked inside a
    /// temporary `runtime::with_server` checkout targeting a parked server. Returns whether `s` is
    /// currently checked out on a different server than `page_server`.
    pub(super) fn capture_for_browse(s: &mut App) -> Option<(Box<Self>, bool)> {
        s.sync_history();
        let page_server = {
            let _paused = Paused::new();
            if s.live() { desired(s) } else { s.checkout.active_untracked().clone() }
        };
        let temp_swapped = *s.checkout.active_untracked() != page_server;
        let server = ServerOrigin::capture_for(s, &page_server)?;
        let (draft_dir, session_dir) = if temp_swapped {
            with_server_no_snap(s, &page_server, |app| {
                (active_draft_dir(app, false), active_session_dir(app, false))
            })?
        } else {
            (active_draft_dir(s, false), active_session_dir(s, false))
        };
        let origin = Box::new(Self {
            server,
            route: Tracked::untracked(&s.route).clone(),
            nav_index: Tracked::untracked(&s.nav).index(),
            draft_dir,
            session_dir,
        });
        Some((origin, temp_swapped))
    }

    fn nav_matches(&self, s: &App, tracked: bool, settings_open: bool) -> bool {
        if settings_open {
            return true;
        }
        let nav = if tracked { &*s.nav } else { Tracked::untracked(&s.nav) };
        let cur = nav.index();
        if cur == self.nav_index {
            return true;
        }
        let (lo, hi) = (cur.min(self.nav_index), cur.max(self.nav_index));
        let places = nav.places();
        let Some(span) = places.get(lo..=hi) else {
            return false;
        };
        span.iter().any(|place| place.settings.is_some())
            && span.iter().all(|place| place.route == self.route)
    }

    pub(super) fn matches(&self, s: &App, tracked: bool) -> bool {
        if tracked {
            let _src = &*s.source;
            let _act = active(s);
        }
        let settings_open = is_settings_open(s, tracked);
        let server_ok = if settings_open {
            self.server.matches_shallow(s)
        } else {
            self.server.matches_active(s)
        };
        if !server_ok {
            return false;
        }
        let same_route =
            if tracked { *s.route == self.route } else { *Tracked::untracked(&s.route) == self.route };
        if !same_route || !self.nav_matches(s, tracked, settings_open) {
            return false;
        }
        if settings_open && *s.checkout.active_untracked() != self.server.requested {
            return true;
        }
        active_draft_dir(s, tracked) == self.draft_dir
            && active_session_dir(s, tracked) == self.session_dir
    }
}

/// Read-through mirror of an entry written directly into `NEW_WORKTREE.drafts` via `SlotMutHost`
/// while `workspace_tools` is unloaded (strictly for `&App` getters; never replayed on load).
pub(super) struct DraftMirror {
    pub(super) server_origin: ServerOrigin,
    pub(super) base: Option<String>,
}

/// Read-through mirror of an entry written directly into `NEW_WORKTREE.{listed,managed}` via
/// `SlotMutHost` while `workspace_tools` is unloaded (strictly for `&App` getters; never replayed).
pub(super) struct WorktreesMirror {
    pub(super) server_origin: ServerOrigin,
    pub(super) directories: Vec<String>,
    pub(super) managed: Vec<String>,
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
    fn server_matches_shallow(&self, s: &App) -> bool {
        match self {
            Self::Projects => true,
            Self::History { server_origin, .. } => server_origin.matches_shallow(s),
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

#[derive(Default)]
pub(super) struct DropFlags {
    pub(super) dead_drafts: Vec<(ServerKey, String)>,
    pub(super) dead_worktrees: Vec<(ServerKey, String)>,
    pub(super) branch_picker: bool,
    pub(super) stale_branch_picker: bool,
    pub(super) browse: bool,
    pub(super) stale_browse: bool,
    pub(super) cycle: bool,
    pub(super) orphan_browse: bool,
}

impl DropFlags {
    pub(super) fn any(&self) -> bool {
        !self.dead_drafts.is_empty()
            || !self.dead_worktrees.is_empty()
            || self.branch_picker
            || self.stale_branch_picker
            || self.browse
            || self.stale_browse
            || self.cycle
            || self.orphan_browse
    }
}

pub(super) fn ui_blocked(s: &App) -> bool {
    let _paused = Paused::new();
    s.settings_open() || s.dock_shown()
}

pub(super) fn surface_is_clear(s: &App) -> bool {
    !ui_blocked(s) && !Tracked::untracked(&s.popup).is_open() && s.kernel.overlays.top().is_none()
}

pub(super) fn surface_clear_for(s: &App, own_id: &'static str) -> bool {
    !ui_blocked(s)
        && !Tracked::untracked(&s.popup).is_open()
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

pub(super) fn draft_mirror_valid(s: &App, draft_id: &str, item: &DraftMirror) -> bool {
    item.server_origin.matches_shallow(s)
        && (on_draft(s, draft_id, false)
            || Tracked::untracked(&s.tabs).iter().any(|t| t.is_draft() && t.id == draft_id))
}

/// Temporary popups, Settings, docks, or overlays defer replay rather than permanently invalidating
/// queued UI items.
pub(super) fn branch_picker_valid(s: &App, item: &PendingBranchPicker, tracked: bool) -> bool {
    item.ui.matches(s, tracked)
        && item.server_origin.matches_shallow(s)
        && on_draft(s, &item.draft_id, tracked)
}

pub(super) fn stale_branch_picker_valid(s: &App, item: &StaleBranchPicker, tracked: bool) -> bool {
    item.ui.matches(s, tracked)
}

pub(super) fn browse_valid(s: &App, item: &PendingBrowse, tracked: bool) -> bool {
    item.ui.matches(s, tracked)
        && item.request.server_matches_shallow(s)
        && browser_matches_request(s, &item.request, tracked)
}

pub(super) fn stale_browse_valid(s: &App, item: &StaleBrowse, tracked: bool) -> bool {
    item.ui.matches(s, tracked) && browser_is_open(s, tracked)
}

pub(super) fn cycle_valid(s: &App, item: &PendingCycle) -> bool {
    item.ui.matches(s, false)
        && item.server_origin.matches_shallow(s)
        && on_draft(s, &item.draft_id, false)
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
