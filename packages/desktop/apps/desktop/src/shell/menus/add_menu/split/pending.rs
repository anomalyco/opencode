//! Origin-scoped pending request types, surface-eligibility guards, and validation predicates for
//! `#[rune::split("add_menu")]` (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::sync::Weak;

use opencode_kit::client::Prompt;
use opencode_kit::servers::ServerKey;
use rune::tracked::Paused;
use rune::Tracked;

use super::super::ADD_MENU;
use crate::restore::RESTORE;
use crate::servers::runtime::{listed, same_peer_key, signed_out};
use crate::settings::SETTINGS_SCREEN;
use crate::submit::ComposerStamp;
use crate::{App, Route, Source};

fn server_signed_out(key: &ServerKey) -> bool {
    signed_out(key)
        || listed().iter().any(|entry| {
            same_peer_key(&entry.key, key) && (entry.signed_out || signed_out(&entry.key))
        })
}

/// Exact server checkout identity and connection generation (`token.upgrade().is_some()`,
/// `Weak::ptr_eq`, and `!signed_out`) without rewriting keys to peer aliases.
pub(super) struct ServerOrigin {
    requested: ServerKey,
    resolved: ServerKey,
    base: Option<String>,
    token: Weak<()>,
}

impl ServerOrigin {
    fn capture_active(s: &App) -> Option<Self> {
        let requested = s.checkout.active_untracked().clone();
        let base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.clone()),
            Source::Fixture => None,
        };
        if signed_out(&requested) || (base.is_some() && server_signed_out(&requested)) {
            return None;
        }
        let resolved = s.checkout.resolve_server(&requested)?;
        if signed_out(&resolved)
            || (base.is_some() && server_signed_out(&resolved))
            || !same_peer_key(&requested, &resolved)
            || requested != resolved
        {
            return None;
        }
        let token = s.server_jobs_token();
        token.upgrade()?;
        Some(Self { requested, resolved, base, token })
    }

    fn is_live_and_signed_in(&self) -> bool {
        self.token.upgrade().is_some()
            && !signed_out(&self.requested)
            && !signed_out(&self.resolved)
            && self.requested == self.resolved
            && same_peer_key(&self.requested, &self.resolved)
            && (self.base.is_none()
                || (!server_signed_out(&self.requested) && !server_signed_out(&self.resolved)))
    }

    fn matches_active(&self, s: &App) -> bool {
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

    fn matches_shallow(&self, s: &App) -> bool {
        if !self.is_live_and_signed_in() {
            return false;
        }
        let Some(current) = s.checkout.resolve_server(&self.requested) else { return false };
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
}

fn active_draft_dir(s: &App) -> Option<String> {
    let Route::Draft(id) = Tracked::untracked(&s.route) else { return None };
    let tabs = Tracked::untracked(&s.tabs);
    let dir = tabs.iter().find(|t| t.is_draft() && t.id == *id).map_or_else(
        || Tracked::untracked(&s.default_dir).as_str(),
        |t| t.directory.as_str(),
    );
    Some(dir.to_owned())
}

fn active_session_dir(s: &App) -> Option<String> {
    let Route::Session { server, id } = Tracked::untracked(&s.route) else { return None };
    if *server != *s.checkout.active_untracked() {
        return None;
    }
    s.session_untracked(id)
        .map(|info| info.directory.as_str())
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
}

fn is_settings_open(s: &App) -> bool {
    let _paused = Paused::new();
    s.kernel.slots.try_untracked(&SETTINGS_SCREEN).is_some_and(|st| st.is_open())
}

fn is_dock_shown(s: &App) -> bool {
    let _paused = Paused::new();
    s.dock_shown()
}

fn current_pending_gen(s: &App) -> u64 {
    s.kernel.slots.try_untracked(&ADD_MENU).map_or(0, |am| am.pending_gen)
}

fn route_stamp(s: &App) -> (u64, u64) {
    (Tracked::id(&s.route), Tracked::version(&s.route))
}

fn current_parked_drafts_ver(s: &App) -> Option<u64> {
    s.kernel.slots.try_untracked(&RESTORE).map(|r| r.parked_drafts_version())
}

fn current_shown_draft(s: &App) -> Option<String> {
    s.kernel.slots.try_untracked(&RESTORE).and_then(|r| r.shown.clone())
}

fn shown_draft_matches(s: &App, expected: Option<&str>) -> bool {
    let Some(exp) = expected else { return true };
    s.kernel.slots.try_untracked(&RESTORE).is_some_and(|r| r.shown.as_deref() == Some(exp))
}

/// True when no Settings screen, dock, popup, overlay, picker, or narrow drawer covers the composer.
pub(super) fn surface_is_clear(s: &App) -> bool {
    let _paused = Paused::new();
    !is_settings_open(s)
        && !s.dock_shown()
        && !s.popup.is_open()
        && !s.plugins.overlay.is_open()
        && s.kernel.overlays.top().is_none()
        && s.composer_ext.pickers.open().is_none()
        && !(s.narrow() && (s.layout.narrow.tabs.is_open() || s.layout.narrow.more.is_open()))
}

/// True when a missing-location recovery card currently replaces the composer.
pub(super) fn composer_replaced(s: &App) -> bool {
    let _paused = Paused::new();
    crate::location_missing::replaces_composer(s)
}

/// True when the composer is mounted, available for submission, and not replaced or opening.
pub(super) fn composer_ready(s: &App) -> bool {
    let _paused = Paused::new();
    !s.window.is_settings()
        && s.has_composer()
        && !crate::location_missing::replaces_composer(s)
        && s.composer_mounted()
        && Tracked::untracked(&s.opening).is_none()
        && match &*s.route {
            Route::Session { id, .. } => {
                (!s.narrow() || s.narrow_view() == crate::narrow::CONVERSATION)
                    && s.displayed_session(id) == Some(id.as_str())
            }
            Route::Draft(_) => true,
            Route::Home | Route::Automations => false,
        }
}

/// Permanent UI/server origin for a deferred add-menu request. Temporary Settings visits and
/// permission/question docks defer replay via [`surface_is_clear`] instead of invalidating it.
pub(super) struct UiOrigin {
    server: ServerOrigin,
    route: Route,
    route_stamp: (u64, u64),
    nav_index: usize,
    draft_dir: Option<String>,
    session_dir: Option<String>,
    pending_gen: u64,
    parked_drafts_ver: Option<u64>,
    shown_draft: Option<String>,
    had_session: bool,
}

impl UiOrigin {
    pub(super) fn capture(s: &mut App) -> Option<Self> {
        s.sync_history();
        let server = ServerOrigin::capture_active(s)?;
        let route = Tracked::untracked(&s.route).clone();
        let had_session =
            matches!(&route, Route::Session { id, .. } if s.session_untracked(id).is_some());
        Some(Self {
            server,
            route,
            route_stamp: route_stamp(s),
            nav_index: Tracked::untracked(&s.nav).index(),
            draft_dir: active_draft_dir(s),
            session_dir: active_session_dir(s),
            pending_gen: current_pending_gen(s),
            parked_drafts_ver: current_parked_drafts_ver(s),
            shown_draft: current_shown_draft(s),
            had_session,
        })
    }

    fn on_origin_server(&self, s: &App) -> bool {
        *s.checkout.active_untracked() == self.server.requested
    }

    fn nav_matches_origin(&self, s: &App, settings_open: bool) -> bool {
        if settings_open {
            return true;
        }
        let nav = Tracked::untracked(&s.nav);
        let cur = nav.index();
        if cur == self.nav_index {
            return true;
        }
        let (lo, hi) = (cur.min(self.nav_index), cur.max(self.nav_index));
        let places = nav.places();
        let Some(span) = places.get(lo..=hi) else { return false };
        span.iter().any(|place| place.settings.is_some())
            && span.iter().all(|place| place.route == self.route)
    }

    pub(super) fn matches(&self, s: &App) -> bool {
        // `route_stamp` rejects `Home -> return` and same-route round-trips even when `History`
        // preserves `nav_index`; `parked_drafts_ver` / `shown_draft` catch normal-mode draft swaps
        // where `restore::swap_composer_mode_draft` skips `AddMenu::swap_draft`.
        if current_pending_gen(s) != self.pending_gen
            || route_stamp(s) != self.route_stamp
            || current_parked_drafts_ver(s) != self.parked_drafts_ver
            || !shown_draft_matches(s, self.shown_draft.as_deref())
        {
            return false;
        }
        let settings_open = is_settings_open(s);
        let server_ok = if settings_open {
            self.server.matches_shallow(s)
        } else {
            self.server.matches_active(s)
        };
        if !server_ok
            || *Tracked::untracked(&s.route) != self.route
            || !self.nav_matches_origin(s, settings_open)
        {
            return false;
        }
        if settings_open && *s.checkout.active_untracked() != self.server.requested {
            return true;
        }
        if self.had_session
            && !matches!(&self.route, Route::Session { id, .. } if s.session_untracked(id).is_some())
        {
            return false;
        }
        active_draft_dir(s) == self.draft_dir && active_session_dir(s) == self.session_dir
    }
}

pub(super) struct PendingOpen {
    pub(super) ui: UiOrigin,
    pub(super) keyboard: bool,
    pub(super) focus_menu: bool,
}

impl PendingOpen {
    pub(super) fn is_valid(&self, s: &App) -> bool {
        if !self.ui.matches(s)
            || s.kernel.slots.try_untracked(&ADD_MENU).is_none_or(|am| am.shell() || am.open())
            || (self.ui.on_origin_server(s) && composer_replaced(s))
        {
            return false;
        }
        is_settings_open(s) || is_dock_shown(s) || composer_ready(s)
    }
}

pub(super) enum SubmitKind {
    Command(Box<Prompt>),
    Shell,
}

pub(super) struct PendingSubmit {
    pub(super) ui: UiOrigin,
    pub(super) text: String,
    pub(super) stamp: ComposerStamp,
    pub(super) alternate: bool,
    pub(super) kind: SubmitKind,
}

impl PendingSubmit {
    pub(super) fn is_valid(&self, s: &App) -> bool {
        if !self.ui.matches(s) {
            return false;
        }
        let expected_shell = matches!(self.kind, SubmitKind::Shell);
        if s.kernel.slots.try_untracked(&ADD_MENU).is_none_or(|am| am.shell() != expected_shell)
            || (self.ui.on_origin_server(s) && composer_replaced(s))
        {
            return false;
        }
        if !is_settings_open(s) && !is_dock_shown(s) && !composer_ready(s) {
            return false;
        }
        let _paused = Paused::new();
        s.composer.text == self.text && ComposerStamp::of(s) == self.stamp
    }
}
