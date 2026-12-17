//! Browser `WebAssembly` loader and per-session instance host for lazy `terminal.wasm`.
//!
//! Fetches `terminal.wasm` anchored to `app.js`'s `import.meta.url` with `?v=<build>` read from
//! `<script id="page">`, validates `Content-Type`, bounded size, `\0asm` header, exact required
//! exports, and zero host imports, and instantiates one fresh `WebAssembly.Instance` per
//! `WasmVtCore` so closing a terminal releases 100% of its linear memory.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::sync::{Arc, Weak};

use js_sys::{ArrayBuffer, Function, Object, Promise, Reflect, Uint8Array, WebAssembly};
use rune_core::web_promise::{JsFuture, spawn_local};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use web_sys::{
    AbortController, AbortSignal, Headers, ReadableStreamDefaultReader, RequestInit, RequestMode,
    Response, Url, Window,
};

use super::state::{
    ALL_EXPORTS_MASK, LoadStatus, MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleEffect, ModuleEvent,
    ModuleMachine, TERMINAL_WASM_FILE, is_valid_wasm_header, required_export_bit,
};
use super::wire::MAX_WIRE_BYTES;
use crate::inbox::SocketWait;

/// Timeout for fetching and streaming `terminal.wasm` (30 s).
const FETCH_TIMEOUT_MS: i32 = 30_000;

#[wasm_bindgen]
extern "C" {
    /// URL of `app.js`, beside which `scripts/web.ps1` stages `terminal.wasm`.
    #[wasm_bindgen(thread_local_v2, js_namespace = ["import", "meta"], js_name = url)]
    static MODULE_URL: String;
}

thread_local! {
    static LOADER: RefCell<ModuleMachine<WebAssembly::Module>> = const { RefCell::new(ModuleMachine::new()) };
    static WAITERS: RefCell<Vec<Weak<SocketWait>>> = const { RefCell::new(Vec::new()) };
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

fn run_effect(effect: ModuleEffect) {
    match effect {
        ModuleEffect::StartFetch { attempt } => {
            let url = resolve_wasm_url();
            spawn_local(async move {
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
            });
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

    fn signal(&self) -> AbortSignal {
        self.controller.signal()
    }

    fn abort(&self) {
        self.controller.abort();
    }
}

impl Drop for FetchTimeoutGuard {
    fn drop(&mut self) {
        if let Some(id) = self.timer_id.take() {
            self.window.clear_timeout_with_handle(id);
        }
    }
}

fn supports_compile_streaming() -> bool {
    let Ok(wasm_ns) = Reflect::get(&js_sys::global(), &JsValue::from_str("WebAssembly")) else {
        return false;
    };
    wasm_ns.is_object()
        && Reflect::get(&wasm_ns, &JsValue::from_str("compileStreaming"))
            .is_ok_and(|v| v.is_instance_of::<Function>())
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

fn cancel_body(response: &Response) {
    if let Some(body) = response.body() {
        drop(body.cancel());
    }
}

fn is_html_mime(headers: &Headers) -> bool {
    let Ok(Some(raw)) = headers.get("content-type") else {
        return false;
    };
    let mime = raw.split_once(';').map_or(raw.as_str(), |(head, _)| head).trim();
    mime.eq_ignore_ascii_case("text/html") || mime.eq_ignore_ascii_case("application/xhtml+xml")
}

fn declared_content_length(headers: &Headers) -> Option<u64> {
    let Ok(Some(raw)) = headers.get("content-length") else {
        return None;
    };
    raw.split(',').filter_map(|p| p.trim().parse::<u64>().ok()).max()
}

async fn read_response_bounded(
    response: &Response,
    timeout: Option<&FetchTimeoutGuard>,
) -> Option<Vec<u8>> {
    let signal = timeout.map(FetchTimeoutGuard::signal);
    if signal.as_ref().is_some_and(AbortSignal::aborted) {
        cancel_body(response);
        return None;
    }
    let Some(body) = response.body() else {
        let buf: ArrayBuffer = JsFuture::from(response.array_buffer().ok()?).await.ok()?.dyn_into().ok()?;
        let total = buf.byte_length() as usize;
        if signal.as_ref().is_some_and(AbortSignal::aborted) || !(MIN_WASM_BYTES..=MAX_WASM_BYTES).contains(&total) {
            return None;
        }
        let mut out = vec![0u8; total];
        Uint8Array::new(&buf).copy_to(&mut out);
        return Some(out);
    };
    let reader: ReadableStreamDefaultReader = body.get_reader().dyn_into().ok()?;
    let mut out = Vec::new();
    loop {
        if signal.as_ref().is_some_and(AbortSignal::aborted) {
            drop(reader.cancel());
            reader.release_lock();
            return None;
        }
        let Ok(chunk_val) = JsFuture::from(reader.read()).await else {
            drop(reader.cancel());
            reader.release_lock();
            return None;
        };
        if Reflect::get(&chunk_val, &JsValue::from_str("done")).ok().and_then(|v| v.as_bool()).unwrap_or(false) {
            reader.release_lock();
            return Some(out);
        }
        let Ok(val) = Reflect::get(&chunk_val, &JsValue::from_str("value")) else {
            drop(reader.cancel());
            reader.release_lock();
            return None;
        };
        if val.is_undefined() || val.is_null() {
            continue;
        }
        let Ok(chunk) = val.dyn_into::<Uint8Array>() else {
            drop(reader.cancel());
            reader.release_lock();
            return None;
        };
        let n = chunk.length() as usize;
        if out.len().saturating_add(n) > MAX_WASM_BYTES {
            if let Some(guard) = timeout { guard.abort(); }
            drop(reader.cancel());
            reader.release_lock();
            return None;
        }
        if n > 0 {
            let prev = out.len();
            out.resize(prev + n, 0);
            chunk.copy_to(&mut out[prev..]);
        }
    }
}

async fn fetch_and_compile(url: String) -> Option<WebAssembly::Module> {
    let window = web_sys::window()?;
    let timeout = FetchTimeoutGuard::new(&window, FETCH_TIMEOUT_MS);
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_mode(RequestMode::Cors);
    if let Some(ref guard) = timeout {
        let signal = guard.signal();
        init.set_signal(Some(&signal));
    }

    let response: Response = JsFuture::from(window.fetch_with_str_and_init(&url, &init)).await.ok()?.dyn_into().ok()?;
    if !response.ok() {
        cancel_body(&response);
        return None;
    }
    let headers = response.headers();
    if is_html_mime(&headers) {
        if let Some(ref guard) = timeout { guard.abort(); }
        cancel_body(&response);
        return None;
    }

    if let Some(len) = declared_content_length(&headers) {
        if len < MIN_WASM_BYTES as u64 || len > MAX_WASM_BYTES as u64 {
            if let Some(ref guard) = timeout { guard.abort(); }
            cancel_body(&response);
            return None;
        }
        if supports_compile_streaming()
            && let Ok(cloned) = response.clone()
        {
            let cloned_val: &JsValue = cloned.as_ref();
            let resolved = Promise::resolve(cloned_val);
            if let Ok(val) = JsFuture::from(WebAssembly::compile_streaming(&resolved)).await
                && let Ok(module) = val.dyn_into::<WebAssembly::Module>()
            {
                cancel_body(&response);
                return validate_compiled_module(&module).then_some(module);
            }
            cancel_body(&cloned);
            if timeout.as_ref().is_some_and(|g| g.signal().aborted()) {
                cancel_body(&response);
                return None;
            }
        }
    }

    let bytes = read_response_bounded(&response, timeout.as_ref()).await?;
    drop(timeout);
    if !is_valid_wasm_header(&bytes) {
        return None;
    }
    let js_bytes = Uint8Array::from(bytes.as_slice());
    let module: WebAssembly::Module = JsFuture::from(WebAssembly::compile(js_bytes.as_ref())).await.ok()?.dyn_into().ok()?;
    validate_compiled_module(&module).then_some(module)
}

fn export_fn(exports: &Object, name: &str) -> Option<Function> {
    Reflect::get(exports, &JsValue::from_str(name)).ok()?.dyn_into().ok()
}

/// Dedicated `terminal.wasm` instance owned exclusively by one `WasmVtCore` (`TerminalSession`).
pub(super) struct GuestInstance {
    poisoned: Cell<bool>,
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
    pub(super) ptr: u32,
    pub(super) len: u32,
}

impl Drop for GuestBuf<'_> {
    fn drop(&mut self) {
        if self.ptr != 0
            && self.len != 0
            && self.inst.dealloc.call2(&JsValue::UNDEFINED, &js_u32(self.ptr), &js_u32(self.len)).is_err()
        {
            self.inst.poisoned.set(true);
        }
    }
}

impl GuestInstance {
    pub(super) fn is_poisoned(&self) -> bool {
        self.poisoned.get()
    }

    pub(super) fn poison(&self) {
        self.poisoned.set(true);
    }

    pub(super) fn stage(&self, bytes: &[u8]) -> Option<GuestBuf<'_>> {
        if self.poisoned.get() || bytes.len() > MAX_WIRE_BYTES {
            return None;
        }
        if bytes.is_empty() {
            return Some(GuestBuf { inst: self, ptr: 0, len: 0 });
        }
        let len = u32::try_from(bytes.len()).ok()?;
        let ptr = self.alloc.call1(&JsValue::UNDEFINED, &js_u32(len)).ok().and_then(to_u32);
        let Some(ptr) = ptr else {
            self.poison();
            return None;
        };
        if ptr == 0 {
            return None;
        }
        let guard = GuestBuf { inst: self, ptr, len };
        let Some(end) = ptr.checked_add(len) else {
            self.poison();
            return None;
        };
        // Re-read `memory.buffer()` on every call so a `memory.grow` never leaves a detached view.
        let view = Uint8Array::new(&self.memory.buffer());
        if end > view.length() {
            self.poison();
            return None;
        }
        view.subarray(ptr, end).copy_from(bytes);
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
        let Some(ptr) = self.out_ptr.call0(&JsValue::UNDEFINED).ok().and_then(to_u32) else {
            self.poison();
            return false;
        };
        let Some(end) = ptr.checked_add(len as u32) else {
            self.poison();
            return false;
        };
        let view = Uint8Array::new(&self.memory.buffer());
        if end > view.length() {
            self.poison();
            return false;
        }
        out.resize(n, 0);
        view.subarray(ptr, end).copy_to(out);
        true
    }

    pub(super) fn read_out_vec(&self, len: i32) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        self.read_out_into(len, &mut out).then_some(out)
    }

    pub(super) fn call0_i32(&self, f: &Function) -> Option<i32> {
        if self.poisoned.get() { return None; }
        let res = f.call0(&JsValue::UNDEFINED).ok().and_then(to_i32);
        if res.is_none() { self.poison(); }
        res
    }

    pub(super) fn call1_i32(&self, f: &Function, a0: u32) -> Option<i32> {
        if self.poisoned.get() { return None; }
        let res = f.call1(&JsValue::UNDEFINED, &js_u32(a0)).ok().and_then(to_i32);
        if res.is_none() { self.poison(); }
        res
    }

    pub(super) fn call2_i32(&self, f: &Function, a0: u32, a1: u32) -> Option<i32> {
        if self.poisoned.get() { return None; }
        let res = f.call2(&JsValue::UNDEFINED, &js_u32(a0), &js_u32(a1)).ok().and_then(to_i32);
        if res.is_none() { self.poison(); }
        res
    }

    pub(super) fn call3_f64_i32(&self, f: &Function, a0: u32, a1: u32, a2: f64) -> Option<i32> {
        if self.poisoned.get() { return None; }
        let res = f.call3(&JsValue::UNDEFINED, &js_u32(a0), &js_u32(a1), &JsValue::from_f64(a2)).ok().and_then(to_i32);
        if res.is_none() { self.poison(); }
        res
    }

    pub(super) fn call_void0(&self, f: &Function) {
        if !self.poisoned.get() && f.call0(&JsValue::UNDEFINED).is_err() {
            self.poison();
        }
    }

    pub(super) fn call_void1(&self, f: &Function, a0: u32) {
        if !self.poisoned.get() && f.call1(&JsValue::UNDEFINED, &js_u32(a0)).is_err() {
            self.poison();
        }
    }

    pub(super) fn call_void2(&self, f: &Function, a0: u32, a1: u32) {
        if !self.poisoned.get() && f.call2(&JsValue::UNDEFINED, &js_u32(a0), &js_u32(a1)).is_err() {
            self.poison();
        }
    }

    pub(super) fn call_void3(&self, f: &Function, a0: u32, a1: u32, a2: u32) {
        if !self.poisoned.get() && f.call3(&JsValue::UNDEFINED, &js_u32(a0), &js_u32(a1), &js_u32(a2)).is_err() {
            self.poison();
        }
    }

    pub(super) fn call_void4(&self, f: &Function, a0: u32, a1: u32, a2: u32, a3: u32) {
        if !self.poisoned.get() && f.call4(&JsValue::UNDEFINED, &js_u32(a0), &js_u32(a1), &js_u32(a2), &js_u32(a3)).is_err() {
            self.poison();
        }
    }
}

fn js_u32(v: u32) -> JsValue {
    JsValue::from_f64(f64::from(v))
}

fn to_u32(val: JsValue) -> Option<u32> {
    let n = val.as_f64()?;
    n.is_finite().then_some(n as i64 as u32)
}

fn to_i32(val: JsValue) -> Option<i32> {
    let n = val.as_f64()?;
    (n.is_finite() && n >= f64::from(i32::MIN) && n <= f64::from(i32::MAX) && n.fract() == 0.0)
        .then_some(n as i32)
}