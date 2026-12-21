//! Non-blocking Linux GLib `GMainContext` drain for CEF's external message pump.
//!
//! When `Settings::external_message_pump` is enabled, CEF replaces Chromium's `MessagePumpForUI`
//! (`base::MessagePumpGlib` when `use_glib = true`, Chromium's Linux default) with
//! `MessagePumpExternal`, whose `Run()` runs only `DoWork()`/`DoIdleWork()` and never calls
//! `g_main_context_iteration()`. On Linux/X11 Ozone, `X11EventWatcherGlib` attaches its
//! `GLibX11Source` (`Flush`, `ReadResponse`, `Dispatch`) to GLib's main context, so omitting a
//! GLib drain strands Chromium 158's async `XClipboardHelper` `GetSelectionOwner` and
//! `SelectionNotify` replies while the pasting renderer blocks in a `[Sync]` `ClipboardHost` IPC.
//!
//! Loaded lazily via `dlopen("libglib-2.0.so.0")` after `cef::initialize()` (matching `linux_gpu`
//! and `handlers::render`) so the standalone Zig-linked wrapper needs no `libglib2.0-dev` symlink
//! and remains a clean no-op if GLib is not present.

use std::ptr;
use std::sync::OnceLock;

use libc::{c_int, c_void};

type ContextGetterFn = unsafe extern "C" fn() -> *mut c_void;
type IterationFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;

#[derive(Clone, Copy)]
struct GlibApi {
    default_context: ContextGetterFn,
    get_thread_default: ContextGetterFn,
    iteration: IterationFn,
}

static GLIB: OnceLock<Option<GlibApi>> = OnceLock::new();

#[allow(unsafe_code)]
fn load() -> Option<GlibApi> {
    // SAFETY: `dlopen`/`dlsym` of `libglib-2.0.so.0`'s stable GLib 2.22+ C ABI using static
    // NUL-terminated C string literals. Prefer `RTLD_NOLOAD` because `libcef.so` already loads
    // GLib; on success the handle stays open for the process lifetime so cached function pointers
    // remain valid.
    unsafe {
        let mut lib = libc::dlopen(
            c"libglib-2.0.so.0".as_ptr(),
            libc::RTLD_LAZY | libc::RTLD_NOLOAD,
        );
        if lib.is_null() {
            lib = libc::dlopen(
                c"libglib-2.0.so.0".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            );
        }
        if lib.is_null() {
            return None;
        }
        let default_context = libc::dlsym(lib, c"g_main_context_default".as_ptr());
        let get_thread_default = libc::dlsym(lib, c"g_main_context_get_thread_default".as_ptr());
        let iteration = libc::dlsym(lib, c"g_main_context_iteration".as_ptr());
        if default_context.is_null() || get_thread_default.is_null() || iteration.is_null() {
            libc::dlclose(lib);
            return None;
        }
        Some(GlibApi {
            default_context: std::mem::transmute::<*mut c_void, ContextGetterFn>(default_context),
            get_thread_default: std::mem::transmute::<*mut c_void, ContextGetterFn>(
                get_thread_default,
            ),
            iteration: std::mem::transmute::<*mut c_void, IterationFn>(iteration),
        })
    }
}

#[allow(unsafe_code)]
fn drain_context(iteration: IterationFn, ctx: *mut c_void, max_drain: usize) -> bool {
    for _ in 0..max_drain {
        // SAFETY: `ctx` is either null (GLib's global default context) or a borrowed
        // `GMainContext` returned by GLib on this thread; `may_block = 0` never blocks; called
        // only on the browser process's main/UI thread.
        if unsafe { iteration(ctx, 0) } == 0 {
            return false;
        }
    }
    true
}

/// Drains currently ready GLib `GMainContext` sources on the browser main/UI thread without
/// blocking (`may_block = FALSE`), bounded to `max_drain` iterations per context so a hot source
/// cannot starve `cef::do_message_loop_work()` or incoming host IPC.
///
/// Matches `X11EventWatcherGlib::StartWatching` by draining the thread-default context when one is
/// pushed, and also draining the global default context if distinct (or when no thread-default
/// context is active). Must only be called on the main thread after `cef::initialize()`.
///
/// Returns `true` if draining hit `max_drain` before a context went quiet.
#[allow(unsafe_code)]
pub(crate) fn drain(max_drain: usize) -> bool {
    let Some(api) = *GLIB.get_or_init(load) else {
        return false;
    };
    // SAFETY: called on the browser main/UI thread after `cef::initialize()`; both GLib getters
    // return borrowed `GMainContext` pointers (or null for `g_main_context_get_thread_default`)
    // that must not be unreffed.
    let thread_default = unsafe { (api.get_thread_default)() };
    if thread_default.is_null() {
        return drain_context(api.iteration, ptr::null_mut(), max_drain);
    }
    // SAFETY: same as above; returns the singleton global default `GMainContext`.
    let default = unsafe { (api.default_context)() };
    let thread_hit = drain_context(api.iteration, thread_default, max_drain);
    if default == thread_default {
        return thread_hit;
    }
    let default_hit = drain_context(api.iteration, default, max_drain);
    thread_hit || default_hit
}
