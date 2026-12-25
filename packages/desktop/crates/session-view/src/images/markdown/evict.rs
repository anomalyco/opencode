//! LRU pixel and encoded-byte eviction for [`MdStore`].

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(target_arch = "wasm32")]
use super::Fetcher;
use super::{MdStore, Slot, Source, SourceCow, SourceRef, image_source};
#[cfg(target_arch = "wasm32")]
use super::super::budget::{VisibilityEffect, VisibilityEvent, step_visibility};
use super::super::budget::{
    self, GLOBAL_MD_BYTES_BUDGET, GLOBAL_MD_REST_BYTES_BUDGET, GLOBAL_MD_REST_PIXEL_BUDGET,
    GLOBAL_MD_TAB_SWITCH_PIXEL_BUDGET, MD_MAX_FAILED_ENTRIES, MD_REST_BYTES_BUDGET,
    MD_REST_PIXEL_BUDGET, MD_TAB_SWITCH_PIXEL_BUDGET, PeerScope, TrimOutcome,
};
use super::super::cache::{cap_matching, evict_lru_while, is_recent_frame, shrink_map};

/// Explicit protection scope separating recent-frame pixel protection from mounted-row encoded
/// byte retention (`Arc::strong_count(live) > 1`) so tab switches can demote departing-tab pixels
/// without dropping encoded Copy/Save/drag bytes for still-mounted images.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EvictProtection {
    None,
    MountedBytesOnly,
    FrameAndMounted,
}

impl MdStore {
    /// Drops all decoded CPU pixels, keeping encoded bytes within `MD_REST_BYTES_BUDGET`.
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub fn rest(&self) { self.rest_impl(); }

    pub(super) fn rest_impl(&self) {
        let _ = self.land_no_trim();
        let mut demoted = false;
        for slot in self.slots.borrow_mut().values_mut() {
            demoted |= slot.demote().is_some();
        }
        let bumped = self.trim_with_global_protected(
            0,
            MD_REST_BYTES_BUDGET,
            None,
            GLOBAL_MD_REST_PIXEL_BUDGET,
            GLOBAL_MD_REST_BYTES_BUDGET,
            EvictProtection::None,
            PeerScope::ParkedOnly,
            true,
        );
        if demoted && !bumped {
            self.version.fetch_add(1, Ordering::AcqRel);
        }
        shrink_map(&mut self.slots.borrow_mut(), 0);
    }

    #[cfg(target_arch = "wasm32")]
    fn step_vis(&self, ev: VisibilityEvent) -> VisibilityEffect {
        let mut vis = self.visibility.get();
        let eff = step_visibility(&mut vis, ev);
        self.visibility.set(vis);
        *self.worker_visibility.lock().unwrap_or_else(|e| e.into_inner()) = vis;
        eff
    }

    /// `wasm32` tab-hide reclaim: suspends fetches/decodes, demotes pixels to `0 B`, caps bytes.
    #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn rest_hidden(&self, bytes_budget: usize, pin: Option<(Option<&str>, &str)>) {
        self.rest_hidden_impl(bytes_budget, pin);
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn rest_hidden_impl(&self, bytes_budget: usize, pin: Option<(Option<&str>, &str)>) {
        let _ = self.step_vis(VisibilityEvent::Hide);
        self.landed.store(false, Ordering::Release);
        let pool = match &*self.fetcher.borrow() {
            Fetcher::Running { pool, .. } => Some(pool.clone()),
            _ => None,
        };
        if let Some(pool) = pool {
            pool.lock().unwrap_or_else(|e| e.into_inner()).0.clear();
        }
        let _ = self.land_no_trim();
        let mut demoted = false;
        {
            let mut slots = self.slots.borrow_mut();
            slots.retain(|_, s| !matches!(s, Slot::Fetching));
            for slot in slots.values_mut() {
                demoted |= slot.demote().is_some();
            }
        }
        let pin_src = pin.and_then(|(d, s)| image_source(d, s));
        let bumped = self.trim_with_global_protected(
            0,
            bytes_budget,
            pin_src.as_ref().map(SourceCow::as_key),
            0,
            budget::HIDDEN_MD_BYTES_BUDGET,
            EvictProtection::None,
            PeerScope::ParkedOnly,
            true,
        );
        if demoted && !bumped {
            self.version.fetch_add(1, Ordering::AcqRel);
        }
        shrink_map(&mut self.slots.borrow_mut(), 0);
    }

    #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn resume_visible(&self) -> bool { self.resume_visible_impl() }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn resume_visible_impl(&self) -> bool {
        if self.step_vis(VisibilityEvent::Show) != VisibilityEffect::Resumed {
            return false;
        }
        self.slots.borrow_mut().retain(|_, s| !matches!(s, Slot::Fetching));
        self.version.fetch_add(1, Ordering::AcqRel);
        true
    }

    /// Trims decoded pixels and offscreen encoded bytes down to rest ceilings without stale frame
    /// protection, preserving mounted memoized rows' bytes (`live`) and any open lightbox (`pin`).
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn trim_rest(&self, pin: Option<(Option<&str>, &str)>) { self.trim_rest_impl(pin); }

    pub(super) fn trim_rest_impl(&self, pin: Option<(Option<&str>, &str)>) {
        let pin_src = pin.and_then(|(d, s)| image_source(d, s));
        self.trim_with_global_protected(
            MD_REST_PIXEL_BUDGET,
            MD_REST_BYTES_BUDGET,
            pin_src.as_ref().map(SourceCow::as_key),
            GLOBAL_MD_REST_PIXEL_BUDGET,
            GLOBAL_MD_REST_BYTES_BUDGET,
            EvictProtection::MountedBytesOnly,
            PeerScope::ParkedOnly,
            true,
        );
    }

    /// Tab-switch cleanup: drains parked peer markdown pixels to `0`, demotes departing-tab
    /// decoded pixels down to `MD_TAB_SWITCH_PIXEL_BUDGET`, and trims unmounted offscreen bytes
    /// while preserving any active lightbox (`pin`) and mounted-row `live` retention tokens.
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn trim_tab_switch(&self, pin: Option<(Option<&str>, &str)>) { self.trim_tab_switch_impl(pin); }

    pub(super) fn trim_tab_switch_impl(&self, pin: Option<(Option<&str>, &str)>) {
        let _ = budget::trim_peer_markdown(self.id, usize::MAX, 0, PeerScope::ParkedOnly);
        let pin_src = pin.and_then(|(d, s)| image_source(d, s));
        self.trim_with_global_protected(
            MD_TAB_SWITCH_PIXEL_BUDGET,
            MD_REST_BYTES_BUDGET,
            pin_src.as_ref().map(SourceCow::as_key),
            GLOBAL_MD_TAB_SWITCH_PIXEL_BUDGET,
            GLOBAL_MD_REST_BYTES_BUDGET,
            EvictProtection::MountedBytesOnly,
            PeerScope::ParkedOnly,
            true,
        );
    }

    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn trim(
        &self,
        pixel_budget: usize,
        bytes_budget: usize,
        global_pixel_budget: usize,
        pin: Option<(Option<&str>, &str)>,
        pixel_scope: PeerScope,
    ) {
        self.trim_impl(pixel_budget, bytes_budget, global_pixel_budget, pin, pixel_scope);
    }

    pub(super) fn trim_impl(
        &self,
        pixel_budget: usize,
        bytes_budget: usize,
        global_pixel_budget: usize,
        pin: Option<(Option<&str>, &str)>,
        pixel_scope: PeerScope,
    ) {
        let pin_src = pin.and_then(|(d, s)| image_source(d, s));
        self.trim_with_global(
            pixel_budget,
            bytes_budget,
            pin_src.as_ref().map(SourceCow::as_key),
            global_pixel_budget,
            GLOBAL_MD_BYTES_BUDGET,
            true,
            pixel_scope,
            false,
        );
    }

    /// Five-minute maintenance: on native, apply rest byte ceilings as well as pixel limits
    /// without stale frame protection; mounted rows' bytes (`live`) and the viewer (`pin`) stay pinned.
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn trim_pixels(
        &self,
        pixel_budget: usize,
        global_px: usize,
        pin: Option<(Option<&str>, &str)>,
        pixel_scope: PeerScope,
    ) {
        self.trim_pixels_impl(pixel_budget, global_px, pin, pixel_scope);
    }

    pub(super) fn trim_pixels_impl(
        &self,
        pixel_budget: usize,
        global_px: usize,
        pin: Option<(Option<&str>, &str)>,
        pixel_scope: PeerScope,
    ) {
        let native = !cfg!(target_arch = "wasm32");
        let (local, global) = if native {
            (MD_REST_BYTES_BUDGET, GLOBAL_MD_REST_BYTES_BUDGET)
        } else {
            (usize::MAX, usize::MAX)
        };
        let pin_src = pin.and_then(|(dir, src)| image_source(dir, src));
        self.trim_with_global_protected(
            pixel_budget,
            local,
            pin_src.as_ref().map(SourceCow::as_key),
            global_px,
            global,
            EvictProtection::MountedBytesOnly,
            pixel_scope,
            native,
        );
    }

    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn export_bytes(&self) -> (usize, usize) { self.export_bytes_impl() }

    pub(super) fn export_bytes_impl(&self) -> (usize, usize) {
        self.slots.try_borrow().map_or((0, 0), |slots| slot_totals(&slots, true))
    }

    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn drain_and_measure(&self) -> (usize, usize) { self.drain_and_measure_impl() }

    pub(super) fn drain_and_measure_impl(&self) -> (usize, usize) {
        let _ = self.land_no_trim();
        self.slots.try_borrow().map_or((0, 0), |slots| slot_totals(&slots, false))
    }

    /// Evicts up to `px_excess` pixels and (only when `Parked`) `byte_excess` encoded bytes.
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[inline]
    pub(in crate::images) fn evict_as_peer(&self, px_excess: usize, byte_excess: usize) -> (usize, usize) {
        self.evict_as_peer_impl(px_excess, byte_excess)
    }

    pub(super) fn evict_as_peer_impl(&self, px_excess: usize, byte_excess: usize) -> (usize, usize) {
        let Ok(mut slots) = self.slots.try_borrow_mut() else { return (0, 0) };
        let parked = self.clock.is_parked();
        let (before_px, before_bytes) = slot_totals(&slots, false);
        // Never drop encoded bytes from an Active peer (memoized TurnText rows skip `get()`).
        let bytes_target = if parked { before_bytes.saturating_sub(byte_excess) } else { usize::MAX };
        let cur_frame = self.clock.protect_frame();
        let active = cur_frame.is_some();
        let (after_px, after_bytes, trim) = trim_slots(
            &mut slots,
            before_px.saturating_sub(px_excess),
            bytes_target,
            None,
            cur_frame,
            active,
            active,
            if parked { 0 } else { 16 },
        );
        if trim.should_bump(parked) {
            self.version.fetch_add(1, Ordering::AcqRel);
        }
        (before_px.saturating_sub(after_px), before_bytes.saturating_sub(after_bytes))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn trim_with_global(
        &self,
        pixel_budget: usize,
        bytes_budget: usize,
        pin: Option<SourceRef<'_>>,
        global_px: usize,
        global_bytes: usize,
        protect_frame: bool,
        pixel_scope: PeerScope,
        is_rest: bool,
    ) -> bool {
        let protection = if !protect_frame {
            EvictProtection::None
        } else if !is_rest && pixel_budget > 0 {
            EvictProtection::FrameAndMounted
        } else {
            EvictProtection::MountedBytesOnly
        };
        self.trim_with_global_protected(
            pixel_budget,
            bytes_budget,
            pin,
            global_px,
            global_bytes,
            protection,
            pixel_scope,
            is_rest,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn trim_with_global_protected(
        &self,
        pixel_budget: usize,
        bytes_budget: usize,
        pin: Option<SourceRef<'_>>,
        global_px: usize,
        global_bytes: usize,
        protection: EvictProtection,
        pixel_scope: PeerScope,
        is_rest: bool,
    ) -> bool {
        let _ = self.land_no_trim();
        let parked = self.clock.is_parked();
        let (cur_frame, protect_live, protect_live_pixels) = match protection {
            EvictProtection::None => (None, false, false),
            EvictProtection::MountedBytesOnly => (None, !parked, false),
            EvictProtection::FrameAndMounted => {
                let frame = self.clock.protect_frame();
                (frame, frame.is_some(), frame.is_some())
            }
        };
        let floor = if parked { 0 } else { 16 };
        let (self_px, self_bytes, mut trim) = trim_slots(
            &mut self.slots.borrow_mut(),
            pixel_budget,
            bytes_budget,
            pin,
            cur_frame,
            protect_live,
            protect_live_pixels,
            floor,
        );
        let (px_ex, byte_ex) = budget::markdown_excess(self.id, self_px, self_bytes, global_px, global_bytes, pixel_scope);
        if px_ex > 0 || byte_ex > 0 {
            if parked {
                // Parked caller yields its own warm entries first, then only other Parked peers.
                let (ap, ab, t2) = trim_slots(
                    &mut self.slots.borrow_mut(),
                    self_px.saturating_sub(px_ex),
                    self_bytes.saturating_sub(byte_ex),
                    pin,
                    cur_frame,
                    protect_live,
                    false,
                    0,
                );
                trim = trim.merge(t2);
                let (rp, rb) = (px_ex.saturating_sub(self_px.saturating_sub(ap)), byte_ex.saturating_sub(self_bytes.saturating_sub(ab)));
                if rp > 0 || rb > 0 {
                    let _ = budget::trim_peer_markdown(self.id, rp, rb, PeerScope::ParkedOnly);
                }
            } else {
                let (rp, rb) = budget::trim_peer_markdown(self.id, px_ex, byte_ex, pixel_scope);
                if rp > 0 || rb > 0 {
                    let (_, _, t2) = trim_slots(
                        &mut self.slots.borrow_mut(),
                        self_px.saturating_sub(rp),
                        self_bytes.saturating_sub(rb),
                        pin,
                        cur_frame,
                        protect_live,
                        protect_live_pixels,
                        floor,
                    );
                    trim = trim.merge(t2);
                }
            }
        }
        let bump = trim.should_bump(parked || is_rest);
        if bump {
            self.version.fetch_add(1, Ordering::AcqRel);
        }
        bump
    }
}

fn slot_totals(slots: &HashMap<Source, Slot>, export: bool) -> (usize, usize) {
    let (mut pixels, mut bytes_total) = (0usize, 0usize);
    for s in slots.values() {
        match s {
            Slot::Decoding { image, bytes, thumb, .. } => {
                pixels = pixels.saturating_add(thumb.weight(image, bytes.len()));
                // Only export excludes Rune's stream lease. LRU budgets still charge every source.
                if !export || !thumb.owns_stream(image) {
                    bytes_total = bytes_total.saturating_add(bytes.len());
                }
            }
            Slot::Held { bytes, .. } => bytes_total = bytes_total.saturating_add(bytes.len()),
            Slot::Fetching | Slot::Failed(_) => {}
        }
    }
    (pixels, bytes_total)
}

#[allow(clippy::too_many_arguments)]
fn trim_slots(
    slots: &mut HashMap<Source, Slot>,
    pixel_budget: usize,
    bytes_budget: usize,
    pin: Option<SourceRef<'_>>,
    cur_frame: Option<u64>,
    protect_live: bool,
    protect_live_pixels: bool,
    shrink_floor: usize,
) -> (usize, usize, TrimOutcome) {
    let (mut pixels, mut bytes_total) = slot_totals(slots, false);
    let mut out = TrimOutcome::default();
    let mut reload = slots.values().map(Slot::reload_charge).fold(0usize, usize::saturating_add);
    let reload_limit = if pixel_budget == 0 { 0 } else { budget::RELOAD_BYTES };
    while pixels > pixel_budget || reload > reload_limit {
        let victim = slots
            .iter()
            .filter_map(|(k, s)| match s {
                Slot::Decoding { last_used, last_frame, image, live, .. }
                    if pin != Some(k.as_key())
                        && !is_recent_frame(*last_frame, cur_frame)
                        && !(protect_live_pixels && Arc::strong_count(live) > 1)
                        && (reload > reload_limit && s.reload_charge() > 0
                            || pixels > pixel_budget
                                && (s.reload_charge() == 0 || !image.is_ready() || image.decoded_bytes() > 0)) =>
                {
                    Some((k, *last_used))
                }
                _ => None,
            })
            .min_by(|(ka, ua), (kb, ub)| ua.cmp(ub).then_with(|| ka.as_key().cmp(&kb.as_key())))
            .map(|(k, _)| k.clone());
        let Some(slot) = victim.and_then(|k| slots.get_mut(&k)) else { break };
        reload = reload.saturating_sub(slot.reload_charge());
        let Some((cancelled, freed)) = slot.demote() else { break };
        out.cancelled_decode |= cancelled;
        pixels = pixels.saturating_sub(freed);
    }
    evict_lru_while(
        slots,
        &mut bytes_total,
        bytes_budget,
        |k, s| match s {
            Slot::Held { last_used, live, .. }
                if pin != Some(k.as_key()) && !(protect_live && Arc::strong_count(live) > 1) =>
            {
                Some((false, *last_used))
            }
            Slot::Decoding { last_used, last_frame, live, .. }
                if pin != Some(k.as_key())
                    && !is_recent_frame(*last_frame, cur_frame)
                    && !(protect_live && Arc::strong_count(live) > 1) =>
            {
                Some((true, *last_used))
            }
            _ => None,
        },
        |map, k| match map.remove(&k) {
            Some(Slot::Decoding { image, bytes, thumb, .. }) => {
                out.cancelled_decode |= !image.is_ready();
                pixels = pixels.saturating_sub(thumb.weight(&image, bytes.len()));
                out.dropped = true;
                bytes.len()
            }
            Some(Slot::Held { bytes, .. }) => {
                out.dropped = true;
                bytes.len()
            }
            _ => 0,
        },
    );
    out.cleared_failed |= cap_matching(slots, MD_MAX_FAILED_ENTRIES, |s| matches!(s, Slot::Failed(_)));
    shrink_map(slots, shrink_floor);
    (pixels, bytes_total, out)
}