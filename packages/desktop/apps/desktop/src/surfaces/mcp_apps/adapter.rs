//! Desktop host adapter implementing `McpAppsHost`, `McpAppsFeature`, panel provider bridges, and
//! concrete `App` entry-point wrappers for `opencode-feature-mcp-apps` (native and `wasm32`).

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use browser_pane::{BrowserHost, EngineStatus, Fault};
    use opencode_feature_mcp_apps::host::{EngineProgressKeys, McpAppsHost, QuietHostCells};
    use opencode_feature_mcp_apps::{McpAppChat, McpApps, chat, panel, poll, state, view};
    use opencode_feature_panels::{
        CloseButtonMode, PanelRegistration, PanelSessionCtx, PanelTabDesc, PanelViewCtx,
        SessionPane,
    };
    use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
    use opencode_kit::client::Server;
    use opencode_kit::quote::PromptComment;
    use opencode_kit::servers::ServerKey;
    use opencode_ui::palette::Pal;
    use rune::{El, TextStyle, Tracked, Tx};
    use rune_theme_opencode::icons as ic;

    use crate::{App, Route, Source};

    pub static MCP_APPS: Slot<McpApps> = Slot::new();
    pub static MCP_APP_CHAT: Slot<McpAppChat> = Slot::new();

    /// Pending MCP App model contexts taken for an outgoing prompt; restored if admission fails.
    #[derive(Default)]
    pub struct TakenAppContexts(Vec<chat::TakenContext>);

    impl TakenAppContexts {
        pub fn is_empty(&self) -> bool {
            self.0.is_empty()
        }
    }

    /// Kernel feature registration for MCP Apps.
    pub struct McpAppsFeature;

    impl Feature<App> for McpAppsFeature {
        fn id(&self) -> &'static str {
            "feature.mcp_apps"
        }

        fn register(&self, builder: &mut KernelBuilder<App>) {
            builder.register_slot(&MCP_APPS);
            builder.register_slot(&MCP_APP_CHAT);
            builder.add_setup("mcp_apps.waker", |s, w| {
                s.kernel.slots.get_mut(&MCP_APPS).set_waker(w.clone());
                s.kernel.slots.get_mut(&MCP_APP_CHAT).set_waker(w);
            });
            builder.register_overlay(
                OverlayRegistration::<App>::new(chat::OVERLAY_ID)
                    .with_is_open(asking_message)
                    .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                        let _ = s.kernel.slots.try_get(&MCP_APP_CHAT);
                        let p = crate::palette::pal(s.dark(cx));
                        chat::render_dialog(s, &p, cx, s.effective_zoom())
                    })
                    .above(crate::deep_links::DEEP_LINK_OVERLAY_ID)
                    .with_key(|s, ev, tx| {
                        // A docked card yields Escape to any menu or dialog over it.
                        ev.key == rune::Key::Escape
                            && !(message_docked(s) && crate::keys::covers_input(s))
                            && chat::handle_key(s, ev, tx)
                    })
                    .with_dismiss(|s, tx| chat::decline_current(s, tx)),
            );
            builder
                .schedule(
                    crate::tick::stage::REACT_PANELS,
                    "mcp_apps.poll",
                    |s, _, tx| poll::poll(s, tx),
                )
                .after("files.poll");
        }
    }

    impl McpAppsHost for App {
        fn mcp_apps_untracked(&self) -> &McpApps {
            self.kernel.slots.untracked(&MCP_APPS)
        }

        fn try_mcp_apps_untracked(&self) -> Option<&McpApps> {
            self.kernel.slots.try_untracked(&MCP_APPS)
        }

        fn mcp_apps_mut(&mut self) -> &mut McpApps {
            self.kernel.slots.get_mut(&MCP_APPS)
        }

        fn mcp_app_chat_untracked(&self) -> &McpAppChat {
            self.kernel.slots.untracked(&MCP_APP_CHAT)
        }

        fn try_mcp_app_chat_untracked(&self) -> Option<&McpAppChat> {
            self.kernel.slots.try_untracked(&MCP_APP_CHAT)
        }

        fn mcp_app_chat_mut(&mut self) -> &mut McpAppChat {
            self.kernel.slots.get_mut(&MCP_APP_CHAT)
        }

        fn quiet_host_cells(&self) -> QuietHostCells {
            let slots = &self.kernel.slots;
            QuietHostCells {
                mcp_apps: (slots.cell_id(&MCP_APPS), slots.version(&MCP_APPS)),
                browser: (
                    Tracked::id(&self.workspace_panes.browser),
                    Tracked::version(&self.workspace_panes.browser),
                ),
                checkout: (
                    Tracked::id(self.checkout.tracked()),
                    self.checkout.version(),
                ),
                source: (Tracked::id(&self.source), Tracked::version(&self.source)),
                flags: slots
                    .try_tracked(&crate::session::meta::flags::FLAGS)
                    .map_or((0, 0), |t| (Tracked::id(t), Tracked::version(t))),
                sessions_lineage: crate::session_cost::sessions_lineage_version(self),
                tabs: (Tracked::id(&self.tabs), Tracked::version(&self.tabs)),
            }
        }

        fn browser_host_untracked(&self) -> &BrowserHost {
            &Tracked::untracked(&self.workspace_panes.browser).host
        }

        fn browser_host_mut(&mut self) -> &mut BrowserHost {
            &mut self.workspace_panes.browser.host
        }

        fn use_mock_browser(&self) -> bool {
            App::use_mock_browser(self)
        }

        fn start_browser_install(&mut self) {
            App::start_browser_install(self);
        }

        fn sync_visible_browser_tabs(&mut self) {
            App::sync_visible_browser_tabs(self);
        }

        fn is_embed_tab(&self, tab_id: u64) -> bool {
            crate::plugin_host::native::embeds::is_embed_tab(self, tab_id)
        }

        fn engine_progress_card(
            &self,
            p: &Pal,
            status: &EngineStatus,
            keys: EngineProgressKeys,
        ) -> Option<El> {
            crate::surfaces::browser::view::engine_progress_card(
                p,
                status,
                crate::surfaces::browser::view::ProgressKeys {
                    card: keys.card,
                    mb: keys.mb,
                    track: keys.track,
                    fill: keys.fill,
                },
                || None,
            )
        }

        fn engine_fault_text(&self, fault: &Fault) -> String {
            crate::surfaces::browser::view::fault_text(fault)
        }

        fn surface_instance_id(
            &self,
            kind: u8,
            plugin: &str,
            item: &str,
            node_key: Option<&str>,
        ) -> u64 {
            crate::surfaces::browser::view::surface_instance_id(kind, plugin, item, node_key)
        }

        fn active_server(&self) -> &ServerKey {
            crate::servers::runtime::active(self)
        }

        fn live_server_for_key(&self, server: &ServerKey) -> Option<Server> {
            crate::servers::runtime::live_server_for_key(self, server)
        }

        fn session_dir(&self, server: &ServerKey, session: &str) -> Option<String> {
            if *crate::servers::runtime::active(self) == *server
                && let Some(info) = self.session_untracked(session)
                && !info.directory.is_empty()
            {
                return Some(info.directory.clone());
            }
            self.route_session_dir(server, session).map(str::to_owned)
        }

        fn mcp_apps_enabled(&self, session: &str) -> bool {
            crate::session::meta::flags::mcp_apps(self, session)
        }

        fn mcp_apps_disabled(&self, session: &str) -> bool {
            crate::session::meta::flags::mcp_apps_disabled(self, session)
        }

        fn app_version(&self) -> String {
            crate::updater::display_version(self)
        }

        fn open_external_url(&mut self, tx: &mut Tx, url: &str) {
            crate::open_in::open_external(tx, url);
        }

        fn can_send_to(&self, server: &ServerKey) -> bool {
            if !crate::attended() || crate::flag("--read-only") {
                return false;
            }
            if crate::servers::runtime::same_peer_key(server, self.checkout.active_untracked()) {
                return matches!(
                    Tracked::untracked(&self.source),
                    Source::Live { allow_send: true, .. }
                );
            }
            true
        }


        fn is_active_session(&self, server: &ServerKey, session: &str) -> bool {
            matches!(
                Tracked::untracked(&self.route),
                Route::Session { server: rs, id }
                    if id == session && crate::servers::runtime::same_peer_key(rs, server)
            )
        }

        fn session_title(&self, server: &ServerKey, session: &str) -> Option<String> {
            crate::servers::runtime::same_peer_key(server, self.checkout.active_untracked())
                .then(|| self.session_untracked(session))
                .flatten()
                .map(|info| info.title.as_ref().to_owned())
        }

        fn toast(&mut self, title: String, body: String) {
            crate::status_toast::say(self, title, body);
        }

        fn consent_dock_available(&self) -> bool {
            let Route::Session { id, .. } = &*self.route else { return false };
            let _paused = rune::tracked::Paused::new();
            // `dock_face_str`, not `dock_shown` or `composer_mounted`: both ask this back.
            self.dock_face_str().is_none()
                && active_route_session(self).is_some()
                && !self.window.is_settings()
                && !self.settings_open()
                && !crate::servers::connect_screen::should_show(self)
                && (!self.narrow() || self.narrow_view() == crate::narrow::CONVERSATION)
                && self.displayed_session(id) == Some(id.as_str())
                && self.has_composer()
                && crate::launch::saved::page_tab::root_of(self, id) == id
                && crate::session_state::view(self, id) == crate::session_state::View::Session
        }

        fn consent_dock_changed(&mut self, open: bool, tx: &mut Tx) {
            use session_view::TimelineHost as _;
            tx.animated();
            tx.motion_curve(session_view::dock::knobs::morph(self.knobs()));
            tx.follow_edge();
            if open {
                crate::plugin_host::native::blur_composer_and_fields(self);
                crate::panels::blur_side_focus(self);
                return;
            }
            let in_dock = tx.focused().is_none_or(|k| k.starts_with("mcp-app-msg")) || tx.focus_within("composer");
            if in_dock && self.has_composer() && crate::auto_focus_composer(tx) {
                self.composer.focused = true;
            }
        }

        fn image_cache(&self) -> std::sync::Arc<rune::ImageCache> {
            Tracked::untracked(&self.composer_ext.attach.store).image_cache()
        }

        fn side_panel_open(&self) -> bool {
            opencode_feature_panels::side_open(self)
        }

        fn side_tab_visible(&self, key: &str) -> bool {
            opencode_feature_panels::side_tab_visible(self, key)
        }

        fn show_side_tab(&mut self, session: &str, key: &str) {
            opencode_feature_panels::show_side_tab(self, session, key, Some(SessionPane::Side));
        }

        fn close_side_tab(&mut self, session: &str, key: &str, tx: &mut Tx) {
            opencode_feature_panels::close_side_tab_for_session(self, session, key, true, tx);
        }

        fn toggle_side_panel(&mut self, tx: &mut Tx) {
            opencode_feature_panels::toggle_side_region(self, tx);
        }

        fn bump_panels_scope(&mut self) {
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        }

        fn dark_untracked(&self) -> bool {
            // `plugins.dark` only updates while a plugin surface renders, so it stays light without one.
            Tracked::untracked(&self.workspace_panes.browser)
                .host
                .is_dark()
                .unwrap_or_else(|| Tracked::untracked(&self.plugins).dark.get())
        }

        fn panel_scale_untracked(&self) -> f32 {
            Tracked::untracked(&self.plugins).panel_scale.get()
        }

        fn view_scale(&self) -> f32 {
            crate::windows::view_scale(self)
        }

        fn parent_visible(&self) -> bool {
            !self.window.hidden
                && !Tracked::untracked(&self.workspace_panes.browser)
                    .visibility
                    .window
                    .is_hidden()
                && !App::settings_open(self)
        }

        fn ime_blocked_by_focus(&self) -> bool {
            self.composer.focused || crate::plugin_host::field_focused(self)
        }

        fn blur_composer_and_plugin_fields(&mut self) {
            crate::plugin_host::native::blur_composer_and_fields(self);
        }

        fn loading_shimmer(&self, p: &Pal, label: &str, font: TextStyle) -> El {
            session_view::working::shimmer(self, p, label, font)
        }
    }

    pub fn panel_registration() -> PanelRegistration {
        PanelRegistration::new(panel::PLUGIN, panel::PANEL_ORDER, SessionPane::Side, true)
            .with_default_width(panel::PANEL_DEFAULT_WIDTH)
    }

    pub fn panel_list(app: &App, ctx: &PanelSessionCtx<'_>) -> Vec<PanelTabDesc> {
        panel::list_panel_tabs(app, ctx.session_id, ctx.open_ids)
            .into_iter()
            .map(|tab| {
                let mut desc = PanelTabDesc::new(tab.id, tab.title).icon(&ic::LAYOUT_RIGHT);
                desc.closable = CloseButtonMode::Standard;
                desc
            })
            .collect()
    }

    pub fn panel_render(app: &App, p: &Pal, ctx: &PanelViewCtx<'_>) -> El {
        panel::render_panel(app, p, ctx.session_id, &ctx.tab.id)
    }

    pub fn panel_version(app: &App) -> u64 {
        panel::panel_version(app)
    }

    pub fn panel_tab_on_active_server(app: &App, tab_id: &str) -> bool {
        panel::panel_tab_on_active_server(app, tab_id)
    }

    pub fn panel_closed(app: &mut App, session: &str, tab: &str, tx: &mut Tx) {
        panel::panel_closed(app, session, tab, tx);
    }

    pub fn stamp(app: &App, session: &str) -> u64 {
        state::stamp(app, session)
    }

    pub fn render(
        app: &App,
        p: &Pal,
        session: &str,
        call: &session_view::tools::Call<'_>,
    ) -> Option<El> {
        view::render_inline(app, p, session, call)
    }

    pub fn render_group(
        app: &App,
        p: &Pal,
        session: &str,
        calls: &[session_view::tools::Call<'_>],
    ) -> Option<El> {
        view::render_inline_group(app, p, session, calls)
    }

    pub fn height(app: &App, session: &str, call: &session_view::tools::Call<'_>) -> f32 {
        view::estimate_height(app, session, call)
    }

    pub fn group_height(app: &App, session: &str, calls: &[session_view::tools::Call<'_>]) -> f32 {
        view::estimate_group_height(app, session, calls)
    }

    pub fn is_empty(app: &App) -> bool {
        state::is_empty(app)
    }

    pub fn has_pending_work(app: &App) -> bool {
        state::has_pending_work(app)
    }

    pub fn is_mcp_app_tab(app: &App, tab_id: u64) -> bool {
        state::is_mcp_app_tab(app, tab_id)
    }

    pub fn active_visible_tab_ids(app: &App) -> Vec<u64> {
        state::active_visible_tab_ids(app)
    }

    pub fn on_engine_tab_closed(app: &mut App, tab_id: u64) -> bool {
        state::on_engine_tab_closed(app, tab_id)
    }

    pub fn close_all(app: &mut App) {
        chat::close_all(app);
        state::close_all(app);
    }

    pub fn forget_session_on(app: &mut App, server: &ServerKey, sid: &str) {
        chat::forget_session_on(app, server, sid);
        state::forget_session_on(app, server, sid);
    }

    pub fn on_flag_disabled(app: &mut App, server: &ServerKey, tx: &mut Tx) {
        chat::on_flag_disabled(app, server);
        state::on_flag_disabled(app, server, tx);
    }

    pub fn on_rest(app: &mut App) {
        chat::on_rest(app);
        state::on_rest(app);
    }

    pub fn on_ime(app: &mut App, ime: &rune::Ime) -> bool {
        state::on_ime(app, ime)
    }

    fn asking(app: &App) -> bool {
        app.kernel
            .slots
            .try_get(&MCP_APP_CHAT)
            .is_some_and(McpAppChat::is_asking)
    }

    /// Whether the fallback consent dialog is open.
    pub fn asking_message(app: &App) -> bool {
        asking(app) && !chat::is_docked(app)
    }

    /// Whether a consent card stands in the composer's place.
    pub fn message_docked(app: &App) -> bool {
        asking(app) && chat::is_docked(app)
    }

    pub fn focus_message_dock(app: &mut App, tx: &mut Tx) {
        crate::plugin_host::native::blur_composer_and_fields(app);
        chat::focus_cancel(tx);
    }

    pub fn message_dock(app: &App, p: &Pal) -> Option<Vec<El>> {
        if !message_docked(app) {
            return None;
        }
        let quiet = session_view::TimelineHost::reduced_motion(app) || opencode_ui::style::settled_software();
        let fade = if quiet { rune::Transition::none() } else { crate::question::face_transition(app) };
        chat::render_dock(app, p, fade)
    }

    fn active_route_session(app: &App) -> Option<(&ServerKey, &str)> {
        let Route::Session { server, id } = Tracked::untracked(&app.route) else {
            return None;
        };
        let active = app.checkout.active_untracked();
        crate::servers::runtime::same_peer_key(server, active).then_some((active, id.as_str()))
    }

    /// Stamp of what MCP Apps draw in the composer: context chips or a docked consent card.
    pub fn context_stamp(app: &App) -> u64 {
        let Some(chat) = app.kernel.slots.try_untracked(&MCP_APP_CHAT) else {
            return 0;
        };
        if chat.is_asking() {
            let docked = chat::dock_stamp(app);
            if docked != 0 {
                return docked;
            }
        }
        if !chat.has_any_context() {
            return 0;
        }
        let Some((server, sid)) = active_route_session(app) else {
            return 0;
        };
        chat.context_stamp(server, sid)
    }

    /// Context chips above the prompt, followed by `below`. Shell mode sends no context.
    pub fn composer_chips(app: &App, p: &Pal, below: Option<El>) -> Option<El> {
        let chips = app
            .kernel
            .slots
            .try_get(&MCP_APP_CHAT)
            .filter(|c| c.has_any_context() && !app.kernel.slots.get(&crate::add_menu::ADD_MENU).shell())
            .and_then(|c| {
                let (server, sid) = active_route_session(app)?;
                chat::composer_chips::<App>(c, p, server, sid)
            });
        match (chips, below) {
            (Some(chips), Some(below)) => Some(rune::col().key("mcp-app-slot").w_full().child(chips).child(below)),
            (chips, below) => chips.or(below),
        }
    }

    pub fn take_for_prompt(
        app: &mut App,
        text: &mut String,
        comments: &mut Vec<PromptComment>,
    ) -> TakenAppContexts {
        if !app
            .kernel
            .slots
            .try_untracked(&MCP_APP_CHAT)
            .is_some_and(McpAppChat::has_any_context)
        {
            return TakenAppContexts::default();
        }
        let Some((server, sid)) =
            active_route_session(app).map(|(s, id)| (s.clone(), id.to_owned()))
        else {
            return TakenAppContexts::default();
        };
        let taken = chat::take_session_contexts(app, &server, &sid);
        if !taken.is_empty() {
            chat::append_contexts(text, &taken);
            comments.extend(taken.iter().map(chat::context_note));
        }
        TakenAppContexts(taken)
    }

    pub fn restore_for_prompt(app: &mut App, taken: TakenAppContexts) {
        if !taken.0.is_empty() {
            chat::restore_session_contexts(app, taken.0);
        }
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
pub use native::MCP_APP_CHAT;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    MCP_APPS, McpAppsFeature, active_visible_tab_ids,
    asking_message, close_all, context_stamp, composer_chips, focus_message_dock, message_dock, message_docked, forget_session_on,
    group_height, has_pending_work, height, is_empty, is_mcp_app_tab, on_engine_tab_closed,
    on_flag_disabled, on_ime, on_rest, panel_closed, panel_list, panel_registration, panel_render,
    panel_tab_on_active_server, panel_version, render, render_group, restore_for_prompt, stamp,
    take_for_prompt,
};

#[cfg(target_arch = "wasm32")]
mod web {
    use opencode_feature_mcp_apps::{McpApps, web as stubs};
    use opencode_kernel::{Feature, KernelBuilder, Slot};
    use opencode_kit::quote::PromptComment;
    use opencode_ui::palette::Pal;
    use rune::El;

    use crate::App;

    pub static MCP_APPS: Slot<McpApps> = Slot::new();

    #[derive(Default)]
    pub struct TakenAppContexts;

    impl TakenAppContexts {
        pub const fn is_empty(&self) -> bool {
            true
        }
    }

    pub struct McpAppsFeature;

    impl Feature<App> for McpAppsFeature {
        fn id(&self) -> &'static str {
            "feature.mcp_apps"
        }

        fn register(&self, builder: &mut KernelBuilder<App>) {
            builder.register_slot(&MCP_APPS);
        }
    }

    pub fn has_pending_work(_app: &App) -> bool {
        stubs::has_pending_work()
    }

    pub fn panel_version(_app: &App) -> u64 {
        stubs::panel_version()
    }

    pub fn on_rest(_app: &mut App) {
        stubs::on_rest();
    }

    pub fn on_ime(_app: &mut App, _ime: &rune::Ime) -> bool {
        stubs::on_ime()
    }

    pub const fn asking_message(_app: &App) -> bool {
        false
    }

    pub const fn context_stamp(_app: &App) -> u64 {
        0
    }

    pub const fn message_docked(_app: &App) -> bool {
        false
    }

    pub fn focus_message_dock(_app: &mut App, _tx: &mut rune::Tx) {}

    pub const fn message_dock(_app: &App, _p: &Pal) -> Option<Vec<El>> {
        None
    }

    pub fn composer_chips(_app: &App, _p: &Pal, below: Option<El>) -> Option<El> {
        below
    }

    pub fn take_for_prompt(
        _app: &mut App,
        _text: &mut String,
        _comments: &mut Vec<PromptComment>,
    ) -> TakenAppContexts {
        TakenAppContexts
    }

    pub fn restore_for_prompt(_app: &mut App, _taken: TakenAppContexts) {}
}

#[cfg(target_arch = "wasm32")]
pub use web::{
    MCP_APPS, McpAppsFeature, asking_message, context_stamp,
    composer_chips, focus_message_dock, message_dock, message_docked, has_pending_work, on_ime, on_rest, panel_version, restore_for_prompt,
    take_for_prompt,
};
