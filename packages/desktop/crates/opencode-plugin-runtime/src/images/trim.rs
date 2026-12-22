//! Bounded active, maintenance, rest eviction/dehydration, and memory accounting for [`super::Images`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use super::load::{Load, LoadEvent};
use super::{
    ByteEncoding, Entry, Fetched, IDLE_VM_IMAGE_TTL, Images, MAX_PLUGIN_VM_IMAGE_BYTES,
    MAX_PLUGIN_VM_IMAGES, MAX_REST_SOURCE_PIXELS, MAX_REST_VM_IMAGE_BYTES, MAX_SOURCE_ENTRIES,
    rgba_bytes,
};

/// Pin policy governing which source-keyed images are protected during [`Images::trim_sources`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceTrimPin {
    /// Keep only one newly inserted entry (active ceiling in `load_scaled`).
    Single(u32),
    /// Evict oldest entries down to rest limits without frame pins (full idle `App::on_rest`).
    None,
}

fn decoded_weight(e: &Entry) -> usize {
    match &e.load {
        Load::Loaded { size: [w, h], .. } => (*w as usize).saturating_mul(*h as usize).saturating_mul(16) / 3,
        Load::Decoding { bytes, .. } => bytes.len(),
        _ => 0,
    }
}

fn source_weight(e: &Entry) -> usize {
    match &e.load {
        Load::Dehydrated { bytes, .. } => bytes.len(),
        _ => decoded_weight(e),
    }
}

impl Images {
    /// Enforces per-plugin VM-scoped image count and byte budgets before inserting a new image.
    pub(super) fn evict_vm_images(&mut self, plugin: &str, incoming_bytes: usize) {
        let mut owned: Vec<(u32, u64, usize)> = self
            .map
            .iter()
            .filter(|(_, e)| e.plugin == plugin && e.vm.is_some() && e.source_key.is_none() && !matches!(e.load, Load::Surface { .. }))
            .map(|(&id, e)| {
                let sz = match &e.load {
                    Load::Loaded { size: [w, h], bytes, .. } => rgba_bytes(*w, *h).max(bytes.len()),
                    Load::Decoding { bytes, .. } | Load::Dehydrated { bytes, .. } => bytes.len(),
                    _ => 0,
                };
                (id, e.last_used.get(), sz)
            })
            .collect();
        let mut total_bytes: usize = owned.iter().map(|(_, _, sz)| *sz).sum();
        let mut count = owned.len();
        if count < MAX_PLUGIN_VM_IMAGES && total_bytes.saturating_add(incoming_bytes) <= MAX_PLUGIN_VM_IMAGE_BYTES {
            return;
        }
        owned.sort_unstable_by_key(|&(id, tick, _)| (tick, id));
        for (id, _, sz) in owned {
            if count < MAX_PLUGIN_VM_IMAGES && total_bytes.saturating_add(incoming_bytes) <= MAX_PLUGIN_VM_IMAGE_BYTES {
                break;
            }
            self.remove_entry(id);
            count = count.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(sz);
        }
    }

    /// Evicts oldest source-keyed plugin images (favicons, web/data URLs) above rest limits
    /// and releases excess hash-table capacity.
    pub fn rest(&mut self) {
        self.trim_sources(MAX_SOURCE_ENTRIES, MAX_REST_SOURCE_PIXELS, SourceTrimPin::None);
        self.shrink_tables();
    }

    /// Dehydrates oldest unpinned source-keyed `Load::Loaded` images (with encoded `bytes`) down
    /// to `max_pixels` decoded pixel bytes, dropping decoded RGBA8+mip pixels while preserving
    /// every live `ImageId` handle and every image pinned for the current/previous visibility frame.
    pub fn trim_sources_unpinned(&mut self, max_pixels: usize) -> bool {
        if self.frame_gen.get() == 0 {
            return false;
        }
        let mut pixels: usize = self.map.values().filter(|e| e.source_key.is_some()).map(decoded_weight).sum();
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
            self.step(id, LoadEvent::Dehydrate);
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
        for e in self.map.values().filter(|e| e.source_key.is_some()) {
            total = total.saturating_add(decoded_weight(e));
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
        let mut count = self.by_source.len();
        let mut pixels: usize = self.map.values().filter(|e| e.source_key.is_some()).map(source_weight).sum();
        let mut evicted = false;
        while count > 1 && (count > max_entries || pixels > max_pixels) {
            let need_pixels = count <= max_entries;
            let oldest = self
                .map
                .iter()
                .filter(|(id, e)| {
                    let pinned = matches!(pin, SourceTrimPin::Single(p) if **id == p);
                    e.source_key.is_some()
                        && !pinned
                        && !matches!(e.load, Load::Fetching)
                        && (!need_pixels || source_weight(e) > 0)
                })
                .min_by_key(|(_, e)| e.last_used.get())
                .map(|(&id, _)| id);
            let Some(id) = oldest else { break };
            if let Some(removed) = self.map.remove(&id) {
                evicted = true;
                if matches!(removed.load, Load::Decoding { .. }) {
                    self.decoding_count = self.decoding_count.saturating_sub(1);
                }
                pixels = pixels.saturating_sub(source_weight(&removed));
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
            if e.vm.is_none() || e.source_key.is_some() || !matches!(e.encoding, ByteEncoding::Encoded { .. }) {
                continue;
            }
            let Load::Loaded { size: [w, h], bytes, .. } = &e.load else { continue };
            if bytes.is_empty() {
                continue;
            }
            let sz = rgba_bytes(*w, *h).max(bytes.len());
            let bucket = by_plugin.entry(e.plugin.clone()).or_default();
            bucket.total = bucket.total.saturating_add(sz);
            if !self.is_pinned(e) && now.saturating_duration_since(e.last_used_at.get()) >= idle_for {
                bucket.idle.push((id, e.last_used.get(), sz));
            }
        }
        let mut dehydrated = false;
        for (_, mut bucket) in by_plugin {
            if bucket.total <= max_bytes_per_plugin || bucket.idle.is_empty() {
                continue;
            }
            bucket.idle.sort_unstable_by_key(|&(id, tick, _)| (tick, id));
            for (id, _, sz) in bucket.idle {
                if bucket.total <= max_bytes_per_plugin {
                    break;
                }
                self.step(id, LoadEvent::Dehydrate);
                bucket.total = bucket.total.saturating_sub(sz);
                dehydrated = true;
            }
        }
        dehydrated
    }

    /// Approximate CPU-heap bytes owned by plugin image metadata and encoded `Arc<[u8]>` buffers (deduped via `seen_bytes`).
    pub fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = self
            .map
            .capacity()
            .saturating_mul(size_of::<u32>() + size_of::<Entry>() + 1)
            .saturating_add(
                self.by_source
                    .capacity()
                    .saturating_mul(size_of::<(String, String, Option<u32>)>() + size_of::<u32>() + 1),
            );
        let mut arc_bytes = |bytes: &Arc<[u8]>| -> usize {
            if !bytes.is_empty() && seen_bytes.insert(Arc::as_ptr(bytes).cast::<()>().addr()) {
                bytes.len()
            } else {
                0
            }
        };
        for e in self.map.values() {
            total = total
                .saturating_add(e.plugin.capacity())
                .saturating_add(e.source_key.as_ref().map_or(0, |(k, _)| k.capacity()));
            match &e.load {
                Load::Decoding { bytes, .. } | Load::Loaded { bytes, .. } | Load::Dehydrated { bytes, .. } => {
                    total = total.saturating_add(arc_bytes(bytes));
                }
                Load::Failed(msg) => total = total.saturating_add(msg.capacity()),
                Load::Fetching | Load::Surface { .. } => {}
            }
        }
        for (p, s, _) in self.by_source.keys() {
            total = total.saturating_add(p.capacity()).saturating_add(s.capacity());
        }
        if let Ok(q) = self.fetched.try_lock() {
            total = total.saturating_add(q.capacity().saturating_mul(size_of::<Fetched>()));
            for (_, res) in q.iter() {
                match res {
                    Ok((_, bytes)) => total = total.saturating_add(arc_bytes(bytes)),
                    Err(msg) => total = total.saturating_add(msg.capacity()),
                }
            }
        }
        total = total.saturating_add(self.pending_surface_decodes.capacity().saturating_mul(size_of::<super::surface::PendingSurfaceDecode>()));
        for p in &self.pending_surface_decodes {
            total = total.saturating_add(p.plugin.capacity()).saturating_add(p.byte_len);
        }
        total
    }

    /// Approximate decoded CPU pixel bytes held across loaded plugin images and live RGBA surfaces
    /// (deduplicated by `rune::ImageId`, strictly disjoint from encoded `estimated_bytes`).
    pub fn decoded_pixel_bytes(&self) -> usize {
        let mut seen: HashSet<rune::ImageId> = HashSet::new();
        let mut total = 0usize;
        for e in self.map.values() {
            match &e.load {
                Load::Loaded { image, .. } | Load::Decoding { image, .. } if seen.insert(image.id()) => {
                    total = total.saturating_add(image.decoded_bytes());
                }
                Load::Surface { size: [w, h], .. } => total = total.saturating_add(rgba_bytes(*w, *h)),
                _ => {}
            }
        }
        total
    }
}
