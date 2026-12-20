//! Desktop host adapter for `opencode-feature-timeline-extras::todos`
//! (`features/timeline-extras`) and kernel registration for `TimelineExtrasFeature`.

pub use opencode_feature_timeline_extras::todos::*;

use opencode_kernel::{CommandEntry, CommandTitle, EscapeLayer, Feature, KernelBuilder, Slot};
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
        opencode_feature_timeline_extras::todos::shown_todos(self, id)
    }
}

pub fn sync(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    opencode_feature_timeline_extras::todos::sync(s, now, tx)
}

pub fn pill(s: &App, p: &Pal, id: &str) -> Option<El> {
    opencode_feature_timeline_extras::todos::pill::<App>(s, p, id)
}

pub fn panel(s: &App, p: &Pal, id: &str) -> Option<El> {
    opencode_feature_timeline_extras::todos::panel::<App>(s, p, id)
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
            .register_slot(&crate::agent_rows::AGENT_ROWS)
            .register_slot(&crate::question::QUESTION)
            .register_slot(&crate::permission::PERMISSION_SENT);
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.todos")
                .with_is_open(|s| matches!(*s.route, Route::Session { .. }) && TodosHost::todo_open(s))
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    if let crate::Route::Session { id, .. } = &*s.route
                        && let Some(panel) = panel(s, p, id)
                    {
                        let dismiss = rune::el()
                            .key("todo-dismiss")
                            .a11y_hidden()
                            .absolute(0.0, 0.0)
                            .w_full()
                            .h_full()
                            .transition(rune::Transition::none())
                            .on_background_press(|s: &mut App, tx: &mut Tx| {
                                tx.instant();
                                crate::pill_menu::close(s, PillMenu::Todos);
                            });
                        vec![dismiss, panel]
                    } else {
                        Vec::new()
                    }
                })
                .above("overlay.subagents"),
        );
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.todo",
                crate::overlays::escape_band::PAGE_POPOVER,
                |s| crate::pill_menu::is_open(s, PillMenu::Todos),
                |s, _, tx| {
                    tx.instant();
                    crate::pill_menu::close(s, PillMenu::Todos);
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
            .add_rest("timeline_extras.todos", |s, keep| {
                opencode_feature_timeline_extras::todos::rest(s, keep);
            })
            .add_close("timeline_extras.todos", |s| {
                opencode_feature_timeline_extras::todos::close(s);
            });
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
