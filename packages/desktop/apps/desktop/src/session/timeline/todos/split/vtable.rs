//! Plain-function-pointer vtable returned across the `#[rune::split("session_overlays")]`
//! boundary.
//!
//! Coercing `&App` / `&mut App` to `&dyn TabPreviewHost` and `&dyn TodosHost`, and referencing
//! `tool_open`'s diff-anchor parser, file-actions popup, and side-pane opener, happens strictly
//! inside [`build_module`] so those symbols stay out of `app_bg.wasm` on split `wasm32` builds.

#![deny(unsafe_code)]

use std::sync::Arc;

use opencode_feature_tab_preview::preview;
use opencode_feature_timeline_extras::todos::{self, Todo};
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
use opencode_kit::model::Transcript;
use opencode_ui::palette::Pal;
use rune::{Cx, El, Tx};
use session_view::ChangedFile;

use crate::App;
use crate::tool_open::Target;

/// `Copy` vtable of plain function pointers returned across `#[rune::split("session_overlays")]`.
#[derive(Clone, Copy)]
pub(super) struct SessionOverlaysModule {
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
}

fn previewed_tab_impl(s: &App) -> Option<&str> {
    preview::previewed_tab(s)
}

fn todos_rest_impl(s: &App, keep: &dyn Fn(&str) -> bool) {
    todos::rest(s, keep);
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
    }
}
