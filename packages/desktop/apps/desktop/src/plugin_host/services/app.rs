//! App (the running app's facts, lifecycle signals, options, CLI, badge, dirs) and System
//! (the clipboard, the browser, the file manager, OS default path opening, and the clock).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[cfg(not(target_arch = "wasm32"))]
use super::record;
use super::{
    HostCtx, JsError, JsResult, Val, arg_f64, arg_opt_i64, arg_opt_str, arg_str, async_method,
    json_to_val, lazy_signals, method,
};
use crate::plugin_host::cx::{self, Request};
use crate::plugin_host::plugin::Kind;
use crate::plugin_host::vm::Vmx;
use super::app_meta;

pub(crate) fn channel() -> opencode_plugin_spec::Channel {
    use opencode_plugin_spec::Channel;
    match crate::updater::build_channel() {
        "stable" | "prod" | "latest" => Channel::Prod,
        "beta" => Channel::Beta,
        "dev" => Channel::Dev,
        _ => Channel::Local,
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: &str, obj: Val) -> JsResult<()> {
    let p = vmx.half.id.clone();
    let is_window = vmx.half.kind == Kind::Window;
    if name == "App" {
        let k_ver = ctx.key("Version");
        let v_ver = ctx.new_str(crate::updater::build_version());
        ctx.obj_set(obj, k_ver, v_ver);

        let k_ch = ctx.key("Channel");
        let v_ch = ctx.new_str(channel().as_str());
        ctx.obj_set(obj, k_ch, v_ch);

        let k_commit = ctx.key("Commit");
        let v_commit = crate::updater::build_commit().map_or(Val::NULL, |s| ctx.new_str(s));
        ctx.obj_set(obj, k_commit, v_commit);

        let k_plat = ctx.key("Platform");
        let v_plat = ctx.new_str(if cfg!(target_arch = "wasm32") {
            "web"
        } else if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        });
        ctx.obj_set(obj, k_plat, v_plat);

        method(ctx, obj, "Locale", |ctx, _| {
            cx::read(cx::Dep::Locale);
            Ok(ctx.new_str(opencode_i18n::locale().id()))
        });
        method(ctx, obj, "Arg", |ctx, args| {
            let name = arg_str(ctx, args, 0)?;
            Ok(match crate::arg(&format!("--{name}")) {
                Some(v) => ctx.new_str(&v),
                None => Val::NULL,
            })
        });
        method(ctx, obj, "LogsDir", |ctx, _| {
            Ok(match crate::dirs::data().map(|d| d.join("logs").display().to_string()) {
                Some(s) => ctx.new_str(&s),
                None => Val::NULL,
            })
        });
        method(ctx, obj, "DownloadsDir", |ctx, _| {
            Ok(match crate::dirs::downloads().map(|d| d.display().to_string()) {
                Some(s) => ctx.new_str(&s),
                None => Val::NULL,
            })
        });
        method(ctx, obj, "ReducedMotion", |_, _| {
            cx::read(cx::Dep::ReducedMotion);
            let on = cx::with_app(|app| *app.appearance_state.reduced_motion)
                .unwrap_or_else(crate::appearance::reduced_motion_global);
            Ok(Val::bool(on))
        });
        let announce_plugin = p.clone();
        method(ctx, obj, "Announce", move |ctx, args| {
            let message = arg_str(ctx, args, 0)?;
            let politeness = arg_opt_str(ctx, args, 1)?;
            let level = match politeness.as_deref() {
                None => opencode_plugin_spec::AnnouncePoliteness::Polite,
                Some(raw) => opencode_plugin_spec::AnnouncePoliteness::parse(raw).ok_or_else(|| {
                    JsError::runtime(format!("App.Announce: invalid politeness {raw:?}"))
                })?,
            };
            let trimmed = message.trim();
            if !trimmed.is_empty() {
                let capped: String = trimmed.chars().take(512).collect();
                let assertive = level == opencode_plugin_spec::AnnouncePoliteness::Assertive;
                cx::ask(&announce_plugin, Request::Announce { message: capped, assertive });
            }
            Ok(Val::UNDEFINED)
        });
        method(ctx, obj, "CliCommand", |ctx, _| {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let Some(mut argv) = crate::servers::sidecar::cached_cli_command() else {
                    return Ok(Val::NULL);
                };
                if argv.is_empty() {
                    return Ok(Val::NULL);
                }
                let program = argv.remove(0);
                let arg_vals: Vec<Val> = argv.iter().map(|a| ctx.new_str(a)).collect();
                let args_arr = ctx.new_array_from(&arg_vals);
                Ok(record(ctx, 2, |out| {
                    out.str("program", &program);
                    out.val("args", args_arr);
                }))
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = ctx;
                Ok(Val::NULL)
            }
        });
        method(ctx, obj, "HostWindowCount", move |_, _| {
            cx::read(cx::Dep::HostWindowCount);
            let n = crate::windows::host_window_count();
            let count = if n == 0 && cx::with_app(|_| ()).is_some() { 1 } else { n };
            Ok(Val::from(count as i64))
        });
        let pid_opts = p.clone();
        method(ctx, obj, "PluginOptions", move |ctx, _| {
            let val = app_meta::plugin_options(&pid_opts);
            Ok(json_to_val(ctx, &val))
        });
        let pid_data = p.clone();
        method(ctx, obj, "PluginDataDir", move |ctx, _| {
            let dir = app_meta::plugin_data_dir(&pid_data).unwrap_or_default();
            Ok(ctx.new_str(&dir))
        });
        let pid_tmp = p.clone();
        method(ctx, obj, "TempDir", move |ctx, _| {
            let dir = app_meta::plugin_temp_dir(&pid_tmp).unwrap_or_default();
            Ok(ctx.new_str(&dir))
        });
        let badge_token = Rc::as_ptr(&vmx.half.token) as usize;
        let badge_vm = vmx.vm.clone();
        let badge_plugin = p;
        method(ctx, obj, "SetBadge", move |_, args| {
            let count = arg_opt_i64(args, 0)?;
            app_meta::set_plugin_badge(badge_token, badge_vm.get(), badge_plugin.clone(), count);
            Ok(Val::UNDEFINED)
        });
        let sigs: &'static [&'static str] = if is_window {
            &["LocaleChanged", "ReducedMotionChanged", "HostWindowClosed", "VisibilityChanged"]
        } else {
            &["LocaleChanged", "ReducedMotionChanged", "BeforeQuit", "HostWindowClosed"]
        };
        return lazy_signals(ctx, vmx, obj, "App", sigs);
    }

    let q = p.clone();
    method(ctx, obj, "CopyText", move |ctx, args| {
        let text = arg_str(ctx, args, 0)?;
        cx::ask(&q, Request::CopyText(text));
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    async_method(ctx, obj, "ClipboardImageAsync", move |_, _, done| {
        if cx::with_app(|_| ()).is_none() {
            return Err(JsError::runtime("System.ClipboardImageAsync needs a window"));
        }
        cx::ask(&q, Request::ReadClipboardImage { done });
        Ok(())
    })?;
    let q = p.clone();
    method(ctx, obj, "OpenExternal", move |ctx, args| {
        let url = arg_str(ctx, args, 0)?;
        cx::ask(&q, Request::OpenExternal(url));
        Ok(Val::UNDEFINED)
    });
    let q = p.clone();
    method(ctx, obj, "Reveal", move |ctx, args| {
        let path = arg_str(ctx, args, 0)?;
        cx::ask(&q, Request::Reveal(path));
        Ok(Val::UNDEFINED)
    });
    let pid_open = p;
    method(ctx, obj, "OpenPath", move |ctx, args| {
        let path = arg_str(ctx, args, 0)?;
        Ok(Val::bool(open_confined_path(&pid_open, &path)))
    });
    method(ctx, obj, "Now", |_, _| Ok(Val::num(current_now_ms() as f64)));
    method(ctx, obj, "UtcOffset", |_, args| {
        let ms = arg_f64(args, 0)?;
        Ok(Val::num(f64::from(cached_utc_offset(ms as i64, current_now_ms()))))
    });
    method(ctx, obj, "FreePort", |_, _| {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .ok()
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.port());
        Ok(match port {
            Some(p) => Val::from(i64::from(p)),
            None => Val::NULL,
        })
    });
    method(ctx, obj, "RandomId", |ctx, _| {
        let id = opencode_plugin_runtime::js::random_id();
        Ok(ctx.new_str(&id))
    });
    Ok(())
}

struct OffsetCache {
    now_min: i64,
    offsets: HashMap<i64, i32>,
}

const OFFSET_CACHE_CAP: usize = 1024;

/// Match `tick.rs`: fixture/story/demo runs use the deterministic `app.now_ms` clock,
/// while live windows and the `app` half read live integer Unix ms from `wall_ms()`.
fn current_now_ms() -> i64 {
    cx::with_app(|app| (!app.live()).then(|| *rune::Tracked::untracked(&app.now_ms)))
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
            offsets: HashMap::new(),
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
