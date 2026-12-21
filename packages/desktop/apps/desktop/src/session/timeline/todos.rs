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
mod md_images_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod notices_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod prompt_folds_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod question_row_split;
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
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            builder.add_setup("codemode_tools.waker", codemode_split::setup_waker);
            builder.add_close("codemode_tools.close", codemode_split::on_close);
            builder.add_setup("turn_notices.waker", notices_split::setup_waker);
            builder.add_close("turn_notices.close", notices_split::on_close);
            builder.add_setup("diff_render.waker", diff_split::setup_waker);
            builder.add_close("diff_render.close", diff_split::on_close);
            builder.add_setup("file_tools.waker", file_tools_split::setup_waker);
            builder.add_close("file_tools.close", file_tools_split::on_close);
            builder.add_setup("activity_rows.waker", activity_split::setup_waker);
            builder.add_close("activity_rows.close", activity_split::on_close);
            builder.add_setup("markdown_images.waker", md_images_split::setup_waker);
            builder.add_close("markdown_images.close", md_images_split::on_close);
            builder.add_setup("prompt_folds.waker", prompt_folds_split::setup_waker);
            builder.add_close("prompt_folds.close", prompt_folds_split::on_close);
            builder.add_setup("question_row.waker", question_row_split::setup_waker);
            builder.add_setup("stream_motion.waker", working_split::setup_waker);
        }
        builder.schedule(crate::tick::stage::DERIVE_TIMELINE, "timeline_extras.todos", sync);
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
