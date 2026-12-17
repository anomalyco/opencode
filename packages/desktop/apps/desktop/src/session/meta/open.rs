use opencode_kit::client::Request;
use rune::Tx;

use crate::pickers::PickerHost as _;
use crate::tabs::Tab;
use crate::{App, Route, Source, flag};

/// How [`App::open_with`] commits motion on the frame a route switches to a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenCommit { Settle, KeepMotion }

/// Whether an open came from a fresh click/tap (`Immediate`) or a held-key navigation repeat
/// (`RapidRepeat`), which switches the visible route and timeline immediately while coalescing
/// invisible background HTTP/RPC fan-out until repeats settle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenMode { Immediate, RapidRepeat }

/// Whether [`crate::plugin_host::native::diff::prepare_route`] still needs to run on settle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffPrefetch { Deferred, AlreadyPrepared }

/// Whether boot-preview hydration and [`App::open_page`] still need to run on settle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageLoad { Deferred, Done }

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SideEffectsTarget {
    Session { server: opencode_kit::servers::ServerKey, session: String, diff: DiffPrefetch, page: PageLoad },
    Draft { server: opencode_kit::servers::ServerKey, id: String },
}

/// Delay after the last held-key repeat before firing deferred background HTTP/RPC fan-out.
const ROUTE_SIDE_EFFECTS_DELAY_SECS: f64 = 0.10;
/// Sub-millisecond float tolerance when checking whether the settle deadline is due.
const ROUTE_SIDE_EFFECTS_DUE_EPS_SECS: f64 = 1e-4;
/// Replaceable, cancellable per-window wake key for settled route side effects (`"rt_sidef"`).
const ROUTE_SIDE_EFFECTS_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7274_5f73_6964_6566);

/// Explicit state machine deferring and coalescing non-visual background route side effects
/// across all live route transitions (sessions with or without `requests`, starting sessions,
/// and drafts):
/// - `ArmedImmediate` defers `OpenMode::Immediate` non-visual fan-out until the tick after the
///   switched tab's frame presents (`tx.wake_after(Duration::ZERO)`), keeping click-handler
///   latency free of background RPCs while preserving synchronous fixture/headless execution.
/// - `Armed` coalesces held-key tab-switching repeats (`OpenMode::RapidRepeat`) until repeats
///   settle after [`ROUTE_SIDE_EFFECTS_DELAY_SECS`].
#[derive(Default)]
pub(crate) enum PendingRouteSideEffects {
    #[default]
    Idle,
    ArmedImmediate { target: SideEffectsTarget, armed_at: f64, armed_view_run: u64 },
    Armed { target: SideEffectsTarget, settle_at: f64 },
}

enum SideEffectsEvent {
    ArmImmediate { target: SideEffectsTarget, now: f64, view_run: u64 },
    Arm { target: SideEffectsTarget, now: f64 },
    Poll { now: f64, view_run: u64, route_matches: bool },
    Cancel,
}

enum SideEffectsEffect {
    None,
    WakeAt(f64),
    WakeNextTick,
    CancelWake,
    Run { target: SideEffectsTarget, mark_seen: bool },
}

fn is_due(now: f64, settle_at: f64) -> bool {
    !now.is_finite() || now + ROUTE_SIDE_EFFECTS_DUE_EPS_SECS >= settle_at
}

fn is_immediate_due(now: f64, armed_at: f64, view_run: u64, armed_view_run: u64) -> bool {
    view_run != armed_view_run || !now.is_finite() || !armed_at.is_finite() || now > armed_at
}

impl PendingRouteSideEffects {
    fn step(&mut self, event: SideEffectsEvent) -> SideEffectsEffect {
        match event {
            SideEffectsEvent::ArmImmediate { target, now, view_run } => {
                *self = Self::ArmedImmediate { target, armed_at: now, armed_view_run: view_run };
                SideEffectsEffect::WakeNextTick
            }
            SideEffectsEvent::Arm { target, now } => {
                let due = now
                    .is_finite()
                    .then(|| now.max(0.0) + ROUTE_SIDE_EFFECTS_DELAY_SECS)
                    .filter(|d| d.is_finite());
                match due {
                    Some(settle_at) => {
                        *self = Self::Armed { target, settle_at };
                        SideEffectsEffect::WakeAt(settle_at)
                    }
                    None => {
                        *self = Self::Idle;
                        SideEffectsEffect::Run { target, mark_seen: true }
                    }
                }
            }
            SideEffectsEvent::Poll { now, view_run, route_matches } => match self {
                Self::Idle => SideEffectsEffect::None,
                Self::Armed { .. } | Self::ArmedImmediate { .. } if !route_matches => {
                    *self = Self::Idle;
                    SideEffectsEffect::CancelWake
                }
                Self::ArmedImmediate { armed_at, armed_view_run, .. }
                    if is_immediate_due(now, *armed_at, view_run, *armed_view_run) =>
                {
                    match std::mem::take(self) {
                        Self::ArmedImmediate { target, .. } => {
                            SideEffectsEffect::Run { target, mark_seen: false }
                        }
                        Self::Armed { .. } | Self::Idle => SideEffectsEffect::None,
                    }
                }
                Self::Armed { settle_at, .. } if is_due(now, *settle_at) => {
                    match std::mem::take(self) {
                        Self::Armed { target, .. } => {
                            SideEffectsEffect::Run { target, mark_seen: true }
                        }
                        Self::ArmedImmediate { .. } | Self::Idle => SideEffectsEffect::None,
                    }
                }
                Self::ArmedImmediate { .. } => SideEffectsEffect::WakeNextTick,
                Self::Armed { .. } => SideEffectsEffect::None,
            },
            SideEffectsEvent::Cancel => match std::mem::take(self) {
                Self::Armed { .. } | Self::ArmedImmediate { .. } => SideEffectsEffect::CancelWake,
                Self::Idle => SideEffectsEffect::None,
            },
        }
    }
}

pub(crate) static PENDING_SIDE_EFFECTS: opencode_kernel::Slot<PendingRouteSideEffects> =
    opencode_kernel::Slot::new();

fn route_matches_target(s: &App, target: &SideEffectsTarget) -> bool {
    let active = crate::servers::runtime::active(s);
    match (target, rune::Tracked::untracked(&s.route)) {
        (
            SideEffectsTarget::Session { server, session, .. },
            Route::Session { server: cur_server, id: cur_id },
        ) => cur_server == server && cur_server == active && cur_id == session,
        (SideEffectsTarget::Draft { server, id }, Route::Draft(cur_id)) => {
            server == active && cur_id == id
        }
        _ => false,
    }
}

fn apply_side_effects_effect(s: &mut App, effect: SideEffectsEffect, tx: &mut Tx) -> bool {
    match effect {
        SideEffectsEffect::None => false,
        SideEffectsEffect::WakeAt(due) => {
            tx.wake_at_key(ROUTE_SIDE_EFFECTS_WAKE_KEY, due);
            false
        }
        SideEffectsEffect::WakeNextTick => {
            tx.cancel_wake(ROUTE_SIDE_EFFECTS_WAKE_KEY);
            tx.wake_after(std::time::Duration::ZERO);
            false
        }
        SideEffectsEffect::CancelWake => {
            tx.cancel_wake(ROUTE_SIDE_EFFECTS_WAKE_KEY);
            false
        }
        SideEffectsEffect::Run { target, mark_seen } => {
            tx.cancel_wake(ROUTE_SIDE_EFFECTS_WAKE_KEY);
            match target {
                SideEffectsTarget::Session { session, diff, page, .. } => {
                    if mark_seen {
                        let root = crate::launch::saved::page_tab::root_of(s, &session).to_owned();
                        crate::notifications::seen(s, &root);
                    }
                    s.run_route_side_effects(&session, diff, page, tx);
                }
                SideEffectsTarget::Draft { .. } => {
                    if s.can_reveal_outside() && !s.draft_dir().is_empty() {
                        let dir = s.draft_dir().to_owned();
                        let _ = s.pinned_local_root(&dir);
                    }
                }
            }
            true
        }
    }
}

/// Whether the open page came from a held key's repeats (`OpenMode::RapidRepeat`) that haven't
/// settled yet.
pub(crate) fn repeating(s: &App) -> bool {
    matches!(s.kernel.slots.untracked(&PENDING_SIDE_EFFECTS), PendingRouteSideEffects::Armed { .. })
}

/// Whether background route side effects are currently deferred for `(server, session)`.
pub(crate) fn is_side_effects_armed(
    s: &App,
    server: &opencode_kit::servers::ServerKey,
    session: &str,
) -> bool {
    matches!(
        s.kernel.slots.untracked(&PENDING_SIDE_EFFECTS),
        PendingRouteSideEffects::Armed {
            target: SideEffectsTarget::Session { server: armed_srv, session: armed_sid, .. },
            ..
        } | PendingRouteSideEffects::ArmedImmediate {
            target: SideEffectsTarget::Session { server: armed_srv, session: armed_sid, .. },
            ..
        } if armed_srv == server && armed_sid == session
    )
}

/// Whether boot-preview hydration and `open_page` are deferred for `(server, session)`.
pub(crate) fn is_page_load_deferred(s: &App, server: &opencode_kit::servers::ServerKey, session: &str) -> bool {
    matches!(
        s.kernel.slots.untracked(&PENDING_SIDE_EFFECTS),
        PendingRouteSideEffects::Armed {
            target: SideEffectsTarget::Session { server: armed_srv, session: armed_sid, page: PageLoad::Deferred, .. },
            ..
        } if armed_srv == server && armed_sid == session
    )
}

/// Whether background route side effects are currently deferred for the active route
/// (covering both `Route::Session` and `Route::Draft` transitions).
pub(crate) fn is_route_side_effects_armed(s: &App) -> bool {
    let target = match s.kernel.slots.untracked(&PENDING_SIDE_EFFECTS) {
        PendingRouteSideEffects::Idle => return false,
        PendingRouteSideEffects::Armed { target, .. }
        | PendingRouteSideEffects::ArmedImmediate { target, .. } => target,
    };
    route_matches_target(s, target)
}

/// Arms deferred route side effects for a live `Route::Draft` tab transition so `REACT_PANELS`
/// coalesces until the draft switch settles.
pub(crate) fn arm_draft_side_effects(s: &mut App, draft_id: &str, mode: OpenMode, tx: &mut Tx) {
    if !s.live() {
        cancel_pending_side_effects(s, tx);
        return;
    }
    let server = crate::servers::runtime::active(s).clone();
    let target = SideEffectsTarget::Draft { server, id: draft_id.to_owned() };
    let event = match mode {
        OpenMode::RapidRepeat => SideEffectsEvent::Arm { target, now: tx.clock() },
        OpenMode::Immediate if crate::tick::can_throttle(s) => SideEffectsEvent::ArmImmediate {
            target,
            now: tx.clock(),
            view_run: s.view_runs(),
        },
        OpenMode::Immediate => {
            cancel_pending_side_effects(s, tx);
            return;
        }
    };
    let effect = s.kernel.slots.get_mut(&PENDING_SIDE_EFFECTS).step(event);
    let _ = apply_side_effects_effect(s, effect, tx);
}

/// Cancels any armed deferred route side-effect timer (used when leaving live routes or
/// immediately opening a fresh target).
pub(crate) fn cancel_pending_side_effects(s: &mut App, tx: &mut Tx) {
    if matches!(s.kernel.slots.untracked(&PENDING_SIDE_EFFECTS), PendingRouteSideEffects::Idle) {
        return;
    }
    let effect = s.kernel.slots.get_mut(&PENDING_SIDE_EFFECTS).step(SideEffectsEvent::Cancel);
    let _ = apply_side_effects_effect(s, effect, tx);
}

/// Restores background route side effects when Escape cancels a pending cold open (`cancel_open`)
/// and returns to a previous session whose rapid-repeat side effects may have been superseded.
pub(crate) fn on_cancel_open(s: &mut App, tx: &mut Tx) {
    cancel_pending_side_effects(s, tx);
    let restored = match rune::Tracked::untracked(&s.route) {
        Route::Session { id, server }
            if *server == *crate::servers::runtime::active(s)
                && !s.queue.starts.has(id)
                && s.live() =>
        {
            Some(id.clone())
        }
        _ => None,
    };
    if let Some(id) = restored {
        s.run_route_side_effects(&id, DiffPrefetch::Deferred, PageLoad::Deferred, tx);
    }
}

/// Runs deferred background HTTP/RPC side effects once an immediate switch's first frame has
/// presented or held-key repeats settle on the active route, or cancels them cleanly if the
/// route moved away.
pub(crate) fn poll_pending_side_effects(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let view_run = s.view_runs();
    let (target, due) = match s.kernel.slots.untracked(&PENDING_SIDE_EFFECTS) {
        PendingRouteSideEffects::Idle => return false,
        PendingRouteSideEffects::Armed { target, settle_at } => (target, is_due(now, *settle_at)),
        PendingRouteSideEffects::ArmedImmediate { target, armed_at, armed_view_run } => {
            (target, is_immediate_due(now, *armed_at, view_run, *armed_view_run))
        }
    };
    let route_matches = route_matches_target(s, target);
    if route_matches && !due {
        // Re-arm a zero-delay wake if an equal-clock poll arrived before the switched frame ran
        // `view()`, so `ArmedImmediate` can never be stranded without a follow-up wake.
        if matches!(
            s.kernel.slots.untracked(&PENDING_SIDE_EFFECTS),
            PendingRouteSideEffects::ArmedImmediate { .. }
        ) {
            tx.wake_after(std::time::Duration::ZERO);
        }
        return false;
    }
    let effect = s
        .kernel
        .slots
        .get_mut(&PENDING_SIDE_EFFECTS)
        .step(SideEffectsEvent::Poll { now, view_run, route_matches });
    apply_side_effects_effect(s, effect, tx)
}

impl App {
    /// Opens a session: lands at the bottom on the first frame with nothing animating in. It
    /// leaves Settings, as any page the sidebar opens does.
    pub fn open(&mut self, id: &str, tx: &mut Tx) {
        self.open_mode(id, OpenMode::Immediate, tx);
    }

    /// Opens a session with explicit [`OpenMode`]: held-key repeats switch the visible route and
    /// timeline immediately while coalescing invisible background HTTP/RPC side effects.
    pub(crate) fn open_mode(&mut self, id: &str, mode: OpenMode, tx: &mut Tx) {
        crate::start_location::cancel_pending_new_session(self);
        crate::tabs::strip_motion::cancel_user_close(
            self,
            &crate::tabs::session_uid(crate::servers::runtime::active(self), self.root_of(id)),
        );
        let left_settings = self.settings_open();
        self.close_settings();
        let defer_page = mode == OpenMode::RapidRepeat && self.live();
        if !defer_page && !self.transcripts.contains_key(id) {
            if self.pages.has_loaded(id) {
                let active_srv = crate::servers::runtime::active(self).clone();
                crate::restore::clear_boot_preview(self, &active_srv, id);
            } else {
                let _ = crate::restore::hydrate_boot_preview(self, id);
            }
        }
        let on_target_route = *rune::Tracked::untracked(&self.route) == Route::here(id.to_owned());
        if self.opening.as_ref().is_some_and(|o| o.id == id) {
            if !on_target_route
                || (self.opening.as_ref().is_some_and(|o| !o.received() && o.error().is_none())
                    && self.pages.has_pool()
                    && !self.pages.has_pending_or_ready(id))
            {
                let page = if defer_page { PageLoad::Deferred } else { PageLoad::Done };
                self.open_with_mode(id, OpenCommit::Settle, mode, page, left_settings, tx);
                if !defer_page {
                    self.open_page(id, tx);
                    self.poll_open(tx);
                }
            } else {
                let root = crate::launch::saved::page_tab::root_of(self, id).to_owned();
                if mode == OpenMode::Immediate {
                    crate::notifications::seen(self, &root);
                } else {
                    crate::notifications::seen_if_shown(self, &root);
                }
            }
            return;
        }
        // A warm transcript is already readable. An evicted thumbnail must not hold the
        // previous tab on screen while its pixels decode again. Like Desktop's
        // `session/timeline/sync-machine.ts`, only the initial sync needs a loading state.
        let waiting_live = self.pages.has_pool() || (self.live() && crate::launch::waiting(self));
        let held = waiting_live && !self.transcripts.contains_key(id)
            && !on_target_route && !self.queue.starts.has(id);
        if !on_target_route { crate::telemetry::open_begin(id, held); }
        if held && !defer_page {
            self.begin_open_mode(id, mode, tx);
        } else if held {
            let from = self.opening.as_ref().filter(|o| !o.loading()).map_or_else(|| (*self.route).clone(), |o| o.from.clone());
            let has_outgoing_session = matches!(from, Route::Session { .. });
            let has_ready_page = self.pages.has_loaded(id);
            if has_outgoing_session && !has_ready_page {
                *self.opening = Some(crate::session_pages::Opening::new(id, from, false, *self.clock));
                self.open_with_mode(id, OpenCommit::Settle, mode, PageLoad::Deferred, left_settings, tx);
            } else if has_ready_page {
                if rune::Tracked::untracked(&self.opening).is_some() { *self.opening = None; }
                self.open_with_mode(id, OpenCommit::Settle, mode, PageLoad::Done, left_settings, tx);
                self.open_page(id, tx);
                if rune::Tracked::untracked(&self.timeline_fx.ends).due(id) {
                    self.land_place(id, tx);
                }
            } else {
                if rune::Tracked::untracked(&self.opening).is_some() { *self.opening = None; }
                self.open_with_mode(id, OpenCommit::Settle, mode, PageLoad::Deferred, left_settings, tx);
            }
        } else {
            if rune::Tracked::untracked(&self.opening).is_some() { *self.opening = None; }
            let page = if defer_page { PageLoad::Deferred } else { PageLoad::Done };
            self.open_with_mode(id, OpenCommit::Settle, mode, page, left_settings, tx);
            if !defer_page {
                self.open_page(id, tx);
            }
            // Its place comes back now if its row is here, else when a page brings it.
            if rune::Tracked::untracked(&self.timeline_fx.ends).due(id) {
                self.land_place(id, tx);
            }
        }
    }

    /// Opens a session as a tab behind the page that shows (Desktop's `open` with `background`,
    /// `home/sessions/controller.tsx:567-586`): the page stays, its messages aren't read yet and
    /// its project isn't touched.
    /// Requests missing session metadata (`Request::Lookup` for `id` itself so a 404 yields
    /// `Incoming::LookupMissing` without an error toast, or `Request::Info` for an unloaded
    /// ancestor) so newly opened nested sessions resolve their title and root tab.
    fn fetch_missing_lineage(&self, id: &str) {
        if id.is_empty() || self.queue.starts.has(id) {
            return;
        }
        let Source::Live { requests: Some(r), .. } = &*self.source else {
            return;
        };
        if self.session_untracked(id).is_none() {
            if !crate::session_state::is_missing(self, id) {
                r.send(Request::Lookup(id.to_owned())).ok();
            }
        } else if let Some(missing) = self.missing_ancestor(id) {
            r.send(Request::Info(missing)).ok();
        }
    }

    pub fn open_in_background(&mut self, id: &str) {
        let root = self.root_of(id).to_owned();
        let here = crate::servers::runtime::active(self);
        if self.tabs.iter().any(|t| t.is(here, &root) && !t.is_draft()) {
            return;
        }
        let (title, directory) = self.session(&root).map(|s| (s.title.clone(), s.directory.clone())).unwrap_or_default();
        self.tabs.push(Tab::session(root, title, directory));
        self.save_tabs();
        self.fetch_missing_lineage(id);
    }

    /// Commits the input destination immediately, settling incoming layout and flights.
    pub(crate) fn open_now(&mut self, id: &str, tx: &mut Tx) {
        self.open_with_mode(id, OpenCommit::Settle, OpenMode::Immediate, PageLoad::Done, false, tx);
    }

    pub(crate) fn open_now_mode(&mut self, id: &str, mode: OpenMode, tx: &mut Tx) {
        self.open_with_mode(id, OpenCommit::Settle, mode, PageLoad::Done, false, tx);
    }

    /// Like [`Self::open_now`], choosing whether to settle (`Settle`, for tab/session switches) or
    /// preserve the caller's launch/send motion (`KeepMotion`, for `Route::Draft` first-message sends).
    pub(crate) fn open_with(&mut self, id: &str, commit: OpenCommit, tx: &mut Tx) {
        self.open_with_mode(id, commit, OpenMode::Immediate, PageLoad::Done, false, tx);
    }

    fn open_with_mode(
        &mut self,
        id: &str,
        commit: OpenCommit,
        mode: OpenMode,
        page: PageLoad,
        left_settings: bool,
        tx: &mut Tx,
    ) {
        let target_route = Route::here(id.to_owned());
        let route_changed = *rune::Tracked::untracked(&self.route) != target_route;
        // What the session's screen draws from plugins is there in its first frame
        // (dormant `goal` wakes after `*self.route` commits `id`, or on `RapidRepeat` settle).
        if route_changed || left_settings {
            crate::plugin_host::dormant::wake_for_route(self, id);
        }
        crate::telemetry::committed(id, false);
        self.close_picker(false);
        self.close_message_menu();
        self.close_fork_dialog(false);
        crate::pill_menu::dismiss(self);
        if route_changed {
            // Read scrolled up, it comes back where it was read; otherwise on its end.
            if !rune::Tracked::untracked(&self.timeline_fx.ends).try_reopen_at_end(id) {
                self.timeline_fx.ends.reopen(id);
            }
            *self.route = target_route;
            crate::surfaces::split::on_navigation(self);
            let side = self.kernel.slots.untracked(&crate::panels::SIDE);
            if side.focus.is_focused() || side.active_pane_focus != crate::panels::SessionPane::Side {
                let side = self.kernel.slots.get_mut(&crate::panels::SIDE);
                side.focus.blur();
                side.active_pane_focus = crate::panels::SessionPane::Side;
            }
        }
        self.pages.set_active(Some(id));
        crate::narrow::follow_route(self, tx);
        crate::session_state::opened(self, id, tx);
        // Its own draft is in the composer on the first frame.
        let _ = self.show_draft();
        // Run after `show_draft()` so the incoming tab's composer queue is pinned; skip on
        // `KeepMotion` (first-message send from a draft whose echo is still being inserted).
        if route_changed && commit == OpenCommit::Settle {
            crate::shell::memory_reclaim::on_tab_switched(self, Some(id));
        }
        // Use `page_tab::root_of` so a restored subagent route keeps its held root tab before its
        // `SessionInfo` lands from `Request::Lookup`, rather than spawning a tab for the child id.
        let root = crate::launch::saved::page_tab::root_of(self, id).to_owned();
        // As in Desktop, you can type straight away, handing focus on from whatever control held it
        // when the session opened (including a titlebar button or side panel via a tab shortcut,
        // `session/composer/focus.tsx` #64418/#64504). A subagent's page has no composer
        // (`SubagentBar` replaces it), so clear any prior composer focus so page keys (like Esc to
        // return to the parent) stay with the page; a story's keys stay with the storybook.
        if !crate::auto_focus_composer(tx) || root != id || !self.has_composer() {
            if rune::Tracked::untracked(&self.composer).focused { self.composer.focused = false; }
            if tx.focused() == Some("prompt") { tx.blur(); }
        } else if self.fixture_run.stage.is_none() && !self.dock_shown() {
            if rune::Tracked::untracked(&self.search).focused { self.search.focused = false; }
            if self.kernel.slots.untracked(&crate::find::FIND).input.focused {
                self.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
            }
            let side = self.kernel.slots.untracked(&crate::panels::SIDE);
            if side.focus.is_focused() || side.active_pane_focus != crate::panels::SessionPane::Side {
                let side = self.kernel.slots.get_mut(&crate::panels::SIDE);
                side.focus.blur();
                side.active_pane_focus = crate::panels::SessionPane::Side;
            }
            crate::plugin_host::blur_fields(self);
            if !rune::Tracked::untracked(&self.composer).focused { self.composer.focused = true; }
            if tx.focused() != Some("prompt") { tx.focus("prompt", tx.focus_visible()); }
        }
        // Reading it, and reporting it read, waits for a focused window (`session_viewed::poll`).
        if mode == OpenMode::Immediate {
            crate::notifications::seen(self, &root);
        } else {
            crate::notifications::seen_if_shown(self, &root);
        }
        crate::windows::peer::touch(self);
        let here = crate::servers::runtime::active(self);
        if !self.tabs.iter().any(|t| t.is(here, &root) && !t.is_draft()) {
            let (title, directory) = self.session(&root).map(|s| (s.title.clone(), s.directory.clone())).unwrap_or_default();
            self.tabs.push(Tab::session(root.clone(), title, directory));
            self.save_tabs();
        }
        if let Some(pid) = self.session(&root).and_then(|s| self.project_for_session(s)).map(|p| p.id.clone()) {
            self.touch_project(&pid);
        }
        let prepare_diff_now = match (&*self.source, mode) {
            (Source::Fixture, _) => true,
            (_, OpenMode::RapidRepeat) => false,
            (_, OpenMode::Immediate) => {
                self.side_tab_visible(crate::review::REVIEW_KEY)
                    || (self.side_open() && self.is_review_active())
                    || (self.narrow() && self.narrow_view().starts_with("review"))
            }
        };
        if prepare_diff_now {
            crate::plugin_host::native::diff::prepare_route(self, id);
        }
        if commit == OpenCommit::Settle {
            if rune::Tracked::untracked(&self.queue.starts).has_launches() {
                self.queue.starts.clear_launches();
            }
            // When the displayed session's saved place is due, `land_place` / `poll_places` emits
            // the single authoritative `tx.scroll_key_to`; keep `tx.instant()` so it isn't pinned.
            if rune::Tracked::untracked(&self.timeline_fx.ends).due(id)
                && session_view::TimelineHost::displayed_session_id(self) == Some(id)
            {
                tx.instant();
            } else {
                session_view::jump::settle(self, tx);
            }
        }
        let diff = if prepare_diff_now { DiffPrefetch::AlreadyPrepared } else { DiffPrefetch::Deferred };
        if self.live() {
            let has_requests = matches!(&*self.source, Source::Live { requests: Some(_), .. });
            if !self.queue.starts.has(id) && has_requests {
                if !self.pages.has_pool()
                    && let Source::Live { requests: Some(r), .. } = &*self.source
                {
                    crate::windows::peer::watch_session(self, id);
                    r.send(Request::Session(id.to_owned())).ok();
                }
                self.fetch_missing_lineage(id);
                // Keep context-window registration synchronous (pure in-memory map insert,
                // zero HTTP/RPC) so `open_page` and history-expansion `window_read`s are
                // never dropped.
                self.window_opened(id);
            }
            let server = crate::servers::runtime::active(self).clone();
            let target = SideEffectsTarget::Session { server, session: id.to_owned(), diff, page };
            match mode {
                OpenMode::Immediate if crate::tick::can_throttle(self) => {
                    let view_run = self.view_runs();
                    let effect = self.kernel.slots.get_mut(&PENDING_SIDE_EFFECTS).step(SideEffectsEvent::ArmImmediate { target, now: tx.clock(), view_run });
                    let _ = apply_side_effects_effect(self, effect, tx);
                }
                OpenMode::Immediate => {
                    cancel_pending_side_effects(self, tx);
                    self.run_route_side_effects(id, diff, page, tx);
                }
                OpenMode::RapidRepeat => {
                    let effect = self.kernel.slots.get_mut(&PENDING_SIDE_EFFECTS).step(SideEffectsEvent::Arm { target, now: tx.clock() });
                    let _ = apply_side_effects_effect(self, effect, tx);
                }
            }
        } else {
            cancel_pending_side_effects(self, tx);
            self.start_stream_if_due(id);
        }
    }

    fn run_route_side_effects(
        &mut self,
        id: &str,
        diff: DiffPrefetch,
        page: PageLoad,
        tx: &mut Tx,
    ) {
        if self.can_reveal_outside()
            && let Some(dir) = self.session(id).map(|s| s.directory.clone())
        {
            // Lazily pin ONLY this landed session's workspace root once process-wide off the
            // synchronous tab-switch path (zero Win32 NTFS syscalls during tab cycling).
            let _ = self.pinned_local_root(&dir);
        }
        if page == PageLoad::Deferred {
            if !self.transcripts.contains_key(id) {
                if self.pages.has_loaded(id) {
                    let active_srv = crate::servers::runtime::active(self).clone();
                    crate::restore::clear_boot_preview(self, &active_srv, id);
                } else {
                    let _ = crate::restore::hydrate_boot_preview(self, id);
                }
            }
            if self.transcripts.contains_key(id) && self.opening.as_ref().is_some_and(|o| o.id == id) {
                *self.opening = None;
            } else if !self.transcripts.contains_key(id) && self.opening.is_none() && self.pages.has_pool() && !self.queue.starts.has(id) {
                *self.opening = Some(crate::session_pages::Opening::new(id, (*self.route).clone(), false, *self.clock));
            }
            self.open_page(id, tx);
            if self.opening.as_ref().is_some_and(|o| o.id == id) {
                self.poll_open(tx);
                if self.opening.is_some() {
                    tx.wake_after(std::time::Duration::from_millis(150));
                }
            } else if rune::Tracked::untracked(&self.timeline_fx.ends).due(id) {
                self.land_place(id, tx);
            }
        }
        if diff == DiffPrefetch::Deferred {
            crate::plugin_host::native::diff::prepare_route(self, id);
        }
        if !self.queue.starts.has(id) {
            self.send_inbox_request(id);
        }
        match &*self.source {
            // A session still starting has nothing to read yet (`new_session.rs`).
            Source::Live { .. } if self.queue.starts.has(id) => {}
            Source::Live { requests: Some(_), .. } => {
                if crate::plugin_host::dormant::goal_needs_wake(self, id) {
                    crate::plugin_host::dormant::wake(self, "goal", crate::plugin_host::dormant::Why::Use);
                }
                self.list_children(id);
                self.read_open_requests(id);
                if let Some(dir) = self.session(id).map(|i| i.directory.clone()) {
                    crate::subagents::shells::list(self, &dir);
                    self.prefetch_review_vcs(&dir);
                }
                self.ensure_session_worktrees(id, false);
                crate::subagents::jobs::list(self, id);
            }
            Source::Live { .. } => {
                if crate::plugin_host::dormant::goal_needs_wake(self, id) {
                    crate::plugin_host::dormant::wake(self, "goal", crate::plugin_host::dormant::Why::Use);
                }
            }
            Source::Fixture => {}
        }
    }

    /// The event stream came back: re-reads what a gap may have made stale in the server's copy
    /// (what's running, the session list and projects, pending requests), like the first load,
    /// once for all its windows (`App::apply_shared`).
    pub(crate) fn resync_shared(&mut self) {
        self.refresh_recent();
        crate::inbox_model::reset_archived(self);
        crate::reconnect::request_active(self, true);
        crate::reconnect::request_shared(self);
        crate::start_location::cancel_pending_new_session_for_current(self);
        let need_default_dir = (crate::start_location::server_directory(self).is_none()
            || !matches!(*self.route, Route::Session { .. }))
            && crate::start_location::should_ask_on_connect(self);
        if need_default_dir {
            crate::start_location::ask(self);
        }
    }

    /// The event stream came back, in each window: reset per-window request and worktree marks,
    /// then re-read the open session's inbox, requests, shells, worktrees, latest page, running or
    /// gapped resident tabs, and subagents' pages (runs after `stream_back()` bumps the pool epoch).
    pub(crate) fn resync_view(&mut self) {
        self.forget_request_reads();
        self.forget_refreshed_worktrees();
        crate::subagents::shells::forget_lists(self);
        crate::subagents::jobs::reset(self);
        crate::subagents::jobs::list_all(self);
        crate::subagents::marks::reset(self);
        let active_srv = crate::servers::runtime::active(self).clone();
        let open_id = match &*self.route {
            Route::Session { id, server } if *server == active_srv && !self.queue.starts.has(id) => Some(id.clone()),
            _ => None,
        };
        if let Some(dir) = open_id.as_deref().and_then(|id| self.session(id)).map(|i| i.directory.clone()) {
            crate::subagents::shells::list(self, &dir);
        }
        if let Some(id) = &open_id {
            self.send_inbox_request(id);
            self.list_children(id);
            self.read_open_requests(id);
            self.ensure_session_worktrees(id, false);
            self.reload_session(id);
            self.reconnect_details(id);
        }
        let to_reload: Vec<String> = rune::Tracked::untracked(&self.transcripts)
            .keys()
            .filter(|sid| {
                open_id.as_deref() != Some(sid.as_str())
                    && (rune::Tracked::untracked(&self.running).contains(sid.as_str())
                        || self.transcript_edits.has_step_gap(sid))
            })
            .cloned()
            .collect();
        for sid in to_reload {
            self.reload_session(&sid);
        }
        crate::reconnect::catch_up(self);
    }

    pub(crate) fn start_stream_if_due(&mut self, id: &str) {
        let stream = &self.fixture_run.fixture["stream"];
        if stream["session"].as_str() != Some(id) || stream["played"].as_bool() == Some(true) || flag("--no-stream") {
            return;
        }
        let at = *self.clock;
        for e in stream["events"].as_array().into_iter().flatten() {
            let t = at + e["t"].as_f64().unwrap_or(0.0);
            self.fixture_run.playback.push_back((t, e["type"].as_str().unwrap_or("").to_owned(), e["data"].clone()));
        }
        self.fixture_run.fixture["stream"]["played"] = true.into();
        self.wake_at_playback();
    }

    /// Applies the fixture's streaming turn at once (the finished session).
    #[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
    pub(crate) fn finish_stream(&mut self) {
        let events = self.fixture_run.fixture["stream"]["events"].as_array().cloned().unwrap_or_default();
        for e in events {
            self.apply_event(e["type"].as_str().unwrap_or(""), &e["data"]);
        }
        self.fixture_run.fixture["stream"]["played"] = true.into();
    }

    /// Windowed runs sleep between frames; a timer wakes the window for each event.
    pub(crate) fn wake_at_playback(&self) {
        let Some(w) = (*self.waker).clone() else { return };
        let times: Vec<f64> = self.fixture_run.playback.iter().map(|e| e.0 - *self.clock).collect();
        wake_each(w, times.into_iter(), rune::time::Instant::now());
    }
}

/// Wakes `w` at each of `times` (seconds after `start`), one timer after another: a thread that
/// sleeps natively, a timer on the web.
fn wake_each(w: rune::Waker, mut times: std::vec::IntoIter<f64>, start: rune::time::Instant) {
    let Some(t) = times.next() else { return };
    let delay = std::time::Duration::from_secs_f64(t.max(0.0)).saturating_sub(start.elapsed());
    rune::task::spawn_after("fixture-playback", delay, move || {
        w();
        wake_each(w, times, start);
    })
    .ok();
}
