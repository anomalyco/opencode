//! OSR popup widget (`PET_POPUP`) shared-texture compositing on `TabFrames`.

use cef::AcceleratedPaintInfo;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device1, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::Interface;

use super::{Copied, PopupOutcome, RingSlots, TabFrames};
use crate::frame_crop::{RepaintEvent, step_repaint};
use crate::popup_paint::d3d::{copy_region, ensure_backing, stamp_popup};
use crate::popup_paint::{PopupRect, popup_source_rect};

impl TabFrames {
    /// Shows or hides the tab's OSR popup overlay. On hide, re-presents the clean view backing
    /// immediately (or asks the caller to invalidate `PET_VIEW` if no slot is free) and frees
    /// both private backing textures.
    pub fn on_popup_show(
        &mut self,
        show: bool,
        awake: bool,
        next_frame_id: impl FnOnce() -> u64,
    ) -> PopupOutcome {
        if show {
            self.popup.shown = true;
            self.popup.popup = None;
            return PopupOutcome::None;
        }
        self.popup.shown = false;
        self.popup.rect = None;
        self.popup.popup = None;
        let was_dirty = std::mem::replace(&mut self.popup.slot_dirty, false);
        let clean_view = self.popup.view.take();
        if !was_dirty || !awake {
            return PopupOutcome::None;
        }
        let Some(clean) = clean_view else {
            return PopupOutcome::NeedsViewInvalidate;
        };
        let Some(release_name) = self.release.as_ref().map(|r| r.name.clone()) else {
            return PopupOutcome::NeedsViewInvalidate;
        };
        let read = self.prune_retired_at();
        let RingSlots::Active { size, slots } = &mut self.ring else {
            return PopupOutcome::NeedsViewInvalidate;
        };
        if *size != (clean.width, clean.height) {
            return PopupOutcome::NeedsViewInvalidate;
        }
        let Some(slot) = slots.iter_mut().filter(|s| s.frame <= read).min_by_key(|s| s.frame) else {
            step_repaint(&mut self.repaint, RepaintEvent::RingFull);
            return PopupOutcome::NeedsViewInvalidate;
        };
        // SAFETY: `slot.texture` and `clean.texture` have matching `(clean.width, clean.height)` BGRA format.
        unsafe { self.gpu.context.CopyResource(&slot.texture, &clean.texture) };
        if !self.gpu.finish() {
            return PopupOutcome::NeedsViewInvalidate;
        }
        let frame_id = next_frame_id();
        slot.frame = frame_id;
        PopupOutcome::Frame {
            frame_id,
            copied: Copied {
                width: clean.width,
                height: clean.height,
                texture: slot.name.clone(),
                release_fence: release_name,
            },
        }
    }

    /// Updates the OSR popup's logical view rect. Drops the cached popup texture on resize and
    /// re-composites immediately if an already-painted popup moved at the same size.
    pub fn on_popup_size(
        &mut self,
        rect: Option<PopupRect>,
        scale: f32,
        awake: bool,
        next_frame_id: impl FnOnce() -> u64,
    ) -> PopupOutcome {
        let Some(next) = rect else {
            self.popup.rect = None;
            self.popup.popup = None;
            return PopupOutcome::None;
        };
        if self.popup.rect.is_some_and(|prev| prev.width != next.width || prev.height != next.height) {
            self.popup.popup = None;
        }
        let moved = self.popup.rect != Some(next);
        self.popup.rect = Some(next);
        if moved && awake && self.popup.shown && self.popup.popup.is_some() {
            self.present_cached_popup(scale, false, next_frame_id)
        } else {
            PopupOutcome::None
        }
    }

    /// Copies CEF's `PET_POPUP` shared texture (valid only during `OnAcceleratedPaint`) into the
    /// private popup backing texture and composites it over the tab's clean view frame.
    pub fn copy_popup(
        &mut self,
        cef_handle: HANDLE,
        info: &AcceleratedPaintInfo,
        scale: f32,
        next_frame_id: impl FnOnce() -> u64,
    ) -> PopupOutcome {
        if !self.popup.shown || cef_handle.0.is_null() {
            return PopupOutcome::None;
        }
        let Ok(dev1) = self.gpu.device.cast::<ID3D11Device1>() else {
            return PopupOutcome::None;
        };
        let Ok(source) = (unsafe { dev1.OpenSharedResource1::<ID3D11Texture2D>(cef_handle) }) else {
            return PopupOutcome::None;
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.Width == 0 || desc.Height == 0 {
            return PopupOutcome::None;
        }
        let src_rect = popup_source_rect(info, desc.Width, desc.Height);
        let Some(popup_tex) = ensure_backing(&mut self.popup.popup, &self.gpu.device, src_rect.width, src_rect.height) else {
            return PopupOutcome::None;
        };
        let crop = (src_rect.x != 0 || src_rect.y != 0 || src_rect.width != desc.Width || src_rect.height != desc.Height)
            .then_some(src_rect);
        copy_region(&self.gpu.context, popup_tex, &source, crop);
        self.present_cached_popup(scale, true, next_frame_id)
    }

    /// Composites `self.popup.popup` over the clean view backing into a free ring slot.
    /// When `flush_popup_copy` is true, always calls `gpu.finish()` before returning so an
    /// in-flight copy from CEF's transient shared texture completes before the callback exits.
    fn present_cached_popup(
        &mut self,
        scale: f32,
        flush_popup_copy: bool,
        next_frame_id: impl FnOnce() -> u64,
    ) -> PopupOutcome {
        let read = self.prune_retired_at();
        let release_name = self.release.as_ref().map(|r| r.name.clone());
        let mut snapshotted_view = false;
        let active_size = match &self.ring {
            RingSlots::Active { size, slots } => {
                let (w, h) = *size;
                let has_view = matches!(&self.popup.view, Some(v) if v.width == w && v.height == h);
                if !has_view && !self.popup.slot_dirty
                    && let Some(newest) = slots.iter().filter(|s| s.frame > 0).max_by_key(|s| s.frame)
                    && let Some(view_tex) = ensure_backing(&mut self.popup.view, &self.gpu.device, w, h)
                {
                    // SAFETY: `newest.texture` is a clean, finished `w × h` BGRA frame; reading it
                    // does not race with concurrent host reads.
                    unsafe { self.gpu.context.CopyResource(view_tex, &newest.texture) };
                    snapshotted_view = true;
                }
                Some((w, h))
            }
            RingSlots::Empty | RingSlots::Retained { .. } => None,
        };
        let view_ready = active_size.is_some_and(|(w, h)| {
            matches!(&self.popup.view, Some(v) if v.width == w && v.height == h)
        });
        if let (Some((out_w, out_h)), Some(release_name), Some(rect), Some(popup), Some(view)) = (
            active_size.filter(|_| view_ready),
            release_name,
            self.popup.rect,
            self.popup.popup.as_ref(),
            self.popup.view.as_ref(),
        ) && let RingSlots::Active { slots, .. } = &mut self.ring
        {
            if let Some(slot) = slots.iter_mut().filter(|s| s.frame <= read).min_by_key(|s| s.frame) {
                // SAFETY: `slot.texture` and `view.texture` match `(out_w, out_h)` BGRA.
                unsafe { self.gpu.context.CopyResource(&slot.texture, &view.texture) };
                let stamped = stamp_popup(&self.gpu.context, &slot.texture, (out_w, out_h), popup, rect, scale);
                if !self.gpu.finish() {
                    self.drop_failed_popup(flush_popup_copy, snapshotted_view);
                    return PopupOutcome::None;
                }
                let frame_id = next_frame_id();
                slot.frame = frame_id;
                self.popup.slot_dirty = stamped;
                return PopupOutcome::Frame {
                    frame_id,
                    copied: Copied {
                        width: out_w,
                        height: out_h,
                        texture: slot.name.clone(),
                        release_fence: release_name,
                    },
                };
            }
            if flush_popup_copy && !self.gpu.finish() {
                self.drop_failed_popup(true, snapshotted_view);
                return PopupOutcome::None;
            }
            step_repaint(&mut self.repaint, RepaintEvent::RingFull);
            return PopupOutcome::None;
        }
        if flush_popup_copy && !self.gpu.finish() {
            self.drop_failed_popup(true, snapshotted_view);
            return PopupOutcome::None;
        }
        if !view_ready && self.popup.rect.is_some() {
            PopupOutcome::NeedsViewInvalidate
        } else {
            PopupOutcome::None
        }
    }

    fn drop_failed_popup(&mut self, drop_popup: bool, snapshotted_view: bool) {
        if drop_popup {
            self.popup.popup = None;
        }
        if snapshotted_view {
            self.popup.view = None;
        }
    }
}