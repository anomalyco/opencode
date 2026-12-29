//! Shell kernel assembly: wires extracted feature crates into `opencode_kernel::Kernel<App>`.
//!
//! New Rust features register here via `Feature::register` instead of adding fields to `App` or
//! editing central dispatch chains in `lib.rs`, `tick.rs`, `shell/input/keys.rs`, or `shell/view/mod.rs`.

use opencode_kernel::{
    AppEnv, AppFeedback, AppOverlays, EscapeLayer, Kernel, KernelBuilder, OverlayEntry,
    OverlayEvent, OverlayKind, OverlayRegistration,
};

use crate::{App, Route};

impl App {
    pub(crate) fn live_server_ref(&self) -> Option<&opencode_kit::client::Server> {
        match &*self.source {
            crate::Source::Live { server, .. } => Some(server),
            crate::Source::Fixture => None,
        }
    }

    pub(crate) fn live_server_cloned(&self) -> Option<opencode_kit::client::Server> {
        self.live_server_ref().cloned()
    }
}

/// Expands `StateSlots` accessors (`get`, optional `untracked`, `get_mut`, optional `touch`) inside `impl *Host for App`.
macro_rules! impl_app_slot_methods {
    ($($slot:path => get: $get:ident $(, untracked: $untracked:ident)?, mut: $get_mut:ident $(, touch: $touch:ident)? -> $ty:ty);+ $(;)?) => {
        $(
            fn $get(&self) -> &$ty { self.kernel.slots.get(&$slot) }
            $(fn $untracked(&self) -> &$ty { self.kernel.slots.untracked(&$slot) })?
            fn $get_mut(&mut self) -> &mut $ty { self.kernel.slots.get_mut(&$slot) }
            $(fn $touch(&self) { self.kernel.slots.touch(&$slot); })?
        )+
    };
}
pub(crate) use impl_app_slot_methods;

/// Expands paired `&self` / `&mut self` field accessors inside `impl *Host for App`.
macro_rules! impl_app_field_methods {
    ($($($field:ident).+ => get: $get:ident, mut: $get_mut:ident -> $ty:ty);+ $(;)?) => {
        $(
            fn $get(&self) -> &$ty { &self.$($field).+ }
            fn $get_mut(&mut self) -> &mut $ty { &mut self.$($field).+ }
        )+
    };
}
pub(crate) use impl_app_field_methods;

/// Expands the standard `spawn_job` adapter running `$exec(srv, job)` on a worker and applying `$apply`.
macro_rules! impl_app_spawn_reply_job {
    ($job:ty, $exec:path, $apply:path) => {
        fn spawn_job(&mut self, job: $job) {
            self.job_async(move |srv| async move {
                let reply = $exec(&srv, job).await;
                Box::new(move |s: &mut crate::App, tx: &mut rune::Tx| $apply(s, reply, tx)) as crate::jobs::Apply
            });
        }
    };
}
pub(crate) use impl_app_spawn_reply_job;

/// Expands 1:1 trait-method delegations to inherent `App::$name(self, ...)` methods.
macro_rules! forward_app_methods {
    (@fn ($($sig:tt)*) ($call:expr) -> $ret:ty) => { fn $($sig)* -> $ret { $call } };
    (@fn ($($sig:tt)*) ($call:expr)) => { fn $($sig)* { $call; } };
    () => {};
    (fn $name:ident(&self $(, $arg:ident: $ty:ty)* $(,)?) $(-> $ret:ty)?; $($rest:tt)*) => {
        $crate::kernel::forward_app_methods!(@fn ($name(&self $(, $arg: $ty)*)) (crate::App::$name(self $(, $arg)*)) $(-> $ret)?);
        $crate::kernel::forward_app_methods!($($rest)*);
    };
    (fn $name:ident(&mut self $(, $arg:ident: $ty:ty)* $(,)?) $(-> $ret:ty)?; $($rest:tt)*) => {
        $crate::kernel::forward_app_methods!(@fn ($name(&mut self $(, $arg: $ty)*)) (crate::App::$name(self $(, $arg)*)) $(-> $ret)?);
        $crate::kernel::forward_app_methods!($($rest)*);
    };
}
pub(crate) use forward_app_methods;

/// Expands trait methods delegating to `$mod::$target(self, args...)`.
macro_rules! forward_self_to {
    ($($seg:ident)::+ =>) => {};
    ($($seg:ident)::+ => fn $name:ident(&self $(, $arg:ident: $ty:ty)* $(,)?) $(-> $ret:ty)? = $target:ident; $($rest:tt)*) => {
        $crate::kernel::forward_app_methods!(@fn ($name(&self $(, $arg: $ty)*)) ($($seg)::+::$target(self $(, $arg)*)) $(-> $ret)?);
        $crate::kernel::forward_self_to!($($seg)::+ => $($rest)*);
    };
    ($($seg:ident)::+ => fn $name:ident(&mut self $(, $arg:ident: $ty:ty)* $(,)?) $(-> $ret:ty)? = $target:ident; $($rest:tt)*) => {
        $crate::kernel::forward_app_methods!(@fn ($name(&mut self $(, $arg: $ty)*)) ($($seg)::+::$target(self $(, $arg)*)) $(-> $ret)?);
        $crate::kernel::forward_self_to!($($seg)::+ => $($rest)*);
    };
}
pub(crate) use forward_self_to;

/// Expands trait methods delegating to stateless `$mod::$target(args...)` functions.
macro_rules! forward_stateless_to {
    ($($seg:ident)::+ =>) => {};
    ($($seg:ident)::+ => fn $name:ident(&self $(, $arg:ident: $ty:ty)* $(,)?) $(-> $ret:ty)? = $target:ident; $($rest:tt)*) => {
        $crate::kernel::forward_app_methods!(@fn ($name(&self $(, $arg: $ty)*)) ($($seg)::+::$target($($arg),*)) $(-> $ret)?);
        $crate::kernel::forward_stateless_to!($($seg)::+ => $($rest)*);
    };
    ($($seg:ident)::+ => fn $name:ident(&mut self $(, $arg:ident: $ty:ty)* $(,)?) $(-> $ret:ty)? = $target:ident; $($rest:tt)*) => {
        $crate::kernel::forward_app_methods!(@fn ($name(&mut self $(, $arg: $ty)*)) ($($seg)::+::$target($($arg),*)) $(-> $ret)?);
        $crate::kernel::forward_stateless_to!($($seg)::+ => $($rest)*);
    };
}
pub(crate) use forward_stateless_to;

/// Expands standard repeated `*Host` trait methods on `App`.
macro_rules! delegate_app_host_methods {
    ($($item:ident),+ $(,)?) => { $($crate::kernel::delegate_app_host_methods!(@one $item);)+ };
    (@one live_server_ref) => { fn live_server(&self) -> Option<&opencode_kit::client::Server> { crate::App::live_server_ref(self) } };
    (@one live_server_cloned) => { fn live_server(&self) -> Option<opencode_kit::client::Server> { crate::App::live_server_cloned(self) } };
    (@one settings_open) => { fn settings_open(&self) -> bool { crate::App::settings_open(self) } };
    (@one can_write) => { fn can_write(&self) -> bool { crate::App::can_write(self) } };
    (@one narrow) => { fn narrow(&self) -> bool { crate::App::narrow(self) } };
    (@one narrow_width) => { fn narrow_width(&self) -> f32 { self.layout.narrow.width() } };
    (@one stage_active) => { fn stage_active(&self) -> bool { self.fixture_run.stage.is_some() } };
    (@one is_stage) => { fn is_stage(&self) -> bool { self.fixture_run.stage.is_some() } };
    (@one is_story_stage) => { fn is_story_stage(&self) -> bool { self.fixture_run.stage.is_some() } };
    (@one is_home) => { fn is_home(&self) -> bool { *self.route == crate::Route::Home } };
    (@one is_home_route) => { fn is_home_route(&self) -> bool { *self.route == crate::Route::Home } };
    (@one active_server) => { fn active_server(&self) -> opencode_kit::servers::ServerKey { crate::servers::runtime::active(self).clone() } };
    (@one switch_server) => { fn switch_server(&mut self, key: &opencode_kit::servers::ServerKey) { crate::servers::runtime::switch(self, key); } };
    (@one server_health) => { fn server_health(&self, key: &opencode_kit::servers::ServerKey) -> Option<opencode_servers::health::Health> { crate::servers::health::get(key) } };
    (@one server_label_active) => { fn server_label(&self) -> String { crate::servers::runtime::label(crate::servers::runtime::active(self)) } };
    (@one format_wire_error_user) => {
        fn format_wire_error(&self, what: &str, error: &opencode_kit::wire_error::WireError) -> String {
            let server = crate::servers::runtime::label(crate::servers::runtime::active(self));
            crate::errors::UserError::from_wire(what, &server, error).description()
        }
    };
    (@one format_wire_error_said) => { fn format_wire_error(&self, what: &str, error: &opencode_kit::wire_error::WireError) -> String { crate::errors::said(self, what, error) } };
    (@one sessions) => { fn sessions(&self) -> &[opencode_kit::model::SessionInfo] { &self.sessions } };
    (@one sessions_mut_opt) => { fn sessions_mut(&mut self) -> Option<&mut Vec<opencode_kit::model::SessionInfo>> { Some(&mut self.sessions) } };
    (@one session) => { fn session(&self, id: &str) -> Option<&opencode_kit::model::SessionInfo> { crate::App::session(self, id) } };
    (@one session_directory) => { fn session_directory(&self, sid: &str) -> Option<&str> { crate::App::session_untracked(self, sid).map(|s| s.directory.as_str()) } };
    (@one session_active_ms) => { fn session_active_ms(&self, session: &opencode_kit::model::SessionInfo) -> i64 { self.recent_page.active_ms(session) } };
    (@one push_session) => { fn push_session(&mut self, session: opencode_kit::model::SessionInfo) { self.sessions.push(session); } };
    (@one prefetch_session) => { fn prefetch_session(&self, id: &str) { crate::App::prefetch_session(self, id); } };
    (@one transcript) => { fn transcript(&self, id: &str) -> Option<&opencode_kit::model::Transcript> { self.transcripts.get(id) } };
    (@one projects) => { fn projects(&self) -> &[opencode_kit::model::Project] { &self.projects } };
    (@one projects_mut) => { fn projects_mut(&mut self) -> &mut Vec<opencode_kit::model::Project> { &mut self.projects } };
    (@one project) => { fn project(&self, id: &str) -> Option<&opencode_kit::model::Project> { crate::App::project(self, id) } };
    (@one project_for_session) => { fn project_for_session(&self, session: &opencode_kit::model::SessionInfo) -> Option<&opencode_kit::model::Project> { crate::App::project_for_session(self, session) } };
    (@one project_navigation) => { fn project_navigation(&self) -> bool { crate::App::project_navigation(self) } };
    (@one project_badge) => { fn project_badge(&self, p: &session_view::palette::Pal, project: Option<&opencode_kit::model::Project>, name: &str) -> rune::El { crate::icons::badge(self, p, project, name) } };
    (@one list_worktrees) => { fn list_worktrees(&mut self, project_id: &str) { crate::App::list_worktrees(self, project_id); } };
    (@one composer) => {
        fn composer(&self) -> &rune::TextEdit { &self.composer }
        fn composer_mut(&mut self) -> &mut rune::TextEdit { &mut self.composer }
    };
    (@one is_composer_focused) => { fn is_composer_focused(&self) -> bool { rune::Tracked::untracked(&self.composer).focused } };
    (@one composer_focused) => { fn composer_focused(&self) -> bool { self.composer.focused } };
    (@one set_composer_focused) => { fn set_composer_focused(&mut self, focused: bool) { self.composer.focused = focused; } };
    (@one is_side_focused) => { fn is_side_focused(&self) -> bool { self.kernel.slots.get(&crate::panels::SIDE).focus.is_focused() } };
    (@one knobs) => { fn knobs(&self) -> &rune_knobs::Knobs { &self.diag.knobs } };
    (@one window_id) => { fn window_id(&self) -> &str { &self.window.id } };
    (@one draft_directory) => { fn draft_directory(&self) -> &str { crate::App::draft_dir(self) } };
    (@one handle_shortcut) => { fn handle_shortcut(&mut self, ev: &rune::KeyEvent, tx: &mut rune::Tx) -> bool { crate::App::shortcut(self, ev, tx) } };
    (@one read_write_json) => {
        fn read_json(&self, ns: &str, key: &str) -> Option<serde_json::Value> { crate::storage::json(ns, key) }
        fn write_json(&self, ns: &str, key: &str, value: &serde_json::Value) { crate::storage::set_json(ns, key, value); }
    };
    (@one storage_read_write_json) => {
        fn storage_read_json(&self, namespace: &str, key: &str) -> Option<serde_json::Value> { crate::storage::json(namespace, key) }
        fn storage_write_json(&mut self, namespace: &str, key: &str, value: &serde_json::Value) { crate::storage::set_json(namespace, key, value); }
    };
    (@one open_external) => { fn open_external(&mut self, url: &str, tx: &mut rune::Tx) { crate::open_in::open_external(tx, url); } };
    (@one toast_fail) => { fn toast_fail(&mut self, title: &str, description: &str) { crate::status_toast::fail(self, title, description); } };
    (@one toast_say) => { fn toast_say(&mut self, title: &str, description: &str) { crate::status_toast::say(self, title, description); } };
    (@one toast_succeed) => { fn toast_succeed(&mut self, title: &str, description: &str) { crate::status_toast::succeed(self, title, description); } };
    (@one write_server) => { fn write_server(&mut self, write: opencode_kit::client::Write) -> bool { crate::App::write(self, write) } };
    (@one models) => { fn models(&self) -> &[opencode_pickers::Model] { &self.composer_ext.pickers.catalog.models } };
    (@one close_side_tab) => { fn close_side_tab(&mut self, key: &str, tx: &mut rune::Tx) { crate::App::close_side_tab(self, key, tx); } };
}
pub(crate) use delegate_app_host_methods;

impl AppEnv for App {
    fn clock(&self) -> f64 { *self.clock }
    fn now_ms(&self) -> i64 { *self.now_ms }
    fn now_minute_ms(&self) -> i64 { App::now_minute_ms(self) }
    fn now_second_ms(&self) -> i64 { App::now_second_ms(self) }
    fn zoom(&self) -> f32 { self.effective_zoom() }
    fn spellcheck(&self) -> bool { self.settings.spellcheck }
    fn reduced_motion(&self) -> bool { *self.appearance_state.reduced_motion }
    fn is_live(&self) -> bool { self.live() }
    fn persists(&self) -> bool { App::persists(self) }
    fn is_headless(&self) -> bool { crate::headless() }
    fn waker(&self) -> Option<rune::Waker> { crate::restore::wrap_persist_waker(self, (*self.waker).clone()) }
    fn active_session_id(&self) -> Option<&str> {
        match &*self.route {
            Route::Session { id, .. } => Some(id.as_str()),
            _ => None,
        }
    }
    fn panel_root<'a>(&'a self, sid: &'a str) -> &'a str { App::panel_root(self, sid) }
}

impl AppFeedback for App {
    fn toast_say(&mut self, title: String, description: String) { crate::status_toast::say(self, title, description); }
    fn toast_succeed(&mut self, title: String, description: String) { crate::status_toast::succeed(self, title, description); }
    fn toast_fail(&mut self, title: String, description: String) { crate::status_toast::fail(self, title, description); }
}

impl AppOverlays for App {
    fn on_overlay_opened(&mut self, id: &'static str, return_focus: Option<String>) {
        let mut entry = OverlayEntry::new(id, OverlayKind::Dialog);
        if let Some(focus) = return_focus {
            entry = entry.with_return_focus(focus);
        }
        let _ = self.kernel.step_overlay(OverlayEvent::Push(entry));
    }

    fn on_overlay_closed(&mut self, id: &'static str) {
        let _ = self.kernel.step_overlay(OverlayEvent::Close(id));
    }
}

/// Builds a window's kernel with all decoupled features and core surfaces registered.
pub fn build() -> Kernel<App> {
    let mut b = KernelBuilder::new();
    b.add_stages(crate::tick::stage::ALL);
    b.add_overlay_layers(crate::overlays::layer::ALL);
    b.add_overlay_key_bands(crate::overlays::key_band::ALL);
    b.add_escape_bands(crate::overlays::escape_band::ALL);
    register_core_systems(&mut b);
    #[cfg(not(target_arch = "wasm32"))]
    b.with_feature(&crate::diag_viewer::CaptureViewerFeature);
    b.with_feature(&crate::surfaces::automations::AutomationsFeature);
    b.with_feature(&crate::surfaces::egg::EggFeature);
    #[cfg(feature = "office")]
    b.with_feature(&crate::surfaces::office::OfficeFeature);
    b.with_feature(&crate::surfaces::updater::UpdaterFeature);
    #[cfg(not(target_arch = "wasm32"))]
    b.with_feature(&crate::surfaces::browser::BrowserFeature);
    #[cfg(not(target_arch = "wasm32"))]
    b.with_feature(&crate::surfaces::browser::BrowserRpcFeature);
    #[cfg(not(target_arch = "wasm32"))]
    b.with_feature(&crate::surfaces::browser::BrowseBridgeFeature);
    b.with_feature(&crate::line_comments::AnnotationsFeature);
    b.with_feature(&crate::attachments::ComposerInputFeature);
    b.with_feature(&crate::connect::ConnectFeature);
    #[cfg(not(target_arch = "wasm32"))]
    b.with_feature(&crate::dictation::DictationFeature);
    b.with_feature(&crate::files::FilesFeature);
    b.with_feature(&crate::find::FindFeature);
    b.with_feature(&crate::free_limit::FreeLimitFeature);
    b.with_feature(&crate::go_limit::GoLimitFeature);
    b.with_feature(&crate::location_missing::LocationMissingFeature);
    b.with_feature(&crate::message_nav::HistoryFeature);
    b.with_feature(&crate::queue::InboxFeature);
    b.with_feature(&crate::mcp::McpFeature);
    b.with_feature(&crate::surfaces::mcp_apps::McpAppsFeature);
    b.with_feature(&crate::mentions::MentionsFeature);
    b.with_feature(&crate::narrow::NarrowFeature);
    b.with_feature(&crate::view::tab_preview::TabPreviewFeature);
    b.with_feature(&crate::notifications::NotificationsFeature);
    #[cfg(not(target_arch = "wasm32"))]
    b.with_feature(&crate::open_in::OpenInFeature);
    b.with_feature(&crate::panels::PanelsFeature);
    b.with_feature(&crate::projects::ProjectsFeature);
    b.with_feature(&crate::restore::RestoreFeature);
    b.with_feature(&crate::review::ReviewFeature);
    b.with_feature(&crate::session_menu::SessionMenuFeature);
    b.with_feature(&crate::settings::SettingsFeature);
    b.with_feature(&crate::background_notice::BackgroundNoticeFeature);
    b.with_feature(&crate::subagents::SubagentsFeature);
    b.with_feature(&crate::switcher::SwitcherFeature);
    b.with_feature(&crate::surfaces::terminal::TerminalSurfaceFeature);
    b.with_feature(&crate::todos::TimelineExtrasFeature);
    b.with_feature(&crate::tips::TipsFeature);
    b.with_feature(&crate::new_worktree::WorkspaceToolsFeature);
    b.with_feature(&crate::tabs::navigation::NavigationFeature);
    b.with_feature(&crate::tabs::sections::SidebarSectionsFeature);
    b.with_feature(&crate::view::sidebar::selection::SidebarSelectionFeature);
    b.with_feature(&crate::tabs::snooze::SnoozeFeature);
    b.with_feature(&crate::tabs::strip_motion::StripMotionFeature);
    b.with_feature(&crate::shell::navigation::NewNavigationFeature);
    b.with_feature(&crate::plugin_host::PluginHostFeature);
    use crate::overlays::{escape_band, layer};
    macro_rules! pal_overlay {
        ($id:expr, $layer:expr, |$s:ident, $p:ident, $cx:ident| $body:expr) => {
            OverlayRegistration::<App>::new($id).with_render($layer, |$s, $cx| {
                let $p = crate::palette::pal($s.dark($cx));
                $body
            })
        };
        ($id:expr, $layer:expr, |$s:ident, $p:ident| $body:expr) => {
            OverlayRegistration::<App>::new($id).with_render($layer, |$s, cx| {
                let $p = crate::palette::pal($s.dark(cx));
                $body
            })
        };
    }
    crate::model_picker::register_overlay(&mut b);
    b.register_overlay(
        pal_overlay!("overlay.diagram", layer::MEDIA_LIGHTBOX, |s, p, cx| crate::diagram::view(s, &p, cx))
            .with_is_open(|s| rune::Tracked::untracked(&s.timeline_fx.diagram).is_open())
            .with_key(crate::diagram::key)
            .after_key("overlay.tool_details"),
    );
    b.register_overlay(
        pal_overlay!("overlay.tool_details", layer::MEDIA_LIGHTBOX, |s, p, cx| session_view::tools::details_overlay(s, &p, cx))
            .above("overlay.diagram")
            .with_key(session_view::tools::details_key),
    );
    // Visually below `plugin.popover` (PLUGIN_TOP), runs first in `key_band::POPUP` so an
    // open context/dropdown menu takes Escape and navigation keys before every other overlay.
    b.register_overlay(OverlayRegistration::<App>::new("overlay.chip_preview").with_render(layer::CHROME_POPUP, |s, cx| { let p = crate::shell::focus_mode::enter_overlay_palette(s, cx); (!s.popup.is_open()).then(|| session_view::session_chips::preview::view(s, &p, cx)).flatten().into_iter().collect() }).with_is_open(|s| !s.popup.is_open() && s.kernel.slots.get(&crate::app::CHIP_PREVIEW).is_open()));
    b.register_overlay(
        OverlayRegistration::<App>::new("overlay.popup").with_render(layer::CHROME_POPUP, |s, cx| if crate::shell::focus_mode::is_active(s) && !crate::popup::modal_open_below_popup(s) { crate::popup::layer(s, &crate::shell::focus_mode::enter_menu_palette(s, cx)) } else { crate::popup::layer(s, &crate::palette::pal(s.dark(cx))) })
            .above("overlay.tab_preview")
            .above("overlay.chip_preview")
            .with_key(crate::popup::key),
    );
    b.register_overlay(OverlayRegistration::<App>::new("overlay.status_toast").with_render(layer::TOAST, |s, cx| crate::status_toast::view(s, &crate::shell::focus_mode::enter_overlay_palette(s, cx)).into_iter().collect()).with_is_open(|s| !s.toast.stack.entries().is_empty()));
    // `KeySequenceHint` (`key-sequence.tsx`): the chord in progress, at the window's foot.
    b.register_overlay(
        OverlayRegistration::<App>::new("overlay.key_sequence").with_render(layer::TOAST, |s, cx| crate::key_sequence::view(s, &crate::shell::focus_mode::enter_overlay_palette(s, cx)).into_iter().collect())
            .above("overlay.status_toast"),
    );
    // Visually above `connect`/`mcp` in ELEVATED_DIALOG, kept after `mcp` in MODAL keys
    // to preserve existing key order (mutually exclusive in practice; swallows all keys while open).
    b.register_overlay(
        pal_overlay!(crate::view::move_recovery::OVERLAY_ID, layer::ELEVATED_DIALOG, |s, p, cx| crate::view::move_recovery::view(s, &p, cx))
            .with_is_open(crate::view::move_recovery::is_open).with_key(crate::view::move_recovery::key)
            .after_key(crate::mcp::OVERLAY_ID)
            .with_dismiss(crate::view::move_recovery::keep),
    );
    b.register_overlay(
        pal_overlay!(crate::servers::dialog::OVERLAY_ID, layer::ELEVATED_DIALOG, |s, p, cx| crate::servers::dialog::view(s, &p, cx))
            .with_is_open(crate::servers::dialog::is_open).above("plugin.dialog")
            .with_dismiss(crate::servers::dialog::close),
    );
    b.register_overlay(
        pal_overlay!(crate::servers::remove::OVERLAY_ID, layer::ELEVATED_DIALOG, |s, p, cx| crate::servers::remove::view(s, &p, cx))
            .with_is_open(|s| !matches!(s.kernel.slots.get(&crate::servers::remove::REMOVE), crate::servers::remove::State::Closed)).above(crate::servers::dialog::OVERLAY_ID)
            .with_dismiss(crate::servers::remove::cancel),
    );
    b.register_escape_layer(
        EscapeLayer::<App>::new("escape.tool_step", escape_band::FALLBACK, |s| s.tool_view_open(), |s, _, tx| { s.dismiss_tool_step(tx); })
            .after("escape.toast"),
    );
    b.register_escape_layer(EscapeLayer::new(
        "escape.toast",
        escape_band::FALLBACK,
        |s| s.toast.current().is_some_and(|t| t.persistent),
        |s, ev, tx| { crate::status_toast::key(s, ev, tx); },
    ));
    b.register_escape_layer(EscapeLayer::new("escape.opening", escape_band::SESSION_ACTION, |s| s.opening.is_some(), |s, _, tx| s.cancel_open(tx)));
    b.register_escape_layer(EscapeLayer::new(
        "escape.peek",
        escape_band::CHROME,
        |s| !*s.sidebar_open && s.peek_state().shown(),
        |s, _, tx| s.queue_peek(crate::layout_state::PeekEvent::Escape, tx),
    ));
    crate::commands::register_shell_commands(&mut b);
    macro_rules! reg_slots { ($($s:path),+ $(,)?) => { $(b.register_slot(&$s);)+ }; }
    reg_slots!(
        crate::layout_state::PEEK, crate::layout_state::PEEK_INPUT,
        crate::app::VIEW_RUNS, crate::app::DISPLAY_HZ, crate::app::ACTIVE_RENDERER, crate::app::OUTPUT_ERRORS,
        crate::app::CODE_WRAP, crate::app::MATH, crate::app::FRAMED,
        crate::app::FIXTURE_SENDS, crate::app::AGENT_HOVER, crate::app::CHIP_PREVIEW, crate::view::sidebar::pins::HEARD,
        crate::session_catalog::CATALOG,
        crate::session::meta::flags::FLAGS,
        crate::shell::view::sidebar::SIDEBAR_LIVE,
        crate::events::TAIL_CHANGE,
        crate::speech::SPEECH, crate::crash_notice::CRASH_NOTICE, crate::deep_links::LOOKUPS,
        crate::diag_capture::DIAG_CAPTURE, crate::export_logs::EXPORT_LOGS, crate::install_cli::INSTALL_CLI,
        crate::key_sequence::SEQUENCE, crate::servers::connect_screen::CONNECT_SCREEN, crate::servers::dialog::DIALOG, crate::servers::remove::REMOVE,
        crate::shell::memory_reclaim::SWEEP, crate::shell::tab_hibernate::HIBERNATE,
        crate::servers::health::HEALTH_WAKE, crate::plugin_host::native::embeds::EMBEDS,
        crate::plugin_host::aux_windows::AUX_MANAGER, crate::plugin_host::aux_windows::AUX_HOST, crate::plugin_host::aux_windows::AUX_EDITORS,
        crate::popup::FALLBACK_SEQ, crate::tick::NOW_MINUTE, crate::tick::NOW_SECOND,
        crate::session::pages::HOVER_PREFETCH, crate::view::home::list::HOME_HOVER,
        crate::plugin_host::WINDOW_SLOT_REGIONS, crate::knobs::SAVED_KNOBS,
        crate::view::splash::SPLASH, crate::view::HEADER_FIT, crate::view::SESSION_OVERLAY_REGIONS, crate::shell::chrome::forms::DOCK_FACE_CACHE,
    );
    #[cfg(not(target_arch = "wasm32"))]
    b.register_slot(&crate::servers::sidecar::VERSION_NOTICE);
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    b.register_slot(&crate::open_story::OPEN_DEMO);
    #[cfg(not(target_arch = "wasm32"))]
    b.register_slot(&crate::session::pages::cold_pack::NATIVE_PACK_GATE);
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    b.register_slot(&crate::stories::prototypes::status_activity::LAB);
    let kernel = b.build();
    crate::shortcuts::validate(&kernel.commands);
    kernel
}

/// Core shell and subsystem lifecycle polls registered into declared [`crate::tick::stage`]
/// barriers with explicit `after` dependencies so execution order never depends on feature
/// registration order.
fn register_core_systems(b: &mut KernelBuilder<App>) {
    use crate::tick::stage;

    b.register_slot(&crate::tab_hints::TAB_HINTS);
    b.register_slot(&crate::tabs::pins::PINS);
    b.register_slot(&crate::session_viewed::VIEWING);
    b.register_slot(&crate::view::sidebar::rows::SIDEBAR_TOP_ANCHORS);
    b.register_slot(&crate::view::home::tip::PROVIDER_TIP);
    b.register_slot(&crate::shell::perf::PERF);
    b.register_slot(&WORKING_STAMP);
    b.register_slot(&DOCK_MORPH_STAMP);
    b.register_slot(&crate::keep_awake::KEEP_AWAKE);
    b.add_visibility("perf.visibility", |s, shown, tx| crate::shell::perf::on_visibility(s, shown, tx));
    b.add_close("perf.closing", |s| crate::shell::perf::on_close(s));
    b.add_close("diag_capture.closing", |s| crate::diag_capture::on_close(s));
    b.add_close("keep_awake.closing", crate::keep_awake::on_close);
    b.add_visibility("status_toast.visibility", |s, shown, tx| crate::status_toast::visibility(s, shown, tx));
    b.add_visibility("tab_hints.visibility", |s, shown, tx| {
        if !shown {
            crate::tab_hints::window_left(s, tx);
        }
    });

    // ── Phase 1: Ingest ──────────────────────────────────────────────────────────────────────────
    // Another window changed the session data this one shows.
    b.schedule(stage::INGEST_HYDRATE, "windows.peer.behind", |s, _, _| crate::windows::peer::behind(s));
    b.schedule(stage::INGEST_HYDRATE, "reconnect.audit", |s, _, _| { crate::reconnect::audit(s); false });
    b.schedule(stage::INGEST_HYDRATE, "popup.poll", |s, _, tx| crate::popup::poll(s, tx));

    // The servers the window isn't checked out on: their launches, replies and streams.
    b.schedule(stage::INGEST_SERVERS, "servers.runtime", |s, _, tx| crate::servers::runtime::poll(s, tx));
    // Known: `servers.runtime::sync` creates controllers before `servers.health` calls `runtime::reported`.
    b.schedule(stage::INGEST_SERVERS, "servers.health", |s, _, tx| crate::servers::health::poll(s, tx))
        .after("servers.runtime");
    b.schedule(stage::INGEST_SERVERS, "servers.connect_screen", |s, _, tx| crate::servers::connect_screen::poll(s, tx))
        .after("servers.health");
    // Precaution: `launch.poll` mutates `source`, `tabs`, `route`, `sessions`, `projects`, and `transcripts`.
    b.schedule(stage::INGEST_SERVERS, "launch.poll", |s, _, tx| crate::launch::poll(s, tx))
        .after(if cfg!(target_arch = "wasm32") { "project_switcher.poll" } else { "dictation.poll" })
        .per_server(|s, _, tx| { crate::launch::poll(s, tx); false });
    // Known: `launch.trace` observes `rune::marks` emitted by `launch.poll`.
    b.schedule(stage::INGEST_SERVERS, "launch.trace", |_, _, tx| { crate::launch::trace::poll(tx); false })
        .after("launch.poll");

    // A project's image the icon worker found (or lost): the tiles that read the icons draw again.
    b.schedule(stage::INGEST_LOCAL, "appearance.icons", |s, _, _| {
        if rune::Tracked::untracked(&s.appearance_state.icons).take_found() {
            rune::Tracked::touch(&s.appearance_state.icons);
            true
        } else {
            false
        }
    });
    b.schedule(stage::INGEST_LOCAL, "knobs.sync", |s, _, tx| crate::knobs::sync(s, tx));
    crate::glitch::register(b);
    // Precaution: `egg.poll` reads `reduced_motion`, which `appearance.poll` updates.
    let appearance_poll = b.schedule(stage::INGEST_LOCAL, "appearance.poll", |s, _, tx| crate::appearance::poll(s, tx));
    #[cfg(not(target_arch = "wasm32"))]
    appearance_poll.after("egg.poll");
    #[cfg(target_arch = "wasm32")]
    let _ = appearance_poll;
    b.schedule(stage::INGEST_LOCAL, "text_rendering.poll", |s, _, tx| crate::text_rendering::poll(s, tx));
    // Precaution: `updater.poll` reads `I18N` via `t!("common.requestFailed")` before locale changes.
    let language_poll = b.schedule(stage::INGEST_LOCAL, "language.poll", |s, _, tx| crate::language::poll(s, tx));
    #[cfg(not(target_arch = "wasm32"))]
    language_poll.after("updater.poll");
    #[cfg(target_arch = "wasm32")]
    let _ = language_poll;
    // Precaution: `export_logs.poll`, `install_cli.poll`, and `diag_capture.poll` format toasts via `I18N`.
    b.schedule(stage::INGEST_LOCAL, "export_logs.poll", |s, _, _| crate::export_logs::poll(s)).after("language.poll");
    b.schedule(stage::INGEST_LOCAL, "install_cli.poll", |s, _, _| crate::install_cli::poll(s)).after("language.poll");
    b.schedule(stage::INGEST_LOCAL, "diag_capture.poll", |s, _, tx| crate::diag_capture::poll(s, tx)).after("language.poll");

    // Precaution: `notifications.poll` can change `route` or answer `pending`/`requests` read by `speech.poll`.
    let speech_poll = b.schedule(stage::INGEST_DISPATCH, "speech.poll", |s, _, tx| crate::speech::poll(s, tx));
    #[cfg(not(target_arch = "wasm32"))]
    speech_poll.after("notifications.poll");
    #[cfg(target_arch = "wasm32")]
    let _ = speech_poll;
    // Known: requires `launch.poll` (`INGEST_SERVERS`) for `Source::Live { writes: Some(_) }`;
    // precaution: mutates `settings_open`, `route`, `tabs`, `projects`, and `composer.focused`.
    b.register_overlay(
        OverlayRegistration::<App>::new(crate::deep_links::DEEP_LINK_OVERLAY_ID).with_is_open(crate::deep_links::asking)
            .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                crate::deep_links::dialog(s, &crate::palette::pal(s.dark(cx)), cx)
            })
            .above(crate::session_menu::RENAME_OVERLAY_ID)
            .with_key(|s, ev, tx| crate::deep_links::key(s, ev, tx))
            .with_dismiss(|s, tx| crate::deep_links::decline_current(s, tx)),
    );
    b.schedule(stage::INGEST_DISPATCH, "deep_links.drain", |s, _, tx| crate::deep_links::drain(s, tx))
        .after("panels.sync_composer");

    b.schedule(stage::DERIVE_TIMELINE, "turn_errors.poll", |s, _, tx| crate::turn_errors::poll(s, tx));
    b.register_slot(&crate::session::media::INDEX);
    b.schedule(stage::DERIVE_TIMELINE, "session_media.poll", |s, _, _| crate::session::media::poll(s));
    b.schedule(stage::INGEST_SESSION_PRE, "flags.poll", |s, _, tx| crate::session::meta::flags::poll(s, tx));

    b.schedule(stage::INGEST_PAGES, "session_pages.poll", |s, _, tx| crate::shell::navigation::list::poll_pages(s, tx))
        .per_server(|s, _, tx| { crate::shell::navigation::list::poll_pages(s, tx); false });
    // Precaution: both `session_pages.poll` and `app.output_errors` push toasts via `App::toast`.
    b.schedule(stage::INGEST_PAGES, "app.output_errors", |s, _, _| {
        let mut changed = false;
        while let Some(why) = s
            .kernel
            .slots
            .untracked(&crate::app::OUTPUT_ERRORS)
            .0
            .as_ref()
            .and_then(|(_, rx)| rx.try_recv().ok())
        {
            crate::status_toast::fail(s, opencode_i18n::t!("common.requestFailed"), why);
            changed = true;
        }
        changed
    })
    .after("session_pages.poll");
    // Known: `session_pages.poll` updates `pages.first_read_done` and calls `context_window_landed`.
    b.schedule(stage::INGEST_PAGES, "context_window.poll", |s, _, _| s.poll_context_window())
        .after("session_pages.poll");
    // Precaution: `jobs.poll` executes arbitrary `Apply` closures that can touch any `App` state.
    b.schedule(stage::INGEST_PAGES, "jobs.poll", |s, _, tx| crate::shell::navigation::list::poll_jobs(s, tx))
        .after_all(if cfg!(target_arch = "wasm32") {
            &["context_window.poll", "inbox.outbox"]
        } else {
            &["context_window.poll", "inbox.outbox", "open_in.poll"]
        })
        .per_server(|s, _, tx| { s.poll_server_jobs(tx); false });

    b.schedule(stage::INGEST_STREAM, "tick.stream", |s, now, tx| {
        crate::shell::navigation::list::animate_moves(s, tx, |s, tx| crate::tick::poll_stream(s, now, tx))
    })
    .per_server(|s, _, tx| {
        crate::shell::navigation::list::animate_moves(s, tx, crate::incoming::poll_background);
        crate::stop::poll(s);
        false
    });
    // Active server finishes `INGEST_STREAM` in one contiguous `POLL_STREAM` span before parked servers share the remaining frame slice (`POLL_BG_SERVERS`).
    b.schedule(stage::INGEST_STREAM, "servers.background", |s, _, tx| crate::shell::navigation::list::poll_background(s, tx))
        .after("session_viewed.poll");
    // Known: `tick.submit` commits staged reverts and mutates `composer`/`inboxes`/`transcripts`/`route`.
    b.schedule(stage::INGEST_STREAM, "tick.submit", |s, _, tx| crate::tick::poll_submit(s, tx))
        .after("history.jump")
        .per_server(|s, _, tx| {
            s.queue_timers_parked(tx);
            false
        });
    // Known: reads the idle marks `tick.stream` brings and the `route` `tick.submit` may change.
    b.schedule(stage::INGEST_STREAM, "session_viewed.poll", |s, _, tx| crate::shell::navigation::list::poll_viewed(s, tx))
        .after_all(&["tick.stream", "tick.submit"])
        .per_server(|s, _, tx| { crate::session_viewed::poll_retries(s, tx); false });

    // ── Phase 2: Derive ──────────────────────────────────────────────────────────────────────────
    b.schedule(stage::DERIVE_TIMELINE, "timeline.dock_morph", |s, _, tx| poll_dock_morph(s, tx));
    // Known: `subagents.shells::followed` reads `expanded` before `disclosure.poll` drops closed folds.
    b.schedule(stage::DERIVE_TIMELINE, "disclosure.poll", crate::disclosure::poll).after("subagents.shells");
    // Known: `projection.rs` reads `expanded` updated by `disclosure.poll`.
    b.schedule(stage::DERIVE_TIMELINE, "timeline.projection", |s, _, tx| session_view::timeline::projection_poll(s, tx))
        .after("disclosure.poll");
    b.schedule(stage::DERIVE_TIMELINE, "line_reveal.poll", |s, now, tx| {
        let outcome = crate::line_reveal::poll_outcome(s, now, tx);
        if outcome.tail_stepped
            && let Some(sid) = session_view::TimelineHost::active_session_id(s).map(str::to_owned)
        {
            s.tail_moves(&sid);
            if session_view::TimelineHost::smooth_timeline(s)
                && !matches!(s.kernel.slots.untracked(&crate::events::TAIL_CHANGE), crate::events::TailChange::Page)
            {
                tx.animated();
            }
        }
        crate::tick::record_line_reveal_poll_stamp(s, tx);
        outcome.changed()
    });
    // Known: reads `line_hold` drained by `line_reveal.poll` so final drip steps enter `Handoff::Settling` immediately.
    b.schedule(stage::DERIVE_TIMELINE, "working.sync", |s, _, tx| poll_working(s, tx))
        .after("line_reveal.poll");
    b.schedule(stage::DERIVE_TIMELINE, "copied.poll", crate::copied::poll);
    b.schedule(stage::DERIVE_TIMELINE, "diagram.poll", crate::diagram::poll);
    b.schedule(stage::DERIVE_TIMELINE, "timeline.images", |s, now, tx| session_view::images::poll(s, now, tx));
    // An equation finished rendering: this window's rows that drew it build again.
    b.schedule(stage::DERIVE_TIMELINE, "timeline.math", |s, _, _| { let c = session_view::poll_math(s); if c { crate::files::markdown::note_math_changed(); } c });
    b.schedule(stage::DERIVE_TIMELINE, "chip_preview.poll", |s, now, tx| session_view::session_chips::preview::poll(s, now, tx));
    crate::model_picker::register_systems(b);

    // ── Phase 3: React ───────────────────────────────────────────────────────────────────────────
    // Precaution: `browser.poll` fires `Browser.Picked` into plugins; run after review/files/terminal.
    #[cfg(not(target_arch = "wasm32"))]
    b.schedule(stage::REACT_PANELS, "browser.poll", |s, _, tx| crate::plugin_host::native::browser::poll(s, tx))
        .after_all(&["review.poll", "files.poll", "mcp_apps.poll", "terminal.poll"]);
    // Known: `plugin_watched_stamp` hashes `review::REVIEW` and `workspace_panes.browser` and `browser.poll`
    // completes CDP promises / fires `Browser.Picked` before plugin VMs poll.
    #[cfg(not(target_arch = "wasm32"))]
    b.schedule(stage::REACT_PANELS, "plugin_host.poll", |s, _, tx| s.poll_plugins(tx)).after("browser.poll");
    #[cfg(target_arch = "wasm32")]
    b.schedule(stage::REACT_PANELS, "plugin_host.poll", |s, _, tx| s.poll_plugins(tx))
        .after_all(&["review.poll", "files.poll", "terminal.poll"]);
    // Precaution: `plugin_host.poll` and `workspace_tools.rune_mcp` (`tools::execute`) can mutate
    // `source`/session state before turn diffs start.
    b.schedule(stage::REACT_PANELS, "turn_diffs.poll", |s, _, _| s.poll_turn_diffs()).after("workspace_tools.rune_mcp");

    b.schedule(stage::REACT_STATUS, "key_sequence.focus", crate::key_sequence::poll_focus_scope);
    b.schedule(stage::REACT_STATUS, "reconnect.poll", |s, _, tx| crate::reconnect::poll(s, tx));
    // Known: `reconnect.poll` calls `session_state::reconnected` mutating `services.session_states`.
    b.schedule(stage::REACT_STATUS, "session_state.poll", |s, _, tx| crate::session_state::poll(s, tx))
        .after("reconnect.poll")
        .per_server(|s, _, tx| { crate::session_state::poll(s, tx); false });
    // Known: `tips.poll` can push a toast polled here, and closing an undo-delete toast calls
    // `undo::toast_closed` -> `send_delete` before `REACT_SHELL`; precaution: `session_state.poll`
    // reads `sessions` before an undo-delete toast commits.
    b.schedule(stage::REACT_STATUS, "status_toast.poll", |s, now, tx| crate::status_toast::poll(s, now, tx))
        .after_all(&["session_state.poll", "tips.poll"]);

    b.schedule(stage::REACT_SHELL, "layout_state.poll", |s, now, tx| crate::layout_state::poll(s, now, tx));
    b.schedule(stage::REACT_SHELL, "session.landing", |s, _, tx| s.resolve_landing(tx));
    b.schedule(stage::REACT_SHELL, "splash.poll", |s, _, tx| crate::view::splash::poll(s, tx));
    // Known/precaution: reads `tab_layout()` and `narrow` settled by `layout_state.poll` -> `narrow.poll`.
    b.schedule(stage::REACT_SHELL, "inbox_model.poll", |s, now, tx| crate::inbox_model::poll(s, now, tx))
        .after("narrow.poll")
        .per_server(crate::inbox_model::poll_branches);
    b.schedule(stage::REACT_SHELL, "hover_prefetch.poll", crate::session::pages::poll_hover_prefetch);
    b.schedule(stage::REACT_SHELL, "home_hover.poll", crate::view::home::list::poll_home_hover);
    b.schedule(stage::REACT_SHELL, "tab_hints.poll", |s, now, tx| crate::tab_hints::poll(s, now, tx));
    // Known: reads `tab_layout()` and `settings_open()` settled by `layout_state.poll` -> `narrow.poll`.
    b.schedule(stage::REACT_SHELL, "nav.settle_moves", |s, _, tx| crate::shell::navigation::list::settle_moves(s, tx))
        .after("session_status.poll");
    b.schedule(stage::REACT_SHELL, "session_status.poll", |s, now, tx| crate::session_status::poll(s, now, tx))
        .after("narrow.poll")
        .per_server(|s, now, tx| { crate::session_status::poll(s, now, tx); false });

    // ── Phase 4: Persist ─────────────────────────────────────────────────────────────────────────
    // Known: `restore.persist` runs `hydrate_restore` mutating `tabs`/`route`/`window` before
    // window, taskbar, and jump-list persistence.
    b.schedule(stage::PERSIST_FLUSH, "windows.persist", crate::windows::persist_poll::poll)
        .after("restore.persist");
    b.schedule(stage::PERSIST_FLUSH, "tab_hibernate.poll", crate::shell::tab_hibernate::poll)
        .after("windows.persist");
    b.schedule(stage::PERSIST_FLUSH, "keep_awake.poll", |s, _, _| crate::keep_awake::poll(s))
        .after("windows.persist");
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WorkingLivenessStamp {
    cells: [(u64, u64); 8],
    transcripts_cell: u64,
    checkout: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WorkingActiveStamp {
    other: [u64; 7],
    working: u64,
    software_decorative_reduced: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WorkingStamp {
    liveness: WorkingLivenessStamp,
    active: WorkingActiveStamp,
    transcripts_ver: u64,
}

#[derive(Default)]
struct WorkingStampCell(std::cell::Cell<Option<WorkingStamp>>);

static WORKING_STAMP: opencode_kernel::Slot<WorkingStampCell> = opencode_kernel::Slot::new();

enum WorkingSyncMode { Idle, ActiveOnly, Full }

#[inline]
fn cell_tv<T>(t: &rune::Tracked<T>) -> (u64, u64) { (rune::Tracked::id(t), rune::Tracked::version(t)) }

fn working_stamp(s: &App) -> WorkingStamp {
    use rune::Tracked;
    WorkingStamp {
        liveness: WorkingLivenessStamp {
            cells: [
                cell_tv(&s.running), cell_tv(&s.inboxes), cell_tv(&s.pending), crate::session_cost::sessions_structural_version(s),
                cell_tv(&s.stops), cell_tv(&s.queue.starts), cell_tv(&s.unsent), cell_tv(&s.source),
            ],
            transcripts_cell: Tracked::id(&s.transcripts),
            checkout: s.checkout.version(),
        },
        active: WorkingActiveStamp {
            other: [
                Tracked::version(&s.route), Tracked::version(&s.settings),
                Tracked::version(&s.timeline_fx.ends), Tracked::version(&s.appearance_state.reduced_motion),
                Tracked::version(&s.appearance_state.language), Tracked::version(&s.diag.knobs),
                s.kernel.slots.version(&crate::subagents::SHELLS),
            ],
            working: Tracked::version(&s.timeline_fx.working),
            software_decorative_reduced: session_view::TimelineHost::software_decorative_reduced(s),
        },
        transcripts_ver: Tracked::version(&s.transcripts),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DockMorphStamp {
    route: u64,
    pending: (u64, u64),
    requests: (u64, u64),
    permission_sent: (u64, u64),
    settings: u64,
    dock: (u64, u64),
    source: (u64, u64),
}

#[derive(Default)]
struct DockMorphStampCell(std::cell::Cell<Option<DockMorphStamp>>);

static DOCK_MORPH_STAMP: opencode_kernel::Slot<DockMorphStampCell> = opencode_kernel::Slot::new();

fn dock_morph_stamp(s: &App) -> DockMorphStamp {
    use rune::Tracked;
    let sl = &s.kernel.slots;
    DockMorphStamp {
        route: Tracked::version(&s.route),
        pending: cell_tv(&s.pending),
        requests: cell_tv(&s.requests),
        permission_sent: (sl.cell_id(&crate::permission::PERMISSION_SENT), sl.version(&crate::permission::PERMISSION_SENT)),
        settings: Tracked::version(&s.settings),
        dock: (sl.cell_id(&crate::question::QUESTION), sl.version(&crate::question::QUESTION)),
        source: cell_tv(&s.source),
    }
}

/// Stamp-gates `permission::sync` + `dock_face_changed_since_stream` when `pending` is empty
/// so steady frames skip redundant `dock_face_str()` evaluations while non-empty pending queues
/// always reconcile `auto_accepts()` eligibility.
fn poll_dock_morph(s: &mut App, tx: &mut rune::Tx) -> bool {
    if rune::Tracked::untracked(&s.pending).is_empty() {
        let cur = dock_morph_stamp(s);
        if s.kernel.slots.untracked(&DOCK_MORPH_STAMP).0.get() == Some(cur) {
            return false;
        }
    }
    session_view::dock::permission::sync(s);
    if let Some(id) = s.popup.tag_str().and_then(|tag| tag.strip_prefix(crate::permission::MENU_TAG))
        && s.dock_face_str() != Some(id)
    {
        crate::popup::dismiss(s, tx);
    }
    if s.dock_face_changed_since_stream() {
        s.morph(tx);
    }
    let next = rune::Tracked::untracked(&s.pending).is_empty().then(|| dock_morph_stamp(s));
    s.kernel.slots.untracked(&DOCK_MORPH_STAMP).0.set(next);
    false
}

/// Stamp-gates `working::sync` so steady/animation/drip frames skip tracked-session scans and
/// transcript-only SSE deltas inspect only edited session IDs via `TranscriptEdits`.
fn poll_working(s: &mut App, tx: &mut rune::Tx) -> bool {
    // Seal a turn only after its last hint has seen this frame's stream events.
    let hint_changed = crate::background::poll(s, tx);
    let cur = working_stamp(s);
    rune::Tracked::untracked(&s.timeline_fx.working).sync_knobs_version(
        cell_tv(&s.diag.knobs),
        rune::Tracked::untracked(&s.diag.knobs).as_ref(),
    );
    let prev = s.kernel.slots.untracked(&WORKING_STAMP).0.get();
    let mode = match prev {
        None => WorkingSyncMode::Full,
        Some(p) if p.liveness != cur.liveness => WorkingSyncMode::Full,
        Some(p) if p.transcripts_ver == cur.transcripts_ver => {
            if p.active == cur.active { WorkingSyncMode::Idle } else { WorkingSyncMode::ActiveOnly }
        }
        Some(p) => match s.transcript_edits.edited_sessions(cur.liveness.transcripts_cell, p.transcripts_ver, cur.transcripts_ver) {
            None => WorkingSyncMode::Full,
            Some(edited) => {
                let active_sid = s.active_session_id();
                let working = rune::Tracked::untracked(&s.timeline_fx.working);
                let running = rune::Tracked::untracked(&s.running);
                let stops = rune::Tracked::untracked(&s.stops);
                let (mut flipped, mut active_edited) = (false, false);
                for id in edited {
                    active_edited |= active_sid == Some(id);
                    // While `id` is already tracked live, present in `s.running`, and not
                    // stopping, `timeline_live(id)` is guaranteed `true`: skip the scan.
                    if working.since(id).is_some() && running.contains(id) && !stops.pending(id) {
                        continue;
                    }
                    if working.since(id).is_some() != s.timeline_live(id) {
                        flipped = true;
                        break;
                    }
                }
                if flipped { WorkingSyncMode::Full }
                else if active_edited || p.active != cur.active { WorkingSyncMode::ActiveOnly }
                else { WorkingSyncMode::Idle }
            }
        },
    };
    let changed = match mode {
        WorkingSyncMode::Idle if !hint_changed && crate::working::idle_tick(s, tx) => false,
        WorkingSyncMode::Idle | WorkingSyncMode::ActiveOnly => crate::working::sync_active(s, tx),
        WorkingSyncMode::Full => crate::working::sync(s, tx),
    } || hint_changed;
    let mut stored = cur;
    stored.active.working = rune::Tracked::version(&s.timeline_fx.working);
    s.kernel.slots.untracked(&WORKING_STAMP).0.set(Some(stored));
    if changed && let Some(sid) = s.active_session_id().map(str::to_owned) {
        s.tail_moves(&sid);
    }
    changed
}
