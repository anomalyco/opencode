//! `Office`: Word, Excel and PowerPoint files opened and laid out by the host (`crate::office`),
//! each on a thread of its own, for the Microsoft Office plugin's viewers to draw with
//! `ui.officePages` and `ui.officeSheet`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;

use opencode_plugin_runtime::bindings::{
    TypedCompleter, records::office_document as doc_keys, services::office as binding,
};
use opencode_plugin_spec as spec;
use rustc_hash::FxHashMap;

use super::{HostCtx, JsError, JsResult, Val, arg_i64, arg_val, method, spec_half};
use crate::App;
use crate::office::registry;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::plugin::Half;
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

static NEXT_OPEN_REQ: AtomicU64 = AtomicU64::new(1);
/// Request ids whose deferred cancellation callback dropped before running (for example when the
/// window closed and dropped `window_rx`), drained on the next UI-thread `PENDING_OPENS` access.
static ABANDONED_OPENS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

thread_local! {
    /// Open Office document ids owned by each plugin half VM: `doc_id -> (half_token, vm_id)`.
    static OWNED_DOCS: RefCell<FxHashMap<u64, (usize, u64)>> = RefCell::default();
    /// In-flight async `Office.OpenAsync` reads kept on the UI thread so background jobs only
    /// carry `Send` request ids while completions verify the original `Weak<Half>` and `adopted_vm`.
    static PENDING_OPENS: RefCell<FxHashMap<u64, (usize, u64, Weak<Half>)>> = RefCell::default();
}

fn drain_abandoned_opens(pending: &mut FxHashMap<u64, (usize, u64, Weak<Half>)>) {
    let stale = {
        let mut abandoned =
            ABANDONED_OPENS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if abandoned.is_empty() {
            return;
        }
        std::mem::take(&mut *abandoned)
    };
    for req_id in stale {
        pending.remove(&req_id);
    }
}

/// Completion state held until an in-flight `Office.OpenAsync` finishes or is cancelled on drop.
struct PendingOpenCleanup {
    req_id: u64,
    vm: u64,
    waker: Option<rune::Waker>,
    done: TypedCompleter<spec::OfficeFile>,
}

/// Records `req_id` in `ABANDONED_OPENS` if a deferred cancellation callback drops unrun (for
/// example on window close) without retaining `done` or `waker` in the global static mutex.
struct AbandonedOpenReq(Option<u64>);

impl AbandonedOpenReq {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for AbandonedOpenReq {
    fn drop(&mut self) {
        if let Some(req_id) = self.0.take() {
            ABANDONED_OPENS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(req_id);
        }
    }
}

/// Settles a still-live abandoned `Office.OpenAsync` with an explicit unreadable error so callers
/// never observe `Completer::drop`'s `null` value.
fn cancel_open(half: &Weak<Half>, cleanup: PendingOpenCleanup) {
    if owner_token(half, cleanup.vm, true).is_none() {
        return;
    }
    cleanup.done.resolve(answer(
        0,
        spec::OfficeSignature::Unreadable,
        Some("Office open cancelled".into()),
    ));
    if let Some(waker) = cleanup.waker {
        waker();
    }
}

/// Removes an in-flight `PENDING_OPENS` entry and settles its `OpenAsync` promise if its `app.job`
/// closure or `Apply` reply is dropped before running (for example on server removal, `401`
/// `refit`, or worker unwind).
struct PendingOpenGuard<F: Fn(crate::jobs::Apply) + Send> {
    cleanup: Option<PendingOpenCleanup>,
    ui_thread: ThreadId,
    deliver: F,
}

impl<F: Fn(crate::jobs::Apply) + Send> PendingOpenGuard<F> {
    fn disarm(mut self) -> Option<PendingOpenCleanup> {
        self.cleanup.take()
    }
}

impl<F: Fn(crate::jobs::Apply) + Send> Drop for PendingOpenGuard<F> {
    fn drop(&mut self) {
        let Some(cleanup) = self.cleanup.take() else {
            return;
        };
        if std::thread::current().id() == self.ui_thread {
            match PENDING_OPENS.try_with(|pending| {
                let Ok(mut pending) = pending.try_borrow_mut() else {
                    return None;
                };
                Some(pending.remove(&cleanup.req_id).map(|(_, _, half)| half))
            }) {
                Ok(Some(Some(half))) => {
                    cancel_open(&half, cleanup);
                    return;
                }
                Ok(Some(None)) | Err(_) => return,
                Ok(None) => {}
            }
        }
        let fallback = AbandonedOpenReq(Some(cleanup.req_id));
        (self.deliver)(Box::new(move |_: &mut App, _: &mut rune::Tx| {
            fallback.disarm();
            let half = PENDING_OPENS.with_borrow_mut(|pending| {
                drain_abandoned_opens(pending);
                pending.remove(&cleanup.req_id).map(|(_, _, half)| half)
            });
            if let Some(half) = half {
                cancel_open(&half, cleanup);
            }
        }));
    }
}

fn track_doc(token: usize, vm: u64, doc_id: u64) {
    OWNED_DOCS.with_borrow_mut(|docs| {
        docs.insert(doc_id, (token, vm));
    });
}

fn untrack_doc(doc_id: u64) {
    OWNED_DOCS.with_borrow_mut(|docs| {
        docs.remove(&doc_id);
    });
}

/// Closes every Office document opened by `half` from VMs other than `keep_vm` and cancels any
/// in-flight `Office.OpenAsync` reads from those VMs so late arrivals never leak into `REGISTRY`.
pub(crate) fn reap(half: &Half, keep_vm: Option<u64>) {
    let token = Rc::as_ptr(&half.token) as usize;
    PENDING_OPENS.with_borrow_mut(|pending| {
        drain_abandoned_opens(pending);
        pending.retain(|_, (owner_tok, owner_vm, weak)| {
            weak.strong_count() > 0 && (*owner_tok != token || Some(*owner_vm) == keep_vm)
        });
    });
    let to_close: Vec<u64> = OWNED_DOCS.with_borrow_mut(|docs| {
        let mut gone = Vec::new();
        docs.retain(|&doc_id, &mut (owner_tok, owner_vm)| {
            let remove = owner_tok == token && Some(owner_vm) != keep_vm;
            if remove {
                gone.push(doc_id);
            }
            !remove
        });
        gone
    });
    for doc_id in to_close {
        registry::close(doc_id);
    }
}

/// Returns `half`'s ownership token if `half` is still alive and `vm` is its current VM.
fn owner_token(half: &Weak<Half>, vm: u64, allow_setup: bool) -> Option<usize> {
    let half = half.upgrade()?;
    let live = half.adopted_vm.get() == Some(vm)
        || (allow_setup && half.made.borrow().as_ref().is_some_and(|(mvm, _)| *mvm == vm));
    live.then(|| Rc::as_ptr(&half.token) as usize)
}

struct OfficeHost {
    vmx: Rc<Vmx>,
}

impl binding::Service for OfficeHost {
    fn open_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        path: String,
        directory: String,
        kind: spec::OfficeKind,
        done: TypedCompleter<spec::OfficeFile>,
    ) -> JsResult<()> {
        super::require_active_server(self.vmx.half.server.as_deref(), "Office.OpenAsync")?;
        let half = Rc::downgrade(&self.vmx.half);
        let half_token = Rc::as_ptr(&self.vmx.half.token) as usize;
        let vm = self.vmx.vm.get();
        open(half, half_token, vm, path, directory, kind, done)
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(OfficeHost { vmx: vmx.clone() }))?;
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
        untrack_doc(id);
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

fn finish_open(
    half: &Weak<Half>,
    vm: u64,
    allow_setup: bool,
    kind: crate::office::Kind,
    waker: Option<rune::Waker>,
    done: TypedCompleter<spec::OfficeFile>,
    bytes: Result<Vec<u8>, (u64, String)>,
) {
    // Drop bytes and completion immediately if the requesting half/VM stopped, reloaded,
    // or went dormant while the file read was in flight so nothing leaks into `REGISTRY`.
    let Some(token) = owner_token(half, vm, allow_setup) else {
        return;
    };
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err((size, e)) => {
            return done.resolve(answer(size, spec::OfficeSignature::Unreadable, Some(e)));
        }
    };
    let size = bytes.len();
    if bytes.starts_with(ZIP) {
        if let Some(id) = registry::open(kind, bytes, size, waker, done.into_raw()) {
            track_doc(token, vm, id);
        }
    } else {
        let sig = if bytes.starts_with(COMPOUND) {
            spec::OfficeSignature::Compound
        } else {
            spec::OfficeSignature::Other
        };
        done.resolve(answer(size as u64, sig, None));
    }
}

/// `Office.OpenAsync(path, directory, kind)`: reads the file through the window's server (from
/// disk for a window without one), then opens it when it is a zip archive.
fn open(
    half: Weak<Half>,
    half_token: usize,
    vm: u64,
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
        if !app.live() {
            #[cfg(not(target_arch = "wasm32"))]
            let bytes = if half.upgrade().is_some_and(|h| h.server.is_some()) {
                Err((0, "Office.OpenAsync: remote plugin cannot access local files without a live server".into()))
            } else { match super::workspace::resolve_local_workspace_root() {
                Ok(root) => {
                    let candidate: std::borrow::Cow<'_, str> = if directory.is_empty() {
                        std::borrow::Cow::Borrowed(path.as_str())
                    } else {
                        std::borrow::Cow::Owned(std::path::Path::new(&directory).join(&path).to_string_lossy().into_owned())
                    };
                    super::workspace_fs::read_bytes_confined_limit(&root, &candidate, MAX_READ_BYTES)
                }
                Err(e) => Err((0, e)),
            } };
            #[cfg(target_arch = "wasm32")]
            let bytes: Result<Vec<u8>, (u64, String)> =
                Err((0, "Office.OpenAsync requires a live server on wasm32".into()));
            finish_open(&half, vm, true, kind, waker, done, bytes);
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
        let req_id = NEXT_OPEN_REQ.fetch_add(1, Ordering::Relaxed);
        let deliver = app.deliverer();
        PENDING_OPENS.with_borrow_mut(|pending| {
            drain_abandoned_opens(pending);
            pending.insert(req_id, (half_token, vm, half));
        });
        let guard = PendingOpenGuard {
            cleanup: Some(PendingOpenCleanup { req_id, vm, waker, done }),
            ui_thread: std::thread::current().id(),
            deliver,
        };
        app.job_async(move |srv| async move {
            let bytes = srv.get_bytes_with_limit(&url, MAX_READ_BYTES).await.map_err(|e| {
                let size = match e.kind {
                    opencode_kit::wire_error::WireKind::TooLarge { length: Some(len), .. } => len,
                    _ => 0,
                };
                (size, e.to_string())
            });
            Box::new(move |_: &mut App, _: &mut rune::Tx| {
                let Some(cleanup) = guard.disarm() else {
                    return;
                };
                let Some((_, _, half)) =
                    PENDING_OPENS.with_borrow_mut(|pending| pending.remove(&cleanup.req_id))
                else {
                    return;
                };
                finish_open(&half, cleanup.vm, false, kind, cleanup.waker, cleanup.done, bytes);
            }) as crate::jobs::Apply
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
