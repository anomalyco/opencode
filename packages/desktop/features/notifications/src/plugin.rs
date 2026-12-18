//! Plugin-originated OS notifications (`Notifications:Notify`) with cross-window and repeat
//! deduplication, Agent vs Errors preference filtering, and click callback routing.

use crate::host::NotificationsHost;
use crate::{COORDINATOR, SinkState, strip_bidi};

/// Maximum concurrent plugin OS notifications kept in the system list (separate from app `CAP`
/// and browser-extension `EXT_CAP` so plugins can never evict OpenCode's own toasts).
pub const PLUGIN_CAP: usize = 20;
/// Maximum deduplication keys remembered for plugin notifications.
const CLAIMED_CAP: usize = 500;

/// Validated plugin notification payload handed to the OS sink.
pub struct PluginNotice<'a> {
    pub plugin_id: &'a str,
    pub dedup_id: Option<&'a str>,
    pub title: &'a str,
    pub body: &'a str,
    pub session: Option<&'a str>,
    pub server: &'a str,
    pub is_error: bool,
    pub callback_id: Option<&'a str>,
}

/// Claims `(plugin_id, dedup_id)` across windows and repeats; returns `false` if already claimed.
pub fn claim_plugin_notice(plugin_id: &str, dedup_id: &str) -> bool {
    let key = format!("plugin:{plugin_id}\0{dedup_id}");
    COORDINATOR.with_borrow_mut(|c| {
        if c.plugin_claimed.iter().any(|k| k == &key) {
            return false;
        }
        if c.plugin_claimed.len() >= CLAIMED_CAP {
            c.plugin_claimed.pop_front();
        }
        c.plugin_claimed.push_back(key);
        true
    })
}

/// Posts a plugin OS notification through the active system sink, respecting Agent vs Errors
/// settings, window focus, and `PLUGIN_CAP`. Returns `true` if the OS toast was posted.
pub fn post_plugin_os(host: &mut dyn NotificationsHost, notice: &PluginNotice<'_>) -> bool {
    let prefs = host.notification_prefs();
    let allowed = if notice.is_error { prefs.errors } else { prefs.agent };
    if !allowed || host.is_window_focused() {
        return false;
    }
    crate::ensure_sink(host);
    if !host.notifier().shows() {
        return false;
    }
    let owner_window = host.window_id().to_owned();
    let has_window_cb = notice.callback_id.is_some_and(|cb| cb.starts_with("w:"));
    let window = if !has_window_cb
        && let Some(session) = notice.session.filter(|s| !s.is_empty())
    {
        let own_base = host.own_server_base();
        let server = crate::click_server(own_base.as_deref(), notice.server);
        let posting = (!owner_window.is_empty()).then_some(owner_window.as_str());
        host.preferred_window_for_session(&server, session, posting).unwrap_or_else(|| owner_window.clone())
    } else {
        owner_window.clone()
    };
    let SinkState::Ready(sink) = &mut host.notifier_mut().state else {
        return false;
    };
    if sink.focused() {
        return false;
    }
    let os_id = COORDINATOR.with_borrow_mut(|c| match notice.dedup_id.filter(|s| !s.is_empty()) {
        Some(id) => {
            use std::hash::{Hash, Hasher};
            let mut h = std::hash::DefaultHasher::new();
            notice.plugin_id.hash(&mut h);
            id.hash(&mut h);
            let digest = h.finish();
            format!("plugin-{}-{}-{digest:016x}", sanitize_id(notice.plugin_id), sanitize_id(id))
        }
        None => {
            c.plugin_seq = c.plugin_seq.wrapping_add(1);
            format!("plugin-{}-{}", sanitize_id(notice.plugin_id), c.plugin_seq)
        }
    });
    let mut info: Vec<(&str, &str)> = vec![
        ("kind", "plugin"),
        ("plugin_id", notice.plugin_id),
        ("window", window.as_str()),
        ("server", notice.server),
    ];
    if let Some(session) = notice.session.filter(|s| !s.is_empty()) {
        info.push(("session", session));
    }
    if let Some(cb) = notice.callback_id.filter(|s| !s.is_empty()) {
        info.push(("callback_id", cb));
    }
    let (title, body) = (strip_bidi(notice.title), strip_bidi(notice.body));
    COORDINATOR.with_borrow_mut(|c| {
        c.plugin_shown.retain(|(id, ..)| id != &os_id);
        while c.plugin_shown.len() >= PLUGIN_CAP
            && let Some((oldest, ..)) = c.plugin_shown.pop_front()
        {
            sink.remove(&oldest);
        }
        let posted = sink.post_raw(&os_id, &title, &body, &info);
        if posted {
            c.plugin_shown.push_back((os_id, notice.plugin_id.to_owned(), owner_window.clone()));
        }
        posted
    })
}

/// Removes active OS notifications posted by `plugin_id` in this window (on reload/stop).
pub fn clear_plugin_notifications(host: &mut dyn NotificationsHost, plugin_id: &str) {
    if COORDINATOR.with_borrow(|c| c.plugin_shown.is_empty()) {
        return;
    }
    let window = host.window_id().to_owned();
    let mut sink = if host.notifier().shows() {
        match &mut host.notifier_mut().state {
            SinkState::Ready(sink) => Some(sink.as_mut()),
            _ => None,
        }
    } else {
        None
    };
    COORDINATOR.with_borrow_mut(|c| {
        c.plugin_shown.retain(|(os_id, owner_plugin, owner_window)| {
            if owner_plugin == plugin_id && *owner_window == window {
                if let Some(sink) = sink.as_mut() {
                    sink.remove(os_id);
                }
                return false;
            }
            true
        });
    });
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .take(64)
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect()
}
