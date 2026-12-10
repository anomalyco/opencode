//! Windowless CEF renders on the session's GPU, through the display backend's buffer allocator.
//!
//! X11 Ozone is preferred whenever an X server answers (including XWayland on a Wayland session):
//! it is the only Ozone backend whose `OnAcceleratedPaint` hands dmabufs, it keeps ANGLE on
//! Vulkan enabled, and its BGRA `OnPaint` fallback honours `ScreenInfo::device_scale_factor`
//! (Wayland Ozone in CEF 156 disables Vulkan and paints BGRA at DIP dimensions instead of device
//! pixels, breaking fractional/HiDPI scaling under Rune's `surface_unscaled(true)`). When the
//! app imports dmabufs (`--dmabuf-device`) and the render node's GBM/EGL stack can allocate and
//! render into linear `ARGB8888` buffers, each frame is copied into dmabufs (`dmabuf_frames`);
//! otherwise frames come as BGRA paints.
use std::sync::{Arc, OnceLock};

use cef::{CommandLine, ImplCommandLine};

use crate::dmabuf_frames::{Gpu, Transport};

/// The Ozone platform, chosen once before CEF starts.
#[derive(Clone, Copy, Debug)]
enum Ozone {
    X11,
    Wayland,
    /// No display answers: only the repo's headless tooling runs the engine like this (the app
    /// needs a display), and its pages paint on the CPU path.
    Headless,
}

static OZONE: OnceLock<Ozone> = OnceLock::new();
static RENDER_NODE: OnceLock<String> = OnceLock::new();

fn set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|s| !s.is_empty())
}

fn dmabuf_disabled() -> bool {
    std::env::var_os("OPENCODE_BROWSER_DISABLE_DMABUF").is_some_and(|v| v == "1")
}

/// Reads PCI `(vendor, device)` IDs for a DRM render node (`/dev/dri/renderD128`) from sysfs.
fn render_node_pci_ids(node: &str) -> Option<(u32, u32)> {
    let name = std::path::Path::new(node).file_name()?.to_str()?;
    if !name.starts_with("renderD") || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let read_hex = |attr: &str| -> Option<u32> {
        let raw = std::fs::read_to_string(format!("/sys/class/drm/{name}/device/{attr}")).ok()?;
        let trimmed = raw.trim();
        let hex = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
        u32::from_str_radix(hex, 16).ok()
    };
    Some((read_hex("vendor")?, read_hex("device")?))
}

/// Pins Mesa's Vulkan device-selection layer to the PCI device backing `node` so Chromium's
/// ANGLE Vulkan subprocess uses the same GPU as Rune and `dmabuf_frames` on hybrid-GPU laptops
/// (unless the user explicitly configured a Vulkan/DRI device override).
///
/// Must be called while the process is still single-threaded, before spawning worker or CEF threads.
#[allow(unsafe_code)]
pub fn pin_vulkan_device(node: &str) {
    const OVERRIDES: [&str; 5] = [
        "MESA_VK_DEVICE_SELECT",
        "VK_ICD_FILENAMES",
        "VK_DRIVER_FILES",
        "VK_LOADER_DRIVERS_SELECT",
        "DRI_PRIME",
    ];
    if OVERRIDES.iter().any(|name| set(name)) {
        return;
    }
    let Some((vendor, device)) = render_node_pci_ids(node) else {
        return;
    };
    let select = format!("{vendor:04x}:{device:04x}!");
    // SAFETY: called single-threaded in `run_browser` before any worker or CEF thread is spawned.
    unsafe {
        std::env::set_var("MESA_VK_DEVICE_SELECT", &select);
    }
    if std::env::var_os("OPENCODE_BROWSER_ENGINE_TRACE").is_some_and(|v| !v.is_empty() && v != "0") {
        eprintln!("browser engine: pinning Chromium Vulkan to {node} (MESA_VK_DEVICE_SELECT={select})");
    }
}

/// Whether the X server `DISPLAY` names accepts a connection (libxcb, loaded only to ask).
#[allow(unsafe_code)]
fn x_answers() -> bool {
    if !set("DISPLAY") {
        return false;
    }
    // SAFETY: dlopen/dlsym of libxcb's stable C API; the connection is closed before returning
    // and the library stays loaded (xcb keeps per-process state).
    unsafe {
        let lib = libc::dlopen(c"libxcb.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return false;
        }
        let (connect, has_error, disconnect) = (
            libc::dlsym(lib, c"xcb_connect".as_ptr()),
            libc::dlsym(lib, c"xcb_connection_has_error".as_ptr()),
            libc::dlsym(lib, c"xcb_disconnect".as_ptr()),
        );
        if connect.is_null() || has_error.is_null() || disconnect.is_null() {
            return false;
        }
        let connect: unsafe extern "C" fn(*const libc::c_char, *mut i32) -> *mut libc::c_void = std::mem::transmute(connect);
        let has_error: unsafe extern "C" fn(*mut libc::c_void) -> i32 = std::mem::transmute(has_error);
        let disconnect: unsafe extern "C" fn(*mut libc::c_void) = std::mem::transmute(disconnect);
        let connection = connect(std::ptr::null(), std::ptr::null_mut());
        let ok = !connection.is_null() && has_error(connection) == 0;
        if !connection.is_null() {
            disconnect(connection);
        }
        ok
    }
}

/// Chooses the platform; returns the render node for linear dmabuf transport whenever the app
/// imports dmabufs (`--dmabuf-device`) and a display backend (X11 or Wayland) answers.
pub fn plan(node: Option<String>) -> Option<String> {
    let forced = std::env::var("OPENCODE_BROWSER_OZONE_PLATFORM").ok();
    let x = x_answers();
    let wayland = set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET");
    let ozone = match forced.as_deref().map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("wayland") && wayland => Ozone::Wayland,
        Some(v) if v.eq_ignore_ascii_case("x11") && x => Ozone::X11,
        _ => match (x, wayland) {
            (true, _) => Ozone::X11,
            (false, true) => Ozone::Wayland,
            (false, false) => {
                eprintln!(
                    "browser engine: no display answers (WAYLAND_DISPLAY unset, DISPLAY {}); headless ozone",
                    if set("DISPLAY") { "doesn't answer" } else { "unset" }
                );
                Ozone::Headless
            }
        },
    };
    let _ = OZONE.set(ozone);
    if dmabuf_disabled() {
        return None;
    }
    let chosen = node.filter(|_| matches!(ozone, Ozone::X11 | Ozone::Wayland));
    if let Some(ref render_node) = chosen {
        drop(RENDER_NODE.set(render_node.clone()));
    }
    chosen
}

fn ozone() -> Ozone {
    OZONE.get().copied().unwrap_or(Ozone::Headless)
}

/// Whether CEF was configured with X11 Ozone (`ozone-platform=x11`).
pub fn is_x11() -> bool {
    matches!(ozone(), Ozone::X11)
}

/// Whether the host app runs on Wayland while CEF uses X11 Ozone (XWayland), matching
/// `browser_pane::client::host_is_wayland()` + `is_x11()` (#1308, #2711).
pub fn uses_host_clipboard() -> bool {
    if !is_x11() {
        return false;
    }
    if std::env::var_os("WINIT_UNIX_BACKEND").is_some_and(|v| v.eq_ignore_ascii_case("x11")) {
        return false;
    }
    set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET")
}

/// The transport the engine starts with, from its EGL context's start.
pub fn transport(gpu: Option<Result<Arc<Gpu>, String>>) -> Transport {
    let ozone = ozone();
    let fps = crate::input_fps::pane_fps();
    match (ozone, gpu) {
        (Ozone::X11, Some(Ok(gpu))) => {
            eprintln!("browser engine: ozone={ozone:?} transport=dmabuf fps={fps} ({})", gpu.node);
            Transport::Dmabuf(gpu)
        }
        (Ozone::Wayland, Some(Ok(gpu))) => {
            eprintln!("browser engine: ozone={ozone:?} transport=bgra-dmabuf fps={fps} ({})", gpu.node);
            Transport::BgraDmabuf(gpu)
        }
        (_, Some(Err(reason))) => {
            eprintln!("browser engine: ozone={ozone:?} transport=bgra fps={fps} ({reason})");
            Transport::Bgra
        }
        (_, None) | (Ozone::Headless, Some(Ok(_))) => {
            eprintln!("browser engine: ozone={ozone:?} transport=bgra fps={fps}");
            Transport::Bgra
        }
    }
}

pub fn configure(cmd: &mut CommandLine) {
    let value = |key: &str, val: &str| cmd.append_switch_with_value(Some(&key.into()), Some(&val.into()));
    let platform = match ozone() {
        Ozone::X11 => "x11",
        Ozone::Wayland => "wayland",
        Ozone::Headless => "headless",
    };
    value("ozone-platform", platform);
    if let Some(node) = RENDER_NODE.get() {
        value("render-node-override", node);
    }
    value("use-gl", "angle");
    value("use-angle", "vulkan");
    // ANGLE and the compositor share one Vulkan device: with two, X11's WebGL canvases reached
    // the frame black (WebGPU's were fine); without Vulkan, WebGPU has no adapter.
    value("enable-features", "Vulkan,WebGPUService,VulkanFromANGLE,DefaultANGLEVulkan");
    cmd.append_switch(Some(&"disable-software-rasterizer".into()));
}
