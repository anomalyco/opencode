//! CEF off-screen render handler (`TabRenderHandler`) and macOS Mach `IOSurface` frame sender.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cef::rc::Rc as _;
use cef::{
    AcceleratedPaintInfo, Browser, CefString, ImplRenderHandler, PaintElementType, Range, Rect,
    RenderHandler, ScreenInfo, WrapRenderHandler, wrap_render_handler,
};

use crate::output::Output;

#[cfg(target_os = "macos")]
use crate::mach_tx;

#[cfg(target_os = "macos")]
pub use mach_tx::lookup as lookup_mach_port;

#[cfg(target_os = "macos")]
static MAC_ACCEPTED_TABS: std::sync::OnceLock<Mutex<std::collections::HashSet<u64>>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static MAC_PAINTED_TABS: std::sync::OnceLock<Mutex<std::collections::HashSet<u64>>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
fn mac_accepted_tabs() -> &'static Mutex<std::collections::HashSet<u64>> {
    MAC_ACCEPTED_TABS.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

#[cfg(target_os = "macos")]
fn mac_painted_tabs() -> &'static Mutex<std::collections::HashSet<u64>> {
    MAC_PAINTED_TABS.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

/// macOS: records that `TabRenderHandler::on_accelerated_paint` attempted to present a non-empty
/// `IOSurface` frame for `tab_id` (whether or not Mach delivery succeeded), after transient
/// frame skips so genuine transport failures arm the watchdog without premature trips.
#[cfg(target_os = "macos")]
fn note_macos_tab_attempted_accel_frame(tab_id: u64) {
    if let Ok(mut set) = mac_painted_tabs().lock() {
        set.insert(tab_id);
    }
}

/// macOS: true once CEF has attempted an accelerated `IOSurface` paint for `tab_id` since its
/// creation or the most recent host reconnect.
#[cfg(target_os = "macos")]
pub(crate) fn seen_macos_tab_attempted_accel_frame(tab_id: u64) -> bool {
    mac_painted_tabs().lock().is_ok_and(|set| set.contains(&tab_id))
}

/// macOS: records host-confirmed receipt/import (`HostMsg::FrameRead`) of an accelerated
/// `IOSurface` frame for `tab_id`.
#[cfg(target_os = "macos")]
pub(crate) fn note_macos_tab_accepted_frame(tab_id: u64) {
    if let Ok(mut set) = mac_accepted_tabs().lock() {
        set.insert(tab_id);
    }
}

/// macOS: true once the host has confirmed receipt/import of an accelerated `IOSurface` frame for
/// `tab_id` (`HostMsg::FrameRead`) since its creation or the most recent host reconnect.
#[cfg(target_os = "macos")]
pub(crate) fn seen_macos_tab_accepted_frame(tab_id: u64) -> bool {
    mac_accepted_tabs().lock().is_ok_and(|set| set.contains(&tab_id))
}

/// macOS: clears attempted- and accepted-frame state for one closed or reopened tab.
#[cfg(target_os = "macos")]
pub(crate) fn clear_macos_tab_accepted_frame(tab_id: u64) {
    if let Ok(mut set) = mac_accepted_tabs().lock() {
        set.remove(&tab_id);
    }
    if let Ok(mut set) = mac_painted_tabs().lock() {
        set.remove(&tab_id);
    }
}

/// macOS: clears all per-tab attempted- and accepted-frame state on host reconnect (`Hello`).
#[cfg(target_os = "macos")]
pub(crate) fn reset_macos_accepted_frames() {
    if let Ok(mut set) = mac_accepted_tabs().lock() {
        set.clear();
    }
    if let Ok(mut set) = mac_painted_tabs().lock() {
        set.clear();
    }
}

/// Windows: the tab's D3D11 frame ring; None when the engine has no D3D11 device (CPU frames).
#[cfg(windows)]
pub type FrameRing = Option<Arc<Mutex<crate::d3d_frames::TabFrames>>>;
/// Linux: the tab's dmabufs; None when frames come as BGRA paints.
#[cfg(target_os = "linux")]
pub type FrameRing = Option<Arc<Mutex<crate::dmabuf_frames::TabFrames>>>;
/// macOS: transient-resize repaint tracker and `IOSurface` popup compositor.
#[cfg(target_os = "macos")]
pub type FrameRing = Arc<Mutex<crate::mac_popup::TabFrames>>;

/// Linux: where a tab reports frames that can't come the way they do.
#[cfg(target_os = "linux")]
pub type Failures = std::sync::mpsc::Sender<crate::Event>;
#[cfg(not(target_os = "linux"))]
pub type Failures = ();

#[derive(Clone, Debug)]
pub struct ViewRectState {
    pub width_pt: f32,
    pub height_pt: f32,
    pub scale: f32,
}

const FALLBACK_SCREEN_W: i32 = 1920;
const FALLBACK_SCREEN_H: i32 = 1080;
const FALLBACK_AVAIL_H: i32 = 1040;
/// Realistic browser chrome height (titlebar + toolbar) reported by `root_screen_rect` so
/// `window.outerHeight > window.innerHeight` whenever the pane fits inside the work area.
const OUTER_CHROME_HEIGHT_DIP: i32 = 88;

/// Queries the host display's logical DIP geometry `(screen_w, screen_h, avail_w, avail_h)`
/// so OSR `window.screen` reflects the real monitor rather than equaling `innerWidth`/`innerHeight`
/// (#2430).
#[cfg(windows)]
#[allow(unsafe_code)]
fn query_host_screen_dip(scale: f32) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetDC, GetDeviceCaps,
        GetMonitorInfoW, LOGPIXELSX, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
        ReleaseDC,
    };

    // SAFETY: plain Win32 display-geometry queries with owned, size-initialized structs; the
    // acquired screen DC is always released.
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if mon.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return None;
        }
        let raw_w = info.rcMonitor.right - info.rcMonitor.left;
        let raw_h = info.rcMonitor.bottom - info.rcMonitor.top;
        let work_w = info.rcWork.right - info.rcWork.left;
        let work_h = info.rcWork.bottom - info.rcWork.top;
        if raw_w <= 0 || raw_h <= 0 {
            return None;
        }
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let mode_ok = EnumDisplaySettingsW(
            windows::core::PCWSTR::null(),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
        .as_bool();
        let divisor = if mode_ok && (raw_w as u32) == mode.dmPelsWidth && (raw_h as u32) == mode.dmPelsHeight {
            let hdc = GetDC(None);
            let dpi = if !hdc.is_invalid() {
                let d = GetDeviceCaps(Some(hdc), LOGPIXELSX);
                let _ = ReleaseDC(None, hdc);
                d
            } else {
                0
            };
            if dpi > 0 { (dpi as f32 / 96.0).max(1.0) } else { scale.max(1.0) }
        } else {
            1.0
        };
        let sw = (raw_w as f32 / divisor).round() as i32;
        let sh = (raw_h as f32 / divisor).round() as i32;
        let aw = (work_w as f32 / divisor).round() as i32;
        let ah = (work_h as f32 / divisor).round() as i32;
        (sw > 0 && sh > 0).then_some((sw, sh, aw.clamp(1, sw), ah.clamp(1, sh)))
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn query_host_screen_dip(scale: f32) -> Option<(i32, i32, i32, i32)> {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSRect;

    // SAFETY: `NSScreen` class queries run on CEF's browser main thread after `NSApplication`
    // initialization; every returned object pointer is checked for null before messaging.
    unsafe {
        let cls = AnyClass::get(c"NSScreen")?;
        let screens: *mut AnyObject = msg_send![cls, screens];
        let mut chosen: *mut AnyObject = std::ptr::null_mut();
        if !screens.is_null() {
            let count: usize = msg_send![screens, count];
            for i in 0..count {
                let s: *mut AnyObject = msg_send![screens, objectAtIndex: i];
                if s.is_null() {
                    continue;
                }
                if chosen.is_null() {
                    chosen = s;
                }
                let sf: f64 = msg_send![s, backingScaleFactor];
                if (sf as f32 - scale).abs() < 0.05 {
                    chosen = s;
                    break;
                }
            }
        }
        if chosen.is_null() {
            chosen = msg_send![cls, mainScreen];
        }
        if chosen.is_null() {
            return None;
        }
        let frame: NSRect = msg_send![chosen, frame];
        let visible: NSRect = msg_send![chosen, visibleFrame];
        let sw = frame.size.width.round() as i32;
        let sh = frame.size.height.round() as i32;
        let aw = visible.size.width.round() as i32;
        let ah = visible.size.height.round() as i32;
        (sw > 0 && sh > 0).then_some((sw, sh, aw.clamp(1, sw), ah.clamp(1, sh)))
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn query_host_screen_dip(scale: f32) -> Option<(i32, i32, i32, i32)> {
    use std::sync::OnceLock;

    #[repr(C)]
    struct XcbScreen {
        _root: u32,
        _default_colormap: u32,
        _white_pixel: u32,
        _black_pixel: u32,
        _current_input_masks: u32,
        width_in_pixels: u16,
        height_in_pixels: u16,
    }

    #[repr(C)]
    struct XcbScreenIter {
        data: *const XcbScreen,
        rem: i32,
        _index: i32,
    }

    static XCB_PX: OnceLock<Option<(u16, u16)>> = OnceLock::new();
    let &(px_w, px_h) = XCB_PX.get_or_init(|| {
        // SAFETY: dlopen/dlsym of libxcb's stable C API (same pattern as `linux_gpu::x_answers`);
        // the connection is always disconnected before returning.
        unsafe {
            let lib = libc::dlopen(c"libxcb.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let connect = libc::dlsym(lib, c"xcb_connect".as_ptr());
            let has_error = libc::dlsym(lib, c"xcb_connection_has_error".as_ptr());
            let get_setup = libc::dlsym(lib, c"xcb_get_setup".as_ptr());
            let roots_iter = libc::dlsym(lib, c"xcb_setup_roots_iterator".as_ptr());
            let disconnect = libc::dlsym(lib, c"xcb_disconnect".as_ptr());
            if [connect, has_error, get_setup, roots_iter, disconnect].iter().any(|p| p.is_null()) {
                return None;
            }
            let connect: unsafe extern "C" fn(*const libc::c_char, *mut i32) -> *mut libc::c_void =
                std::mem::transmute(connect);
            let has_error: unsafe extern "C" fn(*mut libc::c_void) -> i32 = std::mem::transmute(has_error);
            let get_setup: unsafe extern "C" fn(*mut libc::c_void) -> *const libc::c_void =
                std::mem::transmute(get_setup);
            let roots_iter: unsafe extern "C" fn(*const libc::c_void) -> XcbScreenIter =
                std::mem::transmute(roots_iter);
            let disconnect: unsafe extern "C" fn(*mut libc::c_void) = std::mem::transmute(disconnect);
            let conn = connect(std::ptr::null(), std::ptr::null_mut());
            if conn.is_null() {
                return None;
            }
            let out = if has_error(conn) == 0 {
                let setup = get_setup(conn);
                if !setup.is_null() {
                    let iter = roots_iter(setup);
                    if iter.rem > 0 && !iter.data.is_null() {
                        let s = &*iter.data;
                        (s.width_in_pixels > 0 && s.height_in_pixels > 0)
                            .then_some((s.width_in_pixels, s.height_in_pixels))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            disconnect(conn);
            out
        }
    }).as_ref()?;
    let divisor = scale.max(1.0);
    let sw = (f32::from(px_w) / divisor).round() as i32;
    let sh = (f32::from(px_h) / divisor).round() as i32;
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let ah = if sh > 480 { sh - 40 } else { sh };
    Some((sw, sh, sw, ah))
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn query_host_screen_dip(_scale: f32) -> Option<(i32, i32, i32, i32)> {
    None
}

fn display_rects(view_w: i32, view_h: i32, scale: f32) -> (Rect, Rect) {
    let (raw_sw, raw_sh, raw_aw, raw_ah) = query_host_screen_dip(scale)
        .unwrap_or((FALLBACK_SCREEN_W, FALLBACK_SCREEN_H, FALLBACK_SCREEN_W, FALLBACK_AVAIL_H));
    let sw = raw_sw.max(view_w);
    let sh = raw_sh.max(view_h);
    let aw = raw_aw.clamp(view_w, sw);
    let ah = raw_ah.clamp(view_h, sh);
    (
        Rect { x: 0, y: 0, width: sw, height: sh },
        Rect { x: 0, y: 0, width: aw, height: ah },
    )
}

wrap_render_handler! {
    pub struct TabRenderHandler {
        tab_id: u64,
        view_state: Arc<Mutex<ViewRectState>>,
        mach_port: Arc<AtomicU32>,
        out_tx: Output,
        frame_seq: Arc<AtomicU64>,
        awake: Arc<AtomicBool>,
        frames: FrameRing,
        cpu_popup: Arc<Mutex<crate::popup_paint::CpuPopupState>>,
        failures: Failures,
        selection: Option<Arc<Mutex<crate::selection::TabSelectionState>>>,
    }

    impl RenderHandler {
        fn root_screen_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) -> i32 {
            let Some(rect) = rect else { return 0 };
            let v = self.view_state.lock().unwrap();
            let view_w = v.width_pt.round().max(1.0) as i32;
            let view_h = v.height_pt.round().max(1.0) as i32;
            let (_, avail) = display_rects(view_w, view_h, v.scale);
            rect.x = 0;
            rect.y = 0;
            rect.width = view_w.min(avail.width);
            rect.height = view_h.saturating_add(OUTER_CHROME_HEIGHT_DIP).min(avail.height).max(view_h);
            1
        }

        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            let Some(rect) = rect else { return };
            let v = self.view_state.lock().unwrap();
            rect.x = 0;
            rect.y = 0;
            rect.width = v.width_pt.round().max(1.0) as i32;
            rect.height = v.height_pt.round().max(1.0) as i32;
        }

        fn screen_info(&self, _browser: Option<&mut Browser>, info: Option<&mut ScreenInfo>) -> i32 {
            let Some(info) = info else { return 0 };
            let v = self.view_state.lock().unwrap();
            let view_w = v.width_pt.round().max(1.0) as i32;
            let view_h = v.height_pt.round().max(1.0) as i32;
            let (screen_rect, available_rect) = display_rects(view_w, view_h, v.scale);
            info.device_scale_factor = v.scale;
            info.depth = 32;
            info.depth_per_component = 8;
            info.is_monochrome = 0;
            info.rect = screen_rect;
            info.available_rect = available_rect;
            1
        }

        fn on_popup_show(&self, browser: Option<&mut Browser>, show: ::std::os::raw::c_int) {
            let awake = self.awake.load(Ordering::Acquire);
            #[cfg(target_os = "macos")]
            if crate::mac_popup::on_show(
                self.tab_id,
                browser.as_deref(),
                show != 0,
                awake,
                crate::mac_popup::FrameSink {
                    frames: &self.frames,
                    mach_port: &self.mach_port,
                    frame_seq: &self.frame_seq,
                },
            ) {
                return;
            }
            crate::popup_paint::on_popup_show(
                self.tab_id, browser, show != 0, awake, &self.frames, &self.cpu_popup, &self.frame_seq, &self.out_tx,
            );
        }

        fn on_popup_size(&self, browser: Option<&mut Browser>, rect: Option<&Rect>) {
            let scale = self.view_state.lock().unwrap().scale;
            let awake = self.awake.load(Ordering::Acquire);
            #[cfg(target_os = "macos")]
            if crate::mac_popup::on_size(
                self.tab_id,
                browser.as_deref(),
                rect,
                scale,
                awake,
                crate::mac_popup::FrameSink {
                    frames: &self.frames,
                    mach_port: &self.mach_port,
                    frame_seq: &self.frame_seq,
                },
            ) {
                return;
            }
            crate::popup_paint::on_popup_size(
                self.tab_id, browser, rect, scale, awake, &self.frames, &self.cpu_popup, &self.frame_seq, &self.out_tx,
            );
        }

        fn on_accelerated_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty: Option<&[Rect]>,
            info: Option<&AcceleratedPaintInfo>,
        ) {
            if !self.awake.load(Ordering::Acquire) {
                return;
            }
            let Some(info) = info else { return };
            if type_ == PaintElementType::POPUP {
                #[cfg(windows)]
                if let Some(ring) = &self.frames {
                    let scale = self.view_state.lock().unwrap().scale;
                    crate::popup_paint::on_d3d_popup_paint(
                        self.tab_id, _browser, ring, info, scale, &self.frame_seq, &self.out_tx,
                    );
                }
                #[cfg(target_os = "macos")]
                {
                    let scale = self.view_state.lock().unwrap_or_else(|e| e.into_inner()).scale;
                    crate::mac_popup::on_popup_paint(
                        self.tab_id,
                        _browser.as_deref(),
                        info,
                        scale,
                        crate::mac_popup::FrameSink {
                            frames: &self.frames,
                            mach_port: &self.mach_port,
                            frame_seq: &self.frame_seq,
                        },
                    );
                }
                return;
            }
            if type_ != PaintElementType::VIEW {
                return;
            }
            let id = self.frame_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            #[cfg(target_os = "macos")]
            {
                let scale = self.view_state.lock().unwrap_or_else(|e| e.into_inner()).scale;
                let outcome = {
                    let mut guard = self.frames.lock().unwrap_or_else(|e| e.into_inner());
                    guard.bind_frame_seq(&self.frame_seq);
                    guard.paint_view(self.tab_id, info, scale, id)
                };
                match outcome {
                    crate::mac_popup::ViewPaintOutcome::Skip => {}
                    crate::mac_popup::ViewPaintOutcome::ForwardRaw {
                        width,
                        height,
                        invalidate_popup,
                        unpublished_view_gen,
                        dirty,
                    } => {
                        if self.tab_id != 0 && width > 0 && height > 0 {
                            note_macos_tab_attempted_accel_frame(self.tab_id);
                        }
                        let port = self.mach_port.load(Ordering::Relaxed);
                        // SAFETY: `info.shared_texture_io_surface` is a live `IOSurfaceRef` during
                        // `on_accelerated_paint` (or null, rejected by `send_surface`).
                        let sent = unsafe {
                            mach_tx::send_surface(
                                port, self.tab_id, id, width, height, info.shared_texture_io_surface,
                            )
                        };
                        if !sent && (unpublished_view_gen.is_some() || dirty) {
                            crate::mac_popup::on_raw_send_failed(&self.frames, unpublished_view_gen, dirty);
                        }
                        if invalidate_popup {
                            crate::mac_popup::invalidate(_browser.as_deref(), false, true);
                        }
                    }
                    crate::mac_popup::ViewPaintOutcome::PresentOwned(presented) => {
                        if self.tab_id != 0 && presented.width() > 0 && presented.height() > 0 {
                            note_macos_tab_attempted_accel_frame(self.tab_id);
                        }
                        crate::mac_popup::send_presented(self.tab_id, presented, &self.frames, &self.mach_port);
                    }
                }
            }
            #[cfg(windows)]
            if let Some(ring) = &self.frames {
                let scale = self.view_state.lock().unwrap().scale;
                crate::popup_paint::on_d3d_view_paint(self.tab_id, id, ring, info, scale, &self.out_tx);
            }
            #[cfg(target_os = "linux")]
            if let Some(ring) = &self.frames {
                let effects = ring.lock().unwrap().paint(info, id);
                let host = _browser.and_then(|b| cef::ImplBrowser::host(b));
                let failures = self.failures.clone();
                crate::dmabuf_frames::run(effects, self.tab_id, &self.out_tx, host.as_ref(), &move |f| {
                    let _ = failures.send(crate::Event::FramesFailed(f));
                });
            }
            #[cfg(not(target_os = "linux"))]
            let _ = &self.failures;
            #[cfg(not(target_os = "macos"))]
            let _ = &self.mach_port;
        }

        fn on_paint(&self, browser: Option<&mut Browser>, type_: PaintElementType, dirty: Option<&[Rect]>, buffer: *const u8, width: i32, height: i32) {
            if !self.awake.load(Ordering::Acquire) || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let (w, h) = (width as u32, height as u32);
            let Some(len) = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)) else {
                return;
            };
            let slice = unsafe { std::slice::from_raw_parts(buffer, len) };
            let scale = self.view_state.lock().unwrap().scale;
            crate::popup_paint::on_cpu_paint(self.tab_id, browser, type_, dirty, slice, w, h, scale, &self.cpu_popup, &self.frame_seq, &self.out_tx);
        }

        fn on_ime_composition_range_changed(&self, _browser: Option<&mut Browser>, _selected_range: Option<&Range>, character_bounds: Option<&[Rect]>) {
            if self.awake.load(Ordering::Acquire) {
                crate::ime_bounds::emit(self.tab_id, &self.view_state, &self.out_tx, character_bounds);
            }
        }

        fn on_text_selection_changed(
            &self,
            _browser: Option<&mut Browser>,
            selected_text: Option<&CefString>,
            selected_range: Option<&Range>,
        ) {
            let Some(selection) = &self.selection else { return };
            let raw = selected_text.map(ToString::to_string).unwrap_or_default();
            let range_non_empty = selected_range
                .is_some_and(|r| r.from != r.to && r.from != u32::MAX && r.to != u32::MAX);
            let redacted = raw.is_empty() && range_non_empty;
            let text = if redacted {
                String::new()
            } else {
                crate::selection::truncate_utf8_prefix(&raw, crate::selection::MAX_COPIED_TEXT_BYTES)
                    .to_owned()
            };
            let mut state = selection.lock().unwrap();
            state.text = text;
            state.redacted = redacted;
            state.seq = state.seq.wrapping_add(1);
        }
    }
}
