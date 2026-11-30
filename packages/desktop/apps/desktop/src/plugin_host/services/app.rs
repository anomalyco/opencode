//! App (the running app's facts, lifecycle signals, options, CLI, badge, dirs) and System
//! (the clipboard, the browser, the file manager, OS default path opening, and the clock).

use std::rc::Rc;

use mlua::{Lua, Table};
use rune_luau::Host;

use super::{app_meta, async_method, json_to_lua, lazy_signals, method, with_app};
use crate::plugin_host::cx::{self, Request};
use crate::plugin_host::plugin::{Half, Kind};
use crate::plugin_host::vm::Vmx;

pub(crate) fn channel() -> opencode_plugin_spec::Channel {
    use opencode_plugin_spec::Channel;
    match crate::updater::build_channel() {
        "stable" | "prod" | "latest" => Channel::Prod,
        "beta" => Channel::Beta,
        "dev" => Channel::Dev,
        _ => Channel::Local,
    }
}

pub fn build(lua: &Lua, vmx: &Rc<Vmx>, name: &str, t: &Table) -> mlua::Result<()> {
    let p = vmx.half.id.clone();
    let is_window = vmx.half.kind == Kind::Window;
    if name == "App" {
        t.raw_set("Version", crate::updater::build_version())?;
        t.raw_set("Channel", channel().as_str())?;
        t.raw_set("Commit", crate::updater::build_commit())?;
        t.raw_set(
            "Platform",
            if cfg!(target_arch = "wasm32") {
                "web"
            } else if cfg!(target_os = "windows") {
                "windows"
            } else if cfg!(target_os = "macos") {
                "macos"
            } else {
                "linux"
            },
        )?;
        method(lua, t, "Locale", |_, ()| {
            cx::read(cx::Dep::Locale);
            Ok(opencode_i18n::locale().id())
        })?;
        method(lua, t, "Arg", |_, name: String| Ok(crate::arg(&format!("--{name}"))))?;
        method(lua, t, "LogsDir", |_, ()| Ok(crate::dirs::data().map(|d| d.join("logs").display().to_string())))?;
        method(lua, t, "DownloadsDir", |_, ()| Ok(crate::dirs::downloads().map(|d| d.display().to_string())))?;
        method(lua, t, "ReducedMotion", |_, ()| {
            cx::read(cx::Dep::ReducedMotion);
            Ok(cx::with_app(|app| *app.appearance_state.reduced_motion).unwrap_or_else(crate::appearance::reduced_motion_global))
        })?;
        let announce_plugin = p.clone();
        method(lua, t, "Announce", move |_, (message, politeness): (String, Option<String>)| {
            let level = match politeness.as_deref() {
                None => opencode_plugin_spec::AnnouncePoliteness::Polite,
                Some(raw) => opencode_plugin_spec::AnnouncePoliteness::parse(raw)
                    .ok_or_else(|| mlua::Error::runtime(format!("App:Announce: invalid politeness {raw:?}")))?,
            };
            let trimmed = message.trim();
            if !trimmed.is_empty() {
                let capped: String = trimmed.chars().take(512).collect();
                let assertive = level == opencode_plugin_spec::AnnouncePoliteness::Assertive;
                cx::ask(&announce_plugin, Request::Announce { message: capped, assertive });
            }
            Ok(())
        })?;
        method(lua, t, "CliCommand", |lua, ()| {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let Some(mut argv) = crate::servers::sidecar::cached_cli_command() else {
                    return Ok(mlua::Value::Nil);
                };
                if argv.is_empty() {
                    return Ok(mlua::Value::Nil);
                }
                let program = argv.remove(0);
                let out = lua.create_table()?;
                out.raw_set("program", program)?;
                let args = lua.create_table_with_capacity(argv.len(), 0)?;
                for a in argv {
                    args.raw_push(a)?;
                }
                out.raw_set("args", args)?;
                Ok(mlua::Value::Table(out))
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = lua;
                Ok(mlua::Value::Nil)
            }
        })?;
        method(lua, t, "HostWindowCount", move |_, ()| {
            cx::read(cx::Dep::HostWindowCount);
            let n = crate::windows::host_window_count();
            let count = if n == 0 && cx::with_app(|_| ()).is_some() { 1 } else { n };
            Ok(count as i64)
        })?;
        let pid_opts = p.clone();
        method(lua, t, "PluginOptions", move |lua, ()| {
            let val = app_meta::plugin_options(&pid_opts);
            json_to_lua(lua, &val)
        })?;
        let pid_data = p.clone();
        method(lua, t, "PluginDataDir", move |_, ()| {
            Ok(app_meta::plugin_data_dir(&pid_data).unwrap_or_default())
        })?;
        let pid_tmp = p.clone();
        method(lua, t, "TempDir", move |_, ()| {
            Ok(app_meta::plugin_temp_dir(&pid_tmp).unwrap_or_default())
        })?;
        let badge_token = Rc::as_ptr(&vmx.half.token) as usize;
        let badge_vm = vmx.vm.clone();
        let badge_plugin = p.clone();
        method(lua, t, "SetBadge", move |_, count: Option<i64>| {
            app_meta::set_plugin_badge(badge_token, badge_vm.get(), badge_plugin.clone(), count);
            Ok(())
        })?;
        let sigs: &'static [&'static str] = if is_window {
            &["LocaleChanged", "ReducedMotionChanged", "HostWindowClosed", "VisibilityChanged"]
        } else {
            &["LocaleChanged", "ReducedMotionChanged", "BeforeQuit", "HostWindowClosed"]
        };
        return lazy_signals(lua, vmx, t, "App", sigs);
    }
    let q = p.clone();
    method(lua, t, "CopyText", move |_, text: String| {
        cx::ask(&q, Request::CopyText(text));
        Ok(())
    })?;
    async_method(lua, vmx, t, "ClipboardImageAsync", "System.ClipboardImageAsync")?;
    let q = p.clone();
    method(lua, t, "OpenExternal", move |_, url: String| {
        cx::ask(&q, Request::OpenExternal(url));
        Ok(())
    })?;
    let q = p.clone();
    method(lua, t, "Reveal", move |_, path: String| {
        cx::ask(&q, Request::Reveal(path));
        Ok(())
    })?;
    let pid_open = p.clone();
    method(lua, t, "OpenPath", move |_, path: String| Ok(open_confined_path(&pid_open, &path)))?;
    method(lua, t, "Now", |_, ()| {
        cx::read(cx::Dep::Now);
        with_app("System:Now", |app| Ok(*app.now_ms as f64))
    })?;
    method(lua, t, "UtcOffset", |_, ms: f64| Ok(f64::from(rune::LocalTime::at(ms as i64).offset)))?;
    method(lua, t, "FreePort", |_, ()| {
        Ok(std::net::TcpListener::bind("127.0.0.1:0").ok().and_then(|l| l.local_addr().ok()).map(|a| a.port()))
    })?;
    method(lua, t, "RandomId", |_, ()| Ok(opencode_plugin_runtime::luau::random_id()))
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

pub fn asyncs(host: &Host<'_>, t: &Table, half: &Rc<Half>) -> mlua::Result<()> {
    let half = half.clone();
    t.raw_set(
        "System.ClipboardImageAsync",
        host.async_function("System:ClipboardImageAsync", move |_, _, done| {
            if cx::with_app(|_| ()).is_none() {
                return Err(mlua::Error::runtime("System:ClipboardImageAsync needs a window"));
            }
            cx::ask(&half.id, Request::ReadClipboardImage { done });
            Ok(())
        })?,
    )
}
