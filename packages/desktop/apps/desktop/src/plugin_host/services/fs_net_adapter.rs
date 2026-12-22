//! Desktop-only host adapter implementing [`PluginFsNetHost`] for [`App`], supplying process-wide
//! [`PluginFsNetEnv`] callbacks, and preserving concrete `App`/`Half`/`Vmx` service bindings and
//! entrypoints for `workspace`, `workspace_fs`, and `net`.

#![forbid(unsafe_code)]

use std::rc::Rc;

use opencode_kit::client::Server;
use opencode_kit::model::ModelRef;
use opencode_plugin_runtime::bindings::{
    Bytes, Encoded, HostHandle, TypedCompleter, services::workspace as binding,
};
use opencode_plugin_spec as spec;
use rune::{Tx, Waker};

use super::fs_net_host::{
    Caller, FsNetHostAction, FsNetRequest, GoalSettlementSink, PluginFsNetEnv, PluginFsNetHost,
    ServerJob, SwitchFailHook,
};
use super::{Data, HostCtx, JsResult, JsVal, Val, lazy_signals, spec_half};
use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::plugin::{Half, Kind};
use crate::plugin_host::vm::Vmx;

const NO_LOCAL_SERVER: &str = "This app has no local server";

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn resolve_local_sidecar_blocking(fallback: Option<Server>) -> Result<Server, String> {
    use crate::servers::sidecar;
    use opencode_kit::servers::ServerKey;

    if crate::servers::local_server_disabled() {
        return Err(NO_LOCAL_SERVER.into());
    }
    if sidecar::managed() {
        let starting = sidecar::is_starting();
        if !starting && let Some(published) = sidecar::current() {
            return Ok(published.with_scope(ServerKey::SIDECAR));
        }
        if starting || sidecar::bundled_probe_version().is_some() {
            let pub_ver = sidecar::published_version();
            match sidecar::connection() {
                Ok(actual) => return Ok(actual.with_scope(ServerKey::SIDECAR)),
                Err(err) => {
                    if !crate::servers::local_server_disabled() {
                        if sidecar::published_version() != pub_ver
                            && !sidecar::is_starting()
                            && let Some(published) = sidecar::current()
                        {
                            return Ok(published.with_scope(ServerKey::SIDECAR));
                        }
                        if sidecar::bundled_probe_version().is_none() {
                            let mut plain = Server::anonymous(opencode_kit::client::DEFAULT_SERVER);
                            if let Some(pw) = std::env::var_os("OPENCODE_SERVER_PASSWORD")
                                .and_then(|v| v.into_string().ok())
                                .filter(|p| !p.is_empty())
                            {
                                plain = plain.with_password(&pw);
                            }
                            if plain.reachable() {
                                return Ok(plain.with_scope(ServerKey::SIDECAR));
                            }
                        }
                    }
                    return Err(err);
                }
            }
        }
        if !crate::servers::local_server_disabled() && let Some(published) = sidecar::current() {
            return Ok(published.with_scope(ServerKey::SIDECAR));
        }
    }
    fallback.ok_or_else(|| NO_LOCAL_SERVER.into())
}

#[cfg(target_arch = "wasm32")]
pub(super) fn resolve_local_sidecar_blocking(fallback: Option<Server>) -> Result<Server, String> {
    fallback.ok_or_else(|| NO_LOCAL_SERVER.into())
}

#[inline]
pub(super) fn fs_net_env() -> PluginFsNetEnv {
    PluginFsNetEnv {
        ask,
        downloads_dir: crate::dirs::downloads,
        relative_path: crate::tool_open::relative,
        own_server: crate::servers::runtime::own_server,
        resolve_own_server: resolve_local_sidecar_blocking,
    }
}

pub(super) fn with_host<R>(
    what: &str,
    f: impl FnOnce(&dyn PluginFsNetHost) -> JsResult<R>,
) -> JsResult<R> {
    super::with_app(what, |app| f(app))
}

pub(super) fn with_host_opt<R>(f: impl FnOnce(&dyn PluginFsNetHost) -> R) -> Option<R> {
    cx::with_app(|app| f(app))
}

#[inline]
fn caller(half: &Half) -> Caller<'_> {
    Caller {
        id: &half.id,
        tier: half.tier,
        capabilities: half.capabilities.get(),
        server: half.server.as_deref(),
    }
}

fn ask(plugin: &Rc<str>, request: FsNetRequest) {
    let req = match request {
        FsNetRequest::PickFile {
            options,
            multiple,
            done,
        } => cx::Request::PickFile {
            options,
            multiple,
            done,
        },
        FsNetRequest::PickDirectory { options, done } => {
            cx::Request::PickDirectory { options, done }
        }
        FsNetRequest::SaveFileAs {
            options,
            bytes,
            done,
        } => cx::Request::SaveFileAs {
            options,
            bytes,
            done,
        },
    };
    cx::ask(plugin, req);
}

impl PluginFsNetHost for App {
    fn composer_directory(&self) -> String {
        App::composer_directory(self)
    }

    fn can_reveal_outside(&self) -> bool {
        App::can_reveal_outside(self)
    }

    fn pinned_local_root(&self, dir: &str) -> Option<String> {
        App::pinned_local_root(self, dir)
    }

    fn persists(&self) -> bool {
        App::persists(self)
    }

    fn open_in_apps(&self) -> Vec<(&'static str, &'static str)> {
        crate::open_in::apps_for_plugin(self)
    }

    fn plugin_waker(&self) -> Option<Waker> {
        self.plugins.waker.clone()
    }

    fn live(&self) -> bool {
        App::live(self)
    }

    fn live_server_cloned(&self) -> Option<Server> {
        App::live_server_cloned(self)
    }

    fn live_server_for_target(&self, target: &str) -> Option<Server> {
        let key = super::session::resolve_server_key(target);
        super::session::live_server(self, &key)
    }

    fn active_is_own_server(&self) -> bool {
        crate::servers::runtime::active(self).is_sidecar()
    }

    fn active_server_id(&self) -> String {
        super::session::server_id(crate::servers::runtime::active(self))
    }

    fn active_session_id(&self) -> Option<&str> {
        App::active_session_id(self)
    }

    fn spawn_server_job(&self, work: ServerJob) {
        self.job_async(move |srv| async move {
            work(srv).await;
            Box::new(|_: &mut App, _: &mut Tx| {}) as crate::jobs::Apply
        });
    }

    fn defer(&self, action: FsNetHostAction) {
        self.later(Box::new(move |s: &mut App, _| action(s)));
    }

    fn picked_choice(&self) -> (Option<String>, Option<ModelRef>) {
        crate::pickers::PickerHost::picked_choice(self)
    }

    fn commit_goal_resume_pick(
        &mut self,
        sid: &str,
        agent: Option<&str>,
        model: Option<&ModelRef>,
    ) -> Option<SwitchFailHook> {
        let edit = self.track_pick_commit(sid, agent, model);
        if let Some(m) = model.cloned() {
            self.composer_ext.pickers.note_switched(sid, m);
        }
        edit.map(|edit| -> SwitchFailHook {
            let deliver = self.deliverer();
            let scope = sid.to_owned();
            Box::new(move || {
                deliver(Box::new(move |s: &mut App, _| {
                    s.composer_ext
                        .pickers
                        .selections
                        .cancel_commit(&scope, &edit);
                }));
            })
        })
    }

    fn goal_epoch(&self) -> u64 {
        crate::plugin_host::dormant::goal_epoch(self)
    }

    fn goal_settlement_sink(&self) -> GoalSettlementSink {
        let queue = crate::plugin_host::runtime::event_wakes::goal_settlement_queue(self);
        GoalSettlementSink::new(move |srv_id, sid, epoch, is_empty| {
            queue.push(srv_id, sid, epoch, is_empty);
        })
    }
}

struct WorkspaceHost {
    vmx: Rc<Vmx>,
}

impl WorkspaceHost {
    #[inline]
    fn is_window(&self) -> bool {
        self.vmx.half.kind == Kind::Window
    }

    fn check_server_scope(&self, api: &str) -> JsResult<()> {
        super::require_active_server(self.vmx.half.server.as_deref(), api)
    }
}

impl binding::Service for WorkspaceHost {
    fn read_file_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: String,
        done: TypedCompleter<spec::ReadResult>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.ReadFileAsync")?;
        super::workspace_fs::read_file_spec(path, done);
        Ok(())
    }

    fn save_download_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        name: String,
        content: String,
        done: TypedCompleter<spec::SaveResult>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.SaveDownloadAsync")?;
        self.vmx.half.require(
            spec::Capability::WorkspaceWrite,
            "Workspace.SaveDownloadAsync",
        )?;
        super::net::save_download_spec(name, content, done);
        Ok(())
    }

    fn open_document(
        &self,
        ctx: &mut HostCtx<'_>,
        path: String,
    ) -> JsResult<HostHandle<spec::CodeDocument>> {
        self.check_server_scope("Workspace.OpenDocument")?;
        super::super::native::files::open_document_spec(ctx, path).map(HostHandle::new)
    }

    fn open_tree(
        &self,
        ctx: &mut HostCtx<'_>,
        directory: String,
    ) -> JsResult<HostHandle<spec::FileTreeModel>> {
        self.check_server_scope("Workspace.OpenTree")?;
        super::super::native::files::open_tree_spec(ctx, directory).map(HostHandle::new)
    }

    fn open_in_apps(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::OpenInApp>>> {
        super::net::open_in_apps().map(Into::into)
    }

    fn open_in(&self, _ctx: &mut HostCtx<'_>, app_id: String, path: String) -> JsResult<()> {
        self.check_server_scope("Workspace.OpenIn")?;
        self.vmx
            .half
            .require(spec::Capability::WorkspaceWrite, "Workspace.OpenIn")?;
        cx::ask(&self.vmx.half.id, cx::Request::OpenIn { app: app_id, path });
        Ok(())
    }

    fn relative(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: String,
        directory: String,
    ) -> JsResult<Option<String>> {
        self.check_server_scope("Workspace.Relative")?;
        super::net::relative_path(path, directory)
    }

    fn open_file(
        &self,
        ctx: &mut HostCtx<'_>,
        session_id: String,
        path: String,
        options: Option<spec::OpenFileOptions>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.OpenFile")?;
        super::super::native::files::open_file_spec(ctx, session_id, path, options)
    }

    fn list_dir_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: Option<String>,
        done: TypedCompleter<Vec<spec::DirEntry>>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.ListDirAsync")?;
        super::workspace::list_dir(path.unwrap_or_default(), done);
        Ok(())
    }

    fn stat_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: String,
        done: TypedCompleter<spec::StatResult>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.StatAsync")?;
        super::workspace::stat_path(path, done);
        Ok(())
    }

    fn search_files_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        query: String,
        opts: Option<spec::SearchFilesOptions>,
        done: TypedCompleter<Vec<String>>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.SearchFilesAsync")?;
        super::workspace::search_files(query, opts.unwrap_or_default(), done);
        Ok(())
    }

    fn pick_file_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        opts: Option<spec::PickFileOptions>,
        done: TypedCompleter<Option<Vec<String>>>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.PickFileAsync")?;
        super::workspace::pick_file(
            opts.unwrap_or_default(),
            done,
            &self.vmx.half.id,
            self.is_window(),
        );
        Ok(())
    }

    fn write_file_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: String,
        content: Vec<u8>,
        opts: Option<spec::WriteFileOptions>,
        done: TypedCompleter<spec::WriteFileResult>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.WriteFileAsync")?;
        self.vmx
            .half
            .require(spec::Capability::WorkspaceWrite, "Workspace.WriteFileAsync")?;
        super::workspace::write_file(path, content, opts.unwrap_or_default(), done);
        Ok(())
    }

    fn pick_directory_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        opts: Option<spec::PickDirectoryOptions>,
        done: TypedCompleter<Option<String>>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.PickDirectoryAsync")?;
        super::workspace::pick_directory(
            opts.unwrap_or_default(),
            done,
            &self.vmx.half.id,
            self.is_window(),
        );
        Ok(())
    }

    fn watch_path(
        &self,
        ctx: &mut HostCtx<'_>,
        path: String,
    ) -> JsResult<HostHandle<spec::WatchHandle>> {
        self.check_server_scope("Workspace.WatchPath")?;
        super::workspace::watch_path(
            ctx,
            &self.vmx.half.watchers,
            self.vmx.vm.get(),
            &self.vmx.script_signal,
            path,
        )
    }

    fn create_dir_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: String,
        opts: Option<spec::CreateDirOptions>,
        done: TypedCompleter<spec::WriteFileResult>,
    ) -> JsResult<()> {
        self.vmx
            .half
            .require(spec::Capability::WorkspaceWrite, "Workspace.CreateDirAsync")?;
        self.check_server_scope("Workspace.CreateDirAsync")?;
        super::workspace_fs::create_dir_spec(
            caller(&self.vmx.half),
            path,
            opts.and_then(|o| o.recursive) == Some(true),
            done,
        );
        Ok(())
    }

    fn delete_file_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: String,
        opts: Option<spec::DeleteFileOptions>,
        done: TypedCompleter<spec::WriteFileResult>,
    ) -> JsResult<()> {
        self.vmx.half.require(
            spec::Capability::WorkspaceWrite,
            "Workspace.DeleteFileAsync",
        )?;
        self.check_server_scope("Workspace.DeleteFileAsync")?;
        super::workspace_fs::delete_file_spec(
            caller(&self.vmx.half),
            path,
            opts.and_then(|o| o.recursive) == Some(true),
            done,
        );
        Ok(())
    }

    fn rename_file_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        from: String,
        to: String,
        opts: Option<spec::RenameFileOptions>,
        done: TypedCompleter<spec::WriteFileResult>,
    ) -> JsResult<()> {
        self.vmx.half.require(
            spec::Capability::WorkspaceWrite,
            "Workspace.RenameFileAsync",
        )?;
        self.check_server_scope("Workspace.RenameFileAsync")?;
        super::workspace_fs::rename_file_spec(
            caller(&self.vmx.half),
            from,
            to,
            opts.and_then(|o| o.overwrite) == Some(true),
            done,
        );
        Ok(())
    }

    fn read_bytes_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: String,
        done: TypedCompleter<Option<Bytes>>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.ReadBytesAsync")?;
        super::workspace_fs::read_bytes_spec(path, done);
        Ok(())
    }

    fn save_file_as_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        name: String,
        content: Vec<u8>,
        done: TypedCompleter<bool>,
    ) -> JsResult<()> {
        self.check_server_scope("Workspace.SaveFileAsAsync")?;
        self.vmx.half.require(
            spec::Capability::WorkspaceWrite,
            "Workspace.SaveFileAsAsync",
        )?;
        super::workspace_fs::save_file_as_spec(caller(&self.vmx.half), name, content, done);
        Ok(())
    }
}

/// Registers all contract-bound `Workspace` methods and lazy signals (`FileChanged`, `Removed`).
pub fn build_workspace(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(WorkspaceHost { vmx: vmx.clone() }),
    )?;
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}

pub fn drain_watchers(half: &Half, vm: u64) -> (Vec<(JsVal, Data)>, bool) {
    half.watchers.drain(vm)
}

pub fn reap_watchers(half: &Half, keep_vm: Option<u64>) {
    half.watchers.reap(keep_vm);
}

/// Active workspace directory for the current route: delegates to [`App::composer_directory`] so
/// sessions never fall back to `draft_dir()`, while `Home`/`Automations` keep `draft_dir()`
/// locally (non-live or local sidecar) and return empty on remote live servers.
pub(super) fn raw_workspace_dir(app: &App) -> String {
    super::workspace::raw_workspace_dir_host(app)
}

pub fn build_http(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    super::net::build_http_host(ctx, spec_half(vmx.half.kind), obj)
}

/// Attaches handwritten `RequestAsync` onto the `Server` service object (lenient method-case
/// normalization and unknown-method fallback to `POST`).
pub(super) fn attach_server_asyncs(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let half = vmx.half.clone();
    let app_half = half.kind == Kind::App;
    let is_builtin_goal = !app_half && half.is_builtin_or_override("goal");
    let origin_server = half.server.clone();
    super::net::attach_server_asyncs_host(
        ctx,
        obj,
        app_half,
        is_builtin_goal,
        origin_server,
        Box::new(move |cap, api| half.require(cap, api)),
    )
}

/// `Server.PairAsync(options?)`: calls `POST /api/pair` on the target server.
pub(super) fn pair_spec(
    half: &Half,
    options: Option<spec::ServerRequestOptions>,
    done: TypedCompleter<Option<spec::PairingCode>>,
    app_half: bool,
) -> JsResult<()> {
    super::net::pair_spec_host(caller(half), options, done, app_half)
}

/// `Server.RpcAsync(rpcId, method, input?, options?)`: `POST /api/rpc/<rpcId>/<method>`.
#[allow(clippy::too_many_arguments)]
pub(super) fn rpc_spec(
    ctx: &mut HostCtx<'_>,
    half: &Half,
    rpc_id: String,
    method: String,
    input: Option<Val>,
    options: Option<spec::ServerRequestOptions>,
    done: TypedCompleter<spec::ServerResponse>,
    app_half: bool,
) -> JsResult<()> {
    super::net::rpc_spec_host(
        ctx,
        caller(half),
        rpc_id,
        method,
        input,
        options,
        done,
        app_half,
    )
}
