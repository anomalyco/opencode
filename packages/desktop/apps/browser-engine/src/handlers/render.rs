//! CEF off-screen render handler (`TabRenderHandler`) and macOS Mach `IOSurface` frame sender.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cef::rc::Rc as _;
use cef::{
    AcceleratedPaintInfo, Browser, ImplRenderHandler, PaintElementType, Range, Rect, RenderHandler,
    ScreenInfo, WrapRenderHandler, wrap_render_handler,
};

use crate::output::Output;

#[cfg(target_os = "macos")]
use crate::mach_tx;

#[cfg(target_os = "macos")]
pub use mach_tx::lookup as lookup_mach_port;

/// Windows: the tab's D3D11 frame ring; None when the engine has no D3D11 device (CPU frames).
#[cfg(windows)]
pub type FrameRing = Option<Arc<Mutex<crate::d3d_frames::TabFrames>>>;
/// Linux: the tab's dmabufs; None when frames come as BGRA paints.
#[cfg(target_os = "linux")]
pub type FrameRing = Option<Arc<Mutex<crate::dmabuf_frames::TabFrames>>>;
/// macOS: fallback repaint tracker for skipped transient resize `IOSurface`s.
#[cfg(target_os = "macos")]
pub type FrameRing = Arc<Mutex<crate::frame_crop::RepaintNeed>>;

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
    }

    impl RenderHandler {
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
            let r = Rect {
                x: 0,
                y: 0,
                width: v.width_pt.round().max(1.0) as i32,
                height: v.height_pt.round().max(1.0) as i32,
            };
            info.device_scale_factor = v.scale;
            info.depth = 32;
            info.depth_per_component = 8;
            info.is_monochrome = 0;
            info.rect = r.clone();
            info.available_rect = r;
            1
        }

        fn on_popup_show(&self, browser: Option<&mut Browser>, show: ::std::os::raw::c_int) {
            let awake = self.awake.load(Ordering::Acquire);
            crate::popup_paint::on_popup_show(
                self.tab_id, browser, show != 0, awake, &self.frames, &self.cpu_popup, &self.frame_seq, &self.out_tx,
            );
        }

        fn on_popup_size(&self, browser: Option<&mut Browser>, rect: Option<&Rect>) {
            let scale = self.view_state.lock().unwrap().scale;
            let awake = self.awake.load(Ordering::Acquire);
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
                return;
            }
            if type_ != PaintElementType::VIEW {
                return;
            }
            let id = self.frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
            #[cfg(target_os = "macos")]
            {
                let tex_w = info.extra.coded_size.width.max(0) as u32;
                let tex_h = info.extra.coded_size.height.max(0) as u32;
                let kind = crate::frame_crop::classify(info, tex_w, tex_h);
                if crate::frame_crop::trace_enabled() && kind != crate::frame_crop::PaintFrame::Full {
                    eprintln!(
                        "browser-frame tab={} id={} kind={kind:?} coded={}x{} content=({},{},{}x{})",
                        self.tab_id, id, tex_w, tex_h,
                        info.extra.content_rect.x, info.extra.content_rect.y,
                        info.extra.content_rect.width, info.extra.content_rect.height,
                    );
                }
                let present = if kind == crate::frame_crop::PaintFrame::Full {
                    crate::frame_crop::step_repaint(&mut self.frames.lock().unwrap(), crate::frame_crop::RepaintEvent::Delivered);
                    true
                } else {
                    // macOS forwards IOSurfaces zero-copy without a crop pass: skip transient
                    // padded/scaled frames until Chromium reallocates, failing open after retries.
                    crate::frame_crop::step_repaint(
                        &mut self.frames.lock().unwrap(),
                        crate::frame_crop::RepaintEvent::SkippedTransient { now: std::time::Instant::now() },
                    ) == crate::frame_crop::RepaintEffect::PresentFallback
                };
                if present {
                    let port = self.mach_port.load(Ordering::Relaxed);
                    unsafe {
                        let _ = mach_tx::send_surface(
                            port, self.tab_id, id, tex_w, tex_h, info.shared_texture_io_surface,
                        );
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

        fn on_paint(&self, browser: Option<&mut Browser>, type_: PaintElementType, _dirty: Option<&[Rect]>, buffer: *const u8, width: i32, height: i32) {
            if !self.awake.load(Ordering::Acquire) || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let (w, h) = (width as u32, height as u32);
            let slice = unsafe { std::slice::from_raw_parts(buffer, (w as usize) * (h as usize) * 4) };
            let scale = self.view_state.lock().unwrap().scale;
            crate::popup_paint::on_cpu_paint(self.tab_id, browser, type_, slice, w, h, scale, &self.cpu_popup, &self.frame_seq, &self.out_tx);
        }

        fn on_ime_composition_range_changed(&self, _browser: Option<&mut Browser>, _selected_range: Option<&Range>, character_bounds: Option<&[Rect]>) {
            if self.awake.load(Ordering::Acquire) {
                crate::ime_bounds::emit(self.tab_id, &self.view_state, &self.out_tx, character_bounds);
            }
        }
    }
}
