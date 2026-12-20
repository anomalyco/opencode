//! Origin-scoped pending request types, validation predicates, and replay routines for
//! `#[rune::split("session_overlays")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::sync::Weak;

use opencode_kit::servers::ServerKey;
use rune::{Tracked, Tx};
use session_view::ChangedFile;

use super::vtable::SessionOverlaysModule;
use crate::pill_menu::PillMenu;
use crate::servers::runtime::{same_peer_key, signed_out, with_server_no_snap};
use crate::tool_open::Target;
use crate::{App, Route, Source};

/// Server checkout identity and connection generation (`token_alive() && Weak::ptr_eq &&
/// same_peer_key`),
/// preserving the exact original requested key alongside the resolved checkout key without alias
/// rewriting and checking `!signed_out` on both keys.
#[derive(Clone)]
pub(super) struct ServerOrigin {
    requested: ServerKey,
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
        let active = s.checkout.active_untracked().clone();
        Self::capture_checked_out(s, active.clone(), active)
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
        let active = s.checkout.active_untracked();
        if !self.is_live_and_signed_in() || signed_out(active) {
            return false;
        }
        let cur_base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.as_str()),
            Source::Fixture => None,
        };
        cur_base.map(|b| b.trim_end_matches('/'))
            == self.base.as_deref().map(|b| b.trim_end_matches('/'))
            && *active == self.requested
            && *active == self.resolved
            && same_peer_key(&self.resolved, active)
            && Weak::ptr_eq(&self.token, &s.server_jobs_token())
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

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_owned())
}

fn active_draft_dir(s: &App, tracked: bool) -> Option<String> {
    let route = if tracked { &*s.route } else { Tracked::untracked(&s.route) };
    let Route::Draft(id) = route else { return None };
    let tabs = if tracked { &*s.tabs } else { Tracked::untracked(&s.tabs) };
    let dir = tabs.iter().find(|t| t.is_draft() && t.id == *id).map_or_else(
        || {
            if tracked {
                s.default_dir.as_str()
            } else {
                Tracked::untracked(&s.default_dir).as_str()
            }
        },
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
        .and_then(|info| non_empty(info.directory.as_str()))
}

pub(super) struct UiOrigin {
    server: ServerOrigin,
    route: Route,
    nav_index: usize,
    draft_dir: Option<String>,
    session_dir: Option<String>,
}

impl UiOrigin {
    pub(super) fn capture(s: &mut App) -> Box<Self> {
        // Flush any same-tick route move before capturing `nav_index` and active directories.
        s.sync_history();
        Box::new(Self {
            server: ServerOrigin::capture_active(s),
            route: Tracked::untracked(&s.route).clone(),
            nav_index: Tracked::untracked(&s.nav).index(),
            draft_dir: active_draft_dir(s, false),
            session_dir: active_session_dir(s, false),
        })
    }

    /// Allows Settings open/close round-trips on the same underlying route: opening Settings
    /// pushes a `Place { route, settings: Some(_) }` entry, and closing via `close_settings` /
    /// `Escape` pushes a new `Place { route, settings: None }` entry instead of stepping back.
    fn nav_matches_origin(&self, s: &App) -> bool {
        if s.settings_open() {
            return true;
        }
        let cur = s.nav.index();
        if cur == self.nav_index {
            return true;
        }
        let places = s.nav.places();
        let (lo, hi) = (self.nav_index.min(cur), self.nav_index.max(cur));
        places.get(lo..=hi).is_some_and(|span| {
            span.iter().any(|p| p.settings.is_some())
                && span.iter().all(|p| p.route == self.route)
        })
    }

    /// Permanent origin check only: temporary Settings visibility is deferred via
    /// [`surface_is_clear`] and skipped in [`Self::nav_matches_origin`] while still enforcing
    /// server, token, sign-out, route, draft directory, and session directory.
    pub(super) fn matches(&self, s: &App, tracked: bool) -> bool {
        let check = || {
            if tracked {
                let _src = &*s.source;
                let _act = crate::servers::runtime::active(s);
            }
            if !self.server.matches_active(s) || !self.nav_matches_origin(s) {
                return false;
            }
            let cur_route = if tracked { &*s.route } else { Tracked::untracked(&s.route) };
            cur_route == &self.route
                && active_draft_dir(s, tracked) == self.draft_dir
                && active_session_dir(s, tracked) == self.session_dir
        };
        if tracked {
            check()
        } else {
            let _paused = rune::tracked::Paused::new();
            check()
        }
    }
}

/// Snapshot of a session's directory and remote workspace id so deferred tool opens and todo
/// reveals never fire after a session moves or switches workspaces.
pub(super) struct SessionSnapshot {
    pub(super) session: String,
    directory: String,
    workspace: Option<String>,
}

impl SessionSnapshot {
    pub(super) fn capture(s: &App, session: &str) -> Option<Self> {
        let info = s.session_untracked(session)?;
        Some(Self {
            session: session.to_owned(),
            directory: info.directory.as_str().to_owned(),
            workspace: info.workspace_id().map(str::to_owned),
        })
    }

    pub(super) fn matches(&self, s: &App) -> bool {
        s.session_untracked(&self.session).is_some_and(|info| {
            info.directory.as_str() == self.directory
                && info.workspace_id() == self.workspace.as_deref()
        })
    }
}

pub(super) struct PendingTodoPanel {
    pub(super) ui: Box<UiOrigin>,
    pub(super) server_origin: ServerOrigin,
    pub(super) snapshot: SessionSnapshot,
}

impl PendingTodoPanel {
    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        self.ui.matches(s, tracked)
            && self.server_origin.is_live_and_signed_in()
            && self.snapshot.matches(s)
    }
}

pub(super) struct StaleTodoPanel {
    pub(super) ui: Box<UiOrigin>,
}

impl StaleTodoPanel {
    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        self.ui.matches(s, tracked)
    }
}

pub(super) enum ToolOpenKind {
    PressStep { step: String },
    OpenStep { step: String, target: Target },
    FileActions { anchor: String, file: ChangedFile },
}

pub(super) struct PendingToolOpen {
    pub(super) ui: Box<UiOrigin>,
    pub(super) server_origin: ServerOrigin,
    pub(super) snapshot: SessionSnapshot,
    pub(super) kind: ToolOpenKind,
}

impl PendingToolOpen {
    /// Permanent origin check only: temporary popups/overlays defer replay via
    /// [`surface_is_clear`] instead of discarding the queued request.
    pub(super) fn is_valid_origin(&self, s: &App) -> bool {
        self.ui.matches(s, false)
            && self.server_origin.is_live_and_signed_in()
            && self.snapshot.matches(s)
    }
}

pub(super) struct PendingHover {
    pub(super) ui: Box<UiOrigin>,
    pub(super) tab: String,
    pub(super) anchor: String,
}

impl PendingHover {
    pub(super) fn is_valid_origin(&self, s: &App) -> bool {
        self.ui.matches(s, false)
            && !App::narrow(s)
            && Tracked::untracked(&s.tabs)
                .iter()
                .any(|t| !t.is_draft() && t.uid_eq(&self.tab))
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct DropFlags {
    pub(super) todo_panel: bool,
    pub(super) stale_todo: bool,
    pub(super) tool_open: bool,
    pub(super) hover: bool,
}

impl DropFlags {
    pub(super) fn any(self) -> bool {
        self.todo_panel || self.stale_todo || self.tool_open || self.hover
    }
}

/// Eligibility gate for deferred replay: false while a popup menu, top-level overlay,
/// permission/question dock, or Settings screen is open.
pub(super) fn surface_is_clear(s: &App) -> bool {
    let _paused = rune::tracked::Paused::new();
    !s.popup.is_open()
        && s.kernel.overlays.top().is_none()
        && !s.dock_shown()
        && !s.settings_open()
}

pub(super) fn clone_changed_file(file: &ChangedFile) -> ChangedFile {
    match file {
        ChangedFile::Edit { path, call } => {
            ChangedFile::Edit { path: path.clone(), call: call.clone() }
        }
        ChangedFile::Turn(path) => ChangedFile::Turn(path.clone()),
    }
}

pub(super) fn replay_todo_panel(
    s: &mut App,
    m: SessionOverlaysModule,
    item: PendingTodoPanel,
    tx: &mut Tx,
) -> bool {
    if !surface_is_clear(s)
        || *s.kernel.slots.untracked(&crate::pill_menu::PILL_MENU) != PillMenu::Todos
    {
        return false;
    }
    if !item.ui.matches(s, false)
        || !item.server_origin.matches_server(s)
        || !item.snapshot.matches(s)
    {
        crate::pill_menu::close(s, PillMenu::Todos);
        return false;
    }
    (m.todos_reveal_current)(s, &item.snapshot.session, tx);
    session_view::popover::motion::toggled(&s.diag.knobs, tx, true);
    true
}

pub(super) fn replay_tool_open(
    s: &mut App,
    m: SessionOverlaysModule,
    item: PendingToolOpen,
    tx: &mut Tx,
) -> bool {
    if !surface_is_clear(s)
        || !item.ui.matches(s, false)
        || !item.server_origin.matches_server(s)
        || !item.snapshot.matches(s)
    {
        return false;
    }
    match item.kind {
        ToolOpenKind::PressStep { step } => {
            if s.active_session_id() != Some(item.snapshot.session.as_str()) {
                return false;
            }
            (m.tool_press_step)(s, &step, tx);
        }
        ToolOpenKind::OpenStep { step, target } => {
            if s.active_session_id() != Some(item.snapshot.session.as_str()) {
                return false;
            }
            if !s.tool_step_showing(&step) {
                (m.tool_open_step)(s, &step, target, tx);
            }
        }
        ToolOpenKind::FileActions { anchor, file } => {
            (m.tool_open_file_actions)(s, &item.snapshot.session, &anchor, &file, tx);
        }
    }
    true
}

pub(super) fn replay_hover(
    s: &mut App,
    m: SessionOverlaysModule,
    item: PendingHover,
    tx: &mut Tx,
) -> bool {
    if !surface_is_clear(s) || !item.is_valid_origin(s) {
        return false;
    }
    (m.tp_hover_at)(s, &item.tab, &item.anchor, true, tx);
    true
}
