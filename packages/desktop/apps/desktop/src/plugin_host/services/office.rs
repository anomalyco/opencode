//! `Office`: Word, Excel and PowerPoint files opened and laid out by the host (`crate::office`),
//! each on a thread of its own, for the Microsoft Office plugin's viewers to draw with
//! `ui.officePages` and `ui.officeSheet`.

use std::rc::Rc;

use super::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_i64, arg_str, arg_val, async_method,
    map, method,
};
use crate::App;
use crate::office::registry;
use crate::plugin_host::cx::{self, Dep};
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

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    async_method(ctx, obj, "OpenAsync", open)?;
    method(ctx, obj, "Version", |ctx, args| {
        let id = document_id(ctx, arg_val(args, 0))?;
        cx::read(Dep::Office(id));
        Ok(Val::num(registry::version(id) as f64))
    });
    let plugin = vmx.half.id.clone();
    method(ctx, obj, "SetSheet", move |ctx, args| {
        let id = document_id(ctx, arg_val(args, 0))?;
        let index = arg_i64(args, 1)?;
        registry::set_sheet(id, usize::try_from(index.saturating_sub(1)).unwrap_or(0));
        cx::ask(&plugin, cx::Request::Redraw);
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Sheet", |ctx, args| {
        let id = document_id(ctx, arg_val(args, 0))?;
        cx::read(Dep::Office(id));
        Ok(Val::from(registry::sheet(id) as i64 + 1))
    });
    method(ctx, obj, "Close", |ctx, args| {
        let id = document_id(ctx, arg_val(args, 0))?;
        registry::close(id);
        Ok(Val::UNDEFINED)
    });
    Ok(())
}

/// An `OfficeDocument` record's id.
pub fn document_id(ctx: &mut HostCtx<'_>, doc: Val) -> JsResult<u64> {
    if !ctx.is_object(doc) {
        return Err(JsError::runtime("not an OfficeDocument"));
    }
    let k_id = ctx.key("id");
    ctx.obj_get_f64(doc, k_id)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as u64)
        .ok_or_else(|| JsError::runtime("not an OfficeDocument"))
}

/// `Office.OpenAsync(path, directory, kind)`: reads the file through the window's server (from
/// disk for a window without one), then opens it when it is a zip archive.
fn open(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let path = arg_str(ctx, args, 0)?;
    let directory = arg_str(ctx, args, 1)?;
    let kind = arg_str(ctx, args, 2)?;
    let kind = match kind.as_str() {
        "docx" => crate::office::Kind::Document,
        "xlsx" => crate::office::Kind::Spreadsheet,
        "pptx" => crate::office::Kind::Presentation,
        other => return Err(JsError::runtime(format!("unknown OfficeKind {other:?}"))),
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
                done.complete(answer(
                    size as u64,
                    if bytes.starts_with(COMPOUND) { "compound" } else { "other" },
                    None,
                ));
            }
        };
        if !app.live() {
            #[cfg(not(target_arch = "wasm32"))]
            let bytes = match super::workspace::resolve_local_workspace_root() {
                Ok(root) => {
                    let candidate = if directory.is_empty() {
                        path.clone()
                    } else {
                        std::path::Path::new(&directory).join(&path).to_string_lossy().into_owned()
                    };
                    super::workspace_fs::read_bytes_confined_limit(&root, &candidate, MAX_READ_BYTES)
                }
                Err(e) => Err((0, e)),
            };
            #[cfg(target_arch = "wasm32")]
            let bytes: Result<Vec<u8>, (u64, String)> =
                Err((0, "Office.OpenAsync requires a live server on wasm32".into()));
            opened(bytes);
            return;
        }
        let (loc, rel) = scoped_read(&path, &directory);
        let url = format!(
            "/api/fs/read/{}?location%5Bdirectory%5D={}",
            crate::review::data::encode_fs_path(&rel),
            crate::switcher::encode(&loc)
        );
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
    .ok_or_else(|| JsError::runtime("Office.OpenAsync needs a window"))?;
    Ok(())
}

fn answer(size: u64, signature: &str, error: Option<&str>) -> Data {
    map([
        ("size", Data::Integer(i64::try_from(size).unwrap_or(i64::MAX))),
        ("signature", Data::String(signature.to_owned())),
        ("error", error.map_or(Data::Nil, |e| Data::String(e.to_owned()))),
    ])
}

/// Resolves `(location_directory, relative_path)` for `/api/fs/read/*`, stripping `directory`
/// case-insensitively on Windows paths and re-scoping outside-workspace absolute paths to their
/// own parent folder (`packages/app/src/workspaces/files/model.tsx:169-175`,
/// `features/files/src/data.rs:97-102`).
fn scoped_read(path: &str, directory: &str) -> (String, String) {
    if let Some(rel) = opencode_kit::path::strip_dir(path, directory) {
        return (directory.to_owned(), rel.replace('\\', "/"));
    }
    if opencode_kit::path::is_absolute(path) {
        let folder = opencode_kit::path::parent(path);
        let loc = if folder.is_empty() { "/" } else { folder };
        return (loc.to_owned(), opencode_kit::path::basename(path).to_owned());
    }
    (directory.to_owned(), path.replace('\\', "/"))
}
