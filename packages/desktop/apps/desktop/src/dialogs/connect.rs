//! Desktop host adapter for `opencode-feature-connect` (`features/connect`).

pub use opencode_feature_connect::*;

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::integration::Integration;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use serde_json::Value;

use crate::App;
use crate::jobs::Apply;
use crate::pickers::PickerHost as _;

pub(crate) static CONNECT: Slot<Connect> = Slot::new();
static CATALOGS: Slot<Catalogs> = Slot::new();

/// Approximate heap bytes cached in this window's Connect `Catalogs` slot (untracked).
#[cfg(feature = "perf-monitor")]
pub(crate) fn catalogs_estimated_bytes(app: &App) -> usize {
    app.kernel.slots.try_untracked(&CATALOGS).map_or(0, Catalogs::estimated_bytes)
}

fn pick_model(s: &mut App, scope: String, key: &str, provider: String, id: String, variant: String) {
    crate::model_prefs::ensure_loaded(s);
    let session = s.session(&scope);
    let draft = session.is_none();
    let mut selection = if crate::pickers::PickerHost::picker_scope(s) == scope {
        s.selection()
    } else if let Some(pick) = s.composer_ext.pickers.selections.get(&scope).cloned() {
        s.with_inherited(pick)
    } else {
        let agent = s.composer_ext.pickers.effective_agent(session.map_or("", |i| i.agent.as_str()), s.settings.show_agent).to_owned();
        let effort = if session.and_then(|i| i.model.as_deref()).is_some_and(|m| !m.id.is_empty()) {
            session_view::pickers::Effort::Chosen
        } else {
            session_view::pickers::Effort::Inherited
        };
        session_view::pickers::Selection { model: opencode_kit::model::ModelRef::default(), agent, effort }
    };
    selection.model = opencode_kit::model::ModelRef { id, provider, variant };
    s.composer_ext.pickers.prefs.picked(key);
    s.composer_ext.pickers.pick(scope.clone(), selection, draft);
    crate::pickers::saved::save(s, &scope);
}

/// Resolves the start directory for a new session on the currently checked-out server before
/// `close_settings()` returns to the window's underlying route (preserving remote-server context).
fn connected_start_dir(s: &App) -> Option<String> {
    let here = crate::projects::home::selected_directory(s)
        .map(crate::start_location::Here::Selected)
        .or_else(|| {
            s.home_selected()
                .or_else(|| s.last_used_project())
                .or_else(|| s.projects.first())
                .map(|p| crate::start_location::Here::Page(p.directory.clone()))
        });
    crate::start_location::resolve(s, here)
        .filter(|d| !d.is_empty())
        .or_else(|| crate::start_location::server_directory(s).filter(|d| !d.is_empty()).map(str::to_owned))
}

fn open_connected_draft(s: &mut App, dir: Option<String>, key: &str, model: opencode_kit::model::ModelRef, tx: &mut Tx) {
    let dir = dir.or_else(|| connected_start_dir(s)).filter(|d| !d.is_empty());
    let server = crate::servers::runtime::active(s).clone();
    s.close_settings();
    if let Some(dir) = dir {
        s.sidebar_inbox.branches.enqueue(&server, [dir.clone()]);
        *s.default_dir = dir;
        s.close_picker(false);
        s.close_project_switcher(false);
        s.project_state.home_menu_open = false;
        s.new_draft_tab(tx);
        if s.fixture_run.stage.is_none() && crate::auto_focus_composer(tx) {
            s.composer.focused = true;
        }
        tx.settle();
        let scope = crate::pickers::PickerHost::picker_scope(s);
        pick_model(s, scope, key, model.provider, model.id, model.variant);
    } else if server.is_sidecar() {
        s.new_session(tx);
        let scope = crate::pickers::PickerHost::picker_scope(s);
        pick_model(s, scope, key, model.provider, model.id, model.variant);
    } else {
        // Remote server has no projects and its default directory has not arrived yet: never open a
        // broken empty-directory draft or clobber a local session's model; ask for the server
        // directory, stay on Home, and remember the picked model for the next draft.
        crate::start_location::ask(s);
        crate::model_prefs::ensure_loaded(s);
        s.composer_ext.pickers.prefs.picked(key);
        if s.kernel.slots.get(&crate::projects::HOME_STATE).last_project.as_ref().is_some_and(|(k, _)| *k != server) {
            s.kernel.slots.get_mut(&crate::projects::HOME_STATE).last_project = None;
        }
        crate::projects::home::focus(s, &server);
        s.go_home(tx);
    }
}

impl ConnectHost for App {
    crate::kernel::impl_app_slot_methods! {
        CONNECT => get: connect, mut: connect_mut -> Connect;
        CATALOGS => get: catalogs, mut: catalogs_mut -> Catalogs;
    }
    crate::kernel::impl_app_field_methods!(jobs.server.picker_reads => get: picker_reads, mut: picker_reads_mut -> crate::connect::PickerReads);
    crate::kernel::delegate_app_host_methods!(window_id, can_write, models);

    fn models_for(&self, server: &ServerKey) -> &[opencode_kit::model::Model] {
        if crate::servers::runtime::same_peer_key(crate::servers::runtime::active(self), server) {
            return &self.composer_ext.pickers.catalog.models;
        }
        self.checkout.parked_models(server).unwrap_or(&[])
    }

    fn console_desktop_return(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::launch::product().scheme().eq_ignore_ascii_case("opencode")
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    fn server_key(&self) -> ServerKey { crate::servers::runtime::active(self).clone() }
    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool { crate::servers::runtime::same_peer_key(a, b) }

    fn active_directory(&self) -> String {
        match &*self.route {
            crate::Route::Session { id, .. } => self.session(id).map(|s| s.directory.clone()).unwrap_or_default(),
            _ => self.draft_dir().to_owned(),
        }
    }

    fn agent_directory_ref(&self) -> Option<std::borrow::Cow<'_, str>> {
        use std::borrow::Cow;
        use crate::servers::runtime::same_peer_key;
        if self.settings_open() { return None; }
        let active = crate::servers::runtime::active(self);
        match &*self.route {
            crate::Route::Session { id, server } if same_peer_key(server, active) => self
                .session(id)
                .map(|s| s.directory.as_str())
                .filter(|d| !d.is_empty())
                .or_else(|| {
                    self.tabs.iter().find(|t| !t.is_draft() && t.id == *id && same_peer_key(&t.server, server))
                        .map(|t| t.directory.as_str()).filter(|d| !d.is_empty())
                })
                .map(Cow::Borrowed),
            crate::Route::Draft(id) => match self.tabs.iter().find(|t| t.id == *id) {
                Some(t) if same_peer_key(&t.server, active) && !t.directory.is_empty() => Some(Cow::Borrowed(t.directory.as_str())),
                Some(_) => None,
                None if active.is_sidecar() => {
                    let d = self.draft_dir();
                    (!d.is_empty()).then_some(Cow::Borrowed(d))
                }
                None => None,
            },
            _ => None,
        }
    }

    fn agent_directory(&self) -> Option<String> {
        self.agent_directory_ref().map(std::borrow::Cow::into_owned)
    }

    fn server_connected(&self) -> bool { matches!(*self.source, crate::Source::Live { requests: Some(_), .. }) }
    fn picker_scope(&self) -> String { crate::pickers::PickerHost::picker_scope(self) }

    fn auth_host(&self) -> AuthHost {
        use opencode_kit::servers::loopback_origin;
        use opencode_servers::ServerConn;
        let key = crate::servers::runtime::active(self);
        let Some(entry) = crate::servers::registry::list(self).into_iter().find(|e| &e.key() == key) else {
            return AuthHost::Remote(crate::servers::runtime::label(key));
        };
        match &entry.conn {
            conn if conn.is_local_builtin() => AuthHost::Local,
            ServerConn::Http { http, .. } if loopback_origin(&http.url).is_some() => AuthHost::Local,
            conn => AuthHost::Remote(crate::servers::registry::label(conn)),
        }
    }

    fn chatgpt_welcome_seen(&self) -> bool { self.settings.chatgpt_welcome_seen }
    fn mark_chatgpt_welcome_seen(&mut self) { self.change_settings(|x| x.chatgpt_welcome_seen = true); }

    fn chatgpt_usage_limit_seen_at(&self) -> Option<i64> {
        crate::storage::json("opencode.global.dat", "chatgpt-usage-limit").and_then(|v| v["lastSeenAt"].as_i64())
    }

    fn mark_chatgpt_usage_limit_seen(&mut self, at_ms: i64) {
        if self.persists() {
            crate::storage::set_json("opencode.global.dat", "chatgpt-usage-limit", &serde_json::json!({ "lastSeenAt": at_ms }));
        }
    }

    fn current_model_key(&self) -> Option<String> {
        let m = self.selection().model;
        (!m.id.is_empty()).then(|| format!("{}:{}", m.provider, m.id))
    }

    fn select_free_model(&mut self, provider: &str, id: &str, _tx: &mut Tx) {
        let scope = crate::pickers::PickerHost::picker_scope(self);
        pick_model(self, scope, &format!("{provider}:{id}"), provider.to_owned(), id.to_owned(), String::new());
    }

    fn load_providers(&mut self, list: &Value) { self.composer_ext.pickers.load_providers(list); }
    fn load_config(&mut self, list: &Value) {
        self.composer_ext.pickers.load_config(list);
        crate::plugin_host::services::app_meta::update_from_config(list);
    }
    fn load_models(&mut self, list: &Value) { self.composer_ext.pickers.load_models(list); }
    fn load_agents(&mut self, list: &Value) { self.composer_ext.pickers.load_agents(list); }

    fn try_apply_cached_picker_list(&mut self, list: PickerList, content_id: u64) -> bool {
        match list {
            PickerList::Providers => self.composer_ext.pickers.try_apply_cached_providers(content_id),
            PickerList::Config => {
                crate::plugin_host::services::app_meta::has_config_content_id(content_id)
                    && self.composer_ext.pickers.try_apply_cached_config(content_id)
            }
            PickerList::Models => self.composer_ext.pickers.try_apply_cached_models(content_id),
            PickerList::Agents => self.composer_ext.pickers.try_apply_cached_agents(content_id),
            PickerList::Integrations => false,
        }
    }

    fn apply_picker_list(&mut self, list: PickerList, content_id: u64, value: &Value) {
        match list {
            PickerList::Providers => self.composer_ext.pickers.apply_cached_providers(content_id, value),
            PickerList::Config => {
                self.composer_ext.pickers.apply_cached_config(content_id, value);
                crate::plugin_host::services::app_meta::update_from_config_cached(content_id, value);
            }
            PickerList::Models => self.composer_ext.pickers.apply_cached_models(content_id, value),
            PickerList::Agents => self.composer_ext.pickers.apply_cached_agents(content_id, value),
            PickerList::Integrations => {}
        }
    }

    fn apply_picker_list_str(&mut self, list: PickerList, content_id: u64, raw: &str) {
        match list {
            PickerList::Providers => self.composer_ext.pickers.apply_cached_providers_str(content_id, raw),
            PickerList::Config => {
                self.composer_ext.pickers.apply_cached_config_str(content_id, raw);
                crate::plugin_host::services::app_meta::update_from_config_str(content_id, raw);
            }
            PickerList::Models => self.composer_ext.pickers.apply_cached_models_str(content_id, raw),
            PickerList::Agents => self.composer_ext.pickers.apply_cached_agents_str(content_id, raw),
            PickerList::Integrations => {}
        }
    }

    fn has_config_content_id(&self, content_id: u64) -> bool {
        crate::plugin_host::services::app_meta::has_config_content_id(content_id)
    }

    fn sync_config_options_str(&mut self, content_id: u64, raw: &str) {
        crate::plugin_host::services::app_meta::update_from_config_str(content_id, raw);
    }

    fn finish_picker_batch(&mut self) { self.composer_ext.pickers.sync_model_groups(); }
    fn reveal_models(&mut self, keys: &[String]) {
        crate::model_prefs::ensure_loaded(self);
        self.composer_ext.pickers.prefs.set_visibility(keys.iter().map(String::as_str), true);
    }

    fn apply_connected_model(&mut self, key: &str, variant: Option<&str>, scope: Option<&str>, tx: &mut Tx) {
        let server = crate::servers::runtime::active(self).clone();
        self.apply_connected_model_on(&server, key, variant, scope, tx);
    }

    fn apply_connected_model_on(&mut self, server: &ServerKey, key: &str, variant: Option<&str>, scope: Option<&str>, tx: &mut Tx) {
        let Some(target) = self.checkout.resolve_server(server) else { return };
        let Some(model) = self.models_for(&target).iter().find(|m| m.key.as_ref() == key).map(|m| opencode_kit::model::ModelRef {
            id: m.id().to_owned(),
            provider: m.provider().to_owned(),
            variant: variant.unwrap_or_default().to_owned(),
        }) else {
            return;
        };
        if let Some(scope) = scope {
            crate::servers::runtime::with_server(self, &target, |s| {
                pick_model(s, scope.to_owned(), key, model.provider, model.id, model.variant);
            });
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.window.is_settings() {
            let dir = crate::servers::runtime::with_server_no_snap(self, &target, |s| connected_start_dir(s)).flatten();
            let key = key.to_owned();
            if let Some((_, handle, app)) = crate::windows::focused_main() {
                handle.focus();
                app.update(move |win, tx| {
                    crate::servers::runtime::switch(win, &target);
                    open_connected_draft(win, dir, &key, model, tx);
                });
            }
            return;
        }
        crate::servers::runtime::switch(self, &target);
        let dir = connected_start_dir(self);
        open_connected_draft(self, dir, key, model, tx);
    }

    fn before_dialog_open(&mut self) {
        self.close_picker(false);
        self.composer_ext.pickers.close_manage();
        self.composer.focused = false;
    }

    fn auto_focus_composer(&mut self, tx: &mut Tx) {
        if crate::auto_focus_composer(tx) { self.composer.focused = self.has_composer() && !self.settings_open(); }
    }

    fn open_external(&mut self, url: &str, tx: &mut Tx) -> bool { crate::open_in::open_external(tx, url) }

    fn spawn_job(&mut self, job: ConnectJob) {
        let server = crate::servers::runtime::active(self).clone();
        self.spawn_job_on(&server, job);
    }

    fn spawn_job_on(&mut self, server: &ServerKey, job: ConnectJob) {
        let Some(target) = self.checkout.resolve_server(server) else { return };
        match job {
            ConnectJob::Server { delay, request } => {
                let key = target.clone();
                crate::servers::runtime::with_server_no_snap(self, &key, |s| {
                    s.job_after(delay, move |srv| {
                        let reply = execute_request(srv, request);
                        Box::new(move |s: &mut App, tx: &mut Tx| apply_reply_on(s, &target, reply, tx)) as Apply
                    });
                });
            }
            ConnectJob::Timer { delay, reply } => {
                let key = target.clone();
                crate::servers::runtime::with_server_no_snap(self, &key, |s| {
                    s.job_after(delay, move |_| {
                        Box::new(move |s: &mut App, tx: &mut Tx| apply_reply_on(s, &target, reply, tx)) as Apply
                    });
                });
            }
            ConnectJob::Defer { reply } => {
                let Some(token) = crate::servers::runtime::with_server_no_snap(self, &target, |s| s.server_jobs_token()) else {
                    return;
                };
                self.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                    if token.strong_count() == 0 {
                        return;
                    }
                    crate::servers::runtime::with_server(s, &target, |s| apply_reply_on(s, &target, reply, tx));
                }) as Apply);
            }
        }
    }
}

impl App {
    /// Opens the dialog on its list, or on `provider`'s sign-in. From Settings it signs in at the
    /// server's default location; from the composer, in the composer's folder.
    pub fn open_connect(&mut self, provider: Option<&str>, from_settings: bool, tx: &mut Tx) { open(self, provider, from_settings, tx); }
    /// Opens `provider` at its accounts step when it has accounts (`DialogConnectProvider` `accounts: true`, `opencode#66848`).
    pub fn open_connect_accounts(&mut self, provider: &str, from_settings: bool, tx: &mut Tx) { open_accounts(self, provider, from_settings, tx); }
    /// Switches a provider's active credential from outside the Connect dialog (`opencode#66848`).
    pub fn activate_provider_account(&mut self, provider_name: &str, account_id: &str, account_label: &str) { activate_account(self, provider_name, account_id, account_label); }
    /// The integrations at `dir` (the server's default when none), once read.
    pub(crate) fn integrations(&self, dir: Option<&str>) -> Option<&[std::sync::Arc<Integration>]> { integrations(self, dir) }
    /// The providers the server runs at `dir`, once read.
    pub(crate) fn provider_infos(&self, dir: Option<&str>) -> Option<&[ProviderInfo]> { provider_infos(self, dir) }

    /// Cell identity and version of the provider/integration catalog slot (registers a tracked read).
    pub(crate) fn catalogs_stamp(&self) -> (u64, u64) {
        let _ = self.kernel.slots.get(&CATALOGS);
        (self.kernel.slots.cell_id(&CATALOGS), self.kernel.slots.version(&CATALOGS))
    }

    /// Puts a scene's integrations and providers in the server's default slot, as a sync would.
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(crate) fn seed_catalogs(&mut self, integrations: Vec<Integration>, providers: Vec<ProviderInfo>) { seed_catalogs(self, integrations, providers); }
    /// Reads `dir`'s integrations, providers, and model list again.
    pub(crate) fn sync_catalogs(&mut self, dir: Option<String>) { sync_catalogs(self, dir); }

    /// Drops server-scoped caches (catalogs, slash commands, mentions, MCP, terminal shell, flags,
    /// limit panels, missing-location checks, and start directory) when `key`'s connection is
    /// replaced in `servers::runtime::refit`. Preserves viewed state, unsent composer secrets,
    /// turn diffs, and context windows while resetting interrupted secret saves and in-flight
    /// turn-diff loads so the server's tabs and open reading stay intact without stalling.
    pub(crate) fn forget_server_caches(&mut self, key: &ServerKey, old_base: &str) {
        self.forget_server_state(key, old_base, false, &mut Tx::default());
    }

    /// Unified server cache teardown shared by connection replacement (`refit`) and permanent
    /// removal (`remove_server_tabs`). Open MCP sheets resync only when `!permanent`; viewed state
    /// (`VIEWING` and `REPORTS`), composer secrets, turn diffs, and context windows are cleared
    /// only when `permanent` so `refit` (`peer::keep_reading`) keeps unsent secret chips, retry
    /// state, and still-open session views intact. When `!permanent`, interrupted composer secret
    /// saves (`busy`) and `TurnDiffs` `Loading` entries are still reset because `refit` drops the
    /// old server's job queue.
    pub(crate) fn forget_server_state(&mut self, key: &ServerKey, old_base: &str, permanent: bool, tx: &mut Tx) {
        if let Some(catalogs) = self.kernel.slots.try_get_mut(&CATALOGS) {
            catalogs.invalidate(key, None);
        }
        if self
            .kernel
            .slots
            .try_untracked(&CONNECT)
            .and_then(Connect::dialog)
            .is_some_and(|o| crate::servers::runtime::same_peer_key(&o.server, key))
        {
            close_detached(self, tx);
        }
        if self
            .kernel
            .slots
            .try_untracked(&crate::add_menu::ADD_MENU)
            .is_some_and(|m| m.slash.has_server(key))
        {
            self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.forget_server(key);
        }
        crate::mentions::forget_server(self, key);
        let (dropped_mcp, resync_mcp) = self.kernel.slots.try_get_mut(&crate::mcp::MCP).map_or_else(
            || (Vec::new(), None),
            |mcp| {
                let dropped = mcp.forget_server(key);
                let resync = (!permanent)
                    .then(|| mcp.open.as_ref().filter(|o| o.server == *key).map(|o| o.dir.clone()))
                    .flatten();
                (dropped, resync)
            },
        );
        if !dropped_mcp.is_empty() || resync_mcp.is_some() {
            let target = key.clone();
            self.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                crate::servers::runtime::with_server(s, &target, |s| {
                    for (dir, attempt) in dropped_mcp {
                        s.start_mcp_settled(&dir, attempt, false, tx);
                    }
                    if let Some(dir) = resync_mcp
                        && s.kernel.slots.get(&crate::mcp::MCP).open.as_ref().is_some_and(|o| o.server == target && o.dir == dir)
                        && !matches!(s.launch.phase(target.as_str()), Some(crate::launch::Phase::Unlisted))
                        && crate::servers::runtime::listed().iter().any(|l| l.key == target && !l.signed_out)
                    {
                        crate::mcp::sync_on(s, &target, &dir);
                    }
                });
            }) as Apply);
        }
        crate::mcp::close_for_server(self, key, permanent, tx);
        crate::session::media::forget_server(self, key, permanent);
        crate::automations::source::forget_server(self, key, permanent);
        self.forget_server_queues(key);
        self.forget_server_jobs(key);
        self.forget_server_permission_sent(key);
        crate::notifications::forget_server(self, key);
        crate::free_limit::forget_server(self, key);
        crate::go_limit::forget_server(self, key);
        crate::location_missing::forget_server(self, key);
        crate::start_location::forget_server(self, key);
        crate::line_comments::forget_server(self, key, permanent, tx);
        if permanent {
            crate::session_viewed::forget_server(self, key);
            crate::session::composer::secrets::forget_server(self, key);
            if rune::Tracked::untracked(&self.turn_diffs).has_server(key) {
                self.turn_diffs.forget_server(key);
            }
            if rune::Tracked::untracked(&self.context_windows).has_server(key) {
                self.context_windows.forget_server(key);
            }
        } else {
            crate::session::composer::secrets::cancel_pending_saves(self, key);
            if rune::Tracked::untracked(&self.turn_diffs).has_loading(key) {
                self.turn_diffs.cancel_loading(key);
            }
        }
        if !old_base.is_empty() {
            crate::terminal::invalidate_terminal_shell(self, Some(old_base));
            if self
                .kernel
                .slots
                .try_untracked(&crate::files::FILES)
                .is_some_and(|f| f.has_pending_searches_for(old_base))
            {
                self.kernel.slots.get_mut(&crate::files::FILES).forget_server_searches(old_base);
            }
        }
        if self.kernel.slots.try_untracked(&crate::session::meta::flags::FLAGS).is_some() {
            crate::session::meta::flags::connection_replaced(self, key);
        }
        #[cfg(not(target_arch = "wasm32"))]
        crate::surfaces::browser::rpc::on_server_replaced(self, key, old_base);
    }
}

/// Handles `session.step.failed` ChatGPT usage-limit errors (`usage-exceeded-dialogs.tsx:145-154`,
/// `#64926`): opens the personal dialog for `provider.chatgpt-limit` (including older servers) and
/// the Business workspace-admin variant for `provider.chatgpt-workspace-limit`.
pub(crate) fn on_step_failed(s: &mut App, data: &Value) -> bool {
    if s.settings_open() || !s.kernel.overlays.is_empty() { return false; }
    let workspace = match data["error"]["type"].as_str() {
        Some("provider.chatgpt-limit") => false,
        Some("provider.chatgpt-workspace-limit") => true,
        _ => return false,
    };
    usage_limit::open(s, workspace, &mut Tx::default())
}

/// Kernel feature registration for the Connect provider and ChatGPT plan welcome dialogs.
pub struct ConnectFeature;

impl Feature<App> for ConnectFeature {
    fn id(&self) -> &'static str { "feature.connect" }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        macro_rules! dialog_overlay {
            ($id:expr, $above:expr, $layer:path, $dismiss:path) => {
                OverlayRegistration::<App>::new($id)
                    .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                        let p = &crate::palette::pal(s.dark(cx));
                        $layer(s, p, cx)
                    })
                    .above($above)
                    .with_dismiss(|s, tx| $dismiss(s, tx))
            };
        }
        builder.register_slot(&CONNECT).register_slot(&CATALOGS);
        builder.add_command(
            CommandEntry::<App>::from_key(
                "provider.connect",
                opencode_i18n::key!("command.provider.connect"),
                crate::commands::order::PROVIDER_CONNECT,
                |s, tx| s.open_connect(None, false, tx),
            )
            .describe(opencode_i18n::key!("command.provider.connect.description"))
            .slash("connect")
            .when(App::has_composer),
        );
        builder.register_overlay(
            dialog_overlay!(OVERLAY_ID, crate::message_nav::JUMP_OVERLAY_ID, view::layer, close)
                .with_key(|s, ev, tx| key(s, ev, tx)),
        );
        builder.register_overlay(dialog_overlay!(WELCOME_OVERLAY_ID, OVERLAY_ID, welcome::layer, welcome::close));
        builder.register_overlay(dialog_overlay!(USAGE_LIMIT_OVERLAY_ID, WELCOME_OVERLAY_ID, usage_limit::layer, usage_limit::close));
        builder.register_overlay(dialog_overlay!(UNPAID_OVERLAY_ID, USAGE_LIMIT_OVERLAY_ID, unpaid::layer, unpaid::close));
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod scenes {
    //! The connect dialog's steps that only a write reaches, as scenes (`--scene connect-models`):
    //! a run that can't write still shows them. Each sets the step as the simulated server leaves
    //! it: Simulated connected with its models, GitHub Copilot's device sign-in refused by the
    //! simulated network, and Poe's browser sign-in waiting. The `-long` ones fill a step past the
    //! dialog's height: 25 models, and an error many lines long.

    use std::rc::Rc;

    use opencode_kit::integration::{Authorization, Method, MethodKind};

    use super::dialog::{ReturnTo, Step};
    use super::machine::{Catalog, Paste, Retry, Sel, Signin, State};
    use crate::App;

    fn oauth(id: &str, label: &str) -> Method { Method { kind: MethodKind::Oauth, id: Some(id.into()), label: Some(label.into()), form: vec![] } }
    fn api_key_method() -> Method { Method { id: Some("api".into()), kind: MethodKind::Key, label: Some("API key".into()), form: vec![] } }
    fn sel(method: Method) -> Sel { Sel { attempt: 2, catalog: Rc::new(Catalog { integration: None, methods: vec![method] }), method: 0, answer: None } }
    fn connect(state: State) -> Step { Step::Connect { back: ReturnTo::Picker, copied: None, connect: state } }

    fn console_catalog() -> (Method, Method, Rc<Catalog>) {
        let (device, key) = (oauth("device", "Sign in with OpenCode"), api_key_method());
        let catalog = Rc::new(Catalog { integration: None, methods: vec![device.clone(), key.clone()] });
        (device, key, catalog)
    }

    fn browser_auth(attempt: &str, url: &str, instructions: &str, paste: bool, notice: Option<&str>) -> Authorization {
        Authorization {
            attempt: attempt.into(),
            url: url.into(),
            instructions: instructions.into(),
            code: false,
            paste,
            notice: notice.map(str::to_owned),
            created: 0,
            expires: 0,
        }
    }

    fn scene_model(provider: &str, group: &str, id: &str, name: &str, free: bool, latest: bool) -> crate::pickers::Model {
        crate::pickers::Model::new(provider, id, group, name)
            .with_free(free)
            .with_latest(latest)
            .with_tools(true)
    }

    fn preview_usage_limit(s: &mut App, workspace: bool, status: super::CopyStatus) {
        crate::scenes::open_scene(s);
        super::usage_limit::preview(s, workspace, status);
    }

    /// 25 models from Drive, the first of them picked.
    fn long_models(s: &mut App) {
        s.composer_ext.pickers.catalog.mutate_models(|models| {
            models.retain(|m| m.provider() != "drive");
            models.extend((1..=25).map(|i| scene_model("drive", "Drive", &format!("model-{i}"), &format!("Drive Model {i}"), false, false)));
        });
        super::preview_step(s, "drive", Step::Models);
    }

    /// Single-provider models scene: keeps live Drive models when present, or seeds sample ones for fixture runs.
    fn single_models(s: &mut App) {
        if !s.composer_ext.pickers.catalog.models.iter().any(|m| m.provider() == "drive") {
            s.composer_ext.pickers.catalog.mutate_models(|models| {
                models.extend([
                    scene_model("drive", "Drive", "simulated", "Drive Simulated", false, false),
                    scene_model("drive", "Drive", "fast", "Drive Fast", false, false),
                ]);
            });
        }
        super::preview_step(s, "drive", Step::Models);
    }

    /// Multi-provider Console workspace models (tests sticky provider headers + prefix strip).
    fn multi_models(s: &mut App) {
        use opencode_feature_connect::{ProviderInfo, seed_catalogs};
        use opencode_kit::integration::Integration;
        seed_catalogs(
            s,
            vec![Integration { id: "opencode".into(), name: "OpenCode".into(), ..Default::default() }],
            vec![
                ProviderInfo { id: "ws-openai".into(), name: "Acme / OpenAI".into(), integration: Some("opencode".into()) },
                ProviderInfo { id: "ws-anthropic".into(), name: "Acme / Anthropic".into(), integration: Some("opencode".into()) },
            ],
        );
        s.composer_ext.pickers.catalog.mutate_models(|models| {
            models.extend([
                scene_model("ws-openai", "Acme / OpenAI", "gpt-5", "GPT-5", false, false),
                scene_model("ws-anthropic", "Acme / Anthropic", "claude-sonnet", "Claude Sonnet", false, false),
            ]);
        });
        super::preview_step(s, "opencode", Step::Models);
    }

    /// Anthropic and Claude Agent, both still to connect: the list shows one row for the two.
    fn anthropic_and_claude(s: &mut App) {
        use opencode_feature_connect::seed_catalogs;
        use opencode_kit::integration::Integration;
        let claude = Method { kind: MethodKind::External, id: Some("claude-login".into()), label: Some("Claude Agent".into()), form: vec![] };
        let integration = |id: &str, name: &str, method| Integration { id: id.into(), name: name.into(), methods: vec![method], ..Default::default() };
        seed_catalogs(s, vec![integration("anthropic", "Anthropic", api_key_method()), integration("claude-agent", "Claude Agent", claude)], vec![]);
    }

    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
        ("connect-list-grouped", |s| {
            anthropic_and_claude(s);
            super::open(s, None, false, &mut rune::Tx::default());
        }),
        ("connect-group", |s| {
            anthropic_and_claude(s);
            super::open(s, Some("anthropic"), false, &mut rune::Tx::default());
        }),
        ("connect-models", single_models),
        ("connect-models-multi", multi_models),
        ("connect-models-long", long_models),
        ("connect-failed-long", |s| {
            let error = (1..=30).map(|i| format!("at frame {i}: ECONNREFUSED 127.0.0.1:{}", 4000 + i)).collect::<Vec<_>>().join("\n");
            super::preview_step(s, "github-copilot", connect(State::Failed(sel(oauth("device", "Login with GitHub Copilot")), error, Retry::Start)));
        }),
        ("connect-failed", |s| {
            let error = "ECONNREFUSED: Unable to connect. Is the computer able to access the url?".to_owned();
            super::preview_step(s, "github-copilot", connect(State::Failed(sel(oauth("device", "Login with GitHub Copilot")), error, Retry::Start)));
        }),
        ("connect-console-start", |s| {
            let (_, _, catalog) = console_catalog();
            super::preview_step(s, "opencode", connect(State::Choosing { attempt: 1, catalog }));
        }),
        ("connect-console-key", |s| {
            let (_, key, catalog) = console_catalog();
            let sel = Sel { attempt: 1, catalog, method: 1, answer: None };
            super::preview_step(s, "opencode", connect(State::Entering(sel, Signin::Key(key), None)));
        }),
        ("connect-console-signin", |s| {
            let (method, _, catalog) = console_catalog();
            let sel = Sel { attempt: 1, catalog, method: 0, answer: None };
            let auth = browser_auth("con_console", "https://opencode.ai/console/device?user_code=ABCD-1234", "Confirm this code in your browser: ABCD-1234", false, None);
            super::preview_step(s, "opencode", connect(State::Waiting(sel, Signin::Browser { method, auth, failed: false, paste: Paste::Unsupported })));
        }),
        // An unfunded workspace with no Go and no providers of its own: after the sign-in's
        // re-sync, OpenCode lists only free models (opencode-console#10374).
        ("connect-console-unfunded", |s| {
            use opencode_feature_connect::{CatalogRead, ConnectReply, SyncAfter, apply_reply};
            use opencode_kit::integration::{Connection, Integration};
            let method = oauth("device", "Sign in with OpenCode");
            let signin = Signin::Key(method.clone());
            super::preview_step(s, "opencode", connect(State::Refreshing(sel(method), signin)));
            let credential = Connection { credential: true, id: "cred-personal".into(), label: "Personal".into(), method: "oauth".into(), status: None, identity: None };
            let read = CatalogRead {
                integrations: Some(vec![Integration { id: "opencode".into(), name: "OpenCode".into(), connections: vec![credential], ..Default::default() }]),
                providers: Some(serde_json::json!([{ "id": "opencode", "name": "Personal / OpenCode", "integrationID": "opencode" }])),
                models: Some(serde_json::json!([
                    { "id": "big-pickle", "providerID": "opencode", "name": "Big Pickle", "cost": [{ "input": 0.0 }] },
                    { "id": "minimax-free", "providerID": "opencode", "name": "MiniMax M2.5 Free", "cost": [{ "input": 0.0 }] },
                ])),
                agents: None,
            };
            let after = SyncAfter::RefreshConnection { dir: None, provider: "opencode".into(), session: 1, attempt: 2, tries: Some(20) };
            apply_reply(s, ConnectReply::CatalogsSynced { dir: None, read, after }, &mut rune::Tx::default());
        }),
        ("connect-browser", |s| {
            let method = oauth("poe", "Login with Poe (browser)");
            let auth = browser_auth("con_parity", "https://poe.com/oauth/authorize?response_type=code&scope=apikey%3Acreate", "Complete authorization in your browser. This window will close automatically.", false, None);
            super::preview_step(s, "poe", connect(State::Waiting(sel(method.clone()), Signin::Browser { method, auth, failed: false, paste: Paste::Unsupported })));
        }),
        ("connect-signin-notice", |s| {
            let method = oauth("google", "Sign in with Google (AI Ultra)");
            let auth = browser_auth(
                "con_notice",
                "https://accounts.google.com/o/oauth2/v2/auth",
                "Complete Google sign-in in your browser.",
                true,
                Some("Requests on your Google AI Ultra plan follow Google's Unpaid Services Terms: Google logs prompts, code and responses to improve its models, including through human review. https://ai.google.dev/gemini-api/terms#unpaid-services"),
            );
            super::preview_step(s, "google-ai-plan", connect(State::Waiting(sel(method.clone()), Signin::Browser { method, auth, failed: false, paste: Paste::Editing { open: None, error: None } })));
        }),
        ("connect-signin-notice-links", |s| {
            let method = oauth("browser", "Sign in");
            let auth = browser_auth(
                "con_notice_links",
                "https://acme.example/oauth/authorize",
                "Complete sign-in in your browser.",
                false,
                Some("Acme logs requests for review. https://acme.example/terms Plan limits also apply. https://acme.example/limits Ask your admin to raise them."),
            );
            super::preview_step(s, "acme-terms", connect(State::Waiting(sel(method.clone()), Signin::Browser { method, auth, failed: false, paste: Paste::Unsupported })));
        }),
        ("chatgpt-usage-limit", |s| preview_usage_limit(s, false, super::CopyStatus::Idle)),
        ("chatgpt-workspace-usage-limit", |s| preview_usage_limit(s, true, super::CopyStatus::Idle)),
        ("chatgpt-workspace-usage-limit-copied", |s| preview_usage_limit(s, true, super::CopyStatus::Copied)),
        ("chatgpt-workspace-usage-limit-failed", |s| preview_usage_limit(s, true, super::CopyStatus::Failed)),
        ("unpaid-models", |s| {
            crate::scenes::open_scene(s);
            s.composer_ext.pickers.catalog.set_provider_order(vec!["opencode".into()]);
            s.composer_ext.pickers.catalog.set_models(vec![
                scene_model("opencode", "OpenCode", "big-pickle", "Big Pickle (free)", true, true),
                scene_model("opencode", "OpenCode", "minimax-free", "MiniMax M2.5 Free", true, false),
            ]);
            super::unpaid::preview(s);
        }),
    ]);
}
