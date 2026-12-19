//! Sub-rectangle patching (`UpdateRgbaRect`) and off-thread encoded-frame updates
//! (`UpdateEncodedAsync`) for live plugin RGBA surfaces (split from `images/mod.rs`).

use std::sync::Arc;

use rune::Image;
use rune_psychoscript::{Completer, Data};

use super::load::Load;
use super::{Images, MAX_DIRECT_SURFACE_SIDE, MAX_PLUGIN_SURFACE_BYTES, SurfaceNotify, checked_rgba_bytes};

/// Maximum queued off-thread encoded-frame decodes across a window's `Images` store.
pub(super) const MAX_PENDING_SURFACE_DECODES: usize = 128;

pub(super) struct PendingSurfaceDecode {
    pub(super) plugin: String,
    pub(super) vm: Option<u64>,
    pub(super) id: u32,
    pub(super) rev: u64,
    pub(super) byte_len: usize,
    pub(super) image: Image,
    pub(super) done: Completer,
}

impl Images {
    /// Patches a sub-rectangle `[x, y, rw, rh]` of RGBA8 bytes into an existing surface, copying
    /// and resubmitting the updated full frame (preserving the large-frame `ImageCache::rgba_into`
    /// path above `MAX_DIRECT_SURFACE_SIDE`). Returns `false` without mutating the surface when
    /// bounds overflow or existing pixel readback is unavailable/mismatched.
    #[allow(clippy::too_many_arguments)]
    pub fn update_rgba_rect(
        &mut self,
        plugin: &str,
        id: u32,
        x: u32,
        y: u32,
        rw: u32,
        rh: u32,
        bytes: &[u8],
    ) -> bool {
        let Some(needed) = checked_rgba_bytes(rw, rh) else { return false };
        if rw == 0 || rh == 0 || bytes.len() != needed {
            return false;
        }
        let Some(end_x) = x.checked_add(rw) else { return false };
        let Some(end_y) = y.checked_add(rh) else { return false };
        if self.entry_for(plugin, id).filter(|e| e.source_key.is_none()).is_none() {
            return false;
        }
        let cache = self.cache().cloned();
        let Some(entry) = self.map.get_mut(&id) else { return false };
        let Load::Surface { pixels, size: [sw, sh], .. } = &mut entry.load else { return false };
        let (w, h) = (*sw, *sh);
        if end_x > w || end_y > h {
            return false;
        }
        let Some(full_len) = checked_rgba_bytes(w, h) else { return false };
        let Some((pw, ph, mut buf)) = pixels.to_rgba() else { return false };
        if pw != w || ph != h || buf.len() != full_len {
            return false;
        }
        let Some(row_bytes) = (rw as usize).checked_mul(4) else { return false };
        let Some(stride) = (w as usize).checked_mul(4) else { return false };
        let Some(x_off) = (x as usize).checked_mul(4) else { return false };
        for row_idx in 0..(rh as usize) {
            let Some(src_off) = row_idx.checked_mul(row_bytes) else { return false };
            let Some(dst_row) = (y as usize).checked_add(row_idx).and_then(|r| r.checked_mul(stride)) else {
                return false;
            };
            let Some(dst_off) = dst_row.checked_add(x_off) else { return false };
            buf[dst_off..dst_off + row_bytes].copy_from_slice(&bytes[src_off..src_off + row_bytes]);
        }
        if w > MAX_DIRECT_SURFACE_SIDE || h > MAX_DIRECT_SURFACE_SIDE {
            let Some(cache) = cache else { return false };
            cache.rgba_into(pixels, w, h, buf);
        } else {
            pixels.set(w, h, buf);
        }
        entry.revision = entry.revision.wrapping_add(1).max(1);
        self.settle_pending_surface_decodes(|p| p.plugin == plugin && p.id == id);
        true
    }

    /// Decodes encoded image bytes off the UI thread via Rune's `ImageCache` and uploads the
    /// RGBA8 frame into existing surface `id` when ready. Reserves a bounded pending slot before
    /// spawning decode and drops stale completions superseded by newer updates.
    pub fn update_encoded_async(
        &mut self,
        plugin: &str,
        vm: Option<u64>,
        id: u32,
        bytes: Vec<u8>,
        done: Completer,
    ) {
        if bytes.is_empty() || bytes.len() > MAX_PLUGIN_SURFACE_BYTES {
            done.complete(Data::Bool(false));
            return;
        }
        let valid_target = self
            .entry_for(plugin, id)
            .is_some_and(|e| e.source_key.is_none());
        let Some(cache) = valid_target.then(|| self.cache().cloned()).flatten() else {
            done.complete(Data::Bool(false));
            return;
        };
        let existing_pos = self
            .pending_surface_decodes
            .iter()
            .position(|p| p.plugin == plugin && p.id == id);
        if existing_pos.is_none() && self.pending_surface_decodes.len() >= MAX_PENDING_SURFACE_DECODES {
            done.complete(Data::Bool(false));
            return;
        }
        if let Some(pos) = existing_pos {
            let old = self.pending_surface_decodes.remove(pos);
            old.done.complete(Data::Bool(false));
        }
        let rev = {
            let Some(entry) = self.map.get_mut(&id) else {
                done.complete(Data::Bool(false));
                return;
            };
            entry.revision = entry.revision.wrapping_add(1).max(1);
            entry.revision
        };
        let byte_len = bytes.len();
        let image = cache.load(Arc::<[u8]>::from(bytes));
        if image.is_ready() {
            let ok = image
                .pixels()
                .to_rgba()
                .is_some_and(|(w, h, rgba)| self.update_rgba_if_rev(plugin, vm, id, rev, rgba, w, h));
            done.complete(Data::Bool(ok));
            return;
        }
        if image.error().is_some() {
            done.complete(Data::Bool(false));
            return;
        }
        self.pending_surface_decodes.push(PendingSurfaceDecode {
            plugin: plugin.to_owned(),
            vm,
            id,
            rev,
            byte_len,
            image,
            done,
        });
    }

    pub(super) fn drain_pending_surface_decodes(
        &mut self,
        plugin: &str,
        changed: &mut bool,
        only_plugin: &mut bool,
    ) {
        if self.pending_surface_decodes.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_surface_decodes);
        let mut keep = Vec::new();
        for item in pending {
            let current = self
                .entry_for(&item.plugin, item.id)
                .is_some_and(|e| e.revision == item.rev);
            if !current || item.image.error().is_some() || !item.done.is_live() {
                item.done.complete(Data::Bool(false));
            } else if item.image.is_ready() {
                let ok = item
                    .image
                    .pixels()
                    .to_rgba()
                    .is_some_and(|(w, h, rgba)| {
                        self.update_rgba_if_rev(&item.plugin, item.vm, item.id, item.rev, rgba, w, h)
                    });
                if ok && std::mem::take(&mut self.surface_notify) == SurfaceNotify::Changed {
                    *changed = true;
                    *only_plugin &= !plugin.is_empty() && item.plugin == plugin;
                }
                item.done.complete(Data::Bool(ok));
            } else {
                keep.push(item);
            }
        }
        self.pending_surface_decodes = keep;
    }

    /// Removes every pending decode matching `pred` and resolves its completer explicitly with `false`.
    pub(super) fn settle_pending_surface_decodes(&mut self, mut pred: impl FnMut(&PendingSurfaceDecode) -> bool) {
        if self.pending_surface_decodes.is_empty() {
            return;
        }
        let mut i = 0;
        while i < self.pending_surface_decodes.len() {
            if pred(&self.pending_surface_decodes[i]) {
                let item = self.pending_surface_decodes.swap_remove(i);
                item.done.complete(Data::Bool(false));
            } else {
                i += 1;
            }
        }
    }
}