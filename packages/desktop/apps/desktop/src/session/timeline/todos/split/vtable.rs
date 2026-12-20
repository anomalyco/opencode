//! Plain-function-pointer vtable returned across the `#[rune::split("session_overlays")]`
//! boundary.
//!
//! Coercing `&App` / `&mut App` to `&dyn TabPreviewHost`, `&dyn TodosHost`,
//! `&dyn AgentRowsHost`, `&dyn QuestionHost`, and `&dyn AutoAcceptHost`, and referencing
//! `tool_open`'s diff-anchor parser, file-actions popup, and side-pane opener, happens strictly
//! inside [`build_module`] so those symbols stay out of `app_bg.wasm` on split `wasm32` builds.

#![deny(unsafe_code)]

use std::sync::Arc;

use opencode_feature_tab_preview::preview;
use opencode_feature_timeline_extras::agent_rows::{self, Run};
use opencode_feature_timeline_extras::auto_accept;
use opencode_feature_timeline_extras::question;
use opencode_feature_timeline_extras::todos::{self, Todo};
use opencode_kit::model::ToolStatus;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
use opencode_kit::model::Transcript;
use opencode_ui::palette::Pal;
use rune::{Cx, El, KeyEvent, Transition, Tx};
use serde_json::Value;
use session_view::ChangedFile;

use crate::App;
use crate::tool_open::Target;

/// `Copy` vtable of plain function pointers returned across `#[rune::split("session_overlays")]`.
#[derive(Clone, Copy)]
pub(crate) struct SessionOverlaysModule {
    pub(super) tp_poll: fn(&mut App, f64, &mut Tx) -> bool,
    pub(super) tp_view: fn(&App, &Arc<Pal>, &mut Cx<App>) -> Option<El>,
    pub(super) tp_scroll_wheel: fn(&mut App, &mut Tx),
    pub(super) tp_pointer_moved: fn(&App, [f32; 2], &mut Tx),
    pub(super) tp_pointer_pressed: fn(&mut App, &mut Tx),
    pub(super) tp_hover: fn(&mut App, &str, bool, &mut Tx),
    pub(super) tp_hover_at: fn(&mut App, &str, &str, bool, &mut Tx),
    pub(super) tp_clear: fn(&mut App, &mut Tx),
    pub(super) tp_previewed_tab: fn(&App) -> Option<&str>,

    pub(super) todos_shown: fn(&App, &str) -> Vec<Todo>,
    pub(super) todos_rest: fn(&App, &dyn Fn(&str) -> bool),
    pub(super) todos_close: fn(&App),
    #[cfg(feature = "perf-monitor")]
    pub(super) todos_plan_cache_bytes: fn() -> usize,
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(super) todos_session_todos: fn(&Transcript, Option<&str>) -> Vec<Todo>,
    pub(super) todos_sync: fn(&mut App, f64, &mut Tx) -> bool,
    pub(super) todos_pill: fn(&App, &Pal, &str) -> Option<El>,
    pub(super) todos_panel: fn(&App, &Pal, &str) -> Option<El>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) todos_toggle_pill: fn(&mut App, &str, &mut Tx),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) todos_reveal_current: fn(&App, &str, &mut Tx),

    pub(super) tool_step_target: fn(&App, &str) -> Option<Target>,
    pub(super) tool_press_step: fn(&mut App, &str, &mut Tx),
    pub(super) tool_open_step: fn(&mut App, &str, Target, &mut Tx),
    pub(super) tool_open_file_actions: fn(&mut App, &str, &str, &ChangedFile, &mut Tx),
    pub(super) tool_dismiss_step: fn(&mut App, &mut Tx) -> bool,

    pub(crate) ar_note_agent: fn(&mut App, &str, &Value, &str) -> bool,
    pub(crate) ar_forget_steps: fn(&mut App, &str),
    pub(crate) ar_agent_run: fn(&App, &str, &str, Option<&str>, &ToolStatus) -> Run,
    pub(crate) ar_run_started: fn(&App, &str, Option<i64>) -> i64,
    pub(crate) ar_run_clock: fn(&App) -> i64,
    pub(crate) ar_poll: fn(&mut App, &mut Tx) -> bool,
    pub(crate) ar_has_shown_running: fn(&App, &str) -> bool,
    pub(crate) ar_has_drawn_running: fn(&App, &str) -> bool,
    pub(crate) ar_wake_for_reentered: fn(&App),

    pub(crate) q_shown: fn(&App) -> bool,
    pub(crate) q_id: fn(&App) -> Option<String>,
    pub(crate) q_takes_text: fn(&App) -> bool,
    pub(crate) q_type_text: fn(&mut App, &str),
    pub(crate) q_go_last: fn(&mut App),
    pub(crate) q_leave_field: fn(&mut App),
    pub(crate) q_morph: fn(&mut App, &mut Tx),
    pub(crate) q_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) q_face_transition: fn(&App) -> Transition,

    pub(crate) aa_set_auto_accept: fn(&mut App, bool),
    pub(crate) aa_set_project_auto_accept: fn(&mut App, &str, Option<bool>),
    pub(crate) aa_auto_accepts: fn(&App, &str) -> bool,
    pub(crate) aa_auto_accepting: fn(&App) -> bool,
    pub(crate) aa_toggle: fn(&mut App, &mut Tx),
    pub(crate) aa_auto_answer: fn(&mut App, &str),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) aa_toast_toggled: fn(&mut App, bool, bool),
}

fn previewed_tab_impl(s: &App) -> Option<&str> {
    preview::previewed_tab(s)
}

fn todos_rest_impl(s: &App, keep: &dyn Fn(&str) -> bool) {
    todos::rest(s, keep);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn aa_toast_toggled_impl(s: &mut App, active: bool, has_project: bool) {
    use opencode_i18n::t;
    let (title, description) = match (active, has_project) {
        (false, _) => (
            t!("toast.permissions.autoaccept.off.title"),
            t!("toast.permissions.autoaccept.off.description"),
        ),
        (true, true) => (
            t!("toast.permissions.autoaccept.project.title"),
            t!("toast.permissions.autoaccept.project.description"),
        ),
        (true, false) => (
            t!("toast.permissions.autoaccept.on.title"),
            t!("toast.permissions.autoaccept.on.description"),
        ),
    };
    crate::status_toast::say(s, title.to_owned(), description.to_owned());
}

pub(super) fn build_module() -> SessionOverlaysModule {
    SessionOverlaysModule {
        tp_poll: |s, now, tx| preview::poll(s, now, tx),
        tp_view: preview::view::<App>,
        tp_scroll_wheel: |s, tx| preview::preview_scroll_wheel(s, tx),
        tp_pointer_moved: |s, at, tx| preview::preview_pointer_moved(s, at, tx),
        tp_pointer_pressed: |s, tx| preview::preview_pointer_pressed(s, tx),
        tp_hover: |s, id, inside, tx| preview::preview_hover(s, id, inside, tx),
        tp_hover_at: |s, id, anchor, inside, tx| preview::preview_hover_at(s, id, anchor, inside, tx),
        tp_clear: |s, tx| preview::clear_preview(s, tx),
        tp_previewed_tab: previewed_tab_impl,

        todos_shown: |s, id| todos::shown_todos(s, id),
        todos_rest: todos_rest_impl,
        todos_close: |s| todos::close(s),
        #[cfg(feature = "perf-monitor")]
        todos_plan_cache_bytes: todos::plan_cache_bytes,
        #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
        todos_session_todos: todos::session_todos,
        todos_sync: |s, now, tx| todos::sync(s, now, tx),
        todos_pill: todos::pill::<App>,
        todos_panel: todos::panel::<App>,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        todos_toggle_pill: |s, id, tx| todos::toggle_pill(s, id, tx),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        todos_reveal_current: |s, id, tx| todos::reveal_current(s, id, tx),

        tool_step_target: crate::tool_open::tool_step_target_impl,
        tool_press_step: crate::tool_open::press_tool_step_impl,
        tool_open_step: crate::tool_open::open_tool_step_impl,
        tool_open_file_actions: crate::tool_open::open_file_actions_impl,
        tool_dismiss_step: crate::tool_open::dismiss_tool_step_impl,

        ar_note_agent: |s, ty, data, sid| agent_rows::note_agent(s, ty, data, sid),
        ar_forget_steps: |s, child| agent_rows::forget_agent_steps(s, child),
        ar_agent_run: |s, parent, call, child, status| {
            agent_rows::agent_run(s, parent, call, child, status)
        },
        ar_run_started: |s, child, call| agent_rows::run_started(s, child, call),
        ar_run_clock: |s| agent_rows::run_clock(s),
        ar_poll: |s, tx| agent_rows::poll(s, tx),
        ar_has_shown_running: |s, active_id| {
            agent_rows::has_shown_running_subagent_row(s, active_id)
        },
        ar_has_drawn_running: |s, session| agent_rows::has_drawn_running_subagent_row(s, session),
        ar_wake_for_reentered: |s| agent_rows::wake_for_reentered_row(s),

        q_shown: |s| question::shown(s),
        q_id: |s| question::id(s),
        q_takes_text: |s| question::takes_text(s),
        q_type_text: |s, text| question::type_text(s, text),
        q_go_last: |s| question::go_last(s),
        q_leave_field: |s| question::leave_field(s),
        q_morph: |s, tx| question::morph(s, tx),
        q_key: |s, ev, tx| question::key(s, ev, tx),
        q_face_transition: |s| question::face_transition(s),

        aa_set_auto_accept: |s, on| auto_accept::set_auto_accept(s, on),
        aa_set_project_auto_accept: |s, project, on| {
            auto_accept::set_project_auto_accept(s, project, on)
        },
        aa_auto_accepts: |s, session| auto_accept::auto_accepts(s, session),
        aa_auto_accepting: |s| auto_accept::auto_accepting(s),
        aa_toggle: |s, tx| auto_accept::toggle_auto_accept(s, tx),
        aa_auto_answer: |s, id| auto_accept::auto_answer(s, id),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        aa_toast_toggled: aa_toast_toggled_impl,
    }
}
