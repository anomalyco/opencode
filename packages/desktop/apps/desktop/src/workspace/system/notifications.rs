//! Desktop host adapter for `opencode-feature-notifications` (`features/notifications`).
//!
//! `rune-notify` is a no-op (`available() == false`) on `wasm32` (it uses Notification Center on
//! macOS, Windows toasts on Windows, and D-Bus notifications on Linux, not the browser
//! Notifications API), so the feature crate and `rune-notify` are omitted on `wasm32`.

#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
pub use opencode_feature_notifications::{
    Ask, CAP, Choice, Coordinator, Kind, Kinds, Note, NotificationReply, NotificationsHost,
    Notifier, Outcome, PLUGIN_CAP, PluginNotice, Sink, actions, answered, claim_plugin_notice,
    clear_all_extensions, clear_extension, clear_plugin_notifications, extension_notifications_allowed,
    has_extension_notifications, host, notify_event, on_action, poll, post_extension, post_plugin_os, quitting,
    seen, take_extension_evicted,
};

#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::{Feature, KernelBuilder, Slot};
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::client::Server;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::servers::ServerKey;
#[cfg(not(target_arch = "wasm32"))]
use rune::Tx;

use crate::App;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) static NOTIFIER: Slot<Notifier> = Slot::new();

/// Whether this window posts to system notifications (always `false` on `wasm32`).
pub(crate) fn shows(s: &App) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.get(&NOTIFIER).shows()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
}

#[cfg(target_arch = "wasm32")]
pub fn answered(_: &mut App, _: &str) {}

#[cfg(target_arch = "wasm32")]
pub fn seen(_: &mut App, _: &str) {}

#[cfg(target_arch = "wasm32")]
pub fn quitting(_: &mut App) {}

#[cfg(not(target_arch = "wasm32"))]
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

    fn has_tab_for_root(&self, root_session_id: &str) -> bool {
        if self.tab_layout() == crate::layout_state::TabLayout::Inbox {
            return self.inbox_has_root(root_session_id);
        }
        self.tabs.iter().any(|t| !t.is_draft() && t.id == root_session_id)
    }

    fn has_pending_request(&self, request_id: &str) -> bool {
        self.pending.iter().any(|p| p.id() == request_id)
    }

    fn read_requests(&mut self, session_id: &str) {
        App::read_requests(self, session_id);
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
        let known = *server == ServerKey::sidecar()
            || crate::servers::runtime::listed().iter().any(|s| s.key == *server);
        if !known || crate::servers::runtime::signed_out(server) {
            return;
        }
        self.close_settings();
        crate::servers::runtime::switch(self, server);
        self.open(session_id, tx);
        if self.tab_layout() == crate::layout_state::TabLayout::Inbox {
            let key = crate::tabs::session_uid(server, self.root_of(session_id));
            crate::view::inbox::reveal(self, &key, tx);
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

    fn on_extension_notification_clicked(&mut self, ext_id: &str, notif_id: &str) {
        self.workspace_panes.browser.host.send_extension_notification_event(
            ext_id.to_owned(),
            notif_id.to_owned(),
            true,
            true,
        );
    }

    fn on_plugin_notification_clicked(&mut self, plugin_id: &str, callback_id: &str, tx: &mut Tx) {
        crate::plugin_host::services::notifications::on_clicked(self, plugin_id, callback_id, tx);
    }

    fn takes_extension_clicks(&self) -> bool {
        let host = &self.workspace_panes.browser.host;
        host.engine_extensions() && matches!(host.status(), browser_pane::EngineStatus::Ready)
    }
}

/// Posts the notification event `e` calls for, if any (from `App::react`).
pub fn event(app: &mut App, e: &crate::events::StreamEvent, sid: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    notify_event(app, &e.ty, &e.data, sid, e.done.running_child, &mut |want| crate::events::StreamEvent::take(&e.notice, want));
    #[cfg(target_arch = "wasm32")]
    let _ = (app, e, sid);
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
    /// - Top / Side tab layouts: requires an open non-draft tab on the active server (matching
    ///   `sessionIDHasOpenTab` in official `packages/app/src/shell/notifications/notification.tsx`).
    /// - Inbox layout: routing to a session opens no tab (`open.rs`); the Inbox list takes the
    ///   place of tabs. Eligible sessions are the currently routed session on the active server,
    ///   plus root sessions listed in the Inbox (non-archived non-automation, pinned, or archived
    ///   sessions waiting on a pending request in Needs attention — matching `inbox_sections_with`).
    ///   Note: official's `notification.tsx` still checks `sessionIDHasOpenTab`, which silently
    ///   drops all sounds and notifications in Inbox layout (a bug in official; fixed here).
    pub(crate) fn session_alert_title(&self, session_id: &str) -> Option<String> {
        let server = crate::servers::runtime::active(self);
        if self.tab_layout() != crate::layout_state::TabLayout::Inbox {
            let tab = self.tabs.iter().find(|t| !t.is_draft() && t.id == session_id && t.server == *server)?;
            let title = self.session(session_id).map_or(tab.title.as_str(), |s| &*s.title);
            return Some(title.to_owned());
        }
        let info = self
            .session(session_id)
            .or_else(|| self.inbox_archived().iter().find(|a| a.id == session_id));
        let is_routed = matches!(
            &*self.route,
            crate::Route::Session { id, server: on } if on == server && (id == session_id || self.root_of(id) == session_id)
        );
        if is_routed {
            return Some(info.map_or_else(String::new, |s| s.title.to_string()));
        }
        let info = info?;
        if info.parent.is_some() {
            return None;
        }
        let is_pinned = crate::tabs::pins::state(self)
            .doc
            .is_pinned(&crate::tabs::pins::PinRef::new(server.clone(), info.id.clone()));
        if is_pinned {
            return Some(info.title.to_string());
        }
        if crate::view::is_automation(&info.title) {
            return None;
        }
        if info.archived.is_some() {
            let (permission, form) = self.family_requests(&info.id);
            if permission.is_none() && form.is_none() {
                return None;
            }
        }
        Some(info.title.to_string())
    }

    /// Whether this window tracks `root_session_id` in Inbox layout across listed servers (used
    /// when waiting on pending requests for an actionable toast button click).
    #[cfg(not(target_arch = "wasm32"))]
    fn inbox_has_root(&self, root_session_id: &str) -> bool {
        if self.sidebar_inbox.loading() {
            return true;
        }
        if matches!(&*self.route, crate::Route::Session { id, .. } if self.root_of(id) == root_session_id) {
            return true;
        }
        self.inbox_entries().iter().any(|e| e.session.id == root_session_id)
            || self.sidebar_inbox.archives.iter().any(|(server, archive)| {
                !crate::servers::registry::is_hidden(self, server)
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
#[cfg(not(target_arch = "wasm32"))]
pub struct NotificationsFeature;

#[cfg(not(target_arch = "wasm32"))]
impl Feature<App> for NotificationsFeature {
    fn id(&self) -> &'static str {
        "feature.notifications"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&NOTIFIER);
        builder.schedule(
            crate::tick::stage::INGEST_DISPATCH,
            "notifications.poll",
            |s, _, tx| poll(s, tx),
        );
    }
}
