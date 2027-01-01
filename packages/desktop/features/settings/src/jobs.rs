//! Off-thread server jobs scheduled by Settings pages (`SettingsJob`, `SettingsRequest`,
//! `SettingsReply`) and applied back on the UI thread via [`apply_reply`].

use opencode_i18n::t;
use opencode_kit::client::{FlagsOutcome, PluginEndpoint, Server};
use opencode_kit::integration::location_query;
use opencode_kit::model::{ConsoleMcp, PluginInfo, Project, SkillInfo, console_mcps, parse_project, plugin_labels};
use opencode_kit::path::{same as same_path, trim as trim_path};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::{WireError, WireKind};
use opencode_search::query::percent_encode;
use rune::Tx;
use serde_json::{Value, json};

use crate::host::SettingsHost;
use crate::pages::devices;
use crate::pages::extensions;
use crate::pages::plugin_update;
use crate::pages::project::Field as ProjectField;
use crate::pages::project_extensions::{Lsp, SkillPairs, configured_lsps_entries};
use crate::pages::roles::{Snapshot as AgentModelsSnapshot, parse_global_agent_models_bytes};
use crate::pages::servers::compaction::Buffer;
use crate::pages::servers::{self, parse_global_preferences_bytes, parse_shells_bytes};
use crate::pages::worktrees::{self, Inspection, Skip, Target};

/// Background server request dispatched by [`SettingsHost::spawn_job`].
#[derive(Clone, Debug)]
pub enum SettingsJob {
    /// Run `request` against the window's active server.
    ActiveServer(SettingsRequest),
    /// Run `request` against a specific server identified by `server`.
    ForServer { server: ServerKey, request: SettingsRequest },
}

/// Off-thread server work executed by [`execute_request`].
#[derive(Clone, Debug)]
pub enum SettingsRequest {
    LoadExtensions {
        server: ServerKey,
        active_dir: Option<String>,
        default_dir: Option<String>,
    },
    ReloadPlugins { server: ServerKey },
    ReloadSkills { server: ServerKey },
    ReloadConsoleSources {
        server: ServerKey,
        active_dir: Option<String>,
        default_dir: Option<String>,
    },
    CheckPluginUpdates {
        server: ServerKey,
        attempt: u64,
    },
    UpdatePlugin {
        server: ServerKey,
        id: u64,
        target: String,
    },
    LoadProjectExtensions {
        server: ServerKey,
        dir: String,
        default_dir: Option<String>,
    },
    CheckProjectLocation {
        server: ServerKey,
        dir: String,
    },
    PatchProject {
        server: ServerKey,
        id: String,
        field: ProjectField,
        body: Value,
    },
    PatchProjectIcon { server: ServerKey, id: String, color: String, mime: &'static str, handle: rune::FileHandle },
    RenameProject {
        server: ServerKey,
        id: String,
        name: String,
    },
    DisconnectProvider {
        server: ServerKey,
        id: String,
        name: String,
    },
    ActivateAccount {
        server: ServerKey,
        credential: String,
        provider: String,
        label: String,
    },
    RemoveAccount {
        server: ServerKey,
        credential: String,
        provider: String,
        label: String,
        last: bool,
    },
    RenameAccount {
        server: ServerKey,
        credential: String,
        label: String,
    },
    LoadServerPreferences { key: ServerKey },
    SetServerShell {
        key: ServerKey,
        value: String,
        previous: String,
    },
    SetServerCompaction {
        key: ServerKey,
        value: Buffer,
        previous: Buffer,
    },
    SetMcpApps { key: ServerKey, value: bool },
    SetRemoteGuiPlugins { key: ServerKey, value: bool },
    LoadGoUsage {
        key: ServerKey,
        active_dir: Option<String>,
        generation: u64,
    },
    LoadAgentModels { key: ServerKey },
    SetAgentModel {
        key: ServerKey,
        agent_id: String,
        value: String,
        previous: String,
    },
    InspectWorktree {
        attempt: u64,
        directory: String,
        project_worktree: String,
        active: Option<String>,
        linked: bool,
    },
    DeleteWorktree {
        attempt: u64,
        target: Target,
        force: bool,
        active: Option<String>,
        linked: bool,
    },
    LoadDevices { server: ServerKey, seq: u64 },
    PairDevice { server: ServerKey, seq: u64 },
    PollDevicePair { server: ServerKey, id: String },
    CancelDevicePair { server: ServerKey, id: String },
    RemoveDevice { server: ServerKey, id: String },
}

/// Outcome of `POST /api/plugin/check`.
#[derive(Clone, Debug)]
pub enum PluginCheckResult {
    Supported(Vec<PluginInfo>),
    Unsupported,
    Failed(String),
}

/// Outcome of `POST /api/plugin/update`.
#[derive(Clone, Debug)]
pub enum PluginUpdateResult {
    Succeeded,
    Unsupported,
    Failed(String),
}

/// Result of a [`SettingsRequest`], applied on the UI thread by [`apply_reply`].
/// Failure when toggling a server-backed `experimental.*` feature flag.
#[derive(Clone, Debug)]
pub enum FlagSaveError {
    Wire(WireError),
    Overridden,
}

#[derive(Clone, Debug)]
pub enum SettingsReply {
    ExtensionsLoaded {
        server: ServerKey,
        plugins: Result<Vec<PluginInfo>, ()>,
        skills: Option<Vec<SkillInfo>>,
        sources: Result<Vec<ConsoleMcp>, ()>,
        remote_gui_plugins: Option<bool>,
    },
    PluginsReloaded {
        server: ServerKey,
        plugins: Result<Vec<PluginInfo>, ()>,
    },
    SkillsReloaded {
        server: ServerKey,
        skills: Option<Vec<SkillInfo>>,
    },
    ConsoleSourcesReloaded {
        server: ServerKey,
        sources: Result<Vec<ConsoleMcp>, ()>,
    },
    PluginCheckSettled {
        server: ServerKey,
        attempt: u64,
        result: PluginCheckResult,
    },
    PluginUpdateSettled {
        server: ServerKey,
        id: u64,
        result: PluginUpdateResult,
    },
    ProjectExtensionsLoaded {
        server: ServerKey,
        dir: String,
        plugins: Result<(Vec<String>, Vec<String>), ()>,
        skills: Option<SkillPairs>,
        sources: Result<Vec<ConsoleMcp>, ()>,
        lsps: Result<(bool, Vec<Lsp>), ()>,
    },
    ProjectLocationChecked {
        server: ServerKey,
        dir: String,
        /// `Some(true)` only on server-reported `LocationNotFoundError`; `None` leaves prior state intact.
        missing: Option<bool>,
    },
    ProjectPatched {
        server: ServerKey,
        id: String,
        field: ProjectField,
        updated: Option<Project>,
    },
    ProjectRenamed {
        result: Result<Option<Project>, WireError>,
    },
    ProviderDisconnected {
        server: ServerKey,
        name: String,
        result: Result<(), String>,
    },
    AccountWriteSettled {
        server: ServerKey,
        title: String,
        description: String,
        result: Result<(), String>,
    },
    ServerPreferencesLoaded {
        key: ServerKey,
        list: Option<Vec<(String, String, bool)>>,
        current: Option<String>,
        compaction: Option<Buffer>,
    },
    ServerShellSaved {
        key: ServerKey,
        previous: String,
        failed: Option<WireError>,
    },
    ServerCompactionSaved {
        key: ServerKey,
        previous: Buffer,
        failed: Option<WireError>,
    },
    McpAppsSaved { key: ServerKey, value: bool, outcome: Result<(), FlagSaveError> },
    RemoteGuiPluginsSaved { key: ServerKey, value: bool, outcome: Result<(), FlagSaveError> },
    GoUsageLoaded {
        key: ServerKey,
        generation: u64,
        go: Option<opencode_ui::go_meter::GoUsage>,
    },
    AgentModelsLoaded {
        key: ServerKey,
        snapshot: Option<AgentModelsSnapshot>,
    },
    AgentModelSaved {
        key: ServerKey,
        agent_id: String,
        previous: String,
        failed: Option<WireError>,
    },
    WorktreeInspected {
        attempt: u64,
        inspection: Option<Inspection>,
    },
    WorktreeDeleted {
        attempt: u64,
        target: Target,
        result: Result<(), Skip>,
    },
    DevicesLoaded { server: ServerKey, seq: u64, outcome: devices::wire::DevicesLoadOutcome },
    DevicePairIssued { server: ServerKey, seq: u64, result: Result<devices::wire::PairIssued, String> },
    DevicePairPolled { server: ServerKey, id: String, outcome: devices::wire::PairPollOutcome },
    DevicePairCancelled,
    DeviceRemoved { server: ServerKey, device_id: String, result: Result<(), String> },
}

fn format_wire_error(err: &WireError) -> String {
    match &err.kind {
        WireKind::Status { message: Some(m), .. } if !m.is_empty() => m.clone(),
        _ => err.to_string(),
    }
}

fn ep_ok<T>(res: Result<PluginEndpoint<T>, WireError>) -> Result<Option<T>, ()> {
    res.map(PluginEndpoint::into_option).map_err(|_| ())
}

fn account_write(server: ServerKey, result: Result<(), String>, title: String, description: String) -> SettingsReply {
    SettingsReply::AccountWriteSettled { server, title, description, result }
}

async fn load_plugins(srv: &Server, dir: Option<&str>) -> Result<Vec<PluginInfo>, ()> {
    ep_ok(srv.list_plugins(dir).await).map(Option::unwrap_or_default)
}

async fn load_skills(srv: &Server, dir: Option<&str>) -> Option<Vec<SkillInfo>> {
    srv.list_skills(dir).await.ok().map(|ep| ep.into_option().unwrap_or_default())
}

async fn patch_project(srv: &Server, id: &str, body: Value) -> Result<Option<Project>, WireError> {
    let path = format!("/api/project/{}", percent_encode(id));
    srv.write("PATCH", &path, Some(body)).await.map(|v| {
        opencode_kit::project::with_project_scope(srv.project_scope(), || {
            parse_project(v.get("data").unwrap_or(&v))
        })
    })
}

fn is_default_dir(dir: &str, default_dir: Option<&str>) -> bool {
    let dir = trim_path(dir);
    dir.is_empty() || default_dir.is_some_and(|d| !d.is_empty() && same_path(dir, trim_path(d)))
}

async fn load_console_sources(srv: &Server, active_dir: Option<&str>, default_dir: Option<&str>) -> Result<Vec<ConsoleMcp>, ()> {
    let Some(entries) = ep_ok(srv.config_entries(None).await)? else { return Ok(Vec::new()) };
    let active = match active_dir.filter(|d| !is_default_dir(d, default_dir)) {
        Some(dir) => ep_ok(srv.config_entries(Some(dir)).await)?,
        None => None,
    };
    Ok(console_mcps(&entries, active.as_deref()))
}

/// Executes a [`SettingsRequest`] off the UI thread against `srv`.
pub async fn execute_request(srv: &Server, request: SettingsRequest) -> SettingsReply {
    match request {
        SettingsRequest::LoadExtensions { server, active_dir, default_dir } => {
            let plugins = load_plugins(srv, None).await;
            // 503 until the server's plugins load; a list that still fails keeps the last one.
            let skills = load_skills(srv, None).await;
            let sources = load_console_sources(srv, active_dir.as_deref(), default_dir.as_deref()).await;
            let remote_gui_plugins = if cfg!(target_arch = "wasm32") || !server.is_sidecar() || !srv.is_local() {
                match srv.flags(None).await {
                    FlagsOutcome::Loaded { flags, .. } => flags.get("remote_gui_plugins").copied(),
                    _ => None,
                }
            } else {
                None
            };
            SettingsReply::ExtensionsLoaded { server, plugins, skills, sources, remote_gui_plugins }
        }
        SettingsRequest::ReloadPlugins { server } => {
            SettingsReply::PluginsReloaded { server, plugins: load_plugins(srv, None).await }
        }
        SettingsRequest::ReloadSkills { server } => {
            SettingsReply::SkillsReloaded { server, skills: load_skills(srv, None).await }
        }
        SettingsRequest::ReloadConsoleSources { server, active_dir, default_dir } => {
            let sources = load_console_sources(srv, active_dir.as_deref(), default_dir.as_deref()).await;
            SettingsReply::ConsoleSourcesReloaded { server, sources }
        }
        SettingsRequest::CheckPluginUpdates { server, attempt } => {
            let result = match srv.check_plugin_updates(None).await {
                Ok(PluginEndpoint::Supported(list)) => PluginCheckResult::Supported(list),
                Ok(PluginEndpoint::Unsupported) => PluginCheckResult::Unsupported,
                Err(e) => PluginCheckResult::Failed(format_wire_error(&e)),
            };
            SettingsReply::PluginCheckSettled { server, attempt, result }
        }
        SettingsRequest::UpdatePlugin { server, id, target } => {
            let result = match srv.update_plugins(&[target]).await {
                Ok(PluginEndpoint::Supported(())) => PluginUpdateResult::Succeeded,
                Ok(PluginEndpoint::Unsupported) => PluginUpdateResult::Unsupported,
                Err(e) => PluginUpdateResult::Failed(format_wire_error(&e)),
            };
            SettingsReply::PluginUpdateSettled { server, id, result }
        }
        SettingsRequest::LoadProjectExtensions { server, dir, default_dir } => {
            let plugins = match (load_plugins(srv, None).await, load_plugins(srv, Some(&dir)).await) {
                (Ok(global), Ok(project)) => Ok((plugin_labels(&global), plugin_labels(&project))),
                _ => Err(()),
            };
            let skills = load_skills(srv, None).await.zip(load_skills(srv, Some(&dir)).await);
            let global_cfg = ep_ok(srv.config_entries(None).await);
            let project_cfg = if is_default_dir(&dir, default_dir.as_deref()) { global_cfg.clone() } else { ep_ok(srv.config_entries(Some(&dir)).await) };
            let lsps = project_cfg.as_ref().map(|e| e.as_deref().map_or_else(|| (false, Vec::new()), configured_lsps_entries)).map_err(|_| ());
            let sources = match (global_cfg, project_cfg) {
                (Ok(None), _) => Ok(Vec::new()),
                (Ok(Some(entries)), Ok(active)) => Ok(console_mcps(&entries, active.as_deref())),
                _ => Err(()),
            };
            SettingsReply::ProjectExtensionsLoaded { server, dir, plugins, skills, sources, lsps }
        }
        SettingsRequest::CheckProjectLocation { server, dir } => {
            let path = format!("/api/location{}", location_query(Some(&dir)));
            let missing = match srv.get_json_with(&path, |bytes| {
                opencode_kit::json::from_slice::<opencode_kit::json::lenient::StrictIgnored>(bytes)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }).await {
                Ok(()) => Some(false),
                Err(WireError { kind: WireKind::Status { tag: Some(tag), .. }, .. }) if tag == "LocationNotFoundError" => Some(true),
                // Generic errors / timeouts / offline do not prove the folder is missing (`location-machine.ts:86`).
                Err(_) => None,
            };
            SettingsReply::ProjectLocationChecked { server, dir, missing }
        }
        SettingsRequest::PatchProject { server, id, field, body } => {
            let updated = patch_project(srv, &id, body).await.ok().flatten();
            SettingsReply::ProjectPatched { server, id, field, updated }
        }
        SettingsRequest::PatchProjectIcon { server, id, color, mime, handle } => {
            let updated = match crate::pages::project::read_icon_patch(&color, mime, &handle).await {
                Some(body) => patch_project(srv, &id, body).await.ok().flatten(),
                None => None,
            };
            SettingsReply::ProjectPatched { server, id, field: ProjectField::Icon, updated }
        }
        SettingsRequest::RenameProject { server: _, id, name } => {
            SettingsReply::ProjectRenamed { result: patch_project(srv, &id, json!({ "name": name })).await }
        }
        SettingsRequest::DisconnectProvider { server, id, name } => {
            let result = match srv.integration(&id, None).await {
                Ok(i) => {
                    let creds: Vec<String> = i.connections.iter().filter(|c| c.credential).map(|c| c.id.clone()).collect();
                    if creds.is_empty() {
                        Err(t!("provider.disconnect.toast.noCredentials.description", provider = name))
                    } else {
                        let mut removed = Ok(());
                        for c in &creds {
                            if let Err(e) = srv.credential_remove(c).await {
                                removed = Err(e);
                                break;
                            }
                        }
                        removed
                    }
                }
                Err(e) => Err(e),
            };
            SettingsReply::ProviderDisconnected { server, name, result }
        }
        SettingsRequest::ActivateAccount { server, credential, provider, label } => account_write(
            server,
            srv.credential_activate(&credential).await,
            t!("settings.providers.account.switched.title", provider = provider),
            t!("settings.providers.account.switched.description", account = label),
        ),
        SettingsRequest::RemoveAccount { server, credential, provider, label, last } => {
            let (title, description) = if last {
                (
                    t!("provider.disconnect.toast.disconnected.title", provider = provider),
                    t!("provider.disconnect.toast.disconnected.description", provider = provider),
                )
            } else {
                (
                    t!("settings.providers.account.removed.title", account = label),
                    t!("settings.providers.account.removed.description", provider = provider),
                )
            };
            account_write(server, srv.credential_remove(&credential).await, title, description)
        }
        SettingsRequest::RenameAccount { server, credential, label } => {
            account_write(server, srv.credential_rename(&credential, &label).await, String::new(), String::new())
        }
        SettingsRequest::LoadServerPreferences { key } => {
            let list = srv.get_json_with("/api/config/shell", parse_shells_bytes).await.ok().flatten();
            let (current, compaction) = srv.get_json_with("/api/config", parse_global_preferences_bytes).await.ok().flatten().unzip();
            SettingsReply::ServerPreferencesLoaded { key, list, current, compaction }
        }
        SettingsRequest::SetServerShell { key, value, previous } => {
            let body = json!({ "shell": if value.is_empty() { Value::Null } else { Value::String(value) } });
            let failed = srv.write("PATCH", "/api/experimental/config", Some(body)).await.err();
            SettingsReply::ServerShellSaved { key, previous, failed }
        }
        SettingsRequest::SetServerCompaction { key, value, previous } => {
            let body = json!({ "compaction": { "buffer": value.wire() } });
            let failed = srv.write("PATCH", "/api/experimental/config", Some(body)).await.err();
            SettingsReply::ServerCompactionSaved { key, previous, failed }
        }
        SettingsRequest::SetMcpApps { key, value } => {
            SettingsReply::McpAppsSaved { key, value, outcome: save_experimental_flag(srv, "mcp_apps", value, true).await }
        }
        SettingsRequest::SetRemoteGuiPlugins { key, value } => {
            // Config.update reloads the location and emits config.updated; skip location/reload so pending prompts stay intact.
            SettingsReply::RemoteGuiPluginsSaved { key, value, outcome: save_experimental_flag(srv, "remote_gui_plugins", value, false).await }
        }
        SettingsRequest::LoadGoUsage { key, active_dir, generation } => {
            let path = format!("/api/experimental/usage/limits{}", location_query(active_dir.as_deref()));
            let go = srv
                .get_json_with(&path, opencode_ui::go_meter::parse_go_usage_bytes)
                .await
                .ok()
                .flatten();
            SettingsReply::GoUsageLoaded { key, generation, go }
        }
        SettingsRequest::LoadAgentModels { key } => {
            let snapshot = srv.get_json_with("/api/config", parse_global_agent_models_bytes).await.ok().flatten();
            SettingsReply::AgentModelsLoaded { key, snapshot }
        }
        SettingsRequest::SetAgentModel { key, agent_id, value, previous } => {
            let model = if value.is_empty() { Value::Null } else { Value::String(value) };
            let mut agents = serde_json::Map::new();
            agents.insert(agent_id.clone(), json!({ "model": model }));
            let body = json!({ "agents": Value::Object(agents) });
            let failed = srv.write("PATCH", "/api/experimental/config", Some(body)).await.err();
            SettingsReply::AgentModelSaved { key, agent_id, previous, failed }
        }
        SettingsRequest::InspectWorktree { attempt, directory, project_worktree, active, linked } => {
            let inspection = worktrees::inspect_on_server(srv, &directory, &project_worktree, active.as_deref(), linked).await;
            SettingsReply::WorktreeInspected { attempt, inspection }
        }
        SettingsRequest::DeleteWorktree { attempt, target, force, active, linked } => {
            // A bulk delete checks each worktree first; a single one was checked in its
            // confirmation and deletes with force.
            let blocked = if force {
                None
            } else {
                match worktrees::inspect_on_server(srv, &target.directory, &target.project_worktree, active.as_deref(), linked).await {
                    Some(i) if i.active || i.linked || i.dirty || i.unchecked => Some(Skip::Blocked(i)),
                    Some(_) => None,
                    None => Some(Skip::Failed(None)),
                }
            };
            let result = match blocked {
                Some(reason) => Err(reason),
                None => srv
                    .remove_worktree_force(&target.project, &target.directory, force)
                    .await
                    .map_err(|e| Skip::Failed(Some(format_wire_error(&e)))),
            };
            SettingsReply::WorktreeDeleted { attempt, target, result }
        }
        SettingsRequest::LoadDevices { server, seq } => devices::requests::load_devices(srv, server, seq).await,
        SettingsRequest::PairDevice { server, seq } => devices::requests::pair_device(srv, server, seq).await,
        SettingsRequest::PollDevicePair { server, id } => devices::requests::poll_pair_status(srv, server, id).await,
        SettingsRequest::CancelDevicePair { server: _, id } => devices::requests::cancel_pair(srv, id).await,
        SettingsRequest::RemoveDevice { server, id } => devices::requests::remove_device(srv, server, id).await,
    }
}

fn check_extensions_server(host: &dyn SettingsHost, server: &ServerKey, tx: &mut Tx) -> bool {
    tx.instant();
    host.settings_pages().extensions.server == *server
}

fn apply_plugins_list(host: &mut dyn SettingsHost, plugins: Result<Vec<PluginInfo>, ()>, tx: &mut Tx) {
    let flags = plugins.as_ref().ok().map(|list| plugin_update::package_flags(list));
    host.settings_pages_mut().extensions.plugins = Some(plugins);
    if let Some(outdated) = flags {
        extensions::dispatch_update(host, plugin_update::Event::ListLoaded { outdated }, tx);
    }
}

async fn save_experimental_flag(srv: &Server, name: &str, value: bool, reload_locations: bool) -> Result<(), FlagSaveError> {
    let mut exp = serde_json::Map::new();
    exp.insert(name.to_owned(), Value::Bool(value));
    srv.write("PATCH", "/api/experimental/config", Some(json!({ "experimental": exp }))).await.map_err(FlagSaveError::Wire)?;
    if reload_locations {
        srv.write("POST", "/api/location/reload", None).await.map_err(FlagSaveError::Wire)?;
    }
    match srv.flags(None).await {
        FlagsOutcome::Loaded { flags, .. } if (flags.get(name).copied() == Some(true)) != value => Err(FlagSaveError::Overridden),
        _ => Ok(()),
    }
}

fn finish_flag_save(host: &mut dyn SettingsHost, outcome: Result<(), FlagSaveError>, value: bool, overridden: &str) -> Option<bool> {
    match outcome {
        Ok(()) => Some(value),
        Err(FlagSaveError::Overridden) => { host.toast_fail(t!("common.requestFailed").into(), overridden.into()); None }
        Err(FlagSaveError::Wire(e)) => { host.toast_failed_wire(t!("common.requestFailed").into(), &e); None }
    }
}

/// Applies a completed [`SettingsReply`] back onto `host` on the UI thread.
pub fn apply_reply(host: &mut dyn SettingsHost, reply: SettingsReply, tx: &mut Tx) {
    match reply {
        SettingsReply::ExtensionsLoaded { server, plugins, skills, sources, remote_gui_plugins } => {
            if !check_extensions_server(host, &server, tx) {
                return;
            }
            let ext = &mut host.settings_pages_mut().extensions;
            if skills.is_some() {
                ext.skills = skills;
            }
            if remote_gui_plugins.is_some() {
                ext.remote_gui_flag = remote_gui_plugins;
            }
            ext.sources.apply(sources);
            apply_plugins_list(host, plugins, tx);
        }
        SettingsReply::PluginsReloaded { server, plugins } => {
            if check_extensions_server(host, &server, tx) {
                apply_plugins_list(host, plugins, tx);
            }
        }
        SettingsReply::SkillsReloaded { server, skills } => {
            if check_extensions_server(host, &server, tx) && skills.is_some() {
                host.settings_pages_mut().extensions.skills = skills;
            }
        }
        SettingsReply::ConsoleSourcesReloaded { server, sources } => {
            if check_extensions_server(host, &server, tx) {
                host.settings_pages_mut().extensions.sources.apply(sources);
            }
        }
        SettingsReply::PluginCheckSettled { server, attempt, result } => {
            if !check_extensions_server(host, &server, tx) {
                return;
            }
            let event = match result {
                PluginCheckResult::Supported(list) => plugin_update::Event::CheckSucceeded {
                    attempt,
                    outdated: plugin_update::package_flags(&list),
                },
                PluginCheckResult::Unsupported => plugin_update::Event::CheckUnsupported { attempt },
                PluginCheckResult::Failed(message) => plugin_update::Event::CheckFailed { attempt, message },
            };
            extensions::dispatch_update(host, event, tx);
        }
        SettingsReply::PluginUpdateSettled { server, id, result } => {
            if !check_extensions_server(host, &server, tx) {
                return;
            }
            let event = match result {
                PluginUpdateResult::Succeeded => plugin_update::Event::UpdateSucceeded { id },
                PluginUpdateResult::Unsupported => plugin_update::Event::UpdateUnsupported { id },
                PluginUpdateResult::Failed(message) => plugin_update::Event::UpdateFailed { id, message },
            };
            extensions::dispatch_update(host, event, tx);
        }
        SettingsReply::ProjectExtensionsLoaded { server, dir, plugins, skills, sources, lsps } => {
            let st = &host.settings_pages().project.extensions;
            if st.server.as_ref() != Some(&server) || st.dir != dir {
                return;
            }
            tx.instant();
            host.settings_pages_mut().project.extensions.apply_loaded(plugins, skills, sources, lsps);
        }
        SettingsReply::ProjectLocationChecked { server, dir, missing } => {
            let st = &host.settings_pages().project;
            if st.server.as_ref() != Some(&server) || st.dir != dir {
                return;
            }
            if let Some(missing) = missing {
                tx.instant();
                host.settings_pages_mut().project.missing = missing;
            }
        }
        SettingsReply::ProjectPatched { server, id, field, updated } => {
            tx.instant();
            match updated {
                Some(project) => host.apply_project(project),
                None => {
                    let st = &host.settings_pages().project;
                    if st.server.as_ref() == Some(&server) && st.project_id == id && !st.failed.contains(&field) {
                        host.settings_pages_mut().project.failed.push(field);
                    }
                    host.toast_say(t!("common.requestFailed").into(), t!("rune.settings.project.saveFailed").into());
                }
            }
        }
        SettingsReply::ProjectRenamed { result } => {
            tx.instant();
            match result {
                Ok(Some(updated)) => host.apply_project(updated),
                Ok(None) => {}
                Err(e) => host.toast_failed_wire(t!("rune.settings.project.saveFailed").into(), &e),
            }
        }
        SettingsReply::ProviderDisconnected { server, name, result } => {
            let ok = result.is_ok();
            match result {
                Ok(()) => host.toast_succeed(
                    t!("provider.disconnect.toast.disconnected.title", provider = name),
                    t!("provider.disconnect.toast.disconnected.description", provider = name),
                ),
                Err(e) => host.toast_fail(t!("common.requestFailed").into(), e),
            }
            if ok {
                crate::pages::go_usage::invalidate(host, &server);
            }
            host.sync_catalogs(None);
        }
        SettingsReply::AccountWriteSettled { server, title, description, result } => {
            let ok = result.is_ok();
            match result {
                Ok(()) if !title.is_empty() => host.toast_succeed(title, description),
                Ok(()) => {}
                Err(e) => host.toast_fail(t!("common.requestFailed").into(), e),
            }
            if ok {
                crate::pages::go_usage::invalidate(host, &server);
            }
            host.sync_catalogs(None);
        }
        SettingsReply::ServerPreferencesLoaded { key, list, current, compaction } => servers::apply_loaded(host, key, list, current, compaction, tx),
        SettingsReply::ServerShellSaved { key, previous, failed } => servers::apply_shell_saved(host, key, previous, failed, tx),
        SettingsReply::ServerCompactionSaved { key, previous, failed } => servers::apply_compaction_saved(host, key, previous, failed, tx),
        SettingsReply::McpAppsSaved { key, value, outcome } => {
            tx.instant();
            crate::pages::experimental::step_server_flag(
                &mut host.settings_pages_mut().mcp_apps,
                crate::pages::experimental::ServerFlagEvent::Saved { server: key.clone() },
            );
            let applied = finish_flag_save(host, outcome, value, t!("rune.settings.experimental.row.mcpApps.overridden"));
            host.on_mcp_apps_changed(&key, applied, tx);
        }
        SettingsReply::RemoteGuiPluginsSaved { key, value, outcome } => {
            tx.instant();
            crate::pages::experimental::step_server_flag(
                &mut host.settings_pages_mut().remote_gui_plugins,
                crate::pages::experimental::ServerFlagEvent::Saved { server: key.clone() },
            );
            let applied = finish_flag_save(host, outcome, value, t!("rune.settings.extensions.remoteGuiPlugins.overridden"));
            if let Some(on) = applied {
                let ext = &mut host.settings_pages_mut().extensions;
                if ext.server == key { ext.remote_gui_flag = Some(on); }
            }
            host.on_remote_gui_plugins_changed(&key, applied, tx);
        }
        SettingsReply::GoUsageLoaded { key, generation, go } => {
            tx.instant();
            crate::pages::go_usage::apply_loaded(host, key, generation, go);
        }
        SettingsReply::AgentModelsLoaded { key, snapshot } => {
            if let Some(snapshot) = snapshot {
                tx.instant();
                host.settings_pages_mut().roles.by_server.insert(key, snapshot);
            }
        }
        SettingsReply::AgentModelSaved { key, agent_id, previous, failed } => {
            if let Some(e) = failed {
                tx.instant();
                host.settings_pages_mut().roles.set_model(key, &agent_id, previous);
                host.toast_failed_wire(t!("common.requestFailed").into(), &e);
            }
        }
        SettingsReply::WorktreeInspected { attempt, inspection } => {
            tx.instant();
            worktrees::dispatch(
                host,
                match inspection {
                    Some(inspection) => worktrees::Event::InspectSucceeded { attempt, inspection },
                    None => worktrees::Event::InspectFailed { attempt },
                },
            );
        }
        SettingsReply::WorktreeDeleted { attempt, target, result } => {
            tx.instant();
            let server = target.server.clone();
            let key = target.key.clone();
            if result.is_ok() {
                host.list_worktrees(&target.project);
            }
            worktrees::dispatch(
                host,
                match result {
                    Ok(()) => worktrees::Event::DeleteSucceeded { attempt, target },
                    Err(reason) => worktrees::Event::DeleteSkipped { attempt, reason },
                },
            );
            // The deleted row closes up on its own curve (`.settings-workspaces-row-motion`).
            if host.settings_pages().worktrees.delete.row(&server, &key).1 {
                tx.animated();
                tx.motion_curve(worktrees::COLLAPSE);
            }
        }
        SettingsReply::DevicesLoaded { server, seq, outcome } => {
            tx.instant();
            devices::on_load_reply(host, server, seq, outcome);
        }
        SettingsReply::DevicePairIssued { server, seq, result } => {
            tx.instant();
            devices::on_pair_reply(host, server, seq, result, tx);
        }
        SettingsReply::DevicePairPolled { server, id, outcome } => {
            devices::on_pair_poll_reply(host, server, id, outcome, tx);
        }
        SettingsReply::DevicePairCancelled => {}
        SettingsReply::DeviceRemoved { server, device_id, result } => {
            tx.instant();
            devices::on_remove_reply(host, server, device_id, result);
        }
    }
}
