//! Desktop-only host adapter implementing [`TickCadenceHost`] for [`App`], owning the `NOW_MINUTE`
//! and `NOW_SECOND` kernel slots, and preserving concrete `App` entrypoints for `tick_cadence`.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
mod browser;
mod cert;
mod fast_exit;

pub(crate) use fast_exit::{FastExitState, try_certify_fast_exit, try_fast_exit};

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_feature_tick_cadence::background::BgUiStamp;
use opencode_feature_tick_cadence::browser::BrowserDormancy;
use opencode_feature_tick_cadence::cadence::IdleActivity;
use opencode_feature_tick_cadence::cert::{
    self as core_cert, CadenceCertKey, HistoryKey, PreambleCache, ScaleKey,
};
use opencode_feature_tick_cadence::host::{BgPlanStatus, HostEpochs, TickCadenceHost, WakerTarget};
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_tick_cadence::host::{BrowserProbeMode, BrowserProbeOutcome};
use opencode_feature_tick_cadence::inputs::{QuietStamp, SlashPollStamp, str_hash};
use opencode_feature_tick_cadence::rpc::{
    LINE_REVEAL_EARLY_WAKE_GUARD, LINE_REVEAL_MAX_ARMED_SPAN, LineRevealStamp, hash_pair,
};
use opencode_feature_tick_cadence::second_clock::SecondClock;
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_tick_cadence::skip_flags::SKIP_DIAG_VIEWER_QUIET;
use opencode_feature_tick_cadence::skip_flags::{
    self, SKIP_DROPZONE_QUIET, SKIP_FILES_QUIET, SKIP_HISTORY_QUIET, SKIP_LAUNCH_QUIET,
    SKIP_LAYOUT_QUIET, SKIP_PANELS_QUIET, SKIP_PLUGINS_QUIET, SKIP_POPUP_QUIET,
    SKIP_TERMINAL_QUIET,
};
use opencode_feature_tick_cadence::timeline::{TimelineQuietInput, TimelineStamp};
use opencode_kernel::{Slot, StateSlots};
use rune::{Tracked, Tx};

use crate::App;

pub(crate) static NOW_MINUTE: Slot<Option<i64>> = Slot::new();
pub(crate) static NOW_SECOND: Slot<SecondClock> = Slot::new();

impl App {
    /// Wall clock floored to the current minute (epoch ms), tracked on `NOW_MINUTE` so relative-age
    /// labels in `"sidebar-contents"` and `"timeline-fade"` rebuild once a minute instead of 60 Hz.
    pub(crate) fn now_minute_ms(&self) -> i64 {
        match *self.kernel.slots.get(&NOW_MINUTE) {
            Some(min) => min * 60_000,
            None => self.now_ms.div_euclid(60_000) * 60_000,
        }
    }

    /// Wall clock floored to the current second (epoch ms), tracked on `NOW_SECOND` for 1 Hz
    /// countdowns and elapsed labels. Reading arms 1 Hz updates until no rendered region reads it;
    /// this read schedules no wakes.
    pub(crate) fn now_second_ms(&self) -> i64 {
        self.kernel
            .slots
            .get(&NOW_SECOND)
            .read_second_ms(|| self.now_ms.div_euclid(1_000))
    }
}

/// Advances `NOW_MINUTE` independently and bumps `NOW_SECOND` only when a visible region has
/// subscribed to 1 Hz updates. Returns `true` when `NOW_SECOND` published a new second.
fn advance_second_clocks(s: &mut App, now_ms: i64) -> bool {
    let sec = now_ms.div_euclid(1_000);
    let min = sec.div_euclid(60);
    if *s.kernel.slots.untracked(&NOW_MINUTE) != Some(min) {
        *s.kernel.slots.get_mut(&NOW_MINUTE) = Some(min);
    }
    let update = s.kernel.slots.untracked(&NOW_SECOND).plan_advance(sec);
    if let Some(update) = update {
        s.kernel.slots.get_mut(&NOW_SECOND).apply(update);
        update.published()
    } else {
        false
    }
}

#[inline]
pub(crate) fn ensure_wrapped_inbox_wake(
    cache: &mut PreambleCache,
    s: &mut App,
    parked_wake_seq: &Arc<AtomicU64>,
) {
    core_cert::ensure_wrapped_inbox_wake(cache, s, parked_wake_seq);
}

#[inline]
pub(crate) fn wakers_current(cache: PreambleCache, s: &App) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    let browser_ver = Tracked::version(&s.workspace_panes.browser);
    #[cfg(target_arch = "wasm32")]
    let browser_ver = 0;
    cache.wakers_current(Tracked::version(&s.launch), browser_ver)
}

#[inline]
pub(crate) fn sync_preamble(cache: &mut PreambleCache, s: &mut App, now: f64, tx: &Tx) -> bool {
    cache.sync_without_wakers(s, now, tx)
}

#[inline]
pub(crate) fn run_preamble(
    cache: &mut PreambleCache,
    s: &mut App,
    now: f64,
    tx: &Tx,
    parked_wake_seq: &Arc<AtomicU64>,
    host_inbox_mail_seq: &Arc<AtomicU64>,
) -> bool {
    core_cert::run_preamble(cache, s, now, tx, parked_wake_seq, host_inbox_mail_seq)
}

#[inline]
pub(crate) fn should_skip_system(s: &App, flags: u64, mask: u64) -> bool {
    skip_flags::should_skip_system(s, flags, mask)
}

#[inline]
fn slot_is<T: 'static>(
    slots: &StateSlots,
    slot: &'static Slot<T>,
    pred: impl FnOnce(&T) -> bool,
) -> bool {
    slots.try_untracked(slot).is_some_and(pred)
}

#[inline]
fn slot_ver<T: 'static>(slots: &StateSlots, slot: &'static Slot<T>) -> u64 {
    slots.try_tracked(slot).map_or(0, Tracked::version)
}

/// Samples untracked live activity across modals, pickers, and optional surfaces (zero alloc).
fn capture_idle_activity(s: &App) -> IdleActivity {
    let sl = &s.kernel.slots;
    let route = Tracked::untracked(&s.route);
    let on_home = *route == crate::Route::Home;
    let on_draft = matches!(*route, crate::Route::Draft(_));
    IdleActivity {
        settings: s.settings_open()
            || crate::settings::split_needs_poll(s)
            || slot_is(sl, &crate::settings::SETTINGS_PAGES, |sp| {
                sp.has_background_work()
            }),
        switcher: {
            let active = on_home
                || slot_is(sl, &crate::switcher::SWITCHER, |sw| sw.needs_poll())
                || s.session_search.has_pending_work();
            #[cfg(not(target_arch = "wasm32"))]
            { active || slot_is(sl, &crate::fulltext::FULLTEXT, |ft| !ft.is_idle()) }
            #[cfg(target_arch = "wasm32")]
            active
        },
        home: on_home
            || slot_is(sl, &crate::view::home::list::HOME_HOVER, |hh| {
                hh.is_scrolling()
            }),
        project_switcher: slot_is(sl, &crate::project_switcher::PROJECT_SWITCHER, |ps| {
            ps.is_open()
        }),
        // `workspace_tools.branch_picker` also runs `ensure_draft_worktrees()` on `Route::Draft(_)`.
        branch_picker: on_draft
            || slot_is(sl, &crate::new_worktree::NEW_WORKTREE, |nw| {
                nw.picker.needs_poll()
            }),
        mentions: slot_is(sl, &crate::suggestions::SUGGEST, |sg| {
            sg.state.context().is_some()
        }) || slot_is(sl, &crate::mentions::MENTIONS, |m| !m.is_idle()),
        find: slot_is(sl, &crate::find::FIND, |f| f.is_open()),
        model_picker: s.composer_ext.pickers.open() == Some(crate::pickers::Kind::Model),
        dictation: crate::dictation::needs_poll(s),
        #[cfg(not(target_arch = "wasm32"))]
        egg: slot_is(sl, &crate::egg::EGG, |e| e.live.is_some()) || crate::egg::sound::capturing(),
        #[cfg(target_arch = "wasm32")]
        egg: false,
        hover_prefetch: slot_is(sl, &crate::session::pages::HOVER_PREFETCH, |hp| {
            hp.is_pending()
        }),
    }
}

/// True when `files.poll` has active syntax highlighting, PDF previews, reads, tree work, videos,
/// or decodes that should not defer on `PollMode::Quiet` ticks (never scanned on `Full` ticks).
fn files_has_pending_work(s: &App) -> bool {
    crate::files::split::split_needs_poll(s)
        || crate::surfaces::mcp_apps::has_pending_work(s)
        || crate::files::split::ready_module(s).is_some_and(|m| (m.has_pending_work)(s))
}

fn capture_quiet_stamp(s: &App, tx: &Tx) -> QuietStamp {
    let sl = &s.kernel.slots;
    let sess = crate::session_cost::sessions_structural_version(s);
    let side = crate::panels::structural_version(s);
    let flags = u8::from(s.settings_open())
        | (u8::from(s.plugins.window_blurred.get()) << 1)
        | (u8::from(s.narrow()) << 2)
        | (u8::from(tx.window_visible()) << 3)
        | (u8::from(s.active_renderer().is_cpu()) << 4)
        | ((rune::RenderTier::encode_opt(s.render_tier()) & 0b11) << 5)
        | (u8::from(opencode_ui::style::permanent_cpu_canvas()) << 7);
    QuietStamp {
        cells: [
            Tracked::version(&s.route),
            Tracked::version(&s.tabs),
            Tracked::version(&s.popup),
            Tracked::version(&s.composer),
            Tracked::version(&s.settings),
            Tracked::version(&s.layout) ^ str_hash(Some(s.narrow_view())).rotate_left(11),
            Tracked::version(&s.plugins),
            Tracked::version(&s.running),
            Tracked::version(&s.inboxes),
            Tracked::version(&s.pending),
            Tracked::version(&s.requests),
            Tracked::version(&s.gestures.tab_preview)
                ^ crate::view::tab_preview::wake_epoch(s).rotate_left(19),
        ],
        slots: [
            slot_ver(sl, &crate::switcher::SWITCHER),
            slot_ver(sl, &crate::home_search::HOME_SEARCH),
            slot_ver(sl, &crate::new_worktree::NEW_WORKTREE),
            slot_ver(sl, &crate::find::FIND),
            slot_ver(sl, &crate::mentions::MENTIONS),
            slot_ver(sl, &crate::session_menu::MENUS),
            slot_ver(sl, &crate::tab_hints::TAB_HINTS),
            slot_ver(sl, &crate::tabs::sections::SECTIONS),
            slot_ver(sl, &crate::line_comments::LINE_COMMENTS),
            slot_ver(sl, &crate::quote::QUOTE),
            slot_ver(sl, &crate::project_switcher::PROJECT_SWITCHER)
                ^ slot_ver(sl, &crate::surfaces::mcp_apps::MCP_APPS).rotate_left(13),
        ],
        epochs: [
            s.checkout.version(),
            sess.0 ^ sess.1.rotate_left(17),
            side.0 ^ side.1.rotate_left(17),
            crate::plugin_host::epoch() ^ crate::plugin_host::contrib::epoch().rotate_left(23),
            str_hash(tx.focused()) ^ Tracked::version(&s.gestures.tab_drag).rotate_left(7),
        ],
        flags,
    }
}

/// Samples untracked inputs read by `composer_input.commands` and whether a fetch is in flight.
fn capture_slash_stamp(s: &App) -> (SlashPollStamp, bool) {
    let sl = &s.kernel.slots;
    let slash_open = sl
        .try_untracked(&crate::suggestions::SUGGEST)
        .is_some_and(|sg| sg.state.commands().is_some());
    let fetch_pending = sl
        .try_untracked(&crate::add_menu::ADD_MENU)
        .is_some_and(|am| am.slash.has_pending_fetch());
    let stamp = SlashPollStamp {
        route: Tracked::version(&s.route),
        tabs: Tracked::version(&s.tabs),
        default_dir: Tracked::version(&s.default_dir),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        checkout: s.checkout.version(),
        sessions: crate::session_cost::sessions_structural_version(s),
        add_menu: slot_ver(sl, &crate::add_menu::ADD_MENU),
        slash_open,
    };
    (stamp, fetch_pending)
}

#[inline]
pub(crate) fn capture_bg_ui_stamp(s: &App) -> BgUiStamp {
    let sl = &s.kernel.slots;
    BgUiStamp {
        parked_len: crate::servers::runtime::parked_count(s),
        checkout_ver: s.checkout.version(),
        runtime_ver: crate::servers::runtime::version(),
        servers_ver: crate::servers::version(),
        servers_health_ver: crate::servers::health::version(),
        settings_ver: Tracked::version(&s.settings),
        launch_ver: Tracked::version(&s.launch),
        route_ver: Tracked::version(&s.route),
        tabs_ver: Tracked::version(&s.tabs),
        layout_ver: Tracked::version(&s.layout),
        server_links_ver: Tracked::version(&s.services.server_links),
        session_states_ver: Tracked::version(&s.services.session_states),
        queue_ver: Tracked::version(&s.queue.starts)
            ^ Tracked::version(&s.inboxes).rotate_left(17)
            ^ Tracked::version(&s.pending).rotate_left(31)
            ^ Tracked::version(&s.requests).rotate_left(47),
        menus_ver: sl
            .try_tracked(&crate::session_menu::MENUS)
            .map_or(0, Tracked::version),
        menu_gens: (
            crate::session_menu::unread::current_generation(),
            crate::session_menu::preferences::current_generation(),
        ),
        permissions_ver: sl
            .try_tracked(&crate::permission::PERMISSION_SENT)
            .map_or(0, Tracked::version),
        project_sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
        sidebar_redraw: s.sidebar_inbox.state_untracked().redraw,
    }
}

#[inline]
fn bg_plan_status(s: &App, throttle: bool) -> BgPlanStatus {
    if !s.live() {
        return BgPlanStatus::NotLive;
    }
    if s.sidebar_inbox.state_untracked().redraw {
        return BgPlanStatus::Active;
    }
    if crate::servers::runtime::parked_count(s) == 0 {
        return BgPlanStatus::Empty;
    }
    if !throttle || crate::servers::runtime::has_waiting_server(s) {
        return BgPlanStatus::Active;
    }
    BgPlanStatus::CheckCadence
}

/// Captures `(stamp, next_wake_due)` for `"line_reveal.poll"` in strict O(1) time (zero scans,
/// zero allocations, direct `Hold::next_wake_due()` read).
fn capture_line_reveal_stamp(s: &App, tx: &Tx) -> (LineRevealStamp, Option<f64>) {
    let drip_enabled = session_view::experiments::drip(Tracked::untracked(&s.diag.knobs).as_ref());
    // Even without pacing, the watched view owns the boundary between restored and live ink.
    let visible = tx.window_visible() && session_view::TimelineHost::is_timeline_visible(s);
    let active_route = if visible {
        match Tracked::untracked(&s.route) {
            crate::Route::Session { server, id }
                if !Tracked::untracked(&s.timeline_fx.ends).is_far_untracked(id) =>
            {
                Some((server.as_str(), id.as_str()))
            }
            _ => None,
        }
    } else {
        None
    };
    let next_due = Tracked::untracked(&s.timeline_fx.line_hold).next_wake_due();
    let line_hold_ver = Tracked::version(&s.timeline_fx.line_hold);
    let Some((srv, sid)) = active_route else {
        return (
            LineRevealStamp {
                watched_sid_hash: 0,
                transcript: (0, 0),
                expanded: (0, 0),
                line_hold_ver,
                liveness: [0; 8],
                flags: u8::from(drip_enabled),
            },
            next_due,
        );
    };
    let has_transcript = Tracked::untracked(&s.transcripts).contains_key(sid);
    let reduced_motion = *Tracked::untracked(&s.appearance_state.reduced_motion);
    let sw_reduced = session_view::TimelineHost::software_decorative_reduced(s);
    let lineage = crate::session_cost::sessions_lineage_version(s);
    let expanded = Tracked::untracked(&s.timeline_fx.expanded).session_stamp(sid);
    let detail = s.settings.timeline_detail;
    let thinking_shows = session_view::turns::live_thinking_shows(&detail);
    let thinking_expanded = detail.expanded(session_view::detail::Category::Thinking);
    let flags = u8::from(drip_enabled)
        | (u8::from(has_transcript) << 1)
        | (u8::from(reduced_motion) << 2)
        | (u8::from(sw_reduced) << 3)
        | (u8::from(thinking_shows) << 4)
        | (u8::from(thinking_expanded) << 5);
    let stamp = LineRevealStamp {
        watched_sid_hash: hash_pair(srv, sid),
        transcript: (Tracked::id(&s.transcripts), s.own_transcript_version(sid)),
        expanded,
        line_hold_ver,
        liveness: [
            Tracked::version(&s.running),
            Tracked::version(&s.stops),
            Tracked::version(&s.inboxes),
            Tracked::version(&s.pending),
            Tracked::version(&s.requests),
            Tracked::version(&s.queue.starts),
            Tracked::version(&s.unsent),
            lineage.0 ^ lineage.1.rotate_left(17),
        ],
        flags,
    };
    (stamp, next_due)
}

/// Samples untracked per-frame timeline animation/timer predicates (`line_hold` due wake,
/// `expanded` due fold/tail timer, `working` timers/handoff, `agent_rows` due timer, media
/// lightbox/playback, projection climb, splash, shell timers) plus active-session-scoped
/// structural versions so between-token and background-subagent frames settle immediately into
/// `Quiet` while any active-session mutation or due timer wakes in `0 ms`.
fn capture_timeline_quiet_input(s: &App, now: f64) -> TimelineQuietInput {
    let working = Tracked::untracked(&s.timeline_fx.working);
    working.sync_knobs_version(
        (Tracked::id(&s.diag.knobs), Tracked::version(&s.diag.knobs)),
        Tracked::untracked(&s.diag.knobs).as_ref(),
    );
    let store = Tracked::untracked(&s.composer_ext.attach.store);
    let now_ms = *s.now_ms;
    let shells_busy = s
        .kernel
        .slots
        .try_untracked(&crate::subagents::SHELLS)
        .is_some_and(|sh| !sh.timers_quiet(now_ms, now));
    let splash_active = s
        .kernel
        .slots
        .try_untracked(&crate::view::splash::SPLASH)
        .is_some_and(|sp| !sp.is_revealed());
    let active_sid = match Tracked::untracked(&s.route) {
        crate::Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    };
    let displayed_sid = active_sid.and_then(|id| {
        match Tracked::untracked(&s.opening)
            .as_ref()
            .filter(|o| o.id == id && !o.loading())
        {
            Some(o) => match &o.from {
                crate::Route::Session { id: from, .. } => Some(from.as_str()),
                _ => None,
            },
            None => Some(id),
        }
    });
    let agent_rows_due = s
        .kernel
        .slots
        .try_untracked(&crate::agent_rows::AGENT_ROWS)
        .is_some_and(|ar| ar.has_due_timer(now));
    let todos_filling = s
        .kernel
        .slots
        .try_untracked(&crate::todos::TODO_TICKS)
        .is_some_and(|t| t.has_active_fills(now));
    let line_hold_due = Tracked::untracked(&s.timeline_fx.line_hold)
        .next_wake_due()
        .is_some_and(|due| {
            now + LINE_REVEAL_EARLY_WAKE_GUARD >= due || due - now > LINE_REVEAL_MAX_ARMED_SPAN
        });
    let disclosure_due = Tracked::untracked(&s.timeline_fx.expanded).has_due_timer(now);
    let busy = line_hold_due
        || disclosure_due
        || active_sid.is_some_and(|sid| working.settling_row_key(sid).is_some())
        || crate::working::has_due_timer(s, now)
        || crate::background::has_due_timer(s, now_ms)
        || agent_rows_due
        || todos_filling
        || store.viewing.is_some()
        || store.zoom.gliding()
        || store.has_active_playback()
        || session_view::timeline::projection_climbing()
        || splash_active
        || shells_busy;
    let transcript_cell = Tracked::id(&s.transcripts);
    let session_signal = s
        .transcript_edits
        .session_signal_version(transcript_cell, Tracked::version(&s.transcripts));
    let displayed_transcript = displayed_sid.map_or(0, |sid| s.own_transcript_version(sid));
    let active_summary = match (active_sid, displayed_sid) {
        (Some(a), Some(d)) if a == d => s.own_transcript_summary_version(a),
        (Some(a), _) => {
            s.own_transcript_version(a) ^ s.own_transcript_summary_version(a).rotate_left(19)
        }
        (None, _) => 0,
    };
    let lineage = crate::session_cost::sessions_lineage_version(s);
    let live_ops = Tracked::version(&s.running)
        ^ Tracked::version(&s.pending).rotate_left(13)
        ^ Tracked::version(&s.requests).rotate_left(29)
        ^ Tracked::version(&s.inboxes).rotate_left(47);
    let stamp = TimelineStamp {
        transcript_cell,
        displayed_transcript,
        active_summary,
        session_signal,
        sessions_lineage: lineage.0 ^ lineage.1.rotate_left(17),
        working: Tracked::version(&s.timeline_fx.working),
        line_hold: Tracked::version(&s.timeline_fx.line_hold),
        expanded: Tracked::version(&s.timeline_fx.expanded),
        media_store: Tracked::version(&s.composer_ext.attach.store),
        route: Tracked::version(&s.route) ^ Tracked::version(&s.opening).rotate_left(19),
        live_ops,
    };
    TimelineQuietInput { busy, stamp }
}

/// Evaluates narrow untracked quiet-mode predicates (called on `PollMode::{Quiet, Drag, SameFrame}` ticks,
/// never on `Full` ticks) so idle background subsystems step down to `12.5 Hz` during pure
/// scrolling while any active animation, turn, lightbox, popup, terminal output, or overlay runs
/// at full frame rate.
fn quiet_extra_skip_mask(s: &App, now: f64, tx: &Tx) -> u64 {
    let sl = &s.kernel.slots;
    let mut mask = 0u64;
    if !files_has_pending_work(s) {
        mask |= SKIP_FILES_QUIET;
    }
    let side_quiet = sl.try_untracked(&crate::panels::SIDE).is_none_or(|side| {
        side.closing.session().is_none()
            && matches!(side.empty_span, crate::panels::EmptySpan::Outside)
    });
    if side_quiet {
        mask |= SKIP_PANELS_QUIET;
    }
    if crate::terminal::split::is_quiet(s) {
        mask |= SKIP_TERMINAL_QUIET;
    }
    if !matches!(
        Tracked::untracked(s.composer_ext.attach.queue_tracked()).drop,
        crate::dropzone::Dropzone::Landed | crate::dropzone::Dropzone::Leaving { .. }
    ) {
        mask |= SKIP_DROPZONE_QUIET;
    }
    let history_quiet = sl
        .try_untracked(&crate::message_nav::MESSAGE_NAV)
        .is_none_or(|m| matches!(m.cursor, crate::message_nav::Cursor::None))
        && sl
            .try_untracked(&crate::message_nav::JUMP)
            .is_none_or(|j| !j.open())
        && sl
            .try_untracked(&crate::fork::FORK)
            .is_none_or(|f| !f.is_open() && f.forking_session().is_none());
    if history_quiet {
        mask |= SKIP_HISTORY_QUIET;
    }
    if !crate::launch::onboarding::is_pending() {
        mask |= SKIP_LAUNCH_QUIET;
    }
    let layout_quiet = matches!(
        Tracked::untracked(&s.layout).motion,
        crate::layout_state::LayoutMotionState::AtRest(_)
    ) && (*Tracked::untracked(&s.sidebar_open)
        || (sl
            .try_untracked(&crate::layout_state::PEEK)
            .is_none_or(|p| p.due().is_none())
            && sl
                .try_untracked(&crate::layout_state::PEEK_INPUT)
                .is_none_or(|pi| pi.queued.borrow().is_empty())));
    if layout_quiet {
        mask |= SKIP_LAYOUT_QUIET;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !s.kernel.overlays.contains(crate::diag_viewer::OVERLAY_ID) {
        mask |= SKIP_DIAG_VIEWER_QUIET;
    }
    if !Tracked::untracked(&s.popup).is_open() {
        mask |= SKIP_POPUP_QUIET;
    }
    if crate::plugin_host::runtime::poll_state::is_plugins_quiescent(s, now, tx) {
        mask |= SKIP_PLUGINS_QUIET;
    }
    mask
}

impl TickCadenceHost for App {
    fn capture_idle_activity(&self) -> IdleActivity {
        capture_idle_activity(self)
    }

    fn capture_bg_ui_stamp(&self) -> BgUiStamp {
        capture_bg_ui_stamp(self)
    }

    fn bg_plan_status(&self, throttle: bool) -> BgPlanStatus {
        bg_plan_status(self, throttle)
    }

    fn capture_quiet_stamp(&self, tx: &Tx) -> QuietStamp {
        capture_quiet_stamp(self, tx)
    }

    fn capture_slash_stamp(&self) -> (SlashPollStamp, bool) {
        capture_slash_stamp(self)
    }

    fn capture_line_reveal_stamp(&self, tx: &Tx) -> (LineRevealStamp, Option<f64>) {
        capture_line_reveal_stamp(self, tx)
    }

    fn capture_timeline_quiet_input(&self, now: f64) -> TimelineQuietInput {
        capture_timeline_quiet_input(self, now)
    }

    fn quiet_extra_skip_mask(&self, now: f64, tx: &Tx) -> u64 {
        quiet_extra_skip_mask(self, now, tx)
    }

    fn can_skip_servers_runtime(&self) -> bool {
        !Tracked::untracked(&self.launch).has_waiting()
            && !crate::servers::runtime::has_unconsumed_sidecar_publication()
    }

    fn is_nav_idle(&self) -> bool {
        crate::tabs::navigation::is_idle(self)
    }

    fn is_rune_mcp_quiet_settled(&self, now: f64, full_mode: bool, input_waiting: bool) -> bool {
        crate::rune_mcp::is_quiet_settled(self, now, full_mode, input_waiting)
    }

    fn host_epochs(&self) -> HostEpochs {
        let plugins = Tracked::untracked(&self.plugins);
        HostEpochs {
            plugin_epoch: crate::plugin_host::epoch(),
            contrib_epoch: crate::plugin_host::contrib::epoch(),
            wake_seq: plugins.wake_seq.load(Ordering::Acquire),
            media_wake_seq: plugins.media_wake_seq.load(Ordering::Acquire),
        }
    }

    fn plugin_epochs_changed(&self, plugin_epoch: u64, contrib_epoch: u64) -> bool {
        crate::plugin_host::epoch() != plugin_epoch
            || crate::plugin_host::contrib::epoch() != contrib_epoch
    }

    fn capture_cert_key(
        &self,
        tx: &Tx,
        host_inbox_mail_seq: u64,
        parked_wake_seq: u64,
        dormancy: BrowserDormancy,
    ) -> CadenceCertKey {
        cert::capture_cert_key(self, tx, host_inbox_mail_seq, parked_wake_seq, dormancy)
    }

    fn cert_queues_clean(&self, tx: &Tx, skip_mask: u64) -> bool {
        cert::cert_queues_clean(self, tx, skip_mask)
    }

    fn cert_host_next_due(
        &self,
        skip_mask: u64,
        now: f64,
        window_end: f64,
        next_due: f64,
        input_waiting: bool,
    ) -> Option<f64> {
        cert::cert_host_next_due(self, skip_mask, now, window_end, next_due, input_waiting)
    }

    fn ensure_wrapped_waker(
        &mut self,
        target: WakerTarget,
        prev: (usize, u64),
        seq: &Arc<AtomicU64>,
    ) -> (usize, u64) {
        cert::ensure_wrapped_waker(self, target, prev, seq)
    }

    fn sync_preamble(
        &mut self,
        now: f64,
        tx: &Tx,
        scale: &mut Option<(ScaleKey, f32)>,
        history: &mut Option<HistoryKey>,
        last_clock_sec: &mut Option<i64>,
    ) -> bool {
        cert::sync_preamble(self, now, tx, scale, history, last_clock_sec)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn probe_browser(&self, now_clock: f64, mode: BrowserProbeMode) -> BrowserProbeOutcome {
        browser::probe_browser(self, now_clock, mode)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_browser_rpc_quiet_settled(&self, browser_dormant: bool) -> bool {
        browser::is_browser_rpc_quiet_settled(self, browser_dormant)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn has_same_tick_browser_events(&self) -> bool {
        browser::has_same_tick_browser_events(self)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn has_pending_updater_wake(&self) -> bool {
        crate::updater::has_pending_wake()
    }
}
