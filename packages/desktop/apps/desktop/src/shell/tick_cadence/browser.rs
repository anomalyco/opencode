//! Untracked O(1) idle gate predicate and explicit [`BrowserDormancy`] certificate for
//! `"browser.poll"` (`SKIP_BROWSER_IDLE`) and `"browser_rpc.poll"` (`SKIP_BROWSER_RPC_QUIET`).
//!
//! When the embedded browser engine is disconnected and zero browser tabs exist, certifies
//! dormancy on `(browser_ver, embeds_ver, pdf_ver, prompts_ver, status_seq, host_inbox_mail_seq,
//! store_gen, settings_ver, settings_open)` so steady frames bypass duplicate `Instant::now()`,
//! `host.quiet_snapshot()`, and `try_recv()` calls while waking in `0 ms` on any browser event.

use crate::App;

/// Exact O(1) key certifying disconnected, zero-tab browser dormancy.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BrowserDormancyKey {
    pub(crate) browser_ver: (u64, u64),
    pub(crate) embeds_ver: u64,
    pub(crate) pdf_ver: u64,
    pub(crate) mcp_apps_ver: u64,
    pub(crate) prompts_ver: u64,
    pub(crate) status_seq: u64,
    pub(crate) host_inbox_mail_seq: u64,
    pub(crate) store_gen: u64,
    pub(crate) settings_ver: u64,
    pub(crate) settings_open: bool,
}

/// Explicit dormancy state machine for disconnected, zero-tab browser fast paths.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum BrowserDormancy {
    #[default]
    Active,
    Dormant {
        key: BrowserDormancyKey,
    },
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy)]
pub(crate) enum BrowserDormancyEvent {
    CertifyDormant(BrowserDormancyKey),
    MarkActive,
}

#[inline]
pub(crate) fn step_browser_dormancy(state: &mut BrowserDormancy, event: BrowserDormancyEvent) {
    *state = match event {
        BrowserDormancyEvent::CertifyDormant(key) => BrowserDormancy::Dormant { key },
        BrowserDormancyEvent::MarkActive => BrowserDormancy::Active,
    };
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn capture_dormancy_key(
    s: &App,
    host: &browser_pane::BrowserHost,
    host_inbox_mail_seq: u64,
) -> BrowserDormancyKey {
    use rune::Tracked;
    let sl = &s.kernel.slots;
    BrowserDormancyKey {
        browser_ver: (Tracked::id(&s.workspace_panes.browser), Tracked::version(&s.workspace_panes.browser)),
        embeds_ver: sl.try_tracked(&crate::plugin_host::native::embeds::EMBEDS).map_or(0, Tracked::version),
        pdf_ver: sl.try_tracked(&crate::surfaces::files::pdf::PDF_PREVIEWS).map_or(0, Tracked::version),
        mcp_apps_ver: sl.try_tracked(&crate::surfaces::mcp_apps::MCP_APPS).map_or(0, Tracked::version),
        prompts_ver: sl.try_tracked(&crate::surfaces::browser::prompts::BROWSER_PROMPTS).map_or(0, Tracked::version),
        status_seq: host.status_seq(),
        host_inbox_mail_seq,
        store_gen: crate::plugin_host::services::store::generation(),
        settings_ver: Tracked::version(&s.settings),
        settings_open: s.settings_open(),
    }
}

/// Lock-free O(1) browser dormancy / liveness signature read by `CadenceCleanCert`.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn dormancy_sig(s: &App, host_inbox_mail_seq: u64, dormancy: BrowserDormancy) -> u64 {
    let b = rune::Tracked::untracked(&s.workspace_panes.browser);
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

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn dormancy_sig(_: &App, _: u64, _: BrowserDormancy) -> u64 {
    0
}

/// Evaluates `"browser.poll"` activity and updates [`BrowserDormancy`], returning
/// `(browser_active, browser_dormant_certified)`. On a certified dormant hit, skips
/// `Instant::now()`, `host.quiet_snapshot()`, and `try_recv()` completely.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn probe(
    s: &App,
    now_clock: f64,
    host_inbox_mail_seq: u64,
    dormancy: &mut BrowserDormancy,
) -> (bool, bool) {
    let b = rune::Tracked::untracked(&s.workspace_panes.browser);
    let host = &b.host;
    let (connected, ready) = host.engine_state_flags();
    if connected || !host.tabs().is_empty() {
        step_browser_dormancy(dormancy, BrowserDormancyEvent::MarkActive);
        return (true, false);
    }
    let cur_key = capture_dormancy_key(s, host, host_inbox_mail_seq);
    let no_ext_or_icon = !b.app_icons.has_landed() && !crate::notifications::has_extension_notifications();
    let no_filter_gate = host.filter_gate_deadline().is_none();
    if no_ext_or_icon
        && no_filter_gate
        && matches!(*dormancy, BrowserDormancy::Dormant { key } if key == cur_key)
    {
        return (false, true);
    }
    let active = is_active_slow(s, b, now_clock, connected, ready);
    if !active
        && no_ext_or_icon
        && no_filter_gate
        && host.status_seq() == cur_key.status_seq
        && b.visibility.poll_wake.get().is_settled(now_clock, None)
    {
        step_browser_dormancy(dormancy, BrowserDormancyEvent::CertifyDormant(cur_key));
        (false, true)
    } else {
        step_browser_dormancy(dormancy, BrowserDormancyEvent::MarkActive);
        (active, false)
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) fn probe(_: &App, _: f64, _: u64, dormancy: &mut BrowserDormancy) -> (bool, bool) {
    step_browser_dormancy(dormancy, BrowserDormancyEvent::MarkActive);
    (false, false)
}

/// Cheap O(1) post-tick check for whether `"browser.poll"` became active while skipped.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn is_active(s: &App, now_clock: f64) -> bool {
    let b = rune::Tracked::untracked(&s.workspace_panes.browser);
    let (connected, ready) = b.host.engine_state_flags();
    if connected || !b.host.tabs().is_empty() {
        return true;
    }
    is_active_slow(s, b, now_clock, connected, ready)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn is_active(_: &App, _: f64) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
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
        || crate::plugin_host::native::browser::has_pending_cursor_update(s)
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