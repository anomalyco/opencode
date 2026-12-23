//! NSApplication subclass implementing CEF's `CrAppProtocol` / `CefAppProtocol` on macOS.

use std::cell::Cell;
use std::ffi::{c_short, c_void};

use cef::application_mac::{CefAppProtocol, CrAppControlProtocol, CrAppProtocol};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol};
use objc2::{ClassType, DefinedClass, MainThreadMarker, define_class, extern_methods, msg_send};
use objc2_app_kit::{NSApp, NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::{NSInteger, NSPoint, NSProcessInfo};

thread_local! {
    /// Nesting depth of active host IPC `send_*_event` calls on the main thread that permit
    /// synthesizing a fresh `NSEvent` from `-[OpenCodeCefApplication currentEvent]`.
    static SYNTHESIZE_CURRENT_EVENT_DEPTH: Cell<u32> = const { Cell::new(0) };
}

#[derive(Default)]
pub struct AppIvars {
    handling_send_event: Cell<Bool>,
}

define_class!(
    #[unsafe(super(NSApplication))]
    #[name = "OpenCodeCefApplication"]
    #[ivars = AppIvars]
    pub struct OpenCodeCefApplication;

    impl OpenCodeCefApplication {
        #[unsafe(method(sendEvent:))]
        unsafe fn send_event(&self, event: &NSEvent) {
            let prev = self.ivars().handling_send_event.get();
            self.ivars().handling_send_event.set(Bool::YES);
            let _: () = unsafe { msg_send![super(self), sendEvent: event] };
            self.ivars().handling_send_event.set(prev);
        }

        #[unsafe(method(currentEvent))]
        unsafe fn current_event(&self) -> *mut NSEvent {
            if self.ivars().handling_send_event.get() == Bool::NO
                && SYNTHESIZE_CURRENT_EVENT_DEPTH.with(|depth| depth.get() > 0)
            {
                synthetic_current_event()
            } else {
                // SAFETY: Delegates directly to `NSApplication::currentEvent` while a real AppKit
                // `sendEvent:` is in flight or outside a `with_synthetic_current_event` scope; the
                // returned pointer is non-owning and may be null.
                unsafe { msg_send![super(self), currentEvent] }
            }
        }
    }

    unsafe impl CrAppControlProtocol for OpenCodeCefApplication {
        #[unsafe(method(setHandlingSendEvent:))]
        unsafe fn set_handling_send_event(&self, handling: Bool) {
            self.ivars().handling_send_event.set(handling);
        }
    }

    unsafe impl CrAppProtocol for OpenCodeCefApplication {
        #[unsafe(method(isHandlingSendEvent))]
        unsafe fn is_handling_send_event(&self) -> Bool {
            self.ivars().handling_send_event.get()
        }
    }

    unsafe impl CefAppProtocol for OpenCodeCefApplication {}
);

impl OpenCodeCefApplication {
    extern_methods! {
        #[unsafe(method(sharedApplication))]
        pub fn shared_application() -> Retained<Self>;
    }
}

/// Awake-only system uptime in seconds (`mach_absolute_time` domain), matching `NSEvent.timestamp`
/// and Chromium's `base::TimeTicks::Now()` on macOS (unlike `mach_continuous_time`, which keeps
/// advancing across system sleep).
fn mach_uptime_seconds() -> f64 {
    NSProcessInfo::processInfo().systemUptime()
}

/// Runs `f` on the main thread with synthetic `-[OpenCodeCefApplication currentEvent]` enabled
/// (only while no genuine AppKit `sendEvent:` is in flight) inside an autorelease pool so any
/// synthesized `NSEvent` drains immediately on return.
///
/// Scopes synthesis strictly to host IPC `send_*_event` calls so AppKit and Chromium callers
/// outside those calls (such as native file-picker or print loops) keep receiving the real
/// `[super currentEvent]` (or `nil`) instead of an `ApplicationDefined` event. A `Drop` guard
/// restores the previous depth on unwind; off-main-thread callers run `f` unchanged.
pub(crate) fn with_synthetic_current_event<R>(f: impl FnOnce() -> R) -> R {
    if MainThreadMarker::new().is_none() {
        return f();
    }
    struct DepthGuard(u32);
    impl Drop for DepthGuard {
        fn drop(&mut self) {
            SYNTHESIZE_CURRENT_EVENT_DEPTH.with(|depth| depth.set(self.0));
        }
    }
    autoreleasepool(|_| {
        let prev = SYNTHESIZE_CURRENT_EVENT_DEPTH.with(|depth| {
            let current = depth.get();
            let next = current
                .checked_add(1)
                .expect("synthetic currentEvent nesting overflow");
            depth.set(next);
            current
        });
        let _guard = DepthGuard(prev);
        f()
    })
}

/// Synthesizes a fresh `NSEventTypeApplicationDefined` event stamped with `mach_absolute_time`
/// uptime for CEF OSR input translation inside `with_synthetic_current_event` outside AppKit's
/// `sendEvent:`, preventing `nil` or stale `[NSApp currentEvent]` timestamps.
///
/// `+[NSEvent otherEventWithType:...]` follows Objective-C's non-owning (+0) convention and
/// places the returned event into the autorelease pool established by
/// `with_synthetic_current_event`, matching `-[NSApplication currentEvent]` without evicting
/// earlier callers' pointers.
fn synthetic_current_event() -> *mut NSEvent {
    let timestamp = mach_uptime_seconds();
    // SAFETY: `+[NSEvent otherEventWithType:...]` runs on the main thread after
    // `ensure_ns_application()`; `context` is unused and accepts `nil` per AppKit headers, all
    // nine argument types match AppKit's Objective-C signature, and the returned pointer is
    // nullable and autoreleased (+0) in the enclosing autorelease pool.
    unsafe {
        msg_send![
            NSEvent::class(),
            otherEventWithType: NSEventType::ApplicationDefined,
            location: NSPoint::ZERO,
            modifierFlags: NSEventModifierFlags::empty(),
            timestamp: timestamp,
            windowNumber: 0 as NSInteger,
            context: std::ptr::null_mut::<AnyObject>(),
            subtype: 0 as c_short,
            data1: 0 as NSInteger,
            data2: 0 as NSInteger,
        ]
    }
}

pub fn ensure_ns_application() {
    let mtm = MainThreadMarker::new().expect("CEF must initialize on the main thread");
    let _ = OpenCodeCefApplication::shared_application();
    assert!(NSApp(mtm).isKindOfClass(OpenCodeCefApplication::class()));
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8) -> i32;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecCodeCopySelf(flags: u32, self_code: *mut *const c_void) -> i32;
    fn SecRequirementCreateWithString(text: *const c_void, flags: u32, requirement: *mut *const c_void) -> i32;
    fn SecCodeCheckValidity(code: *const c_void, flags: u32, requirement: *const c_void) -> i32;
    fn SecKeychainCopyDefault(keychain: *mut *const c_void) -> i32;
    fn SecKeychainOpen(path: *const std::ffi::c_char, keychain: *mut *const c_void) -> i32;
    fn SecKeychainGetStatus(keychain: *const c_void, status: *mut u32) -> i32;
}

/// What encrypts the profile's cookies on macOS: the engine's own Keychain item, or Chromium's
/// fixed mock key (`--use-mock-keychain`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CookieKey {
    Keychain,
    Mock,
}

impl CookieKey {
    pub fn name(self) -> &'static str {
        match self {
            CookieKey::Keychain => "keychain",
            CookieKey::Mock => "mock",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "keychain" => Some(CookieKey::Keychain),
            "mock" => Some(CookieKey::Mock),
            _ => None,
        }
    }
}

/// This run's key, with what decided it.
pub struct KeyDecision {
    pub key: CookieKey,
    /// A valid Developer ID build from Anomaly's team (`is_developer_id_signed`).
    pub signed: bool,
}

static COOKIE_KEY: std::sync::OnceLock<CookieKey> = std::sync::OnceLock::new();

/// Decides this run's key once, in the browser process, before CEF starts (`Profile::open`). Only
/// a Developer ID build without `OPENCODE_BROWSER_MOCK_KEYCHAIN=1` whose default keychain is
/// unlocked, readable and writable uses the Keychain. A locked keychain would make Chromium show
/// macOS's unlock dialog and hold every cookie until it is answered, and a missing one (or no
/// login session) fails the read outright, so such a run uses the mock key; `Profile::open` then
/// gives it a throwaway profile (READER-9 #378 should-fix 2).
pub fn decide_cookie_key() -> KeyDecision {
    let signed = is_developer_id_signed() || debug_override("OPENCODE_BROWSER_FAULT_SIGNED").is_some();
    let mock = std::env::var_os("OPENCODE_BROWSER_MOCK_KEYCHAIN").as_deref() == Some(std::ffi::OsStr::new("1"));
    let key = if signed && !mock && keychain_ready() { CookieKey::Keychain } else { CookieKey::Mock };
    let _ = COOKIE_KEY.set(key);
    KeyDecision { key, signed }
}

/// This run's key (`decide_cookie_key`); the mock key if it was never decided.
pub fn cookie_key() -> CookieKey {
    COOKIE_KEY.get().copied().unwrap_or(CookieKey::Mock)
}

/// Debug builds only: lets a proof stand in for a Developer ID signature
/// (`OPENCODE_BROWSER_FAULT_SIGNED=1`) or for the default keychain
/// (`OPENCODE_BROWSER_FAULT_KEYCHAIN=<throwaway keychain path>`). Release builds never read them.
fn debug_override(name: &str) -> Option<std::ffi::OsString> {
    if cfg!(debug_assertions) { std::env::var_os(name).filter(|v| !v.is_empty()) } else { None }
}

/// Whether the default keychain exists and is unlocked, readable and writable now. Asking never
/// shows UI.
fn keychain_ready() -> bool {
    const K_SEC_UNLOCK_STATE_STATUS: u32 = 1;
    const K_SEC_READ_PERM_STATUS: u32 = 2;
    const K_SEC_WRITE_PERM_STATUS: u32 = 4;
    const READY: u32 = K_SEC_UNLOCK_STATE_STATUS | K_SEC_READ_PERM_STATUS | K_SEC_WRITE_PERM_STATUS;
    unsafe {
        let mut keychain: *const c_void = std::ptr::null();
        let opened = match debug_override("OPENCODE_BROWSER_FAULT_KEYCHAIN")
            .and_then(|p| std::ffi::CString::new(p.into_encoded_bytes()).ok())
        {
            Some(path) => SecKeychainOpen(path.as_ptr(), &mut keychain),
            None => SecKeychainCopyDefault(&mut keychain),
        };
        if opened != 0 || keychain.is_null() {
            return false;
        }
        let mut status = 0u32;
        let read = SecKeychainGetStatus(keychain, &mut status);
        CFRelease(keychain);
        read == 0 && status & READY == READY
    }
}

/// A Developer ID Application signature from Anomaly's team: Apple's Developer ID intermediate
/// (`1.2.840.113635.100.6.2.6`) and leaf (`1.2.840.113635.100.6.1.13`) marker extensions, and
/// team `5NZ4Q7NXJ4` (the shape `apps/desktop/update-requirement.txt` pins for the app), on the
/// engine's own bundle identifier (`scripts/package-release.sh`), so no other Anomaly binary
/// passes for it.
const DEVELOPER_ID_REQUIREMENT: &str = "anchor apple generic and identifier \"co.anomaly.opencode.browser-engine\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"5NZ4Q7NXJ4\"";

/// Whether the running engine is a valid Developer ID build signed by Anomaly's team
/// (`SecCodeCheckValidity` against [`DEVELOPER_ID_REQUIREMENT`]). Only such a build opens the real
/// Keychain item `"OpenCode Browser Safe Storage"`, whose access list names that signature. Ad-hoc,
/// "Apple Development", other-team or self-signed builds, and a signed build whose signature no
/// longer validates, would make macOS ask the person for their password (`SecurityAgent`) or
/// re-ACL the item, so they stay on `--use-mock-keychain` (READER-9 #378 should-fix 1).
pub fn is_developer_id_signed() -> bool {
    const K_SEC_CS_DEFAULT_FLAGS: u32 = 0;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    unsafe {
        let text = CFStringCreateWithBytes(
            std::ptr::null(),
            DEVELOPER_ID_REQUIREMENT.as_ptr(),
            DEVELOPER_ID_REQUIREMENT.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        );
        if text.is_null() {
            return false;
        }
        let mut requirement: *const c_void = std::ptr::null();
        let created = SecRequirementCreateWithString(text, K_SEC_CS_DEFAULT_FLAGS, &mut requirement);
        CFRelease(text);
        if created != 0 || requirement.is_null() {
            return false;
        }
        let mut self_code: *const c_void = std::ptr::null();
        if SecCodeCopySelf(K_SEC_CS_DEFAULT_FLAGS, &mut self_code) != 0 || self_code.is_null() {
            CFRelease(requirement);
            return false;
        }
        let status = SecCodeCheckValidity(self_code, K_SEC_CS_DEFAULT_FLAGS, requirement);
        CFRelease(self_code);
        CFRelease(requirement);
        status == 0
    }
}

/// `CFRunLoopRunResult` values (`CoreFoundation/CFRunLoop.h`).
const K_CF_RUN_LOOP_RUN_TIMED_OUT: i32 = 3;
const K_CF_RUN_LOOP_RUN_HANDLED_SOURCE: i32 = 4;

/// Drains currently ready macOS `CFRunLoop` sources and timers in `kCFRunLoopDefaultMode`
/// without blocking (`seconds = 0.0`), bounded to `max_drain` iterations so a hot run-loop
/// source cannot starve `cef::do_message_loop_work()` or incoming host IPC.
///
/// Because `CFRunLoopRunInMode(..., 0.0, 1)` returns `kCFRunLoopRunTimedOut` after firing ready
/// `CFRunLoopTimer` callbacks without re-entering `source0` dispatch on the same pass, this
/// performs one follow-up non-blocking pass after a `TimedOut` result to catch any `source0`
/// signaled by a timer callback.
///
/// Returns `true` if draining hit `max_drain` before the run loop went quiet.
pub(crate) fn drain_run_loop(max_drain: usize) -> bool {
    let mut checked_timer_chain = false;
    for _ in 0..max_drain {
        // SAFETY: `kCFRunLoopDefaultMode` is a valid CoreFoundation mode constant and this runs
        // on the main thread after `ensure_ns_application()`.
        let result = unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.0, 1) };
        if result == K_CF_RUN_LOOP_RUN_HANDLED_SOURCE {
            checked_timer_chain = false;
        } else if result == K_CF_RUN_LOOP_RUN_TIMED_OUT && !checked_timer_chain {
            checked_timer_chain = true;
        } else {
            return false;
        }
    }
    true
}
