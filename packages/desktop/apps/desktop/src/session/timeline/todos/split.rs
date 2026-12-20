//! Shared lazy WebAssembly code-splitting boundary (`#[rune::split("session_overlays")]`) for
//! `view::tab_preview`, `todos`, `tool_open`, `agent_rows`, `question`, and `auto_accept`.
//!
//! Frame-0 state and `O(1)` fast paths stay eager in `app_bg.wasm`: `Preview` / `TAB_PREVIEW_POPUP`,
//! `TODO_TICKS` / `Status` / `Todo` / `current`, `AGENT_ROWS` / `Live` / `Run` / `step_of` /
//! `step_of_summary`, `QUESTION` / `Dock` / `reply` / synchronous `asking` & `face_transition`,
//! synchronous `auto_accept` settings checks and `auto_answer`, `tool_open::relative`, and
//! lightweight unloaded pill/button shells. All `<App as TabPreviewHost>`, `<App as TodosHost>`,
//! `<App as AgentRowsHost>`, `<App as QuestionHost>`, and `<App as AutoAcceptHost>` coercions,
//! `opencode-feature-tab-preview` hover/card logic, `opencode-feature-timeline-extras`
//! todo/agent-row/question/auto-accept transitions and polls, and `tool_open` sit behind this
//! chunk. On native and unsplit web, [`eager_module`] returns the `Copy` vtable via `OnceLock`.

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
        extras::ensure_waker(s);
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
    extras::on_close(s);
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
        let slot_changed = extras::poll_with_extras(s, tx);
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
        on_close(s);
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
        let slot_changed = extras::poll_with_extras(s, tx);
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
            dismiss_todos(s);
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
    actions::dismiss_todos(s);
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
        actions::cancel_pending_tool_open(s, tx)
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
    actions::cancel_pending_tool_open(s, tx)
}

// ---------------------------------------------------------------------------------------------
// Agent rows, question, and auto-accept (split-wasm unloaded coordination)

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod extras {
    use std::cell::Cell;
    use std::collections::VecDeque;

    use rune::{Key, KeyEvent, Tx};
    use serde_json::Value;

    use super::pending::ServerOrigin;
    use super::vtable::SessionOverlaysModule;
    use super::{SESSION_OVERLAYS_SPLIT, lazy, ready_module, wake};
    use crate::App;
    use crate::surfaces::split::{LoadPhase, MAX_PENDING_ACTIONS, toast_load_failure};

    const MAX_AGENT_NOTES: usize = 128;

    pub(crate) enum QuestionOp {
        Type(String),
        GoLast,
        LeaveField,
    }

    struct AgentNote { origin: ServerOrigin, ty: &'static str, data: Value, sid: String }
    struct Morph { origin: ServerOrigin, face_id: String }
    struct QOp { origin: ServerOrigin, form_id: String, op: QuestionOp }
    struct QKey { origin: ServerOrigin, form_id: String, event: KeyEvent }
    struct ToggleToast { origin: ServerOrigin, active: bool, has_project: bool }

    #[derive(Default)]
    pub(super) struct State {
        waker_hooked: bool,
        agent_rows_dirty: Cell<bool>,
        agent_notes: VecDeque<AgentNote>,
        morph: Option<Morph>,
        question_ops: VecDeque<QOp>,
        question_keys: VecDeque<QKey>,
        toggle_toast: Option<ToggleToast>,
    }

    impl State {
        fn has_queued(&self) -> bool {
            !self.agent_notes.is_empty()
                || self.morph.is_some()
                || !self.question_ops.is_empty()
                || !self.question_keys.is_empty()
                || self.toggle_toast.is_some()
        }

        fn clear_queued(&mut self) -> bool {
            let had_keys = !self.question_keys.is_empty();
            self.agent_notes.clear();
            self.morph = None;
            self.question_ops.clear();
            self.question_keys.clear();
            self.toggle_toast = None;
            had_keys
        }

        fn clear_all(&mut self) -> bool {
            self.agent_rows_dirty.set(false);
            self.clear_queued()
        }

        fn take_all(&mut self) -> Self {
            Self {
                waker_hooked: false,
                agent_rows_dirty: Cell::new(self.agent_rows_dirty.replace(false)),
                agent_notes: std::mem::take(&mut self.agent_notes),
                morph: self.morph.take(),
                question_ops: std::mem::take(&mut self.question_ops),
                question_keys: std::mem::take(&mut self.question_keys),
                toggle_toast: self.toggle_toast.take(),
            }
        }
    }

    fn is_stale(s: &App) -> bool {
        s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(lazy::is_slot_stale)
    }

    pub(super) fn ensure_waker(s: &mut App) {
        if s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).is_some_and(|st| st.extras.waker_hooked) {
            return;
        }
        lazy::setup_waker(s);
        let schedule = wake::build_poll_waker(s, poll_with_extras);
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        st.slot.set_waker(schedule);
        st.extras.waker_hooked = true;
    }

    pub(super) fn on_close(s: &mut App) {
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT) {
            let _dropped = st.extras.clear_all();
        }
    }

    fn clear_if_failed(s: &mut App) {
        let failed = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT).and_then(|st| match st.phase {
            LoadPhase::Failed { stale } if st.extras.has_queued() || (stale && st.extras.agent_rows_dirty.get()) => Some(stale),
            _ => None,
        });
        let Some(stale) = failed else { return };
        let had_keys = s
            .kernel
            .slots
            .try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT)
            .is_some_and(|st| if stale { st.extras.clear_all() } else { st.extras.clear_queued() });
        if had_keys {
            toast_load_failure(s, lazy::SURFACE_NAME, stale);
        }
    }

    fn flush(s: &mut App, m: SessionOverlaysModule, tx: &mut Tx) -> bool {
        let has_any = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT)
            .is_some_and(|st| st.extras.agent_rows_dirty.get() || st.extras.has_queued());
        if !has_any {
            return false;
        }
        let Some(batch) = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT).map(|st| st.extras.take_all()) else {
            return false;
        };
        let mut changed = false;
        for note in batch.agent_notes {
            if note.origin.matches_active(s) {
                changed |= (m.ar_note_agent)(s, note.ty, &note.data, &note.sid);
            }
        }
        if batch.agent_rows_dirty.get() && s.kernel.slots.try_untracked(&crate::agent_rows::AGENT_ROWS).is_some() {
            s.kernel.slots.touch(&crate::agent_rows::AGENT_ROWS);
            changed = true;
        }
        if let Some(morph) = batch.morph
            && morph.origin.matches_active(s)
            && s.dock_face_str() == Some(morph.face_id.as_str())
        {
            (m.q_morph)(s, tx);
            changed = true;
        }
        for item in batch.question_ops {
            if item.origin.matches_active(s) && crate::question::active_question_id(s).as_deref() == Some(item.form_id.as_str()) {
                match item.op {
                    QuestionOp::Type(text) => (m.q_type_text)(s, &text),
                    QuestionOp::GoLast => (m.q_go_last)(s),
                    QuestionOp::LeaveField => (m.q_leave_field)(s),
                }
                changed = true;
            }
        }
        for item in batch.question_keys {
            if item.origin.matches_active(s) && crate::question::active_question_id(s).as_deref() == Some(item.form_id.as_str()) {
                changed |= (m.q_key)(s, &item.event, tx);
            }
        }
        if let Some(toast) = batch.toggle_toast && toast.origin.matches_active(s) {
            (m.aa_toast_toggled)(s, toast.active, toast.has_project);
            changed = true;
        }
        changed
    }

    pub(super) fn poll_with_extras(s: &mut App, tx: &mut Tx) -> bool {
        let slot_changed = lazy::poll(s, tx);
        if let Some(m) = ready_module(s) {
            return flush(s, m, tx) || slot_changed;
        }
        clear_if_failed(s);
        slot_changed
    }

    fn settle(s: &mut App, tx: &mut Tx) {
        if let Some(m) = ready_module(s) {
            let _flushed = flush(s, m, tx);
        } else {
            clear_if_failed(s);
        }
    }

    pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        ensure_waker(s);
        poll_with_extras(s, tx)
    }

    pub(crate) fn schedule_bg_load(s: &App) {
        lazy::maybe_schedule_background_load(s);
    }

    pub(crate) fn warm_load(s: &mut App, tx: &mut Tx) {
        ensure_waker(s);
        lazy::warm_load(s, tx);
        settle(s, tx);
    }

    pub(crate) fn mark_agent_rows_read(s: &App) {
        if let Some(st) = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT) {
            st.extras.agent_rows_dirty.set(true);
        }
    }

    pub(crate) fn queue_agent_note(s: &mut App, ty: &'static str, data: Value, sid: &str) {
        if is_stale(s) {
            return;
        }
        let origin = ServerOrigin::capture_active(s);
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        if st.extras.agent_notes.len() >= MAX_AGENT_NOTES {
            let _dropped = st.extras.agent_notes.pop_front();
        }
        st.extras.agent_notes.push_back(AgentNote { origin, ty, data, sid: sid.to_owned() });
        lazy::maybe_schedule_background_load(s);
    }

    pub(crate) fn forget_agent_notes(s: &mut App, child: &str) {
        let has_child = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT)
            .is_some_and(|st| st.extras.agent_notes.iter().any(|n| n.sid == child));
        if !has_child {
            return;
        }
        let mut notes = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT)
            .map(|st| std::mem::take(&mut st.extras.agent_notes))
            .unwrap_or_default();
        notes.retain(|n| !(n.sid == child && n.origin.matches_active(s)));
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT) {
            st.extras.agent_notes = notes;
        }
    }

    pub(crate) fn queue_question_morph(s: &mut App, face_id: &str, tx: &mut Tx) {
        ensure_waker(s);
        if !is_stale(s) {
            let origin = ServerOrigin::capture_active(s);
            let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
            st.extras.morph = Some(Morph { origin, face_id: face_id.to_owned() });
        }
        lazy::warm_load(s, tx);
        settle(s, tx);
    }

    pub(crate) fn queue_question_op(s: &mut App, form_id: &str, op: QuestionOp) {
        if is_stale(s) {
            return;
        }
        let origin = ServerOrigin::capture_active(s);
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        if st.extras.question_ops.len() < MAX_PENDING_ACTIONS {
            st.extras.question_ops.push_back(QOp { origin, form_id: form_id.to_owned(), op });
        }
        lazy::maybe_schedule_background_load(s);
    }

    pub(crate) fn queue_question_key(s: &mut App, form_id: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
        ensure_waker(s);
        if is_stale(s) {
            let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
            let _dropped = st.extras.clear_all();
            if lazy::mark_stale(st) {
                s.kernel.slots.touch(&SESSION_OVERLAYS_SPLIT);
            }
            toast_load_failure(s, lazy::SURFACE_NAME, true);
            return ev.key == Key::Escape;
        }
        let origin = ServerOrigin::capture_active(s);
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        if st.extras.question_keys.len() < MAX_PENDING_ACTIONS {
            st.extras.question_keys.push_back(QKey { origin, form_id: form_id.to_owned(), event: ev.clone() });
        }
        lazy::request_load(s, true, true, tx);
        settle(s, tx);
        true
    }

    pub(crate) fn clear_pending_question(s: &mut App, form_id: &str) {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&SESSION_OVERLAYS_SPLIT) else { return };
        if st.extras.morph.as_ref().is_some_and(|m| m.face_id == form_id) {
            st.extras.morph = None;
        }
        st.extras.question_ops.retain(|item| item.form_id != form_id);
        st.extras.question_keys.retain(|item| item.form_id != form_id);
    }

    pub(crate) fn queue_toggle_toast(s: &mut App, active: bool, has_project: bool, tx: &mut Tx) {
        ensure_waker(s);
        if is_stale(s) {
            return;
        }
        let origin = ServerOrigin::capture_active(s);
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_OVERLAYS_SPLIT);
        st.extras.toggle_toast = Some(ToggleToast { origin, active, has_project });
        lazy::request_load(s, false, true, tx);
        settle(s, tx);
    }
}
