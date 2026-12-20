//! App (the running app's facts, lifecycle signals, options, CLI, badge, dirs) and System
//! (the clipboard, the browser, the file manager, OS default path opening, and the clock).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use opencode_plugin_runtime::bindings::{
    Bytes, Encoded, TypedCompleter,
    services::{app as app_binding, system as sys_binding},
};
use opencode_plugin_spec as spec;
use rustc_hash::FxHashMap;

mod data_fs;

use super::app_meta;
use super::{
    Data, HostCtx, JsError, JsResult, Val, arg_opt_str, arg_str, lazy_signals, method, spec_half,
};
use crate::plugin_host::cx::{self, Request};
use crate::plugin_host::vm::Vmx;

pub(crate) fn current_route_info(app: &crate::App) -> spec::RouteInfo {
    if app.settings_open() {
        let page = app
            .kernel
            .slots
            .try_untracked(&crate::settings::SETTINGS_PAGES)
            .map(|st| st.page.id().to_owned());
        return spec::RouteInfo {
            kind: "settings".to_owned(),
            server: Some(crate::servers::runtime::active(app).as_str().to_owned()),
            session_id: None,
            directory: None,
            settings_page: page,
        };
    }
    match &*app.route {
        crate::Route::Home => spec::RouteInfo {
            kind: "home".to_owned(),
            server: Some(crate::servers::runtime::active(app).as_str().to_owned()),
            session_id: None,
            directory: app.home_selected().map(|p| p.directory.clone()),
            settings_page: None,
        },
        crate::Route::Automations => spec::RouteInfo {
            kind: "automations".to_owned(),
            server: Some(crate::servers::runtime::active(app).as_str().to_owned()),
            session_id: None,
            directory: None,
            settings_page: None,
        },
        crate::Route::Draft(id) => {
            let (server, dir) = app.tabs.iter().find(|t| t.is_draft() && t.id == *id).map_or_else(
                || (crate::servers::runtime::active(app).as_str().to_owned(), app.composer_directory()),
                |t| (t.server.as_str().to_owned(), t.directory.clone()),
            );
            spec::RouteInfo {
                kind: "draft".to_owned(),
                server: Some(server),
                session_id: None,
                directory: (!dir.is_empty()).then_some(dir),
                settings_page: None,
            }
        }
        crate::Route::Session { server, id } => spec::RouteInfo {
            kind: "session".to_owned(),
            server: Some(server.as_str().to_owned()),
            session_id: Some(id.clone()),
            directory: app.route_session_dir(server, id).map(str::to_owned),
            settings_page: None,
        },
    }
}

pub(crate) fn route_hash(app: &crate::App) -> u64 {
    use std::hash::{Hash, Hasher};
    let r = current_route_info(app);
    let mut h = std::hash::DefaultHasher::new();
    (r.kind, r.server, r.session_id, r.directory, r.settings_page).hash(&mut h);
    h.finish()
}

pub(crate) fn channel() -> opencode_plugin_spec::Channel {
    use opencode_plugin_spec::Channel;
    match crate::updater::build_channel() {
        "stable" | "prod" | "latest" => Channel::Prod,
        "beta" => Channel::Beta,
        "dev" => Channel::Dev,
        _ => Channel::Local,
    }
}

struct SystemHost {
    half: Rc<crate::plugin_host::plugin::Half>,
}

impl sys_binding::Service for SystemHost {
    fn copy_text(&self, _ctx: &mut HostCtx<'_>, text: String) -> JsResult<()> {
        super::require_active_server(self.half.server.as_deref(), "System.CopyText")?;
        cx::ask(&self.half.id, Request::CopyText(text));
        Ok(())
    }

    fn clipboard_image_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        done: TypedCompleter<Data>,
    ) -> JsResult<()> {
        super::require_active_server(self.half.server.as_deref(), "System.ClipboardImageAsync")?;
        self.half.require(spec::Capability::ClipboardRead, "System.ClipboardImageAsync")?;
        if cx::with_app(|_| ()).is_none() {
            return Err(JsError::runtime("System.ClipboardImageAsync needs a window"));
        }
        cx::ask(&self.half.id, Request::ReadClipboardImage { done: done.into_raw() });
        Ok(())
    }

    fn clipboard_text_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        done: TypedCompleter<Option<String>>,
    ) -> JsResult<()> {
        super::require_active_server(self.half.server.as_deref(), "System.ClipboardTextAsync")?;
        self.half.require(spec::Capability::ClipboardRead, "System.ClipboardTextAsync")?;
        if cx::with_app(|_| ()).is_none() {
            return Err(JsError::runtime("System.ClipboardTextAsync needs a window"));
        }
        cx::ask(&self.half.id, Request::ReadClipboardText { done: done.into_raw() });
        Ok(())
    }

    fn open_external(&self, _ctx: &mut HostCtx<'_>, url: String) -> JsResult<()> {
        super::require_active_server(self.half.server.as_deref(), "System.OpenExternal")?;
        cx::ask(&self.half.id, Request::OpenExternal(url));
        Ok(())
    }

    fn reveal(&self, _ctx: &mut HostCtx<'_>, path: String) -> JsResult<()> {
        if !super::can_reveal_for_origin(self.half.server.as_deref()) {
            return Err(JsError::runtime("System.Reveal: remote plugins cannot reveal local paths"));
        }
        cx::ask(&self.half.id, Request::Reveal(path));
        Ok(())
    }

    fn now(&self, _ctx: &mut HostCtx<'_>) -> JsResult<f64> {
        Ok(current_now_ms() as f64)
    }

    fn utc_offset(&self, _ctx: &mut HostCtx<'_>, ms: f64) -> JsResult<f64> {
        Ok(f64::from(cached_utc_offset(ms as i64, current_now_ms())))
    }

    fn free_port(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<f64>> {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .ok()
            .and_then(|l| l.local_addr().ok())
            .map(|a| f64::from(a.port()));
        Ok(port)
    }

    fn random_id(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>> {
        Ok(opencode_plugin_runtime::js::random_id().into())
    }

    fn open_path(&self, _ctx: &mut HostCtx<'_>, path: String) -> JsResult<bool> {
        if self.half.server.is_some() {
            return Err(JsError::runtime("System.OpenPath: remote plugins cannot open local paths"));
        }
        self.half.require(spec::Capability::WorkspaceWrite, "System.OpenPath")?;
        Ok(open_confined_path(&self.half.id, &path))
    }
}

struct AppHost {
    vmx: Rc<Vmx>,
    badge_token: usize,
}

impl AppHost {
    fn data_owner(&self) -> std::borrow::Cow<'_, str> {
        opencode_plugin_runtime::sources::secret_owner(
            &self.vmx.half.id,
            self.vmx.half.server.as_deref(),
        )
    }
}

impl app_binding::Service for AppHost {
    fn locale(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>> {
        cx::read(cx::Dep::Locale);
        Ok(opencode_i18n::locale().id().to_owned().into())
    }

    fn arg(&self, _ctx: &mut HostCtx<'_>, name: String) -> JsResult<Option<String>> {
        if self.vmx.half.server.is_some() { return Ok(None); }
        Ok(crate::arg(&format!("--{name}")))
    }

    fn logs_dir(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<String>> {
        if self.vmx.half.server.is_some() { return Ok(None); }
        Ok(crate::dirs::data().map(|d| d.join("logs").display().to_string()))
    }

    fn downloads_dir(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<String>> {
        if self.vmx.half.server.is_some() { return Ok(None); }
        Ok(crate::dirs::downloads().map(|d| d.display().to_string()))
    }

    fn reduced_motion(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(cx::Dep::ReducedMotion);
        Ok(cx::with_app(|app| *app.appearance_state.reduced_motion)
            .unwrap_or_else(crate::appearance::reduced_motion_global))
    }

    fn cli_command(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::CliCommand>>> {
        if self.vmx.half.server.is_some() { return Ok(Encoded::Value(None)); }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(mut argv) = crate::servers::sidecar::cached_cli_command() else {
                return Ok(Encoded::Value(None));
            };
            if argv.is_empty() {
                return Ok(Encoded::Value(None));
            }
            let program = argv.remove(0);
            Ok(Encoded::Value(Some(spec::CliCommand { program, args: argv })))
        }
        #[cfg(target_arch = "wasm32")]
        {
            Ok(Encoded::Value(None))
        }
    }

    fn host_window_count(&self, _ctx: &mut HostCtx<'_>) -> JsResult<i64> {
        cx::read(cx::Dep::HostWindowCount);
        let n = crate::windows::host_window_count();
        let count = if n == 0 && cx::with_app(|_| ()).is_some() { 1 } else { n };
        Ok(count as i64)
    }

    fn plugin_options(
        &self,
        _ctx: &mut HostCtx<'_>,
    ) -> JsResult<Encoded<BTreeMap<String, serde_json::Value>>> {
        let map: BTreeMap<String, serde_json::Value> = match self.vmx.half.resolved_options() {
            serde_json::Value::Object(m) => m.into_iter().collect(),
            _ => BTreeMap::new(),
        };
        Ok(Encoded::Value(map))
    }

    fn plugin_data_dir(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>> {
        Ok(app_meta::plugin_data_dir(&self.data_owner()).unwrap_or_default().into())
    }

    fn temp_dir(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>> {
        Ok(app_meta::plugin_temp_dir(&self.data_owner()).unwrap_or_default().into())
    }

    fn read_data_file_async(&self, _ctx: &mut HostCtx<'_>, rel_path: String, options: Option<spec::DataFileOptions>, done: TypedCompleter<Option<String>>) -> JsResult<()> {
        data_fs::read_text(&self.data_owner(), rel_path, options, done);
        Ok(())
    }

    fn read_data_bytes_async(&self, _ctx: &mut HostCtx<'_>, rel_path: String, options: Option<spec::DataFileOptions>, done: TypedCompleter<Option<Bytes>>) -> JsResult<()> {
        data_fs::read_bytes(&self.data_owner(), rel_path, options, done);
        Ok(())
    }

    fn write_data_file_async(&self, _ctx: &mut HostCtx<'_>, rel_path: String, content: Vec<u8>, options: Option<spec::DataFileOptions>, done: TypedCompleter<spec::WriteFileResult>) -> JsResult<()> {
        data_fs::write_file(&self.data_owner(), rel_path, content, options, done);
        Ok(())
    }

    fn list_data_dir_async(&self, _ctx: &mut HostCtx<'_>, rel_path: Option<String>, options: Option<spec::DataFileOptions>, done: TypedCompleter<Option<Vec<spec::DirEntry>>>) -> JsResult<()> {
        data_fs::list_dir(&self.data_owner(), rel_path, options, done);
        Ok(())
    }

    fn delete_data_file_async(&self, _ctx: &mut HostCtx<'_>, rel_path: String, options: Option<spec::DataFileOptions>, done: TypedCompleter<bool>) -> JsResult<()> {
        data_fs::delete_file(&self.data_owner(), rel_path, options, done);
        Ok(())
    }

    fn route(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::RouteInfo>> {
        cx::read(cx::Dep::Route);
        let origin = self.vmx.half.server.as_deref();
        super::with_app("App.Route", |app| {
            let mut info = current_route_info(app);
            if let Some(orig) = origin
                && info.server.as_deref().is_some_and(|s| !super::session_peer::origin_matches_key(orig, &super::session_peer::resolve_server_key(s)))
            {
                info = spec::RouteInfo { kind: "home".to_owned(), server: None, session_id: None, directory: None, settings_page: None };
            }
            Ok(info.into())
        })
    }

    fn set_badge(&self, _ctx: &mut HostCtx<'_>, count: Option<i64>) -> JsResult<()> {
        app_meta::set_plugin_badge(
            self.badge_token,
            self.vmx.vm.get(),
            self.vmx.half.id.clone(),
            count,
        );
        Ok(())
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: &str, obj: Val) -> JsResult<()> {
    let p = vmx.half.id.clone();
    let half = spec_half(vmx.half.kind);
    if name == "App" {
        let v_ver = ctx.new_str(crate::updater::build_version());
        ctx.obj_set(obj, app_binding::KEY_VERSION, v_ver);

        let v_ch = ctx.new_str(channel().as_str());
        ctx.obj_set(obj, app_binding::KEY_CHANNEL, v_ch);

        let v_commit = crate::updater::build_commit().map_or(Val::NULL, |s| ctx.new_str(s));
        ctx.obj_set(obj, app_binding::KEY_COMMIT, v_commit);
        ctx.obj_set(obj, app_binding::KEY_BETA_NOTES, Val::NULL);

        let v_plat = ctx.new_str(if cfg!(target_arch = "wasm32") {
            "web"
        } else if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        });
        ctx.obj_set(obj, app_binding::KEY_PLATFORM, v_plat);

        let badge_token = Rc::as_ptr(&vmx.half.token) as usize;
        app_binding::register(ctx, obj, half, Rc::new(AppHost { vmx: vmx.clone(), badge_token }))?;

        // Handwritten opt-out (`rust: false`): preserves legacy `"App.Announce: invalid politeness ..."` error.
        method(ctx, obj, app_binding::KEY_ANNOUNCE.as_str(), move |ctx, args| {
            let message = arg_str(ctx, args, 0)?;
            let politeness = arg_opt_str(ctx, args, 1)?;
            let level = match politeness.as_deref() {
                None => spec::AnnouncePoliteness::Polite,
                Some(raw) => spec::AnnouncePoliteness::parse(raw).ok_or_else(|| {
                    JsError::runtime(format!("App.Announce: invalid politeness {raw:?}"))
                })?,
            };
            let trimmed = message.trim();
            if !trimmed.is_empty() {
                let capped: String = trimmed.chars().take(512).collect();
                let assertive = level == spec::AnnouncePoliteness::Assertive;
                cx::ask(&p, Request::Announce { message: capped, assertive });
            }
            Ok(Val::UNDEFINED)
        });
        return lazy_signals(ctx, vmx, obj, app_binding::SERVICE, app_binding::signals(half));
    }

    sys_binding::register(ctx, obj, half, Rc::new(SystemHost { half: vmx.half.clone() }))
}

struct OffsetCache {
    now_min: i64,
    offsets: FxHashMap<i64, i32>,
}

const OFFSET_CACHE_CAP: usize = 1024;

/// Match `tick.rs`: fixture/story/demo runs use the deterministic `app.now_ms` clock,
/// while live windows and the `app` half read live integer Unix ms from `wall_ms()`.
fn current_now_ms() -> i64 {
    cx::with_app(|app| (!app.live()).then(|| *app.now_ms))
        .flatten()
        .unwrap_or_else(opencode_platform::wall_ms)
}

/// Local UTC offset (seconds east of UTC) at `ms`, cached per UTC minute `ms.div_euclid(60_000)`
/// and flushed whenever `now_ms` rolls to a new wall-clock minute (or past `OFFSET_CACHE_CAP`).
/// Keying by `ms`'s own minute preserves DST differences across historical/future timestamps while
/// picking up OS timezone changes within 60 s.
fn cached_utc_offset(ms: i64, now_ms: i64) -> i32 {
    thread_local! {
        static OFFSET_CACHE: RefCell<OffsetCache> = RefCell::new(OffsetCache {
            now_min: i64::MIN,
            offsets: FxHashMap::default(),
        });
    }
    let at_min = ms.div_euclid(60_000);
    let now_min = now_ms.div_euclid(60_000);
    OFFSET_CACHE.with_borrow_mut(|cache| {
        if cache.now_min != now_min || (cache.offsets.len() >= OFFSET_CACHE_CAP && !cache.offsets.contains_key(&at_min)) {
            cache.offsets.clear();
            cache.now_min = now_min;
        }
        *cache.offsets.entry(at_min).or_insert_with(|| rune::LocalTime::at(ms).offset)
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn open_confined_path(plugin_id: &str, raw_path: &str) -> bool {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut roots: Vec<String> = Vec::new();
    if let Ok(ws_root) = super::workspace::resolve_local_workspace_root() {
        roots.push(ws_root);
    }
    for owned in app_meta::plugin_owned_roots(plugin_id) {
        if let Some(s) = owned.to_str() {
            roots.push(s.to_owned());
        }
    }
    for root in &roots {
        let Ok((canon_root, target)) = opencode_plugin_runtime::watcher::confine_path(root, trimmed, false) else {
            continue;
        };
        let Ok(canon) = std::fs::canonicalize(&target) else {
            continue;
        };
        if !canon.starts_with(&canon_root) {
            continue;
        }
        return opencode_plugin_runtime::open_path::open_local_path(&canon);
    }
    false
}

#[cfg(target_arch = "wasm32")]
fn open_confined_path(_plugin_id: &str, _raw_path: &str) -> bool {
    false
}
