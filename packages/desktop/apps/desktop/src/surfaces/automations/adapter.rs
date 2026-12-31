//! Desktop host adapter implementing [`AutomationsHost`] and [`Feature<App>`] for Automations.

#![deny(unsafe_code)]

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::{El, TextEdit, Tx, Waker};

use crate::slash::{CommandRead, SlashHost};
use crate::{App, Route};

use opencode_feature_automations::edit;
use opencode_feature_automations::host::{AutomationsHost, ListedServer, PollInputs, SharedCommand};
use opencode_feature_automations::{DELETE_OVERLAY_ID, State};

use super::split::{self, AUTOMATIONS_SPLIT};

#[cfg(target_arch = "wasm32")]
#[path = "panels_split.rs"]
mod panels_split;

pub(crate) static AUTOMATIONS: Slot<State> = Slot::new();

impl AutomationsHost for App {
    crate::kernel::impl_app_slot_methods!(
        AUTOMATIONS => get: automations, untracked: automations_untracked, mut: automations_mut, touch: touch_automations -> State
    );
    crate::kernel::delegate_app_host_methods!(projects, session, switch_server);
    crate::kernel::forward_app_methods! {
        fn close_settings(&mut self);
        fn current_tab(&self) -> Option<String>;
        fn select_tab(&mut self, uid: &str, tx: &mut Tx);
        fn go_home(&mut self, tx: &mut Tx);
        fn session_untracked(&self, id: &str) -> Option<&SessionInfo>;
        fn tilde(&self, server: &ServerKey, directory: &str) -> String;
        fn copied(&self, key: &str) -> bool;
        fn mark_copied(&mut self, key: String, tx: &mut Tx);
    }

    fn try_automations_untracked(&self) -> Option<&State> {
        self.kernel.slots.try_untracked(&AUTOMATIONS)
    }

    fn automations_cell_id(&self) -> u64 {
        self.kernel.slots.cell_id(&AUTOMATIONS)
    }

    fn is_automations_route(&self) -> bool {
        *self.route == Route::Automations
    }

    fn is_automations_open(&self) -> bool {
        *self.route == Route::Automations && !self.settings_open()
    }

    fn enter_automations_route(&mut self) {
        crate::start_location::cancel_pending_new_session(self);
        *self.route = Route::Automations;
    }

    fn take_home_return_tab(&mut self) -> Option<String> {
        self.gestures.home_return_tab.take()
    }

    fn set_home_return_tab(&mut self, uid: Option<String>) {
        *self.gestures.home_return_tab = uid;
    }

    fn is_tab_visible(&self, uid: &str) -> bool {
        self.tabs
            .iter()
            .any(|tab| tab.uid() == uid && self.tab_visible(tab))
    }

    fn open_session(&mut self, session_id: &str, tx: &mut Tx) {
        self.open(session_id, tx);
    }

    fn start_draft_in(&mut self, directory: &str, tx: &mut Tx) {
        self.new_session_in(directory, tx);
        crate::new_worktree::forget_new_worktree(self);
    }

    fn composer_mut(&mut self) -> &mut TextEdit {
        &mut self.composer
    }

    fn active_server(&self) -> &ServerKey {
        crate::servers::runtime::active(self)
    }

    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool {
        crate::servers::runtime::same_peer_key(a, b)
    }

    fn listed_servers(&self) -> Vec<ListedServer> {
        crate::servers::runtime::listed()
            .into_iter()
            .map(|l| ListedServer {
                key: l.key,
                server: l.server,
                signed_out: l.signed_out,
            })
            .collect()
    }

    fn server_label(&self, server: &ServerKey) -> String {
        opencode_kit::servers::redact_url_userinfo(&crate::servers::runtime::label(server)).into_owned()
    }

    fn poll_waker(&self) -> Option<Waker> {
        self.launch
            .inbox_wake
            .clone()
            .or_else(|| (*self.waker).clone())
    }

    fn projects_stamp(&self) -> (u64, u64) {
        (
            rune::Tracked::id(&self.projects),
            rune::Tracked::version(&self.projects),
        )
    }

    fn sessions_untracked(&self) -> &[SessionInfo] {
        rune::Tracked::untracked(&self.sessions)
    }

    fn sessions_structural_version(&self) -> (u64, u64) {
        crate::session_cost::sessions_structural_version(self)
    }

    fn tabs_stamp(&self) -> (u64, u64) {
        let _ = &*self.tabs;
        (
            rune::Tracked::id(&self.tabs),
            rune::Tracked::version(&self.tabs),
        )
    }

    fn session_tab_title(&self, server: &ServerKey, id: &str) -> Option<&str> {
        self.tabs
            .iter()
            .find(|t| {
                !t.is_draft() && t.server == *server && t.id == id && !t.title.trim().is_empty()
            })
            .map(|t| t.title.as_str())
    }

    fn session_tab_titles(&self) -> Vec<(&str, &str, &str)> {
        self.tabs
            .iter()
            .filter(|t| !t.is_draft() && !t.title.trim().is_empty())
            .map(|t| (t.server.as_str(), t.id.as_str(), t.title.as_str()))
            .collect()
    }

    fn first_tab_dir(&self, server: &ServerKey) -> Option<&str> {
        self.tabs
            .iter()
            .find(|t| t.server == *server && !t.directory.is_empty())
            .map(|t| t.directory.as_str())
    }

    fn return_tab_dir(&self, server: &ServerKey) -> Option<String> {
        let uid = self.gestures.home_return_tab.as_deref()?;
        let tab = self
            .tab(uid)
            .filter(|t| crate::servers::runtime::same_peer_key(&t.server, server))?;
        let dir = if !tab.is_draft()
            && crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(self))
        {
            App::session(self, &tab.id)
                .map(|i| i.directory.as_str())
                .filter(|d| !d.is_empty())
                .unwrap_or(tab.directory.as_str())
        } else {
            tab.directory.as_str()
        };
        (!dir.is_empty()).then(|| dir.to_owned())
    }

    fn last_used_project_dir(&self) -> Option<&str> {
        self.last_used_project().map(|p| p.directory.as_str())
    }

    fn server_directory(&self) -> Option<&str> {
        crate::start_location::server_directory(self)
    }

    fn default_dir(&self) -> &str {
        &self.default_dir
    }

    fn poll_inputs(&self, open: bool) -> PollInputs {
        PollInputs {
            runtime: crate::servers::runtime::version(),
            sidecar: crate::servers::runtime::sidecar_stamp(),
            route: rune::Tracked::version(&self.route),
            settings_screen: self.kernel.slots.version(&crate::settings::SETTINGS_SCREEN),
            tabs: rune::Tracked::version(&self.tabs),
            home_return: rune::Tracked::version(&self.gestures.home_return_tab),
            projects: (
                rune::Tracked::id(&self.projects),
                rune::Tracked::version(&self.projects),
            ),
            sessions: if open {
                crate::session_cost::sessions_structural_version(self)
            } else {
                crate::session_cost::sessions_lineage_version(self)
            },
            checkout: self.checkout.version(),
            default_dir: rune::Tracked::version(&self.default_dir),
            commands: self.kernel.slots.version(&crate::add_menu::ADD_MENU),
            slot: self.kernel.slots.version(&AUTOMATIONS),
        }
    }

    fn active_route_dir(&self, active_server: &ServerKey) -> Option<String> {
        match &*self.route {
            Route::Session { server, id }
                if crate::servers::runtime::same_peer_key(server, active_server) =>
            {
                App::session_untracked(self, id).map(|i| i.directory.clone())
            }
            Route::Draft(id) => rune::Tracked::untracked(&self.tabs)
                .iter()
                .find(|t| {
                    t.is_draft()
                        && t.id == *id
                        && crate::servers::runtime::same_peer_key(&t.server, active_server)
                })
                .map(|t| t.directory.clone()),
            Route::Session { .. } | Route::Home | Route::Automations => None,
        }
    }

    fn slash_prefetch_ready(&self) -> bool {
        SlashHost::slash_prefetch_ready(self)
    }

    fn shared_automation_command(
        &self,
        server: &ServerKey,
        directory: &str,
        prefetch_ready: bool,
    ) -> Option<SharedCommand> {
        match SlashHost::slash(self).command_read(server, directory) {
            CommandRead::Loaded(commands) => {
                Some(if commands.iter().any(|c| c.name == "automation") {
                    SharedCommand::Offered
                } else {
                    SharedCommand::Absent
                })
            }
            CommandRead::Pending if prefetch_ready => Some(SharedCommand::Pending),
            CommandRead::Pending | CommandRead::Failed => None,
        }
    }

    fn collapsed_sidebar_slot(&self) -> El {
        crate::view::sidebar::collapsed_slot(self)
    }

    fn header_window_drag(&self) -> bool {
        crate::view::chrome().sidebar_header()
    }
}

pub struct AutomationsFeature;

impl Feature<App> for AutomationsFeature {
    fn id(&self) -> &'static str {
        "feature.automations"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&AUTOMATIONS_SPLIT);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        builder.register_slot(&AUTOMATIONS);
        builder.add_setup("automations.split_waker", |s, w| {
            rune::split::set_stale_build_waker(w.clone());
            s.kernel
                .slots
                .get_or_default_mut_untracked(&AUTOMATIONS_SPLIT)
                .set_waker(w);
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            split::init_eager(s);
            #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
            {
                panels_split::install_eager();
                crate::surfaces::code_view::install_eager();
            }
        });
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            builder.add_setup("panel_chrome.waker", panels_split::setup_waker);
            builder.add_setup("workspace_diff.waker", crate::surfaces::code_view::setup_waker);
            builder.add_close("workspace_diff.close", crate::surfaces::code_view::on_close);
            builder.add_setup("workspace_file.waker", crate::surfaces::code_view::setup_file_waker);
            builder.add_close("workspace_file.close", crate::surfaces::code_view::on_file_close);
        }
        builder.add_command(
            CommandEntry::<App>::from_key(
                "automations.open",
                opencode_i18n::key!("automations.title"),
                crate::commands::order::AUTOMATIONS,
                super::toggle,
            )
            .section("view"),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(DELETE_OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    split::render_delete_overlay(s, cx)
                })
                .with_dismiss(split::dismiss_delete_overlay),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(edit::OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    split::render_edit_overlay(s, cx)
                })
                .with_dismiss(split::dismiss_edit_overlay),
        );
        builder.schedule(
            crate::tick::stage::REACT_SHELL,
            "automations.poll",
            split::poll_system,
        );
    }
}
