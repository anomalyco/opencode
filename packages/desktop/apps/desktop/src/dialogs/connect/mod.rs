//! Desktop host adapter for `opencode-feature-connect` (`features/connect`).

pub use opencode_feature_connect::*;

mod fallback;
mod jobs;
mod pending;
#[cfg(target_arch = "wasm32")]
mod qr;
#[cfg(not(target_arch = "wasm32"))]
mod scenes;
pub(crate) mod split;

#[cfg(target_arch = "wasm32")]
pub(crate) use qr::{QrDecoderState, cancel_qr_scan, decode_qr_rgba, qr_decoder_state, request_qr_decoder};
pub(crate) use split::{CONNECT_SPLIT, has_pending_modal, is_loading_connect_modal, open_unpaid};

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
            opencode_pickers::Effort::Chosen
        } else {
            opencode_pickers::Effort::Inherited
        };
        opencode_pickers::Selection { model: opencode_kit::model::ModelRef::default(), agent, effort }
    };
    selection.model = opencode_kit::model::ModelRef { id, provider, variant };
    s.composer_ext.pickers.prefs.picked(key);
    s.composer_ext.pickers.pick(scope.clone(), selection, draft);
    crate::pickers::saved::save(s, &scope);
}

/// Resolves the start directory for a new session on the currently checked-out server before
/// `close_settings()` returns to the window's underlying route (preserving remote-server context).
fn connected_start_dir(s: &mut App) -> Option<String> {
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
            let dir = crate::servers::runtime::with_server_no_snap(self, &target, connected_start_dir).flatten();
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

    fn on_catalogs_changed(&mut self, server: &ServerKey, tx: &mut Tx) {
        split::on_catalogs_changed(self, server, tx);
    }

    fn before_dialog_open(&mut self) {
        self.close_picker(false);
        self.composer_ext.pickers.close_manage();
        self.composer.focused = false;
    }

    fn auto_focus_composer(&mut self, tx: &mut Tx) {
        if let Some(focus) = self.kernel.overlays.take_dismissed_focus(opencode_feature_connect::UNPAID_OVERLAY_ID)
            && focus != "prompt"
        {
            tx.return_focus(focus, tx.focus_visible());
            return;
        }
        crate::settings::focus_session_heading_or_composer(self, false, tx);
    }

    fn oauth_browser_url(&self, auth_url: &str) -> Option<String> {
        let upsell = self
            .connect()
            .dialog()
            .is_some_and(|o| o.dialog.intent == crate::connect::OpenIntent::GoUpsell);
        if !upsell {
            return None;
        }
        let user_code = crate::free_limit::device_user_code(auth_url)?;
        crate::free_limit::go_upsell_url(&user_code)
    }

    fn open_external(&mut self, url: &str, tx: &mut Tx) -> bool { crate::open_in::open_external(tx, url) }

    fn spawn_job(&mut self, job: ConnectJob) {
        let server = crate::servers::runtime::active(self).clone();
        self.spawn_job_on(&server, job);
    }

    fn spawn_job_on(&mut self, server: &ServerKey, job: ConnectJob) {
        split::spawn_connect_job_on(self, server, job);
    }
}

impl App {
    /// Opens the dialog on its list, or on `provider`'s sign-in. From Settings it signs in at the
    /// server's default location; from the composer, in the composer's folder.
    pub fn open_connect(&mut self, provider: Option<&str>, from_settings: bool, tx: &mut Tx) {
        split::open_connect(self, provider, from_settings, false, tx);
    }
    /// Opens `provider` at its accounts step when it has accounts (`DialogConnectProvider` `accounts: true`, `opencode#66848`).
    pub fn open_connect_accounts(&mut self, provider: &str, from_settings: bool, tx: &mut Tx) {
        split::open_connect(self, Some(provider), from_settings, true, tx);
    }
    /// Opens OpenCode's device sign-in for the Go upsell and sends the browser to the Go page.
    pub fn open_connect_go_upsell(&mut self, tx: &mut Tx) {
        split::open_go_upsell(self, tx);
    }
    /// Switches a provider's active credential from outside the Connect dialog (`opencode#66848`).
    pub fn activate_provider_account(&mut self, provider_name: &str, account_id: &str, account_label: &str) {
        split::activate_account(self, provider_name, account_id, account_label);
    }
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
    /// replaced in `servers::runtime::refit`. Preserves viewed state, turn diffs, and context
    /// windows while resetting in-flight turn-diff loads so the server's tabs and open reading
    /// stay intact without stalling.
    pub(crate) fn forget_server_caches(&mut self, key: &ServerKey, old_base: &str) {
        self.forget_server_state(key, old_base, false, &mut Tx::default());
    }

    /// Unified server cache teardown shared by connection replacement (`refit`) and permanent
    /// removal (`remove_server_tabs`). Open MCP sheets resync only when `!permanent`; viewed state
    /// (`VIEWING` and `REPORTS`), turn diffs, and context windows are cleared only when
    /// `permanent` so `refit` (`peer::keep_reading`) keeps retry state and still-open session
    /// views intact. When `!permanent`, `TurnDiffs` `Loading` entries are still reset because
    /// `refit` drops the old server's job queue.
    pub(crate) fn forget_server_state(&mut self, key: &ServerKey, old_base: &str, permanent: bool, tx: &mut Tx) {
        split::cancel_pending_for_server(self, key, permanent, tx);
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
            split::close_connect_detached(self, tx);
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
        split::close_mcp_for_server(self, key, permanent, tx);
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
        crate::plugin_host::clear_server_resources(self, key, false);
        if permanent {
            #[cfg(not(target_arch = "wasm32"))]
            crate::restore::copies::meta::forget_server_copies(self, key);
            crate::session_viewed::forget_server(self, key);
            if rune::Tracked::untracked(&self.turn_diffs).has_server(key) {
                self.turn_diffs.forget_server(key);
            }
            if rune::Tracked::untracked(&self.context_windows).has_server(key) {
                self.context_windows.forget_server(key);
            }
        } else if rune::Tracked::untracked(&self.turn_diffs).has_loading(key) {
            self.turn_diffs.cancel_loading(key);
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
    split::open_usage_limit_deferred(s, workspace)
}

/// Kernel feature registration for the Connect provider and ChatGPT plan welcome dialogs.
pub struct ConnectFeature;

impl Feature<App> for ConnectFeature {
    fn id(&self) -> &'static str { "feature.connect" }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        use split::SplitOverlay;
        macro_rules! dialog_overlay {
            ($id:expr, $above:expr, $which:expr) => {
                OverlayRegistration::<App>::new($id)
                    .with_is_open(|s| split::is_overlay_open(s, $which))
                    .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                        let p = &crate::palette::pal(s.dark(cx));
                        split::render_overlay(s, p, cx, $which)
                    })
                    .above($above)
                    .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, $which))
            };
        }
        builder.register_slot(&CONNECT).register_slot(&CATALOGS).register_slot(&CONNECT_SPLIT);
        builder.add_setup("connect.split_waker", |s, w| {
            s.kernel.slots.get_or_default_mut_untracked(&CONNECT_SPLIT).set_waker(w);
        });
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        builder.add_setup("connect_accounts.eager", |_, _| {
            accounts_split::install_eager::<App>();
        });
        builder.schedule(crate::tick::stage::INGEST_LOCAL, "connect.split", |s, _, tx| split::poll(s, tx));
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
            dialog_overlay!(OVERLAY_ID, crate::message_nav::JUMP_OVERLAY_ID, SplitOverlay::Connect)
                .with_key(|s, ev, tx| split::key_connect(s, ev, tx)),
        );
        builder.register_overlay(dialog_overlay!(WELCOME_OVERLAY_ID, OVERLAY_ID, SplitOverlay::Welcome));
        builder.register_overlay(dialog_overlay!(USAGE_LIMIT_OVERLAY_ID, WELCOME_OVERLAY_ID, SplitOverlay::UsageLimit));
        builder.register_overlay(dialog_overlay!(UNPAID_OVERLAY_ID, USAGE_LIMIT_OVERLAY_ID, SplitOverlay::Unpaid));
    }
}