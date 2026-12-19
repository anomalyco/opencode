//! Prefetch helpers and `MediaStore` lifecycle / budget-trimming entrypoints.

use std::collections::HashSet;
use std::hash::BuildHasher;

use opencode_kit::model::{Attachment, Message};
use rune::ImageCache;

use super::budget::{
    GLOBAL_PIXEL_BUDGET, GLOBAL_REF_BYTES_BUDGET, PeerScope, Pin, Residency,
};
use super::cache::{
    self, Retention, assistant_max_pt, dimensions, display_scale, scaled_weight, slice_max_pt,
    target_px,
};
use super::{MediaGarbage, MediaStore, PreparedImage, decodable, drop_media_garbage};

pub(super) fn each_attachment_slice_rev(messages: &[Message], mut visit: impl FnMut(&[Attachment], f32)) {
    use opencode_kit::model::{Part, user_files};
    for m in messages.iter().rev() {
        match m {
            Message::User { id, .. } => {
                let files = user_files(id);
                visit(&files, slice_max_pt(&files));
            }
            Message::Assistant(a) => {
                let max_pt = assistant_max_pt(&a.parts);
                for p in a.parts.iter().rev() {
                    if let Part::Tool(t) = p {
                        visit(t.files(), max_pt);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Called only on the page worker. Newest attachments first, decoded at thumbnail scale and
/// bounded so page prefetch never spikes CPU RAM; older history stays demand-loaded.
pub fn prepare_images(messages: &[Message], cache: &ImageCache) -> Vec<PreparedImage> {
    let scale = display_scale();
    let display = cache::WindowCache::page_display(cache);
    let mut prepared = Vec::new();
    let mut weight = 0usize;
    each_attachment_slice_rev(messages, |files, max_pt| {
        let max_px = target_px(max_pt, scale);
        for f in files.iter().rev() {
            if !decodable(&f.mime) || f.media.is_some() || f.bytes.is_empty() || prepared.len() >= cache::PREPARE_MAX_IMAGES {
                continue;
            }
            let size = dimensions(&f.bytes);
            let w = scaled_weight(size, max_px);
            if !prepared.is_empty() && weight + w > cache::PREPARE_PIXEL_BUDGET { continue; }
            weight += w;
            prepared.push(PreparedImage::with_size(cache, f.bytes.clone(), &f.mime, size, max_pt, scale, display));
        }
    });
    prepared
}

/// How many decodable images a page carries inline, and their encoded bytes.
pub fn inline_images(messages: &[Message]) -> (usize, usize) {
    let (mut count, mut bytes) = (0, 0);
    each_attachment_slice_rev(messages, |files, _| {
        for f in files.iter().filter(|f| decodable(&f.mime) && f.media.is_none()) {
            count += 1;
            bytes += f.bytes.len();
        }
    });
    (count, bytes)
}

impl MediaStore {
    /// Advances the render-frame epoch once per view pass so eviction never drops images touched
    /// in the current frame, and restores `Active` residency when a parked server renders again.
    pub fn begin_frame(&self) {
        if let Some(cache) = self.cache.borrow_mut().as_mut() { cache.sync(); }
        self.slot.clock.begin_frame();
        self.markdown.begin_frame();
    }

    /// Parks a swapped-out server store: closes any open full-resolution lightbox, clears frozen
    /// render-frame protection so background frames can yield, and trims to the parked warm floor.
    pub fn park(&mut self) {
        if self.slot.clock.park() {
            self.markdown.set_residency(Residency::Parked);
            self.clear_viewing();
            self.slot.trim_parked(&self.media);
        }
    }

    /// Closes any open lightbox, dropping its full-resolution image off the UI thread.
    pub fn clear_viewing(&mut self) {
        if let Some(viewing) = self.viewing.take() {
            opencode_ui::drop_off_ui(viewing);
        }
    }

    /// Whether tab-switch eviction needs pins for pixels, reload handles or encoded refs.
    pub fn needs_tab_switch_pins(&self) -> bool {
        self.slot.needs_tab_switch_pins(&self.media)
    }

    /// Enforces active-session LRU budgets (or parked warm floor for parked background servers).
    pub fn trim_active(&self) { self.slot.trim_active(&self.media, self.viewing_pin()); }

    /// Trims decoded pixels + offscreen refetchable encoded bytes down to rest budgets.
    pub fn rest(&self) {
        if self.slot.clock.is_parked() { self.rest_pixels(); return; }
        self.slot.trim_rest(&self.media, self.viewing_pin());
    }

    /// Dehydrates departing-tab pixels and trims `MdStore` on tab switch while pinning `pinned` +
    /// incoming tab entries.
    pub fn trim_on_tab_switch<S1: BuildHasher, S2: BuildHasher>(
        &self,
        pinned: &[Attachment],
        ref_hashes: Option<&HashSet<String, S1>>,
        inline_keys: Option<&HashSet<(usize, usize), S2>>,
    ) {
        let viewing = self.viewing_pin();
        let pin = viewing.set(pinned, ref_hashes, inline_keys);
        self.slot.trim_on_tab_switch(&self.media, pin, viewing.md());
    }

    /// Quiet 5-minute maintenance: trim cold pixels, off-tab refs and native offscreen Markdown sources.
    pub fn trim_maintenance<S: BuildHasher>(&self, pinned: &[Attachment], active_ref_hashes: &HashSet<String, S>) {
        self.slot.trim_maintenance(&self.media, self.viewing_pin(), pinned, active_ref_hashes);
    }

    /// Drops all decoded CPU pixels across inline, `media:` refs, and markdown pictures.
    pub fn rest_pixels(&self) { self.slot.rest_pixels(&self.media); }

    /// `wasm32` tab-hide reclaim: demotes all decoded CPU thumbnail pixels to `0 B`
    /// (`RefSlot::Decoded -> Held`), retains compressed `ref_bytes` only for the active session
    /// up to `1 MiB`, and releases evicted buffers synchronously.
    #[cfg(target_arch = "wasm32")]
    pub fn rest_hidden<S: BuildHasher>(&self, pinned: &[Attachment], active_ref_hashes: &HashSet<String, S>, keep_active_bytes: bool) {
        self.slot.rest_hidden(&self.media, self.viewing_pin(), pinned, active_ref_hashes, keep_active_bytes);
    }

    /// Transitions `wasm32` media caches from `Hidden -> Visible` on `visibility(true)`, bumping
    /// `media`/`markdown` versions when resuming from hidden so views re-decode cleanly.
    #[cfg(target_arch = "wasm32")]
    pub fn resume_visible(&self) -> bool { self.slot.resume_visible(&self.media) }

    /// Current display retention policy, falling back to this window cache's last settled (or
    /// hardware-seeded) tier when called outside a `view()` render-tier scope (e.g. `on_press`
    /// lightbox opens or opening polls).
    pub(super) fn display_retention(&self) -> Retention {
        match crate::style::render_tier() {
            Some(_) => Retention::current(),
            None => self.cache.borrow().as_ref().map_or_else(Retention::seeded, |c| c.display),
        }
    }

    pub(super) fn evict_pixels(&self, budget: usize, pin: Pin<'_>) {
        let mut garbage = MediaGarbage::default();
        self.slot.evict_local_and_global_pixels(budget, GLOBAL_PIXEL_BUDGET, pin, true, PeerScope::ParkedThenActive, &mut garbage);
        drop_media_garbage(garbage);
    }

    pub(super) fn evict_ref_bytes(&self, local_budget: usize, pin: Pin<'_>, protect_frame: bool) {
        let mut garbage = MediaGarbage::default();
        self.slot.evict_local_and_global_ref_bytes(local_budget, GLOBAL_REF_BYTES_BUDGET, pin, protect_frame, &mut garbage);
        drop_media_garbage(garbage);
    }
}