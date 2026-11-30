//! `Office`: Word, Excel and PowerPoint files opened and laid out by the host (`crate::office`),
//! each on a thread of its own, for the Microsoft Office plugin's viewers to draw with
//! `ui.officePages` and `ui.officeSheet`.

use std::rc::Rc;

use mlua::{Lua, MultiValue, Table};
use rune_luau::{Completer, Data, Host};

use super::{async_method, map, method};
use crate::App;
use crate::office::registry;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::plugin::Half;
use crate::plugin_host::vm::Vmx;

/// Every Office Open XML file is a zip archive.
const ZIP: &[u8] = &[0x50, 0x4b, 0x03, 0x04];
/// A Compound File: an encrypted Office file, or one saved in the binary .doc, .xls or .ppt formats.
const COMPOUND: &[u8] = &[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];
/// Maximum Office file read size (`256 MiB` native, matching `office_protocol::MAX_BIN_BYTES` and
/// official `packages/app/src/workspaces/files/artifact.ts` `MAX_MEDIA_BYTES`; `64 MiB` on wasm32
/// to match `ureq-web`'s bounded browser body budget).
#[cfg(not(target_arch = "wasm32"))]
const MAX_READ_BYTES: u64 = crate::office::MAX_BYTES as u64;
#[cfg(target_arch = "wasm32")]
const MAX_READ_BYTES: u64 = 64 << 20;

pub fn build(lua: &Lua, vmx: &Rc<Vmx>, t: &Table) -> mlua::Result<()> {
    async_method(lua, vmx, t, "OpenAsync", "Office.OpenAsync")?;
    method(lua, t, "Version", |_, doc: Table| {
        let id = document_id(&doc)?;
        cx::read(Dep::Office(id));
        Ok(registry::version(id) as f64)
    })?;
    let plugin = vmx.half.id.clone();
    method(lua, t, "SetSheet", move |_, (doc, index): (Table, i64)| {
        registry::set_sheet(document_id(&doc)?, usize::try_from(index - 1).unwrap_or(0));
        cx::ask(&plugin, cx::Request::Redraw);
        Ok(())
    })?;
    method(lua, t, "Sheet", |_, doc: Table| {
        let id = document_id(&doc)?;
        cx::read(Dep::Office(id));
        Ok(registry::sheet(id) as i64 + 1)
    })?;
    method(lua, t, "Close", |_, doc: Table| {
        registry::close(document_id(&doc)?);
        Ok(())
    })
}

pub fn asyncs(host: &Host<'_>, t: &Table, _half: &Rc<Half>) -> mlua::Result<()> {
    t.raw_set("Office.OpenAsync", host.async_function("Office:OpenAsync", open)?)
}

/// An `OfficeDocument` record's id.
pub fn document_id(doc: &Table) -> mlua::Result<u64> {
    doc.raw_get::<Option<i64>>("id")?.and_then(|id| u64::try_from(id).ok()).ok_or_else(|| mlua::Error::runtime("not an OfficeDocument"))
}

/// `Office:OpenAsync(path, directory, kind)`: reads the file through the window's server (from
/// disk for a window without one), then opens it when it is a zip archive.
fn open(lua: &Lua, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (path, directory, kind): (String, String, String) = mlua::FromLuaMulti::from_lua_multi(a, lua)?;
    let kind = match kind.as_str() {
        "docx" => crate::office::Kind::Document,
        "xlsx" => crate::office::Kind::Spreadsheet,
        "pptx" => crate::office::Kind::Presentation,
        other => return Err(mlua::Error::runtime(format!("unknown OfficeKind {other:?}"))),
    };
    cx::with_app(|app| {
        let waker = (*app.waker).clone();
        let opened = move |bytes: Result<Vec<u8>, (u64, String)>| {
            let bytes = match bytes {
                Ok(bytes) => bytes,
                Err((size, e)) => return done.complete(answer(size, "unreadable", Some(&e))),
            };
            let size = bytes.len();
            if bytes.starts_with(ZIP) {
                registry::open(kind, bytes, size, waker, done);
            } else {
                done.complete(answer(size as u64, if bytes.starts_with(COMPOUND) { "compound" } else { "other" }, None));
            }
        };
        if !app.live() {
            let file = std::path::Path::new(&directory).join(&path);
            let bytes = match std::fs::metadata(&file) {
                Ok(meta) if meta.len() > MAX_READ_BYTES => Err((meta.len(), format!("{}: file exceeds {MAX_READ_BYTES} bytes", file.display()))),
                _ => std::fs::read(&file).map_err(|e| (0, format!("{}: {e}", file.display()))),
            };
            opened(bytes);
            return;
        }
        let url = format!("/api/fs/read/{}?location%5Bdirectory%5D={}", crate::review::data::encode_fs_path(&relative(&path, &directory)), crate::switcher::encode(&directory));
        app.job(move |srv| {
            let bytes = srv.get_bytes_with_limit(&url, MAX_READ_BYTES).map_err(|e| {
                let size = match e.kind {
                    opencode_kit::wire_error::WireKind::TooLarge { length: Some(len), .. } => len,
                    _ => 0,
                };
                (size, e.to_string())
            });
            Box::new(move |_: &mut App, _: &mut rune::Tx| opened(bytes)) as crate::jobs::Apply
        });
    })
    .ok_or_else(|| mlua::Error::runtime("Office:OpenAsync needs a window"))?;
    Ok(())
}

fn answer(size: u64, signature: &str, error: Option<&str>) -> Data {
    map([
        ("size", Data::Integer(i64::try_from(size).unwrap_or(i64::MAX))),
        ("signature", Data::String(signature.to_owned())),
        ("error", error.map_or(Data::Nil, |e| Data::String(e.to_owned()))),
    ])
}

/// `path` under `directory` with forward slashes, as the server's file routes take it.
fn relative(path: &str, directory: &str) -> String {
    let (path, directory) = (path.replace('\\', "/"), directory.replace('\\', "/"));
    path.strip_prefix(directory.trim_end_matches('/')).filter(|r| r.starts_with('/')).map_or(path.clone(), |r| r.trim_start_matches('/').to_owned())
}
