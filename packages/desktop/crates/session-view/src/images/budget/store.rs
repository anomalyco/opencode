//! Per-store trimming for active, resting and parked media.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::hash::BuildHasher;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_kit::model::Attachment;
use rustc_hash::FxHashMap;

use crate::images::cache::{self, RefSlot, shrink_store_tables};
use crate::images::markdown::MdStore;
use crate::images::{Fetched, InlineEntry, MediaGarbage, MediaStore, drop_media_garbage};

#[cfg(target_arch = "wasm32")]
use super::{
    HIDDEN_MD_BYTES_BUDGET, HIDDEN_REF_BYTES_BUDGET, VisibilityEffect, VisibilityEvent,
    VisibilityMode, step_visibility,
};
use super::{
    GLOBAL_MD_PIXEL_BUDGET, GLOBAL_MD_REST_PIXEL_BUDGET, GLOBAL_PIXEL_BUDGET, GLOBAL_REF_BYTES_BUDGET,
    GLOBAL_REST_PIXEL_BUDGET, GLOBAL_REST_REF_BYTES_BUDGET, GLOBAL_TAB_SWITCH_PIXEL_BUDGET,
    MD_BYTES_BUDGET, MD_PARKED_BYTES_BUDGET, MD_PARKED_PIXEL_BUDGET, MD_PIXEL_BUDGET, MD_REST_PIXEL_BUDGET,
    Metric, PARKED_PIXEL_BUDGET, PARKED_REF_BYTES_BUDGET, PeerScope, Pin, ResidencyClock, StoreSlot,
    ViewingPin, metric_excess, next_store_id, register, trim_metric_peers,
};

#[derive(Clone, Copy)]
enum MdTrim {
    Active(usize, usize, usize),
    TabSwitch,
    Rest,
    Pixels(usize, usize),
}

#[derive(Clone, Copy)]
enum TrimProtect {
    None,
    MountedRefsOnly,
    FrameAndMounted,
}

impl StoreSlot {
    pub(in crate::images) fn new(media_state: Arc<Mutex<FxHashMap<String, Fetched>>>, media_version: Arc<AtomicU64>, markdown: Rc<MdStore>) -> Rc<Self> {
        let slot = Rc::new(Self {
            id: next_store_id(),
            clock: ResidencyClock::default(),
            #[cfg(target_arch = "wasm32")]
            visibility: Cell::new(VisibilityMode::Visible),
            can_refetch: Cell::new(false),
            images: RefCell::default(),
            refs: RefCell::default(),
            ref_sizes: RefCell::default(),
            shas: RefCell::default(),
            media_state,
            media_version,
            markdown,
        });
        register(&slot);
        slot
    }

    pub(super) fn is_parked(&self) -> bool { self.clock.is_parked() }
    pub(super) fn sort_key(&self) -> (bool, u64) { (!self.is_parked(), self.clock.last_active().max(self.markdown.last_active())) }
    pub(super) fn pixel_bytes(&self) -> usize {
        let (Ok(images), Ok(refs)) = (self.images.try_borrow(), self.refs.try_borrow()) else { return 0 };
        cache::pixel_bytes(&images, &refs)
    }
    pub(super) fn ref_bytes(&self) -> usize { self.refs.try_borrow().map_or(0, |r| cache::ref_bytes(&r)) }

    fn sync_demoted(&self, demoted: Vec<(String, Arc<[u8]>)>) {
        if demoted.is_empty() { return; }
        let mut state = self.media_state.lock().unwrap_or_else(|e| e.into_inner());
        for (hash, bytes) in demoted { state.insert(hash, Fetched::Ready(bytes)); }
    }

    fn sync_dropped(&self, dropped: Vec<String>, shrink: bool, garbage: &mut MediaGarbage) {
        if dropped.is_empty() { return; }
        let mut state = self.media_state.lock().unwrap_or_else(|e| e.into_inner());
        for hash in dropped {
            if let Some(old) = state.remove(&hash) { garbage.fetched.push(old); }
        }
        if shrink { cache::shrink_map(&mut state, 16); }
    }

    fn bump_media_version(&self) {
        self.media_version.fetch_add(1, Ordering::AcqRel);
    }

    fn run_local_pixels(&self, limit: usize, pin: Pin<'_>, cur_frame: Option<u64>, protect_mounted: bool, garbage: &mut MediaGarbage) -> usize {
        let (mut images, mut refs) = (self.images.borrow_mut(), self.refs.borrow_mut());
        let (demoted, cancelled) = cache::evict_pixels(&mut images, &mut refs, limit, pin, cur_frame, protect_mounted, garbage);
        let after = cache::pixel_bytes(&images, &refs);
        drop((images, refs));
        self.sync_demoted(demoted);
        if cancelled { self.bump_media_version(); }
        after
    }

    fn run_local_ref_bytes(&self, limit: usize, pin: Pin<'_>, cur_frame: Option<u64>, protect_mounted: bool, garbage: &mut MediaGarbage) -> usize {
        let mut refs = self.refs.borrow_mut();
        let (dropped, cancelled) = cache::evict_ref_bytes(&mut refs, limit, pin, cur_frame, protect_mounted, garbage);
        let after = cache::ref_bytes(&refs);
        drop(refs);
        self.sync_dropped(dropped, false, garbage);
        if cancelled { self.bump_media_version(); }
        after
    }

    #[allow(clippy::too_many_arguments)]
    fn evict_metric(&self, metric: Metric, local_budget: usize, global_budget: usize, pin: Pin<'_>, protect_frame: bool, protect_mounted: bool, garbage: &mut MediaGarbage) {
        if matches!(metric, Metric::RefBytes) && !self.can_refetch.get() { return; }
        let cur_frame = protect_frame.then(|| self.clock.protect_frame()).flatten();
        let protect_mounted = protect_mounted && !self.is_parked();
        let trim_self = |limit: usize, g: &mut MediaGarbage| match metric {
            Metric::Pixels(_) => self.run_local_pixels(limit, pin, cur_frame, protect_mounted, g),
            Metric::RefBytes => self.run_local_ref_bytes(limit, pin, cur_frame, protect_mounted, g),
        };
        let self_used = trim_self(local_budget, garbage);
        let excess = metric_excess(metric, self.id, self_used, global_budget);
        if excess == 0 { return; }
        if self.is_parked() {
            // Parked caller yields its own warm bytes FIRST (never evicts an incoming server or Active peer).
            let after = trim_self(self_used.saturating_sub(excess), garbage);
            let rem = excess.saturating_sub(self_used.saturating_sub(after));
            if rem > 0 { let _ = trim_metric_peers(metric.parked_only(), self.id, rem, garbage); }
            return;
        }
        let rem = trim_metric_peers(metric, self.id, excess, garbage);
        if rem > 0 { let _ = trim_self(self_used.saturating_sub(rem), garbage); }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::images) fn evict_local_and_global_pixels(&self, local_budget: usize, global_budget: usize, pin: Pin<'_>, protect_frame: bool, protect_mounted: bool, peer_scope: PeerScope, garbage: &mut MediaGarbage) {
        self.evict_metric(Metric::Pixels(peer_scope), local_budget, global_budget, pin, protect_frame, protect_mounted, garbage);
    }

    pub(in crate::images) fn evict_local_and_global_ref_bytes(&self, local_budget: usize, global_budget: usize, pin: Pin<'_>, protect_frame: bool, protect_mounted: bool, garbage: &mut MediaGarbage) {
        self.evict_metric(Metric::RefBytes, local_budget, global_budget, pin, protect_frame, protect_mounted, garbage);
    }

    #[allow(clippy::too_many_arguments)]
    fn trim_with_budgets(
        &self, media: &cache::Media, pins: (Pin<'_>, Pin<'_>), md_pin: Option<(Option<&str>, &str)>,
        px: (usize, usize), refs: (usize, usize), md: MdTrim,
        protect: TrimProtect, scope: PeerScope, floor: usize, mut garbage: MediaGarbage,
    ) {
        let (protect_frame, protect_mounted_px, protect_mounted_refs) = match protect {
            TrimProtect::None => (false, false, false),
            TrimProtect::MountedRefsOnly => (false, false, true),
            TrimProtect::FrameAndMounted => (true, true, true),
        };
        cache::prune_orphan_inline(&mut self.images.borrow_mut(), &self.refs.borrow(), &media.state, &mut garbage);
        self.evict_local_and_global_pixels(px.0, px.1, pins.0, protect_frame, protect_mounted_px, scope, &mut garbage);
        self.evict_local_and_global_ref_bytes(refs.0, refs.1, pins.1, protect_frame, protect_mounted_refs, &mut garbage);
        media.prune_orphaned_ready(&self.refs.borrow(), pins.1, &mut garbage);
        match md {
            MdTrim::Active(mp, mb, gp) => self.markdown.trim(mp, mb, gp, md_pin, scope),
            MdTrim::TabSwitch => self.markdown.trim_tab_switch(md_pin),
            MdTrim::Rest => self.markdown.trim_rest(md_pin),
            MdTrim::Pixels(mp, gp) => self.markdown.trim_pixels(mp, gp, md_pin, scope),
        }
        self.shrink_tables(floor);
        drop_media_garbage(garbage);
    }

    pub(in crate::images) fn trim_active(&self, media: &cache::Media, viewing: ViewingPin<'_>) {
        if self.is_parked() { self.trim_parked(media); return; }
        let p = viewing.pin();
        self.trim_with_budgets(
            media, (p, p), viewing.md(),
            (cache::PIXEL_BUDGET, GLOBAL_PIXEL_BUDGET), (cache::REF_BYTES_BUDGET, GLOBAL_REF_BYTES_BUDGET),
            MdTrim::Active(MD_PIXEL_BUDGET, MD_BYTES_BUDGET, GLOBAL_MD_PIXEL_BUDGET),
            TrimProtect::FrameAndMounted, PeerScope::ParkedThenActive, 16, MediaGarbage::default(),
        );
    }

    pub(in crate::images) fn trim_rest(&self, media: &cache::Media, viewing: ViewingPin<'_>) {
        // Rest ceilings apply only to `self` and `Parked` peers — never trim an `Active` peer.
        let p = viewing.pin();
        self.trim_with_budgets(
            media, (p, p), viewing.md(),
            (cache::REST_PIXEL_BUDGET, GLOBAL_REST_PIXEL_BUDGET), (cache::REST_REF_BYTES_BUDGET, GLOBAL_REST_REF_BYTES_BUDGET),
            MdTrim::Rest, TrimProtect::MountedRefsOnly, PeerScope::ParkedOnly, 0, MediaGarbage::default(),
        );
    }

    /// Whether tab-switch eviction needs pins for pixels, reload handles or encoded refs.
    pub(in crate::images) fn needs_tab_switch_pins(&self, media: &cache::Media) -> bool {
        if self.is_parked() { return false; }
        if cache::reload_bytes(&self.images.borrow(), &self.refs.borrow()) > super::RELOAD_BYTES {
            return true;
        }
        let px = self.pixel_bytes();
        if px > cache::TAB_SWITCH_PIXEL_BUDGET
            || (px > 0 && metric_excess(Metric::Pixels(PeerScope::ParkedOnly), self.id, px, GLOBAL_TAB_SWITCH_PIXEL_BUDGET) > 0)
        { return true; }
        if self.can_refetch.get() {
            let rb = self.ref_bytes();
            if rb > cache::REF_BYTES_BUDGET || metric_excess(Metric::RefBytes, self.id, rb, GLOBAL_REF_BYTES_BUDGET) > 0 { return true; }
        }
        media.has_ready()
    }

    /// Tab-switch cleanup: drains parked peer pixels to `0` and dehydrates departing-tab decoded
    /// pixels down to `TAB_SWITCH_PIXEL_BUDGET` / `GLOBAL_TAB_SWITCH_PIXEL_BUDGET` with
    /// `protect_frame = false` while `pin` keeps the incoming tab's warm tiles untouched.
    pub(in crate::images) fn trim_on_tab_switch(
        &self,
        media: &cache::Media,
        pin: Pin<'_>,
        md_pin: Option<(Option<&str>, &str)>,
    ) {
        if self.is_parked() { self.trim_parked(media); return; }
        let mut garbage = MediaGarbage::default();
        let _ = trim_metric_peers(Metric::Pixels(PeerScope::ParkedOnly), self.id, usize::MAX, &mut garbage);
        self.trim_with_budgets(
            media, (pin, pin), md_pin,
            (cache::TAB_SWITCH_PIXEL_BUDGET, GLOBAL_TAB_SWITCH_PIXEL_BUDGET), (cache::REF_BYTES_BUDGET, GLOBAL_REF_BYTES_BUDGET),
            MdTrim::TabSwitch,
            TrimProtect::None, PeerScope::ParkedOnly, 16, garbage,
        );
    }

    /// Quiet 5-minute maintenance: dehydrates cold decoded pixels down to rest pixel budgets and
    /// evicts off-tab encoded `ref_bytes` down to `REST_REF_BYTES_BUDGET` while pinning every
    /// visible tab's `active_ref_hashes`, open lightbox, composer queue, and offline fixtures.
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn trim_maintenance<S: BuildHasher>(
        &self, media: &cache::Media, viewing: ViewingPin<'_>, pinned: &[Attachment], active_ref_hashes: &HashSet<String, S>,
    ) {
        self.trim_maintenance_in(media, (viewing.with_attachments(pinned), viewing.with_attachments_and_refs(pinned, active_ref_hashes)), viewing.md());
    }

    #[inline(never)]
    pub(in crate::images) fn trim_maintenance_in(&self, media: &cache::Media, pins: (Pin<'_>, Pin<'_>), md_pin: Option<(Option<&str>, &str)>) {
        let (px_budget, md_budget, ref_budget) = if self.is_parked() {
            (PARKED_PIXEL_BUDGET, MD_PARKED_PIXEL_BUDGET, PARKED_REF_BYTES_BUDGET)
        } else {
            (cache::REST_PIXEL_BUDGET, MD_REST_PIXEL_BUDGET, cache::REST_REF_BYTES_BUDGET)
        };
        self.trim_with_budgets(
            media, pins, md_pin,
            (px_budget, GLOBAL_REST_PIXEL_BUDGET), (ref_budget, GLOBAL_REST_REF_BYTES_BUDGET),
            MdTrim::Pixels(md_budget, GLOBAL_MD_REST_PIXEL_BUDGET),
            TrimProtect::MountedRefsOnly, PeerScope::ParkedOnly, 16, MediaGarbage::default(),
        );
    }

    pub(in crate::images) fn rest_pixels(&self, media: &cache::Media) {
        let mut garbage = MediaGarbage::default();
        let mut cancelled = false;
        for (_, e) in self.images.borrow_mut().drain() {
            cancelled |= !e.prepared.image.is_ready();
            garbage.inlines.push(e);
        }
        self.shas.borrow_mut().clear();
        let mut refs = self.refs.borrow_mut();
        let mut state = media.state.lock().unwrap_or_else(|e| e.into_inner());
        for (hash, slot) in refs.iter_mut() {
            if let Some((_, image)) = slot.demote() {
                cancelled |= !image.is_ready();
                garbage.images.push(image);
                state.insert(hash.clone(), Fetched::Ready(slot.bytes().clone()));
            }
        }
        drop((state, refs));
        if cancelled { self.bump_media_version(); }
        let ref_budget = if self.is_parked() { PARKED_REF_BYTES_BUDGET } else { cache::REST_REF_BYTES_BUDGET };
        self.evict_local_and_global_ref_bytes(ref_budget, GLOBAL_REST_REF_BYTES_BUDGET, Pin::None, false, false, &mut garbage);
        media.prune_orphaned_ready(&self.refs.borrow(), Pin::None, &mut garbage);
        self.markdown.rest();
        self.shrink_tables(0);
        drop_media_garbage(garbage);
    }

    #[cfg(target_arch = "wasm32")]
    pub(in crate::images) fn is_hidden(&self) -> bool {
        self.visibility.get() == VisibilityMode::Hidden
    }

    #[cfg(target_arch = "wasm32")]
    pub(in crate::images) fn resume_visible(&self, media: &cache::Media) -> bool {
        let mut vis = self.visibility.get();
        let slot_resumed = step_visibility(&mut vis, VisibilityEvent::Show) == VisibilityEffect::Resumed;
        self.visibility.set(vis);
        if slot_resumed {
            media.set_visibility(VisibilityMode::Visible);
            media.bump_version();
        }
        let md_resumed = self.markdown.resume_visible();
        slot_resumed || md_resumed
    }

    /// Aggressive `wasm32` tab-hide reclaim: demotes all decoded CPU thumbnail pixels to `0 B`
    /// (`images` drained, every `RefSlot::Decoded -> RefSlot::Held`, markdown pixels to `0 B`),
    /// drops non-active refetchable `ref_bytes`, caps active-session compressed `ref_bytes` at
    /// [`HIDDEN_REF_BYTES_BUDGET`] (`1 MiB`), and drops evicted buffers synchronously before
    /// iOS Safari suspends the page.
    #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn rest_hidden<S: BuildHasher>(
        &self,
        media: &cache::Media,
        viewing: ViewingPin<'_>,
        pinned: &[Attachment],
        active_ref_hashes: &HashSet<String, S>,
        keep_active_bytes: bool,
    ) {
        let active_pin = self.can_refetch.get().then(|| viewing.with_attachments_and_refs(pinned, active_ref_hashes));
        self.rest_hidden_in(media, viewing.with_attachments(pinned), active_pin, viewing.md(), keep_active_bytes);
    }

    #[cfg(target_arch = "wasm32")]
    #[inline(never)]
    pub(in crate::images) fn rest_hidden_in(
        &self,
        media: &cache::Media,
        hard_pin: Pin<'_>,
        active_pin: Option<Pin<'_>>,
        md_pin: Option<(Option<&str>, &str)>,
        keep_active_bytes: bool,
    ) {
        let mut vis = self.visibility.get();
        let _ = step_visibility(&mut vis, VisibilityEvent::Hide);
        self.visibility.set(vis);
        media.set_visibility(VisibilityMode::Hidden);
        let mut garbage = MediaGarbage::default();
        let mut changed = false;
        {
            let mut images = self.images.borrow_mut();
            if !images.is_empty() {
                garbage.inlines.extend(images.drain().map(|(_, e)| e));
                changed = true;
            }
        }
        self.shas.borrow_mut().clear();

        let mut dropped_non_active = Vec::new();
        let mut demoted = Vec::new();
        {
            let mut refs = self.refs.borrow_mut();
            if let Some(active_pin) = active_pin {
                for (hash, slot) in refs.extract_if(|hash, _| !active_pin.matches_ref(hash.as_str())) {
                    garbage.refs.push(slot);
                    dropped_non_active.push(hash);
                }
            }
            for (hash, slot) in refs.iter_mut() {
                if let Some((_, image)) = slot.demote() {
                    garbage.images.push(image);
                    demoted.push((hash.clone(), slot.bytes().clone()));
                }
            }
        }
        changed |= !dropped_non_active.is_empty() || !demoted.is_empty();
        self.sync_dropped(dropped_non_active, true, &mut garbage);
        self.sync_demoted(demoted);

        let active_surface = keep_active_bytes && !self.is_parked();
        let ref_budget = if active_surface { HIDDEN_REF_BYTES_BUDGET } else { 0 };
        let before_refs = self.ref_bytes();
        self.evict_local_and_global_ref_bytes(
            ref_budget,
            HIDDEN_REF_BYTES_BUDGET,
            hard_pin,
            false,
            false,
            &mut garbage,
        );
        changed |= self.ref_bytes() < before_refs;
        let fetched_before = garbage.fetched.len();
        media.prune_orphaned_ready(&self.refs.borrow(), hard_pin, &mut garbage);
        changed |= garbage.fetched.len() > fetched_before;
        if changed {
            media.bump_version();
        }
        let md_budget = if active_surface { HIDDEN_MD_BYTES_BUDGET } else { 0 };
        self.markdown.rest_hidden(md_budget, md_pin);
        self.shrink_tables(0);
        drop(garbage);
    }

    pub(in crate::images) fn trim_parked(&self, media: &cache::Media) {
        self.trim_with_budgets(
            media, (Pin::None, Pin::None), None,
            (PARKED_PIXEL_BUDGET, GLOBAL_PIXEL_BUDGET), (PARKED_REF_BYTES_BUDGET, GLOBAL_REF_BYTES_BUDGET),
            MdTrim::Active(MD_PARKED_PIXEL_BUDGET, MD_PARKED_BYTES_BUDGET, GLOBAL_MD_PIXEL_BUDGET),
            TrimProtect::None, PeerScope::ParkedOnly, 0, MediaGarbage::default(),
        );
    }

    pub(in crate::images) fn shrink_tables(&self, floor: usize) {
        shrink_store_tables(&mut self.images.borrow_mut(), &mut self.refs.borrow_mut(), &mut self.ref_sizes.borrow_mut(), &mut self.shas.borrow_mut(), floor);
    }
    fn active_ref_ceiling(&self) -> usize { if self.is_parked() { PARKED_REF_BYTES_BUDGET } else { cache::REST_REF_BYTES_BUDGET } }

    pub(super) fn evict_peer_pixels(&self, target: usize, garbage: &mut MediaGarbage) -> usize {
        let (Ok(mut images), Ok(mut refs)) = (self.images.try_borrow_mut(), self.refs.try_borrow_mut()) else { return 0 };
        let before = cache::pixel_bytes(&images, &refs);
        if before <= target { return 0; }
        let (demoted, cancelled) = cache::evict_pixels(&mut images, &mut refs, target, Pin::None, self.clock.protect_frame(), !self.is_parked(), garbage);
        let after = cache::pixel_bytes(&images, &refs);
        self.sync_demoted(demoted);
        if cancelled { self.bump_media_version(); }
        if self.is_parked()
            && after < before
            && let (Ok(mut ref_sizes), Ok(mut shas)) = (self.ref_sizes.try_borrow_mut(), self.shas.try_borrow_mut())
        {
            shrink_store_tables(&mut images, &mut refs, &mut ref_sizes, &mut shas, 0);
        }
        before.saturating_sub(after)
    }

    pub(super) fn evict_peer_ref_bytes(&self, target: usize, garbage: &mut MediaGarbage) -> usize {
        if !self.is_parked() || !self.can_refetch.get() { return 0; }
        let Ok(mut refs) = self.refs.try_borrow_mut() else { return 0 };
        let before = cache::ref_bytes(&refs);
        if before <= target { return 0; }
        let (dropped, cancelled) = cache::evict_ref_bytes(&mut refs, target, Pin::None, None, false, garbage);
        let after = cache::ref_bytes(&refs);
        self.sync_dropped(dropped, true, garbage);
        if cancelled { self.bump_media_version(); }
        if after < before { cache::shrink_map(&mut refs, 0); }
        before.saturating_sub(after)
    }
}

impl MediaStore {
    /// Approximate map-table, key, clip-slot, and UI-state overhead owned by this `MediaStore`,
    /// strictly disjoint from `app.media.ref_bytes`, `app.media.md_bytes`, and `rune.image.caches`.
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub fn overhead_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize { self.overhead_bytes_impl(seen_bytes) }
    pub(in crate::images) fn overhead_bytes_impl(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = self
            .slot
            .markdown
            .table_overhead_bytes()
            .saturating_add(self.media_ui.estimated_bytes())
            .saturating_add(self.videos.slots_bytes())
            .saturating_add(self.audio.slots_bytes());
        if let Ok(images) = self.slot.images.try_borrow() {
            total = total.saturating_add(
                images
                    .capacity()
                    .saturating_mul(size_of::<(usize, usize)>() + size_of::<InlineEntry>() + 1),
            );
        }
        if let Ok(refs) = self.slot.refs.try_borrow() {
            total = total.saturating_add(
                refs.capacity()
                    .saturating_mul(size_of::<String>() + size_of::<RefSlot>() + 1),
            );
            for k in refs.keys() {
                total = total.saturating_add(k.capacity());
            }
        }
        if let Ok(sizes) = self.slot.ref_sizes.try_borrow() {
            total = total.saturating_add(
                sizes
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<[u32; 2]>() + 1),
            );
            for k in sizes.keys() {
                total = total.saturating_add(k.capacity());
            }
        }
        if let Ok(shas) = self.slot.shas.try_borrow() {
            total = total.saturating_add(
                shas.capacity()
                    .saturating_mul(size_of::<rune::ImageId>() + size_of::<String>() + 1),
            );
            for v in shas.values() {
                total = total.saturating_add(v.capacity());
            }
        }
        if let Ok(state) = self.slot.media_state.try_lock() {
            total = total.saturating_add(
                state
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<Fetched>() + 1),
            );
            for (k, f) in state.iter() {
                total = total.saturating_add(k.capacity());
                match f {
                    Fetched::Failed(msg) => total = total.saturating_add(msg.capacity()),
                    Fetched::Ready(bytes)
                        if !bytes.is_empty()
                            && seen_bytes.insert(Arc::as_ptr(bytes).cast::<()>().addr()) =>
                    {
                        total = total.saturating_add(bytes.len());
                    }
                    Fetched::Loading | Fetched::Ready(_) | Fetched::Decoded => {}
                }
            }
        }
        total
    }

    /// Total retained encoded `media:` ref bytes currently held in this store (`0` if contended).
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub fn ref_bytes(&self) -> usize { self.ref_bytes_impl() }
    pub(in crate::images) fn ref_bytes_impl(&self) -> usize { self.slot.ref_bytes() }
    /// Whether refetchable `ref_bytes` exceed the 30 s active-sweep ceiling (`1.5 MiB` native / `1 MiB` wasm32 or parked).
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub fn exceeds_active_ref_ceiling(&self) -> bool { self.exceeds_active_ref_ceiling_impl() }
    pub(in crate::images) fn exceeds_active_ref_ceiling_impl(&self) -> bool { self.slot.can_refetch.get() && self.slot.ref_bytes() > self.slot.active_ref_ceiling() }
    /// Refs-only active-sweep trim: evicts unpinned refetchable off-tab `ref_bytes` down to
    /// `REST_REF_BYTES_BUDGET` (active) / `1 MiB` (parked) without stale frame protection (preserving
    /// mounted active-window tiles, explicit pins, decoded pixels & markdown).
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub fn trim_active_ref_bytes<S: BuildHasher>(&self, pinned: &[Attachment], active_ref_hashes: &HashSet<String, S>) {
        if !self.slot.can_refetch.get() { return; }
        self.trim_active_ref_bytes_in(self.viewing_pin().with_attachments_and_refs(pinned, active_ref_hashes));
    }
    #[inline(never)]
    pub(in crate::images) fn trim_active_ref_bytes_in(&self, ref_pin: Pin<'_>) {
        let mut garbage = MediaGarbage::default();
        self.slot.evict_local_and_global_ref_bytes(self.slot.active_ref_ceiling(), GLOBAL_REST_REF_BYTES_BUDGET, ref_pin, false, true, &mut garbage);
        self.media.prune_orphaned_ready(&self.slot.refs.borrow(), ref_pin, &mut garbage);
        cache::shrink_map(&mut self.slot.refs.borrow_mut(), 16);
        drop_media_garbage(garbage);
    }
    /// Immediate post-close / post-evict trim: prunes orphaned inline entries and evicts unpinned
    /// refetchable `ref_bytes` down to `0` (preserving `viewing`, composer `pinned`, and
    /// `active_ref_hashes`) rather than waiting for the `24 MiB` active cap.
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub fn trim_unpinned_ref_bytes<S: BuildHasher>(&self, pinned: &[Attachment], active_ref_hashes: &HashSet<String, S>, protect_frame: bool) {
        let ref_pin = self.slot.can_refetch.get().then(|| self.viewing_pin().with_attachments_and_refs(pinned, active_ref_hashes));
        self.trim_unpinned_ref_bytes_in(ref_pin, protect_frame);
    }
    #[inline(never)]
    pub(in crate::images) fn trim_unpinned_ref_bytes_in(&self, ref_pin: Option<Pin<'_>>, protect_frame: bool) {
        let mut garbage = MediaGarbage::default();
        cache::prune_orphan_inline(&mut self.slot.images.borrow_mut(), &self.slot.refs.borrow(), &self.media.state, &mut garbage);
        if let Some(ref_pin) = ref_pin {
            let cur_frame = protect_frame.then(|| self.slot.clock.protect_frame()).flatten();
            let _ = self.slot.run_local_ref_bytes(0, ref_pin, cur_frame, protect_frame && !self.slot.is_parked(), &mut garbage);
            self.media.prune_orphaned_ready(&self.slot.refs.borrow(), ref_pin, &mut garbage);
            cache::shrink_map(&mut self.slot.refs.borrow_mut(), 16);
        }
        drop_media_garbage(garbage);
    }
}
