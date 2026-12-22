//! Browser `WebAssembly` loader and per-session instance host for lazy `terminal.wasm`.
//!
//! Fetches `terminal.wasm` anchored to `app.js`'s `import.meta.url` with `?v=<build>` read from
//! `<script id="page">`, validates `Content-Type`, bounded size, `\0asm` header, exact required
//! exports, and zero host imports directly on the JS heap before compiling (avoiding the transient
//! JS -> Rust `Vec<u8>` -> JS round-trip), and instantiates one fresh `WebAssembly.Instance` per
//! `WasmVtCore` so closing a terminal drops the `WebAssembly.Instance` references and lets the
//! browser reclaim its linear memory.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};

use js_sys::{Function, Object, Promise, Reflect, WebAssembly};
use rune_core::web_promise::{JsFuture, spawn_local};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use web_sys::{AbortController, Url, Window};

use super::state::{
    ALL_EXPORTS_MASK, LoadStatus, MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleEffect, ModuleEvent,
    ModuleMachine, TERMINAL_WASM_FILE, required_export_bit,
};
use super::wire::MAX_WIRE_BYTES;
use crate::inbox::SocketWait;

/// Timeout for fetching and streaming `terminal.wasm` (30 s).
const FETCH_TIMEOUT_MS: i32 = 30_000;
/// Fixed capacity of the lazily allocated, per-instance reusable guest input staging slab.
const GUEST_SCRATCH_CAP: u32 = 64 * 1024;

#[wasm_bindgen]
extern "C" {
    /// URL of `app.js`, beside which `scripts/web.ps1` stages `terminal.wasm`.
    #[wasm_bindgen(thread_local_v2, js_namespace = ["import", "meta"], js_name = url)]
    static MODULE_URL: String;
}

// Thin, stateless JS bridge: all loader/timeout lifecycle stays in Rust (`ModuleMachine`,
// `FetchTimeoutGuard`). `fetchWasmBytes` reads the bounded response directly on the JS heap
// (zero-copy for single-chunk streams) and returns an opaque `Uint8Array` so Rust can drop
// `FetchTimeoutGuard` before calling `compileWasmBytes`. The `call*`, `writeGuest`,
// `resolveOutPtr`, and `readGuest` wrappers pass primitive Wasm scalars without per-argument
// `JsValue` boxing and re-read `memory.buffer` on every access across `memory.grow`.
#[wasm_bindgen(inline_js = r#"
function cancelQuiet(target) {
  if (!target || typeof target.cancel !== 'function') return;
  try {
    const p = target.cancel();
    if (p && typeof p.catch === 'function') p.catch(() => {});
  } catch {}
}
function releaseQuiet(reader) { try { reader.releaseLock(); } catch {} }
function isHtmlMime(headers) {
  let raw;
  try { raw = headers.get('content-type'); } catch { return false; }
  if (raw === null) return false;
  const semi = raw.indexOf(';');
  const mime = (semi < 0 ? raw : raw.slice(0, semi)).trim().toLowerCase();
  return mime === 'text/html' || mime === 'application/xhtml+xml';
}
function exceedsDeclaredLength(headers, maxBytes) {
  let raw;
  try { raw = headers.get('content-length'); } catch { return false; }
  if (raw === null) return false;
  const limit = BigInt(maxBytes);
  const parts = raw.split(',');
  for (let i = 0; i < parts.length; i++) {
    const s = parts[i].trim();
    if (!/^\+?[0-9]+$/.test(s)) continue;
    const val = BigInt(s);
    if (val <= 18446744073709551615n && val > limit) return true;
  }
  return false;
}
async function readResponseBounded(response, maxBytes, controller) {
  const signal = controller ? controller.signal : undefined;
  if (signal && signal.aborted) {
    cancelQuiet(response.body);
    return null;
  }
  const body = response.body;
  if (!body) {
    let buf;
    try { buf = await response.arrayBuffer(); } catch { return null; }
    if ((signal && signal.aborted) || !(buf instanceof ArrayBuffer) || buf.byteLength > maxBytes) return null;
    return new Uint8Array(buf);
  }
  let reader;
  try { reader = body.getReader(); } catch { return null; }
  const onAbort = () => cancelQuiet(reader);
  if (signal) signal.addEventListener('abort', onAbort, { once: true });
  const chunks = [];
  let total = 0;
  try {
    for (;;) {
      if (signal && signal.aborted) return null;
      const step = await reader.read();
      if (signal && signal.aborted) return null;
      if (step && step.done) break;
      const value = step ? step.value : undefined;
      if (value === undefined || value === null) continue;
      if (!(value instanceof Uint8Array)) throw new Error('non-bytes');
      const n = value.byteLength;
      if (n === 0) continue;
      if (n > maxBytes - total) {
        if (controller) controller.abort();
        throw new Error('overflow');
      }
      total += n;
      chunks.push(value);
    }
  } catch {
    if (!(signal && signal.aborted)) cancelQuiet(reader);
    return null;
  } finally {
    if (signal) signal.removeEventListener('abort', onAbort);
    releaseQuiet(reader);
  }
  if (chunks.length === 0) return new Uint8Array(0);
  if (chunks.length === 1) return chunks[0];
  const out = new Uint8Array(total);
  let at = 0;
  for (let i = 0; i < chunks.length; i++) {
    out.set(chunks[i], at);
    at += chunks[i].byteLength;
  }
  return out;
}
export async function fetchWasmBytes(url, minBytes, maxBytes, controller) {
  const signal = controller ? controller.signal : undefined;
  if (signal && signal.aborted) return null;
  const init = signal ? { method: 'GET', mode: 'cors', signal } : { method: 'GET', mode: 'cors' };
  let response;
  try { response = await fetch(url, init); } catch { return null; }
  if (signal && signal.aborted) { cancelQuiet(response.body); return null; }
  if (!response.ok) { cancelQuiet(response.body); return null; }
  if (isHtmlMime(response.headers) || exceedsDeclaredLength(response.headers, maxBytes)) {
    if (controller) controller.abort();
    cancelQuiet(response.body);
    return null;
  }
  const bytes = await readResponseBounded(response, maxBytes, controller);
  if (
    !bytes ||
    bytes.byteLength < minBytes ||
    bytes.byteLength < 4 ||
    bytes[0] !== 0x00 ||
    bytes[1] !== 0x61 ||
    bytes[2] !== 0x73 ||
    bytes[3] !== 0x6d
  ) return null;
  return bytes;
}
export async function compileWasmBytes(bytes) {
  try { return await WebAssembly.compile(bytes); } catch { return null; }
}
export function writeGuest(memory, ptr, src) {
  const buf = memory.buffer;
  const p = ptr >>> 0;
  const n = src.byteLength;
  if (p > buf.byteLength || n > buf.byteLength - p) return false;
  new Uint8Array(buf, p, n).set(src);
  return true;
}
export function resolveOutPtr(memory, outPtrFn, len) {
  let raw;
  try { raw = outPtrFn(); } catch { return -1; }
  if ((raw | 0) !== raw) return -1;
  const buf = memory.buffer;
  const p = raw >>> 0;
  const n = len >>> 0;
  return p > buf.byteLength || n > buf.byteLength - p ? -1 : p;
}
export function readGuest(memory, ptr, dst) {
  const buf = memory.buffer;
  const p = ptr >>> 0;
  const n = dst.byteLength;
  if (p > buf.byteLength || n > buf.byteLength - p) return false;
  dst.set(new Uint8Array(buf, p, n));
  return true;
}
export function call0I32(f) { try { const n = f(); return (n | 0) === n ? n : NaN; } catch { return NaN; } }
export function call1I32(f, a0) { try { const n = f(a0); return (n | 0) === n ? n : NaN; } catch { return NaN; } }
export function call2I32(f, a0, a1) { try { const n = f(a0, a1); return (n | 0) === n ? n : NaN; } catch { return NaN; } }
export function call3F64I32(f, a0, a1, a2) { try { const n = f(a0, a1, a2); return (n | 0) === n ? n : NaN; } catch { return NaN; } }
export function callVoid0(f) { try { f(); return true; } catch { return false; } }
export function callVoid1(f, a0) { try { f(a0); return true; } catch { return false; } }
export function callVoid2(f, a0, a1) { try { f(a0, a1); return true; } catch { return false; } }
export function callVoid3(f, a0, a1, a2) { try { f(a0, a1, a2); return true; } catch { return false; } }
export function callVoid4(f, a0, a1, a2, a3) { try { f(a0, a1, a2, a3); return true; } catch { return false; } }
"#)]
extern "C" {
    #[wasm_bindgen(js_name = fetchWasmBytes)]
    fn fetch_wasm_bytes(url: &str, min_bytes: u32, max_bytes: u32, controller: Option<&AbortController>) -> Promise;
    #[wasm_bindgen(js_name = compileWasmBytes)]
    fn compile_wasm_bytes(bytes: &JsValue) -> Promise;
    #[wasm_bindgen(js_name = writeGuest)]
    fn write_guest_js(memory: &WebAssembly::Memory, ptr: u32, src: &[u8]) -> bool;
    #[wasm_bindgen(js_name = resolveOutPtr)]
    fn resolve_out_ptr_js(memory: &WebAssembly::Memory, out_ptr: &Function, len: u32) -> f64;
    #[wasm_bindgen(js_name = readGuest)]
    fn read_guest_js(memory: &WebAssembly::Memory, ptr: u32, dst: &mut [u8]) -> bool;
    #[wasm_bindgen(js_name = call0I32)]
    fn call0_i32_js(f: &Function) -> f64;
    #[wasm_bindgen(js_name = call1I32)]
    fn call1_i32_js(f: &Function, a0: u32) -> f64;
    #[wasm_bindgen(js_name = call2I32)]
    fn call2_i32_js(f: &Function, a0: u32, a1: u32) -> f64;
    #[wasm_bindgen(js_name = call3F64I32)]
    fn call3_f64_i32_js(f: &Function, a0: u32, a1: u32, a2: f64) -> f64;
    #[wasm_bindgen(js_name = callVoid0)]
    fn call_void0_js(f: &Function) -> bool;
    #[wasm_bindgen(js_name = callVoid1)]
    fn call_void1_js(f: &Function, a0: u32) -> bool;
    #[wasm_bindgen(js_name = callVoid2)]
    fn call_void2_js(f: &Function, a0: u32, a1: u32) -> bool;
    #[wasm_bindgen(js_name = callVoid3)]
    fn call_void3_js(f: &Function, a0: u32, a1: u32, a2: u32) -> bool;
    #[wasm_bindgen(js_name = callVoid4)]
    fn call_void4_js(f: &Function, a0: u32, a1: u32, a2: u32, a3: u32) -> bool;
}

thread_local! {
    static LOADER: RefCell<ModuleMachine<WebAssembly::Module>> = const { RefCell::new(ModuleMachine::new()) };
    static WAITERS: RefCell<Vec<Weak<SocketWait>>> = const { RefCell::new(Vec::new()) };
    static LIVE_GUEST_SCRATCH_BYTES: Cell<usize> = const { Cell::new(0) };
}

fn record_scratch_alloc() {
    LIVE_GUEST_SCRATCH_BYTES.with(|c| c.set(c.get().saturating_add(GUEST_SCRATCH_CAP as usize)));
}

fn record_scratch_free() {
    LIVE_GUEST_SCRATCH_BYTES.with(|c| c.set(c.get().saturating_sub(GUEST_SCRATCH_CAP as usize)));
}

/// Total bytes held in live per-instance 64 KiB `terminal.wasm` guest scratch slabs.
pub(crate) fn total_guest_scratch_bytes() -> usize {
    LIVE_GUEST_SCRATCH_BYTES.with(Cell::get)
}

/// Starts fetching `terminal.wasm` if unloaded or previously failed (explicit user/session retry),
/// subscribes `wait` when loading is in flight, and returns the current [`LoadStatus`].
pub(crate) fn ensure_loaded(wait: &Arc<SocketWait>) -> LoadStatus {
    let (effect, current) = LOADER.with(|cell| {
        let mut machine = cell.borrow_mut();
        let effect = machine.step(ModuleEvent::Request);
        (effect, machine.status())
    });
    if current == LoadStatus::Loading {
        register_waiter(wait);
    }
    if let Some(effect) = effect {
        run_effect(effect);
    }
    current
}

/// Returns the current load status without starting a fetch or retrying a failure.
pub(crate) fn status() -> LoadStatus {
    LOADER.with(|cell| cell.borrow().status())
}

/// Registers `wait` to be notified when an in-flight load finishes, without triggering a retry.
pub(crate) fn subscribe(wait: &Arc<SocketWait>) {
    if status() == LoadStatus::Loading {
        register_waiter(wait);
    }
}

fn register_waiter(wait: &Arc<SocketWait>) {
    WAITERS.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|w| w.strong_count() > 0);
        if !list.iter().any(|w| w.as_ptr() == Arc::as_ptr(wait)) {
            list.push(Arc::downgrade(wait));
        }
    });
}

fn notify_waiters() {
    let list = WAITERS.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    for weak in list {
        if let Some(wait) = weak.upgrade() {
            wait.notify();
        }
    }
}

#[inline(never)]
fn spawn_boxed(fut: Pin<Box<dyn Future<Output = ()> + 'static>>) {
    spawn_local(fut);
}

fn run_effect(effect: ModuleEffect) {
    match effect {
        ModuleEffect::StartFetch { attempt } => {
            let url = resolve_wasm_url();
            spawn_boxed(Box::pin(async move {
                let outcome = match url {
                    Some(url) => fetch_and_compile(url).await,
                    None => None,
                };
                let event = match outcome {
                    Some(module) => ModuleEvent::Loaded { attempt, module },
                    None => ModuleEvent::LoadFailed { attempt },
                };
                let next = LOADER.with(|cell| cell.borrow_mut().step(event));
                if let Some(next) = next {
                    run_effect(next);
                }
            }));
        }
        ModuleEffect::NotifyWaiters => notify_waiters(),
    }
}

fn read_page_build(window: &Window) -> Option<String> {
    let text = window.document()?.get_element_by_id("page")?.text_content()?;
    let val: serde_json::Value = serde_json::from_str(&text).ok()?;
    let build = val.get("build")?.as_str()?.trim();
    if build.is_empty() || !build.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    Some(build.to_owned())
}

fn resolve_wasm_url() -> Option<String> {
    let window = web_sys::window()?;
    let rel = match read_page_build(&window) {
        Some(build) => format!("{TERMINAL_WASM_FILE}?v={build}"),
        None => TERMINAL_WASM_FILE.to_owned(),
    };
    let base = MODULE_URL.with(String::clone);
    if !base.is_empty()
        && let Ok(url) = Url::new_with_base(&rel, &base)
    {
        return Some(url.href());
    }
    if let Some(base_uri) = window.document().and_then(|d| d.base_uri().ok().flatten())
        && let Ok(url) = Url::new_with_base(&rel, &base_uri)
    {
        return Some(url.href());
    }
    Some(rel)
}

struct FetchTimeoutGuard {
    window: Window,
    timer_id: Option<i32>,
    controller: AbortController,
    _on_timeout: Closure<dyn FnMut()>,
}

impl FetchTimeoutGuard {
    fn new(window: &Window, timeout_ms: i32) -> Option<Self> {
        let controller = AbortController::new().ok()?;
        let abort_ctrl = controller.clone();
        let on_timeout = Closure::<dyn FnMut()>::new(move || abort_ctrl.abort());
        let timer_id = on_timeout.as_ref().dyn_ref::<Function>().and_then(|cb| {
            window.set_timeout_with_callback_and_timeout_and_arguments_0(cb, timeout_ms).ok()
        });
        Some(Self { window: window.clone(), timer_id, controller, _on_timeout: on_timeout })
    }
}

impl Drop for FetchTimeoutGuard {
    fn drop(&mut self) {
        if let Some(id) = self.timer_id.take() {
            self.window.clear_timeout_with_handle(id);
        }
    }
}

fn validate_compiled_module(module: &WebAssembly::Module) -> bool {
    if WebAssembly::Module::imports(module).length() != 0 {
        return false;
    }
    let exports = WebAssembly::Module::exports(module);
    let mut mask = 0u32;
    for i in 0..exports.length() {
        let entry = exports.get(i);
        let Some(name) = Reflect::get(&entry, &JsValue::from_str("name")).ok().and_then(|v| v.as_string()) else {
            continue;
        };
        let Some(kind) = Reflect::get(&entry, &JsValue::from_str("kind")).ok().and_then(|v| v.as_string()) else {
            continue;
        };
        mask |= required_export_bit(&name, &kind);
    }
    mask == ALL_EXPORTS_MASK
}

async fn fetch_and_compile(url: String) -> Option<WebAssembly::Module> {
    let window = web_sys::window()?;
    let timeout = FetchTimeoutGuard::new(&window, FETCH_TIMEOUT_MS);
    let bytes_promise = fetch_wasm_bytes(
        &url,
        MIN_WASM_BYTES as u32,
        MAX_WASM_BYTES as u32,
        timeout.as_ref().map(|guard| &guard.controller),
    );
    let bytes = JsFuture::from(bytes_promise).await.ok()?;
    drop(timeout);
    if bytes.is_null() || bytes.is_undefined() {
        return None;
    }
    let module: WebAssembly::Module =
        JsFuture::from(compile_wasm_bytes(&bytes)).await.ok()?.dyn_into().ok()?;
    validate_compiled_module(&module).then_some(module)
}

fn export_fn(exports: &Object, name: &str) -> Option<Function> {
    Reflect::get(exports, &JsValue::from_str(name)).ok()?.dyn_into().ok()
}

/// Explicit lifecycle of the single reusable 64 KiB guest input staging slab.
#[derive(Clone, Copy, Default)]
enum ScratchSlab {
    #[default]
    Empty,
    Idle { ptr: u32 },
    InUse,
}

#[derive(Clone, Copy)]
enum BufKind {
    Empty,
    Scratch,
    Owned,
}

/// Dedicated `terminal.wasm` instance owned exclusively by one `WasmVtCore` (`TerminalSession`).
pub(super) struct GuestInstance {
    poisoned: Cell<bool>,
    scratch: Cell<ScratchSlab>,
    memory: WebAssembly::Memory,
    alloc: Function,
    dealloc: Function,
    out_ptr: Function,
    pub(super) term_new: Function,
    pub(super) term_free: Function,
    pub(super) term_set_theme: Function,
    pub(super) term_color_scheme_report: Function,
    pub(super) term_vt_write: Function,
    pub(super) term_take_pty_writes: Function,
    pub(super) term_take_events: Function,
    pub(super) term_render_held: Function,
    pub(super) term_clear_render_hold: Function,
    pub(super) term_resize: Function,
    pub(super) term_reset_mouse: Function,
    pub(super) term_clear_scrollback: Function,
    pub(super) term_trim_cache: Function,
    pub(super) term_scroll: Function,
    pub(super) term_select: Function,
    pub(super) term_selected_text: Function,
    pub(super) term_selected_html: Function,
    pub(super) term_hyperlink_at: Function,
    pub(super) term_mode_enabled: Function,
    pub(super) term_find: Function,
    pub(super) term_find_step: Function,
    pub(super) term_encode_key: Function,
    pub(super) term_encode_mouse: Function,
    pub(super) term_encode_paste: Function,
    pub(super) term_serialize_vt: Function,
    pub(super) term_snapshot: Function,
}

impl Drop for GuestInstance {
    fn drop(&mut self) {
        self.release_scratch();
        // Poisoned instances skip calling guest `dealloc`; the browser reclaims the entire
        // linear memory once `WebAssembly.Instance` drops, so still clear the live byte tally.
        if !matches!(self.scratch.replace(ScratchSlab::Empty), ScratchSlab::Empty) {
            record_scratch_free();
        }
    }
}

/// Instantiates a fresh zero-import `WebAssembly.Instance` from the compiled `terminal.wasm`.
pub(super) fn instantiate() -> Result<GuestInstance, String> {
    let module = LOADER
        .with(|cell| cell.borrow().ready_module().cloned())
        .ok_or_else(|| "terminal engine module is not loaded".to_owned())?;
    let imports = Object::new();
    let instance = WebAssembly::Instance::new(&module, &imports)
        .map_err(|_| "failed to instantiate terminal engine module".to_owned())?;
    let exports = instance.exports();
    let memory: WebAssembly::Memory = Reflect::get(&exports, &JsValue::from_str("memory"))
        .ok()
        .and_then(|v| v.dyn_into().ok())
        .ok_or_else(|| "terminal engine missing memory export".to_owned())?;
    let get = |name: &str| {
        export_fn(&exports, name).ok_or_else(|| format!("terminal engine missing export {name}"))
    };
    Ok(GuestInstance {
        poisoned: Cell::new(false),
        scratch: Cell::new(ScratchSlab::Empty),
        memory,
        alloc: get("alloc")?,
        dealloc: get("dealloc")?,
        out_ptr: get("out_ptr")?,
        term_new: get("term_new")?,
        term_free: get("term_free")?,
        term_set_theme: get("term_set_theme")?,
        term_color_scheme_report: get("term_color_scheme_report")?,
        term_vt_write: get("term_vt_write")?,
        term_take_pty_writes: get("term_take_pty_writes")?,
        term_take_events: get("term_take_events")?,
        term_render_held: get("term_render_held")?,
        term_clear_render_hold: get("term_clear_render_hold")?,
        term_resize: get("term_resize")?,
        term_reset_mouse: get("term_reset_mouse")?,
        term_clear_scrollback: get("term_clear_scrollback")?,
        term_trim_cache: get("term_trim_cache")?,
        term_scroll: get("term_scroll")?,
        term_select: get("term_select")?,
        term_selected_text: get("term_selected_text")?,
        term_selected_html: get("term_selected_html")?,
        term_hyperlink_at: get("term_hyperlink_at")?,
        term_mode_enabled: get("term_mode_enabled")?,
        term_find: get("term_find")?,
        term_find_step: get("term_find_step")?,
        term_encode_key: get("term_encode_key")?,
        term_encode_mouse: get("term_encode_mouse")?,
        term_encode_paste: get("term_encode_paste")?,
        term_serialize_vt: get("term_serialize_vt")?,
        term_snapshot: get("term_snapshot")?,
    })
}

pub(super) struct GuestBuf<'a> {
    inst: &'a GuestInstance,
    kind: BufKind,
    pub(super) ptr: u32,
    pub(super) len: u32,
}

impl Drop for GuestBuf<'_> {
    fn drop(&mut self) {
        match self.kind {
            BufKind::Empty => {}
            BufKind::Scratch => self.inst.scratch.set(ScratchSlab::Idle { ptr: self.ptr }),
            BufKind::Owned => {
                if !self.inst.poisoned.get()
                    && !call_void2_js(&self.inst.dealloc, self.ptr, self.len)
                {
                    self.inst.poison();
                }
            }
        }
    }
}

impl GuestInstance {
    pub(super) fn is_poisoned(&self) -> bool { self.poisoned.get() }
    pub(super) fn poison(&self) { self.poisoned.set(true); }

    pub(super) fn has_scratch(&self) -> bool {
        !self.poisoned.get() && !matches!(self.scratch.get(), ScratchSlab::Empty)
    }

    pub(super) fn scratch_bytes(&self) -> usize {
        match self.scratch.get() {
            ScratchSlab::Empty => 0,
            ScratchSlab::Idle { .. } | ScratchSlab::InUse => GUEST_SCRATCH_CAP as usize,
        }
    }

    /// Frees the idle 64 KiB guest scratch slab on idle cache trim or instance drop.
    pub(super) fn release_scratch(&self) {
        if !self.poisoned.get()
            && let ScratchSlab::Idle { ptr } = self.scratch.get()
        {
            self.scratch.set(ScratchSlab::Empty);
            if call_void2_js(&self.dealloc, ptr, GUEST_SCRATCH_CAP) {
                record_scratch_free();
            } else {
                self.scratch.set(ScratchSlab::Idle { ptr });
                self.poison();
            }
        }
    }

    fn alloc_raw(&self, len: u32) -> Option<u32> {
        match decode_i32(call1_i32_js(&self.alloc, len)).map(|v| v as u32) {
            Some(ptr) if ptr != 0 => Some(ptr),
            _ => { self.poison(); None }
        }
    }

    pub(super) fn stage(&self, bytes: &[u8]) -> Option<GuestBuf<'_>> {
        if self.poisoned.get() || bytes.len() > MAX_WIRE_BYTES {
            return None;
        }
        if bytes.is_empty() {
            return Some(GuestBuf { inst: self, kind: BufKind::Empty, ptr: 0, len: 0 });
        }
        let len = u32::try_from(bytes.len()).ok()?;
        let (kind, ptr) = if len <= GUEST_SCRATCH_CAP {
            match self.scratch.get() {
                ScratchSlab::Idle { ptr } => {
                    self.scratch.set(ScratchSlab::InUse);
                    (BufKind::Scratch, ptr)
                }
                ScratchSlab::Empty => {
                    let ptr = self.alloc_raw(GUEST_SCRATCH_CAP)?;
                    self.scratch.set(ScratchSlab::InUse);
                    record_scratch_alloc();
                    (BufKind::Scratch, ptr)
                }
                ScratchSlab::InUse => (BufKind::Owned, self.alloc_raw(len)?),
            }
        } else {
            (BufKind::Owned, self.alloc_raw(len)?)
        };
        let guard = GuestBuf { inst: self, kind, ptr, len };
        if ptr.checked_add(len).is_none() || !write_guest_js(&self.memory, ptr, bytes) {
            self.poison();
            return None;
        }
        Some(guard)
    }

    pub(super) fn read_out_into(&self, len: i32, out: &mut Vec<u8>) -> bool {
        out.clear();
        if self.poisoned.get() || len < 0 {
            return false;
        }
        let n = len as usize;
        if n == 0 {
            return true;
        }
        if n > MAX_WIRE_BYTES {
            self.poison();
            return false;
        }
        let raw_ptr = resolve_out_ptr_js(&self.memory, &self.out_ptr, len as u32);
        if !(0.0..=f64::from(u32::MAX)).contains(&raw_ptr) {
            self.poison();
            return false;
        }
        let ptr = raw_ptr as u32;
        out.resize(n, 0);
        if !read_guest_js(&self.memory, ptr, out) {
            out.clear();
            self.poison();
            return false;
        }
        true
    }

    pub(super) fn read_out_vec(&self, len: i32) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        self.read_out_into(len, &mut out).then_some(out)
    }

    pub(super) fn call0_i32(&self, f: &Function) -> Option<i32> {
        if self.poisoned.get() { return None; }
        let res = decode_i32(call0_i32_js(f));
        if res.is_none() { self.poison(); }
        res
    }

    pub(super) fn call1_i32(&self, f: &Function, a0: u32) -> Option<i32> {
        if self.poisoned.get() { return None; }
        let res = decode_i32(call1_i32_js(f, a0));
        if res.is_none() { self.poison(); }
        res
    }

    pub(super) fn call2_i32(&self, f: &Function, a0: u32, a1: u32) -> Option<i32> {
        if self.poisoned.get() { return None; }
        let res = decode_i32(call2_i32_js(f, a0, a1));
        if res.is_none() { self.poison(); }
        res
    }

    pub(super) fn call3_f64_i32(&self, f: &Function, a0: u32, a1: u32, a2: f64) -> Option<i32> {
        if self.poisoned.get() { return None; }
        let res = decode_i32(call3_f64_i32_js(f, a0, a1, a2));
        if res.is_none() { self.poison(); }
        res
    }

    pub(super) fn call_void0(&self, f: &Function) {
        if !self.poisoned.get() && !call_void0_js(f) { self.poison(); }
    }

    pub(super) fn call_void1(&self, f: &Function, a0: u32) {
        if !self.poisoned.get() && !call_void1_js(f, a0) { self.poison(); }
    }

    pub(super) fn call_void2(&self, f: &Function, a0: u32, a1: u32) {
        if !self.poisoned.get() && !call_void2_js(f, a0, a1) { self.poison(); }
    }

    pub(super) fn call_void3(&self, f: &Function, a0: u32, a1: u32, a2: u32) {
        if !self.poisoned.get() && !call_void3_js(f, a0, a1, a2) { self.poison(); }
    }

    pub(super) fn call_void4(&self, f: &Function, a0: u32, a1: u32, a2: u32, a3: u32) {
        if !self.poisoned.get() && !call_void4_js(f, a0, a1, a2, a3) { self.poison(); }
    }
}

fn decode_i32(val: f64) -> Option<i32> {
    val.is_finite().then_some(val as i32)
}
