//! Browser extension notifications share a cap separate from session and plugin notifications.

use crate::{COORDINATOR, NotificationsHost, SinkState};

/// Browser-extension toasts the app keeps in the system's list at once, across all extensions.
/// Official sets none (`extension-api/notifications.ts`: one Electron `Notification` each, the OS
/// keeps them); here they share the app's list with permission and question toasts, so they get a
/// quarter of `CAP`: room for a few extensions to have a couple each.
pub const EXT_CAP: usize = 10;

/// O(1) read-only check for whether any browser extension toast or eviction awaits delivery.
pub fn has_extension_notifications() -> bool {
    COORDINATOR.with_borrow(|c| !c.ext_shown.is_empty() || !c.ext_evicted.is_empty())
}

/// Takes every browser-extension toast out of the system's list (Settings > Notifications turned
/// off, or the engine that posted them is gone), answering `(extension id, notification id)` of each.
/// A closed window's extension toasts go too: no engine is left to hear their clicks.
pub fn clear_all_extensions(host: &mut dyn NotificationsHost) -> Vec<(String, String)> {
    if COORDINATOR.with_borrow(|c| c.ext_shown.is_empty()) {
        return Vec::new();
    }
    let window = host.window_id().to_owned();
    let gone: Vec<String> = COORDINATOR.with_borrow(|c| {
        c.ext_shown
            .iter()
            .map(|(.., owner)| owner)
            .filter(|owner| **owner != window && !host.window_exists(owner))
            .cloned()
            .collect()
    });
    let mut sink = if host.notifier().shows() {
        match &mut host.notifier_mut().state {
            SinkState::Ready(sink) => Some(sink.as_mut()),
            _ => None,
        }
    } else {
        None
    };
    COORDINATOR.with_borrow_mut(|c| {
        let mut cleared = Vec::new();
        c.ext_shown.retain(|(os_id, ext, notif, owner)| {
            if *owner != window && !gone.contains(owner) {
                return true;
            }
            if let Some(sink) = sink.as_mut() {
                sink.remove(os_id);
            }
            if *owner == window {
                cleared.push((ext.clone(), notif.clone()));
            }
            false
        });
        cleared
    })
}

/// Clears tracked browser-extension notifications for this window (and any closed windows) when
/// the OS notification sink becomes unavailable, forwarding closed notifications to the window's
/// browser engine if active so `has_extension_notifications()` never stays stuck `true` and blocks
/// the browser quiet poll path.
pub(crate) fn on_sink_lost(host: &dyn NotificationsHost) {
    let window = host.window_id();
    let notify_engine = host.takes_extension_clicks();
    COORDINATOR.with_borrow_mut(|c| {
        if !c.ext_shown.is_empty() {
            let mut evicted = Vec::new();
            c.ext_shown.retain(|(_, ext, notif, owner)| {
                if owner == window {
                    if notify_engine {
                        evicted.push((owner.clone(), ext.clone(), notif.clone()));
                    }
                    return false;
                }
                host.window_exists(owner)
            });
            c.ext_evicted.extend(evicted);
        }
        if !c.ext_evicted.is_empty() {
            c.ext_evicted.retain(|(owner, ..)| {
                if owner == window {
                    notify_engine
                } else {
                    host.window_exists(owner)
                }
            });
        }
    });
}

/// The extension toasts the cap pushed out that this window's engine posted, to tell it they
/// closed (`notifications.onClosed`, and out of its `getAll`). A gone window's are dropped.
pub fn take_extension_evicted(host: &dyn NotificationsHost) -> Vec<(String, String)> {
    if COORDINATOR.with_borrow(|c| c.ext_evicted.is_empty()) {
        return Vec::new();
    }
    let window = host.window_id();
    COORDINATOR.with_borrow_mut(|c| {
        let mut mine = Vec::new();
        c.ext_evicted.retain(|(owner, ext, notif)| {
            if owner == window {
                mine.push((ext.clone(), notif.clone()));
                return false;
            }
            host.window_exists(owner)
        });
        mine
    })
}

/// Text an extension supplies, without the bidi controls that could reorder it to pass for the
/// app's or another extension's words (`U+061C`, `U+200E`/`F`, `U+202A`-`U+202E`, `U+2066`-`U+2069`).
pub fn strip_bidi(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
        .collect()
}

/// Whether Settings > Notifications has at least one notification kind enabled AND the OS sink can post.
pub fn extension_notifications_allowed(host: &dyn NotificationsHost) -> bool {
    let prefs = host.notification_prefs();
    host.notifier().shows() && (prefs.agent || prefs.permissions || prefs.questions || prefs.errors)
}

/// Posts a browser-extension OS notification through the app's native notification sink
/// (`extension-api/notifications.ts:24-50`), respecting Settings > Notifications and the
/// extensions' own cap (`EXT_CAP`, apart from OpenCode's toasts; the oldest extension toast goes,
/// for its window to report closed: [`take_extension_evicted`]). Answers whether it was shown.
pub fn post_extension(
    host: &mut dyn NotificationsHost,
    os_id: &str,
    title: &str,
    body: &str,
    ext_id: &str,
    notif_id: &str,
) -> bool {
    crate::ensure_sink(host);
    if !extension_notifications_allowed(host) {
        return false;
    }
    let window = host.window_id().to_owned();
    let SinkState::Ready(sink) = &mut host.notifier_mut().state else {
        return false;
    };
    let info = [
        ("kind", "extension"),
        ("ext_id", ext_id),
        ("ext_notif_id", notif_id),
        ("window", window.as_str()),
    ];
    let (title, body) = (strip_bidi(title), strip_bidi(body));
    COORDINATOR.with_borrow_mut(|c| {
        c.ext_shown.retain(|(id, ..)| id != os_id);
        while c.ext_shown.len() >= EXT_CAP
            && let Some((oldest, ext, notif, owner)) = c.ext_shown.pop_front()
        {
            sink.remove(&oldest);
            c.ext_evicted.push((owner, ext, notif));
        }
        let posted = sink.post_raw(os_id, &title, &body, &info);
        if posted {
            c.ext_shown.push_back((os_id.to_owned(), ext_id.to_owned(), notif_id.to_owned(), window.clone()));
        }
        posted
    })
}

/// Removes a browser-extension OS notification posted under `os_id`.
pub fn clear_extension(host: &mut dyn NotificationsHost, os_id: &str) {
    host.notifier_mut().take_out(os_id);
}
