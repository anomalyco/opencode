//! Pinned heap callback storage (`CallbackBox`) and synchronous `extern "C"` effect callbacks
//! registered on a `GhosttyTerminal`.
//!
//! `extern "C"` functions in Rust abort on unwind, so panics can never unwind across C frames.

use std::cell::UnsafeCell;
use std::ffi::{c_int, c_void};
use std::ptr::NonNull;

use crate::ffi::*;
use crate::types::VtEvent;

/// Mutable state written synchronously by `libghostty-vt` effect callbacks during `&mut` terminal
/// operations and read between FFI calls.
pub(crate) struct CallbackState {
    pub(crate) pty_writes: Vec<u8>,
    pub(crate) bell_count: u64,
    pub(crate) title_dirty: bool,
    pub(crate) pwd_dirty: bool,
    pub(crate) render_held: bool,
    pub(crate) dark_scheme: bool,
    pub(crate) size: GhosttySizeReportSize,
    pub(crate) events: Vec<VtEvent>,
}

impl CallbackState {
    /// Approximate Rust-heap bytes retained by the pinned callback box and its scratch queues.
    pub(crate) fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.pty_writes.capacity())
            .saturating_add(
                self.events
                    .capacity()
                    .saturating_mul(std::mem::size_of::<VtEvent>()),
            )
    }

    /// Releases retained capacity on empty callback queues once the terminal settles idle.
    pub(crate) fn trim_idle(&mut self) {
        if self.pty_writes.is_empty() && self.pty_writes.capacity() > 0 {
            self.pty_writes.shrink_to(0);
        }
        if self.events.is_empty() && self.events.capacity() > 0 {
            self.events.shrink_to(0);
        }
    }
}

/// Heap-allocated [`CallbackState`] pinned at a stable address behind `UnsafeCell` so moving or
/// borrowing [`super::OwnedTerminal`] never retags the `userdata` pointer registered with C.
pub(super) struct CallbackBox(NonNull<UnsafeCell<CallbackState>>);

impl CallbackBox {
    pub(super) fn new(state: CallbackState) -> Self {
        let raw = Box::into_raw(Box::new(UnsafeCell::new(state)));
        let Some(ptr) = NonNull::new(raw) else {
            unreachable!("Box::into_raw always yields a non-null pointer");
        };
        Self(ptr)
    }

    pub(super) fn userdata(&self) -> *mut c_void {
        self.0.as_ptr().cast::<c_void>()
    }

    #[inline]
    pub(super) fn get(&self) -> &CallbackState {
        // SAFETY: `self.0` came from `Box::into_raw(Box::new(UnsafeCell::new(...)))` and stays
        // live until `CallbackBox::drop` (declared after `raw` in `OwnedTerminal`, so after
        // `ghostty_terminal_free`). `OwnedTerminal` is `!Sync`, and no callback runs during
        // `&self` methods or while this borrow is active.
        #[allow(unsafe_code)]
        unsafe {
            &*UnsafeCell::raw_get(self.0.as_ptr())
        }
    }

    #[inline]
    pub(super) fn get_mut(&mut self) -> &mut CallbackState {
        // SAFETY: `self.0` came from `Box::into_raw(Box::new(UnsafeCell::new(...)))` and stays
        // live until `CallbackBox::drop` (after `ghostty_terminal_free`). `&mut self` prevents
        // any `libghostty-vt` call (and thus any callback) while this borrow is live.
        #[allow(unsafe_code)]
        unsafe {
            &mut *UnsafeCell::raw_get(self.0.as_ptr())
        }
    }
}

impl Drop for CallbackBox {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `Box::into_raw` in `CallbackBox::new`, is dropped once,
        // and `OwnedTerminal` declares `cb` after `raw` so `ghostty_terminal_free` has already
        // finished before this allocation is reclaimed.
        #[allow(unsafe_code)]
        unsafe {
            drop(Box::from_raw(self.0.as_ptr()));
        }
    }
}

/// `libghostty-vt` write-PTY effect callback (`GhosttyTerminalWritePtyFn`).
///
/// # Safety
/// `userdata` must be null or the live `CallbackBox::userdata()` pointer registered on `_term`,
/// called synchronously on the owning thread with no active Rust reference to `CallbackState` and
/// without re-entrancy. When `data` is non-null and `len > 0`, `data` must point to `len` readable
/// bytes valid for this call. `extern "C"` aborts on panic.
#[allow(unsafe_code)]
pub(super) unsafe extern "C" fn on_write_pty(
    _term: GhosttyTerminal,
    userdata: *mut c_void,
    data: *const u8,
    len: usize,
) {
    if userdata.is_null() || data.is_null() || len == 0 || len > isize::MAX as usize {
        return;
    }
    // SAFETY: Caller contract guarantees `userdata` is our live `CallbackBox` pointer with no
    // conflicting Rust reference, and `data[..len]` is readable (`len` in `1..=isize::MAX`).
    let (state, slice) = unsafe {
        let cell = userdata.cast::<UnsafeCell<CallbackState>>();
        (
            &mut *UnsafeCell::raw_get(cell),
            std::slice::from_raw_parts(data, len),
        )
    };
    state.pty_writes.extend_from_slice(slice);
}

/// `libghostty-vt` bell effect callback (`GhosttyTerminalBellFn`).
///
/// # Safety
/// `userdata` must be null or the live `CallbackBox::userdata()` pointer registered on `_term`,
/// called synchronously with no active Rust reference to `CallbackState` and without re-entrancy.
/// `extern "C"` aborts on panic.
#[allow(unsafe_code)]
pub(super) unsafe extern "C" fn on_bell(_term: GhosttyTerminal, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: Caller contract guarantees `userdata` is our live `CallbackBox` pointer with no
    // conflicting Rust reference during this synchronous callback.
    let state = unsafe { &mut *UnsafeCell::raw_get(userdata.cast::<UnsafeCell<CallbackState>>()) };
    state.bell_count = state.bell_count.saturating_add(1);
    state.events.push(VtEvent::Bell);
}

/// `libghostty-vt` title-changed effect callback (`GhosttyTerminalTitleChangedFn`).
///
/// # Safety
/// `userdata` must be null or the live `CallbackBox::userdata()` pointer registered on `_term`,
/// called synchronously with no active Rust reference to `CallbackState` and without re-entrancy.
/// `extern "C"` aborts on panic.
#[allow(unsafe_code)]
pub(super) unsafe extern "C" fn on_title_changed(_term: GhosttyTerminal, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: Caller contract guarantees `userdata` is our live `CallbackBox` pointer with no
    // conflicting Rust reference during this synchronous callback.
    unsafe {
        (*UnsafeCell::raw_get(userdata.cast::<UnsafeCell<CallbackState>>())).title_dirty = true;
    }
}

/// `libghostty-vt` working-directory-changed effect callback (`GhosttyTerminalPwdChangedFn`).
///
/// # Safety
/// `userdata` must be null or the live `CallbackBox::userdata()` pointer registered on `_term`,
/// called synchronously with no active Rust reference to `CallbackState` and without re-entrancy.
/// `extern "C"` aborts on panic.
#[allow(unsafe_code)]
pub(super) unsafe extern "C" fn on_pwd_changed(_term: GhosttyTerminal, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: Caller contract guarantees `userdata` is our live `CallbackBox` pointer with no
    // conflicting Rust reference during this synchronous callback.
    unsafe {
        (*UnsafeCell::raw_get(userdata.cast::<UnsafeCell<CallbackState>>())).pwd_dirty = true;
    }
}

/// `libghostty-vt` color-scheme query callback (`GhosttyTerminalColorSchemeFn`).
///
/// # Safety
/// `userdata` must be null or the live `CallbackBox::userdata()` pointer registered on `_term`,
/// called synchronously with no active mutable Rust reference to `CallbackState`. When non-null,
/// `out_scheme` must be a valid, aligned writable pointer to `c_int`. `extern "C"` aborts on panic.
#[allow(unsafe_code)]
pub(super) unsafe extern "C" fn on_color_scheme(
    _term: GhosttyTerminal,
    userdata: *mut c_void,
    out_scheme: *mut c_int,
) -> bool {
    if userdata.is_null() || out_scheme.is_null() {
        return false;
    }
    // SAFETY: Both `userdata` and `out_scheme` are non-null and satisfy the callback ABI contract.
    unsafe {
        let state = &*UnsafeCell::raw_get(userdata.cast::<UnsafeCell<CallbackState>>());
        *out_scheme = if state.dark_scheme {
            GHOSTTY_COLOR_SCHEME_DARK
        } else {
            GHOSTTY_COLOR_SCHEME_LIGHT
        };
    }
    true
}

/// `libghostty-vt` terminal-size query callback (`GhosttyTerminalSizeFn`).
///
/// # Safety
/// `userdata` must be null or the live `CallbackBox::userdata()` pointer registered on `_term`,
/// called synchronously with no active mutable Rust reference to `CallbackState`. When non-null,
/// `out_size` must be a valid, aligned writable pointer to `GhosttySizeReportSize`. `extern "C"`
/// aborts on panic.
#[allow(unsafe_code)]
pub(super) unsafe extern "C" fn on_size(
    _term: GhosttyTerminal,
    userdata: *mut c_void,
    out_size: *mut GhosttySizeReportSize,
) -> bool {
    if userdata.is_null() || out_size.is_null() {
        return false;
    }
    // SAFETY: Both `userdata` and `out_size` are non-null and satisfy the callback ABI contract.
    unsafe {
        let state = &*UnsafeCell::raw_get(userdata.cast::<UnsafeCell<CallbackState>>());
        *out_size = state.size;
    }
    true
}

/// `libghostty-vt` synchronized-output render-hold callback (`GhosttyTerminalRenderHoldFn`).
///
/// # Safety
/// `userdata` must be null or the live `CallbackBox::userdata()` pointer registered on `_term`,
/// called synchronously with no active Rust reference to `CallbackState` and without re-entrancy.
/// `extern "C"` aborts on panic.
#[allow(unsafe_code)]
pub(super) unsafe extern "C" fn on_render_hold(_term: GhosttyTerminal, userdata: *mut c_void, held: bool) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: Caller contract guarantees `userdata` is our live `CallbackBox` pointer with no
    // conflicting Rust reference during this synchronous callback.
    let state = unsafe { &mut *UnsafeCell::raw_get(userdata.cast::<UnsafeCell<CallbackState>>()) };
    state.render_held = held;
    state.events.push(VtEvent::RenderHold(held));
}
