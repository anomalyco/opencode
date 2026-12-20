//! Server-checkout and UI-origin validation plus popup/overlay surface gating for the split
//! `wasm32` `switcher` chunk (`all(target_arch = "wasm32", rune_wasm_split)`).

#![deny(unsafe_code)]

use std::sync::Weak;

use opencode_kit::servers::ServerKey;
use rune::Tracked;

use crate::servers::runtime;
use crate::surfaces::split::ActionOrigin;
use crate::{App, Route, Source};

fn server_signed_out(key: &ServerKey) -> bool {
    if runtime::signed_out(key) {
        return true;
    }
    runtime::listed().iter().any(|entry| {
        runtime::same_peer_key(&entry.key, key) && (entry.signed_out || runtime::signed_out(&entry.key))
    })
}

fn server_listed(key: &ServerKey) -> bool {
    runtime::listed().iter().any(|entry| runtime::same_peer_key(&entry.key, key))
        || (key.is_sidecar() && runtime::own_server().is_some())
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

/// Eligibility gate for deferred interactive project actions; temporary popups or overlays defer
/// replay instead of invalidating queued items.
pub(super) fn surface_is_clear(s: &App, allow_settings: bool) -> bool {
    !Tracked::untracked(&s.popup).is_open()
        && s.kernel.slots.try_untracked(&crate::session_menu::MENUS).is_none_or(|m| m.on.is_none())
        && s.kernel.slots.try_untracked(&crate::pill_menu::PILL_MENU).is_none_or(|m| *m == crate::pill_menu::PillMenu::Closed)
        && s.kernel.overlays.entries().iter().all(|e| allow_settings && e.id == crate::settings::OVERLAY_ID)
}

/// Exact server checkout identity and connection generation (`token_alive() && same_peer_key`)
/// without rewriting the requested `ServerKey` to an alias.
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
        if server_signed_out(server) {
            return None;
        }
        let resolved = s.checkout.resolve_server(server)?;
        if server_signed_out(&resolved) || !runtime::same_peer_key(server, &resolved) || *server != resolved {
            return None;
        }
        let requested = server.clone();
        if *s.checkout.active_untracked() == resolved {
            return Some(Self::capture_checked_out(s, requested, resolved));
        }
        let resolved_copy = resolved.clone();
        runtime::with_server_no_snap(s, &resolved, move |app| Self::capture_checked_out(app, requested, resolved_copy))
    }

    fn token_alive(&self) -> bool {
        self.token.upgrade().is_some()
    }

    pub(super) fn is_live_and_signed_in(&self) -> bool {
        self.token_alive()
            && self.requested == self.resolved
            && runtime::same_peer_key(&self.requested, &self.resolved)
            && (self.base.is_none() || (!server_signed_out(&self.requested) && !server_signed_out(&self.resolved)))
    }

    pub(super) fn matches_active(&self, s: &App) -> bool {
        let active = s.checkout.active_untracked();
        if !self.is_live_and_signed_in() || (self.base.is_some() && server_signed_out(active)) {
            return false;
        }
        let cur_base = match Tracked::untracked(&s.source) {
            Source::Live { server, .. } => Some(server.base.as_str()),
            Source::Fixture => None,
        };
        cur_base.map(|b| b.trim_end_matches('/')) == self.base.as_deref().map(|b| b.trim_end_matches('/'))
            && *active == self.requested
            && *active == self.resolved
            && runtime::same_peer_key(&self.resolved, active)
    }

    pub(super) fn matches_server(&self, s: &mut App) -> bool {
        if !self.is_live_and_signed_in() {
            return false;
        }
        let Some(current) = s.checkout.resolve_server(&self.requested) else {
            return false;
        };
        if (self.base.is_some() && server_signed_out(&current))
            || current != self.requested
            || current != self.resolved
            || !runtime::same_peer_key(&self.requested, &current)
        {
            return false;
        }
        if *s.checkout.active_untracked() == current {
            self.matches_active(s)
        } else {
            runtime::with_server_no_snap(s, &current, |app| self.matches_active(app)).unwrap_or(false)
        }
    }
}

/// Target-server guard for a pending remote folder pick (which may address a listed server whose
/// half is not yet checked out).
struct PickerTarget {
    server: ServerKey,
    token: Option<Weak<()>>,
    listed: bool,
    is_live: bool,
}

impl PickerTarget {
    fn capture(s: &mut App, server: &ServerKey, is_live: bool) -> Option<Self> {
        if is_live && server_signed_out(server) {
            return None;
        }
        let resolved = s.checkout.resolve_server(server);
        if let Some(res) = &resolved
            && ((is_live && server_signed_out(res)) || !runtime::same_peer_key(server, res) || res != server)
        {
            return None;
        }
        let token = resolved.as_ref().and_then(|res| {
            if *s.checkout.active_untracked() == *res {
                Some(s.server_jobs_token())
            } else {
                runtime::with_server_no_snap(s, res, |app| app.server_jobs_token())
            }
        });
        let listed = is_live && server_listed(server);
        Some(Self { server: server.clone(), token, listed, is_live })
    }

    fn is_valid(&self, s: &App) -> bool {
        if self.token.as_ref().is_some_and(|t| t.upgrade().is_none()) {
            return false;
        }
        if self.is_live && server_signed_out(&self.server) {
            return false;
        }
        if let Some(res) = s.checkout.resolve_server(&self.server)
            && ((self.is_live && server_signed_out(&res)) || !runtime::same_peer_key(&self.server, &res) || res != self.server)
        {
            return false;
        }
        !self.listed || server_listed(&self.server)
    }
}

pub(super) struct UiOrigin {
    origin: ActionOrigin,
    require_active: bool,
    route: Route,
    nav_index: usize,
    pub(super) settings_open: bool,
    settings_server: Option<ServerKey>,
    draft_dir: Option<String>,
    picker_target: Option<PickerTarget>,
}

impl UiOrigin {
    pub(super) fn capture(s: &mut App, require_active: bool) -> Self {
        s.sync_history();
        let origin = ActionOrigin::capture(s);
        let route = Tracked::untracked(&s.route).clone();
        let nav_index = Tracked::untracked(&s.nav).index();
        let settings_open = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
        let settings_server = settings_open
            .then(|| s.kernel.slots.try_untracked(&crate::settings::SETTINGS_PAGES).map(|sp| sp.server.key.clone()))
            .flatten();
        let draft_dir = active_draft_dir(s, false);
        Self { origin, require_active, route, nav_index, settings_open, settings_server, draft_dir, picker_target: None }
    }

    fn with_picker_target(mut self, target: PickerTarget) -> Self {
        self.picker_target = Some(target);
        self
    }

    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        let is_live = if tracked {
            matches!(&*s.source, Source::Live { .. })
        } else {
            matches!(Tracked::untracked(&s.source), Source::Live { .. })
        };
        if is_live != self.origin.server.is_some() {
            return false;
        }
        if self.require_active {
            if !self.origin.token_alive() || !self.origin.matches_server(s) {
                return false;
            }
            if self.origin.server.as_ref().is_some_and(|k| !runtime::same_peer_key(k, runtime::active(s))) {
                return false;
            }
        }
        let same_route = if tracked { *s.route == self.route } else { *Tracked::untracked(&s.route) == self.route };
        let nav_index = if tracked { s.nav.index() } else { Tracked::untracked(&s.nav).index() };
        if !same_route || nav_index != self.nav_index {
            return false;
        }
        let settings_open = if tracked {
            s.settings_open()
        } else {
            s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open())
        };
        if settings_open != self.settings_open {
            return false;
        }
        if settings_open {
            let cur = if tracked {
                s.kernel.slots.try_get(&crate::settings::SETTINGS_PAGES).map(|sp| &sp.server.key)
            } else {
                s.kernel.slots.try_untracked(&crate::settings::SETTINGS_PAGES).map(|sp| &sp.server.key)
            };
            if cur != self.settings_server.as_ref() {
                return false;
            }
        }
        if active_draft_dir(s, tracked) != self.draft_dir {
            return false;
        }
        self.picker_target.as_ref().is_none_or(|t| t.is_valid(s))
    }
}

pub(super) fn capture_picker_origin(s: &mut App, server: &ServerKey) -> Option<UiOrigin> {
    let origin = UiOrigin::capture(s, true);
    let is_live = origin.origin.server.is_some();
    let target = PickerTarget::capture(s, server, is_live)?;
    Some(origin.with_picker_target(target))
}
