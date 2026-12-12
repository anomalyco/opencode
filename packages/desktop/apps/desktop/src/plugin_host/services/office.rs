//! `Office`: Word, Excel and PowerPoint files opened and laid out by the host (`crate::office`),
//! each on a thread of its own, for the Microsoft Office plugin's viewers to draw with
//! `ui.officePages` and `ui.officeSheet`.

use std::rc::Rc;

use opencode_plugin_runtime::bindings::{
    TypedCompleter, records::office_document as doc_keys, services::office as binding,
};
use opencode_plugin_spec as spec;

use super::{HostCtx, JsError, JsResult, Val, arg_i64, arg_val, method, spec_half};
use crate::App;
use crate::office::registry;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::vm::Vmx;

/// Every Office Open XML file is a zip archive.
const ZIP: &[u8] = &[0x50, 0x4b, 0x03, 0x04];
/// A Compound File: an encrypted Office file, or one saved in the binary .doc, .xls or .ppt formats.
const COMPOUND: &[u8] = &[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];
/// Maximum Office file read size (`512 MiB` native, matching `office_protocol::MAX_BIN_BYTES`;
/// `64 MiB` on wasm32 to match `ureq-web`'s bounded browser body budget).
#[cfg(not(target_arch = "wasm32"))]
const MAX_READ_BYTES: u64 = crate::office::MAX_BYTES as u64;
#[cfg(target_arch = "wasm32")]
const MAX_READ_BYTES: u64 = 64 << 20;

struct OfficeHost;

impl binding::Service for OfficeHost {
    fn open_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: String,
        directory: String,
        kind: spec::OfficeKind,
        done: TypedCompleter<spec::OfficeFile>,
    ) -> JsResult<()> {
        open(path, directory, kind, done)
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(OfficeHost))?;
    // Handwritten opt-outs (`rust: false`): read only `document.id` via static `KEY_ID` to avoid
    // allocating `sheets: Vec<String>` via `Data::from_val` on render frames and preserve the
    // `"not an OfficeDocument"` error.
    method(ctx, obj, binding::KEY_VERSION.as_str(), |ctx, args| {
        let id = document_id(ctx, arg_val(args, 0))?;
        cx::read(Dep::Office(id));
        Ok(Val::num(registry::version(id) as f64))
    });
    let plugin = vmx.half.id.clone();
    method(ctx, obj, binding::KEY_SET_SHEET.as_str(), move |ctx, args| {
        let id = document_id(ctx, arg_val(args, 0))?;
        let index = arg_i64(args, 1)?;
        registry::set_sheet(id, usize::try_from(index.saturating_sub(1)).unwrap_or(0));
        cx::ask(&plugin, cx::Request::Redraw);
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, binding::KEY_SHEET.as_str(), |ctx, args| {
        let id = document_id(ctx, arg_val(args, 0))?;
        cx::read(Dep::Office(id));
        Ok(Val::from(registry::sheet(id) as i64 + 1))
    });
    method(ctx, obj, binding::KEY_CLOSE.as_str(), |ctx, args| {
        let id = document_id(ctx, arg_val(args, 0))?;
        registry::close(id);
        Ok(Val::UNDEFINED)
    });
    Ok(())
}

/// An `OfficeDocument` record's id.
pub fn document_id(ctx: &HostCtx<'_>, doc: Val) -> JsResult<u64> {
    if !ctx.is_object(doc) {
        return Err(JsError::runtime("not an OfficeDocument"));
    }
    ctx.obj_get_f64(doc, doc_keys::KEY_ID)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as u64)
        .ok_or_else(|| JsError::runtime("not an OfficeDocument"))
}

/// `Office.OpenAsync(path, directory, kind)`: reads the file through the window's server (from
/// disk for a window without one), then opens it when it is a zip archive.
fn open(
    path: String,
    directory: String,
    kind: spec::OfficeKind,
    done: TypedCompleter<spec::OfficeFile>,
) -> JsResult<()> {
    let kind = match kind {
        spec::OfficeKind::Docx => crate::office::Kind::Document,
        spec::OfficeKind::Xlsx => crate::office::Kind::Spreadsheet,
        spec::OfficeKind::Pptx => crate::office::Kind::Presentation,
    };
    cx::with_app(|app| {
        let waker = (*app.waker).clone();
        let opened = move |bytes: Result<Vec<u8>, (u64, String)>| {
            let bytes = match bytes {
                Ok(bytes) => bytes,
                Err((size, e)) => {
                    return done.resolve(answer(size, spec::OfficeSignature::Unreadable, Some(e)));
                }
            };
            let size = bytes.len();
            if bytes.starts_with(ZIP) {
                registry::open(kind, bytes, size, waker, done.into_raw());
            } else {
                let sig = if bytes.starts_with(COMPOUND) {
                    spec::OfficeSignature::Compound
                } else {
                    spec::OfficeSignature::Other
                };
                done.resolve(answer(size as u64, sig, None));
            }
        };
        if !app.live() {
            #[cfg(not(target_arch = "wasm32"))]
            let bytes = match super::workspace::resolve_local_workspace_root() {
                Ok(root) => {
                    let candidate: std::borrow::Cow<'_, str> = if directory.is_empty() {
                        std::borrow::Cow::Borrowed(path.as_str())
                    } else {
                        std::borrow::Cow::Owned(std::path::Path::new(&directory).join(&path).to_string_lossy().into_owned())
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
        let url = if opencode_kit::machine_path::is_machine_path(&path) {
            opencode_kit::client::machine_file_route(&path)
        } else {
            let (loc, rel) = scoped_read(&path, &directory);
            format!(
                "/api/fs/read/{}?location%5Bdirectory%5D={}",
                crate::review::data::encode_fs_path(&rel),
                crate::switcher::encode(&loc)
            )
        };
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

fn answer(size: u64, signature: spec::OfficeSignature, error: Option<String>) -> spec::OfficeFile {
    spec::OfficeFile {
        size: i64::try_from(size).unwrap_or(i64::MAX),
        signature,
        document: None,
        error,
    }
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
