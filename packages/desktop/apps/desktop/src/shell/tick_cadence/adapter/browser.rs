//! Native desktop-only embedded-browser dormancy and RPC quiet probes for `adapter`.

#![forbid(unsafe_code)]

use opencode_feature_tick_cadence::browser::{BrowserDormancy, BrowserDormancyKey};
use opencode_feature_tick_cadence::host::{BrowserProbeMode, BrowserProbeOutcome};
use rune::Tracked;

use crate::App;

#[inline]
fn capture_dormancy_key(
    s: &App,
    host: &browser_pane::BrowserHost,
    host_inbox_mail_seq: u64,
) -> BrowserDormancyKey {
    let sl = &s.kernel.slots;
    BrowserDormancyKey {
        browser_ver: (
            Tracked::id(&s.workspace_panes.browser),
            Tracked::version(&s.workspace_panes.browser),
        ),
        embeds_ver: sl
            .try_tracked(&crate::plugin_host::native::embeds::EMBEDS)
            .map_or(0, Tracked::version),
        pdf_ver: sl
            .try_tracked(&crate::surfaces::files::pdf::PDF_PREVIEWS)
            .map_or(0, Tracked::version),
        mcp_apps_ver: sl
            .try_tracked(&crate::surfaces::mcp_apps::MCP_APPS)
            .map_or(0, Tracked::version),
        prompts_ver: sl
            .try_tracked(&crate::surfaces::browser::prompts::BROWSER_PROMPTS)
            .map_or(0, Tracked::version),
        status_seq: host.status_seq(),
        host_inbox_mail_seq,
        store_gen: crate::plugin_host::services::store::generation(),
        settings_ver: Tracked::version(&s.settings),
        settings_open: s.settings_open(),
    }
}

/// Lock-free O(1) browser dormancy / liveness signature read by `CadenceCleanCert`.
#[inline]
pub(super) fn dormancy_sig(s: &App, host_inbox_mail_seq: u64, dormancy: BrowserDormancy) -> u64 {
    let b = Tracked::untracked(&s.workspace_panes.browser);
    let host = &b.host;
    let (connected, ready) = host.engine_state_flags();
    let flags = u64::from(matches!(dormancy, BrowserDormancy::Dormant { .. }))
        | (u64::from(connected) << 1)
        | (u64::from(ready) << 2)
        | (u64::from(host.tabs().is_empty()) << 3)
        | (u64::from(host.filter_gate_deadline().is_some()) << 4)
        | (u64::from(b.app_icons.has_landed()) << 5)
        | (u64::from(crate::notifications::has_extension_notifications()) << 6);
    flags
        ^ host.status_seq().rotate_left(9)
        ^ host.renderer_epoch().rotate_left(23)
        ^ host_inbox_mail_seq.rotate_left(37)
}

pub(super) fn probe_browser(
    s: &App,
    now_clock: f64,
    mode: BrowserProbeMode,
) -> BrowserProbeOutcome {
    let b = Tracked::untracked(&s.workspace_panes.browser);
    let host = &b.host;
    let (connected, ready) = host.engine_state_flags();
    if connected || !host.tabs().is_empty() {
        return BrowserProbeOutcome::Active;
    }
    match mode {
        BrowserProbeMode::ActiveOnly => {
            if is_active_slow(s, b, now_clock, connected, ready) {
                BrowserProbeOutcome::Active
            } else {
                BrowserProbeOutcome::InactiveUncertified
            }
        }
        BrowserProbeMode::Dormancy {
            host_inbox_mail_seq,
            cached_key,
        } => {
            let cur_key = capture_dormancy_key(s, host, host_inbox_mail_seq);
            let no_ext_or_icon =
                !b.app_icons.has_landed() && !crate::notifications::has_extension_notifications();
            let no_filter_gate = host.filter_gate_deadline().is_none();
            if no_ext_or_icon && no_filter_gate && cached_key == Some(cur_key) {
                return BrowserProbeOutcome::DormantHit;
            }
            let active = is_active_slow(s, b, now_clock, connected, ready);
            if !active
                && no_ext_or_icon
                && no_filter_gate
                && host.status_seq() == cur_key.status_seq
                && b.visibility.poll_wake.get().is_settled(now_clock, None)
            {
                BrowserProbeOutcome::CertifyDormant(cur_key)
            } else if active {
                BrowserProbeOutcome::Active
            } else {
                BrowserProbeOutcome::InactiveUncertified
            }
        }
    }
}

#[inline]
pub(super) fn is_browser_rpc_quiet_settled(s: &App, browser_dormant: bool) -> bool {
    s.is_browser_rpc_quiet_settled(browser_dormant)
}

#[inline]
pub(super) fn has_same_tick_browser_events(s: &App) -> bool {
    crate::surfaces::browser::rpc::has_same_tick_browser_events(s)
}

/// Certifies a connected-but-idle or background-tab browser for pre-`SpanBatch` fast exit when
/// zero browser tabs are visible and zero `ui.browserSurface` mounts exist, returning
/// `(console_ver, parked_rpc, next_due_clock)`. Visible browser tabs stay excluded so live video,
/// scrolling, hover cursors, and `reconcile_drawn_viewports` keep running `browser.poll`.
pub(super) fn idle_background_fast_exit(s: &App, now_clock: f64) -> Option<(u64, u64, f64)> {
    let b = Tracked::untracked(&s.workspace_panes.browser);
    if !b.host.visible_tabs().is_empty()
        || !b.panel_surfaces.try_borrow().is_ok_and(|p| p.is_empty())
        || crate::plugin_host::native::browser::has_pending_cursor_update(s)
    {
        return None;
    }
    let sl = &s.kernel.slots;
    let slots_ready = sl
        .try_untracked(&crate::surfaces::browser::extensions::BROWSER_EXTENSIONS)
        .is_some()
        && sl.try_untracked(&crate::panels::SIDE).is_some()
        && sl
            .try_untracked(&crate::plugin_host::native::embeds::EMBEDS)
            .is_some()
        && sl
            .try_untracked(&crate::surfaces::browser::prompts::BROWSER_PROMPTS)
            .is_some()
        && sl
            .try_untracked(&crate::surfaces::browser::rpc::BROWSER_RPC)
            .is_some()
        && sl.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some()
        && sl
            .try_untracked(&crate::view::sidebar::pins::HEARD)
            .is_some();
    if !slots_ready {
        return None;
    }
    let now = rune::time::Instant::now();
    if !crate::surfaces::browser::poll_fast::is_browser_poll_quiet(s, now, now_clock) {
        return None;
    }
    let due = match b.visibility.poll_wake.get() {
        crate::surfaces::browser::poll::BrowserPollWake::Idle => f64::INFINITY,
        crate::surfaces::browser::poll::BrowserPollWake::Armed { due_clock, want } => {
            let want_due = now_clock + want.saturating_duration_since(now).as_secs_f64();
            let due = due_clock.min(want_due) - 1e-3;
            if !due.is_finite() || due <= now_clock + 1e-4 {
                return None;
            }
            due
        }
    };
    Some((
        crate::plugin_host::console::version(),
        s.checkout.parked_browser_rpc_stamp(),
        due,
    ))
}

/// O(1) per-frame validation (no `Instant::now()`) paired with [`idle_background_fast_exit`];
/// engine IPC, surface frame wakes, status/icon/notification changes, and off-thread worker
/// completions are already guarded by `parked_wake_seq`, `host_inbox_mail_seq`,
/// `tracked_mutation_epoch`, and `dormancy_sig`.
#[inline]
pub(super) fn is_idle_background_still_valid(s: &App, console_ver: u64, parked_rpc: u64) -> bool {
    let b = Tracked::untracked(&s.workspace_panes.browser);
    b.host.visible_tabs().is_empty()
        && b.panel_surfaces.try_borrow().is_ok_and(|p| p.is_empty())
        && b.active_app_reviews.try_borrow().is_ok_and(|r| r.is_empty())
        && crate::plugin_host::console::version() == console_ver
        && s.checkout.parked_browser_rpc_stamp() == parked_rpc
        && !crate::plugin_host::native::browser::has_pending_cursor_update(s)
}

fn is_active_slow(
    s: &App,
    b: &crate::surfaces::browser::BrowserPane,
    now_clock: f64,
    connected: bool,
    ready: bool,
) -> bool {
    let host = &b.host;
    let sl = &s.kernel.slots;
    if sl
        .try_untracked(&crate::plugin_host::native::embeds::EMBEDS)
        .is_some_and(|e| !e.entries.is_empty() || !e.pending_cdp.is_empty())
        || !crate::surfaces::files::pdf::is_empty(s)
        || !crate::surfaces::files::html_preview::is_empty(s)
        || !crate::surfaces::mcp_apps::is_empty(s)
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
        || (s.persists()
            && b.cookies
                .needs_migration_start(connected, ready, host.engine_cookies()))
        || b.app_icons.has_landed()
        || !b.preview_bindings.is_empty()
        || host.has_preview_fetches()
        || !matches!(
            b.overlay.state,
            crate::surfaces::browser::comment::Overlay::Idle
        )
        || !b.active_app_reviews.borrow().is_empty()
        || !matches!(
            b.visibility.slide,
            crate::surfaces::browser::poll::CloseSlide::Idle
        )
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
        || crate::plugin_host::native::browser::has_pending_cursor_update(s)
    {
        return true;
    }
    if b.site_permissions_version
        != crate::surfaces::browser::poll_fast::site_permissions_version(s)
        || host.extension_notifications_enabled()
            != Some(crate::notifications::extension_notifications_allowed(s))
        || crate::notifications::has_extension_notifications()
        || !b
            .visibility
            .poll_wake
            .get()
            .is_settled(now_clock, host.filter_gate_deadline())
    {
        return true;
    }
    if sl
        .try_untracked(&crate::surfaces::browser::prompts::BROWSER_PROMPTS)
        .is_some_and(|p| {
            p.visible_tab.is_some()
                || p.dialog_target.is_some()
                || p.auth_target.is_some()
                || p.perm_target.is_some()
        })
    {
        return true;
    }
    // Settings > Browser can finish an off-thread extension verification (`has_pending_apply`).
    if s.settings_open()
        && sl
            .try_untracked(&crate::surfaces::browser::extensions::BROWSER_EXTENSIONS)
            .is_some()
        && sl.try_untracked(&crate::panels::SIDE).is_some()
        && sl
            .try_untracked(&crate::plugin_host::native::embeds::EMBEDS)
            .is_some()
        && sl
            .try_untracked(&crate::surfaces::browser::prompts::BROWSER_PROMPTS)
            .is_some()
        && !crate::surfaces::browser::poll_fast::is_browser_poll_quiet(s, now, now_clock)
    {
        return true;
    }
    false
}
