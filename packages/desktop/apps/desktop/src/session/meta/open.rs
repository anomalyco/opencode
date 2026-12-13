use opencode_kit::client::Request;
use rune::Tx;

use crate::pickers::PickerHost as _;
use crate::tabs::Tab;
use crate::{App, Route, Source, flag};

/// How [`App::open_with`] commits motion on the frame a route switches to a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenCommit {
    Settle,
    KeepMotion,
}

/// Whether an open came from a fresh click/tap (`Immediate`) or a held-key navigation repeat
/// (`RapidRepeat`), which switches the visible route and timeline immediately while coalescing
/// invisible background HTTP/RPC fan-out until repeats settle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenMode {
    Immediate,
    RapidRepeat,
}

/// Whether [`crate::plugin_host::native::diff::prepare_route`] still needs to run when
/// deferred background route side effects settle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffPrefetch {
    Deferred,
    AlreadyPrepared,
}

/// Delay after the last held-key repeat before firing deferred background HTTP/RPC fan-out.
const ROUTE_SIDE_EFFECTS_DELAY_SECS: f64 = 0.10;
/// Sub-millisecond float tolerance when checking whether the settle deadline is due.
const ROUTE_SIDE_EFFECTS_DUE_EPS_SECS: f64 = 1e-4;
/// Replaceable, cancellable per-window wake key for settled route side effects (`"rt_sidef"`).
const ROUTE_SIDE_EFFECTS_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7274_5f73_6964_6566);

/// Explicit state machine deferring and coalescing non-visual background HTTP/RPC route side
/// effects:
/// - `ArmedImmediate` defers `OpenMode::Immediate` non-visual fan-out until the tick after the
///   switched tab's frame presents (`tx.wake_after(Duration::ZERO)`), keeping click-handler
///   latency free of background RPCs while preserving synchronous fixture/headless execution.
/// - `Armed` coalesces held-key tab-switching repeats (`OpenMode::RapidRepeat`) until repeats
///   settle after [`ROUTE_SIDE_EFFECTS_DELAY_SECS`].
#[derive(Default)]
pub(crate) enum PendingRouteSideEffects {
    #[default]
    Idle,
    ArmedImmediate {
        server: opencode_kit::servers::ServerKey,
        session: String,
        diff: DiffPrefetch,
        armed_at: f64,
        armed_view_run: u64,
    },
    Armed {
        server: opencode_kit::servers::ServerKey,
        session: String,
        diff: DiffPrefetch,
        settle_at: f64,
    },
}

enum SideEffectsEvent {
    ArmImmediate {
        server: opencode_kit::servers::ServerKey,
        session: String,
        diff: DiffPrefetch,
        now: f64,
        view_run: u64,
    },
    Arm {
        server: opencode_kit::servers::ServerKey,
        session: String,
        diff: DiffPrefetch,
        now: f64,
    },
    Poll {
        now: f64,
        view_run: u64,
        route_matches: bool,
    },
    Cancel,
}

enum SideEffectsEffect {
    None,
    WakeAt(f64),
    WakeNextTick,
    CancelWake,
    Run {
        session: String,
        diff: DiffPrefetch,
        mark_seen: bool,
    },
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
            SideEffectsEvent::ArmImmediate { server, session, diff, now, view_run } => {
                *self = Self::ArmedImmediate {
                    server,
                    session,
                    diff,
                    armed_at: now,
                    armed_view_run: view_run,
                };
                SideEffectsEffect::WakeNextTick
            }
            SideEffectsEvent::Arm { server, session, diff, now } => {
                let due = now
                    .is_finite()
                    .then(|| now.max(0.0) + ROUTE_SIDE_EFFECTS_DELAY_SECS)
                    .filter(|d| d.is_finite());
                match due {
                    Some(settle_at) => {
                        *self = Self::Armed { server, session, diff, settle_at };
                        SideEffectsEffect::WakeAt(settle_at)
                    }
                    None => {
                        *self = Self::Idle;
                        SideEffectsEffect::Run { session, diff, mark_seen: true }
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
                        Self::ArmedImmediate { session, diff, .. } => {
                            SideEffectsEffect::Run { session, diff, mark_seen: false }
                        }
                        Self::Armed { .. } | Self::Idle => SideEffectsEffect::None,
                    }
                }
                Self::Armed { settle_at, .. } if is_due(now, *settle_at) => match std::mem::take(self) {
                    Self::Armed { session, diff, .. } => {
                        SideEffectsEffect::Run { session, diff, mark_seen: true }
                    }
                    Self::ArmedImmediate { .. } | Self::Idle => SideEffectsEffect::None,
                },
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
        SideEffectsEffect::Run { session, diff, mark_seen } => {
            tx.cancel_wake(ROUTE_SIDE_EFFECTS_WAKE_KEY);
            if mark_seen {
                let root = crate::launch::saved::page_tab::root_of(s, &session).to_owned();
                crate::notifications::seen(s, &root);
            }
            s.run_route_side_effects(&session, diff);
            true
        }
    }
}

/// Whether background route side effects are currently deferred for `(server, session)`.
pub(crate) fn is_side_effects_armed(
    s: &App,
    server: &opencode_kit::servers::ServerKey,
    session: &str,
) -> bool {
    matches!(
        s.kernel.slots.untracked(&PENDING_SIDE_EFFECTS),
        PendingRouteSideEffects::Armed { server: armed_srv, session: armed_sid, .. }
            | PendingRouteSideEffects::ArmedImmediate { server: armed_srv, session: armed_sid, .. }
            if armed_srv == server && armed_sid == session
    )
}

/// Cancels any armed deferred route side-effect timer (used when switching to a draft tab or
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
                && matches!(*s.source, Source::Live { requests: Some(_), .. }) =>
        {
            Some(id.clone())
        }
        _ => None,
    };
    if let Some(id) = restored {
        s.run_route_side_effects(&id, DiffPrefetch::Deferred);
    }
}

/// Runs deferred background HTTP/RPC side effects once an immediate switch's first frame has
/// presented or held-key repeats settle on the active session, or cancels them cleanly if the
/// route moved away.
pub(crate) fn poll_pending_side_effects(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let view_run = s.view_runs();
    let (server, session, due) = match s.kernel.slots.untracked(&PENDING_SIDE_EFFECTS) {
        PendingRouteSideEffects::Idle => return false,
        PendingRouteSideEffects::Armed { server, session, settle_at, .. } => {
            (server, session, is_due(now, *settle_at))
        }
        PendingRouteSideEffects::ArmedImmediate {
            server,
            session,
            armed_at,
            armed_view_run,
            ..
        } => (server, session, is_immediate_due(now, *armed_at, view_run, *armed_view_run)),
    };
    let route_matches = matches!(
        rune::Tracked::untracked(&s.route),
        Route::Session { server: cur_server, id: cur_id }
            if cur_server == server
                && cur_server == crate::servers::runtime::active(s)
                && cur_id == session
    );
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
        crate::tabs::strip_motion::cancel_user_close(
            self,
            &crate::tabs::session_uid(crate::servers::runtime::active(self), self.root_of(id)),
        );
        let left_settings = self.settings_open();
        self.close_settings();
        if self.can_reveal_outside()
            && let Some(dir) = self.session(id).map(|s| s.directory.clone())
        {
            // Lazily pin ONLY this routed session's workspace root once process-wide before its
            // messages render or any tool runs (zero boot syscalls for inactive listed projects).
            let _ = self.pinned_local_root(&dir);
        }
        if !self.transcripts.contains_key(id) {
            if self.pages.has_loaded(id) {
                let active_srv = crate::servers::runtime::active(self).clone();
                crate::restore::clear_boot_preview(self, &active_srv, id);
            } else {
                let _ = crate::restore::hydrate_boot_preview(self, id);
            }
        }
        if self.opening.as_ref().is_some_and(|o| o.id == id) {
            if self.opening.as_ref().is_some_and(|o| !o.received() && o.error().is_none())
                && self.pages.has_pool()
                && !self.pages.has_pending_or_ready(id)
            {
                self.open_with_mode(id, OpenCommit::Settle, mode, left_settings, tx);
                self.open_page(id, tx);
                self.poll_open(tx);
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
            && self.route != Route::here(id.to_owned()) && !self.queue.starts.has(id);
        if self.route != Route::here(id.to_owned()) { crate::telemetry::open_begin(id, held); }
        if held {
            self.begin_open_mode(id, mode, tx);
        } else {
            *self.opening = None;
            self.open_with_mode(id, OpenCommit::Settle, mode, left_settings, tx);
            self.open_page(id, tx);
            // Its place comes back now if its row is here, else when a page brings it.
            self.land_place(id, tx);
        }
    }

    /// Opens a session as a tab behind the page that shows (Desktop's `open` with `background`,
    /// `home/sessions/controller.tsx:567-586`): the page stays, its messages aren't read yet and
    /// its project isn't touched.
    pub fn open_in_background(&mut self, id: &str) {
        if self.tab_layout() == crate::layout_state::TabLayout::Inbox {
            return;
        }
        let root = self.root_of(id).to_owned();
        let here = crate::servers::runtime::active(self);
        if self.tabs.iter().any(|t| t.is(here, &root) && !t.is_draft()) {
            return;
        }
        let (title, directory) = self.session(&root).map(|s| (s.title.clone(), s.directory.clone())).unwrap_or_default();
        self.tabs.push(Tab::session(root, title, directory));
        self.save_tabs();
    }

    /// Leaving the Inbox layout opens a tab for the currently routed session's root
    /// (`packages/app/src/shell/titlebar/route-machine.ts:136`, `opencode#66496`).
    pub(crate) fn ensure_routed_session_tab(&mut self) {
        let Route::Session { id, server } = (*self.route).clone() else { return };
        let root = crate::servers::runtime::with_server_no_snap(self, &server, |s| s.root_of(&id).to_owned())
            .unwrap_or_else(|| id.clone());
        if self.tabs.iter().any(|t| t.is(&server, &root) && !t.is_draft()) {
            return;
        }
        let (title, directory) = crate::servers::runtime::with_server_no_snap(self, &server, |s| {
            s.session(&root)
                .or_else(|| s.inbox_archived().iter().find(|a| a.id == root))
                .map(|i| (i.title.clone(), i.directory.clone()))
        })
        .flatten()
        .unwrap_or_default();
        self.tabs.push(Tab::session(root, title, directory).on(server));
        self.save_tabs();
    }

    /// Commits the input destination immediately, settling incoming layout and flights.
    pub(crate) fn open_now(&mut self, id: &str, tx: &mut Tx) {
        self.open_with_mode(id, OpenCommit::Settle, OpenMode::Immediate, false, tx);
    }

    pub(crate) fn open_now_mode(&mut self, id: &str, mode: OpenMode, tx: &mut Tx) {
        self.open_with_mode(id, OpenCommit::Settle, mode, false, tx);
    }

    /// Like [`Self::open_now`], choosing whether to settle (`Settle`, for tab/session switches) or
    /// preserve the caller's launch/send motion (`KeepMotion`, for `Route::Draft` first-message sends).
    pub(crate) fn open_with(&mut self, id: &str, commit: OpenCommit, tx: &mut Tx) {
        self.open_with_mode(id, commit, OpenMode::Immediate, false, tx);
    }

    fn open_with_mode(
        &mut self,
        id: &str,
        commit: OpenCommit,
        mode: OpenMode,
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
        crate::subagents::shells::set_open(self, false);
        if *self.kernel.slots.untracked(&crate::todos::TODO_OPEN) {
            *self.kernel.slots.get_mut(&crate::todos::TODO_OPEN) = false;
        }
        if route_changed {
            // Read scrolled up, it comes back where it was read; otherwise on its end.
            self.timeline_fx.ends.reopen(id);
            *self.route = target_route;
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
            tx.focus("prompt", tx.focus_visible());
        }
        // Reading it, and reporting it read, waits for a focused window (`session_viewed::poll`).
        if mode == OpenMode::Immediate {
            crate::notifications::seen(self, &root);
        } else {
            crate::notifications::seen_if_shown(self, &root);
        }
        crate::windows::peer::touch(self);
        // The Inbox layout lists sessions in place of tabs, so routing to a session opens no tab
        // (`packages/app/src/shell/titlebar/route-sync.ts:186`, `opencode#66496`).
        let here = crate::servers::runtime::active(self);
        if self.tab_layout() != crate::layout_state::TabLayout::Inbox && !self.tabs.iter().any(|t| t.is(here, &root) && !t.is_draft()) {
            let (title, directory) = self.session(&root).map(|s| (s.title.clone(), s.directory.clone())).unwrap_or_default();
            self.tabs.push(Tab::session(root.clone(), title, directory));
            self.save_tabs();
        }
        self.record_inbox_shown();
        if let Some(pid) = self.session(&root).and_then(|s| self.project_for_session(s)).map(|p| p.id.clone()) {
            self.touch_project(&pid);
        }
        let review_visible = self.side_tab_visible(crate::review::REVIEW_KEY)
            || (self.side_open() && self.is_review_active())
            || (self.narrow() && self.narrow_view().starts_with("review"));
        let prepare_diff_now = review_visible || matches!(*self.source, Source::Fixture);
        if prepare_diff_now {
            crate::plugin_host::native::diff::prepare_route(self, id);
        }
        if commit == OpenCommit::Settle {
            if rune::Tracked::untracked(&self.queue.starts).has_launches() {
                self.queue.starts.clear_launches();
            }
            session_view::jump::settle(self, tx);
        }
        let diff = if prepare_diff_now { DiffPrefetch::AlreadyPrepared } else { DiffPrefetch::Deferred };
        match (&*self.source, mode) {
            // A session still starting has nothing to read yet (`new_session.rs`).
            (Source::Live { .. }, _) if self.queue.starts.has(id) => {
                cancel_pending_side_effects(self, tx);
            }
            (Source::Live { requests: Some(r), .. }, OpenMode::Immediate) => {
                if !self.pages.has_pool() { r.send(Request::Session(id.to_owned())).ok(); }
                self.window_opened(id);
                if crate::tick::can_throttle(self) {
                    let server = crate::servers::runtime::active(self).clone();
                    let view_run = self.view_runs();
                    let effect = self.kernel.slots.get_mut(&PENDING_SIDE_EFFECTS).step(
                        SideEffectsEvent::ArmImmediate {
                            server,
                            session: id.to_owned(),
                            diff,
                            now: tx.clock(),
                            view_run,
                        },
                    );
                    let _ = apply_side_effects_effect(self, effect, tx);
                } else {
                    cancel_pending_side_effects(self, tx);
                    self.run_route_side_effects(id, diff);
                }
            }
            (Source::Live { requests: Some(r), .. }, OpenMode::RapidRepeat) => {
                if !self.pages.has_pool() { r.send(Request::Session(id.to_owned())).ok(); }
                // Keep context-window registration synchronous (pure in-memory map insert, zero
                // HTTP/RPC) so `open_page` and history-expansion `window_read`s are never dropped.
                self.window_opened(id);
                let server = crate::servers::runtime::active(self).clone();
                let effect = self.kernel.slots.get_mut(&PENDING_SIDE_EFFECTS).step(SideEffectsEvent::Arm {
                    server,
                    session: id.to_owned(),
                    diff,
                    now: tx.clock(),
                });
                let _ = apply_side_effects_effect(self, effect, tx);
            }
            (Source::Live { .. }, _) => {
                cancel_pending_side_effects(self, tx);
                if mode == OpenMode::Immediate && crate::plugin_host::dormant::goal_needs_wake(self, id) {
                    crate::plugin_host::dormant::wake(self, "goal", crate::plugin_host::dormant::Why::Use);
                }
            }
            (Source::Fixture, _) => {
                cancel_pending_side_effects(self, tx);
                self.start_stream_if_due(id);
            }
        }
    }

    fn run_route_side_effects(&mut self, id: &str, diff: DiffPrefetch) {
        if diff == DiffPrefetch::Deferred {
            crate::plugin_host::native::diff::prepare_route(self, id);
        }
        match &*self.source {
            // A session still starting has nothing to read yet (`new_session.rs`).
            Source::Live { .. } if self.queue.starts.has(id) => {}
            Source::Live { requests: Some(r), .. } => {
                r.send(Request::Inbox(id.to_owned())).ok();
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
            Source::Live { .. } | Source::Fixture => {}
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
        let need_default_dir = crate::start_location::server_directory(self).is_none()
            || !matches!(*self.route, Route::Session { .. });
        if need_default_dir && let Source::Live { requests: Some(r), .. } = &*self.source {
            r.send(Request::DefaultDirectory).ok();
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
            crate::subagents::jobs::list(self, id);
            if let Source::Live { requests: Some(r), .. } = &*self.source {
                r.send(Request::Inbox(id.clone())).ok();
            }
            self.list_children(id);
            self.read_open_requests(id);
            self.ensure_session_worktrees(id, false);
            self.reload_session(id);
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
