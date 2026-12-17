//! Standalone `wasm32-unknown-unknown` Ghostty VT engine (`libghostty-vt`) loaded lazily by
//! `crates/terminal` on browser targets.
//!
//! Exports a minimal, zero-import C ABI (`memory`, `alloc`, `dealloc`, `out_ptr`, and `term_*`)
//! reusing `crates/terminal/src/*` directly via `#[path]`. One `WebAssembly.Instance` owns at
//! most one [`VtCore`], so dropping a browser terminal tab drops the `WebAssembly.Instance`
//! references and lets the browser reclaim its linear memory.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

#[cfg(not(all(target_arch = "wasm32", not(target_feature = "atomics"))))]
compile_error!("terminal-wasm only supports single-threaded wasm32");

use std::alloc::{Layout, alloc as heap_alloc, dealloc as heap_dealloc};
use std::cell::RefCell;
use std::collections::VecDeque;

#[path = "../../../crates/terminal/src/ffi.rs"]
mod ffi;
#[path = "../../../crates/terminal/src/ffi_fns.rs"]
mod ffi_fns;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/ghostty/mod.rs"]
mod ghostty;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/grapheme.rs"]
mod grapheme;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/marks.rs"]
mod marks;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/theme.rs"]
mod theme;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/types.rs"]
mod types;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/core.rs"]
mod core;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/find.rs"]
mod find;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/input.rs"]
mod input;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/render_extract.rs"]
mod render_extract;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/selection.rs"]
mod selection;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/wasm/snapshot.rs"]
mod snapshot;
#[allow(dead_code)]
#[path = "../../../crates/terminal/src/wasm/wire.rs"]
mod wire;

#[allow(dead_code)]
pub(crate) use types::CommandMark;

#[allow(dead_code)]
mod compress {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum StepOutcome {
        Pending,
        Complete,
        Unsupported,
    }
}

#[allow(dead_code)]
mod pty {
    pub(crate) struct SharedState {
        pub(crate) worker_cache_bytes: std::sync::atomic::AtomicUsize,
    }
}

use crate::core::VtCore;
use crate::types::VtEvent;
use crate::wire::{MAX_EVENT_BATCH, MAX_WIRE_BYTES, WireRowCache};

/// Output buffer capacity retained between calls before shrinking back down.
const KEEP_OUTPUT_CAP: usize = 64 * 1024;
/// Maximum scrollback lines accepted on the `wasm32` guest.
const MAX_SCROLLBACK_LINES: usize = 100_000;

struct GuestState {
    core: Option<VtCore>,
    row_cache: WireRowCache,
    pending_events: VecDeque<VtEvent>,
    output: Vec<u8>,
}

struct SingleThread<T>(RefCell<T>);

// SAFETY: `wasm32-unknown-unknown` without atomics is strictly single-threaded.
unsafe impl<T> Sync for SingleThread<T> {}

static STATE: SingleThread<GuestState> = SingleThread(RefCell::new(GuestState {
    core: None,
    row_cache: WireRowCache::new(),
    pending_events: VecDeque::new(),
    output: Vec::new(),
}));

/// # Safety
///
/// When `len > 0`, `ptr` must point to `len` readable bytes previously returned by [`alloc`] that
/// remain live and immutable for the duration of the FFI call.
unsafe fn guest_slice<'a>(ptr: u32, len: u32, max_len: usize) -> Option<&'a [u8]> {
    let n = len as usize;
    if n == 0 {
        return Some(&[]);
    }
    if ptr == 0 || n > max_len {
        return None;
    }
    let raw = std::ptr::with_exposed_provenance::<u8>(ptr as usize);
    // SAFETY: Caller guarantees `ptr..ptr + len` was returned by `alloc(len)` and stays live and
    // immutable for the duration of this FFI call.
    Some(unsafe { std::slice::from_raw_parts(raw, n) })
}

fn prepare_output(output: &mut Vec<u8>) {
    output.clear();
    if output.capacity() > KEEP_OUTPUT_CAP {
        output.shrink_to(KEEP_OUTPUT_CAP);
    }
}

fn write_bytes(output: &mut Vec<u8>, bytes: &[u8]) -> i32 {
    prepare_output(output);
    if bytes.len() > MAX_WIRE_BYTES {
        return -1;
    }
    output.extend_from_slice(bytes);
    output.len() as i32
}

/// Allocates `len` unaligned bytes in guest linear memory for host input staging.
/// Returns `0` when `len == 0`, exceeds `MAX_WIRE_BYTES`, or allocation fails.
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: u32) -> u32 {
    let n = len as usize;
    if n == 0 || n > MAX_WIRE_BYTES {
        return 0;
    }
    let Ok(layout) = Layout::from_size_align(n, 1) else {
        return 0;
    };
    // SAFETY: `n > 0` and alignment is 1, so `layout` is valid and non-zero-sized.
    let ptr = unsafe { heap_alloc(layout) };
    if ptr.is_null() {
        return 0;
    }
    ptr.expose_provenance() as u32
}

/// Releases a buffer previously returned by [`alloc`].
#[unsafe(no_mangle)]
pub extern "C" fn dealloc(ptr: u32, len: u32) {
    let n = len as usize;
    if ptr == 0 || n == 0 || n > MAX_WIRE_BYTES {
        return;
    }
    let Ok(layout) = Layout::from_size_align(n, 1) else {
        return;
    };
    let raw = std::ptr::with_exposed_provenance_mut::<u8>(ptr as usize);
    // SAFETY: `ptr` and `len` match a live allocation previously returned by `alloc(len)`.
    unsafe { heap_dealloc(raw, layout) };
}

/// Returns the linear-memory pointer of the most recent serialized output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn out_ptr() -> u32 {
    let st = STATE.0.borrow();
    st.output.as_ptr().addr() as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn term_new(ptr: u32, len: u32) -> i32 {
    // SAFETY: Host staged immutable init payload via `alloc`.
    let Some(bytes) = (unsafe { guest_slice(ptr, len, MAX_WIRE_BYTES) }) else {
        return 0;
    };
    let Some((cols, rows, scrollback, theme)) = wire::decode_new(bytes) else {
        return 0;
    };
    let scrollback = (scrollback as usize).min(MAX_SCROLLBACK_LINES);
    let Ok(core) = VtCore::new(cols, rows, scrollback, theme) else {
        return 0;
    };
    let mut st = STATE.0.borrow_mut();
    st.core = Some(core);
    st.row_cache.clear();
    st.pending_events.clear();
    st.pending_events.shrink_to(0);
    prepare_output(&mut st.output);
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn term_free() {
    let mut st = STATE.0.borrow_mut();
    st.core = None;
    st.row_cache.clear();
    st.pending_events = VecDeque::new();
    st.output = Vec::new();
}

#[unsafe(no_mangle)]
pub extern "C" fn term_set_theme(ptr: u32, len: u32) -> i32 {
    // SAFETY: Host staged immutable theme payload via `alloc`.
    let Some(bytes) = (unsafe { guest_slice(ptr, len, MAX_WIRE_BYTES) }) else {
        return 0;
    };
    let Some(theme) = wire::decode_theme_exact(bytes) else {
        return 0;
    };
    let mut st = STATE.0.borrow_mut();
    let Some(core) = st.core.as_mut() else {
        return 0;
    };
    core.set_theme(theme);
    st.row_cache.clear();
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn term_color_scheme_report() -> i32 {
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, output, .. } = &mut *st;
    prepare_output(output);
    let Some(report) = core.as_ref().and_then(VtCore::color_scheme_report) else {
        return -1;
    };
    write_bytes(output, &report)
}

#[unsafe(no_mangle)]
pub extern "C" fn term_vt_write(ptr: u32, len: u32, now_ms: f64) -> i32 {
    // SAFETY: Host staged immutable VT bytes via `alloc`.
    let Some(bytes) = (unsafe { guest_slice(ptr, len, MAX_WIRE_BYTES) }) else {
        return 0;
    };
    rune_core::time::set_now_ms(now_ms);
    let mut st = STATE.0.borrow_mut();
    let Some(core) = st.core.as_mut() else {
        return 0;
    };
    core.feed(bytes);
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn term_take_pty_writes() -> i32 {
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, output, .. } = &mut *st;
    prepare_output(output);
    let Some(core) = core.as_mut() else {
        return 0;
    };
    let bytes = core.take_pty_writes();
    write_bytes(output, &bytes)
}

#[unsafe(no_mangle)]
pub extern "C" fn term_take_events(max_batch: u32) -> i32 {
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, pending_events, output, .. } = &mut *st;
    prepare_output(output);
    if let Some(core) = core.as_mut() {
        pending_events.extend(core.take_events());
    }
    if pending_events.is_empty() {
        return 0;
    }
    let limit = (max_batch as usize).clamp(1, MAX_EVENT_BATCH);
    if wire::encode_events_batch(pending_events, limit, output).is_none()
        || output.len() > MAX_WIRE_BYTES
    {
        prepare_output(output);
        return -1;
    }
    output.len() as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn term_render_held() -> i32 {
    let st = STATE.0.borrow();
    i32::from(st.core.as_ref().is_some_and(VtCore::render_held))
}

#[unsafe(no_mangle)]
pub extern "C" fn term_clear_render_hold() {
    let mut st = STATE.0.borrow_mut();
    if let Some(core) = st.core.as_mut() {
        core.clear_render_hold();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn term_resize(cols: u32, rows: u32, cell_w_px: u32, cell_h_px: u32) {
    let mut st = STATE.0.borrow_mut();
    let Some(core) = st.core.as_mut() else {
        return;
    };
    let cols = cols.min(u32::from(u16::MAX)) as u16;
    let rows = rows.min(u32::from(u16::MAX)) as u16;
    core.resize(cols, rows, cell_w_px, cell_h_px);
    st.row_cache.clear();
}

#[unsafe(no_mangle)]
pub extern "C" fn term_reset_mouse() {
    let mut st = STATE.0.borrow_mut();
    if let Some(core) = st.core.as_mut() {
        core.reset_mouse();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn term_clear_scrollback() {
    let mut st = STATE.0.borrow_mut();
    let Some(core) = st.core.as_mut() else {
        return;
    };
    core.clear_scrollback();
    st.row_cache.clear();
}

#[unsafe(no_mangle)]
pub extern "C" fn term_trim_cache() {
    let mut st = STATE.0.borrow_mut();
    if let Some(core) = st.core.as_mut() {
        core.trim_row_cache();
    }
    st.row_cache.clear();
    st.output.clear();
    st.output.shrink_to(0);
}

#[unsafe(no_mangle)]
pub extern "C" fn term_scroll(tag: u32, arg_lo: u32, arg_hi: u32) {
    let Some(op) = wire::decode_scroll(tag, arg_lo, arg_hi) else {
        return;
    };
    let mut st = STATE.0.borrow_mut();
    if let Some(core) = st.core.as_mut() {
        core.scroll(op);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn term_select(ptr: u32, len: u32) {
    // SAFETY: Host staged immutable selection payload via `alloc`.
    let Some(bytes) = (unsafe { guest_slice(ptr, len, MAX_WIRE_BYTES) }) else {
        return;
    };
    let Some(op) = wire::decode_selection(bytes) else {
        return;
    };
    let mut st = STATE.0.borrow_mut();
    if let Some(core) = st.core.as_mut() {
        core.select(op);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn term_selected_text() -> i32 {
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, output, .. } = &mut *st;
    prepare_output(output);
    let Some(text) = core.as_ref().and_then(VtCore::selected_text) else {
        return -1;
    };
    write_bytes(output, text.as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn term_selected_html() -> i32 {
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, output, .. } = &mut *st;
    prepare_output(output);
    let Some(html) = core.as_ref().and_then(VtCore::selected_html) else {
        return -1;
    };
    write_bytes(output, html.as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn term_hyperlink_at(col: u32, row: u32) -> i32 {
    let (Ok(col), Ok(row)) = (u16::try_from(col), u16::try_from(row)) else {
        return -1;
    };
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, output, .. } = &mut *st;
    prepare_output(output);
    let Some(uri) = core.as_ref().and_then(|c| c.hyperlink_at(col, row)) else {
        return -1;
    };
    write_bytes(output, uri.as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn term_mode_enabled(mode: u32) -> i32 {
    let Ok(mode) = u16::try_from(mode) else {
        return 0;
    };
    let st = STATE.0.borrow();
    i32::from(st.core.as_ref().is_some_and(|c| c.mode_enabled(mode)))
}

#[unsafe(no_mangle)]
pub extern "C" fn term_find(ptr: u32, len: u32, has_needle: u32) {
    // SAFETY: Host staged immutable UTF-8 needle via `alloc`.
    let Some(bytes) = (unsafe { guest_slice(ptr, len, MAX_WIRE_BYTES) }) else {
        return;
    };
    let needle = if has_needle == 0 {
        None
    } else {
        let Ok(s) = std::str::from_utf8(bytes) else {
            return;
        };
        Some(s)
    };
    let mut st = STATE.0.borrow_mut();
    if let Some(core) = st.core.as_mut() {
        core.find(needle);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn term_find_step(older: u32) {
    let mut st = STATE.0.borrow_mut();
    if let Some(core) = st.core.as_mut() {
        core.find_step(older != 0);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn term_encode_key(ptr: u32, len: u32) -> i32 {
    // SAFETY: Host staged immutable key payload via `alloc`.
    let Some(bytes) = (unsafe { guest_slice(ptr, len, MAX_WIRE_BYTES) }) else {
        return -1;
    };
    let Some(key) = wire::decode_key(bytes) else {
        return -1;
    };
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, output, .. } = &mut *st;
    prepare_output(output);
    let Some(core) = core.as_mut() else {
        return -1;
    };
    let encoded = core.encode_key(&key);
    write_bytes(output, &encoded)
}

#[unsafe(no_mangle)]
pub extern "C" fn term_encode_mouse(ptr: u32, len: u32) -> i32 {
    // SAFETY: Host staged immutable mouse payload via `alloc`.
    let Some(bytes) = (unsafe { guest_slice(ptr, len, MAX_WIRE_BYTES) }) else {
        return -1;
    };
    let Some(mouse) = wire::decode_mouse(bytes) else {
        return -1;
    };
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, output, .. } = &mut *st;
    prepare_output(output);
    let Some(core) = core.as_mut() else {
        return -1;
    };
    let encoded = core.encode_mouse(mouse);
    write_bytes(output, &encoded)
}

#[unsafe(no_mangle)]
pub extern "C" fn term_encode_paste(ptr: u32, len: u32) -> i32 {
    // SAFETY: Host staged immutable UTF-8 paste text via `alloc`.
    let Some(bytes) = (unsafe { guest_slice(ptr, len, MAX_WIRE_BYTES) }) else {
        return -1;
    };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return -1;
    };
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, output, .. } = &mut *st;
    prepare_output(output);
    let Some(core) = core.as_ref() else {
        return -1;
    };
    let encoded = core.encode_paste(text);
    write_bytes(output, &encoded)
}

#[unsafe(no_mangle)]
pub extern "C" fn term_serialize_vt(capped: u32, max_scrollback: u32) -> i32 {
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, output, .. } = &mut *st;
    prepare_output(output);
    let Some(core) = core.as_ref() else {
        return -1;
    };
    let encoded = if capped != 0 {
        core.serialize_vt_capped(max_scrollback as usize)
    } else {
        core.serialize_vt()
    };
    write_bytes(output, &encoded)
}

#[unsafe(no_mangle)]
pub extern "C" fn term_snapshot(full: u32) -> i32 {
    let mut st = STATE.0.borrow_mut();
    let GuestState { core, row_cache, output, .. } = &mut *st;
    prepare_output(output);
    let Some(core) = core.as_mut() else {
        return -1;
    };
    if full != 0 {
        row_cache.clear();
    }
    let snap = core.snapshot();
    if snapshot::encode_snapshot(&snap, row_cache, output).is_none() || output.len() > MAX_WIRE_BYTES {
        prepare_output(output);
        return -1;
    }
    output.len() as i32
}