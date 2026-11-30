//! App (the running app's facts) and System (the clipboard, the browser, the file manager and
//! the clock).

use std::rc::Rc;

use mlua::{Lua, Table};
use rune_luau::Host;

use super::{async_method, lazy_signals, method, with_app};
use crate::plugin_host::cx::{self, Request};
use crate::plugin_host::plugin::Half;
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
    if name == "App" {
        t.raw_set("Version", crate::updater::build_version())?;
        t.raw_set("Channel", channel().as_str())?;
        t.raw_set("Commit", crate::updater::build_commit())?;
        t.raw_set("Platform", if cfg!(target_os = "windows") { "windows" } else if cfg!(target_os = "macos") { "macos" } else { "linux" })?;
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
        return lazy_signals(lua, vmx, t, "App", &["LocaleChanged", "ReducedMotionChanged"]);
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
    method(lua, t, "Reveal", move |_, path: String| {
        cx::ask(&p, Request::Reveal(path));
        Ok(())
    })?;
    method(lua, t, "Now", |_, ()| {
        cx::read(cx::Dep::Now);
        with_app("System:Now", |app| Ok(*app.now_ms as f64))
    })?;
    method(lua, t, "UtcOffset", |_, ms: f64| Ok(f64::from(rune::LocalTime::at(ms as i64).offset)))?;
    method(lua, t, "FreePort", |_, ()| Ok(std::net::TcpListener::bind("127.0.0.1:0").ok().and_then(|l| l.local_addr().ok()).map(|a| a.port())))?;
    method(lua, t, "RandomId", |_, ()| Ok(opencode_plugin_runtime::luau::random_id()))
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
