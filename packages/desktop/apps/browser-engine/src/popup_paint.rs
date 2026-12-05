//! Off-screen rendering (OSR) popup widget compositing (`PET_POPUP`).
//!
//! Chromium renders native HTML `<select>` dropdowns (as well as date/color/datalist pickers) as
//! separate OSR popup widgets via `CefRenderHandler::on_popup_show`, `on_popup_size`, and
//! `on_accelerated_paint` / `on_paint` with `PaintElementType::POPUP`. Without compositing those
//! frames onto the tab's view surface, the popup opens logically (`expanded=true`, keyboard
//! selection works) while remaining invisible to the user.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use cef::{Browser, ImplBrowser, ImplBrowserHost, PaintElementType, Rect};

use crate::handlers::FrameRing;
use crate::output::{Output, Paint};

/// Popup widget rectangle in logical view coordinates (DIP), relative to the tab's `view_rect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PopupRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PopupRect {
    /// Converts a CEF popup rect, returning `None` when empty.
    pub(crate) fn from_cef(rect: &Rect) -> Option<Self> {
        (rect.width > 0 && rect.height > 0).then_some(Self {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        })
    }

    /// Converts the popup's logical origin to physical device pixels, matching CEF's
    /// `LogicalToDevice` (`floor(value * device_scale_factor)`).
    pub(crate) fn to_device_origin(self, scale: f32) -> (i32, i32) {
        let s = f64::from(scale.max(1.0));
        ((f64::from(self.x) * s).floor() as i32, (f64::from(self.y) * s).floor() as i32)
    }
}

/// Clipped sub-rectangle coordinates for blitting a popup texture onto a view texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlitRect {
    pub src_x: u32,
    pub src_y: u32,
    pub dst_x: u32,
    pub dst_y: u32,
    pub width: u32,
    pub height: u32,
}

/// Intersects a `popup_w × popup_h` popup placed at signed pixel offset `(pos_x, pos_y)` against
/// a `view_w × view_h` view surface. Guarantees all returned source and destination ranges lie
/// strictly inside their respective surfaces.
pub(crate) fn clip_popup_blit(
    pos_x: i32,
    pos_y: i32,
    popup_w: u32,
    popup_h: u32,
    view_w: u32,
    view_h: u32,
) -> Option<BlitRect> {
    let px = i64::from(pos_x);
    let py = i64::from(pos_y);
    let x0 = px.max(0);
    let y0 = py.max(0);
    let x1 = (px + i64::from(popup_w)).min(i64::from(view_w));
    let y1 = (py + i64::from(popup_h)).min(i64::from(view_h));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(BlitRect {
        src_x: (x0 - px) as u32,
        src_y: (y0 - py) as u32,
        dst_x: x0 as u32,
        dst_y: y0 as u32,
        width: (x1 - x0) as u32,
        height: (y1 - y0) as u32,
    })
}

/// Extracts the populated pixel region of a CEF `PET_POPUP` shared texture.
///
/// Prefers `content_rect` (which strips GPU alignment/capture padding), falling back to
/// `visible_rect`, and finally the full texture dimensions.
#[cfg(windows)]
pub(crate) fn popup_source_rect(
    info: &cef::AcceleratedPaintInfo,
    tex_w: u32,
    tex_h: u32,
) -> crate::frame_crop::FrameRect {
    let fit = |r: &Rect| -> Option<crate::frame_crop::FrameRect> {
        if r.x < 0 || r.y < 0 || r.width <= 0 || r.height <= 0 {
            return None;
        }
        let (x, y, w, h) = (r.x as u32, r.y as u32, r.width as u32, r.height as u32);
        (x.saturating_add(w) <= tex_w && y.saturating_add(h) <= tex_h)
            .then_some(crate::frame_crop::FrameRect { x, y, width: w, height: h })
    };
    fit(&info.extra.content_rect)
        .or_else(|| fit(&info.extra.visible_rect))
        .unwrap_or(crate::frame_crop::FrameRect { x: 0, y: 0, width: tex_w, height: tex_h })
}

/// Private (non-shared) D3D11 backing texture helpers used only while an OSR popup widget is open.
#[cfg(windows)]
pub(crate) mod d3d {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        ID3D11Device5, ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    use super::{PopupRect, clip_popup_blit};
    use crate::frame_crop::FrameRect;

    pub(crate) struct BackingTex {
        pub width: u32,
        pub height: u32,
        pub texture: ID3D11Texture2D,
    }

    /// Lazily allocated popup overlay state (`<select>`, date/color/datalist pickers).
    /// Holds zero GPU textures when no popup is open.
    #[derive(Default)]
    pub(crate) struct PopupOverlay {
        pub shown: bool,
        pub rect: Option<PopupRect>,
        pub popup: Option<BackingTex>,
        pub view: Option<BackingTex>,
        /// True once at least one active ring slot holds a popup-composited image.
        pub slot_dirty: bool,
    }

    impl PopupOverlay {
        pub(crate) fn clear_textures(&mut self) {
            self.popup = None;
            self.view = None;
            self.slot_dirty = false;
        }
    }

    pub(crate) fn ensure_backing<'a>(
        slot: &'a mut Option<BackingTex>,
        device: &ID3D11Device5,
        width: u32,
        height: u32,
    ) -> Option<&'a ID3D11Texture2D> {
        if !matches!(slot, Some(b) if b.width == width && b.height == height) {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            // SAFETY: `device` is live and `desc` specifies a valid private 2D BGRA texture.
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.ok()?;
            *slot = Some(BackingTex { width, height, texture: texture? });
        }
        slot.as_ref().map(|b| &b.texture)
    }

    pub(crate) fn copy_region(
        context: &ID3D11DeviceContext,
        dst: &ID3D11Texture2D,
        src: &ID3D11Texture2D,
        crop: Option<FrameRect>,
    ) {
        if let Some(rect) = crop {
            let src_box = D3D11_BOX {
                left: rect.x,
                top: rect.y,
                front: 0,
                right: rect.x + rect.width,
                bottom: rect.y + rect.height,
                back: 1,
            };
            // SAFETY: caller verified `rect` lies inside `src` and `dst` matches `(rect.width, rect.height)`.
            unsafe { context.CopySubresourceRegion(dst, 0, 0, 0, 0, src, 0, Some(&src_box)) };
        } else {
            // SAFETY: caller verified `dst` and `src` have identical dimensions and format.
            unsafe { context.CopyResource(dst, src) };
        }
    }

    pub(crate) fn stamp_popup(
        context: &ID3D11DeviceContext,
        dst: &ID3D11Texture2D,
        view_size: (u32, u32),
        popup: &BackingTex,
        rect: PopupRect,
        scale: f32,
    ) -> bool {
        let (pos_x, pos_y) = rect.to_device_origin(scale);
        let Some(blit) = clip_popup_blit(pos_x, pos_y, popup.width, popup.height, view_size.0, view_size.1) else {
            return false;
        };
        let src_box = D3D11_BOX {
            left: blit.src_x,
            top: blit.src_y,
            front: 0,
            right: blit.src_x + blit.width,
            bottom: blit.src_y + blit.height,
            back: 1,
        };
        // SAFETY: `clip_popup_blit` guarantees `src_box` lies inside `popup.texture` and
        // `(blit.dst_x + blit.width, blit.dst_y + blit.height)` lies inside `dst` (`view_size`).
        unsafe {
            context.CopySubresourceRegion(dst, 0, blit.dst_x, blit.dst_y, 0, &popup.texture, 0, Some(&src_box));
        }
        true
    }
}

struct BgraFrame {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

/// Lazily retained software `OnPaint` backing buffers for compositing `PET_POPUP` over `PET_VIEW`.
/// Holds zero heap buffers while no popup is open.
#[derive(Default)]
pub(crate) struct CpuPopupState {
    shown: bool,
    rect: Option<PopupRect>,
    view: Option<BgraFrame>,
    popup: Option<BgraFrame>,
    composited: bool,
}

impl CpuPopupState {
    fn set_shown(&mut self, show: bool) -> Option<BgraFrame> {
        if show {
            self.shown = true;
            self.popup = None;
            return None;
        }
        self.shown = false;
        self.rect = None;
        self.popup = None;
        let was_composited = std::mem::replace(&mut self.composited, false);
        let clean = self.view.take();
        was_composited.then_some(clean).flatten()
    }

    fn set_rect(&mut self, rect: Option<PopupRect>, scale: f32) -> Option<BgraFrame> {
        let Some(next) = rect else {
            self.rect = None;
            self.popup = None;
            return None;
        };
        if self.rect.is_some_and(|prev| prev.width != next.width || prev.height != next.height) {
            self.popup = None;
        }
        let moved = self.rect != Some(next);
        self.rect = Some(next);
        if moved && self.shown {
            self.composite(scale)
        } else {
            None
        }
    }

    fn paint_view(&mut self, width: u32, height: u32, bgra: &[u8], scale: f32) -> Vec<u8> {
        if !self.shown {
            self.view = None;
            self.popup = None;
            self.composited = false;
            return bgra.to_vec();
        }
        self.view = Some(BgraFrame { width, height, bgra: bgra.to_vec() });
        if let Some(frame) = self.composite(scale) {
            frame.bgra
        } else {
            self.composited = false;
            bgra.to_vec()
        }
    }

    fn paint_popup(&mut self, width: u32, height: u32, bgra: &[u8], scale: f32) -> CpuPopupPaint {
        if !self.shown {
            return CpuPopupPaint::Ignore;
        }
        self.popup = Some(BgraFrame { width, height, bgra: bgra.to_vec() });
        if let Some(frame) = self.composite(scale) {
            CpuPopupPaint::Frame(frame)
        } else if self.view.is_none() {
            CpuPopupPaint::NeedsView
        } else {
            CpuPopupPaint::Ignore
        }
    }

    fn composite(&mut self, scale: f32) -> Option<BgraFrame> {
        let view = self.view.as_ref()?;
        let popup = self.popup.as_ref()?;
        let rect = self.rect?;
        let mut out = view.bgra.clone();
        let (pos_x, pos_y) = rect.to_device_origin(scale);
        if let Some(blit) = clip_popup_blit(pos_x, pos_y, popup.width, popup.height, view.width, view.height) {
            blend_bgra_premul(&mut out, view.width, &popup.bgra, popup.width, blit);
            self.composited = true;
        }
        Some(BgraFrame { width: view.width, height: view.height, bgra: out })
    }
}

enum CpuPopupPaint {
    Ignore,
    NeedsView,
    Frame(BgraFrame),
}

/// Premultiplied BGRA src-over composite over `blit` (fast-pathing opaque and transparent pixels).
fn blend_bgra_premul(dst: &mut [u8], dst_w: u32, src: &[u8], src_w: u32, blit: BlitRect) {
    let dst_stride = (dst_w as usize) * 4;
    let src_stride = (src_w as usize) * 4;
    let row_bytes = (blit.width as usize) * 4;
    for row in 0..(blit.height as usize) {
        let s_off = (blit.src_y as usize + row) * src_stride + (blit.src_x as usize) * 4;
        let d_off = (blit.dst_y as usize + row) * dst_stride + (blit.dst_x as usize) * 4;
        let s_row = &src[s_off..s_off + row_bytes];
        let d_row = &mut dst[d_off..d_off + row_bytes];
        for (sp, dp) in s_row.chunks_exact(4).zip(d_row.chunks_exact_mut(4)) {
            let sa = sp[3];
            if sa == 255 {
                dp.copy_from_slice(sp);
            } else if sa != 0 {
                let inv = u16::from(255 - sa);
                for i in 0..4 {
                    dp[i] = sp[i].saturating_add(((u16::from(dp[i]) * inv + 127) / 255) as u8);
                }
            }
        }
    }
}

fn next_id(frame_seq: &AtomicU64) -> u64 {
    frame_seq.fetch_add(1, Ordering::Relaxed) + 1
}

fn invalidate_view(browser: Option<&mut Browser>) {
    if let Some(host) = browser.and_then(|b| b.host()) {
        host.invalidate(PaintElementType::VIEW);
    }
}

#[cfg(windows)]
fn emit_d3d_outcome(
    tab_id: u64,
    browser: Option<&mut Browser>,
    outcome: crate::d3d_frames::PopupOutcome,
    out_tx: &Output,
) {
    match outcome {
        crate::d3d_frames::PopupOutcome::None => {}
        crate::d3d_frames::PopupOutcome::Frame { frame_id, copied } => {
            let _ = out_tx.send(crate::wire::EngineMsg::SharedFrame {
                tab_id,
                frame_id,
                width: copied.width,
                height: copied.height,
                texture: copied.texture,
                release_fence: copied.release_fence,
            });
        }
        crate::d3d_frames::PopupOutcome::NeedsViewInvalidate => invalidate_view(browser),
    }
}

/// Handles `RenderHandler::on_popup_show` for Windows D3D11 shared textures and CPU BGRA frames.
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_popup_show(
    tab_id: u64,
    browser: Option<&mut Browser>,
    show: bool,
    awake: bool,
    frames: &FrameRing,
    cpu_popup: &Mutex<CpuPopupState>,
    frame_seq: &AtomicU64,
    out_tx: &Output,
) {
    #[cfg(windows)]
    if let Some(ring) = frames {
        let outcome = ring.lock().unwrap().on_popup_show(show, awake, || next_id(frame_seq));
        if awake {
            emit_d3d_outcome(tab_id, browser, outcome, out_tx);
        }
        return;
    }
    #[cfg(not(windows))]
    let _ = (frames, browser);
    if let Some(clean) = cpu_popup.lock().unwrap().set_shown(show)
        && awake
    {
        out_tx.paint(tab_id, Paint {
            frame_id: next_id(frame_seq),
            width: clean.width,
            height: clean.height,
            bgra: clean.bgra,
        });
    }
}

/// Handles `RenderHandler::on_popup_size` for Windows D3D11 shared textures and CPU BGRA frames.
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_popup_size(
    tab_id: u64,
    browser: Option<&mut Browser>,
    rect: Option<&Rect>,
    scale: f32,
    awake: bool,
    frames: &FrameRing,
    cpu_popup: &Mutex<CpuPopupState>,
    frame_seq: &AtomicU64,
    out_tx: &Output,
) {
    let parsed = rect.and_then(PopupRect::from_cef);
    #[cfg(windows)]
    if let Some(ring) = frames {
        let outcome = ring.lock().unwrap().on_popup_size(parsed, scale, awake, || next_id(frame_seq));
        if awake {
            emit_d3d_outcome(tab_id, browser, outcome, out_tx);
        }
        return;
    }
    #[cfg(not(windows))]
    let _ = (frames, browser);
    if let Some(frame) = cpu_popup.lock().unwrap().set_rect(parsed, scale)
        && awake
    {
        out_tx.paint(tab_id, Paint {
            frame_id: next_id(frame_seq),
            width: frame.width,
            height: frame.height,
            bgra: frame.bgra,
        });
    }
}

/// Handles `RenderHandler::on_accelerated_paint` for `PaintElementType::VIEW` on Windows D3D11.
#[cfg(windows)]
pub(crate) fn on_d3d_view_paint(
    tab_id: u64,
    frame_id: u64,
    ring: &Mutex<crate::d3d_frames::TabFrames>,
    info: &cef::AcceleratedPaintInfo,
    scale: f32,
    out_tx: &Output,
) {
    let handle = windows::Win32::Foundation::HANDLE(info.shared_texture_handle);
    if let Some(f) = ring.lock().unwrap().copy(handle, info, frame_id, scale) {
        let _ = out_tx.send(crate::wire::EngineMsg::SharedFrame {
            tab_id,
            frame_id,
            width: f.width,
            height: f.height,
            texture: f.texture,
            release_fence: f.release_fence,
        });
    }
}

/// Handles `RenderHandler::on_accelerated_paint` for `PaintElementType::POPUP` on Windows D3D11.
#[cfg(windows)]
pub(crate) fn on_d3d_popup_paint(
    tab_id: u64,
    browser: Option<&mut Browser>,
    ring: &Mutex<crate::d3d_frames::TabFrames>,
    info: &cef::AcceleratedPaintInfo,
    scale: f32,
    frame_seq: &AtomicU64,
    out_tx: &Output,
) {
    let handle = windows::Win32::Foundation::HANDLE(info.shared_texture_handle);
    let outcome = ring.lock().unwrap().copy_popup(handle, info, scale, || next_id(frame_seq));
    emit_d3d_outcome(tab_id, browser, outcome, out_tx);
}

/// Handles `RenderHandler::on_paint` for both `PET_VIEW` and `PET_POPUP` software BGRA frames.
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_cpu_paint(
    tab_id: u64,
    browser: Option<&mut Browser>,
    type_: PaintElementType,
    slice: &[u8],
    width: u32,
    height: u32,
    scale: f32,
    cpu_popup: &Mutex<CpuPopupState>,
    frame_seq: &AtomicU64,
    out_tx: &Output,
) {
    if type_ == PaintElementType::VIEW {
        let bgra = cpu_popup.lock().unwrap().paint_view(width, height, slice, scale);
        out_tx.paint(tab_id, Paint { frame_id: next_id(frame_seq), width, height, bgra });
    } else if type_ == PaintElementType::POPUP {
        match cpu_popup.lock().unwrap().paint_popup(width, height, slice, scale) {
            CpuPopupPaint::Ignore => {}
            CpuPopupPaint::NeedsView => invalidate_view(browser),
            CpuPopupPaint::Frame(frame) => {
                out_tx.paint(tab_id, Paint {
                    frame_id: next_id(frame_seq),
                    width: frame.width,
                    height: frame.height,
                    bgra: frame.bgra,
                });
            }
        }
    }
}