//! Standalone `OpenCode Browser Engine` CEF 156 sidecar daemon.
//!
//! Listens on a private Unix domain socket (AF_UNIX on Windows too), streams GPU frames (2x
//! Retina `IOSurface`s over Mach ports on macOS, D3D11 shared textures on Windows), survives UI
//! hot-reloads (15s reconnect grace window), and exits cleanly after 300s with 0 tabs.
//!
//! The main thread sleeps until something happens: a message from the app, a connection, or
//! the time CEF asked to do its work at (`external_message_pump`). Nothing polls.

mod context;
#[cfg(windows)]
mod d3d_frames;
mod downloads;
#[cfg(target_os = "linux")]
mod dmabuf_frames;
mod engine;
mod extensions;
#[cfg(target_os = "linux")]
mod glib_pump;
pub mod helper;
mod host_clipboard;
mod output;
mod permissions;
mod handlers;
mod ime_bounds;
mod keys;
#[cfg(target_os = "linux")]
mod linux_gpu;
#[cfg(target_os = "linux")]
mod linux_sandbox;
#[cfg(target_os = "macos")]
mod mac_app;
#[cfg(target_os = "macos")]
mod mac_popup;
#[cfg(target_os = "macos")]
mod mach_tx;
mod agent;
mod cdp_ledger;
mod cef_runtime;
mod clear_storage;
mod clipboard_gate;
mod cookie_batch;
mod cookies;
mod cpu_transport;
mod diagnostics;
mod favicon;
mod frame_authority;
mod frame_crop;
mod find;
mod input_fps;
mod input_guard;
mod media_gate;
mod notification_gate;
mod menu;
mod menu_extras;
#[cfg(windows)]
mod modal_pump;
mod passkeys;
mod popup_paint;
mod preview;
mod profile;
mod prompts;
mod selection;
mod startup;
mod tab_client;
mod wire;

#[cfg(not(unix))]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use uds_windows::UnixStream;

use crate::engine::{CefRuntime, EngineManager};
use crate::wire::HostMsg;

/// How long the engine waits for its app to come back after it disconnected without a Shutdown.
const RECONNECT_GRACE: Duration = Duration::from_secs(15);
/// How long the engine stays up with no tab open, so a page opened again soon starts at once.
const EMPTY_GRACE: Duration = Duration::from_secs(300);
/// Maximum queued host events or native run-loop iterations (macOS `CFRunLoop`, Linux GLib)
/// drained per main-loop turn so no single hot producer can starve CEF work or incoming IPC.
const MAX_DRAIN: usize = 64;
/// Fallback safety cap during `PumpState::Burst` (~62.5 Hz floor; `Event::Pump`-announced work
/// drives 60-120+ fps immediately). Chromium doesn't announce all of a new page's work
/// (cefclient pumps every 33 ms for that reason, always), and with only the 1 s cap a new tab's
/// first frame came 1.3-2.4 s after it opened instead of ~0.4 s.
const BURST_PUMP_DELAY: Duration = Duration::from_millis(16);
/// How long `PumpState::Burst` stays active after host, extension, or (on macOS) navigation
/// activity before relaxing to the idle safety cap.
#[cfg(not(target_os = "macos"))]
const BURST_FOR: Duration = Duration::from_secs(3);
#[cfg(target_os = "macos")]
const BURST_FOR: Duration = Duration::from_secs(2);
/// Safety fallback cap on macOS while an awake tab is still settling (loading, awaiting
/// first-frame acceptance, hosting an extension popup, or holding a pending pick/passkey/resize
/// settle timer); `Event::Pump`-announced work still wakes immediately at 60-120+ fps.
#[cfg(target_os = "macos")]
const AWAKE_SETTLING_PUMP_DELAY: Duration = Duration::from_millis(100);
/// Steady safety fallback cap while at least one tab is awake and settled (1 Hz across all
/// platforms); `Event::Pump`-announced work still wakes immediately at 60-120+ fps.
const AWAKE_IDLE_PUMP_DELAY: Duration = Duration::from_secs(1);
/// Safety fallback cap when zero tabs are awake while background work (extensions, downloads,
/// cookie wipes/mirrors/gates, passkey holds, or input-guard probes) is still in flight.
const DORMANT_PUMP_DELAY: Duration = Duration::from_secs(1);
/// Poll cadence while a Windows tab waits for the host's release fence to free a texture slot.
const FRAME_RETRY: Duration = Duration::from_millis(2);

/// What wakes the main thread.
pub enum Event {
    /// Connection `id`, and the half the engine writes to; its messages follow as `Host`.
    Connected { id: u64, writer: UnixStream },
    Disconnected { id: u64 },
    Host { id: u64, msg: Box<HostMsg> },
    /// CEF wants `cef::do_message_loop_work` in this many milliseconds (now when 0 or less).
    Pump(i64),
    /// Background parallel SHA-256 tree verification finished for startup `--extension` specs.
    ExtensionsVerified(extensions::integrity::StartupExtensions),
    /// Main-frame metadata update for a non-isolated tab (feeds extension `tabs`/`webNavigation`).
    TabMeta {
        tab_id: u64,
        url: Option<String>,
        title: Option<String>,
        loading: Option<bool>,
        audible: Option<bool>,
    },
    /// Frame-level navigation signal for `chrome.webNavigation` (main frame + subframes).
    WebNav(extensions::web_nav::WebNavSignal),
    /// Linux: a tab's frames can't come the way they do.
    #[cfg(target_os = "linux")]
    FramesFailed(dmabuf_frames::Failure),
    /// Host granted bounded shared-memory ring slots for a tab's software OSR frames.
    CpuShmGrant { id: u64, grant: cpu_transport::ShmGrantPayload },
}

/// Explicit state machine governing the sidecar's safety fallback pump cadence.
///
/// Direct `Event::Pump(delay_ms)` callbacks from CEF's `on_schedule_message_pump_work` and
/// incoming host commands wake the loop immediately (`Event::Pump`-announced work drives
/// 60-120+ fps); this machine bounds only the maximum sleep interval between fallback turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PumpState {
    /// Zero awake tabs and no in-flight background work: no fallback cap (block in `rx.recv()`
    /// when no explicit deadline is armed).
    Dormant,
    /// Zero awake tabs with background work still in flight: 1 Hz safety cap.
    DormantPending,
    /// At least one awake tab with no recent burst, still awaiting load/frame/popup settle
    /// (100 ms safety cap on macOS).
    #[cfg(target_os = "macos")]
    AwakeSettling,
    /// At least one awake tab with no recent burst and all awake tabs settled (1 Hz cap).
    AwakeIdle,
    /// Active interaction, startup, navigation, or extension burst until `until` (16 ms cap).
    Burst { until: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PumpEvent {
    /// Host command, extension activity, or (on macOS) navigation occurred at `now`.
    Activity(Instant),
    /// Main loop turn evaluating whether a burst expired or tab/work readiness changed.
    Tick {
        now: Instant,
        has_awake: bool,
        dormant_work: bool,
        #[cfg(target_os = "macos")]
        awake_settled: bool,
    },
}

impl PumpState {
    /// Starts in `Burst` so initial CEF startup and first-tab paint settle quickly before
    /// relaxing to `AwakeIdle` or `Dormant`.
    fn new(now: Instant) -> Self {
        Self::Burst {
            until: now + BURST_FOR,
        }
    }

    /// Safety fallback pump cap for the current state (`None` when truly dormant).
    fn cap(self) -> Option<Duration> {
        match self {
            Self::Dormant => None,
            Self::DormantPending => Some(DORMANT_PUMP_DELAY),
            #[cfg(target_os = "macos")]
            Self::AwakeSettling => Some(AWAKE_SETTLING_PUMP_DELAY),
            Self::AwakeIdle => Some(AWAKE_IDLE_PUMP_DELAY),
            Self::Burst { .. } => Some(BURST_PUMP_DELAY),
        }
    }

    /// Whether the state is actively within its burst window at `now`.
    #[cfg(windows)]
    fn is_burst(self, now: Instant) -> bool {
        matches!(self, Self::Burst { until } if now < until)
    }
}

/// Pure transition function for [`PumpState`].
fn step_pump_cadence(state: &mut PumpState, event: PumpEvent) {
    match (*state, event) {
        (PumpState::Burst { until }, PumpEvent::Activity(now)) => {
            *state = PumpState::Burst {
                until: until.max(now + BURST_FOR),
            };
        }
        (_, PumpEvent::Activity(now)) => {
            *state = PumpState::Burst {
                until: now + BURST_FOR,
            };
        }
        (PumpState::Burst { until }, PumpEvent::Tick { now, .. }) if now < until => {}
        #[cfg(target_os = "macos")]
        (_, PumpEvent::Tick { has_awake: true, awake_settled: false, .. }) => {
            *state = PumpState::AwakeSettling;
        }
        (_, PumpEvent::Tick { has_awake: true, .. }) => {
            *state = PumpState::AwakeIdle;
        }
        (_, PumpEvent::Tick { has_awake: false, dormant_work: true, .. }) => {
            *state = PumpState::DormantPending;
        }
        (_, PumpEvent::Tick { has_awake: false, dormant_work: false, .. }) => {
            *state = PumpState::Dormant;
        }
    }
}

fn tick_pump_state(pump_state: &mut PumpState, manager: &EngineManager, now: Instant, has_awake: bool) {
    if matches!(*pump_state, PumpState::Burst { until } if now < until) {
        return;
    }
    step_pump_cadence(
        pump_state,
        PumpEvent::Tick {
            now,
            has_awake,
            dormant_work: !has_awake && manager.has_dormant_work(),
            #[cfg(target_os = "macos")]
            awake_settled: has_awake && manager.is_awake_settled(),
        },
    );
}

/// Whether something the engine waits for is there, and since when it isn't.
#[derive(Clone, Copy)]
enum Presence {
    Present,
    AbsentSince(Instant),
}

impl Presence {
    fn step(self, present: bool, now: Instant) -> Self {
        match (self, present) {
            (_, true) => Presence::Present,
            (Presence::Present, false) => Presence::AbsentSince(now),
            (absent, false) => absent,
        }
    }

    fn deadline(self, grace: Duration) -> Option<Instant> {
        match self {
            Presence::Present => None,
            Presence::AbsentSince(since) => Some(since + grace),
        }
    }
}

/// Windows CEF bootstrap entry point (`include/cef_sandbox_win.h::RunWinMain`): invoked by
/// CEF's `bootstrap.exe` (renamed to `opencode-browser-engine.exe`) for both the browser process
/// and every sandboxed subprocess (renderer, GPU, utility). Subprocesses MUST execute and return
/// from `cef::execute_process` immediately without touching files, sockets, pipes, or D3D11.
#[cfg(windows)]
#[allow(unsafe_code, non_snake_case)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn RunWinMain(
    h_instance: *mut std::ffi::c_void,
    _lp_cmd_line: *mut u16,
    _n_cmd_show: i32,
    sandbox_info: *mut std::ffi::c_void,
    _version_info: *mut std::ffi::c_void,
) -> i32 {
    assert!(
        !sandbox_info.is_null(),
        "Windows browser engine RunWinMain requires non-null sandbox_info from CEF bootstrap.exe"
    );
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let main_args = cef::MainArgs {
        instance: cef::sys::HINSTANCE(h_instance.cast()),
    };
    let mut helper_app = helper::new_helper_app();
    let exit_code = cef::execute_process(Some(&main_args), Some(&mut helper_app), sandbox_info.cast());
    if exit_code >= 0 {
        return exit_code;
    }
    run_browser(sandbox_info, Some(main_args))
}

/// Runs `f` inside a fresh macOS Objective-C autorelease pool so autoreleased AppKit objects
/// (including synthetic `NSEvent`s returned by `-[OpenCodeCefApplication currentEvent]`) drain
/// promptly instead of accumulating on the main thread across sustained IPC input.
#[cfg(target_os = "macos")]
#[inline]
fn in_autorelease_pool<T>(f: impl FnOnce() -> T) -> T {
    objc2::rc::autoreleasepool(|_| f())
}

#[cfg(not(target_os = "macos"))]
#[inline]
fn in_autorelease_pool<T>(f: impl FnOnce() -> T) -> T {
    f()
}

/// Runs `f` with synthetic macOS `-[OpenCodeCefApplication currentEvent]` enabled while outside
/// AppKit's `sendEvent:` and drained in an inner autorelease pool; no-op on other platforms.
#[cfg(target_os = "macos")]
pub(crate) use mac_app::with_synthetic_current_event;

#[cfg(not(target_os = "macos"))]
#[inline]
pub(crate) fn with_synthetic_current_event<R>(f: impl FnOnce() -> R) -> R {
    f()
}

pub fn run_browser(
    sandbox_info: *mut std::ffi::c_void,
    main_args_override: Option<cef::MainArgs>,
) -> i32 {
    // Keep an outer pool over startup and shutdown (`CefRuntime::initialize` / `Drop`), while the
    // loop below creates and drains inner pools around each dispatched event and pump step.
    in_autorelease_pool(|| run_browser_inner(sandbox_info, main_args_override))
}

fn run_browser_inner(
    sandbox_info: *mut std::ffi::c_void,
    main_args_override: Option<cef::MainArgs>,
) -> i32 {
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = startup::handle_early_probe(&args) {
        return code;
    }
    let startup = startup::StartupArgs::parse(&args);
    let trace = startup.trace;
    let step = |name: &str| trace.step(name);
    step("main");

    // Linux: verify OS sandbox availability via single-threaded `fork()` + `unshare()` strictly
    // BEFORE `reserve_unix_fds()`, `UnixListener::bind`, or `CdpPipe::create` (which spawns
    // reader/writer threads when `--extension` is passed).
    #[cfg(target_os = "linux")]
    let _ = linux_sandbox::probe();

    #[cfg(windows)]
    startup::end_children_with_engine();
    #[cfg(windows)]
    let mut high_res_timer = startup::HighResTimer::new();
    let ext_specs = startup.ext_specs;
    // Unix: reserve FDs 3 and 4 BEFORE `UnixListener::bind` so the IPC socket lands on FD >= 5
    // and is never clobbered when `CdpPipe::create` places Chromium's pipe ends on FDs 3 and 4.
    if !ext_specs.is_empty() {
        extensions::pipe::reserve_unix_fds();
    }
    let sock_path = startup.sock_path;
    let listener = startup::bind_socket(&sock_path);
    step("listening");

    // Prepare profile and Unix `TMPDIR` strictly single-threaded BEFORE spawning ANY worker
    // thread pool (`PreviewRegistry` / `preview-io-*`, `CdpPipe`, `engine-ext-verify`,
    // `engine-sock-accept`), `NSApplication`, or CEF.
    let profile = profile::Profile::open();
    let profile_temp = match startup::prepare_profile_temp(&profile) {
        Ok(temp) => temp,
        Err(err) => {
            eprintln!("browser engine: {err}");
            if !ext_specs.is_empty() {
                extensions::pipe::release_reserved_unix_fds();
            }
            drop(listener);
            let _ = std::fs::remove_file(&sock_path);
            return 1;
        }
    };

    // Lossless unbounded control event channel (`TabMeta`, `Pump`, `FramesFailed`, `Host` control
    // messages are never dropped and never wait behind preview stream bytes).
    let (events, rx) = mpsc::channel::<Event>();

    // Fast (<1 ms) pre-CEF preparation: validate only MV3 manifest + key->id and write 100-byte
    // inert exemption stubs (0 perms, 0 scripts, 0 DNR) so `--disable-extensions-except` locks
    // Chromium's exemption set without adding ~1.7 s to `cef::initialize()`.
    let prepared = extensions::integrity::prepare_startup_stubs(&ext_specs, &profile.root);
    let mut pre_rejected = prepared.pre_rejected_ids;
    let mut stub_root = prepared.stub_root;
    let mut stub_lock = prepared.stub_lock;
    let mut stub_dirs = prepared.stub_dirs;
    let mut stub_dirs_by_id = prepared.stub_dirs_by_id;
    let mut candidates = prepared.candidates;

    // Create the private in-process anonymous CDP pipe BEFORE spawning any threads or
    // `cef::initialize` (single-threaded on Unix so `dup2` + `FD_CLOEXEC` has zero fork race).
    // Fail closed to `--disable-extensions` if pipe creation fails (`review-rd274.md` §7).
    let ext_pipe_bundle = if !stub_dirs.is_empty() {
        let created = extensions::pipe::CdpPipe::create(events.clone());
        if created.is_none() {
            for cand in std::mem::take(&mut candidates) {
                pre_rejected.push(cand.id);
            }
            stub_dirs.clear();
            stub_dirs_by_id.clear();
            drop(stub_lock.take());
            if let Some(root) = stub_root.take() {
                extensions::integrity::cleanup_stub_root(&root);
            }
            extensions::pipe::release_reserved_unix_fds();
        }
        created
    } else {
        if !ext_specs.is_empty() {
            extensions::pipe::release_reserved_unix_fds();
        }
        None
    };
    let io_pipes_switch = ext_pipe_bundle
        .as_ref()
        .and_then(|(p, _, _)| p.io_pipes_switch().map(str::to_owned));

    // Linux: plan Ozone + dmabuf render node and pin Chromium's Vulkan device selection
    // (skipped completely on negotiated software OSR launch mode).
    #[cfg(target_os = "linux")]
    let linux_node = {
        let node = linux_gpu::plan(startup.dmabuf_device.clone(), startup.launch_mode);
        if let Some(ref render_node) = node {
            linux_gpu::pin_vulkan_device(render_node);
        }
        node
    };

    // Full parallel hardware-accelerated SHA-256 tree verification runs concurrently with
    // `cef::initialize()` (~35-60 ms hidden completely behind CEF's ~135 ms init).
    if !candidates.is_empty() {
        let verify_tx = events.clone();
        let verify_stub_root = stub_root.clone();
        let _ = std::thread::Builder::new()
            .name("engine-ext-verify".into())
            .spawn(move || {
                let res = extensions::integrity::verify_candidates_parallel(
                    candidates,
                    verify_stub_root.as_deref(),
                );
                let _ = verify_tx.send(Event::ExtensionsVerified(res));
            });
    }
    let previews = preview::PreviewRegistry::new();
    let client_writer: Arc<Mutex<Option<(u64, Arc<UnixStream>)>>> = Arc::default();
    startup::accept_connections(listener, events.clone(), Arc::clone(&previews));

    let launch_mode = startup.launch_mode;
    if let Some(reason) = launch_mode.reason() {
        eprintln!("browser engine: launch_mode=software ({reason})");
    }
    let adapter_luid = startup.adapter_luid;
    let locale = startup.locale;
    // Windows: the D3D11 device frames are copied on (tens of ms) is made beside CEF's start
    // unless negotiated software OSR mode was requested.
    #[cfg(windows)]
    let gpu = std::thread::Builder::new()
        .name("engine-gpu".into())
        .spawn(move || (!launch_mode.is_software()).then(|| d3d_frames::Gpu::new(adapter_luid)).flatten())
        .expect("spawn engine-gpu");
    // Linux: the app's render node when it imports dmabufs; the EGL context frames are copied
    // with is made beside CEF's start too.
    #[cfg(target_os = "linux")]
    let gpu = std::thread::Builder::new()
        .name("engine-gpu".into())
        .spawn(move || linux_node.map(|node| dmabuf_frames::Gpu::new(&node)))
        .expect("spawn engine-gpu");
    let _cef = CefRuntime::initialize(
        profile,
        profile_temp,
        adapter_luid,
        launch_mode,
        locale.as_deref(),
        &stub_dirs,
        stub_root.clone(),
        stub_lock,
        io_pipes_switch,
        events.clone(),
        sandbox_info,
        main_args_override,
    );
    context::lockdown_global_native_messaging();
    let menu_storage_dir = _cef.download_roots().profile.join("opencode-ext-menus");
    let ext_host = ext_pipe_bundle.map(|(pipe, rx_in, wake)| {
        pipe.mark_adopted_by_cef();
        extensions::ExtensionHost::new(
            pipe,
            rx_in,
            wake,
            stub_dirs_by_id,
            stub_root.clone(),
            Some(menu_storage_dir),
        )
    });
    step("cef_initialized");
    #[cfg(windows)]
    modal_pump::install();

    let (out_tx, out_rx) = output::Output::channel();
    {
        let writer_slot = client_writer.clone();
        std::thread::Builder::new()
            .name("engine-sock-tx".into())
            .spawn(move || {
                for (msg, fds) in out_rx {
                    let Some((id, stream)) = writer_slot.lock().unwrap().clone() else { continue };
                    let Ok(mut line) = serde_json::to_vec(&msg) else { continue };
                    line.push(b'\n');
                    #[cfg(unix)]
                    let written = output::write_with_fds(&stream, &line, &fds);
                    #[cfg(not(unix))]
                    let written = {
                        let _ = fds;
                        let mut writer = stream.as_ref();
                        writer.write_all(&line)
                    };
                    if written.is_err() {
                        let mut guard = writer_slot.lock().unwrap();
                        if guard.as_ref().is_some_and(|(current, _)| *current == id) {
                            *guard = None;
                        }
                    }
                }
            })
            .expect("spawn engine-sock-tx");
    }

    #[cfg(windows)]
    let mut manager = EngineManager::new(
        out_tx,
        _cef.download_roots(),
        events.clone(),
        previews,
        launch_mode,
        gpu.join().ok().flatten(),
        ext_host,
        pre_rejected,
    );
    #[cfg(target_os = "linux")]
    let mut manager = EngineManager::new(
        out_tx,
        _cef.download_roots(),
        events.clone(),
        previews,
        launch_mode,
        linux_gpu::transport(gpu.join().ok().flatten()),
        ext_host,
        pre_rejected,
    );
    #[cfg(target_os = "macos")]
    let mut manager = EngineManager::new(
        out_tx,
        _cef.download_roots(),
        events.clone(),
        previews,
        launch_mode,
        ext_host,
        pre_rejected,
    );
    step("manager");
    let mut first_message = true;
    let mut active_conn_id: u64 = 0;
    let start = Instant::now();
    let (mut client, mut tabs) = (Presence::AbsentSince(start), Presence::AbsentSince(start));
    let mut pump_at = Some(start);
    let mut last_pump = start;
    let mut pump_state = PumpState::new(start);

    // One event: false when the engine should stop.
    macro_rules! dispatch {
        ($event:expr) => {
            in_autorelease_pool(|| match $event {
                Event::Connected { id, writer } => {
                    if active_conn_id != 0 {
                        manager.on_host_disconnected();
                    }
                    active_conn_id = id;
                    if let Some((_, old)) = client_writer.lock().unwrap().replace((id, Arc::new(writer))) {
                        let _ = old.shutdown(std::net::Shutdown::Both);
                    }
                    true
                }
                Event::Disconnected { id } => {
                    let disconnected_current = {
                        let mut writer = client_writer.lock().unwrap();
                        if writer.as_ref().is_some_and(|(current, _)| *current == id) {
                            *writer = None;
                            true
                        } else {
                            false
                        }
                    };
                    if active_conn_id == id {
                        active_conn_id = 0;
                    }
                    if disconnected_current {
                        manager.on_host_disconnected();
                    }
                    true
                }
                Event::Host { id, msg } => {
                    if id != active_conn_id {
                        true
                    } else {
                        let now = Instant::now();
                        step_pump_cadence(&mut pump_state, PumpEvent::Activity(now));
                        if matches!(
                            msg.as_ref(),
                            HostMsg::Wheel { .. }
                                | HostMsg::MouseMove { .. }
                                | HostMsg::MouseButton { .. }
                                | HostMsg::Key { .. }
                                | HostMsg::CopySelection { .. }
                                | HostMsg::ConfirmCut { .. }
                                | HostMsg::ConfirmClipboardWrite { .. }
                                | HostMsg::EditCmd { .. }
                                | HostMsg::PasteText { .. }
                                | HostMsg::Ime { .. }
                        ) {
                            pump_at = Some(now);
                        }
                        if std::mem::take(&mut first_message) {
                            step("first_message");
                        }
                        manager.handle(*msg)
                    }
                }
                #[cfg(target_os = "linux")]
                Event::FramesFailed(failure) => {
                    manager.frames_failed(failure);
                    true
                }
                Event::CpuShmGrant { id, mut grant } => {
                    if id == active_conn_id {
                        let now = Instant::now();
                        step_pump_cadence(&mut pump_state, PumpEvent::Activity(now));
                        pump_at = Some(now);
                        manager.handle_cpu_shm_grant(grant);
                    } else {
                        grant.close_validated_handles();
                    }
                    true
                }
                Event::Pump(delay_ms) => {
                    if let Some(at) = Instant::now().checked_add(Duration::from_millis(delay_ms.max(0) as u64)) {
                        pump_at = Some(pump_at.map_or(at, |current| current.min(at)));
                    }
                    true
                }
                Event::ExtensionsVerified(startup) => {
                    step("extensions_verified");
                    let now = Instant::now();
                    step_pump_cadence(&mut pump_state, PumpEvent::Activity(now));
                    pump_at = Some(now);
                    manager.on_extensions_verified(startup);
                    true
                }
                Event::TabMeta { tab_id, url, title, loading, audible } => {
                    manager.on_tab_meta(tab_id, url, title, loading, audible);
                    true
                }
                Event::WebNav(sig) => {
                    #[cfg(target_os = "macos")]
                    step_pump_cadence(&mut pump_state, PumpEvent::Activity(Instant::now()));
                    manager.on_web_navigation(sig);
                    true
                }
            })
        };
    }

    'run: loop {
        // What already waits goes before CEF's work, so the app's first messages (Hello, the tab
        // it opens) don't queue behind it; at most a turn's worth, so CEF's work keeps its turn.
        for _ in 0..MAX_DRAIN {
            match rx.try_recv() {
                Ok(event) => {
                    if !dispatch!(event) {
                        break 'run;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break 'run,
            }
        }
        if in_autorelease_pool(|| manager.poll_extensions()) {
            let now = Instant::now();
            step_pump_cadence(&mut pump_state, PumpEvent::Activity(now));
            pump_at = Some(now);
        }
        let now = Instant::now();
        let has_awake = manager.has_awake_tabs();
        tick_pump_state(&mut pump_state, &manager, now, has_awake);
        let pump_due = pump_at.is_some_and(|at| at <= now);
        let cap_due = pump_state.cap().is_some_and(|cap| now.saturating_duration_since(last_pump) >= cap);
        let cookie_due = manager.next_cookie_wake(now, has_awake).is_some_and(|at| at <= now);
        if pump_due || cap_due || cookie_due {
            if pump_due {
                pump_at = None;
            }
            last_pump = now;
            #[cfg(not(windows))]
            in_autorelease_pool(cef::do_message_loop_work);
            // A person's print dialog keeps this call until it closes: meanwhile its loop runs
            // the engine's turn (`modal_pump`), so the app's messages and the other tabs go on.
            #[cfg(windows)]
            {
                let mut stop = false;
                modal_pump::work(&mut || {
                    while let (false, Ok(event)) = (stop, rx.try_recv()) {
                        stop = !dispatch!(event);
                    }
                    cef::do_message_loop_work();
                    manager.poll_picks();
                    manager.release_passkey_held();
                    manager.poll_frames();
                });
                if stop {
                    break 'run;
                }
            }
            in_autorelease_pool(|| {
                manager.poll_picks();
                manager.release_passkey_held();
            });
        }
        #[cfg(target_os = "macos")]
        let run_loop_hit_cap = in_autorelease_pool(|| mac_app::drain_run_loop(MAX_DRAIN));
        #[cfg(target_os = "linux")]
        let run_loop_hit_cap = glib_pump::drain(MAX_DRAIN);
        in_autorelease_pool(|| manager.poll_frames());

        let connected = client_writer.lock().unwrap().is_some();
        client = client.step(connected, now);
        tabs = tabs.step(!manager.is_empty(), now);
        let quit_at = [client.deadline(RECONNECT_GRACE), tabs.deadline(EMPTY_GRACE)].into_iter().flatten().min();
        if quit_at.is_some_and(|at| at <= now) {
            break;
        }
        let has_awake = manager.has_awake_tabs();
        tick_pump_state(&mut pump_state, &manager, now, has_awake);
        let cap = pump_state.cap();
        let frame_wake = manager.next_frame_wake(now, FRAME_RETRY);
        let cookie_wake = manager.next_cookie_wake(now, has_awake);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let wake = {
            let mut cap_at = cap.map(|c| last_pump + c);
            if run_loop_hit_cap {
                let burst_at = now + BURST_PUMP_DELAY;
                cap_at = Some(cap_at.map_or(burst_at, |at| at.min(burst_at)));
            }
            [pump_at, cap_at, quit_at, frame_wake, cookie_wake]
                .into_iter()
                .flatten()
                .min()
        };
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let wake = {
            let fallback = cap.map(|c| now + c);
            let pump_wake = if pump_state == PumpState::DormantPending {
                [pump_at, fallback].into_iter().flatten().min()
            } else {
                pump_at.or(fallback)
            };
            [pump_wake, quit_at, frame_wake, cookie_wake]
                .into_iter()
                .flatten()
                .min()
        };
        #[cfg(windows)]
        high_res_timer.sync(
            pump_state.is_burst(now)
                || frame_wake.is_some_and(|at| at.saturating_duration_since(now) < Duration::from_millis(50))
                || pump_at.is_some_and(|at| at.saturating_duration_since(now) < Duration::from_millis(50)),
        );
        let event = match wake {
            Some(wake) => {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                let wait = wake.saturating_duration_since(Instant::now());
                #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                let wait = wake.saturating_duration_since(now);
                match rx.recv_timeout(wait) {
                    Ok(event) => event,
                    Err(RecvTimeoutError::Timeout) => {
                        if pump_at.is_none() {
                            pump_at = Some(Instant::now());
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(event) => event,
                Err(_) => break,
            },
        };
        if !dispatch!(event) {
            break;
        }
    }
    manager.shutdown_extensions();
    let _ = std::fs::remove_file(&sock_path);
    0
}
