//! Shared row activity clock for New navigation.

use opencode_kit::model::SessionInfo;

/// Enabled navigation uses the live server timestamp (and local send projection), without the
/// recent page's off-page clamp. Off keeps the existing recent-page recency behavior.
pub(crate) fn session_activity(recent_page: &crate::recent_page::Page, info: &SessionInfo, enabled: bool) -> i64 {
    if enabled {
        recent_page.active_ms(info).max(info.active_ms())
    } else {
        recent_page.time(info)
    }
}
