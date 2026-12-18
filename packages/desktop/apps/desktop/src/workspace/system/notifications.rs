//! Desktop and web host adapter for `opencode-feature-notifications` (`features/notifications`).
//!
//! Uses `rune-notify` (Notification Center on macOS, Windows toasts on Windows, D-Bus on Linux,
//! and the browser `Notification` API on `wasm32`), with a Service Worker `showNotification`
//! fallback on `wasm32` for PWAs where page-level `new Notification(...)` throws `TypeError`.

#[allow(unused_imports)]
pub use opencode_feature_notifications::{
    Ask, CAP, Choice, Coordinator, Kind, Kinds, Note, NotificationReply, NotificationsHost,
    Notifier, Outcome, PLUGIN_CAP, PluginNotice, Sink, WaitState, actions, answered, claim_plugin_notice,
    clear_all_extensions, clear_extension, clear_plugin_notifications, extension_notifications_allowed,
    has_extension_notifications, host, notify_event, notify_resync_request, notify_resync_session, on_action, poll, post_extension, post_plugin_os, quitting,
    seen, seen_if_shown, take_extension_evicted,
};

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::client::Server;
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
    #[cfg(target_arch = "wasm32")]
    rune_notify::permission(|current| {
        if current == rune_notify::Permission::NotDetermined {
            rune_notify::request_permission(|_| {});
        }
    });
}

/// Drops queued actionable clicks (and their wait state) targeting `server`.
pub(crate) fn forget_server(s: &App, server: &ServerKey) {
    opencode_feature_notifications::forget_server(s, server);
}

/// Clears any delivered `"Response ready"` / `"Session error"` notification for the session
/// currently shown in this window (resolving subagent routes to their root session on the route's
/// server, and skipping while Settings covers the page).
pub(crate) fn seen_routed(s: &mut App) {
    if s.settings_open() || s.window.is_settings() {
        return;
    }
    let crate::Route::Session { server, id } = rune::Tracked::untracked(&s.route).clone() else {
        return;
    };
    let found = with_server_no_snap(s, &server, |s| {
        crate::launch::saved::page_tab::root_of(s, &id).to_owned()
    });
    let root = found.unwrap_or(id);
    opencode_feature_notifications::seen_on(s, &server, &root);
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

    fn live_server(&self) -> Option<&Server> {
        match &*self.source {
            crate::Source::Live { server, .. } => Some(server),
            crate::Source::Fixture => None,
        }
    }

    fn is_window_focused(&self) -> bool {
        crate::windows::app_focused(self)
    }

    fn window_id(&self) -> &str {
        &self.window.id
    }

    fn window_exists(&self, window_id: &str) -> bool {
        crate::windows::handle(window_id).is_some()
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
        #[cfg(target_os = "linux")]
        {
            if let Some(handle) = crate::windows::handle(&self.window.id) {
                match token.filter(|t| !t.is_empty()) {
                    Some(token) => handle.activate(token),
                    None => handle.focus(),
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = token;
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

/// Posts the notification event `e` calls for, if any (from `App::react`).
pub fn event(app: &mut App, e: &crate::events::StreamEvent, sid: &str) {
    notify_event(
        app,
        &e.ty,
        &e.data,
        sid,
        e.done.running_child,
        &mut |want| crate::events::StreamEvent::take(&e.notice, want),
    );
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
        self.requests.iter().any(|(session, req_id)| {
            if session.as_str() != session_id {
                return false;
            }
            let (form, required) = match self.pending.iter().find(|p| p.id() == req_id.as_str()) {
                Some(opencode_kit::model::Pending::Form { .. }) => (true, false),
                Some(opencode_kit::model::Pending::Permission { required, .. }) => (false, *required),
                None => (!req_id.starts_with("per"), false),
            };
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
        #[cfg(target_arch = "wasm32")]
        web_sw::install();
        builder.register_slot(&NOTIFIER);
        builder.schedule(
            crate::tick::stage::INGEST_DISPATCH,
            "notifications.poll",
            |s, _, tx| poll(s, tx),
        );
    }
}

/// Browser Service Worker fallback (`ServiceWorkerRegistration.showNotification`) for platforms
/// where page-level `new Notification(...)` throws `TypeError` (such as Android Chrome and iOS
/// PWAs), plus a listener forwarding `NOTIFICATION_CLICK` messages from `sw.js` into
/// `opencode-feature-notifications`.
#[cfg(target_arch = "wasm32")]
mod web_sw {
    use std::cell::Cell;
    use std::sync::Once;

    use js_sys::{Array, Function, Object, Promise, Reflect};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    const MAX_INFO_ENTRIES: usize = 16;
    const MAX_FIELD_LEN: usize = 256;

    thread_local! {
        static POSTED_VIA_SW: Cell<bool> = const { Cell::new(false) };
    }

    fn is_non_null_object(value: &JsValue) -> bool {
        !value.is_null() && !value.is_undefined() && value.is_object()
    }

    fn service_worker_container() -> Option<JsValue> {
        let global = js_sys::global();
        let nav = Reflect::get(&global, &JsValue::from_str("navigator")).ok()?;
        if !is_non_null_object(&nav) {
            return None;
        }
        let sw = Reflect::get(&nav, &JsValue::from_str("serviceWorker")).ok()?;
        is_non_null_object(&sw).then_some(sw)
    }

    fn is_granted() -> bool {
        let global = js_sys::global();
        let secure = Reflect::get(&global, &JsValue::from_str("isSecureContext"))
            .ok()
            .and_then(|v| v.as_bool())
            == Some(true);
        if !secure {
            return false;
        }
        let Ok(ctor) = Reflect::get(&global, &JsValue::from_str("Notification"))
            .and_then(JsCast::dyn_into::<Function>)
        else {
            return false;
        };
        Reflect::get(ctor.as_ref(), &JsValue::from_str("permission"))
            .ok()
            .and_then(|v| v.as_string())
            .as_deref()
            == Some("granted")
    }

    fn post(id: &str, title: &str, body: &str, info: &[(&str, &str)]) -> bool {
        if !is_granted() {
            return false;
        }
        let Some(sw) = service_worker_container() else {
            return false;
        };
        let Ok(get_reg) = Reflect::get(&sw, &JsValue::from_str("getRegistration"))
            .and_then(JsCast::dyn_into::<Function>)
        else {
            return false;
        };
        let Ok(reg_promise) = get_reg.call0(&sw).and_then(JsCast::dyn_into::<Promise>) else {
            return false;
        };
        let id = id.to_owned();
        let title = title.to_owned();
        let body = body.to_owned();
        let pairs: Vec<(String, String)> = info
            .iter()
            .take(MAX_INFO_ENTRIES)
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        spawn_local(async move {
            let Ok(reg) = JsFuture::from(reg_promise).await else {
                return;
            };
            if !is_non_null_object(&reg) {
                return;
            }
            let Ok(show) = Reflect::get(&reg, &JsValue::from_str("showNotification"))
                .and_then(JsCast::dyn_into::<Function>)
            else {
                return;
            };
            let opts = Object::new();
            if !body.is_empty() {
                let _ = Reflect::set(&opts, &JsValue::from_str("body"), &JsValue::from_str(&body));
            }
            if !id.is_empty() {
                let _ = Reflect::set(&opts, &JsValue::from_str("tag"), &JsValue::from_str(&id));
            }
            let _ = Reflect::set(
                &opts,
                &JsValue::from_str("silent"),
                &JsValue::from_bool(true),
            );
            let info_arr = Array::new();
            for (k, v) in pairs {
                info_arr.push(&Array::of2(&JsValue::from_str(&k), &JsValue::from_str(&v)));
            }
            let data = Object::new();
            let _ = Reflect::set(&data, &JsValue::from_str("id"), &JsValue::from_str(&id));
            let _ = Reflect::set(&data, &JsValue::from_str("info"), &info_arr);
            let _ = Reflect::set(&opts, &JsValue::from_str("data"), &data);
            if let Ok(result) = show.call2(&reg, &JsValue::from_str(&title), &opts) {
                POSTED_VIA_SW.with(|flag| flag.set(true));
                if let Ok(promise) = result.dyn_into::<Promise>() {
                    let _ = JsFuture::from(promise).await;
                }
            }
        });
        true
    }

    fn remove(id: &str) {
        if !id.is_empty() && POSTED_VIA_SW.with(Cell::get) {
            rune_notify::remove_group(id);
        }
    }

    fn handle_sw_message(event: &JsValue) {
        let Ok(data) = Reflect::get(event, &JsValue::from_str("data")) else {
            return;
        };
        if !is_non_null_object(&data) {
            return;
        }
        let is_click = Reflect::get(&data, &JsValue::from_str("type"))
            .ok()
            .and_then(|v| v.as_string())
            .as_deref()
            == Some("NOTIFICATION_CLICK");
        if !is_click {
            return;
        }
        let id = Reflect::get(&data, &JsValue::from_str("id"))
            .ok()
            .and_then(|v| v.as_string())
            .filter(|s| s.len() <= MAX_FIELD_LEN)
            .unwrap_or_default();
        let mut info = Vec::new();
        if let Ok(arr) =
            Reflect::get(&data, &JsValue::from_str("info")).and_then(JsCast::dyn_into::<Array>)
        {
            let count = (arr.length() as usize).min(MAX_INFO_ENTRIES);
            for i in 0..count {
                if let Ok(pair) = arr.get(i as u32).dyn_into::<Array>()
                    && pair.length() >= 2
                    && let Some(k) = pair.get(0).as_string().filter(|s| s.len() <= MAX_FIELD_LEN)
                    && let Some(v) = pair.get(1).as_string().filter(|s| s.len() <= MAX_FIELD_LEN)
                {
                    info.push((k, v));
                }
            }
        }
        opencode_feature_notifications::clicked(&rune_notify::Click { id, info });
    }

    pub(super) fn install() {
        opencode_feature_notifications::set_web_fallback(post, remove);
        static INSTALLED: Once = Once::new();
        INSTALLED.call_once(|| {
            let Some(sw) = service_worker_container() else {
                return;
            };
            let Ok(add) = Reflect::get(&sw, &JsValue::from_str("addEventListener"))
                .and_then(JsCast::dyn_into::<Function>)
            else {
                return;
            };
            let cb = Closure::<dyn FnMut(JsValue)>::new(|event: JsValue| handle_sw_message(&event));
            if add
                .call2(&sw, &JsValue::from_str("message"), cb.as_ref())
                .is_ok()
            {
                cb.forget();
            }
        });
    }
}
