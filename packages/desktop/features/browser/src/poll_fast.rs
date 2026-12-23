//! Read-only version stamps and direct zero-allocation visible-tab resolution for `browser.poll`,
//! keeping unchanged idle frames off `resolve_side_region()` / `surfaces_version_for()` and away
//! from per-frame mutex locks, URL parsing, and tab-strip scans.

mod visible_tabs;

pub(super) use super::host::{FastVisibleTabs, SiblingListedGuards};
pub(super) use visible_tabs::{refresh_viewports_and_match_track, try_fast_visible_pane_tabs};

use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rune::time::Instant;

use super::host::{BrowserRpcHost, BrowserSurfaceHost, CoreHostCells, VisHostCells};

/// Shared O(1) structural inputs read by browser visibility, openers, and dependency version stamps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CoreBrowserStamp {
    browser: (u64, u64),
    host: CoreHostCells,
}

/// Exact O(1) input snapshot for unambiguous `sync_visible_browser_tabs_inner` fast exits,
/// including O(1) versions covering sibling `CachedInstanceNonBrowser` panel deps (`files`,
/// `terminal`, stores, console, updater, locale, server source).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BrowserVisStamp {
    core: CoreBrowserStamp,
    panel_surfaces_gen: u64,
    host: VisHostCells,
}

/// Exact O(1) input snapshot for `App::sync_browser_openers`.
pub(crate) type OpenersStamp = CoreBrowserStamp;

/// Non-transcript inputs read by `transcript_busy_hash` for browser residency checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TranscriptBusyKey {
    browser: (u64, u64),
    rpc: (u64, u64),
    stops: (u64, u64),
    running: (u64, u64),
    inboxes: (u64, u64),
    starts: (u64, u64),
    source: (u64, u64),
    unsent: (u64, u64),
    parked_rpc: u64,
}

/// Exact input snapshot for `App::tick_browser_residency_at` / `browser_residency_wake_at`
/// when `active_app_reviews` is empty. Uses per-browser-session `transcript_busy_hash` (not
/// coarse `app.transcripts`) and `sessions_structural_version` (not `.cost`) so unrelated token
/// streaming and usage ticks never re-scan browser tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResidencyWakeStamp {
    busy_key: TranscriptBusyKey,
    transcript_busy_hash: u64,
    pending: (u64, u64),
    sessions: (u64, u64),
    connected: bool,
}

/// Exact O(1) input snapshot for `plugin_host::native::browser::version(app)` when
/// `overlay` is `Idle` and `active_app_reviews` is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserVersionStamp {
    core: CoreBrowserStamp,
    status_seq: u64,
    icons_finished: usize,
    icons_sources_gen: usize,
    cookies_counted: (Option<usize>, Option<usize>),
    github_pr_gen: u64,
    embeds: (u64, u64),
    prompts: (u64, u64),
    flags: u8,
}

type ResidencyBusyCache = (TranscriptBusyKey, (u64, u64), bool, u64);

/// Interior-mutable idle poll caches stored on `BrowserVisibilityState` (zero fields on `App`).
#[derive(Clone, Debug, Default)]
pub struct BrowserPollCache {
    /// `(cell_id, last_raw_ver, effective_ver)` so non-semantic CDP/viewport bumps never invalidate UI/tab stamps.
    effective_browser_ver: Cell<(u64, u64, u64)>,
    /// Monotonic counter bumped whenever `BrowserPane::panel_surfaces` changes.
    pub(crate) panel_surfaces_gen: Cell<u64>,
    /// Last settled unambiguous visibility stamp (valid only when `CloseSlide::Idle`,
    /// `!side.closing`, and `EMBEDS.entries.is_empty()`).
    pub(crate) vis_stamp: Cell<Option<BrowserVisStamp>>,
    /// Sibling `CachedInstanceNonBrowser` `(plugin_idx, surface_version)` guards paired with `vis_stamp`.
    pub(crate) vis_sibling_guards: Cell<SiblingListedGuards>,
    /// Cached `(global_store_gen, site_permissions_version)` avoiding per-frame TLS `HashMap` string lookups.
    pub(crate) site_perms_store_gen: Cell<Option<(u64, u64)>>,
    /// Last settled `sync_browser_openers` stamp.
    pub(crate) openers_stamp: Cell<Option<OpenersStamp>>,
    /// Last settled `prune_browser_unseen` stamp (used only when `hard_hidden` and `!unseen.is_empty()`).
    pub(crate) unseen_stamp: Cell<Option<BrowserVisStamp>>,
    /// Cached `(stamp, earliest_wake)` shared by `tick_browser_residency_at` and `browser_residency_wake_at`.
    pub(crate) residency_wake: Cell<Option<(ResidencyWakeStamp, Option<Instant>)>>,
    /// Cached `(busy_key, transcripts_cell, any_inactive, hash)` so idle frames and the
    /// `tick_browser_residency_at` -> `browser_residency_wake_at` pair are O(1).
    pub(crate) residency_transcript_busy: Cell<Option<ResidencyBusyCache>>,
    /// Cached `(stamp, hash)` for `plugin_host::native::browser::version(app)`.
    pub dep_version: Cell<Option<(BrowserVersionStamp, u64)>>,
    /// Cached `(effective_browser_cell, stamp)` for `App::note_browser_heard`.
    pub(super) heard_stamp: Cell<Option<((u64, u64), u64)>>,
    /// Lock-free flag set by preview fetch workers right after sending on `preview_errors`.
    pub(crate) preview_errors_pending: Arc<AtomicBool>,
}

impl BrowserPollCache {
    pub(crate) fn bump_panel_surfaces(&self) {
        self.panel_surfaces_gen.set(self.panel_surfaces_gen.get().wrapping_add(1));
        self.vis_stamp.set(None);
        self.vis_sibling_guards.set([None; 3]);
    }

    #[inline]
    pub(crate) fn set_vis_stamp(&self, stamp: Option<BrowserVisStamp>, guards: SiblingListedGuards) {
        self.vis_stamp.set(stamp);
        self.vis_sibling_guards.set(if stamp.is_some() { guards } else { [None; 3] });
    }

    #[inline]
    pub(crate) fn vis_stamp_matches(&self, app: &dyn BrowserSurfaceHost, stamp: BrowserVisStamp) -> bool {
        if self.vis_stamp.get() != Some(stamp) {
            return false;
        }
        let guards = self.vis_sibling_guards.get();
        if guards[0].is_none() {
            return true;
        }
        app.sibling_guards_match(guards)
    }
}

/// O(1) cached `store_version("browser", "rune.sitePermissions")` gated on global `store::generation()`.
#[inline]
pub fn site_permissions_version(app: &dyn BrowserSurfaceHost) -> u64 {
    let cache = &app.browser_untracked().visibility.cache.site_perms_store_gen;
    let store_gen = app.store_generation();
    if let Some((cached_gen, cached_ver)) = cache.get()
        && cached_gen == store_gen
    {
        return cached_ver;
    }
    let ver = app.store_version("browser", "rune.sitePermissions");
    cache.set(Some((store_gen, ver)));
    ver
}

/// Effective `(cell_id, version)` for the window's `BrowserPane`, absorbing non-semantic
/// CDP dequeue/poll and viewport-sync version bumps that mutated zero visible UI or tab metadata.
#[inline]
pub fn effective_browser_cell(app: &dyn BrowserSurfaceHost) -> (u64, u64) {
    let (id, raw) = app.browser_cell();
    let slot = &app.browser_untracked().visibility.cache.effective_browser_ver;
    let (cid, last_raw, eff) = slot.get();
    if cid == id && last_raw == raw {
        (id, eff)
    } else {
        slot.set((id, raw, raw));
        (id, raw)
    }
}

/// Absorbs a `Tracked<BrowserPane>` version bump caused strictly by a non-semantic operation
/// (CDP-only `poll_slice` / `pop_cdp_event` / `clear_cdp_events`, or pure viewport bookkeeping),
/// preserving any earlier unabsorbed mutation between `last_raw` and `pre_ver`.
#[inline]
pub fn absorb_non_semantic_bump(app: &dyn BrowserSurfaceHost, pre_ver: u64, post_ver: u64) {
    if pre_ver == post_ver {
        return;
    }
    let id = app.browser_cell().0;
    let slot = &app.browser_untracked().visibility.cache.effective_browser_ver;
    let (cid, last_raw, eff) = slot.get();
    let base_eff = if cid == id && last_raw == pre_ver { eff } else { pre_ver };
    slot.set((id, post_ver, base_eff));
}

/// Absorbs a viewport-only `Tracked<BrowserPane>` bump and mirrors updated `laid_viewport`
/// entries into `pane_viewports` so `is_browser_poll_quiet` and future tab switches stay
/// current without waiting on a semantic `vis_stamp` miss.
#[inline]
pub(super) fn absorb_viewport_bump(app: &dyn BrowserSurfaceHost, pre_ver: u64, post_ver: u64) {
    absorb_non_semantic_bump(app, pre_ver, post_ver);
    if app.side_closing_active() {
        return;
    }
    let b = app.browser_untracked();
    if !matches!(b.visibility.slide, super::poll::CloseSlide::Idle) {
        return;
    }
    let super::poll::PaneTrack::Observed { visible_panes, .. } = &b.visibility.track else {
        return;
    };
    let host = &b.host;
    let host_vis = host.visible_tabs();
    let mut vps = b.visibility.pane_viewports.get();
    let mut updated = false;
    for &(p, id) in visible_panes {
        let slot = super::poll::pane_index(p);
        if host_vis.contains(&id)
            && let Some(vp) = host.tab(id).and_then(browser_pane::BrowserTab::laid_viewport)
            && vps[slot] != Some(vp)
        {
            vps[slot] = Some(vp);
            updated = true;
        }
    }
    if updated {
        b.visibility.pane_viewports.set(vps);
    }
}

#[inline]
fn core_stamp(app: &dyn BrowserSurfaceHost) -> CoreBrowserStamp {
    CoreBrowserStamp {
        browser: effective_browser_cell(app),
        host: app.core_host_cells(),
    }
}

pub(crate) fn vis_stamp(app: &dyn BrowserSurfaceHost) -> BrowserVisStamp {
    let browser = app.browser_untracked();
    BrowserVisStamp {
        core: core_stamp(app),
        panel_surfaces_gen: browser.visibility.cache.panel_surfaces_gen.get(),
        host: app.vis_host_cells(),
    }
}

pub(crate) fn openers_stamp(app: &dyn BrowserSurfaceHost) -> OpenersStamp {
    core_stamp(app)
}

fn transcript_busy_hash(app: &dyn BrowserRpcHost, busy_key: TranscriptBusyKey) -> u64 {
    let browser = app.browser_untracked();
    let cache = &browser.visibility.cache.residency_transcript_busy;
    let transcripts_cell = app.transcripts_cell();
    let host = &browser.host;
    let active_srv = app.active_server();
    let tab_inactive = |id: u64| host.tab(id).is_some_and(|t| t.residency().inactive_since().is_some());
    if let Some((prev_key, prev_t, prev_inactive, prev_hash)) = cache.get()
        && prev_key == busy_key
    {
        if prev_t == transcripts_cell {
            return prev_hash;
        }
        if !prev_inactive {
            cache.set(Some((busy_key, transcripts_cell, false, prev_hash)));
            return prev_hash;
        }
        if prev_t.0 == transcripts_cell.0
            && let Some(ids) = app.edited_transcript_sessions(transcripts_cell.0, prev_t.1, transcripts_cell.1)
        {
            let rpc = app.rpc_untracked();
            let touches_inactive = ids.iter().any(|&sid| {
                browser.tabs_for(active_srv, sid).is_some_and(|tids| tids.iter().copied().any(tab_inactive))
                    || rpc.has_wire_tab_for(active_srv, sid, tab_inactive)
            });
            if !touches_inactive {
                cache.set(Some((busy_key, transcripts_cell, true, prev_hash)));
                return prev_hash;
            }
        }
    }
    let any_inactive = host.tabs().iter().any(|t| t.residency().inactive_since().is_some());
    if !any_inactive {
        cache.set(Some((busy_key, transcripts_cell, false, 0)));
        return 0;
    }
    fn hash_one(v: impl Hash) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        v.hash(&mut h);
        h.finish()
    }
    let (mut owner_xor, mut owner_cnt) = (0u64, 0u32);
    for ((srv, sid), tids) in &browser.session_tabs {
        if tids.iter().copied().any(tab_inactive)
            && if srv == active_srv {
                app.session_busy(sid)
            } else {
                super::rpc::reconcile::session_busy_on(app, srv, sid)
                    || super::rpc::reconcile::parked_session_busy(app, srv, sid)
            }
        {
            owner_xor ^= hash_one((srv.as_str(), sid.as_str()));
            owner_cnt = owner_cnt.wrapping_add(1);
        }
    }
    let (rpc_xor, rpc_cnt) = app.rpc_untracked().busy_wire_summary(app, tab_inactive);
    let out = hash_one((owner_xor, owner_cnt, rpc_xor, rpc_cnt));
    cache.set(Some((busy_key, transcripts_cell, true, out)));
    out
}

pub(crate) fn residency_wake_stamp(app: &dyn BrowserRpcHost, connected: bool) -> ResidencyWakeStamp {
    let cells = app.residency_host_cells();
    let busy_key = TranscriptBusyKey {
        browser: effective_browser_cell(app),
        rpc: app.rpc_cell(),
        stops: cells.stops,
        running: cells.running,
        inboxes: cells.inboxes,
        starts: cells.starts,
        source: cells.source,
        unsent: cells.unsent,
        parked_rpc: cells.parked_rpc,
    };
    ResidencyWakeStamp {
        busy_key,
        transcript_busy_hash: transcript_busy_hash(app, busy_key),
        pending: cells.pending,
        sessions: cells.sessions,
        connected,
    }
}

pub fn browser_version_stamp(app: &dyn BrowserSurfaceHost, github_pr_gen: u64, browser_editor_focused: bool) -> BrowserVersionStamp {
    let browser = app.browser_untracked();
    let (embeds, composer_focused) = app.version_host_stamp();
    let flags = u8::from(composer_focused) | (u8::from(browser_editor_focused) << 1);
    BrowserVersionStamp {
        core: core_stamp(app),
        status_seq: browser.host.status_seq(),
        icons_finished: browser.app_icons.finished(),
        icons_sources_gen: browser.app_icons.sources.generation(),
        cookies_counted: browser.cookies.counted(),
        github_pr_gen,
        embeds,
        prompts: app.prompts_cell(),
        flags,
    }
}

/// O(1) quiescent fast exit at the top of `plugin_host::native::browser::poll`: returns `true`
/// when the browser engine is quiet (disconnected or connected with live tabs), zero pending
/// queues/overlays/devtools/cookie jobs/extension events/previews exist, settled visibility,
/// openers, prompt-UI, viewport, focus, and residency stamps match, and `poll_wake` already
/// covers the earliest pending deadline.
pub fn is_browser_poll_quiet(app: &dyn BrowserRpcHost, now: Instant, now_clock: f64) -> bool {
    let b = app.browser_untracked();
    let host = &b.host;
    let (quiet, connected, ready) = host.quiet_snapshot(now);
    if !quiet
        || !b.devtools.is_empty()
        || !b.cookies.is_idle()
        || (app.persists() && b.cookies.needs_migration_start(connected, ready, host.engine_cookies()))
        || (connected && ready && host.engine_cookies() && b.cookies.has_disk_count_active())
        || b.app_icons.has_landed()
        || super::preview::has_pending_preview_work(app, b)
        || host.has_preview_fetches()
        || !matches!(b.overlay.state, super::comment::Overlay::Idle)
        || !b.overlay.describe.is_idle()
        || !b.active_app_reviews.borrow().is_empty()
        || !matches!(b.visibility.slide, super::poll::CloseSlide::Idle)
    {
        return false;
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
    {
        return false;
    }
    if b.site_permissions_version != site_permissions_version(app) {
        return false;
    }
    if app.extensions_untracked().has_pending_apply()
        || host.extension_notifications_enabled()
            != Some(app.extension_notifications_allowed())
        || app.has_extension_notifications()
    {
        return false;
    }
    if app.side_closing_active() || !app.all_embeds_empty()
    {
        return false;
    }
    // With no tabs and no rendered `ui.browserSurface` entries, skip `vis_stamp` (~20 tracked
    // reads, plugin `RefCell` borrow, updater/i18n/store) and `openers_stamp` once stale tab,
    // unseen, unnamed-opener, audio, prompt, and wake state are drained. Opening the first tab
    // bumps `BrowserPane` (and mounting a panel surface clears `vis_stamp`) and leaves this path.
    if host.tabs().is_empty() && b.panel_surfaces.borrow().is_empty() {
        let track_empty = match &b.visibility.track {
            super::poll::PaneTrack::Unobserved => true,
            super::poll::PaneTrack::Observed { visible, visible_panes, .. } => {
                visible.is_empty() && visible_panes.is_empty()
            }
        };
        return track_empty
            && b.unseen_tabs.is_empty()
            && host.visible_tabs().is_empty()
            && b.visibility.occluded_pane_tabs.is_empty()
            && !b.openers.needs_sync_unnamed(host)
            && b.audio_prefs_gen == Some(app.store_generation())
            && app.heard_stamp_untracked()
                == super::audio::EMPTY_HEARD_STAMP
            && empty_prompts_and_wake_settled(app, b, now_clock, host.filter_gate_deadline());
    }
    let vis = vis_stamp(app);
    if !b.visibility.cache.vis_stamp_matches(app, vis)
        || b.visibility.cache.openers_stamp.get() != Some(vis.core)
    {
        return false;
    }
    let hard_hidden = super::poll::is_browser_hard_hidden(app);
    if !b.unseen_tabs.is_empty() {
        let unseen_quiet = if hard_hidden {
            b.visibility.cache.unseen_stamp.get() == Some(vis)
        } else {
            b.panel_surfaces.borrow().is_empty()
                && matches!(
                    &b.visibility.track,
                    super::poll::PaneTrack::Observed { visible, .. }
                        if !b.unseen_tabs.iter().any(|&id| host.tab(id).is_none() || visible.contains(&id))
                )
        };
        if !unseen_quiet {
            return false;
        }
    }
    let filter_wake = host.filter_gate_deadline();
    if host.tabs().is_empty() {
        return empty_prompts_and_wake_settled(app, b, now_clock, filter_wake);
    }
    is_live_tabs_poll_quiet(app, b, now, now_clock, connected, hard_hidden, filter_wake)
}

#[inline]
fn empty_prompts_and_wake_settled(
    app: &dyn BrowserSurfaceHost,
    b: &super::BrowserPane,
    now_clock: f64,
    filter_wake: Option<Instant>,
) -> bool {
    let prompts = app.prompts_untracked();
    prompts.visible_tab.is_none()
        && prompts.dialog_target.is_none()
        && prompts.auth_target.is_none()
        && prompts.perm_target.is_none()
        && prompts.forms_empty()
        && b.visibility.poll_wake.get().is_settled(now_clock, filter_wake)
}

fn is_live_tabs_poll_quiet(
    app: &dyn BrowserRpcHost,
    b: &super::BrowserPane,
    now: Instant,
    now_clock: f64,
    connected: bool,
    hard_hidden: bool,
    filter_wake: Option<Instant>,
) -> bool {
    let host = &b.host;
    let super::poll::PaneTrack::Observed { visible, visible_panes, .. } = &b.visibility.track else {
        return false;
    };
    let host_vis = host.visible_tabs();
    let vps = b.visibility.pane_viewports.get();
    for &(p, id) in visible_panes {
        if host_vis.contains(&id)
            && let Some(vp) = host.tab(id).and_then(browser_pane::BrowserTab::laid_viewport)
            && vps[super::poll::pane_index(p)] != Some(vp)
        {
            return false;
        }
    }
    if visible.iter().any(|&id| host.tab(id).is_some_and(|t| t.residency().is_hibernated())) {
        return false;
    }
    let prompt_tab_id = super::prompts::active_open_browser_tab_id(app);
    let prompts = app.prompts_untracked();
    if prompts.visible_tab != prompt_tab_id {
        return false;
    }
    let (dialog_key, auth_key, perm_key) =
        match prompt_tab_id.and_then(|id| host.tab(id).map(|t| (id, t))) {
            Some((id, t)) => (
                t.prompts.dialog.open().map(|d| (id, d.id)),
                t.prompts.auth.active().map(|c| (id, c.challenge.id)),
                t.prompts.permission.active().map(|q| (id, q.request.id)),
            ),
            None => (None, None, None),
        };
    if prompts.dialog_target != dialog_key
        || prompts.auth_target != auth_key
        || prompts.perm_target != perm_key
        || prompts.has_unsynced_visible_forms(host)
    {
        return false;
    }
    if !hard_hidden
        && let Some(focus_id) = prompt_tab_id
        && host.tab(focus_id).is_some()
        && host.focused_tab_id() != Some(focus_id)
    {
        return false;
    }
    let (prompts_need_tick, prompts_wake) = host.prompt_tick_or_wake(now);
    if prompts_need_tick {
        return false;
    }
    let (viewports_need_sync, viewport_wake) = host.drawn_viewport_poll_or_wake(now);
    if viewports_need_sync {
        return false;
    }
    let residency_wake = if (connected && host.engine_tab_hibernation()) || host.has_retained_hidden_surfaces() {
        let stamp = residency_wake_stamp(app, connected);
        match b.visibility.cache.residency_wake.get() {
            Some((prev, wake)) if prev == stamp && wake.is_none_or(|at| now < at) => wake,
            _ => return false,
        }
    } else {
        None
    };
    let earliest = [prompts_wake, filter_wake, residency_wake, viewport_wake].into_iter().flatten().min();
    b.visibility.poll_wake.get().is_settled(now_clock, earliest)
}

/// Reconciles visible browser tab viewports whose quiet `drawn_rect_into` has rested under
/// `Feedback::Quiet`, without bumping `Tracked` while idle or mid-spring.
pub(super) fn reconcile_drawn_viewports(app: &mut dyn BrowserSurfaceHost, now: Instant) {
    if app.browser_untracked().host.drawn_viewport_poll_or_wake(now).0 {
        let pre_ver = app.browser_cell().1;
        let synced = app.browser_mut().host.reconcile_drawn_viewports(now);
        let post_ver = app.browser_cell().1;
        if synced {
            absorb_viewport_bump(&*app, pre_ver, post_ver);
        } else {
            absorb_non_semantic_bump(&*app, pre_ver, post_ver);
        }
    }
}
