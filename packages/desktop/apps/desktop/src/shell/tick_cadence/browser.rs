//! Untracked O(1) idle gate predicate for `"browser.poll"` (`SKIP_BROWSER_IDLE`).
//!
//! Skips `"browser.poll"` when the embedded browser engine is disconnected, zero browser tabs,
//! plugin embeds, and inline PDF previews exist, and zero pending cookie jobs, extension syncs,
//! app-link reviews, prompts, hover-cursor resets, permissions, or engine open requests are
//! waiting — while waking immediately (`0 ms`) the instant browser activity arrives.

use crate::App;

/// Cheap O(1) check for whether `"browser.poll"` has active or pending work that must not skip.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn is_active(s: &App, now_clock: f64) -> bool {
    let b = rune::Tracked::untracked(&s.workspace_panes.browser);
    let host = &b.host;
    let (connected, ready) = host.engine_state_flags();
    if connected || !host.tabs().is_empty() {
        return true;
    }
    let sl = &s.kernel.slots;
    if sl
        .try_untracked(&crate::plugin_host::native::embeds::EMBEDS)
        .is_some_and(|e| !e.entries.is_empty() || !e.pending_cdp.is_empty())
        || !crate::surfaces::files::pdf::is_empty(s)
    {
        return true;
    }
    let now = rune::time::Instant::now();
    let (quiet, _, _) = host.quiet_snapshot(now);
    if !quiet
        || !b.session_tabs.is_empty()
        || !b.unseen_tabs.is_empty()
        || !b.devtools.is_empty()
        || !b.cookies.is_idle()
        || (s.persists() && b.cookies.needs_migration_start(connected, ready, host.engine_cookies()))
        || b.app_icons.has_landed()
        || !b.preview_bindings.is_empty()
        || host.has_preview_fetches()
        || !matches!(b.overlay.state, crate::surfaces::browser::comment::Overlay::Idle)
        || !b.active_app_reviews.borrow().is_empty()
        || !matches!(b.visibility.slide, crate::surfaces::browser::poll::CloseSlide::Idle)
    {
        return true;
    }
    if host.has_unsupported_local_previews()
        || host.has_closed_tabs()
        || host.has_popup_opens()
        || host.has_app_links()
        || host.has_download_only_tabs()
        || host.has_copied_texts()
        || host.has_copied_images()
        || host.has_pending_ext_wakes()
        || host.has_context_menus()
        || host.has_diagnostics()
        || host.has_download_save_requests()
        || host.has_picked()
        || host.has_extension_events()
        || host.has_extension_notification_ops()
        || host.popup_tab_id().is_some()
        || host.popup_needs_focus()
        || host.popup_refocus_page()
        || host.has_pending_hovered_cursor_update()
    {
        return true;
    }
    if b.site_permissions_version != crate::surfaces::browser::poll_fast::site_permissions_version(s)
        || host.extension_notifications_enabled()
            != Some(crate::notifications::extension_notifications_allowed(s))
        || crate::notifications::has_extension_notifications()
        || !b.visibility.poll_wake.get().is_settled(now_clock, host.filter_gate_deadline())
    {
        return true;
    }
    if sl.try_untracked(&crate::surfaces::browser::prompts::BROWSER_PROMPTS).is_some_and(|p| {
        p.visible_tab.is_some()
            || p.dialog_target.is_some()
            || p.auth_target.is_some()
            || p.perm_target.is_some()
    }) {
        return true;
    }
    // Settings > Browser can finish an off-thread extension verification (`has_pending_apply`).
    if s.settings_open()
        && sl.try_untracked(&crate::surfaces::browser::extensions::BROWSER_EXTENSIONS).is_some()
        && sl.try_untracked(&crate::panels::SIDE).is_some()
        && sl.try_untracked(&crate::plugin_host::native::embeds::EMBEDS).is_some()
        && sl.try_untracked(&crate::surfaces::browser::prompts::BROWSER_PROMPTS).is_some()
        && !crate::surfaces::browser::poll_fast::is_browser_poll_quiet(s, now, now_clock)
    {
        return true;
    }
    false
}

#[cfg(target_arch = "wasm32")]
pub(super) fn is_active(_: &App, _: f64) -> bool {
    false
}
