//! Deferred action payloads, origin/server validation, prioritized `ReplayBatch` selection,
//! and Wasm retry wake timers for the split `wasm32` `composer_guards` chunk.

#![deny(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use opencode_kit::model::AttachedSecret;
use opencode_kit::servers::ServerKey;
use rune::machine::Attempt;
use rune::{Tracked, Waker};

use super::super::{is_missing_ignoring_dock, location_matches_active_page};
use super::super::sync::Location;
use crate::go_limit::GoFailureInput;
use crate::project_switcher::WorktreePick;
use crate::servers::runtime::{same_peer_key, signed_out};
use crate::surfaces::split::ActionOrigin;
use crate::{App, Route, Source};

pub(super) const SURFACE_NAME: &str = "composer recovery";

/// Captures [`ActionOrigin`] (after `App::sync_history`) together with the exact originating
/// [`ServerKey`] (never rewritten to a peer alias) and active `Route::Draft` folder.
#[derive(Clone)]
pub(super) struct GuardOrigin {
    origin: ActionOrigin,
    exact_server: Option<ServerKey>,
    route: Route,
    session_dir: Option<(String, String)>,
    nav_index: usize,
    draft_dir: Option<String>,
}

impl GuardOrigin {
    pub(super) fn capture(
        s: &mut App,
        explicit_server: Option<ServerKey>,
        target_sid: Option<&str>,
    ) -> Self {
        s.sync_history();
        let origin = ActionOrigin::capture_for_session(s, target_sid);
        let exact_server = origin
            .server
            .as_ref()
            .map(|fallback| explicit_server.unwrap_or_else(|| fallback.clone()));
        let (route, session_dir, draft_dir) = {
            let _paused = rune::tracked::Paused::new();
            let route = (*s.route).clone();
            let session_dir = match &route {
                Route::Session { id, .. } => s
                    .session_untracked(id)
                    .map(|i| i.directory.as_str().to_owned())
                    .filter(|d| !d.is_empty())
                    .map(|d| (id.clone(), d)),
                Route::Draft(_) | Route::Home | Route::Automations => None,
            };
            let draft_dir = matches!(&route, Route::Draft(_)).then(|| s.draft_dir().to_owned());
            (route, session_dir, draft_dir)
        };
        Self { origin, exact_server, route, session_dir, nav_index: s.nav.index(), draft_dir }
    }

    #[inline]
    pub(super) fn token_alive(&self) -> bool {
        self.origin.token_alive()
    }

    pub(super) fn is_server_valid(&self, s: &App) -> bool {
        let _paused = rune::tracked::Paused::new();
        if !self.origin.token_alive()
            || !self.origin.matches_server(s)
            || !source_matches_origin(s, &self.origin)
        {
            return false;
        }
        self.exact_server
            .as_ref()
            .is_none_or(|orig| server_available(orig, crate::servers::runtime::active(s)))
    }

    /// Permanent target identity (server, live token, source, sign-out, route, navigation index,
    /// session directory, and draft folder). Excludes temporary visibility states such as Settings
    /// or permission/question docks, which only gate replay eligibility.
    pub(super) fn is_target_valid(&self, s: &App, tracked: bool) -> bool {
        let check = || {
            if !self.origin.token_alive()
                || !self.origin.matches_server(s)
                || !source_matches_origin(s, &self.origin)
                || !self
                    .exact_server
                    .as_ref()
                    .is_none_or(|orig| server_available(orig, crate::servers::runtime::active(s)))
                || !self.nav_matches_origin(s)
            {
                return false;
            }
            let cur_route = if tracked { &*s.route } else { Tracked::untracked(&s.route) };
            if cur_route != &self.route {
                return false;
            }
            if let Some((sid, orig_dir)) = &self.session_dir
                && !s.session_untracked(sid).is_some_and(|i| i.directory.as_str() == orig_dir)
            {
                return false;
            }
            draft_dir_matches(s, self.draft_dir.as_deref())
        };
        if tracked {
            check()
        } else {
            let _paused = rune::tracked::Paused::new();
            check()
        }
    }

    /// Allows Settings open/close round-trips on the same underlying route: opening Settings pushes
    /// a `Place { route, settings: Some(_) }` entry, and closing via `close_settings` / Escape
    /// pushes a new `Place { route, settings: None }` entry instead of stepping back.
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
            span.iter().any(|p| p.settings.is_some()) && span.iter().all(|p| p.route == self.route)
        })
    }

    pub(super) fn belongs_to_server(&self, key: &ServerKey) -> bool {
        self.origin.belongs_to_server(key)
            || self.exact_server.as_ref().is_some_and(|k| same_peer_key(k, key))
    }
}

pub(super) struct PendingRecover {
    pub(super) origin: Box<GuardOrigin>,
    pub(super) location: Location,
}

impl PendingRecover {
    pub(super) fn is_valid(&self, s: &App) -> bool {
        self.origin.is_server_valid(s) && location_matches_active_page(s, &self.location)
    }

    pub(super) fn belongs_to_server(&self, key: &ServerKey) -> bool {
        self.origin.belongs_to_server(key)
            || same_peer_key(&ServerKey::new(&self.location.server), key)
    }
}

pub(super) enum PendingLocationAction {
    PickerSettled { origin: Box<GuardOrigin>, attempt: Attempt, directory: Option<String> },
    WorktreePicked { origin: Box<GuardOrigin>, pick: WorktreePick },
}

impl PendingLocationAction {
    fn origin(&self) -> &GuardOrigin {
        match self {
            Self::PickerSettled { origin, .. } | Self::WorktreePicked { origin, .. } => origin,
        }
    }

    pub(super) fn is_valid(&self, s: &App) -> bool {
        let _paused = rune::tracked::Paused::new();
        self.origin().is_target_valid(s, false) && is_missing_ignoring_dock(s)
    }

    pub(super) fn belongs_to_server(&self, key: &ServerKey) -> bool {
        self.origin().belongs_to_server(key)
    }
}

pub(super) struct PendingDeepLinkDrain {
    pub(super) origin: Box<GuardOrigin>,
}

impl PendingDeepLinkDrain {
    pub(super) fn is_valid(&self, s: &App) -> bool {
        let _paused = rune::tracked::Paused::new();
        self.origin.is_server_valid(s) && s.services.deep_links.has_waiting_or_prompt()
    }

    pub(super) fn belongs_to_server(&self, key: &ServerKey) -> bool {
        self.origin.belongs_to_server(key)
    }
}

pub(super) struct PendingGoFailure {
    pub(super) origin: Box<GuardOrigin>,
    pub(super) input: Box<GoFailureInput>,
    pub(super) model_key: Option<String>,
    pub(super) always_shows_tray: bool,
}

impl PendingGoFailure {
    pub(super) fn matches_session(&self, server: &ServerKey, session_id: &str) -> bool {
        self.input.session_id == session_id && same_peer_key(&self.input.server, server)
    }

    pub(super) fn same_dedup_key(
        &self,
        server: &ServerKey,
        session_id: &str,
        assistant_id: &str,
        created_ms: i64,
    ) -> bool {
        self.matches_session(server, session_id)
            && self.input.created_ms == created_ms
            && self.input.assistant_id == assistant_id
    }

    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        if !self.origin.is_server_valid(s) {
            return false;
        }
        let route = if tracked { &*s.route } else { Tracked::untracked(&s.route) };
        let on_session = matches!(
            route,
            Route::Session { server, id } if self.matches_session(server, id)
        );
        if !on_session || s.session_untracked(&self.input.session_id).is_some_and(|i| i.parent.is_some()) {
            return false;
        }
        !matches!(Tracked::untracked(&s.source), Source::Live { .. })
            || server_available(&self.input.server, crate::servers::runtime::active(s))
    }

    pub(super) fn belongs_to_server(&self, key: &ServerKey) -> bool {
        self.origin.belongs_to_server(key) || same_peer_key(&self.input.server, key)
    }

    pub(super) fn into_stale(self) -> Option<StaleGoTray> {
        self.always_shows_tray.then_some(StaleGoTray {
            origin: self.origin,
            server: self.input.server,
            session_id: self.input.session_id,
            model_key: self.model_key,
        })
    }
}

pub(super) struct StaleGoTray {
    pub(super) origin: Box<GuardOrigin>,
    pub(super) server: ServerKey,
    pub(super) session_id: String,
    pub(super) model_key: Option<String>,
}

impl StaleGoTray {
    pub(super) fn matches_session(&self, server: &ServerKey, session_id: &str) -> bool {
        self.session_id == session_id && same_peer_key(&self.server, server)
    }

    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        if !self.origin.is_server_valid(s) {
            return false;
        }
        let route = if tracked { &*s.route } else { Tracked::untracked(&s.route) };
        matches!(route, Route::Session { server, id } if self.matches_session(server, id))
            && !s.session_untracked(&self.session_id).is_some_and(|i| i.parent.is_some())
    }

    pub(super) fn belongs_to_server(&self, key: &ServerKey) -> bool {
        self.origin.belongs_to_server(key) || same_peer_key(&self.server, key)
    }
}

pub(super) enum PendingSecret {
    Add { origin: Box<GuardOrigin>, scope: String, initial_name: String },
    Rotate { origin: Box<GuardOrigin>, scope: String, secret: AttachedSecret },
}

impl PendingSecret {
    fn origin(&self) -> &GuardOrigin {
        match self {
            Self::Add { origin, .. } | Self::Rotate { origin, .. } => origin,
        }
    }

    #[inline]
    pub(super) fn origin_token_alive(&self) -> bool {
        self.origin().token_alive()
    }

    pub(super) fn scope(&self) -> &str {
        match self {
            Self::Add { scope, .. } | Self::Rotate { scope, .. } => scope,
        }
    }

    pub(super) fn into_stale(self) -> StaleSecret {
        match self {
            Self::Add { origin, scope, .. } | Self::Rotate { origin, scope, .. } => {
                StaleSecret { origin, scope }
            }
        }
    }

    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        secret_origin_valid(self.origin(), self.scope(), s, tracked)
    }

    pub(super) fn belongs_to_server(&self, key: &ServerKey) -> bool {
        self.origin().belongs_to_server(key)
    }
}

pub(super) struct StaleSecret {
    pub(super) origin: Box<GuardOrigin>,
    pub(super) scope: String,
}

impl StaleSecret {
    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        secret_origin_valid(&self.origin, &self.scope, s, tracked)
    }

    pub(super) fn belongs_to_server(&self, key: &ServerKey) -> bool {
        self.origin.belongs_to_server(key)
    }
}

/// Single highest-priority eligible category popped per replay step so lower-priority queued
/// actions remain intact across subsequent ticks/deliveries.
pub(super) enum ReplayBatch {
    LocationRecover(PendingRecover),
    LocationAction(PendingLocationAction),
    DeepLinkDrain(PendingDeepLinkDrain),
    GoFailure(PendingGoFailure),
    Secret(PendingSecret),
}

/// True when neither `orig` nor any listed peer alias for `orig` is currently signed out.
pub(crate) fn server_key_allowed(orig: &ServerKey) -> bool {
    if signed_out(orig) {
        return false;
    }
    !crate::servers::runtime::listed()
        .iter()
        .any(|l| (l.key == *orig || same_peer_key(&l.key, orig)) && (l.signed_out || signed_out(&l.key)))
}

/// True when `orig` and `active` address the same peer and neither the exact original key nor any
/// resolved peer key is signed out.
pub(super) fn server_available(orig: &ServerKey, active: &ServerKey) -> bool {
    same_peer_key(orig, active) && server_key_allowed(orig) && server_key_allowed(active)
}

fn source_matches_origin(s: &App, origin: &ActionOrigin) -> bool {
    matches!(&*s.source, Source::Live { .. }) == origin.server.is_some()
        && origin.server.as_ref().is_none_or(|k| same_peer_key(k, crate::servers::runtime::active(s)))
}

fn draft_dir_matches(s: &App, expected: Option<&str>) -> bool {
    matches!(&*s.route, Route::Draft(_)).then(|| s.draft_dir()) == expected
}

/// Permanent composer target check (ignores temporary Settings overlays, permission/question
/// docks, narrow non-conversation panes, and held opening-session transcripts).
fn composer_target_valid(s: &App, tracked: bool) -> bool {
    let check = || !s.window.is_settings() && !is_missing_ignoring_dock(s) && s.composer_mounted();
    if tracked {
        check()
    } else {
        let _paused = rune::tracked::Paused::new();
        check()
    }
}

fn secret_origin_valid(origin: &GuardOrigin, scope: &str, s: &App, tracked: bool) -> bool {
    if !origin.is_target_valid(s, tracked) || !composer_target_valid(s, tracked) {
        return false;
    }
    let check = || {
        crate::session::meta::flags::env_secrets_for_composer(s)
            && crate::session::composer::secrets::scope_key(s) == scope
    };
    if tracked {
        check()
    } else {
        let _paused = rune::tracked::Paused::new();
        check()
    }
}

/// Eligibility gate (not permanent invalidation): returns `true` when no transient popup, picker,
/// menu, narrow drawer, Settings overlay, permission/question dock, or modal overlay blocks replay.
pub(super) fn surface_is_clear(s: &App) -> bool {
    let _paused = rune::tracked::Paused::new();
    !s.window.is_settings()
        && !s.popup.is_open()
        && !s.plugins.overlay.is_open()
        && !s.settings_open()
        && !s.dock_shown()
        && s.kernel.overlays.is_empty()
        && s.composer_ext.pickers.open().is_none()
        && !s.kernel.slots.try_untracked(&crate::add_menu::ADD_MENU).is_some_and(|m| m.open())
        && !(s.narrow() && (s.layout.narrow.tabs.is_open() || s.layout.narrow.more.is_open()))
}

/// Like [`surface_is_clear`], also requiring the conversation composer pane to be active on narrow
/// viewports and the target session's own transcript (not a held previous session) to be displayed.
pub(super) fn secret_surface_is_clear(s: &App) -> bool {
    if !surface_is_clear(s) {
        return false;
    }
    let _paused = rune::tracked::Paused::new();
    match &*s.route {
        Route::Session { id, .. } => {
            (!s.narrow() || s.narrow_view() == crate::narrow::CONVERSATION)
                && s.displayed_session(id) == Some(id.as_str())
        }
        Route::Draft(_) => true,
        Route::Home | Route::Automations => false,
    }
}

/// Like [`surface_is_clear`], permitting the deep-link confirmation overlay itself so accepted
/// deep links can drain while a subsequent queued folder prompt awaits confirmation.
pub(super) fn deep_link_surface_is_clear(s: &App) -> bool {
    let _paused = rune::tracked::Paused::new();
    !s.window.is_settings()
        && !s.popup.is_open()
        && !s.plugins.overlay.is_open()
        && !s.settings_open()
        && !s.dock_shown()
        && s.kernel
            .overlays
            .entries()
            .iter()
            .all(|e| e.id == crate::deep_links::DEEP_LINK_OVERLAY_ID)
        && s.composer_ext.pickers.open().is_none()
        && !s.kernel.slots.try_untracked(&crate::add_menu::ADD_MENU).is_some_and(|m| m.open())
        && !(s.narrow() && (s.layout.narrow.tabs.is_open() || s.layout.narrow.more.is_open()))
}

#[derive(Default)]
pub(super) struct WakeGate {
    next_gen: AtomicU64,
    armed_gen: AtomicU64,
    bits: AtomicU64,
    failed: AtomicBool,
}

impl WakeGate {
    fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
        let same = self.bits.load(Ordering::Acquire) == bits;
        if same
            && (self.armed_gen.load(Ordering::Acquire) != 0
                || (self.failed.load(Ordering::Acquire) && !now_past_due))
        {
            return None;
        }
        let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if id == 0 {
            id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
        self.bits.store(bits, Ordering::Release);
        self.failed.store(false, Ordering::Release);
        self.armed_gen.store(id, Ordering::Release);
        Some(id)
    }

    fn mark_failed(&self, id: u64) {
        if self.take_fired(id) {
            self.failed.store(true, Ordering::Release);
        }
    }

    pub(super) fn disarm(&self) {
        self.armed_gen.store(0, Ordering::Release);
        self.failed.store(false, Ordering::Release);
    }

    fn take_fired(&self, id: u64) -> bool {
        self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

pub(super) fn arm_wake_timer(gate: &Arc<WakeGate>, schedule: Waker, due: f64, now: f64) {
    let Some(window) = web_sys::window() else { return };
    let Some(id) = gate.arm(due.to_bits(), now >= due) else { return };
    let gate = Arc::clone(gate);
    let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
    let mut scheduled = false;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
            && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
            && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
        {
            scheduled = true;
            return;
        }
        drop(resolve.call0(&wasm_bindgen::JsValue::UNDEFINED));
    });
    if !scheduled {
        gate.mark_failed(id);
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        drop(wasm_bindgen_futures::JsFuture::from(promise).await);
        if gate.take_fired(id) {
            schedule();
        }
    });
}
