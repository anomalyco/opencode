//! OpenCode Desktop in Rune: OpenCode's home and session pages in Rune, live against the local OpenCode server or
//! from a synthetic fixture. Live, it sends prompts, answers permission requests and questions,
//! stops runs and starts sessions (`--read-only` turns all of that off).

/// mimalloc commits each medium and large page whole when a thread heap takes it; on demand it
/// commits a page only as blocks are carved from it. Every thread that allocates holds such pages
/// for its size classes, mostly untouched: on Home this is 60-75 MB of commit charge that is never
/// written (private bytes ~205 MB to ~145 MB, the private working set unchanged).
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[allow(unsafe_code)]
fn commit_pages_on_demand() {
    unsafe extern "C" {
        fn mi_version() -> std::ffi::c_int;
        fn mi_option_set(option: std::ffi::c_int, value: std::ffi::c_long);
    }
    // Verified against vendor/libmimalloc-sys/c_src/mimalloc/v3/include/mimalloc.h (3.3):
    //   15 = mi_option_purge_delay (line 455; default 1000 ms -> 250 ms for faster OS decommit)
    //   40 = mi_option_page_commit_on_demand (line 480; 1 = commit pages in 16 KiB steps on demand)
    // Leave `mi_option_arena_max_object_size` (45, line 485) at its default on Linux where OS
    // granularity (4/16 KiB) < 64 KiB alignment climbs `_mi_os_get_aligned_hint` monotonically up
    // to 30 TiB and allocates permanent 64 KiB `page-map` submaps (v3/src/page-map.c:321-355).
    // Leave `mi_option_page_reclaim_on_free` (35, line 475) at its upstream default of 0: empty
    // abandoned pages are still freed unconditionally in `v3/src/free.c:382`, while setting it to 1
    // eagerly pulls up to 32 partially-live foreign worker pages per small/medium size class into the
    // freeing UI thread's active queue (`v3/src/free.c:334-352`), spraying long-lived UI objects across
    // them (+42.2 MB rest / +50.5 MB active Private WS in cross-thread churn A/B, +13% alloc time).
    // `mi_option_arena_purge_mult` (line 464) already defaults to 1 in v3/src/options.c:149.
    // Guarded on mimalloc 3.3 so a later version with renumbered options is never misconfigured.
    // SAFETY: plain calls into the linked mimalloc before worker threads spin up.
    unsafe {
        if mi_version() / 100 == 303 {
            mi_option_set(15, 250);
            mi_option_set(40, 1);
        }
    }
    opencode_plugin_runtime::tasks::configure_on_idle(collect_thread_heap);
}

/// No-op on Windows and macOS: `std::alloc::System` runs on `SegmentHeap` (Windows, via
/// `apps/desktop/assets/windows/app.manifest`, #2685) or `libmalloc` / `xzone_malloc` (macOS),
/// both of which commit and scavenge OS pages automatically across threads.
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn commit_pages_on_demand() {}

/// Per-thread idle cleanup registered with `rune::task::on_idle` on all native targets: drops
/// idle thread-local libzstd contexts (`~670 KiB+` C `malloc` per thread) across `opencode-fetch`,
/// shared task-pool workers, and `rune::task::idle()` loops, then collects mimalloc heaps on Linux.
#[cfg(not(target_arch = "wasm32"))]
fn on_worker_idle() {
    opencode_kit::model::release_tls_zstd_contexts();
    collect_thread_heap();
}

/// Collects the calling thread's mimalloc heap (`mi_collect(true)`, including full-page
/// cross-thread frees and retired pages) and purges free arena slices back to the OS on Linux.
/// Called by long-lived worker threads before parking, on tab close, and by active 30-second
/// sweeps on heap drops or periodic overhead intervals.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[allow(unsafe_code)]
pub(crate) fn collect_thread_heap() {
    unsafe extern "C" {
        fn mi_collect(force: bool);
    }
    // SAFETY: a plain call into the linked mimalloc for the calling thread's theap.
    unsafe { mi_collect(true) }
}

/// No-op on Windows (`SegmentHeap`) and macOS (`libmalloc` / `xzone_malloc`): both scavenge
/// freed OS pages automatically across threads without per-thread collection.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn collect_thread_heap() {}

/// Non-forced mimalloc thread-heap collection (`mi_collect(false)`) for active periodic sweeps
/// on Linux: reclaims abandoned segments without synchronously purging OS pages.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[allow(unsafe_code)]
pub(crate) fn purge_free_pages_soft() {
    unsafe extern "C" {
        fn mi_collect(force: bool);
    }
    // SAFETY: a plain call into the linked mimalloc for the calling thread's theap.
    unsafe { mi_collect(false) }
}

/// No-op on Windows (`SegmentHeap`) and macOS (`libmalloc` / `xzone_malloc`): Windows trims
/// front-end `SegmentHeap` / NT-heap LFH & VS caches off the UI thread via
/// `optimize_windows_heaps_bg`, runs gated off-UI backend compaction via `compact_windows_heap_bg`,
/// and compacts on all-windows-idle `App::on_rest` via `purge_free_pages`.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn purge_free_pages_soft() {}

#[cfg(target_os = "windows")]
static WIN_HEAP_OPT_RUNNING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "windows")]
struct WinHeapOpGuard;

#[cfg(target_os = "windows")]
impl Drop for WinHeapOpGuard {
    fn drop(&mut self) {
        WIN_HEAP_OPT_RUNNING.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(target_os = "windows")]
fn try_acquire_win_heap_op() -> Option<WinHeapOpGuard> {
    use std::sync::atomic::Ordering;
    WIN_HEAP_OPT_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .ok()
        .map(|_| WinHeapOpGuard)
}

/// Trims front-end LFH/VS allocation caches and decommits already-freed pages across eligible
/// Windows process heaps via `HeapSetInformation(NULL, HeapOptimizeResources, ...)` without
/// calling `HeapCompact`, `EmptyWorkingSet`, or `SetProcessWorkingSetSizeEx`. Synchronous;
/// called only under `WIN_HEAP_OPT_RUNNING` inside `purge_free_pages`, `optimize_windows_heaps_bg`,
/// and `compact_windows_heap_bg`.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn optimize_windows_heaps() {
    // SAFETY: a null handle with `HeapOptimizeResources` is the documented form to trim front-end
    // allocation caches on eligible heaps in the process; `info` is initialized with
    // `HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION` and its exact byte size.
    unsafe {
        use windows_sys::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
        use windows_sys::Win32::System::SystemServices::{
            HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, HEAP_OPTIMIZE_RESOURCES_INFORMATION,
        };
        let info = HEAP_OPTIMIZE_RESOURCES_INFORMATION {
            Version: HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION,
            Flags: 0,
        };
        let _ = HeapSetInformation(
            std::ptr::null_mut(),
            HeapOptimizeResources,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of::<HEAP_OPTIMIZE_RESOURCES_INFORMATION>(),
        );
    }
}

/// Coalesces and decommits freed backend subsegments on the default Windows process heap via
/// `HeapCompact(GetProcessHeap(), 0)` (never calling `EmptyWorkingSet` or
/// `SetProcessWorkingSetSizeEx`).
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn compact_process_heap() {
    // SAFETY: `GetProcessHeap()` returns the process's default heap handle (checked non-null),
    // which lives for the entire process lifetime; `HeapCompact` acquires the heap lock before
    // coalescing and decommitting freed backend subsegments.
    unsafe {
        use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapCompact};
        let heap = GetProcessHeap();
        if !heap.is_null() {
            let _ = HeapCompact(heap, 0);
        }
    }
}

/// Schedules `optimize_windows_heaps` on a background task worker so active UI frames never block
/// on internal Windows heap locks. Overlapping requests are skipped while any Windows heap pass is
/// in flight.
#[cfg(target_os = "windows")]
pub(crate) fn optimize_windows_heaps_bg() {
    let Some(guard) = try_acquire_win_heap_op() else {
        return;
    };
    drop(rune::task::spawn("win-heap-opt", move || {
        let _guard = guard;
        optimize_windows_heaps();
    }));
}

/// Schedules `optimize_windows_heaps` followed by `compact_process_heap` on the
/// `"win-heap-compact"` background worker under the shared single-flight `WIN_HEAP_OPT_RUNNING`
/// guard. Invokes `run` with the synchronous compact function so the caller can wrap execution in
/// an unwind-safe completion guard and sample post-compaction memory off the UI thread. Returns
/// `false` without running `run` if another Windows heap pass is already in flight or spawning
/// fails.
#[cfg(target_os = "windows")]
pub(crate) fn compact_windows_heap_bg(run: impl FnOnce(fn()) + Send + 'static) -> bool {
    let Some(guard) = try_acquire_win_heap_op() else {
        return false;
    };
    fn compact_now() {
        optimize_windows_heaps();
        compact_process_heap();
    }
    rune::task::spawn("win-heap-compact", move || {
        let _guard = guard;
        run(compact_now);
    })
    .is_ok()
}

/// `App::rest`: on Linux, mimalloc collects this thread's heap and purges every free page now; on
/// Windows, acquires `WIN_HEAP_OPT_RUNNING` non-blockingly and runs `optimize_windows_heaps`
/// followed by `compact_process_heap` (skipping without blocking the UI thread if an off-UI
/// Windows heap pass is already in flight). Omitted on macOS where `libmalloc` / `xzone_malloc`
/// auto-scavenges 16 KiB magazines without risking `malloc_zone_pressure_relief` stalls across
/// animating sibling windows or Metal zones. (On Linux/glibc, Rune's own rest trim reclaims
/// C-library arenas off the UI thread via `App::trim_c_heap_at_rest(true)`.)
///
/// Returns `true` when the purge/compaction ran, or `false` on Windows if skipped because a
/// background heap worker already held `WIN_HEAP_OPT_RUNNING`.
#[cfg(all(not(target_arch = "wasm32"), not(target_os = "macos")))]
pub(crate) fn purge_free_pages() -> bool {
    collect_thread_heap();
    #[cfg(target_os = "windows")]
    {
        let Some(_guard) = try_acquire_win_heap_op() else {
            return false;
        };
        optimize_windows_heaps();
        compact_process_heap();
    }
    true
}

// A browser's requests speak ureq's API too (ureq-web), so the request code is the same there.
#[cfg(target_arch = "wasm32")]
extern crate ureq_web as ureq;

pub use session_view::{
    disclosure, fold, jump, line_reveal, odometer, palette, question_row,
    subagent_card as agent_rows_view, themes, turns,
};

mod compaction { pub use session_view::compaction::*; }
mod copied { pub use session_view::copied::*; }
mod turn_errors { pub use session_view::turn_errors::*; }
mod working { pub use session_view::working::*; }

#[allow(unused_imports)]
pub(crate) use opencode_platform::{askpass, telemetry, wall, wall_ms, web_fetch};

mod app;
mod dialogs;
mod exports;
mod kernel;
mod plugin_host;
mod session;
mod shell;
mod stories;
mod surfaces;
mod tick;
mod workspace;

use rune::AppSpec;

pub use app::{App, Source, TabStatus};
pub(crate) use app::{FIXTURE, arg, attended, auto_focus_composer, flag, harness_writes, headless, realtime};

#[cfg(feature = "frame-profile")]
#[path = "shell/diag/tab_profile.rs"]
mod tab_profile;
pub use shell::nav::route::Route;
pub use shell::panels;
pub use surfaces::automations;
pub use surfaces::code_view;
pub(crate) use stories::scenes::open_scene;
pub(crate) use tick::{poll, setup, visibility};
#[allow(unused_imports)]
pub(crate) use exports::*;
#[cfg(not(target_arch = "wasm32"))]
pub use workspace::lifecycle::launch::last_exit::{OomGuard, alloc_failed};

/// Configures extracted feature crates once per process (native and wasm32).
pub(crate) fn init_features() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        fn doc_lookup(key: &str) -> opencode_platform::DocLookup {
            match storage::doc(key) {
                opencode_storage::Lookup::Ready(v) => opencode_platform::DocLookup::Ready(v),
                opencode_storage::Lookup::Pending => opencode_platform::DocLookup::Pending,
            }
        }
        opencode_platform::storage::configure(opencode_platform::StoragePort {
            is_ready: storage::is_ready,
            attended,
            read_json: storage::json,
            write_json: storage::set_json,
            delete: storage::delete,
            doc: doc_lookup,
            load_docs: storage::load_docs,
            set_doc: storage::set_doc,
            hand_off_doc: storage::hand_off_doc,
        });
        opencode_storage::configure_runner(|op| storage::with_storage(op));
        keymap::init();
        rune_mcp::init();
        updater::init();
        settings::init();
        #[cfg(feature = "office")]
        office::init();
    });
}

/// The app's fonts (`packages/app/src/index.css`, `opencode#64797`): Inter (variable) for UI,
/// and OpenMono Regular (weights below 600), Bold (600 and up), and Italic eagerly at launch;
/// Nerd Fonts icons (`OpenMono-Icons.ttf`, 2.03 MiB) defer via `App::lazy_pua_fonts` until a PUA
/// glyph is shaped; optional raw OTF `CommitMono` cuts (1.05 MiB) register on demand via
/// zero-copy `Tx::add_static_font` only when selected. Packaged macOS builds (`bundle_assets`)
/// `mmap` eager and lazy PUA files from the bundle at launch (with PUA pages unfaulted and
/// unparsed until first PUA glyph) and open/`mmap` `CommitMono` files only when selected;
/// browsers embed only the default faces and fetch `LATE_FONTS` / `TERMINAL_FONTS` on demand
/// (`scripts/web.ps1`).
macro_rules! define_fonts {
    (eager: [$($e:literal),+], italic: [$($i:literal),+], terminal: [$($t:literal),+], commit: [$($c:literal),+]) => {
        #[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
        static FONTS: &[&[u8]] = &[
            $(include_bytes!(concat!("../assets/fonts/", $e)),)+
            $(include_bytes!(concat!("../assets/fonts/", $i)),)+
        ];
        #[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
        static LAZY_PUA_FONTS: &[&[u8]] = &[$(include_bytes!(concat!("../assets/fonts/", $t)),)+];
        #[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
        static COMMIT_FONTS: &[&[u8]] = &[$(include_bytes!(concat!("../assets/fonts/", $c)),)+];
        #[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
        const FONT_FILES: &[&str] = &[$($e,)+ $($i,)+];
        #[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
        const LAZY_PUA_FONT_FILES: &[&str] = &[$($t,)+];
        #[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
        const COMMIT_FONT_FILES: &[&str] = &[$($c,)+];
        #[cfg(target_arch = "wasm32")]
        static FONTS: &[&[u8]] = &[$(include_bytes!(concat!("../assets/fonts/", $e)),)+];
        #[cfg(target_arch = "wasm32")]
        pub(crate) const LATE_FONTS: &[&str] = &[$(concat!("fonts/", $i),)+ $(concat!("fonts/", $c),)+];
        #[cfg(target_arch = "wasm32")]
        pub(crate) const TERMINAL_FONTS: &[&str] = &[$(concat!("fonts/", $t),)+];
    };
}
define_fonts!(
    eager: ["InterVariable.ttf", "OpenMono-Regular.ttf", "OpenMono-Bold.ttf"],
    italic: ["OpenMono-Italic.ttf"],
    terminal: ["OpenMono-Icons.ttf"],
    commit: ["CommitMono-400-Regular.otf", "CommitMono-700-Regular.otf", "CommitMono-400-Italic.otf", "CommitMono-700-Italic.otf"]
);
#[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
fn map_font_files(files: &[&str]) -> Box<[&'static [u8]]> {
    files.iter().filter_map(|file| crate::bundle::map(&format!("fonts/{file}"))).collect()
}
#[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
pub(crate) fn fonts() -> &'static [&'static [u8]] {
    static MAPPED: std::sync::OnceLock<Box<[&'static [u8]]>> = std::sync::OnceLock::new();
    MAPPED.get_or_init(|| map_font_files(FONT_FILES))
}
#[cfg(any(target_arch = "wasm32", not(bundle_assets)))]
pub(crate) fn fonts() -> &'static [&'static [u8]] { FONTS }
#[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
pub(crate) fn lazy_pua_fonts() -> &'static [&'static [u8]] {
    static MAPPED: std::sync::OnceLock<Box<[&'static [u8]]>> = std::sync::OnceLock::new();
    MAPPED.get_or_init(|| map_font_files(LAZY_PUA_FONT_FILES))
}
#[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
pub(crate) fn lazy_pua_fonts() -> &'static [&'static [u8]] { LAZY_PUA_FONTS }
#[cfg(all(not(target_arch = "wasm32"), bundle_assets))]
pub(crate) fn commit_mono_fonts() -> &'static [&'static [u8]] {
    static MAPPED: std::sync::OnceLock<Box<[&'static [u8]]>> = std::sync::OnceLock::new();
    MAPPED.get_or_init(|| map_font_files(COMMIT_FONT_FILES))
}
#[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
pub(crate) fn commit_mono_fonts() -> &'static [&'static [u8]] { COMMIT_FONTS }

/// The app's spec: `init` makes its state (`App::new`, or `App::empty`).
pub(crate) fn spec(init: fn() -> App) -> AppSpec<App> {
    init_features();
    rune::text::set_face_weights(appearance::FACE_WEIGHTS);
    // Desktop's base.css sets `text-wrap-style: pretty` on every element.
    rune::text::set_pretty_wrap(true);
    AppSpec {
        scenes: stories::scenes(),
        fonts: fonts(),
        families: (appearance::UI_FONTS[0].family, appearance::CODE_FONTS[0].family),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(keys::on_key),
        ..AppSpec::new(launch::window_title(), (1280.0, 800.0), init, view::app)
    }
}

/// Unsteered ambient frame cap (Hz) for focused windows: live input (keys, pointer, scroll,
/// drags) and focus gain lift immediately to full display refresh rate, while unsteered
/// background motion (long streaming replies, loaders) paces cleanly at 60 Hz.
pub(crate) const AMBIENT_FPS: f32 = 60.0;
/// Frame cap (Hz) for visible unfocused workspace windows: keeps streaming transcripts live on
/// secondary displays without spinning unfocused windows at 120–160 Hz.
pub(crate) const UNFOCUSED_FPS: f32 = 30.0;
/// Frame cap (Hz) for visible unfocused utility/Settings windows.
pub(crate) const SETTINGS_UNFOCUSED_FPS: f32 = 15.0;

/// The app as it runs: its history, its storybook (⌘⇧D), its window chrome, and Rune's native
/// Metal backend (`RUNE_GPU_BACKEND=wgpu` draws with wgpu again, no rebuild).
pub(crate) fn rune_app(spec: AppSpec<App>) -> rune::App<App> {
    let app = rune::App::new(spec)
        .color_scheme(appearance::launch_color_scheme())
        .cpu_first(appearance::launch_cpu_first());
    // Office pages draw their Vello scenes into effect slots, and the new-session Easter egg its
    // pins and lodger; a window without one draws as Rune's default frame does.
    let app = app.compositor(compositor::AppCompositor::default());
    let app = menubar::install(
        app
            .gpu_backend(rune::GpuBackend::Metal)
            .ambient_fps(AMBIENT_FPS)
            .unfocused_fps(UNFOCUSED_FPS)
            // Windows: opt into Rune's drag-only synchronized resize path so top/left-edge drags
            // keep text anchored instead of lurching and right/bottom expansion stays in step with
            // the border instead of exposing a black gap (`RUNE_RESIZE_SYNC=0` stays an
            // unconditional runtime kill switch; ignored on macOS, Linux, web, headless, overlays,
            // and non-eligible Windows adapters).
            .resize_sync(rune::ResizeSync::On)
            .playground(stories::playground())
            .on_ime(|s, ime, _| s.panels_ime(ime))
            // On platforms where native OS pop-up menus are unsupported (Linux and Web/wasm32),
            // render Rune's text-field context menus and fallback pop-up menus with the app's
            // themed drawn popup menu.
            .on_field_menu(popup::on_rune_field_menu)
            .on_popup_menu(popup::on_rune_popup_menu)
            .on_focus(|s, focused, tx| {
                if !focused {
                    popup::dismiss_rune_fallback(s, tx);
                }
            })
            .on_open_url(deep_links::open)
            // A sleep stops the window's clock but not the wall's: snoozed tabs re-check on wake.
            .on_power(tabs::snooze::on_power)
            // The page's server's copy of the session data moves into the window whose turn it is.
            .turn_scope(servers::runtime::enter, servers::runtime::leave)
            .on_modifiers(view::home_modifiers)
            .on_visibility(visibility)
            .on_placement(App::on_window_placement)
            // Tab reaches every control on a Mac whatever its Keyboard navigation setting says,
            // as official's page does in Chromium: with the setting off (macOS's default), shipped
            // 2.2.7 Tabs through Home, Search sessions, New session, a reply's buttons and the
            // prompt, where AppKit's rule left only the prompt and the tab strip.
            .tab_visits_controls(true)
            // The composer's file-drag drop zone blurs what is behind it (the app's only
            // `backdrop_blur` surface; jump-to-latest uses its 92% `p.frost` tint directly to keep
            // macOS AFBC active). Rune compiles that pipeline on a low-priority thread once the
            // window rests (opt-in since rune#2006, per effect since rune#2011), so the first drag
            // does not wait for the GPU driver (~80-100 ms cold).
            // On Linux/glibc, C libraries (Mesa/Vulkan, GLib/GIO, fontconfig) still allocate via
            // glibc while Rust uses mimalloc; opt in to Rune's off-UI-thread malloc_trim, which
            // runs both on `App::on_rest` and every 30 s of sustained active drawing via
            // `RestEffect::TrimUnused`.
            .trim_c_heap_at_rest(true)
            .prewarm_effects(rune::PrewarmEffects::BACKDROP_BLUR)
            .titlebar(rune::Titlebar::new(view::TITLEBAR_H))
            .chrome(rune::Chrome {
                full_size_content: true,
                traffic_lights: Some((20.0, 25.0)),
                drag_regions: true,
            }),
    );
    #[cfg(not(target_arch = "wasm32"))]
    let app = app
        .lazy_pua_fonts(lazy_pua_fonts())
        .on_open_files(diag_viewer::on_open_files)
        .on_active_trim(App::active_trim);
    // Windows: a later launch's task flag from the Electron app's jump list (`deep_links::task`).
    #[cfg(windows)]
    let app = app.on_open_args(deep_links::open_args);
    app
}

/// The windows' last step on the way out (`rune::fast_exit`), on the UI thread once every window's
/// quit hook ran: the database's last write, an install-on-quit's helper
/// (it must exist before this process ends), the launch trace, then a training build's profile.
/// Rune's fast exit raises every thread to normal priority before the process ends itself, so an
/// idle one can't hold it.
#[cfg(not(target_arch = "wasm32"))]
fn quit_last() {
    // Run plugin `App.BeforeQuit` / `ctx.Disposing("quit")`, flush detached spawns, and clean temp dirs.
    plugin_host::finish_app_quit();
    // Release waiters on local server startup and stop the local daemon when the user turned
    // off "Keep running in the background" (`opencode#66499`).
    servers::sidecar::shutdown_on_quit(background_notice::should_stop_service_on_quit());
    // First, so its threads have left their writes by the time the process ends.
    browser_pane::installer::quit();
    #[cfg(feature = "office")]
    office::quit();
    rune::marks::mark("browser.engine.stopped");
    // Arm the exit deadline before `storage::close()` so a wedged storage join, flush, or
    // writer teardown can never bypass the process exit cap. Normal quit allows enough budget
    // for `storage::close()`'s bounded join/flush plus post-storage teardown. A training build
    // (`apps/desktop/scripts/pgo.ps1`) writes ~50 MB of counts last; on a loaded machine that
    // outlasted a short deadline and left truncated, unmergeable files. A macOS install-on-quit
    // verifies and swaps the staged `.app` before exit.
    let deadline = if cfg!(pgo_generate) {
        120
    } else if updater::installs_on_quit() {
        60
    } else {
        10
    };
    rune::exit_deadline(std::time::Duration::from_secs(deadline));
    // Landed and closed: the file's lock goes before the update helper takes over.
    storage::close();
    rune::marks::mark("storage.flushed");
    // A launch handed on while the app quit claims it now, unless an update replaces it.
    if !updater::installs_on_quit() {
        rune::release_instance();
    }
    // The engine's download had the storage's flush to stop in. What it writes is closed before
    // the process ends: left open, the process's own teardown closes it, with Defender's scan of a
    // half-written DLL inside that close (seconds before an update's helper sees the app gone).
    rune::marks::mark(if browser_pane::installer::quit_wait() { "browser.engine.closed" } else { "browser.engine.open" });
    updater::finish_quit();
    rune::marks::mark("quit.update_handed_off");
    launch::trace::finish(windows::opened());
    launch::write_profile();
}

/// Runs the native desktop application entrypoint.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_native() {
    // Before anything else starts: an AppImage update's install run ends here with no side effects.
    #[cfg(target_os = "linux")]
    launch::exit_after_appimage_install_if_asked();
    // Configure mimalloc on Linux before any `run_native` helper allocates on the main thread so
    // initial small pages commit in 16 KiB steps on demand (no-op on Windows/macOS system heaps).
    commit_pages_on_demand();
    // Release idle TLS libzstd contexts on all native platforms (and collect Linux mimalloc heaps)
    // before shared task-pool workers (`opencode-fetch`, `opencode-write`, `bg-drop`, retiring
    // burst workers) and `rune::task::idle()` loops park idle.
    rune::task::on_idle(on_worker_idle);
    // Before anything is started: what this process starts doesn't inherit the installer's layer.
    #[cfg(windows)]
    launch::compat_layer::shed();
    // And none of them holds the install folder as its working folder (an update renames it).
    #[cfg(windows)]
    launch::leave_install_folder();
    // The setup's run of a new install: the GPU's cache is made and nothing else starts.
    #[cfg(windows)]
    launch::warm_gpu_if_asked();
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    shell::memory_reclaim::bound_glibc_arenas();
    #[cfg(feature = "alloc-sites")]
    plugin_host::memory::register_reports();
    // A debug build COM starts for a proof's scratch toast activator (`LocalServer32`, whose
    // command line is fixed in the registry and whose environment is the user's) takes its
    // scratch root from the command line: it never runs without one. Release builds ignore it.
    #[cfg(debug_assertions)]
    if let Some(root) = std::env::args().find_map(|a| a.strip_prefix("--dirs-root=").map(str::to_owned)) {
        // SAFETY: the first thing `main` does, before any other thread exists.
        #[allow(unsafe_code)]
        unsafe { std::env::set_var("RUNE_DIRS_ROOT", root) };
    }
    launch::trace::begin();
    telemetry::launched();
    launch::attach_console();
    askpass::run_if_asked();
    init_features();
    #[cfg(windows)]
    updater::apply::run_if_asked();
    #[cfg(windows)]
    install::run_if_asked();
    launch::print_version_if_asked();
    #[cfg(feature = "office")]
    office::check_if_asked();
    launch::unwind_check_if_asked();
    if plugin_host::types::from_args() {
        return;
    }
    if genui::skill::maybe_cli() {
        return;
    }
    // The exe's own pages for this launch, asked for at once on a thread instead of one disk
    // read per page fault (a new build's first start, or memory pressure since the last one).
    #[cfg(any(windows, target_os = "linux"))]
    launch::image_pages::ask();
    // The app's state, read on its own thread beside the instance claim (`storage::start`). A
    // launch while the app runs hands its links (`deep_links`) to it and ends here.
    storage::start();
    // Only an argument on the app's own scheme is a link (`deep_links`): the value of
    // `--server http://…` isn't one, and a second launch with it still brings the window forward.
    rune::url_schemes([launch::product().scheme()]);
    // Drive's runs are their own instance, in folders of their own (`launch::drive`).
    let drive = launch::drive::requested();
    if !headless() && !drive && !rune::single_instance(&launch::instance_id()) {
        return launch::trace::finish(0);
    }
    storage::claimed();
    #[cfg(feature = "frame-profile")]
    if flag("--profile-tabs") {
        tab_profile::run();
        return;
    }
    // Start/discover the local OpenCode background service (`servers::sidecar`, official
    // `BackgroundService`) and ask for the first reads now (`launch::head_start`), unless the
    // local server is disabled via CLI/env override or the synchronized boot marker.
    if !headless() && !drive && !servers::local_server_disabled() {
        servers::sidecar::start();
        launch::head_start();
    }
    launch::last_exit::init_hooks();
    notifications::take_activation(rune::extra_args());
    // A jump list from before the swap from OpenCode Desktop's Electron app starts the app with a task flag.
    #[cfg(windows)]
    deep_links::take_startup(rune::extra_args());
    glyph_masks::start();
    // The first view's theme tokens (OpenCode's kit and the default theme's palette, both
    // appearances from one parse), built while the window is made rather than in its first frame.
    std::thread::Builder::new()
        .name("theme-warm".into())
        .spawn(|| {
            for dark in [true, false] {
                session_view::palette::kit(&session_view::palette::pal(dark));
            }
        })
        .ok();
    opencode_kit::client::set_download_dir(dirs::downloads());
    // With `HARNESS_OPEN_EXTERNAL_LOG` set, a debug build or a headless run records every external
    // open instead of making it; a window does so only in a harness run rooted in its own folders,
    // to a log inside that root.
    harness_log::configure(
        cfg!(debug_assertions) || headless() || drive,
        harness_writes()
            .then(|| std::env::var_os("RUNE_DIRS_ROOT"))
            .flatten()
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .as_deref(),
    );
    // Where the browser and office engines live follows this app's data root (no I/O until opened).
    if let Some(engine) = dirs::engine() {
        #[cfg(any(target_os = "macos", windows))]
        browser_pane::installer::set_home(engine.clone());
        #[cfg(feature = "office")]
        office::engine::set_home(engine);
    }
    // Drive's run has no window: none of a window launch's platform hooks (the Mac app's launch,
    // the notification identity, the GPU/font warm-ups, the app icon) apply.
    if drive {
        return launch::drive::run();
    }
    telemetry::startup("launch.platform", rune_mac::launch);
    telemetry::startup("launch.notifications", notifications::identify);
    #[cfg(not(target_os = "macos"))]
    if appearance::explicit_renderer_arg() != Some(settings::Renderer::Cpu) {
        telemetry::startup("launch.gpu", rune::prewarm_gpu);
    }
    // Windows: no GPU before the first frame. Rune paints it on the CPU and makes the window's GPU
    // on a below-normal thread once it's on screen, then hands over. Warming the GPU here put its
    // driver loads beside the launch's: the first frame came 8 ms and the first input 15 ms later
    // (p50, visible desktop), for a hand-over ~50 ms sooner that nobody sees.
    // Linux: warms fontconfig's shared collection and common fallback families (symbols, emoji,
    // CJK, monospace) on a background thread before the first frame so live layouts hit memory
    // instead of falling back asynchronously. No-op on macOS and Windows.
    telemetry::startup("launch.fonts", rune::text::prewarm_system_fonts);
    telemetry::startup("launch.icon", launch::apply_app_icon);
    if !headless() {
        launch::defer();
        // macOS: skip the desktop app's early `prewarm_gpu()` call when `Renderer::Cpu` or
        // `RUNE_CPU_FIRST=only` is active, after `launch::defer()` so the launch cache isn't
        // frozen early (`rune::run_windows`'s internal `LaunchConfig::for_windows` prewarm awaits
        // `RunOptions::cpu_first` upstream in `rune`).
        #[cfg(target_os = "macos")]
        if appearance::effective_launch_renderer() != settings::Renderer::Cpu {
            telemetry::startup("launch.gpu", rune::prewarm_gpu);
        }
        rune::marks::mark("windows.launch");
        // Quitting ends the process right after `quit_last`: no window, GPU device or allocation
        // is torn down (on Windows that was the graphics drivers' detach, hundreds of ms).
        rune::fast_exit(quit_last);
        // Every window saved at the last quit, each with its own tabs (`windows`).
        windows::launch();
        quit_last();
        return;
    }
    // The harness's `--realtime` probes launch as a window does: the server's first reads
    // wait for `on_ready`, which only a realtime run calls (after its first frame).
    if harness_writes() && realtime() {
        launch::defer();
    }
    #[cfg(target_os = "macos")]
    if appearance::effective_launch_renderer() != settings::Renderer::Cpu {
        telemetry::startup("launch.gpu", rune::prewarm_gpu);
    }
    let perf_handle = crate::shell::perf::WindowHandle::new();
    let perf_init = perf_handle.clone();
    let perf_obs = perf_handle.clone();
    let preview_popup = crate::view::tab_preview::PopupBridge::new();
    let (preview_init, preview_win, preview_rel) = (preview_popup.clone(), preview_popup.clone(), preview_popup);
    let app = rune_app(AppSpec { families: appearance::launch_families(), ..spec(App::new) })
        .init(move || {
            let mut s = App::new();
            crate::shell::perf::install(&mut s, perf_init);
            crate::view::tab_preview::install(&mut s, preview_init);
            s
        })
        .on_window(move |win| preview_win.on_window(win))
        .on_window_released(move |_| preview_rel.on_window_released());
    let handle = app.handle();
    let mut motion_log = motion_log::Log::default();
    let display_hz = std::rc::Rc::new(std::cell::Cell::new(None::<f64>));
    let display_hz_enc = display_hz.clone();
    let app = app
        .on_ready(move |_| {
            storage::presented();
            let wake = launch::inbox_waker(handle.clone());
            let browser = launch::browser_waker(handle.clone());
            handle.update_if(move |s, tx| {
                s.launch.inbox_wake = Some(wake);
                s.workspace_panes.browser.host.set_message_waker(browser);
                launch::ready(s, tx)
            });
        })
        .on_frame_observation_when(perf_handle.gate(), move |ev| perf_obs.observe(ev))
        .on_frame_encoded(move |f| {
            if let Some(hz) = f.refresh_hz() { display_hz_enc.set(Some(hz)); }
            telemetry::encoded(f);
            files::trace::frame(f);
        })
        .on_frame_drawn(move |rt| {
            appearance::confirm_renderer_frame();
            if let Some(hz) = display_hz.get() {
                rt.state.set_display_hz(hz);
                rt.state.workspace_panes.browser.host.set_display_hz(hz);
            }
            if let Some(frame) = telemetry::last_frame() { telemetry::drawn(rt.state.painted_session(), frame); }
            motion_log.frame(rt);
            shell::perf::on_frame_drawn(rt);
            diag_capture::on_frame_drawn(rt);
            crate::view::tab_preview::on_frame_drawn(&rt.state);
        })
        .on_focus(|s, focused, tx| {
            if !focused {
                popup::dismiss_rune_fallback(s, tx);
            }
            crate::view::tab_preview::on_window_focus(s, focused, tx);
        })
        .on_close(|s, _| {
            plugin_host::on_app_before_quit(Some(s));
            s.workspace_panes.browser.host.shutdown_sidecar();
            plugin_host::dispose_window(s, opencode_plugin_spec::DisposeReason::Quit);
            plugin_host::aux_windows::close_all(s);
            plugin_host::native::embeds::close_all(s);
            let scheduler = s.kernel.scheduler.clone();
            scheduler.run_close(s);
            s.save_on_close();
        })
        .on_rest(App::rest);
    app.run();
    plugin_host::finish_app_quit();
    storage::close();
    // A headless run's marks too (`--launch-trace`): the harness's realtime probes, such as the
    // browser engine's timing.
    launch::trace::finish(1);
}

/// Narrow host boundary for `apps/web` (`wasm32`): exposes only the bootstrap, poll, lifecycle,
/// storage, and browser-history hooks the browser entrypoint needs without leaking desktop internals.
#[cfg(target_arch = "wasm32")]
pub mod web_api {
    use rune::{AppHandle, AppSpec, Tx, Waker};

    use crate::{App, Route};

    pub const LATE_FONTS: &[&str] = crate::LATE_FONTS;
    #[cfg(feature = "web-preview")]
    pub const PREVIEW_STORY: &str = crate::stories::COMPOSER_STORY_PATH;

    pub fn arg(name: &str) -> Option<String> { crate::arg(name) }
    pub fn init_features() { crate::init_features(); }
    pub fn new_app() -> App { App::new() }
    #[cfg(feature = "web-preview")]
    pub fn new_preview_app() -> App { App::new_preview() }
    pub fn launch_families() -> (&'static str, &'static str) { crate::appearance::launch_families() }
    pub fn launch_cpu_only() -> bool { crate::appearance::effective_launch_renderer().cpu_first() == rune::CpuFirst::Only }
    pub fn spec(init: fn() -> App) -> AppSpec<App> { crate::spec(init) }
    pub fn rune_app(spec: AppSpec<App>) -> rune::App<App> { crate::rune_app(spec) }
    pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool { crate::poll(s, now, tx) }
    pub fn storage_start() { crate::storage::start(); }
    pub fn storage_presented() { crate::storage::presented(); }
    pub fn storage_flush(reason: opencode_storage::FlushReason, wait: bool) { crate::storage::flush(reason, wait); }
    pub fn launch_defer() { crate::launch::defer(); }
    pub fn launch_start_first_reads() { crate::launch::start_first_reads(); }
    pub fn launch_inbox_waker(handle: AppHandle<App>) -> Waker { crate::launch::inbox_waker(handle) }
    pub fn launch_ready(s: &mut App, tx: &mut Tx) -> bool { crate::launch::ready(s, tx) }
    pub fn view_scale(s: &App) -> f32 { crate::windows::view_scale(s) }
    pub fn set_window_scale(s: &mut App, scale: f32) { s.window.scale = scale; }
    pub fn set_inbox_wake(s: &mut App, wake: Waker) { s.launch.inbox_wake = Some(wake); }
    pub fn terminal_flush() { crate::terminal::persist::flush(); }
    pub fn nav_index(s: &App) -> usize { s.nav.index() }
    pub fn navigate(s: &mut App, forward: bool, tx: &mut Tx) -> bool { s.navigate(forward, tx) }
    pub fn settings_open(s: &App) -> bool { s.settings_open() }

    pub fn attach_perf(app: rune::App<App>, init: impl FnOnce() -> App + 'static) -> rune::App<App> {
        let perf = crate::shell::perf::WindowHandle::new();
        let (perf_init, perf_obs) = (perf.clone(), perf.clone());
        app.init(move || {
            let mut s = init();
            crate::shell::perf::install(&mut s, perf_init);
            s
        })
        .on_frame_observation_when(perf.gate(), move |ev| perf_obs.observe(ev))
    }

    pub fn dismiss_touch_keyboard(s: &mut App) -> bool {
        let changed = s.composer.focused || s.kernel.slots.get(&crate::suggestions::SUGGEST).search.focused;
        s.composer.focused = false;
        s.kernel.slots.get_mut(&crate::suggestions::SUGGEST).search.focused = false;
        changed
    }

    pub fn active_session_id(s: &App) -> Option<&str> {
        match &*s.route {
            Route::Session { id, .. } => Some(id.as_str()),
            _ => None,
        }
    }
}
