//! Desktop and web host adapter for `opencode-feature-notifications` (`features/notifications`).
//!
//! Uses `rune-notify` (Notification Center on macOS, Windows toasts on Windows, D-Bus on Linux,
//! and the browser `Notification` API on `wasm32`), with a Service Worker `showNotification`
//! fallback on `wasm32` for PWAs where page-level `new Notification(...)` throws `TypeError`.

// `deny` instead of `forbid`: `split` expands `#[rune::split]` with `#[allow(unsafe_code)]` under
// `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[allow(unused_imports)]
pub use opencode_feature_notifications::{
    Ask, CAP, Choice, Coordinator, Kind, Kinds, Note, NotificationReply, NotificationsHost,
    Notifier, Outcome, PLUGIN_CAP, PluginNotice, Sink, WaitState, actions, answered, claim_plugin_notice,
    clear_all_extensions, clear_extension, clear_plugin_notifications, extension_notifications_allowed,
    has_extension_notifications, host, notify_event, notify_resync_request, notify_resync_session, on_action, poll, post_extension, post_plugin_os, quitting,
    seen, seen_if_shown, take_extension_evicted,
};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[allow(unused_imports)]
pub use opencode_feature_notifications::{
    Ask, CAP, Choice, Coordinator, Kind, Kinds, Note, NotificationReply, NotificationsHost,
    Notifier, Outcome, PLUGIN_CAP, PluginNotice, Sink, WaitState, actions, host,
};

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::App;
use crate::servers::runtime::{
    same_peer_key, with_parked_browser_rpc_data, with_parked_session_data, with_server,
    with_server_no_snap,
};

pub(crate) static NOTIFIER: Slot<Notifier> = Slot::new();

/// Whether this window posts to system notifications.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn shows(s: &App) -> bool {
    s.kernel.slots.get(&NOTIFIER).shows()
}

/// Requests browser notification permission from an explicit user gesture when a switch in
/// `Settings › Notifications` is enabled while permission is undecided (no-op on native builds
/// or when already granted/denied/unavailable).
pub(crate) fn request_permission() {
    #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
    rune_notify::permission(|current| {
        if current == rune_notify::Permission::NotDetermined {
            rune_notify::request_permission(|_| {});
        }
    });
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::request_permission();
}

fn forget_server_impl(s: &App, server: &ServerKey) {
    opencode_feature_notifications::forget_server(s, server);
}

/// Drops queued actionable clicks (and their wait state) targeting `server`.
pub(crate) fn forget_server(s: &App, server: &ServerKey) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    forget_server_impl(s, server);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) { (m.forget_server)(s, server); return; }
        split::forget_server(s, server);
    }
}

fn has_ready_wait_impl(s: &App) -> bool {
    s.kernel.slots.try_untracked(&NOTIFIER).is_some_and(Notifier::has_waiting_action)
        && opencode_feature_notifications::has_ready_wait(s)
}

/// True when this window has an armed notification wait whose target request is now pending.
pub(crate) fn has_ready_wait(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { has_ready_wait_impl(s) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split::ready_module(s).is_some_and(|m| (m.has_ready_wait)(s)) }
}

fn resolve_routed_session(s: &mut App) -> Option<(ServerKey, String)> {
    if s.settings_open() || s.window.is_settings() { return None; }
    let crate::Route::Session { server, id } = rune::Tracked::untracked(&s.route).clone() else { return None };
    let found = with_server_no_snap(s, &server, |s| crate::launch::saved::page_tab::root_of(s, &id).to_owned());
    Some((server, found.unwrap_or(id)))
}

fn seen_routed_impl(s: &mut App) {
    if let Some((server, root)) = resolve_routed_session(s) {
        opencode_feature_notifications::seen_on(s, &server, &root);
    }
}

/// Clears any delivered `"Response ready"` / `"Session error"` notification for the session
/// currently shown in this window (resolving subagent routes to their root session on the route's
/// server, and skipping while Settings covers the page).
pub(crate) fn seen_routed(s: &mut App) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    seen_routed_impl(s);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) { (m.seen_routed)(s); return; }
        if !split::has_pending_session_items(s) && !split::can_close_sw(s) { return; }
        if let Some((server, root)) = resolve_routed_session(s) {
            split::drop_pending_for_session(s, &server, &root);
        }
    }
}

impl NotificationsHost for App {
    fn notifier(&self) -> &Notifier {
        self.kernel.slots.get(&NOTIFIER)
    }

    fn notifier_mut(&mut self) -> &mut Notifier {
        self.kernel.slots.get_mut(&NOTIFIER)
    }

    fn notification_prefs(&self) -> Kinds {
        self.settings.notify
    }

    fn is_window_focused(&self) -> bool {
        crate::windows::app_focused(self)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_session_focused(&self, session_id: &str) -> bool {
        crate::windows::app_focused(self)
            && crate::windows::session_focused(crate::servers::runtime::active(self), session_id)
    }

    fn window_id(&self) -> &str {
        &self.window.id
    }

    fn window_exists(&self, window_id: &str) -> bool {
        crate::windows::handle(window_id).is_some()
    }

    fn preferred_window_for_session(
        &self,
        server: &ServerKey,
        session_id: &str,
        fallback_root: Option<&str>,
        posting_window: Option<&str>,
    ) -> Option<String> {
        if session_id.is_empty() {
            return None;
        }
        crate::windows::sync_shown(self);
        let resolved = self.root_session_on(server, session_id);
        let root = if resolved != session_id {
            resolved.as_str()
        } else {
            fallback_root.unwrap_or(session_id)
        };
        crate::windows::session_window(server, session_id, root, posting_window)
    }

    fn shows_session_on(&self, server: &ServerKey, session_id: &str) -> bool {
        if session_id.is_empty() {
            return false;
        }
        crate::windows::sync_shown(self);
        crate::windows::window_shows_session(&self.window.id, server, session_id)
    }

    fn wake_window_for_notifications(&self, window_id: &str) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(app) = crate::windows::app_handle_of(window_id) {
            app.update_if(|win, tx| crate::notifications::poll(win, tx));
            return true;
        }
        #[cfg(target_arch = "wasm32")]
        let _ = window_id;
        false
    }

    fn active_server_key(&self) -> ServerKey {
        crate::servers::runtime::active(self).clone()
    }

    fn own_server_base(&self) -> Option<String> {
        crate::servers::runtime::own_server().map(|s| s.base)
    }

    fn session_title(&self, session_id: &str) -> Option<String> {
        self.session(session_id)
            .or_else(|| self.inbox_archived().iter().find(|a| a.id == session_id))
            .map(|s| s.title.to_string())
    }

    fn session_reply_text(&self, session_id: &str) -> Option<String> {
        let transcript = rune::Tracked::untracked(&self.transcripts).get(session_id)?;
        for msg in transcript.messages.iter().rev() {
            match msg {
                opencode_kit::model::Message::User { .. } => break,
                opencode_kit::model::Message::Assistant(a) => {
                    for part in a.parts.iter().rev() {
                        if let opencode_kit::model::Part::Text { text } = part
                            && !text.is_blank()
                        {
                            return Some(text.as_cow().into_owned());
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn session_error_text(&self, session_id: &str) -> Option<String> {
        let transcript = rune::Tracked::untracked(&self.transcripts).get(session_id)?;
        for msg in transcript.messages.iter().rev() {
            match msg {
                opencode_kit::model::Message::User { .. } => break,
                opencode_kit::model::Message::Assistant(a) => {
                    if let Some(failure) = a.failure() {
                        let detail = failure.message.trim();
                        if !detail.is_empty() {
                            return Some(detail.to_owned());
                        }
                    }
                    if let Some(error) = a.error() {
                        let detail = error.trim();
                        if !detail.is_empty() {
                            return Some(detail.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn root_session_id<'a>(&'a self, session_id: &'a str) -> &'a str {
        self.root_of(session_id)
    }

    fn is_root_session(&self, session_id: &str) -> bool {
        self.session(session_id).is_none_or(|s| s.parent.is_none())
    }

    fn is_session_silenced(&self, session_id: &str) -> bool {
        let server = crate::servers::runtime::active(self);
        crate::servers::registry::is_hidden(self, server)
            || crate::session_menu::preferences::silenced(self, server, session_id)
    }

    fn auto_accepts_permission(&self, session_id: &str) -> bool {
        self.auto_accepts(session_id)
    }

    fn is_tab_open(&self, session_id: &str) -> bool {
        self.session_alert_title(session_id).is_some()
    }

    fn tab_title(&self, session_id: &str) -> Option<String> {
        self.session_alert_title(session_id)
    }

    fn is_known_live_server(&self, server: &ServerKey) -> bool {
        let is_sidecar = same_peer_key(server, &ServerKey::sidecar());
        if is_sidecar && crate::servers::local_server_disabled() {
            return false;
        }
        let listed = crate::servers::runtime::listed();
        let known = is_sidecar || listed.iter().any(|s| same_peer_key(&s.key, server) && !s.signed_out);
        known
            && !crate::servers::runtime::signed_out(server)
            && !listed.iter().any(|s| same_peer_key(&s.key, server) && s.signed_out)
    }

    fn has_tab_for_root(&self, root_session_id: &str) -> bool {
        let active = crate::servers::runtime::active(self);
        self.has_tab_for_root_on(active, root_session_id)
    }

    fn has_pending_request(&self, request_id: &str) -> bool {
        self.pending.iter().any(|p| p.id() == request_id)
    }

    fn has_pending_request_on(&self, server: &ServerKey, request_id: &str) -> bool {
        if same_peer_key(server, crate::servers::runtime::active(self)) {
            return self.has_pending_request(request_id);
        }
        with_parked_browser_rpc_data(self, server, |_, _, _, pending, _| {
            pending.iter().any(|p| p.id() == request_id)
        })
        .unwrap_or(false)
    }

    fn has_tab_for_session_on(&self, server: &ServerKey, session_id: &str) -> bool {
        if session_id.is_empty() {
            return false;
        }
        if !self.uses_drafts_section()
            && self.tabs.iter().any(|t| !t.is_draft() && t.id == session_id && same_peer_key(&t.server, server))
        {
            return true;
        }
        let root = self.root_session_on(server, session_id);
        self.has_tab_for_root_on(server, &root)
    }

    fn read_requests(&mut self, session_id: &str) {
        App::read_requests(self, session_id);
    }

    fn read_requests_on(&mut self, server: &ServerKey, session_id: &str) {
        if same_peer_key(server, crate::servers::runtime::active(self)) {
            App::read_requests(self, session_id);
            return;
        }
        let _ = with_server_no_snap(self, server, |s| App::read_requests(s, session_id));
    }

    fn activate_window(&mut self, token: Option<&str>) {
        let revealed = self.reveal();
        #[cfg(target_os = "linux")]
        {
            if let Some(handle) = crate::windows::handle(&self.window.id) {
                match token.filter(|t| !t.is_empty()) {
                    Some(token) => handle.activate(token),
                    None if !revealed => handle.focus(),
                    None => {}
                }
            }
        }
        #[cfg(target_os = "windows")]
        {
            let _ = token;
            match crate::windows::handle(&self.window.id) {
                Some(handle) if crate::windows::any_other_live_window(&self.window.id) => {
                    if !revealed {
                        handle.open();
                    }
                    handle.focus();
                }
                // With one live window, `bring_to_front` targets it unambiguously and keeps
                // `AttachThreadInput` / topmost recovery; multi-window needs a per-HWND helper.
                Some(_) | None if !revealed => rune_notify::bring_to_front(),
                Some(_) | None => {}
            }
        }
        #[cfg(all(not(target_os = "linux"), not(target_os = "windows"), not(target_arch = "wasm32")))]
        {
            let _ = token;
            match crate::windows::handle(&self.window.id) {
                Some(handle) => {
                    if !revealed {
                        handle.open();
                    }
                    handle.focus();
                }
                None if !revealed => rune_notify::bring_to_front(),
                None => {}
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (token, revealed);
            rune_notify::bring_to_front();
        }
    }

    fn open_session_from_notification(&mut self, server: &ServerKey, session_id: &str, tx: &mut Tx) {
        if !self.is_known_live_server(server) {
            return;
        }
        self.close_settings();
        crate::servers::runtime::switch(self, server);
        self.open(session_id, tx);
        if self.settings.new_navigation.recent_list() {
            let target = if self.settings.new_navigation.subagents
                && !self.session(session_id).is_some_and(|i| crate::view::is_automation(&i.title))
            {
                session_id
            } else {
                self.root_of(session_id)
            };
            let key = crate::tabs::session_uid(server, target);
            crate::shell::navigation::list::reveal(self, &key, tx);
        }
    }

    fn reply_permission_or_question(&mut self, request_id: &str, reply: NotificationReply<'_>) {
        match reply {
            NotificationReply::Permission(decision) => self.reply_permission(request_id, decision),
            NotificationReply::Question(answers) => {
                self.send_form(request_id, crate::question::reply::Action::Reply(answers));
            }
        }
    }

    fn reply_permission_or_question_on(&mut self, server: &ServerKey, request_id: &str, reply: NotificationReply<'_>) {
        if same_peer_key(server, crate::servers::runtime::active(self)) {
            self.reply_permission_or_question(request_id, reply);
            return;
        }
        let _ = with_server(self, server, |s| s.reply_permission_or_question(request_id, reply));
    }

    fn on_extension_notification_clicked(&mut self, ext_id: &str, notif_id: &str) {
        #[cfg(not(target_arch = "wasm32"))]
        self.workspace_panes.browser.host.send_extension_notification_event(
            ext_id.to_owned(),
            notif_id.to_owned(),
            true,
            true,
        );
        #[cfg(target_arch = "wasm32")]
        let _ = (ext_id, notif_id);
    }

    fn on_plugin_notification_clicked(&mut self, plugin_id: &str, callback_id: &str, tx: &mut Tx) {
        #[cfg(not(target_arch = "wasm32"))]
        crate::plugin_host::services::notifications::on_clicked(self, plugin_id, callback_id, tx);
        #[cfg(target_arch = "wasm32")]
        let _ = (plugin_id, callback_id, tx);
    }

    fn takes_extension_clicks(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let host = &self.workspace_panes.browser.host;
            host.engine_extensions() && matches!(host.status(), browser_pane::EngineStatus::Ready)
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }
}

fn event_impl(app: &mut App, e: &crate::events::StreamEvent, sid: &str) {
    let _posted = opencode_feature_notifications::notify_event(
        app, &e.ty, &e.data, sid, e.done.running_child,
        &mut |want| crate::events::StreamEvent::take(&e.notice, want),
    );
}

/// Posts the notification event `e` calls for, if any (from `App::react`).
pub fn event(app: &mut App, e: &crate::events::StreamEvent, sid: &str) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    event_impl(app, e, sid);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(app) { (m.event)(app, e, sid); return; }
        split::enqueue_event(app, e, sid);
    }
}

/// A notification's link, opened with the app (`deep_links`).
#[cfg(not(target_arch = "wasm32"))]
pub fn clicked(_: &mut App, click: &rune_notify::Click) {
    opencode_feature_notifications::clicked(click);
}

/// Gives a windowed run the app's identity before its window opens.
#[cfg(not(target_arch = "wasm32"))]
pub fn identify() {
    opencode_feature_notifications::identify(&crate::launch::product(), crate::headless());
}

/// Settles Windows toast registration and starts serving toast activations off the UI thread.
pub fn settle_identity() {
    #[cfg(not(target_arch = "wasm32"))]
    opencode_feature_notifications::settle_identity(&crate::launch::product(), crate::headless());
}

/// Captures a COM toast-button activation when launched after quit.
#[cfg(not(target_arch = "wasm32"))]
pub fn take_activation(args: &[String]) {
    opencode_feature_notifications::take_activation(args, &crate::launch::product());
}

impl App {
    /// Display title for `session_id` on the active server when this window should play sounds,
    /// post system notifications, or announce background updates for it (`None` when untracked).
    ///
    /// - Tabs: requires an open non-draft tab on the active server (matching `sessionIDHasOpenTab`
    ///   in official `packages/app/src/shell/notifications/notification.tsx`).
    /// - Sidebar (via [`App::uses_drafts_section`]): the sidebar lists sessions rather than a tab
    ///   strip, so eligible sessions are the currently routed session on the active server, listed
    ///   root sessions (non-archived non-automation, pinned, archived roots shown, or waiting on a
    ///   pending request), and visible child sessions when subagents are shown.
    pub(crate) fn session_alert_title(&self, session_id: &str) -> Option<String> {
        let server = crate::servers::runtime::active(self);
        if !self.uses_drafts_section() {
            let tab = self.tabs.iter().find(|t| !t.is_draft() && t.id == session_id && same_peer_key(&t.server, server))?;
            let title = self.session(session_id).map_or(tab.title.as_str(), |s| &*s.title);
            return Some(title.to_owned());
        }
        let info = self
            .session(session_id)
            .or_else(|| self.inbox_archived().iter().find(|a| a.id == session_id));
        let is_routed = matches!(
            &*self.route,
            crate::Route::Session { id, server: on } if same_peer_key(on, server) && (id == session_id || self.root_of(id) == session_id)
        );
        if is_routed {
            return Some(info.map_or_else(String::new, |s| s.title.to_string()));
        }
        let info = info?;
        let is_new_nav_sessions = self.settings.new_navigation.recent_list();
        if info.parent.is_some() {
            if !is_new_nav_sessions
                || !self.settings.new_navigation.subagents
                || crate::view::is_automation(&info.title)
                || crate::servers::registry::is_hidden(self, server)
                || crate::session_menu::preferences::silenced(self, server, &info.id)
            {
                return None;
            }
            if self.has_direct_pending_request(&info.id) {
                return Some(info.title.to_string());
            }
            let child_pinned = crate::tabs::pins::state(self)
                .doc
                .refs()
                .any(|r| r.session_id.as_str() == info.id.as_str() && same_peer_key(&r.server, server));
            if !child_pinned && crate::session_menu::preferences::hidden(server, &info.id) {
                return None;
            }
            let root_id = self.root_of(&info.id);
            if root_id == info.id.as_str() {
                return None;
            }
            let root_info = self
                .session(root_id)
                .or_else(|| self.inbox_archived().iter().find(|a| a.id == root_id))?;
            if root_info.parent.is_some()
                || crate::view::is_automation(&root_info.title)
                || ((info.is_archived() || root_info.is_archived()) && !self.settings.new_navigation.archived)
            {
                return None;
            }
            self.session_alert_title(root_id)?;
            return Some(info.title.to_string());
        }
        let hidden = crate::session_menu::preferences::hidden(server, &info.id);
        let is_pinned = crate::tabs::pins::state(self)
            .doc
            .refs()
            .any(|r| r.session_id.as_str() == info.id.as_str() && same_peer_key(&r.server, server));
        if is_pinned {
            return Some(info.title.to_string());
        }
        if hidden || crate::view::is_automation(&info.title) {
            return None;
        }
        if info.is_archived() && !(is_new_nav_sessions && self.settings.new_navigation.archived) {
            let (permission, form) = self.family_requests(&info.id);
            if permission.is_none() && form.is_none() {
                return None;
            }
        }
        Some(info.title.to_string())
    }

    /// Whether `session_id` itself currently holds a pending permission or question/form request
    /// waiting on the user (matching `view_model::project`'s `needs_you`).
    fn has_direct_pending_request(&self, session_id: &str) -> bool {
        if self.requests.is_empty() {
            return false;
        }
        let sent = self
            .kernel
            .slots
            .get(&crate::permission::PERMISSION_SENT)
            .for_server(self.checkout.active_untracked());
        let (mut pending_slice, mut by_id, mut hits) = (None, None, 0usize);
        self.requests.iter().any(|(session, req_id)| {
            if session.as_str() != session_id {
                return false;
            }
            let pending = *pending_slice.get_or_insert_with(|| self.pending.as_slice());
            let (form, required) = crate::session::meta::status::lookup_pending_indexed(
                pending,
                req_id,
                &mut hits,
                &mut by_id,
                crate::session::meta::status::pending_kind_of,
            )
            .unwrap_or_else(|| (!req_id.starts_with("per"), false));
            form || (!sent.busy(req_id) && (!self.auto_accepts(session) || required))
        })
    }

    fn has_tab_for_root_on(&self, server: &ServerKey, root_session_id: &str) -> bool {
        if self.uses_drafts_section() {
            return self.session_list_has_root(server, root_session_id);
        }
        self.tabs.iter().any(|t| !t.is_draft() && t.id == root_session_id && same_peer_key(&t.server, server))
    }

    fn root_session_on(&self, server: &ServerKey, session_id: &str) -> String {
        if same_peer_key(server, crate::servers::runtime::active(self)) {
            return self.root_of(session_id).to_owned();
        }
        with_parked_session_data(self, server, |sessions, _| {
            let mut cur = session_id;
            for _ in 0..64 {
                let Some(parent) = sessions
                    .iter()
                    .find(|s| s.id.as_str() == cur)
                    .and_then(|s| s.parent.as_deref())
                    .filter(|p| !p.is_empty() && *p != cur)
                else {
                    break;
                };
                cur = parent;
            }
            cur.to_owned()
        })
        .unwrap_or_else(|| session_id.to_owned())
    }

    /// Whether this window tracks `root_session_id` on `server` in the Sidebar's list (used when
    /// waiting on pending requests for an actionable toast button click).
    fn session_list_has_root(&self, server: &ServerKey, root_session_id: &str) -> bool {
        if self.live() && crate::launch::waiting(self) {
            return true;
        }
        if let crate::Route::Session { id, server: on } = &*self.route
            && same_peer_key(on, server)
            && self.root_session_on(server, id) == root_session_id
        {
            return true;
        }
        if self.tabs.iter().any(|t| {
            !t.is_draft()
                && t.id == root_session_id
                && same_peer_key(&t.server, server)
                && !crate::servers::registry::is_hidden(self, &t.server)
        }) {
            return true;
        }
        let here = crate::servers::runtime::active(self);
        if !crate::servers::registry::is_hidden(self, server) {
            if same_peer_key(server, here) {
                if self.session(root_session_id).is_some_and(|s| s.parent.is_none()) {
                    return true;
                }
            } else if with_parked_session_data(self, server, |sessions, _| {
                sessions.iter().any(|s| s.id.as_str() == root_session_id && s.parent.is_none())
            })
            .unwrap_or(false)
            {
                return true;
            }
        }
        self.sidebar_inbox.archives.iter().any(|(srv, archive)| {
                same_peer_key(srv, server)
                    && !crate::servers::registry::is_hidden(self, srv)
                    && archive.list.iter().any(|a| a.id == root_session_id)
            })
    }

    pub(crate) fn server_base(&self) -> &str {
        match &*self.source {
            crate::Source::Live { server, .. } => &server.base,
            crate::Source::Fixture => "",
        }
    }

    pub(crate) fn live_status(&self) -> String {
        format!("Live · {}", self.server_base().trim_start_matches("http://"))
    }
}

/// Kernel feature registration for system notifications and actionable toasts.
pub struct NotificationsFeature;

impl Feature<App> for NotificationsFeature {
    fn id(&self) -> &'static str {
        "feature.notifications"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        web_sw::install();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        builder.register_slot(&NOTIFIER);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            web_sw::install_listener();
            builder.add_setup("notifications.waker", split::setup_waker);
            builder.add_close("notifications.close", split::on_close);
        }
        builder.schedule(crate::tick::stage::INGEST_DISPATCH, "notifications.poll", |s, _, tx| poll(s, tx));
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if let Some(m) = split::ready_module(s) { return (m.poll)(s, tx); }
    split::poll_unloaded(s, tx)
}
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn seen(s: &mut App, session: &str) {
    if let Some(m) = split::ready_module(s) { (m.seen)(s, session); return; }
    split::drop_pending_for_session(s, s.checkout.active_untracked(), session);
}
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn seen_if_shown(s: &mut App, session: &str) {
    if let Some(m) = split::ready_module(s) { (m.seen_if_shown)(s, session); return; }
    split::drop_pending_for_session(s, s.checkout.active_untracked(), session);
}
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn answered(s: &mut App, id: &str) {
    if let Some(m) = split::ready_module(s) { (m.answered)(s, id); return; }
    split::drop_pending_for_request(s, s.checkout.active_untracked(), id);
}
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn quitting(s: &mut App) {
    if let Some(m) = split::ready_module(s) { (m.quitting)(s); return; }
    split::clear_pending_for_quit(s);
}
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn notify_resync_request(s: &mut App, pending: &opencode_kit::model::Pending) -> bool {
    if let Some(m) = split::ready_module(s) { return (m.notify_resync_request)(s, pending); }
    split::enqueue_resync_request(s, pending)
}
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn notify_resync_session(s: &mut App, sid: &str, failed: bool) -> bool {
    if let Some(m) = split::ready_module(s) { return (m.notify_resync_session)(s, sid, failed); }
    split::enqueue_resync_session(s, sid, failed)
}

#[cfg(target_arch = "wasm32")]
mod web_sw;
