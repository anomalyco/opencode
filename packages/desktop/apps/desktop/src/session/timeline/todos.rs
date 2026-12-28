//! Desktop host adapter for `opencode-feature-timeline-extras::todos`
//! (`features/timeline-extras`) and kernel registration for `TimelineExtrasFeature`.
//!
//! `TODO_TICKS`, `Status`, `Todo`, `current`, and the empty-todos `O(1)` fast path stay eager in
//! `app_bg.wasm`. Full todo plan caching, fill/strike animations, panel rendering, and
//! `<App as TodosHost>` vtable construction sit behind `#[rune::split("session_overlays")]` in
//! [`split`], shared with `view::tab_preview` and `tool_open`.

// deny instead of forbid: split expands #[rune::split] with #[allow(unsafe_code)].
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod activity_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod codemode_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod diff_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod file_tools_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod prompt_folds_split;
#[cfg(target_arch = "wasm32")]
mod prose_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod working_split;
pub(crate) mod split;

use opencode_feature_timeline_extras::todos::TodosHost;
pub use opencode_feature_timeline_extras::todos::{Status, Ticks, Todo, current};
use opencode_kernel::{CommandEntry, CommandTitle, EscapeLayer, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::model::Transcript;
use rune::{El, Tx};
use rune_knobs::Knobs;
use session_view::palette::Pal;

use crate::keymap::Bind;
use crate::pill_menu::PillMenu;
use crate::{App, Route};

pub(crate) static TODO_TICKS: Slot<Ticks> = Slot::new();

impl TodosHost for App {
    fn server_scope(&self) -> &str {
        crate::agent_rows::active_server_scope(self)
    }

    fn active_route_matches_server(&self) -> bool {
        crate::agent_rows::route_matches_active_server(self)
    }

    fn is_session_running(&self, id: &str) -> bool {
        self.running.contains(id)
    }

    fn transcript(&self, id: &str) -> Option<&Transcript> {
        rune::Tracked::untracked(&self.transcripts).get(id)
    }

    fn transcript_version(&self, id: &str) -> u64 {
        self.own_transcript_version(id)
    }

    fn transcript_summary_version(&self, id: &str) -> u64 {
        self.own_transcript_summary_version(id)
    }

    fn transcript_summary_changed_from(&self, id: &str, since: u64) -> Option<usize> {
        App::transcript_summary_changed_from(self, id, since)
    }

    fn transcript_changed_from(&self, id: &str, since: u64) -> Option<usize> {
        App::transcript_changed_from(self, id, since)
    }

    fn session_revert(&self, id: &str) -> Option<&str> {
        self.session_untracked(id).and_then(opencode_kit::model::SessionInfo::revert)
    }

    fn knobs(&self) -> &Knobs {
        &self.diag.knobs
    }

    fn todo_open(&self) -> bool {
        crate::pill_menu::is_open(self, PillMenu::Todos)
    }

    fn set_todo_open(&mut self, open: bool) {
        crate::pill_menu::set(self, PillMenu::Todos, open);
    }

    fn todo_ticks(&self) -> &Ticks {
        self.kernel.slots.get(&TODO_TICKS)
    }

    fn todo_ticks_mut(&mut self) -> &mut Ticks {
        self.kernel.slots.get_mut(&TODO_TICKS)
    }

    fn todo_chip(&self, p: &Pal, key: &str, label: String, open: bool) -> El {
        crate::subagents::chip(self, p, key, label, open)
    }
}

impl App {
    pub fn shown_todos(&self, id: &str) -> Vec<Todo> {
        split::todos_shown(self, id)
    }
}

pub fn rest(s: &App, keep: &dyn Fn(&str) -> bool) {
    split::todos_rest(s, keep);
}

#[cfg(feature = "perf-monitor")]
pub fn plan_cache_bytes() -> usize {
    split::todos_plan_cache_bytes()
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub fn session_todos(t: &Transcript, boundary: Option<&str>) -> Vec<Todo> {
    split::todos_session_todos(t, boundary)
}

pub fn sync(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    split::todos_sync(s, now, tx)
}

pub fn pill(s: &App, p: &Pal, id: &str) -> Option<El> {
    split::todos_pill(s, p, id)
}

pub fn panel(s: &App, p: &Pal, id: &str) -> Option<El> {
    split::todos_panel(s, p, id)
}

/// Kernel feature registration for session timeline extras (`todos` and `agent_rows`).
pub struct TimelineExtrasFeature;

impl Feature<App> for TimelineExtrasFeature {
    fn id(&self) -> &'static str {
        "feature.timeline_extras"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        // `use-session-commands.tsx:711-722`: its title says what it will do.
        builder.add_command(
            CommandEntry::<App>::from_key(
                "auto-accept",
                opencode_i18n::key!("command.permissions.autoaccept.enable"),
                crate::commands::order::AUTO_ACCEPT,
                |s, tx| s.toggle_auto_accept(tx),
            )
            .titled(|s| {
                CommandTitle::Key(match (
                    s.auto_accepting(),
                    matches!(*s.route, Route::Session { .. })
                        && s.active_session_id()
                            .and_then(|id| s.session(id).and_then(|i| s.project_for_session(i)))
                            .is_some(),
                ) {
                    (true, _) => opencode_i18n::key!("command.permissions.autoaccept.disable"),
                    (false, true) => opencode_i18n::key!("command.permissions.autoaccept.project"),
                    (false, false) => opencode_i18n::key!("command.permissions.autoaccept.enable"),
                })
            })
            .bind_id(Bind::AutoAccept.id())
            .when(|s| s.active_session_id().is_some()),
        );
        builder
            .register_slot(&crate::pill_menu::PILL_MENU)
            .register_slot(&TODO_TICKS)
            .register_slot(&split::SESSION_OVERLAYS_SPLIT)
            .register_slot(&crate::agent_rows::AGENT_ROWS)
            .register_slot(&crate::question::QUESTION)
            .register_slot(&crate::permission::PERMISSION_SENT);
        builder.register_overlay(
            OverlayRegistration::<App>::new("overlay.todos")
                .with_is_open(split::todos_overlay_is_open)
                .with_render(crate::overlays::layer::SURFACE_POPOVER, split::render_todos_overlay)
                .above("overlay.subagents"),
        );
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.todo",
                crate::overlays::escape_band::PAGE_POPOVER,
                split::todos_escape_active,
                |s, _, tx| {
                    tx.instant();
                    split::dismiss_todos(s);
                },
            )
            .after("escape.activity"),
        );
        // Intentional UX improvement over official Desktop's `SessionPermissionDock` (which leaves
        // Escape unbound while OpenCode TUI binds Escape to reject): Escape denies the waiting
        // permission request cleanly once higher overlays and page popovers are closed, instead of
        // falling through to session interrupt or leaving the prompt stuck.
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.permission",
                crate::overlays::escape_band::PAGE_POPOVER,
                crate::escape::permission_waiting,
                |s, ev, tx| {
                    if !crate::keys::is_bare_escape(ev, tx) {
                        return;
                    }
                    if let Some(id) = session_view::dock::permission::rendered_id(s) {
                        session_view::dock::permission::decide(s, &id, "reject", tx);
                    }
                },
            )
            .after("escape.find"),
        );
        builder
            .add_setup("session_overlays.waker", split::setup_waker)
            .add_rest("timeline_extras.todos", |s, keep| {
                rest(s, keep);
            })
            .add_close("timeline_extras.todos", split::todos_close);
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        builder.add_setup("workspace_markdown.eager", |_, _| prose_split::install_eager());
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            builder.add_setup("workspace_markdown.waker", prose_split::setup_waker);
            builder.add_close("workspace_markdown.close", prose_split::on_close);
            builder.add_setup("codemode_tools.waker", codemode_split::setup_waker);
            builder.add_close("codemode_tools.close", codemode_split::on_close);
            builder.add_setup("diff_render.waker", diff_split::setup_waker);
            builder.add_close("diff_render.close", diff_split::on_close);
            builder.add_setup("file_tools.waker", file_tools_split::setup_waker);
            builder.add_close("file_tools.close", file_tools_split::on_close);
            builder.add_setup("activity_rows.waker", activity_split::setup_waker);
            builder.add_close("activity_rows.close", activity_split::on_close);
            builder.add_setup("prompt_folds.waker", prompt_folds_split::setup_waker);
            builder.add_close("prompt_folds.close", prompt_folds_split::on_close);
            builder.add_setup("approval_dock.waker", approval_dock_split::setup_waker);
            builder.add_close("approval_dock.close", approval_dock_split::on_close);
            builder.add_setup("stream_motion.waker", working_split::setup_waker);
        }
        builder.schedule(crate::tick::stage::DERIVE_TIMELINE, "timeline_extras.todos", sync);
        builder.schedule(
            crate::tick::stage::DERIVE_TIMELINE,
            "question.confirm",
            crate::question::poll_confirm,
        );
        builder.schedule(
            crate::tick::stage::DERIVE_TIMELINE,
            "timeline_extras.agent_rows",
            |s, _, tx| {
                let ticked = crate::agent_rows::poll(s, tx);
                if ticked
                    && s.settings.timeline_tiles()
                    && !*s.appearance_state.reduced_motion
                    && session_view::activity::tiles::timer_of(&s.diag.knobs)
                        == session_view::activity::tiles::SubagentTimer::Rolling
                    && !matches!(s.kernel.slots.untracked(&crate::events::TAIL_CHANGE), crate::events::TailChange::Page)
                {
                    tx.animated();
                }
                ticked
            },
        );
    }
}

/// Multiplexed lazy Wasm split driver (`#[rune::split("approval_dock")]`) shared by
/// `session_view::dock` and `session_view::question_row`, mirroring `media_split.rs` so each
/// consumer tracks its own demand and failure state over one `HookSplitSpec`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod approval_dock_split {
    use std::cell::Cell;

    use opencode_kernel::Slot;
    use rune::{Tx, WakeKey, Waker};
    use session_view::dock::{self, DockLoadState};
    use session_view::question_row::{self, QuestionRowLoadState};

    use crate::App;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant, reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"aprvdoc0"`, LSB `0`).
    const WAKE_KEY: WakeKey = WakeKey::new(0x6170_7276_646f_6330);
    const DOCK_SURFACE: &str = "the approval dock";
    const ROW_SURFACE: &str = "question rows";

    const DOCK: u8 = 1 << 0;
    const ROW: u8 = 1 << 1;

    const FAIL_NONE: u8 = 0;
    const FAIL_TRANSIENT: u8 = 1;
    const FAIL_STALE: u8 = 2;

    static SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        /// Consumers (`DOCK` / `ROW`) participating in the active attempt.
        static IN_FLIGHT: Cell<u8> = const { Cell::new(0) };
        /// Consumers whose attempt already failed (`FAIL_TRANSIENT` or `FAIL_STALE`).
        static ATTEMPTED: Cell<u8> = const { Cell::new(0) };
        /// Last recorded failure class while unsettled (`FAIL_NONE`, `FAIL_TRANSIENT`, or `FAIL_STALE`).
        static FAILURE: Cell<u8> = const { Cell::new(FAIL_NONE) };
        /// Consumers whose bridge transitioned to `Failed` in the most recent `set_failed` call.
        static LAST_FAILED: Cell<u8> = const { Cell::new(0) };
        /// Unattempted consumers that hit an already-recorded terminal stale-build failure in `poll`.
        static STALE_NOTIFY: Cell<u8> = const { Cell::new(0) };
        /// Mirrors `HookSplitLocal`'s closed state so `discard_closed` never mutates attempt tracking.
        static CLOSED: Cell<bool> = const { Cell::new(false) };
        /// Set once `install_hooks` installs both hook tables (neither bridge exposes `is_ready()`).
        static READY: Cell<bool> = const { Cell::new(false) };
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &SPLIT, local: &LOCAL, wake_key: WAKE_KEY, load: load_boxed, poll_fn: poll,
        register_host, has_request, take_requests, set_loading, set_failed,
        on_close_discard: Some(dock::reset_on_close),
        mode: HookMode::Retryable {
            surface: DOCK_SURFACE,
            // Keep the host waker attached after a stale-build failure so an unattempted sibling
            // still wakes `poll` and transitions to `Failed { stale: true }` via `STALE_NOTIFY`;
            // `take_requests` returns `(false, false)` under `FAIL_STALE` so no second toast fires.
            stale_toast: StaleToast::OnRetry,
            on_failed: Some(|s, tx, changed| {
                let failed = LAST_FAILED.replace(0);
                if changed { repaint_deferred(s, tx, failed); }
            }),
            on_retry_pending: Some(|s, tx| repaint_deferred(s, tx, IN_FLIGHT.get())),
        },
    };

    fn consumer_mask(dock: bool, row: bool) -> u8 {
        (if dock { DOCK } else { 0 }) | (if row { ROW } else { 0 })
    }

    fn clear_demand() {
        IN_FLIGHT.set(0);
        ATTEMPTED.set(0);
        FAILURE.set(FAIL_NONE);
        LAST_FAILED.set(0);
        STALE_NOTIFY.set(0);
    }

    fn apply_loading(mask: u8) {
        if mask & DOCK != 0 { dock::set_load_state(DockLoadState::Loading); }
        if mask & ROW != 0 { question_row::set_load_state(QuestionRowLoadState::Loading); }
    }

    fn register_host() {
        dock::register_host(|| SPEC.wake(), |h| reload_or_toast(h, DOCK_SURFACE));
        question_row::register_host(|| SPEC.wake(), |h| reload_or_toast(h, ROW_SURFACE));
    }

    fn has_request() -> bool { dock::has_request() || question_row::has_request() }

    fn take_requests() -> (bool, bool) {
        let (dock_load, dock_retry) = dock::take_requests();
        let (row_load, row_retry) = question_row::take_requests();
        if CLOSED.get() { return (false, false); }
        let load_mask = consumer_mask(dock_load, row_load);
        let retry_mask = consumer_mask(dock_retry, row_retry);
        if (load_mask | retry_mask) == 0 { return (false, false); }
        let attempted = ATTEMPTED.get();
        let failure = FAILURE.get();
        if failure == FAIL_STALE {
            let fresh = load_mask & !attempted;
            if fresh != 0 {
                ATTEMPTED.set(attempted | fresh);
                STALE_NOTIFY.set(STALE_NOTIFY.get() | fresh);
                if fresh & DOCK != 0 { dock::set_load_state(DockLoadState::Failed { stale: true }); }
                if fresh & ROW != 0 { question_row::set_load_state(QuestionRowLoadState::Failed { stale: true }); }
            }
            return (false, false);
        }
        let demanding = (load_mask & !attempted) | retry_mask;
        if demanding == 0 { return (false, false); }
        if failure == FAIL_TRANSIENT {
            // First demand from the other consumer gets one retry without disturbing the
            // already-failed consumer; repeated passive demands stay gated until explicit retry.
            IN_FLIGHT.set(demanding);
            ATTEMPTED.set(attempted & !retry_mask);
            return (true, true);
        }
        let prev_flight = IN_FLIGHT.get();
        if prev_flight == 0 && load_mask == 0 { return (false, false); }
        IN_FLIGHT.set(prev_flight | demanding);
        ATTEMPTED.set(attempted & !retry_mask);
        if prev_flight != 0 { apply_loading(demanding & !prev_flight); }
        (dock_load || row_load, dock_retry || row_retry)
    }

    fn set_loading() {
        FAILURE.set(FAIL_NONE);
        LAST_FAILED.set(0);
        apply_loading(IN_FLIGHT.get());
    }

    fn set_failed(stale: bool) {
        let active = IN_FLIGHT.replace(0);
        let failed = ATTEMPTED.get() | active;
        ATTEMPTED.set(failed);
        FAILURE.set(if stale { FAIL_STALE } else { FAIL_TRANSIENT });
        // Keep untouched consumers `Idle` so their first demand still triggers an attempt; when a
        // later attempt observes a terminal stale build, upgrade any earlier transient failure too.
        let notify = if stale { failed } else { active };
        LAST_FAILED.set(notify);
        if notify & DOCK != 0 { dock::set_load_state(DockLoadState::Failed { stale }); }
        if notify & ROW != 0 { question_row::set_load_state(QuestionRowLoadState::Failed { stale }); }
    }

    fn repaint(s: &App, tx: &mut Tx) {
        s.kernel.slots.touch(&crate::question::QUESTION);
        invalidate_instant(tx);
    }

    fn repaint_deferred(s: &App, tx: &mut Tx, mask: u8) {
        if mask & DOCK != 0 && dock::has_deferred() {
            repaint(s, tx);
        } else if mask & ROW != 0 && question_row::has_deferred() {
            invalidate_instant(tx);
        }
    }

    fn install_hooks(s: &mut App, tx: &mut Tx) {
        clear_demand();
        dock::install_split_hooks::<App>();
        dock::set_load_state(DockLoadState::Ready);
        question_row::install_split_hooks::<App>();
        question_row::set_load_state(QuestionRowLoadState::Ready);
        READY.set(true);
        let dock_deferred = dock::take_deferred();
        let row_deferred = question_row::take_deferred();
        if dock_deferred || row_deferred { repaint(s, tx); }
        tx.instant();
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;
        #[rune::split("approval_dock")]
        pub(super) async fn load_approval_dock_module() -> HookModule { HookModule(install_hooks) }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_approval_dock_module()) }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let mut changed = SPEC.poll(s, tx);
        let notified = STALE_NOTIFY.replace(0);
        if notified != 0 {
            repaint_deferred(s, tx, notified);
            changed = true;
        }
        changed
    }

    pub(super) fn setup_waker(s: &mut App, waker: Waker) {
        CLOSED.set(false);
        SPEC.setup_waker(s, waker);
    }

    pub(super) fn on_close(s: &mut App) {
        CLOSED.set(true);
        SPEC.on_close(s);
        if READY.get() { return; }
        let _discarded = question_row::take_deferred();
        LAST_FAILED.set(0);
        STALE_NOTIFY.set(0);
        if FAILURE.get() == FAIL_STALE {
            IN_FLIGHT.set(0);
            return;
        }
        let active = IN_FLIGHT.replace(0) | ATTEMPTED.replace(0);
        FAILURE.set(FAIL_NONE);
        if let Some(driver) = s.kernel.slots.try_get_mut_untracked(&SPLIT) {
            driver.disarm();
            *driver = HookSplitDriver::default();
        }
        if active & DOCK != 0 { dock::set_load_state(DockLoadState::Idle); }
        if active & ROW != 0 { question_row::set_load_state(QuestionRowLoadState::Idle); }
    }
}
