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
use super::SessionMenuModule;
use crate::servers::runtime::{same_peer_key, signed_out, with_server_no_snap};
use crate::{App, Route, Source};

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
/// same_peer_key`), ensuring deferred actions—especially destructive deletes—never execute
/// across a server switch, reconnect/refit, peer removal, or sign-out.
#[derive(Clone)]
pub(super) struct ServerOrigin {
    pub(super) server: ServerKey,
    base: Option<String>,
    token: Weak<()>,
}

impl ServerOrigin {
    pub(super) fn capture_active(s: &App) -> Self {
        let base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.clone()),
            Source::Fixture => None,
        };
        Self { server: s.checkout.active_untracked().clone(), base, token: s.server_jobs_token() }
    }

    pub(super) fn capture_for(s: &mut App, server: &ServerKey) -> Option<Self> {
        let resolved = s.checkout.resolve_server(server)?;
        if signed_out(&resolved) {
            return None;
        }
        if same_peer_key(s.checkout.active_untracked(), &resolved) {
            return Some(Self::capture_active(s));
        }
        with_server_no_snap(s, &resolved, Self::capture_active)
    }

    pub(super) fn token_alive(&self) -> bool {
        self.token.upgrade().is_some()
    }

    pub(super) fn is_live_and_signed_in(&self) -> bool {
        self.token_alive() && !signed_out(&self.server)
    }

    pub(super) fn matches_active(&self, s: &App) -> bool {
        if !self.is_live_and_signed_in() {
            return false;
        }
        let cur_base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.as_str()),
            Source::Fixture => None,
        };
        cur_base.map(|b| b.trim_end_matches('/')) == self.base.as_deref().map(|b| b.trim_end_matches('/'))
            && same_peer_key(&self.server, s.checkout.active_untracked())
    }

    pub(super) fn matches_server(&self, s: &mut App) -> Option<ServerKey> {
        if !self.is_live_and_signed_in() {
            return None;
        }
        let resolved = s.checkout.resolve_server(&self.server)?;
        if signed_out(&resolved) {
            return None;
        }
        let ok = if same_peer_key(s.checkout.active_untracked(), &resolved) {
            self.matches_active(s)
        } else {
            with_server_no_snap(s, &resolved, |app| self.matches_active(app)).unwrap_or(false)
        };
        ok.then_some(resolved)
    }
}

pub(super) struct UiOrigin {
    server: ServerOrigin,
    route: Route,
    nav_index: usize,
    settings_open: bool,
}

impl UiOrigin {
    pub(super) fn capture(s: &mut App) -> Box<Self> {
        // Flush any same-tick route move before capturing `nav_index`.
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
        same_route && nav_index == self.nav_index && settings_open == self.settings_open
    }
}

pub(super) enum ModalRequest {
    Delete { server_origin: ServerOrigin, session: String },
    Rename { server_origin: ServerOrigin, target: Target },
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
    pub(super) kind: InteractiveKind,
}

pub(super) struct PendingDeleteTarget {
    pub(super) server_origin: ServerOrigin,
    pub(super) session: String,
}

pub(super) struct PendingBulkDelete {
    pub(super) ui: Box<UiOrigin>,
    pub(super) targets: Vec<PendingDeleteTarget>,
}

pub(super) enum CommandKind {
    Export { session: String },
    RegenerateTitle { session: String },
    SetTitle { session: String, words: String },
}

pub(super) struct PendingCommand {
    pub(super) fg_server: ServerOrigin,
    pub(super) server_origin: ServerOrigin,
    pub(super) kind: CommandKind,
}

#[derive(Clone, Copy, Default)]
pub(super) struct DropFlags {
    pub(super) modal: bool,
    pub(super) stale_modal: bool,
    pub(super) interactive: bool,
    pub(super) bulk_delete: bool,
}

impl DropFlags {
    pub(super) fn any(self) -> bool {
        self.modal || self.stale_modal || self.interactive || self.bulk_delete
    }
}

pub(super) fn tab_exists_on(s: &App, target: &Target) -> bool {
    Tracked::untracked(&s.tabs)
        .iter()
        .any(|t| t.id == target.id && (t.is_draft() || same_peer_key(&t.server, &target.server)))
}

fn session_exists_active(s: &App, server: &ServerKey, id: &str) -> bool {
    !id.is_empty()
        && (s.session_untracked(id).is_some()
            || s.inbox_archived().iter().any(|a| a.id == id)
            || s.kernel
                .slots
                .try_untracked(&crate::home_search::HOME_SEARCH)
                .is_some_and(|hs| hs.project_sessions.session(id).is_some())
            || s.checkout.known(server, id))
}

fn session_exists_on(s: &mut App, resolved: &ServerKey, id: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    if same_peer_key(s.checkout.active_untracked(), resolved) {
        return session_exists_active(s, resolved, id);
    }
    with_server_no_snap(s, resolved, |app| session_exists_active(app, resolved, id)).unwrap_or(false)
}

pub(super) fn interactive_valid_shallow(s: &App, item: &PendingInteractive) -> bool {
    if !item.ui.matches(s, false) || !item.server_origin.is_live_and_signed_in() {
        return false;
    }
    match &item.kind {
        InteractiveKind::OpenMenu { target, .. } | InteractiveKind::BeginRename { target } => {
            !Tracked::untracked(&s.popup).is_open()
                && s.kernel.overlays.top().is_none()
                && (target.spot != Spot::Tab || tab_exists_on(s, target))
        }
        InteractiveKind::Run { target, .. } => target.spot != Spot::Tab || tab_exists_on(s, target),
    }
}

pub(super) fn bulk_delete_valid_shallow(s: &App, bulk: &PendingBulkDelete) -> bool {
    bulk.ui.matches(s, false)
        && !Tracked::untracked(&s.popup).is_open()
        && bulk.targets.iter().any(|t| t.server_origin.is_live_and_signed_in())
}

pub(super) fn replay_modal(s: &mut App, m: SessionMenuModule, pm: PendingModal) -> bool {
    let kind = pm.request.kind();
    AppOverlays::on_overlay_closed(s, kind.meta().overlay_id);
    if !pm.ui.matches(s, false) {
        return false;
    }
    match pm.request {
        ModalRequest::Delete { server_origin, session } => {
            if let Some(resolved) = server_origin.matches_server(s)
                && session_exists_on(s, &resolved, &session)
            {
                (m.ask_delete_on)(s, &resolved, &session);
                return true;
            }
            false
        }
        ModalRequest::Rename { server_origin, mut target } => {
            if let Some(resolved) = server_origin.matches_server(s)
                && session_exists_on(s, &resolved, &target.id)
                && !s.kernel.slots.untracked(&MENUS).generating(&resolved, &target.id)
            {
                target.server = resolved;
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
    let is_draft = match &item.kind {
        InteractiveKind::OpenMenu { target, .. } | InteractiveKind::Run { target, .. } => {
            target.spot == Spot::Tab && Tracked::untracked(&s.tabs).iter().any(|t| t.id == target.id && t.is_draft())
        }
        InteractiveKind::BeginRename { .. } => false,
    };
    let resolved = item.server_origin.matches_server(s);
    if resolved.is_none() && !is_draft {
        return false;
    }
    match item.kind {
        InteractiveKind::OpenMenu { mut target, anchor, mode } => {
            if let Some(srv) = resolved {
                if !is_draft && target.spot != Spot::Tab && !session_exists_on(s, &srv, &target.id) {
                    return false;
                }
                target.server = srv;
            }
            match mode {
                MenuMode::Standard => (m.open)(s, target, anchor, tx),
                MenuMode::Dialog => (m.open_dialog)(s, target, anchor, tx),
                MenuMode::Home => (m.open_home)(s, target, anchor, tx),
            }
            true
        }
        InteractiveKind::BeginRename { mut target } => {
            let Some(srv) = resolved else { return false };
            if !session_exists_on(s, &srv, &target.id) || s.kernel.slots.untracked(&MENUS).generating(&srv, &target.id) {
                return false;
            }
            target.server = srv;
            (m.begin_rename)(s, &target);
            true
        }
        InteractiveKind::Run { mut target, id } => {
            if let Some(srv) = resolved {
                target.server = srv;
            }
            (m.run)(s, &target, &id, tx);
            true
        }
    }
}

pub(super) fn replay_bulk_delete(s: &mut App, m: SessionMenuModule, bulk: PendingBulkDelete, tx: &mut Tx) -> bool {
    if !bulk.ui.matches(s, false) || Tracked::untracked(&s.popup).is_open() {
        return false;
    }
    let mut verified = Vec::with_capacity(bulk.targets.len());
    for target in bulk.targets {
        let Some(resolved) = target.server_origin.matches_server(s) else { continue };
        if session_exists_on(s, &resolved, &target.session) {
            verified.push((resolved, target.session));
        }
    }
    if verified.is_empty() {
        return false;
    }
    (m.delete_sessions_bulk)(s, verified, tx);
    true
}

pub(super) fn replay_commands(s: &mut App, m: SessionMenuModule, commands: VecDeque<PendingCommand>) -> bool {
    let mut replayed = false;
    for cmd in commands {
        if !cmd.fg_server.matches_active(s) {
            continue;
        }
        match cmd.kind {
            CommandKind::Export { session } => {
                if let Some(resolved) = cmd.server_origin.matches_server(s)
                    && session_exists_on(s, &resolved, &session)
                {
                    (m.export_session_on)(s, &resolved, &session);
                    replayed = true;
                }
            }
            CommandKind::RegenerateTitle { session } => {
                if let Some(resolved) = cmd.server_origin.matches_server(s)
                    && session_exists_on(s, &resolved, &session)
                {
                    (m.regenerate_title)(s, &resolved, &session);
                    replayed = true;
                }
            }
            CommandKind::SetTitle { session, words } => {
                if cmd.server_origin.matches_active(s) {
                    (m.set_title)(s, &session, &words);
                    replayed = true;
                }
            }
        }
    }
    replayed
}
