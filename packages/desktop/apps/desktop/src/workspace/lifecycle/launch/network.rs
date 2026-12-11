//! The OS (or browser) saying the network changed (or, on Windows, that the machine woke): Darwin
//! posts a notification when SystemConfiguration's network state changes; Windows calls back; in a
//! browser (`wasm32`) `window`'s `online` and optional `navigator.connection` `change` events fire.
//! One reader for the process; a closed window doesn't retain its waker.
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) struct Change {
    changed: AtomicBool,
    _wake: rune::Waker,
}
impl Change {
    pub(super) fn take(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_arch = "wasm32")))]
pub(super) fn subscribe(_: rune::Waker) -> Option<Arc<Change>> {
    None
}

/// Browser (`wasm32`): listens to `window` `online` and optional `navigator.connection` `change`
/// (probed safely via `js_sys::Reflect` so Safari/WebKit without `NetworkInformation` never
/// throws) so `Link` steps `Event::NetworkChanged`, nudges health, and pumps the outbox.
#[cfg(target_arch = "wasm32")]
pub(super) fn subscribe(wake: rune::Waker) -> Option<Arc<Change>> {
    use std::cell::RefCell;
    use std::sync::Weak;

    use wasm_bindgen::{JsCast, closure::Closure};

    struct WebWatch {
        windows: Vec<Weak<Change>>,
        _on_online: Option<Closure<dyn FnMut()>>,
        _on_connection_change: Option<Closure<dyn FnMut()>>,
    }

    thread_local! {
        static WATCH: RefCell<Option<WebWatch>> = const { RefCell::new(None) };
    }

    fn notify() {
        opencode_kit::client::Server::wake_reconnects();
        let wake_list: Vec<Arc<Change>> = WATCH.with(|cell| {
            let mut slot = cell.borrow_mut();
            let Some(watch) = slot.as_mut() else { return Vec::new() };
            let mut list = Vec::new();
            watch.windows.retain(|w| {
                let Some(w) = w.upgrade() else { return false };
                list.push(w);
                true
            });
            list
        });
        for w in wake_list {
            w.changed.store(true, Ordering::Release);
            (w._wake)();
        }
    }

    let window = web_sys::window()?;
    let w = Arc::new(Change { changed: AtomicBool::new(false), _wake: wake });
    let weak = Arc::downgrade(&w);
    let subscribed = WATCH.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(watch) = slot.as_mut() {
            watch.windows.retain(|existing| existing.strong_count() > 0);
            watch.windows.push(weak);
            return true;
        }
        let online_cb = Closure::<dyn FnMut()>::new(notify);
        let on_online = window
            .add_event_listener_with_callback("online", online_cb.as_ref().unchecked_ref())
            .ok()
            .map(|()| online_cb);
        let on_connection_change = js_sys::Reflect::get(&window, &"navigator".into())
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined())
            .and_then(|nav| js_sys::Reflect::get(&nav, &"connection".into()).ok())
            .filter(|v| !v.is_null() && !v.is_undefined())
            .and_then(|conn| conn.dyn_into::<web_sys::EventTarget>().ok())
            .and_then(|target| {
                let cb = Closure::<dyn FnMut()>::new(|| {
                    let online = web_sys::window()
                        .and_then(|win| js_sys::Reflect::get(&win, &"navigator".into()).ok())
                        .and_then(|nav| js_sys::Reflect::get(&nav, &"onLine".into()).ok())
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    if online {
                        notify();
                    }
                });
                target
                    .add_event_listener_with_callback("change", cb.as_ref().unchecked_ref())
                    .ok()
                    .map(|()| cb)
            });
        if on_online.is_none() && on_connection_change.is_none() {
            return false;
        }
        *slot = Some(WebWatch {
            windows: vec![weak],
            _on_online: on_online,
            _on_connection_change: on_connection_change,
        });
        true
    });
    subscribed.then_some(w)
}

/// Windows' notifications ring here; the one thread hears them (below).
#[cfg(target_os = "windows")]
static BELL: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>> = std::sync::Mutex::new(None);

#[cfg(target_os = "windows")]
fn ring() {
    let tx = BELL.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(tx) = tx {
        tx.send(()).ok();
    }
}

/// `--harness-network-change <secs>` (the resilience harness): rings as the OS's notification
/// would, `secs` after launch, since a harness can't make Windows wake from sleep or change its
/// network. Nothing else differs from the real event.
pub(super) fn simulate() {
    #[cfg(target_os = "windows")]
    ring();
}

/// Windows: the network's reach changed (`NotifyNetworkConnectivityHintChange`: none, local,
/// internet, constrained), or the machine woke (`PowerRegisterSuspendResumeNotification`, the
/// window-less form of `WM_POWERBROADCAST`'s `PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND`).
/// Both call back on the system's thread pool only when something happens. Not
/// `NotifyIpInterfaceChange`: it calls back for every parameter of every interface, and on a
/// machine with virtual adapters that was a wake every 1-2 s while idle (0.5-0.8 wakes/s
/// measured here, each waking every window); a reach change is the one that matters. Where the
/// hint isn't there (before Windows 10 2004, e.g. Windows Server 2019 build 17763) those two
/// exports are absent from `iphlpapi.dll`, so we resolve them at runtime via `LoadLibraryExW` +
/// `GetProcAddress` (avoiding a delay-load `0xC06D007F` abort) and let an interface added or
/// removed (`NotifyIpInterfaceChange`, available since Vista) stand in. A change can come as a
/// burst, so the one thread here wakes the windows once it has been quiet for 150 ms.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(super) fn subscribe(wake: rune::Waker) -> Option<Arc<Change>> {
    use std::ffi::c_void;
    use std::sync::atomic::AtomicI32;
    use std::sync::{Mutex, OnceLock, Weak, mpsc};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{FreeLibrary, HANDLE, NO_ERROR, WIN32_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, MibAddInstance, MibDeleteInstance,
        NotifyIpInterfaceChange, PNETWORK_CONNECTIVITY_HINT_CHANGE_CALLBACK,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_UNSPEC, NL_NETWORK_CONNECTIVITY_HINT};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows_sys::Win32::System::Power::{DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, PowerRegisterSuspendResumeNotification};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND};
    type GetNetworkConnectivityHintFn = unsafe extern "system" fn(*mut NL_NETWORK_CONNECTIVITY_HINT) -> WIN32_ERROR;
    type NotifyNetworkConnectivityHintChangeFn = unsafe extern "system" fn(
        PNETWORK_CONNECTIVITY_HINT_CHANGE_CALLBACK,
        *const c_void,
        bool,
        *mut HANDLE,
    ) -> WIN32_ERROR;
    static WINDOWS: Mutex<Vec<Weak<Change>>> = Mutex::new(Vec::new());
    static WATCH: OnceLock<bool> = OnceLock::new();
    /// The reach last heard, so a hint that says the same again (its cost, say) is no change.
    static LEVEL: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "system" fn reach_changed(_: *const c_void, hint: NL_NETWORK_CONNECTIVITY_HINT) {
        if LEVEL.swap(hint.ConnectivityLevel, Ordering::AcqRel) != hint.ConnectivityLevel {
            ring();
        }
    }
    unsafe extern "system" fn interface_changed(_: *const c_void, _: *const MIB_IPINTERFACE_ROW, kind: MIB_NOTIFICATION_TYPE) {
        if kind == MibAddInstance || kind == MibDeleteInstance {
            ring();
        }
    }
    unsafe extern "system" fn power_changed(_: *const c_void, kind: u32, _: *const c_void) -> u32 {
        if matches!(kind, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) {
            ring();
        }
        0
    }
    fn register_connectivity_hint(handle: &mut HANDLE) -> bool {
        // SAFETY: static NUL-terminated wide string; `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts the
        // lookup to System32 so no untrusted DLL in the app or working directory can be loaded.
        let iphlpapi = unsafe {
            LoadLibraryExW(windows_sys::core::w!("iphlpapi.dll"), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
        };
        if iphlpapi.is_null() {
            return false;
        }
        // SAFETY: `iphlpapi` is a live module handle and the export name is NUL-terminated ASCII.
        let get_hint = unsafe { GetProcAddress(iphlpapi, c"GetNetworkConnectivityHint".as_ptr().cast()) };
        // SAFETY: `iphlpapi` is a live module handle and the export name is NUL-terminated ASCII.
        let notify_hint = unsafe { GetProcAddress(iphlpapi, c"NotifyNetworkConnectivityHintChange".as_ptr().cast()) };
        let registered = if let (Some(get_hint), Some(notify_hint)) = (get_hint, notify_hint) {
            // SAFETY: resolved from System32's `iphlpapi.dll` by exact Win32 export name, matching
            // `windows-sys`'s `GetNetworkConnectivityHint` ABI signature.
            let get_hint: GetNetworkConnectivityHintFn = unsafe { std::mem::transmute(get_hint) };
            // SAFETY: resolved from System32's `iphlpapi.dll` by exact Win32 export name, matching
            // `windows-sys`'s `NotifyNetworkConnectivityHintChange` ABI signature.
            let notify_hint: NotifyNetworkConnectivityHintChangeFn = unsafe { std::mem::transmute(notify_hint) };
            // SAFETY: `NL_NETWORK_CONNECTIVITY_HINT` is a plain C struct valid when zeroed.
            let mut now: NL_NETWORK_CONNECTIVITY_HINT = unsafe { std::mem::zeroed() };
            // SAFETY: `&mut now` is a valid, aligned out-pointer for `GetNetworkConnectivityHint`.
            if unsafe { get_hint(&mut now) } == NO_ERROR {
                LEVEL.store(now.ConnectivityLevel, Ordering::Release);
            }
            // SAFETY: `reach_changed` is a plain `extern "system"` callback touching only `LEVEL`
            // and `BELL`; `handle` is a valid out-pointer kept for the process's life.
            let status = unsafe { notify_hint(Some(reach_changed), std::ptr::null(), false, handle) };
            status == NO_ERROR
        } else {
            false
        };
        if !registered {
            // SAFETY: `iphlpapi` was loaded by `LoadLibraryExW` above and no callback is registered against it.
            unsafe { FreeLibrary(iphlpapi) };
        }
        // When `registered` is true, keep `iphlpapi` pinned for the process's life alongside the registration.
        registered
    }
    let started = WATCH.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<()>();
        *BELL.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let thread = std::thread::Builder::new().name("network-change".into()).spawn(move || {
            let mut wake_list = Vec::new();
            while rx.recv().is_ok() {
                while rx.recv_timeout(Duration::from_millis(150)).is_ok() {}
                opencode_kit::client::Server::wake_reconnects();
                // No stream that looks up can be trusted now: each is checked, and replaced unless it
                // speaks (`client::streams`).
                opencode_kit::client::verify_streams();
                {
                    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
                    windows.retain(|w| {
                        let Some(w) = w.upgrade() else { return false };
                        wake_list.push(w);
                        true
                    });
                }
                for w in wake_list.drain(..) {
                    w.changed.store(true, Ordering::Release);
                    (w._wake)();
                }
            }
        });
        if thread.is_err() {
            return false;
        }
        // Both registrations last the process's life: their handles are never closed.
        let mut handle: HANDLE = std::ptr::null_mut();
        let net = register_connectivity_hint(&mut handle)
            // SAFETY: `interface_changed` is a plain `extern "system"` callback that only rings `BELL`; `&mut handle` is a valid out-pointer kept for the process's life.
            || unsafe { NotifyIpInterfaceChange(AF_UNSPEC, Some(interface_changed), std::ptr::null(), false, &mut handle) } == NO_ERROR;
        let params: &'static mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(power_changed), Context: std::ptr::null_mut() }));
        let mut registration: *mut c_void = std::ptr::null_mut();
        // SAFETY: with DEVICE_NOTIFY_CALLBACK the recipient is the parameters, which live forever.
        let woke = unsafe { PowerRegisterSuspendResumeNotification(DEVICE_NOTIFY_CALLBACK, std::ptr::from_mut(params).cast(), &mut registration) } == NO_ERROR;
        net || woke
    });
    if !started {
        return None;
    }
    let w = Arc::new(Change { changed: AtomicBool::new(false), _wake: wake });
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(&w));
    Some(w)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) fn subscribe(wake: rune::Waker) -> Option<Arc<Change>> {
    use std::{
        io::Read,
        os::fd::FromRawFd,
        sync::{Mutex, OnceLock, Weak},
    };
    static WINDOWS: Mutex<Vec<Weak<Change>>> = Mutex::new(Vec::new());
    static WATCH: OnceLock<bool> = OnceLock::new();
    unsafe extern "C" {
        fn notify_register_file_descriptor(name: *const std::ffi::c_char, fd: *mut i32, flags: i32, token: *mut i32) -> u32;
        fn notify_cancel(token: i32) -> u32;
    }
    let started = WATCH.get_or_init(|| {
        std::thread::Builder::new()
            .name("network-change".into())
            .spawn(|| {
                let (mut fd, mut token) = (-1, 0);
                // SAFETY: `name` is a static NUL-terminated C string and `&mut fd` / `&mut token`
                // are valid writable `i32` out-pointers; libnotify owns `fd` until `notify_cancel`.
                if unsafe { notify_register_file_descriptor(c"com.apple.system.config.network_change".as_ptr(), &mut fd, 0, &mut token) } != 0 {
                    return;
                }
                if fd < 0 {
                    // SAFETY: `notify_register_file_descriptor` succeeded and initialized `token`.
                    unsafe { notify_cancel(token) };
                    return;
                }
                // SAFETY: `fd` is a valid non-negative descriptor opened by libnotify and kept live
                // until `notify_cancel(token)` below; `ManuallyDrop` ensures `File` never closes it.
                let mut file = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(fd) });
                let mut wake_list = Vec::new();
                while file.read_exact(&mut [0; 4]).is_ok() {
                    opencode_kit::client::Server::wake_reconnects();
                    opencode_kit::client::verify_streams();
                    {
                        let mut windows = WINDOWS.lock().unwrap();
                        windows.retain(|w| {
                            if let Some(w) = w.upgrade() {
                                wake_list.push(w);
                                true
                            } else {
                                false
                            }
                        });
                    }
                    for w in wake_list.drain(..) {
                        w.changed.store(true, Ordering::Release);
                        (w._wake)();
                    }
                }
                // SAFETY: `token` was created by `notify_register_file_descriptor` above, `file`
                // (wrapped in `ManuallyDrop`) is no longer used, and `notify_cancel` closes `fd` once.
                unsafe { notify_cancel(token) };
            })
            .is_ok()
    });
    if !started {
        return None;
    }
    let w = Arc::new(Change { changed: AtomicBool::new(false), _wake: wake });
    WINDOWS.lock().unwrap().push(Arc::downgrade(&w));
    Some(w)
}
