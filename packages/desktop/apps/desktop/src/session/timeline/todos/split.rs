//! Shared lazy WebAssembly code-splitting boundary (`#[rune::split("session_overlays")]`) for
//! `view::tab_preview`, `todos`, `tool_open`, and `agent_rows`.
//!
//! Frame-0 state and `O(1)` fast paths stay eager in `app_bg.wasm`: `Preview` / `TAB_PREVIEW_POPUP`,
//! `TODO_TICKS` / `Status` / `Todo` / `current`, `AGENT_ROWS` / `Live` / `Run` / `step_of` /
//! `step_of_summary`, `tool_open::relative`, and lightweight unloaded pill/button shells (so cached
//! timeline rows and `pills_region` never drop buttons or memoize empty counts across chunk load).
//! All `<App as TabPreviewHost>`, `<App as TodosHost>`, and `<App as AgentRowsHost>` coercions,
//! `opencode-feature-tab-preview` hover/card logic, `opencode-feature-timeline-extras` todo and
//! agent-row animations/transitions/polls/plan cache, and `tool_open`'s diff-anchor parsing,
//! snapshot destination resolution, file-actions popup, and side-pane opener sit behind this chunk.
//! On native desktop and unsplit web builds, [`eager_module`] returns the `Copy` vtable
//! synchronously in zero frames via `OnceLock`.

// deny instead of forbid: split expands #[rune::split] with #[allow(unsafe_code)].
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod actions;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod pending;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod unloaded;
mod vtable;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod wake;

use std::sync::Arc;
#[cfg(any(not(all(target_arch = "wasm32", rune_wasm_split)), feature = "perf-monitor"))]
use std::sync::OnceLock;

use opencode_feature_timeline_extras::todos::Todo;
use opencode_kernel::Slot;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
use opencode_kit::model::Transcript;
use opencode_ui::palette::Pal;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, Transition, Tx, Waker, el};
use session_view::ChangedFile;
use vtable::SessionOverlaysModule;

use crate::pill_menu::PillMenu;
use crate::surfaces::split::LoadPhase;
use crate::tool_open::Target;
use crate::{App, Route};

/// Per-window split slot and deferred interaction state (`0` new `App` fields).
pub(super) static SESSION_OVERLAYS_SPLIT: Slot<SessionOverlaysSplit> = Slot::new_untracked_mut();

#[cfg(all(target_arch = "wasm32", rune_wasm_split, feature = "perf-monitor"))]
static PLAN_CACHE_BYTES: OnceLock<fn() -> usize> = OnceLock::new();

/// Per-window loader slot and lazy coordination state stored in [`SESSION_OVERLAYS_SPLIT`].
pub(super) struct SessionOverlaysSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<SessionOverlaysModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy: lazy::State,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    extras: extras::State,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for SessionOverlaysSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_session_overlays_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            lazy: lazy::State::default(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            extras: extras::State::default(),
            phase: LoadPhase::Idle,
        }
    }
}

mod loader {
    use super::vtable::{SessionOverlaysModule, build_module};

    #[rune::split("session_overlays")]
    pub(super) async fn load_session_overlays_module() -> SessionOverlaysModule {
        build_module()
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn eager_module() -> SessionOverlaysModule {
    static MOD: OnceLock<SessionOverlaysModule> = OnceLock::new();
    *MOD.get_or_init(vtable::build_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<SessionOverlaysModule> {
    let st = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

/// Wires the window waker (and, on split `wasm32`, a coalesced `App::deliverer` wake so chunk
/// completion and retry/timeout deadlines run even while `tab_preview.poll`,
/// `timeline_extras.todos`, and `timeline_extras.agent_rows` are gated by `SKIP_QUIET` /
/// `SKIP_TIMELINE_QUIET`).
pub(crate) fn setup_waker(s: &mut App, w: Waker) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        rune::split::set_stale_build_waker(w);
        lazy::setup_waker(s);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        rune::split::set_stale_build_waker(w.clone());
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        st.slot.set_waker(w);
        st.phase = LoadPhase::Initialized;
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn on_close(s: &mut App) {
    lazy::on_close(s);
}

// ---------------------------------------------------------------------------------------------
// Tab preview

pub(crate) fn tab_preview_poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().tp_poll)(s, now, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let slot_changed = lazy::poll(s, tx);
        if let Some(m) = ready_module(s) {
            return (m.tp_poll)(s, now, tx) || slot_changed;
        }
        slot_changed
    }
}

pub(crate) fn tab_preview_view(s: &App, p: &Arc<Pal>, cx: &mut Cx<App>) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().tp_view)(s, p, cx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::ready_tracked(s).and_then(|m| (m.tp_view)(s, p, cx))
}

pub(crate) fn tab_preview_scroll_wheel(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().tp_scroll_wheel)(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        actions::clear_pending_hover(s, None);
        (m.tp_scroll_wheel)(s, tx);
    } else {
        actions::on_scroll_wheel(s, tx);
        lazy::sync_wake_after_clear(s, Some(tx));
    }
}

pub(crate) fn tab_preview_pointer_moved(s: &App, at: [f32; 2], tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().tp_pointer_moved)(s, at, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.tp_pointer_moved)(s, at, tx);
    } else {
        actions::on_pointer_moved(s, at, tx);
    }
}

pub(crate) fn tab_preview_pointer_pressed(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().tp_pointer_pressed)(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        actions::clear_pending_hover(s, None);
        (m.tp_pointer_pressed)(s, tx);
    } else {
        actions::on_pointer_pressed(s);
        lazy::sync_wake_after_clear(s, Some(tx));
    }
}

pub(crate) fn tab_preview_hover(s: &mut App, id: &str, inside: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().tp_hover)(s, id, inside, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        actions::clear_pending_hover(s, (!inside).then_some(id));
        (m.tp_hover)(s, id, inside, tx);
    } else {
        let anchor = format!("t-{id}");
        actions::request_hover_at(s, id, &anchor, inside, tx);
        lazy::sync_wake_after_clear(s, Some(tx));
    }
}

pub(crate) fn tab_preview_hover_at(s: &mut App, id: &str, anchor: &str, inside: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().tp_hover_at)(s, id, anchor, inside, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        actions::clear_pending_hover(s, (!inside).then_some(id));
        (m.tp_hover_at)(s, id, anchor, inside, tx);
    } else {
        actions::request_hover_at(s, id, anchor, inside, tx);
        lazy::sync_wake_after_clear(s, Some(tx));
    }
}

pub(crate) fn tab_preview_clear(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().tp_clear)(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        actions::clear_pending_hover(s, None);
        (m.tp_clear)(s, tx);
    } else {
        actions::on_clear_preview(s);
        lazy::sync_wake_after_clear(s, Some(tx));
    }
}

pub(crate) fn tab_previewed_tab(s: &App) -> Option<&str> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().tp_previewed_tab)(s)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready_module(s).and_then(|m| (m.tp_previewed_tab)(s))
}

// ---------------------------------------------------------------------------------------------
// Todos

pub(super) fn todos_shown(s: &App, id: &str) -> Vec<Todo> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().todos_shown)(s, id)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.todos_shown)(s, id)
    } else {
        unloaded::shown_todos(s, id)
    }
}

pub(super) fn todos_rest(s: &App, keep: &dyn Fn(&str) -> bool) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().todos_rest)(s, keep);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.todos_rest)(s, keep);
    }
}

pub(super) fn todos_close(s: &mut App) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().todos_close)(s);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = ready_module(s) {
            (m.todos_close)(s);
        }
        lazy::on_close(s);
    }
}

#[cfg(feature = "perf-monitor")]
pub(super) fn todos_plan_cache_bytes() -> usize {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().todos_plan_cache_bytes)()
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    PLAN_CACHE_BYTES.get().map_or(0, |f| f())
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(super) fn todos_session_todos(t: &Transcript, boundary: Option<&str>) -> Vec<Todo> {
    (eager_module().todos_session_todos)(t, boundary)
}

pub(super) fn todos_sync(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().todos_sync)(s, now, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let slot_changed = lazy::poll(s, tx);
        if let Some(m) = ready_module(s) {
            return (m.todos_sync)(s, now, tx) || slot_changed;
        }
        actions::sync_todos_unloaded(s, tx) || slot_changed
    }
}

pub(super) fn todos_pill(s: &App, p: &Pal, id: &str) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().todos_pill)(s, p, id)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.todos_pill)(s, p, id)
    } else {
        unloaded::pill(s, p, id)
    }
}

pub(super) fn todos_panel(s: &App, p: &Pal, id: &str) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().todos_panel)(s, p, id)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready_module(s).and_then(|m| (m.todos_panel)(s, p, id))
}

fn dismiss_todos_scrim() -> El {
    el().key("todo-dismiss")
        .a11y_hidden()
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .transition(Transition::none())
        .on_background_press(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            dismiss_todos(s);
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            actions::dismiss_todos(s, Some(tx));
        })
}

fn render_ready_todos_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    let p = &crate::palette::pal(s.dark(cx));
    if let Route::Session { id, .. } = &*s.route
        && let Some(panel) = super::panel(s, p, id)
    {
        vec![dismiss_todos_scrim(), panel]
    } else {
        Vec::new()
    }
}

pub(super) fn todos_overlay_is_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        matches!(*s.route, Route::Session { .. }) && crate::pill_menu::is_open(s, PillMenu::Todos)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    actions::todos_overlay_is_open(s)
}

pub(super) fn render_todos_overlay(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        render_ready_todos_overlay(s, cx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if lazy::ready_tracked(s).is_some() {
        render_ready_todos_overlay(s, cx)
    } else {
        actions::render_pending_todos_overlay(s, cx)
    }
}

pub(super) fn todos_escape_active(s: &App) -> bool {
    crate::pill_menu::is_open(s, PillMenu::Todos)
}

pub(super) fn dismiss_todos(s: &mut App) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    crate::pill_menu::close(s, PillMenu::Todos);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    actions::dismiss_todos(s, None);
}

// ---------------------------------------------------------------------------------------------
// Tool open

pub(crate) fn tool_step_target(s: &App, id: &str) -> Option<Target> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().tool_step_target)(s, id)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready_module(s).and_then(|m| (m.tool_step_target)(s, id))
}

pub(crate) fn press_tool_step(s: &mut App, id: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().tool_press_step)(s, id, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.tool_press_step)(s, id, tx);
    } else {
        actions::request_press_tool_step(s, id, tx);
    }
}

pub(crate) fn open_tool_step(s: &mut App, step: &str, target: Target, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().tool_open_step)(s, step, target, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.tool_open_step)(s, step, target, tx);
    } else {
        actions::request_open_tool_step(s, step, target, tx);
    }
}

pub(crate) fn open_file_actions(
    s: &mut App,
    session: &str,
    anchor: &str,
    file: &ChangedFile,
    tx: &mut Tx,
) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().tool_open_file_actions)(s, session, anchor, file, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.tool_open_file_actions)(s, session, anchor, file, tx);
    } else {
        actions::request_file_actions(s, session, anchor, file, tx);
    }
}

pub(crate) fn dismiss_tool_step(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().tool_dismiss_step)(s, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        let _cancelled = actions::cancel_pending_tool_open(s, tx);
        (m.tool_dismiss_step)(s, tx)
    } else {
        let cancelled = actions::cancel_pending_tool_open(s, tx);
        lazy::sync_wake_after_clear(s, Some(tx));
        cancelled
    }
}

pub(crate) fn has_pending_tool_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        let _app = s;
        false
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    actions::has_pending_tool_open(s)
}

pub(crate) fn cancel_pending_tool_open(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        let _unused = (s, tx);
        false
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let cancelled = actions::cancel_pending_tool_open(s, tx);
        lazy::sync_wake_after_clear(s, Some(tx));
        cancelled
    }
}

// ---------------------------------------------------------------------------------------------
// Agent rows (split-wasm unloaded coordination)

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod extras {
    use std::cell::Cell;
    use std::collections::VecDeque;

    use opencode_kit::servers::ServerKey;
    use rune::Tx;
    use serde_json::Value;

    use super::pending::ServerOrigin;
    use super::vtable::SessionOverlaysModule;
    use super::{SESSION_OVERLAYS_SPLIT, lazy};
    use crate::App;
    use crate::servers::runtime::{signed_out, with_server_no_snap};

    const MAX_AGENT_NOTES: usize = 512;

    struct AgentNote {
        server: ServerKey,
        origin: ServerOrigin,
        now_ms: i64,
        ty: &'static str,
        data: Value,
        sid: String,
    }

    struct NowMsGuard<'a> {
        app: &'a mut App,
        prev: i64,
    }

    impl Drop for NowMsGuard<'_> {
        fn drop(&mut self) {
            *self.app.now_ms = self.prev;
        }
    }

    #[derive(Default)]
    pub(super) struct State {
        agent_rows_dirty: Cell<bool>,
        agent_notes: VecDeque<AgentNote>,
    }

    impl State {
        pub(super) fn has_demand(&self) -> bool {
            self.agent_rows_dirty.get() || !self.agent_notes.is_empty()
        }

        pub(super) fn has_dead_notes(&self) -> bool {
            self.agent_notes.iter().any(|n| !n.origin.is_live_and_signed_in())
        }

        pub(super) fn prune_dead_notes(&mut self) -> bool {
            let before = self.agent_notes.len();
            self.agent_notes.retain(|n| n.origin.is_live_and_signed_in());
            self.agent_notes.len() != before
        }

        pub(super) fn clear_queued(&mut self) -> bool {
            let had = !self.agent_notes.is_empty();
            self.agent_notes.clear();
            had
        }

        pub(super) fn clear_all(&mut self) -> bool {
            let had_dirty = self.agent_rows_dirty.replace(false);
            self.clear_queued() || had_dirty
        }

        fn take_all(&mut self) -> Self {
            Self {
                agent_rows_dirty: Cell::new(self.agent_rows_dirty.replace(false)),
                agent_notes: std::mem::take(&mut self.agent_notes),
            }
        }
    }

    fn replay_agent_note(s: &mut App, m: SessionOverlaysModule, note: AgentNote) -> bool {
        if !note.origin.is_live_and_signed_in() {
            return false;
        }
        let run = |app: &mut App| {
            if !note.origin.matches_active(app) {
                return false;
            }
            let prev = *app.now_ms;
            *app.now_ms = note.now_ms;
            let guard = NowMsGuard { app, prev };
            (m.ar_note_agent)(guard.app, note.ty, &note.data, &note.sid)
        };
        if *s.checkout.active_untracked() == note.server {
            return run(s);
        }
        let Some(current) = s.checkout.resolve_server(&note.server) else { return false };
        if signed_out(&current) || current != note.server {
            return false;
        }
        with_server_no_snap(s, &current, run).unwrap_or(false)
    }

    pub(super) fn flush(s: &mut App, m: SessionOverlaysModule, tx: &mut Tx) -> bool {
        let has_any = s
            .kernel
            .slots
            .try_untracked(&SESSION_OVERLAYS_SPLIT)
            .is_some_and(|st| st.extras.has_demand());
        if !has_any {
            return false;
        }
        let Some(batch) = s
            .kernel
            .slots
            .try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT)
            .map(|st| st.extras.take_all())
        else {
            return false;
        };
        let mut changed = false;
        for note in batch.agent_notes {
            changed |= replay_agent_note(s, m, note);
        }
        if batch.agent_rows_dirty.get() {
            if s.kernel.slots.try_untracked(&crate::agent_rows::AGENT_ROWS).is_some() {
                s.kernel.slots.touch(&crate::agent_rows::AGENT_ROWS);
            }
            tx.invalidate_memos_by_prefix("");
            changed = true;
        }
        changed
    }

    pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        lazy::poll(s, tx)
    }

    pub(crate) fn schedule_bg_load(s: &App) {
        lazy::maybe_schedule_background_load(s);
    }

    pub(crate) fn warm_load(s: &mut App, tx: &mut Tx) {
        lazy::warm_load(s, tx);
    }

    pub(crate) fn mark_agent_rows_read(s: &App) {
        if let Some(st) = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT)
            && !lazy::is_slot_stale(st)
        {
            st.extras.agent_rows_dirty.set(true);
        }
    }

    pub(crate) fn has_dirty_agent_rows(s: &App) -> bool {
        s.kernel
            .slots
            .try_untracked(&SESSION_OVERLAYS_SPLIT)
            .is_some_and(|st| st.extras.agent_rows_dirty.get())
    }

    pub(crate) fn queue_agent_note(s: &mut App, ty: &'static str, data: Value, sid: &str) {
        if s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(lazy::is_slot_stale) {
            return;
        }
        let server = s.checkout.active_untracked().clone();
        let origin = ServerOrigin::capture_active(s);
        let now_ms = *s.now_ms;
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        if st.extras.agent_notes.len() >= MAX_AGENT_NOTES {
            let drop_idx = st
                .extras
                .agent_notes
                .iter()
                .position(|n| n.ty != "session.execution.started")
                .unwrap_or(0);
            let _dropped = st.extras.agent_notes.remove(drop_idx);
        }
        st.extras.agent_notes.push_back(AgentNote {
            server,
            origin,
            now_ms,
            ty,
            data,
            sid: sid.to_owned(),
        });
        lazy::maybe_schedule_background_load(s);
    }

    pub(crate) fn forget_agent_notes(s: &mut App, child: &str) {
        let has_child = s
            .kernel
            .slots
            .try_untracked(&SESSION_OVERLAYS_SPLIT)
            .is_some_and(|st| st.extras.agent_notes.iter().any(|n| n.sid == child));
        if !has_child {
            return;
        }
        let mut notes = s
            .kernel
            .slots
            .try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT)
            .map(|st| std::mem::take(&mut st.extras.agent_notes))
            .unwrap_or_default();
        let before = notes.len();
        notes.retain(|n| !(n.sid == child && n.origin.matches_active(s)));
        let dropped = notes.len() != before;
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT) {
            st.extras.agent_notes = notes;
        }
        if dropped {
            lazy::sync_wake_after_clear(s, None);
        }
    }
}
