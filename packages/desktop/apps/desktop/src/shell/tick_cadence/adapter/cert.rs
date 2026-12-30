//! Desktop-only waker wrapping, preamble sync, and clean-frame certificate probes for `adapter`.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_feature_tick_cadence::browser::BrowserDormancy;
use opencode_feature_tick_cadence::cert::{CadenceCertKey, HistoryKey, ScaleKey, wrap_waker};
use opencode_feature_tick_cadence::host::WakerTarget;
use opencode_feature_tick_cadence::inputs::str_hash;
use opencode_feature_tick_cadence::rpc::{
    LINE_REVEAL_EARLY_WAKE_GUARD, LINE_REVEAL_MAX_ARMED_SPAN,
};
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_tick_cadence::skip_flags::SKIP_BROWSER_RPC_QUIET;
use opencode_feature_tick_cadence::skip_flags::{
    SKIP_FILES_QUIET, SKIP_HOME_IDLE, SKIP_LAYOUT_QUIET, SKIP_LINE_REVEAL_QUIET,
    SKIP_PLUGINS_QUIET, SKIP_RUNE_MCP_QUIET, SKIP_SWITCHER_IDLE, SKIP_TERMINAL_QUIET,
    SKIP_TIMELINE_QUIET,
};
#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::{Slot, StateSlots};
#[cfg(not(target_arch = "wasm32"))]
use rune::WindowHandle;
use rune::{Tracked, Tx};

use crate::App;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct CachedWindowHandle {
    window_ver: u64,
    tx_scale_bits: u32,
    zoom_bits: u32,
    scale_bits: u32,
    visible: bool,
    /// True only once `scale_bits * clamped_zoom` matches `tx_scale_bits`, so a pending `Cx::zoom`
    /// commit cannot mask a simultaneous OS DPI change of the inverse ratio.
    scale_synced: bool,
    handle: Option<WindowHandle>,
}

#[cfg(not(target_arch = "wasm32"))]
static WINDOW_HANDLE_CACHE: Slot<CachedWindowHandle> = Slot::new_untracked_mut();

/// Reads the live OS window scale factor, caching this window's [`WindowHandle`] and last observed
/// scale in an untracked per-window kernel slot.
///
/// On steady polls (`window_ver`, `tx.scale()`, effective zoom, and visibility unchanged, handle
/// open, and `tx.scale()` matching `scale * zoom`), returns the cached scale with only
/// `WindowHandle::is_closed()` instead of locking `NativeWindow.window` and calling Win32
/// `IsWindow`. Re-queries `handle.scale()` on DPI, zoom, visibility, or `s.window` changes, and
/// drops the cached handle on close or `None`.
#[cfg(not(target_arch = "wasm32"))]
fn live_window_scale_bits(
    slots: &mut StateSlots,
    id: &str,
    window_ver: u64,
    tx_scale: f32,
    zoom: f32,
    visible: bool,
) -> u32 {
    let tx_scale_bits = tx_scale.to_bits();
    let zoom_bits = zoom.to_bits();
    let clamped_zoom = zoom.clamp(0.25, 4.0);
    if let Some(entry) = slots.try_get_mut_untracked(&WINDOW_HANDLE_CACHE) {
        if let Some(handle) = entry
            .handle
            .as_ref()
            .filter(|handle| entry.window_ver == window_ver && !handle.is_closed())
        {
            if entry.scale_synced
                && entry.tx_scale_bits == tx_scale_bits
                && entry.zoom_bits == zoom_bits
                && entry.visible == visible
            {
                return entry.scale_bits;
            }
            if let Some(scale) = handle.scale() {
                let scale_f32 = scale as f32;
                let scale_bits = scale_f32.to_bits();
                entry.tx_scale_bits = tx_scale_bits;
                entry.zoom_bits = zoom_bits;
                entry.visible = visible;
                entry.scale_bits = scale_bits;
                entry.scale_synced =
                    (scale_f32 * clamped_zoom - tx_scale).abs() <= 1e-4 * tx_scale.max(1.0);
                return scale_bits;
            }
        }
        if entry.handle.is_some() {
            entry.handle = None;
            entry.scale_synced = false;
        }
    }
    let Some(handle) = crate::windows::handle(id) else {
        return 0;
    };
    let Some(scale) = handle.scale() else {
        return 0;
    };
    let scale_f32 = scale as f32;
    let scale_bits = scale_f32.to_bits();
    if !handle.is_closed() {
        *slots.get_or_default_mut_untracked(&WINDOW_HANDLE_CACHE) = CachedWindowHandle {
            window_ver,
            tx_scale_bits,
            zoom_bits,
            scale_bits,
            visible,
            scale_synced: (scale_f32 * clamped_zoom - tx_scale).abs() <= 1e-4 * tx_scale.max(1.0),
            handle: Some(handle),
        };
    }
    scale_bits
}

/// Lock-free O(1) check that the cached [`WindowHandle`] is still open and synced for
/// `(window_ver, tx_scale_bits, zoom_bits, visible)` so `live_window_scale_bits` stays unchanged.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn is_cached_window_scale_synced(
    slots: &StateSlots,
    window_ver: u64,
    tx_scale_bits: u32,
    zoom_bits: u32,
    visible: bool,
) -> bool {
    slots.try_untracked(&WINDOW_HANDLE_CACHE).is_some_and(|entry| {
        entry.window_ver == window_ver
            && entry.scale_synced
            && entry.tx_scale_bits == tx_scale_bits
            && entry.zoom_bits == zoom_bits
            && entry.visible == visible
            && entry.handle.as_ref().is_some_and(|h| !h.is_closed())
    })
}

pub(super) fn ensure_wrapped_waker(
    s: &mut App,
    target: WakerTarget,
    prev: (usize, u64),
    seq: &Arc<AtomicU64>,
) -> (usize, u64) {
    let (prev_ptr, prev_ver) = prev;
    match target {
        WakerTarget::Inbox => {
            let launch_ver = Tracked::version(&s.launch);
            if prev_ptr != 0 && prev_ver == launch_ver {
                return prev;
            }
            let next = Tracked::untracked(&s.launch)
                .inbox_wake
                .as_ref()
                .map(|w| (Arc::as_ptr(w).cast::<()>() as usize, w.clone()));
            match next {
                Some((ptr, orig)) if ptr != prev_ptr => {
                    let (wrapped, wrapped_ptr) = wrap_waker(orig, seq);
                    s.launch.inbox_wake = Some(wrapped);
                    (wrapped_ptr, Tracked::version(&s.launch))
                }
                Some((ptr, _)) => (ptr, launch_ver),
                None => (0, launch_ver),
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        WakerTarget::Browser => {
            let browser_ver = Tracked::version(&s.workspace_panes.browser);
            if prev_ptr != 0 && prev_ver == browser_ver {
                return prev;
            }
            let next = Tracked::untracked(&s.workspace_panes.browser)
                .host
                .message_waker();
            match next {
                Some(orig) => {
                    let ptr = Arc::as_ptr(&orig).cast::<()>() as usize;
                    if ptr != prev_ptr {
                        let (wrapped, wrapped_ptr) = wrap_waker(orig, seq);
                        s.workspace_panes.browser.host.set_message_waker(wrapped);
                        (wrapped_ptr, Tracked::version(&s.workspace_panes.browser))
                    } else {
                        (ptr, browser_ver)
                    }
                }
                None => (0, browser_ver),
            }
        }
    }
}

pub(super) fn sync_preamble(
    s: &mut App,
    now: f64,
    tx: &Tx,
    scale_cache: &mut Option<(ScaleKey, f32)>,
    history_cache: &mut Option<HistoryKey>,
    last_clock_sec: &mut Option<i64>,
) -> bool {
    let zoom = s.effective_zoom_untracked();
    let window_ver = Tracked::version(&s.window);
    #[cfg(target_arch = "wasm32")]
    let live_scale_bits = 0_u32;
    #[cfg(not(target_arch = "wasm32"))]
    let live_scale_bits = live_window_scale_bits(
        &mut s.kernel.slots,
        &Tracked::untracked(&s.window).id,
        window_ver,
        tx.scale(),
        zoom,
        tx.window_visible(),
    );
    let win = Tracked::untracked(&s.window);
    let skey = ScaleKey {
        window_ver,
        live_scale_bits,
        window_scale_bits: win.scale.to_bits(),
        settings_ver: Tracked::version(&s.settings),
        zoom_bits: zoom.to_bits(),
    };
    let scale = match *scale_cache {
        Some((prev, cached)) if prev == skey => cached,
        _ => {
            let fresh = crate::windows::view_scale(s);
            *scale_cache = Some((skey, fresh));
            fresh
        }
    };
    session_view::scroller::set_device_scale(scale);
    // Raw snapshots: a timer/worker wake alone must not invalidate every clock reader.
    *s.clock = now;
    let hkey = HistoryKey {
        route_ver: Tracked::version(&s.route),
        settings_open: s.settings_open(),
        settings_pages_ver: s
            .kernel
            .slots
            .try_tracked(&crate::settings::SETTINGS_PAGES)
            .map_or(0, Tracked::version),
        opening_ver: Tracked::version(&s.opening),
        nav_ver: Tracked::version(&s.nav),
    };
    if *history_cache != Some(hkey) {
        s.sync_history();
        *history_cache = Some(HistoryKey {
            nav_ver: Tracked::version(&s.nav),
            ..hkey
        });
    }
    let now_ms = if s.live() {
        if crate::headless() {
            crate::wall_ms()
        } else {
            tx.unix_ms().max(0)
        }
    } else {
        *s.fixture_run.base_ms + (now * 1000.0) as i64
    };
    *s.now_ms = now_ms;
    let sec = now_ms.div_euclid(1_000);
    let second_ticked = if *last_clock_sec == Some(sec) {
        false
    } else {
        *last_clock_sec = Some(sec);
        super::advance_second_clocks(s, now_ms)
    };
    crate::demo::poll(s);
    // The morph loop is for watching: the composer it lands on doesn't take the keys.
    if s.fixture_run.stage.is_some_and(|st| st.watch()) {
        s.composer.focused = false;
    }
    second_ticked
}

#[inline]
pub(super) fn capture_cert_key(
    s: &App,
    tx: &Tx,
    host_inbox_mail_seq: u64,
    parked_wake_seq: u64,
    dormancy: BrowserDormancy,
) -> CadenceCertKey {
    let plugins = Tracked::untracked(&s.plugins);
    #[cfg(not(target_arch = "wasm32"))]
    let (conn_ver, outbound_ver) = s.browser_rpc_cert_epochs();
    #[cfg(target_arch = "wasm32")]
    let (conn_ver, outbound_ver) = (0_u64, 0_u64);
    #[cfg(not(target_arch = "wasm32"))]
    let sidecar_pub = crate::servers::sidecar::published_version();
    #[cfg(target_arch = "wasm32")]
    let sidecar_pub = 0_u64;
    #[cfg(not(target_arch = "wasm32"))]
    let egg_cap = crate::egg::sound::capturing();
    #[cfg(target_arch = "wasm32")]
    let egg_cap = false;
    #[cfg(not(target_arch = "wasm32"))]
    let browser_dormancy_sig = super::browser::dormancy_sig(s, host_inbox_mail_seq, dormancy);
    #[cfg(target_arch = "wasm32")]
    let browser_dormancy_sig = {
        let _ = dormancy;
        0_u64
    };
    let flags = u32::from(tx.window_visible())
        | (u32::from(plugins.window_blurred.get()) << 1)
        | (u32::from(plugins.dark.get()) << 2)
        | (u32::from(plugins.asked.get()) << 3)
        | (u32::from(crate::rune_mcp::has_pending_mail(s)) << 4)
        | (u32::from(crate::storage::is_ready()) << 5)
        | (u32::from(crate::menubar::is_active()) << 6)
        | (u32::from(crate::updater::shared_enabled()) << 7)
        | (u32::from(crate::launch::trace::held().is_some()) << 8)
        | (u32::from(crate::launch::onboarding::is_pending()) << 9)
        | (u32::from(egg_cap) << 10)
        | (u32::from(session_view::timeline::projection_climbing()) << 11)
        | (u32::from(crate::files::split::ready_module(s).is_some_and(|m| (m.any_pending_docs)()))
            << 12)
        | (u32::from(s.plugin_has_running_app_half()) << 13)
        | (u32::from(crate::dictation::needs_poll(s)) << 14)
        | (u32::from(s.persists()) << 15)
        | (u32::from(s.narrow()) << 16)
        | (u32::from(session_view::TimelineHost::software_decorative_reduced(s)) << 17)
        | (u32::from(crate::rune_mcp::has_idle_grace(s)) << 18);
    let active_anchor = crate::plugin_host::services::timeline::active_anchor_stamp(s);
    CadenceCertKey {
        tracked_mutation_epoch: rune::tracked::current_mutation_epoch(),
        plugin_epoch: crate::plugin_host::epoch(),
        contrib_epoch: crate::plugin_host::contrib::epoch(),
        wake_seq: plugins.wake_seq.load(Ordering::Acquire),
        media_wake_seq: plugins.media_wake_seq.load(Ordering::Acquire),
        host_inbox_mail_seq,
        focus_hash: str_hash(tx.focused()),
        narrow_view_hash: str_hash(Some(s.narrow_view())),
        browser_dormancy_sig,
        parked_wake_seq,
        render_anchor: crate::plugin_host::services::timeline::render_anchor_state_with(
            s,
            active_anchor,
        ),
        active_anchor,
        active_renderer: s.active_renderer(),
        render_tier: s.render_tier(),
        servers: crate::plugin_host::services::servers_version_parts(s),
        aux_epochs: [
            crate::plugin_host::signal_epoch(),
            crate::plugin_host::services::store::generation(),
            crate::plugin_host::runtime::dormant::goal_epoch(s),
            crate::view::tab_preview::wake_epoch(s),
            crate::rune_mcp::tools::generation(),
            conn_ver,
            outbound_ver,
            crate::updater::revision_untracked(s)
                ^ crate::updater::wake_seq().rotate_left(13)
                ^ opencode_kit::model::project_sandboxes_version().rotate_left(29),
            crate::themes::generation()
                ^ (crate::themes::active() as u64).rotate_left(17)
                ^ (opencode_i18n::I18N.locale_untracked() as u64).rotate_left(33),
            crate::plugin_host::services::app_meta::host_window_closed_seq()
                ^ crate::plugin_host::services::app_meta::workspace_removed_seq().rotate_left(19)
                ^ sidecar_pub.rotate_left(41),
        ],
        flags,
    }
}

#[inline]
pub(super) fn cert_queues_clean(s: &App, tx: &Tx, skip_mask: u64) -> bool {
    let sl = &s.kernel.slots;
    if sl
        .try_untracked(&crate::question::QUESTION)
        .is_some_and(|d| d.confirm_armed())
        || crate::shell::focus_mode::tray_aim_active(s)
    {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if crate::updater::has_pending_wake() || crate::shell::focus_mode::tone_wake_active(s) {
        return false;
    }
    if (skip_mask & SKIP_PLUGINS_QUIET) != 0 {
        let focused_pill = tx
            .focused()
            .and_then(|k| k.strip_prefix("plugin-titlebar-"));
        if !s.plugin_cert_queues_clean(focused_pill) {
            return false;
        }
    }
    if (skip_mask & SKIP_FILES_QUIET) != 0
        && (crate::files::split::split_needs_poll(s)
            || crate::files::split::ready_module(s).is_some_and(|m| !(m.is_certifiable_quiet)(s)))
    {
        return false;
    }
    if (skip_mask & SKIP_TERMINAL_QUIET) != 0 && crate::terminal::split::is_dirty(s) {
        return false;
    }
    if (skip_mask & SKIP_LAYOUT_QUIET) != 0
        && !*Tracked::untracked(&s.sidebar_open)
        && sl
            .try_untracked(&crate::layout_state::PEEK_INPUT)
            .is_some_and(|pi| !pi.queued.borrow().is_empty())
    {
        return false;
    }
    if (skip_mask & SKIP_HOME_IDLE) != 0
        && sl
            .try_untracked(&crate::view::home::list::HOME_HOVER)
            .is_some_and(crate::view::home::list::HomeHover::is_scrolling)
    {
        return false;
    }
    if (skip_mask & SKIP_SWITCHER_IDLE) != 0 && s.session_search.has_pending_work() {
        return false;
    }
    true
}

pub(super) fn cert_host_next_due(
    s: &App,
    skip_mask: u64,
    now: f64,
    window_end: f64,
    mut next_due: f64,
    input_waiting: bool,
) -> Option<f64> {
    let sl = &s.kernel.slots;
    if (skip_mask & (SKIP_TIMELINE_QUIET | SKIP_LINE_REVEAL_QUIET)) != 0
        && let Some(lr_due) = Tracked::untracked(&s.timeline_fx.line_hold).next_wake_due()
    {
        if !lr_due.is_finite() || lr_due - now > LINE_REVEAL_MAX_ARMED_SPAN {
            return None;
        }
        next_due = next_due.min(lr_due - LINE_REVEAL_EARLY_WAKE_GUARD);
        if !next_due.is_finite() || next_due <= now {
            return None;
        }
    }
    if (skip_mask & SKIP_TIMELINE_QUIET) != 0 {
        let store = Tracked::untracked(&s.composer_ext.attach.store);
        let now_ms = *s.now_ms;
        let delta_ms = ((window_end - now).max(0.0) * 1000.0).ceil() as i64;
        let window_end_ms = now_ms.saturating_add(delta_ms);
        let active_sid = match Tracked::untracked(&s.route) {
            crate::Route::Session { id, .. } => Some(id.as_str()),
            _ => None,
        };
        let any_window_timer = crate::working::has_due_timer(s, window_end)
            || crate::background::has_due_timer(s, window_end_ms)
            || Tracked::untracked(&s.timeline_fx.expanded).has_due_timer(window_end)
            || active_sid.is_some_and(|sid| {
                Tracked::untracked(&s.timeline_fx.working)
                    .settling_row_key(sid)
                    .is_some()
            })
            || sl
                .try_untracked(&crate::agent_rows::AGENT_ROWS)
                .is_some_and(|ar| ar.has_due_timer(now) || ar.has_due_timer(window_end))
            || sl
                .try_untracked(&crate::todos::TODO_TICKS)
                .is_some_and(|t| t.has_active_fills(now) || t.has_active_fills(window_end))
            || sl
                .try_untracked(&crate::subagents::SHELLS)
                .is_some_and(|sh| {
                    !sh.timers_quiet(now_ms, now) || !sh.timers_quiet(window_end_ms, window_end)
                })
            || sl
                .try_untracked(&crate::view::splash::SPLASH)
                .is_some_and(|sp| !sp.is_revealed())
            || session_view::timeline::projection_climbing()
            || store.viewing.is_some()
            || store.zoom.gliding()
            || store.has_active_playback();
        if any_window_timer {
            return None;
        }
    }
    if !*Tracked::untracked(&s.sidebar_open)
        && let Some(due) = sl
            .try_untracked(&crate::layout_state::PEEK)
            .and_then(|p| p.due())
    {
        next_due = next_due.min(due);
    }
    if let Some(due) = crate::rune_mcp::next_defer_due(s) {
        // `rune_mcp::is_quiet_settled` may defer a routing sync while `input_waiting` is true;
        // skip certification so a subsequent `true -> false` flip cannot delay flushing it.
        if input_waiting && (skip_mask & SKIP_RUNE_MCP_QUIET) != 0 {
            return None;
        }
        next_due = next_due.min(due - 1e-4);
    }
    if (skip_mask & SKIP_PLUGINS_QUIET) != 0 {
        let p_due = s.plugin_quiescent_clean_due()?;
        next_due = next_due.min(p_due - 1e-6);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if (skip_mask & SKIP_BROWSER_RPC_QUIET) != 0 {
        let b_due = s.browser_rpc_next_due_clock(now)?;
        next_due = next_due.min(b_due - 1e-3);
    }
    Some(next_due)
}
