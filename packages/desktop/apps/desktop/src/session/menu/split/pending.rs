//! Origin-scoped pending request types, validation predicates, and replay routines for
//! `#[rune::split("session_menu")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Weak;

use opencode_feature_session_menu::{DELETE_OVERLAY_ID, RENAME_OVERLAY_ID, Spot, Target};
use opencode_i18n::t;
use opencode_kernel::AppOverlays;
use opencode_kit::servers::ServerKey;
use rune::{PopupAnchor, Tracked, Tx};

use super::super::MENUS;
use super::{ExportFormat, SessionMenuModule};
use crate::servers::runtime::{same_peer_key, signed_out, with_server_no_snap};
use crate::{App, Route, Source};

/// Maximum confirmed bulk-delete batches queued while `session_menu` downloads (fits in `u16` mask).
pub(super) const MAX_PENDING_BULK_DELETES: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuMode {
    Standard,
    Dialog,
    Home,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ModalKind {
    Delete,
    Rename,
}

pub(super) struct ModalMeta {
    pub(super) overlay_id: &'static str,
    pub(super) modal: &'static str,
    pub(super) card: &'static str,
    pub(super) region: &'static str,
    pub(super) skeleton: &'static str,
    pub(super) failed: &'static str,
    pub(super) retry: &'static str,
    pub(super) reload: &'static str,
    pub(super) close: &'static str,
    pub(super) noun: &'static str,
}

const DELETE_META: ModalMeta = ModalMeta {
    overlay_id: DELETE_OVERLAY_ID,
    modal: "delete-split",
    card: "delete-split-card",
    region: "delete-split-region",
    skeleton: "delete-split-skeleton",
    failed: "delete-split-failed",
    retry: "delete-split-retry",
    reload: "delete-split-reload",
    close: "delete-split-close",
    noun: "delete dialog",
};

const RENAME_META: ModalMeta = ModalMeta {
    overlay_id: RENAME_OVERLAY_ID,
    modal: "rename-split",
    card: "rename-split-card",
    region: "rename-split-region",
    skeleton: "rename-split-skeleton",
    failed: "rename-split-failed",
    retry: "rename-split-retry",
    reload: "rename-split-reload",
    close: "rename-split-close",
    noun: "rename dialog",
};

impl ModalKind {
    pub(super) fn meta(self) -> &'static ModalMeta {
        match self {
            Self::Delete => &DELETE_META,
            Self::Rename => &RENAME_META,
        }
    }

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Delete => t!("session.delete.title"),
            Self::Rename => t!("command.session.rename"),
        }
    }
}

/// Route-independent server checkout identity and connection generation (`token_alive() &&
/// same_peer_key`), preserving the exact original requested key alongside the resolved checkout key
/// so deferred actions—especially destructive deletes—never rewrite keys to aliases or execute
/// across a server switch, reconnect/refit, peer removal, rekey, or sign-out.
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
        let active = s.checkout.active_untracked().clone();
        Self::capture_checked_out(s, active.clone(), active)
    }

    pub(super) fn capture_for(s: &mut App, server: &ServerKey) -> Option<Self> {
        // Check sign-out on the original requested key before resolving aliases.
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
        with_server_no_snap(s, &resolved, move |app| Self::capture_checked_out(app, requested, resolved_copy))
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
        cur_base.map(|b| b.trim_end_matches('/')) == self.base.as_deref().map(|b| b.trim_end_matches('/'))
            && *active == self.requested
            && *active == self.resolved
            && same_peer_key(&self.resolved, active)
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
    s.session_untracked(id).and_then(|info| non_empty(info.directory.as_str()))
}

pub(super) struct UiOrigin {
    server: ServerOrigin,
    route: Route,
    nav_index: usize,
    settings_open: bool,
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
            settings_open: s
                .kernel
                .slots
                .try_untracked(&crate::settings::SETTINGS_SCREEN)
                .is_some_and(|st| st.is_open()),
            draft_dir: active_draft_dir(s, false),
            session_dir: active_session_dir(s, false),
        })
    }

    pub(super) fn matches(&self, s: &App, tracked: bool) -> bool {
        if tracked {
            let _src = &*s.source;
            let _act = crate::servers::runtime::active(s);
        }
        if !self.server.matches_active(s) {
            return false;
        }
        let same_route = if tracked { *s.route == self.route } else { *Tracked::untracked(&s.route) == self.route };
        let nav_index = if tracked { s.nav.index() } else { Tracked::untracked(&s.nav).index() };
        let settings_open = if tracked {
            s.settings_open()
        } else {
            s.kernel
                .slots
                .try_untracked(&crate::settings::SETTINGS_SCREEN)
                .is_some_and(|st| st.is_open())
        };
        same_route
            && nav_index == self.nav_index
            && settings_open == self.settings_open
            && active_draft_dir(s, tracked) == self.draft_dir
            && active_session_dir(s, tracked) == self.session_dir
    }
}

/// Snapshot of a targeted session or tab (exact server key, directory, and record source) so
/// replay rejects cross-server cache hits, stale checkout snapshots, or moved/removed targets.
#[derive(Clone)]
pub(super) enum TargetOrigin {
    Session {
        server: ServerKey,
        session: String,
        directory: Option<String>,
        from_session_record: bool,
    },
    SessionTab {
        server: ServerKey,
        session: String,
        directory: Option<String>,
        from_session_record: bool,
        tab_directory: String,
    },
    DraftTab {
        server: ServerKey,
        id: String,
        directory: String,
    },
    UnloadedSessionTab {
        server: ServerKey,
        id: String,
        tab_directory: String,
    },
}

fn lookup_session_record(s: &App, server: &ServerKey, id: &str) -> Option<(Option<String>, bool)> {
    if *s.checkout.active_untracked() != *server {
        return None;
    }
    if let Some(info) = s.session_untracked(id) {
        return Some((non_empty(info.directory.as_str()), true));
    }
    let _paused = rune::tracked::Paused::new();
    if let Some(info) = s
        .sidebar_inbox
        .archives
        .get(server)
        .and_then(|a| a.list.iter().find(|item| item.id.as_str() == id))
    {
        return Some((non_empty(info.directory.as_str()), true));
    }
    if let Some(info) = s
        .kernel
        .slots
        .try_untracked(&crate::home_search::HOME_SEARCH)
        .and_then(|hs| hs.project_sessions.affects(server).then(|| hs.project_sessions.session(id)).flatten())
    {
        return Some((non_empty(info.directory.as_str()), true));
    }
    if s.checkout.known(server, id) {
        let dir = s.checkout.project(server, id).and_then(|p| non_empty(&p.directory));
        return Some((dir, false));
    }
    None
}

fn lookup_session_on(s: &mut App, server: &ServerKey, id: &str) -> Option<(Option<String>, bool)> {
    if *s.checkout.active_untracked() == *server {
        lookup_session_record(s, server, id)
    } else {
        with_server_no_snap(s, server, |app| lookup_session_record(app, server, id)).flatten()
    }
}

fn session_record_matches(
    s: &mut App,
    server: &ServerKey,
    session: &str,
    expected_dir: Option<&str>,
    expected_is_record: bool,
) -> bool {
    let Some((cur_dir, cur_is_record)) = lookup_session_on(s, server, session) else {
        return false;
    };
    if expected_is_record && !cur_is_record {
        return false;
    }
    cur_dir.as_deref() == expected_dir
}

fn session_tab_matches(s: &App, server: &ServerKey, id: &str, expected_dir: &str) -> bool {
    Tracked::untracked(&s.tabs)
        .iter()
        .any(|t| !t.is_draft() && t.server == *server && t.id == id && t.directory == expected_dir)
}

fn draft_tab_matches(s: &App, server: &ServerKey, id: &str, expected_dir: &str) -> bool {
    !signed_out(server)
        && Tracked::untracked(&s.tabs)
            .iter()
            .any(|t| t.is_draft() && t.server == *server && t.id == id && t.directory == expected_dir)
}

impl TargetOrigin {
    pub(super) fn capture_session(s: &mut App, server: &ServerKey, id: &str) -> Option<Self> {
        if id.is_empty() {
            return None;
        }
        let (directory, from_session_record) = lookup_session_on(s, server, id)?;
        Some(Self::Session {
            server: server.clone(),
            session: id.to_owned(),
            directory,
            from_session_record,
        })
    }

    pub(super) fn capture_menu_target(s: &mut App, target: &Target) -> Option<Self> {
        if target.spot != Spot::Tab {
            return Self::capture_session(s, &target.server, &target.id);
        }
        let (is_draft, tab_server, tab_directory) = Tracked::untracked(&s.tabs)
            .iter()
            .find(|t| t.id == target.id && (t.is_draft() || t.server == target.server))
            .map(|t| (t.is_draft(), t.server.clone(), t.directory.clone()))?;
        if is_draft {
            return Some(Self::DraftTab { server: tab_server, id: target.id.clone(), directory: tab_directory });
        }
        if let Some((directory, from_session_record)) =
            (!target.id.is_empty()).then(|| lookup_session_on(s, &target.server, &target.id)).flatten()
        {
            return Some(Self::SessionTab {
                server: target.server.clone(),
                session: target.id.clone(),
                directory,
                from_session_record,
                tab_directory,
            });
        }
        Some(Self::UnloadedSessionTab {
            server: target.server.clone(),
            id: target.id.clone(),
            tab_directory,
        })
    }

    pub(super) fn is_draft(&self) -> bool {
        matches!(self, Self::DraftTab { .. })
    }

    pub(super) fn matches_tab_shallow(&self, s: &App) -> bool {
        match self {
            Self::Session { .. } => true,
            Self::SessionTab { server, session, tab_directory, .. } => {
                session_tab_matches(s, server, session, tab_directory)
            }
            Self::DraftTab { server, id, directory } => draft_tab_matches(s, server, id, directory),
            Self::UnloadedSessionTab { server, id, tab_directory } => {
                session_tab_matches(s, server, id, tab_directory)
            }
        }
    }

    pub(super) fn matches_on(&self, s: &mut App) -> bool {
        match self {
            Self::Session { server, session, directory, from_session_record } => {
                session_record_matches(s, server, session, directory.as_deref(), *from_session_record)
            }
            Self::SessionTab { server, session, directory, from_session_record, tab_directory } => {
                session_tab_matches(s, server, session, tab_directory)
                    && session_record_matches(s, server, session, directory.as_deref(), *from_session_record)
            }
            Self::DraftTab { server, id, directory } => draft_tab_matches(s, server, id, directory),
            Self::UnloadedSessionTab { server, id, tab_directory } => {
                session_tab_matches(s, server, id, tab_directory)
            }
        }
    }
}

pub(super) enum ModalRequest {
    Delete { server_origin: ServerOrigin, target_origin: TargetOrigin, session: String },
    Rename { server_origin: ServerOrigin, target_origin: TargetOrigin, target: Target },
}

impl ModalRequest {
    pub(super) fn kind(&self) -> ModalKind {
        match self {
            Self::Delete { .. } => ModalKind::Delete,
            Self::Rename { .. } => ModalKind::Rename,
        }
    }

    pub(super) fn server_alive(&self) -> bool {
        match self {
            Self::Delete { server_origin, .. } | Self::Rename { server_origin, .. } => {
                server_origin.is_live_and_signed_in()
            }
        }
    }
}

pub(super) struct PendingModal {
    pub(super) ui: Box<UiOrigin>,
    pub(super) request: ModalRequest,
}

pub(super) struct StaleModal {
    pub(super) ui: Box<UiOrigin>,
    pub(super) kind: ModalKind,
}

pub(super) enum InteractiveKind {
    OpenMenu { target: Target, anchor: PopupAnchor, mode: MenuMode },
    BeginRename { target: Target },
    Run { target: Target, id: String },
}

pub(super) struct PendingInteractive {
    pub(super) ui: Box<UiOrigin>,
    pub(super) server_origin: ServerOrigin,
    pub(super) target_origin: TargetOrigin,
    pub(super) kind: InteractiveKind,
}

pub(super) struct PendingDeleteTarget {
    pub(super) server_origin: ServerOrigin,
    pub(super) target_origin: TargetOrigin,
    pub(super) session: String,
}

pub(super) struct PendingBulkDelete {
    pub(super) ui: Box<UiOrigin>,
    pub(super) targets: Vec<PendingDeleteTarget>,
}

pub(super) enum CommandKind {
    Export { session: String, format: ExportFormat },
    RegenerateTitle { session: String },
    SetTitle { session: String, words: String },
}

pub(super) struct PendingCommand {
    pub(super) ui: Box<UiOrigin>,
    pub(super) server_origin: ServerOrigin,
    pub(super) target_origin: TargetOrigin,
    pub(super) kind: CommandKind,
}

#[derive(Clone, Copy, Default)]
pub(super) struct DropFlags {
    pub(super) modal: bool,
    pub(super) stale_modal: bool,
    pub(super) interactive: bool,
    pub(super) dead_bulk: u16,
    pub(super) dead_cmds: u32,
}

impl DropFlags {
    pub(super) fn any(self) -> bool {
        self.modal || self.stale_modal || self.interactive || self.dead_bulk != 0 || self.dead_cmds != 0
    }
}

pub(super) fn modal_owns_top(s: &App, kind: ModalKind, tracked: bool) -> bool {
    let popup_open = if tracked { s.popup.is_open() } else { Tracked::untracked(&s.popup).is_open() };
    !popup_open && s.kernel.overlays.top().is_some_and(|e| e.id == kind.meta().overlay_id)
}

pub(super) fn modal_valid_shallow(s: &App, modal: &PendingModal, tracked: bool) -> bool {
    modal.ui.matches(s, tracked)
        && modal.request.server_alive()
        && modal_owns_top(s, modal.request.kind(), tracked)
}

pub(super) fn stale_modal_valid(s: &App, modal: &StaleModal, tracked: bool) -> bool {
    modal.ui.matches(s, tracked) && modal_owns_top(s, modal.kind, tracked)
}

fn tab_exists_exact(s: &App, target: &Target) -> bool {
    Tracked::untracked(&s.tabs)
        .iter()
        .any(|t| t.id == target.id && (t.is_draft() || t.server == target.server))
}

pub(super) fn interactive_valid_shallow(s: &App, item: &PendingInteractive) -> bool {
    if !item.ui.matches(s, false)
        || !item.server_origin.is_live_and_signed_in()
        || !item.target_origin.matches_tab_shallow(s)
        || Tracked::untracked(&s.popup).is_open()
        || s.kernel.overlays.top().is_some()
    {
        return false;
    }
    match &item.kind {
        InteractiveKind::OpenMenu { target, .. }
        | InteractiveKind::Run { target, .. } => target.spot != Spot::Tab || tab_exists_exact(s, target),
        InteractiveKind::BeginRename { target } => {
            target.spot != Spot::Tab
                || tab_exists_exact(s, target)
                || (!Tracked::untracked(&s.layout).narrow.is_narrow()
                    && Tracked::untracked(&s.settings).new_navigation.recent_list())
        }
    }
}

pub(super) fn surface_is_clear(s: &App) -> bool {
    !Tracked::untracked(&s.popup).is_open() && s.kernel.overlays.top().is_none()
}

/// True while a confirmed bulk-delete batch's originating UI/server context still holds.
/// An open popup or second overlay defers replay instead of invalidating the batch.
pub(super) fn bulk_delete_valid_shallow(s: &App, bulk: &PendingBulkDelete) -> bool {
    bulk.ui.matches(s, false)
        && bulk.targets.iter().any(|t| t.server_origin.is_live_and_signed_in())
}

/// True while a queued command's originating UI/server context still holds.
/// An open popup or overlay defers replay instead of invalidating the command.
pub(super) fn command_valid_shallow(s: &App, cmd: &PendingCommand) -> bool {
    cmd.ui.matches(s, false) && cmd.server_origin.is_live_and_signed_in()
}

pub(super) fn replay_modal(s: &mut App, m: SessionMenuModule, pm: PendingModal) -> bool {
    let kind = pm.request.kind();
    let owns_top = modal_owns_top(s, kind, false);
    AppOverlays::on_overlay_closed(s, kind.meta().overlay_id);
    if !owns_top || !pm.ui.matches(s, false) {
        return false;
    }
    match pm.request {
        ModalRequest::Delete { server_origin, target_origin, session } => {
            if server_origin.matches_server(s) && target_origin.matches_on(s) {
                (m.ask_delete_on)(s, &server_origin.requested, &session);
                return true;
            }
            false
        }
        ModalRequest::Rename { server_origin, target_origin, target } => {
            if target.server == server_origin.requested
                && server_origin.matches_server(s)
                && target_origin.matches_on(s)
                && !s.kernel.slots.untracked(&MENUS).generating(&target.server, &target.id)
            {
                (m.open_rename_dialog)(s, &target);
                return true;
            }
            false
        }
    }
}

pub(super) fn replay_interactive(s: &mut App, m: SessionMenuModule, item: PendingInteractive, tx: &mut Tx) -> bool {
    if !interactive_valid_shallow(s, &item) {
        return false;
    }
    let is_draft = item.target_origin.is_draft();
    let target_server_ok = |target: &Target| is_draft || target.server == item.server_origin.requested;
    match item.kind {
        InteractiveKind::OpenMenu { target, anchor, mode } => {
            if !target_server_ok(&target) || !item.server_origin.matches_server(s) || !item.target_origin.matches_on(s) {
                return false;
            }
            match mode {
                MenuMode::Standard => (m.open)(s, target, anchor, tx),
                MenuMode::Dialog => (m.open_dialog)(s, target, anchor, tx),
                MenuMode::Home => (m.open_home)(s, target, anchor, tx),
            }
            true
        }
        InteractiveKind::BeginRename { target } => {
            if target.server != item.server_origin.requested
                || !item.server_origin.matches_server(s)
                || !item.target_origin.matches_on(s)
                || s.kernel.slots.untracked(&MENUS).generating(&target.server, &target.id)
            {
                return false;
            }
            (m.begin_rename)(s, &target);
            true
        }
        InteractiveKind::Run { target, id } => {
            if !target_server_ok(&target) || !item.server_origin.matches_server(s) || !item.target_origin.matches_on(s) {
                return false;
            }
            (m.run)(s, &target, &id, tx);
            true
        }
    }
}

pub(super) fn collect_valid_bulk_targets(
    s: &mut App,
    batches: VecDeque<PendingBulkDelete>,
) -> Vec<(ServerKey, String)> {
    // Validate every queued batch against pre-replay state before removing any tabs so an earlier
    // batch's route move does not discard a concurrently confirmed batch, preserving FIFO order.
    let mut verified: Vec<(ServerKey, String)> = Vec::new();
    for bulk in batches {
        if !bulk_delete_valid_shallow(s, &bulk) {
            continue;
        }
        for target in bulk.targets {
            if !target.server_origin.matches_server(s) || !target.target_origin.matches_on(s) {
                continue;
            }
            let entry = (target.server_origin.requested, target.session);
            if !verified.contains(&entry) {
                verified.push(entry);
            }
        }
    }
    verified
}

pub(super) fn replay_bulk_deletes(
    s: &mut App,
    m: SessionMenuModule,
    batches: VecDeque<PendingBulkDelete>,
    tx: &mut Tx,
) -> bool {
    if !surface_is_clear(s) {
        return false;
    }
    let verified = collect_valid_bulk_targets(s, batches);
    if verified.is_empty() {
        return false;
    }
    (m.delete_sessions_bulk)(s, verified, tx);
    true
}

pub(super) fn replay_commands(s: &mut App, m: SessionMenuModule, commands: VecDeque<PendingCommand>) -> bool {
    if !surface_is_clear(s) {
        return false;
    }
    let mut replayed = false;
    for cmd in commands {
        if !command_valid_shallow(s, &cmd) {
            continue;
        }
        match cmd.kind {
            CommandKind::Export { session, format } => {
                if cmd.server_origin.matches_server(s) && cmd.target_origin.matches_on(s) {
                    (m.export_session)(s, &cmd.server_origin.requested, &session, format);
                    replayed = true;
                }
            }
            CommandKind::RegenerateTitle { session } => {
                if cmd.server_origin.matches_server(s) && cmd.target_origin.matches_on(s) {
                    (m.regenerate_title)(s, &cmd.server_origin.requested, &session);
                    replayed = true;
                }
            }
            CommandKind::SetTitle { session, words } => {
                if cmd.server_origin.matches_active(s) && cmd.target_origin.matches_on(s) {
                    (m.set_title)(s, &session, &words);
                    replayed = true;
                }
            }
        }
    }
    replayed
}
