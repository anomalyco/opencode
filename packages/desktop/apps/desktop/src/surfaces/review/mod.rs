//! Desktop host adapter for `opencode-feature-review` (`features/review`).

pub use opencode_feature_review::*;

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories;

use opencode_code_view::ExpandMode;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use rune::time::Instant;
use rune::Tx;
use rune_kit::diff::DiffMode;
use serde_json::Value;

use crate::{App, Route};

pub(crate) static REVIEW: Slot<ReviewPane> = Slot::new();

impl ReviewHost for App {
    crate::kernel::impl_app_slot_methods!(REVIEW => get: review, untracked: review_untracked, mut: review_mut -> ReviewPane);
    crate::kernel::delegate_app_host_methods!(
        session_directory, live_server_ref, server_label_active, format_wire_error_user,
    );
    crate::kernel::forward_app_methods! {
        fn review_shown(&self) -> bool;
        fn review_surface_visible(&self) -> bool;
    }
    crate::kernel::impl_app_spawn_reply_job!(ReviewJob, execute_job, apply_reply);

    fn server_jobs_token(&self) -> Option<std::sync::Weak<()>> {
        Some(App::server_jobs_token(self))
    }

    fn session_project_root(&self, sid: &str) -> Option<String> {
        let info = self.session(sid)?;
        let dir = info.directory.as_str();
        if let Some(project) = self.project_for_session(info) {
            if dir.is_empty() {
                return Some(project.directory.clone());
            }
            // Resolve to the session's active worktree root (longest matching worktree containing
            // `info.directory`), else `project.directory` if it contains `info.directory`, else
            // `info.directory` (`packages/gui-plugins/src/review/folder-machine.ts`).
            if let Some(worktree) = self
                .project_worktrees(&project.id, &project.directory)
                .into_iter()
                .filter(|w| opencode_kit::path::contains(w, dir))
                .max_by_key(|w| opencode_kit::path::trim(w).len())
            {
                return Some(worktree);
            }
            if opencode_kit::path::contains(&project.directory, dir) {
                return Some(project.directory.clone());
            }
        }
        Some(info.directory.clone())
    }

    fn fixture_root(&self) -> Option<&Value> {
        Some(&self.fixture_run.fixture)
    }

    fn saved_mode(&self, sid: &str) -> Option<ChangeMode> {
        crate::plugin_host::native::diff::stored_review_mode(self, sid)
    }

    fn route_matches_server(&self) -> bool {
        match rune::Tracked::untracked(&self.route) {
            Route::Session { server, .. } => {
                crate::servers::runtime::same_peer_key(server, self.checkout.active_untracked())
            }
            _ => !matches!(rune::Tracked::untracked(&self.source), crate::Source::Live { .. }),
        }
    }

    fn should_refresh_on_poll(&self) -> bool {
        App::review_shown(self) || self.fixture_run.stage.is_some()
    }

    fn wrap_lines(&self) -> bool {
        self.settings.mobile_diff_wrap
    }

    fn show_review_tab(&mut self, sid: &str, focus_panel: bool, tx: &mut Tx) {
        let saved_focus = (self.composer.focused, self.kernel.slots.get(&crate::panels::SIDE).focus.mode());
        self.show_pane_tab(tx, |s| s.show_side_tab(sid, REVIEW_KEY, None));
        if focus_panel {
            let pane = crate::panels::tabs::session_tab_pane(
                &self.session_side_mut(sid).tab_state.tabs,
                REVIEW_KEY,
            );
            let side = self.kernel.slots.get_mut(&crate::panels::SIDE);
            side.focus.focus();
            side.active_pane_focus = pane;
            self.composer.focused = false;
        } else {
            self.composer.focused = saved_focus.0;
            self.kernel.slots.get_mut(&crate::panels::SIDE).focus.restore(saved_focus.1);
        }
    }

    fn open_file_in_files_panel(&mut self, sid: &str, path: &str, tx: &mut Tx) {
        self.open_link(sid, None, path, tx);
    }

    fn trace_review_asked(&self, sid: &str, revision: u64) {
        crate::files::trace::review_asked(sid, revision);
    }

    fn trace_review_landed(&self, sid: &str, revision: u64, swap: Instant, files: usize) {
        crate::files::trace::review_landed(sid, revision, swap, files);
    }
}

impl App {
    /// Opens the review tab, and the side region with it (Desktop's `show`): added to the
    /// strip when it isn't there, selected, its changes read.
    pub fn show_review(&mut self, sid: &str, tx: &mut Tx) {
        crate::files::split::show_review(self, sid, tx);
    }

    /// A review summary or diff surface is active: the side region is open (so the Review tab
    /// badge, `+` menu, or `Files` git indicators may read summary counts) or a Review diff surface
    /// (`review:changes`, narrow Changes, or a visible plugin `ui.diffView`) is visible on screen.
    pub fn review_shown(&self) -> bool {
        self.side_open() || self.review_surface_visible()
    }

    fn builtin_review_visible(&self) -> bool {
        if !self.narrow() {
            if self.side_tab_visible(REVIEW_KEY) {
                return true;
            }
            // In normal wide mode with an initialized `SessionSideState`, `side_tab_visible` is
            // already authoritative; only fall back to `is_review_active()` -> `resolve_side_region()`
            // for fixture runs or sessions whose side state has not been materialized yet.
            let needs_fallback = self.fixture_run.stage.is_some()
                || self.panel_session_id().is_some_and(|sid| {
                    !self
                        .kernel
                        .slots
                        .untracked(&crate::panels::SIDE)
                        .sessions
                        .contains_key(sid)
                });
            return needs_fallback && self.side_open() && self.is_review_active();
        }
        self.narrow_view().starts_with("review")
            || rune::Tracked::untracked(&self.layout)
                .narrow
                .more
                .drawn_view()
                .is_some_and(|v| v.starts_with("review"))
    }

    /// Review-specific visibility: true when the built-in Review tab is open in a wide pane,
    /// narrow Changes (or its More drawer view) is shown, or any currently visible plugin surface
    /// renders `ui.diffView` over a session `DiffDocument`.
    pub fn review_surface_visible(&self) -> bool {
        self.builtin_review_visible()
            || crate::plugin_host::native::diff::has_visible_diff_view(self)
    }

    pub fn is_review_active(&self) -> bool {
        let stage = self.fixture_run.stage.is_some();
        if !(self.side_open() || self.bottom_open() || stage) {
            return false;
        }
        let Some(reg) = self.resolve_side_region() else {
            return false;
        };
        let pane_open = if reg.active_pane == crate::panels::SessionPane::Bottom {
            self.bottom_open()
        } else {
            self.side_open()
        };
        (pane_open || stage) && reg.active.as_deref() == Some(REVIEW_KEY)
    }

    pub fn note_review_event(&mut self, ty: &str, data: &Value) -> bool {
        crate::files::split::ready_module(self).is_some_and(|m| (m.note_review_event)(self, ty, data))
    }

    pub fn ensure_session_review(&mut self, session_id: &str) {
        crate::files::split::ensure_session_review(self, session_id);
    }

    pub fn prefetch_review_vcs(&mut self, directory: &str) {
        if let Some(m) = crate::files::split::ready_module(self) { (m.prefetch_review_vcs)(self, directory); }
    }

    pub fn refresh_review_on_open(&mut self, session_id: &str) {
        crate::files::split::refresh_review_on_open(self, session_id);
    }

    pub fn note_review_branch_updated(&mut self, directory: &str, branch: Option<String>) {
        if let Some(m) = crate::files::split::ready_module(self) { (m.note_review_branch_updated)(self, directory, branch); }
    }

    /// `reference.updated`: the Review panel's reference catalog invalidates and refetches.
    pub fn note_references_updated(&mut self) -> bool {
        if let Some(m) = crate::files::split::ready_module(self) { return (m.note_references_updated)(self); }
        false
    }

    /// Compares `mode` in the routed session's review.
    pub fn set_review_change_mode(&mut self, mode: ChangeMode) {
        if let Some(m) = crate::files::split::ready_module(self) { (m.set_review_change_mode)(self, mode); }
    }

    pub fn set_session_change_mode(&mut self, sid: &str, mode: ChangeMode) {
        crate::files::split::set_session_change_mode(self, sid, mode, false);
    }

    pub fn set_review_diff_mode(&mut self, mode: DiffMode) {
        crate::files::split::set_review_diff_mode(self, mode);
    }

    /// Whether a horizontal layout flight or divider drag is moving the Review pane edge.
    pub(crate) fn review_width_flight_active(&self) -> bool {
        let side = self.kernel.slots.untracked(&crate::panels::SIDE);
        crate::view::sidebar::docked_flight(self)
            || side.is_side_flying()
            || side.chat_resize.dragging()
            || matches!(
                rune::Tracked::untracked(&self.gestures.sidebar_drag),
                crate::view::sidebar::Resize::Dragging(_)
            )
            || rune::Tracked::untracked(&self.workspace_panes.panel_sidebar).is_dragging()
    }

    fn live_review_base(&self) -> Option<&str> {
        match rune::Tracked::untracked(&self.source) {
            crate::Source::Live { server, .. } => Some(server.base.as_str()),
            crate::Source::Fixture => None,
        }
    }

    fn has_review_session(&self, sid: &str) -> bool {
        self.kernel
            .slots
            .try_untracked(&REVIEW)
            .and_then(|r| r.session_for(sid, self.live_review_base()))
            .is_some()
    }

    pub fn set_review_pane_width(&mut self, sid: &str, width: f32) -> bool {
        crate::files::split::ready_module(self).is_some_and(|m| (m.set_review_pane_width)(self, sid, width))
    }

    pub(crate) fn seed_review_pane_width(&mut self, sid: &str, width: f32) -> bool {
        crate::files::split::ready_module(self).is_some_and(|m| (m.seed_review_pane_width)(self, sid, width))
    }

    pub(crate) fn clear_deferred_review_pane_widths(&self) {
        if let Some(m) = crate::files::split::ready_module(self) { (m.clear_deferred_review_pane_widths)(self); }
    }

    pub(crate) fn sync_settled_review_pane_widths(&mut self) -> bool {
        crate::files::split::ready_module(self).is_some_and(|m| (m.sync_settled_review_pane_widths)(self))
    }

    /// Known settled diff-pane width for the built-in wide Review panel, derived from the
    /// current panel width minus any open `ui.panelSidebar` tree width. Returns `0.0` outside a
    /// measured wide window or during storybook stage captures.
    fn known_builtin_review_diff_width(&self) -> f32 {
        if self.narrow() || self.fixture_run.stage.is_some() {
            return 0.0;
        }
        let side = self.kernel.slots.untracked(&crate::panels::SIDE);
        let laid_w = side.laid_w.get();
        if !laid_w.is_finite() || laid_w <= 0.0 {
            return 0.0;
        }
        let in_bottom = self
            .panel_session_id()
            .and_then(|sid| side.sessions.get(sid))
            .is_some_and(|st| {
                crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, REVIEW_KEY)
                    == crate::panels::SessionPane::Bottom
            });
        let panel_w = if in_bottom {
            (laid_w - self.sidebar_shown_w() - 16.0).max(0.0)
        } else {
            self.side_width(laid_w)
        };
        crate::plugin_host::native::sidebar::review_diff_pane_width(self, panel_w)
    }

    pub fn set_review_expand_mode(&mut self, mode: ExpandMode) {
        crate::files::split::set_review_expand_mode(self, mode);
    }

    pub fn request_review_file_text(&mut self, f: usize) {
        if let Some(m) = crate::files::split::ready_module(self) { (m.request_review_file_text)(self, f); }
    }

    pub fn route_supports_review(&self) -> bool {
        matches!(*self.route, Route::Session { .. })
    }

    pub fn open_review_for_session(
        &mut self,
        sid: &str,
        mode: Option<ChangeMode>,
        view: Option<DiffMode>,
        path: Option<&str>,
        line: Option<u32>,
        tx: &mut Tx,
    ) {
        crate::files::split::open_review_for_session(self, sid, mode, view, path, line, tx);
    }

    pub(crate) fn expand_review_dir(&mut self, sid: &str, path: &str, open: bool) {
        crate::files::split::expand_review_dir(self, sid, path, open);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RehydrateCheckStamp {
    side: (u64, u64),
    review: (u64, u64),
    route: (u64, u64),
    layout: (u64, u64),
    plugins: (u64, u64),
    popup: (u64, u64),
    sessions: (u64, u64),
    source: (u64, u64),
    settings_pages: (u64, u64),
    plugin_renders: u64,
    plugin_epoch: u64,
    contrib_epoch: u64,
    flags: u8,
}

#[derive(Default)]
struct RehydrateCheckCache(std::cell::Cell<Option<RehydrateCheckStamp>>);

static REVIEW_REHYDRATE_STAMP: Slot<RehydrateCheckCache> = Slot::new();

#[inline]
fn rehydrate_check_stamp(s: &App) -> RehydrateCheckStamp {
    use rune::Tracked;
    let slots = &s.kernel.slots;
    let active_has_dir = s
        .active_session_id()
        .is_some_and(|sid| s.session_untracked(sid).is_some_and(|i| !i.directory.is_empty()));
    let flags = u8::from(s.narrow())
        | (u8::from(s.settings_open()) << 1)
        | (u8::from(s.fixture_run.stage.is_some()) << 2)
        | (u8::from(active_has_dir) << 3);
    RehydrateCheckStamp {
        side: crate::panels::structural_version(s),
        review: (slots.cell_id(&REVIEW), slots.version(&REVIEW)),
        route: (Tracked::id(&s.route), Tracked::version(&s.route)),
        layout: (Tracked::id(&s.layout), Tracked::version(&s.layout)),
        plugins: (Tracked::id(&s.plugins), Tracked::version(&s.plugins)),
        popup: (Tracked::id(&s.popup), Tracked::version(&s.popup)),
        sessions: crate::session_cost::sessions_structural_version(s),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        settings_pages: slots
            .try_tracked(&crate::settings::SETTINGS_PAGES)
            .map_or((0, 0), |t| (Tracked::id(t), Tracked::version(t))),
        // `plugin_host::ui::surfaces` bumps `plugins.renders` whenever a render updates `half.reads`.
        plugin_renders: Tracked::untracked(&s.plugins).renders.get(),
        plugin_epoch: crate::plugin_host::epoch(),
        contrib_epoch: crate::plugin_host::contrib::epoch(),
        flags,
    }
}

/// Synchronously resolves settled Review diff pane widths before `view()` / `DiffViewer::build`.
fn sync_settled_pane_widths(s: &mut App, tx: &mut Tx) -> bool {
    if s.sync_settled_review_pane_widths() {
        tx.instant();
        true
    } else {
        false
    }
}

/// Kernel feature registration for the Review changes engine.
pub struct ReviewFeature;

impl Feature<App> for ReviewFeature {
    fn id(&self) -> &'static str {
        "feature.review"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        builder.register_slot(&REVIEW);
        builder.register_slot(&REVIEW_REHYDRATE_STAMP);
        // Precaution: `panels.poll` reconciles side tabs and `files.split` drains the chunk first.
        builder
            .schedule(crate::tick::stage::REACT_PANELS, "review.poll", |s, _, tx| {
                crate::files::split::ready_module(s).is_some_and(|m| (m.poll_review)(s, tx))
            })
            .after("files.split");
    }
}

pub(crate) fn set_review_pane_width_impl(s: &mut App, sid: &str, width: f32) -> bool {
    if !s.has_review_session(sid) { return false; }
    let flight_active = s.review_width_flight_active();
    set_pane_width(s, sid, width, flight_active)
}

pub(crate) fn seed_review_pane_width_impl(s: &mut App, sid: &str, width: f32) -> bool {
    if s.review_width_flight_active() || !s.has_review_session(sid) { return false; }
    seed_pane_width(s, sid, width)
}

pub(crate) fn clear_deferred_review_pane_widths_impl(s: &App) {
    if let Some(review) = s.kernel.slots.try_untracked(&REVIEW) {
        review.clear_deferred_pane_widths(s.live_review_base());
    }
}

pub(crate) fn sync_settled_review_pane_widths_impl(s: &mut App) -> bool {
    if s.review_width_flight_active() { return false; }
    let live_base = s.live_review_base();
    let active_sid = match rune::Tracked::untracked(&s.route) {
        Route::Session { server, id }
            if live_base.is_none()
                || crate::servers::runtime::same_peer_key(server, s.checkout.active_untracked()) =>
        {
            id.clone()
        }
        _ => return false,
    };
    let mut changed = false;
    let active_had_deferred = s
        .kernel
        .slots
        .try_untracked(&REVIEW)
        .and_then(|r| r.session_for(&active_sid, live_base))
        .is_some_and(|sr| sr.deferred_pane_width.get().is_some());
    if s.kernel.slots.try_untracked(&REVIEW).is_some_and(|r| r.has_deferred_pane_width(live_base)) {
        changed |= flush_deferred_pane_widths(s);
    }
    if s.builtin_review_visible() {
        let known_w = s.known_builtin_review_diff_width();
        if known_w > 0.0 {
            if active_had_deferred {
                if let Some(sr) = s
                    .kernel
                    .slots
                    .try_untracked(&REVIEW)
                    .and_then(|r| r.session_for(&active_sid, s.live_review_base()))
                {
                    sr.seeded_pane_width.set(Some(known_w.to_bits()));
                }
            } else {
                changed |= seed_review_pane_width_impl(s, &active_sid, known_w);
            }
        }
    }
    changed
}

pub(crate) fn poll_system_impl(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = sync_settled_pane_widths(s, tx);
    let polled = poll(s, tx);
    changed |= polled;
    if polled {
        changed |= sync_settled_pane_widths(s, tx);
    }
    let needs_rehydrate = s.kernel.slots.try_untracked(&REVIEW).is_some_and(ReviewPane::needs_rehydrate_check);
    if needs_rehydrate {
        let stamp = rehydrate_check_stamp(s);
        let skip = s.kernel.slots.try_untracked(&REVIEW_REHYDRATE_STAMP).is_some_and(|c| c.0.get() == Some(stamp));
        if !skip {
            for sid in crate::plugin_host::native::diff::visible_diff_session_ids(s) {
                changed |= rehydrate_if_reclaimed(s, &sid, tx);
            }
            if s.builtin_review_visible()
                && let Some(sid) = s.active_session_id().map(str::to_owned)
            {
                changed |= rehydrate_if_reclaimed(s, &sid, tx);
            }
            let post = rehydrate_check_stamp(s);
            if let Some(c) = s.kernel.slots.try_untracked(&REVIEW_REHYDRATE_STAMP) {
                c.0.set(Some(post));
            }
        }
    } else if let Some(c) = s.kernel.slots.try_untracked(&REVIEW_REHYDRATE_STAMP) && c.0.get().is_some() {
        c.0.set(None);
    }
    changed
}
