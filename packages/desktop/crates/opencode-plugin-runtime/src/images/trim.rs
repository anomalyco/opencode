//! Bounded active, maintenance, and rest eviction/dehydration for [`super::Images`].

use std::collections::HashMap;
use std::time::Duration;

use super::load::{Load, LoadEvent};
use super::{
    ByteEncoding, Entry, IDLE_VM_IMAGE_TTL, Images, MAX_REST_SOURCE_PIXELS,
    MAX_REST_VM_IMAGE_BYTES, MAX_SOURCE_ENTRIES,
};

/// Pin policy governing which source-keyed images are protected during [`Images::trim_sources`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceTrimPin {
    /// Keep only one newly inserted entry (active ceiling in `load_scaled`).
    Single(u32),
    /// Evict oldest entries down to rest limits without frame pins (full idle `App::on_rest`).
    None,
}

impl Images {
    /// Evicts oldest source-keyed plugin images (favicons, web/data URLs) above rest limits
    /// and releases excess hash-table capacity.
    pub fn rest(&mut self) {
        let _ = self.trim_sources(MAX_SOURCE_ENTRIES, MAX_REST_SOURCE_PIXELS, SourceTrimPin::None);
        self.shrink_tables();
    }

    /// Dehydrates oldest unpinned source-keyed `Load::Loaded` images (with encoded `bytes`) down
    /// to `max_pixels` decoded pixel bytes, dropping decoded RGBA8+mip pixels while preserving
    /// every live `ImageId` handle and every image pinned for the current/previous visibility frame.
    pub fn trim_sources_unpinned(&mut self, max_pixels: usize) -> bool {
        if self.frame_gen.get() == 0 {
            return false;
        }
        let decoded_weight = |e: &Entry| match &e.load {
            Load::Loaded { size: [w, h], .. } => {
                (*w as usize).saturating_mul(*h as usize).saturating_mul(16) / 3
            }
            Load::Decoding { bytes, .. } => bytes.len(),
            _ => 0,
        };
        let mut pixels: usize =
            self.map.values().filter(|e| e.source_key.is_some()).map(&decoded_weight).sum();
        let mut dehydrated = false;
        while pixels > max_pixels {
            let oldest = self
                .map
                .iter()
                .filter(|(_, e)| {
                    e.source_key.is_some()
                        && !self.is_pinned(e)
                        && matches!(e.encoding, ByteEncoding::Encoded { .. })
                        && matches!(&e.load, Load::Loaded { bytes, .. } if !bytes.is_empty())
                })
                .min_by_key(|(_, e)| e.last_used.get())
                .map(|(&id, e)| (id, decoded_weight(e)));
            let Some((id, weight)) = oldest else { break };
            let _ = self.step(id, LoadEvent::Dehydrate);
            pixels = pixels.saturating_sub(weight);
            dehydrated = true;
        }
        dehydrated
    }

    /// Returns `true` when source-keyed plugin images currently hold more than `max_pixels`
    /// decoded pixel bytes (`Load::Loaded` / `Load::Decoding`), letting active 30 s sweeps skip
    /// visibility-pin walks completely when already under budget.
    pub fn has_excess_source_pixels(&self, max_pixels: usize) -> bool {
        if self.frame_gen.get() == 0 {
            return false;
        }
        let mut total = 0usize;
        for e in self.map.values() {
            if e.source_key.is_none() {
                continue;
            }
            let w = match &e.load {
                Load::Loaded { size: [w, h], .. } => {
                    (*w as usize).saturating_mul(*h as usize).saturating_mul(16) / 3
                }
                Load::Decoding { bytes, .. } => bytes.len(),
                _ => 0,
            };
            total = total.saturating_add(w);
            if total > max_pixels {
                return true;
            }
        }
        false
    }

    /// Active 30-second unpinned source-image trim: dehydrates unpinned encoded source-keyed
    /// plugin images down to `MAX_REST_SOURCE_PIXELS` (`16 MiB`) while leaving live surfaces,
    /// raw RGBA, VM-scoped captures, and visibly pinned images untouched.
    pub fn trim_active_sources(&mut self) -> bool {
        let trimmed = self.trim_sources_unpinned(MAX_REST_SOURCE_PIXELS);
        if trimmed {
            self.shrink_tables();
        }
        trimmed
    }

    /// Quiet active-session 5-minute maintenance trim (100% lossless for live `ImageId` handles):
    /// 1. Dehydrates unpinned source-keyed `Load::Loaded` images down to `MAX_REST_SOURCE_PIXELS`
    ///    (`16 MiB`), dropping decoded RGBA8+mip pixels while keeping encoded bytes and dimensions.
    /// 2. Dehydrates unpinned VM-scoped `Load::Loaded` images (`vm.is_some()` with encoded bytes,
    ///    e.g. stale `Embeds:CaptureAsync` PNGs) idle `>= 5 min` above `MAX_REST_VM_IMAGE_BYTES`
    ///    (`2 MiB`) per plugin, leaving live `Load::Surface`, raw RGBA, and `vm: None` untouched.
    pub fn trim_maintenance(&mut self) -> bool {
        let mut trimmed = self.trim_sources_unpinned(MAX_REST_SOURCE_PIXELS);
        trimmed |= self.trim_idle_vm_images(IDLE_VM_IMAGE_TTL, MAX_REST_VM_IMAGE_BYTES);
        self.shrink_tables();
        trimmed
    }

    fn shrink_tables(&mut self) {
        if self.map.capacity() > self.map.len().saturating_mul(2).saturating_add(16) {
            self.map.shrink_to(self.map.len().max(16));
        }
        if self.by_source.capacity() > self.by_source.len().saturating_mul(2).saturating_add(16) {
            self.by_source.shrink_to(self.by_source.len().max(16));
        }
    }

    pub(super) fn trim_sources(
        &mut self,
        max_entries: usize,
        max_pixels: usize,
        pin: SourceTrimPin,
    ) -> bool {
        let weight_of = |e: &Entry| match &e.load {
            Load::Loaded { size: [w, h], .. } => {
                (*w as usize).saturating_mul(*h as usize).saturating_mul(16) / 3
            }
            Load::Decoding { bytes, .. } | Load::Dehydrated { bytes, .. } => bytes.len(),
            _ => 0,
        };
        let mut count = self.by_source.len();
        let mut pixels: usize =
            self.map.values().filter(|e| e.source_key.is_some()).map(&weight_of).sum();
        let mut evicted = false;
        while count > 1 && (count > max_entries || pixels > max_pixels) {
            let need_pixels = count <= max_entries;
            let oldest = self
                .map
                .iter()
                .filter(|(id, e)| {
                    let pinned = match pin {
                        SourceTrimPin::Single(p) => **id == p,
                        SourceTrimPin::None => false,
                    };
                    e.source_key.is_some()
                        && !pinned
                        && !matches!(e.load, Load::Fetching)
                        && (!need_pixels || weight_of(e) > 0)
                })
                .min_by_key(|(_, e)| e.last_used.get())
                .map(|(&id, _)| id);
            let Some(id) = oldest else { break };
            if let Some(removed) = self.map.remove(&id) {
                evicted = true;
                if matches!(removed.load, Load::Decoding { .. }) {
                    self.decoding_count = self.decoding_count.saturating_sub(1);
                }
                pixels = pixels.saturating_sub(weight_of(&removed));
                if let Some((key, max_size)) = removed.source_key {
                    self.by_source.remove(&(removed.plugin, key, max_size));
                    count = count.saturating_sub(1);
                }
            }
        }
        evicted
    }

    fn trim_idle_vm_images(&mut self, idle_for: Duration, max_bytes_per_plugin: usize) -> bool {
        #[derive(Default)]
        struct PluginVmBucket {
            total: usize,
            idle: Vec<(u32, u64, usize)>,
        }
        if self.frame_gen.get() == 0 {
            return false;
        }
        let now = rune::time::Instant::now();
        let mut by_plugin: HashMap<String, PluginVmBucket> = HashMap::new();
        for (&id, e) in &self.map {
            if e.vm.is_none()
                || e.source_key.is_some()
                || !matches!(e.encoding, ByteEncoding::Encoded { .. })
            {
                continue;
            }
            let Load::Loaded { size: [w, h], bytes, .. } = &e.load else { continue };
            if bytes.is_empty() {
                continue;
            }
            let sz = (*w as usize).saturating_mul(*h as usize).saturating_mul(4).max(bytes.len());
            let bucket = by_plugin.entry(e.plugin.clone()).or_default();
            bucket.total = bucket.total.saturating_add(sz);
            if !self.is_pinned(e) && now.saturating_duration_since(e.last_used_at.get()) >= idle_for
            {
                bucket.idle.push((id, e.last_used.get(), sz));
            }
        }
        let mut dehydrated = false;
        for (_, mut bucket) in by_plugin {
            if bucket.total <= max_bytes_per_plugin || bucket.idle.is_empty() {
                continue;
            }
            bucket.idle.sort_by_key(|(_, tick, _)| *tick);
            for (id, _, sz) in bucket.idle {
                if bucket.total <= max_bytes_per_plugin {
                    break;
                }
                let _ = self.step(id, LoadEvent::Dehydrate);
                bucket.total = bucket.total.saturating_sub(sz);
                dehydrated = true;
            }
        }
        dehydrated
    }
}
