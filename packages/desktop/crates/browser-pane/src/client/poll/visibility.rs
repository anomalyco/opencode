//! Host-authoritative browser tab visibility, pre-resize, and hidden-surface LRU eviction.

#[cfg(feature = "engine")]
use std::sync::PoisonError;

use crate::protocol::HostMsg;

use super::super::BrowserHost;

/// Bounded host-authoritative hidden-tab snapshot LRU (evictions emit `HostMsg::DropHiddenFrame`).
const MAX_RETAINED_HIDDEN_SURFACES: usize = 2;

impl BrowserHost {
    /// Currently tracked visible browser tab ids (read-only fast path for callers behind `Tracked`).
    pub fn visible_tabs(&self) -> &[u64] {
        &self.visible_tabs
    }

    /// Whether any non-focused background tab currently holds a retained hidden surface snapshot.
    pub fn has_retained_hidden_surfaces(&self) -> bool {
        self.retained_hidden.iter().any(|&id| self.focused_tab != Some(id))
            || self.tabs.iter().any(|t| {
                self.focused_tab != Some(t.id)
                    && matches!(
                        t.residency,
                        crate::residency::TabResidency::Hidden {
                            snapshot: crate::residency::HiddenSnapshot::Retained,
                            ..
                        }
                    )
            })
    }

    /// Drops one non-active background tab's retained last-frame surface snapshot, releasing its
    /// host surface, CPU SHM slots, Linux dmabuf pool, and engine-side retained GPU texture.
    /// Preserves `self.focused_tab` so temporarily occluded active tabs never flash blank on return.
    pub fn drop_hidden_surface(&mut self, tab_id: u64) -> bool {
        if self.visible_tabs.contains(&tab_id)
            || self.unthrottled_tabs.contains(&tab_id)
            || self.focused_tab == Some(tab_id)
        {
            return false;
        }
        let was_queued = self.retained_hidden.contains(&tab_id);
        self.retained_hidden.retain(|&x| x != tab_id);
        let mut was_retained = false;
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            was_retained = matches!(
                t.residency,
                crate::residency::TabResidency::Hidden {
                    snapshot: crate::residency::HiddenSnapshot::Retained,
                    ..
                }
            );
            if was_queued || was_retained {
                t.surface.clear();
                crate::residency::step(
                    &mut t.residency,
                    crate::residency::ResidencyEvent::DropHiddenSnapshot,
                );
            }
        }
        if !was_queued && !was_retained {
            return false;
        }
        self.forget_dmabuf_pool(tab_id);
        if self.is_connected() && self.caps.tab_lifecycle() && self.caps.retain_hidden_frame() {
            self.send(HostMsg::DropHiddenFrame { tab_id });
        }
        true
    }

    /// Releases host-owned CPU shared-memory slots and staging buffer for `tab_id`.
    fn release_cpu_slots(&self, tab_id: u64) {
        #[cfg(feature = "engine")]
        {
            let outer = self.cpu_slots.lock().unwrap_or_else(PoisonError::into_inner);
            let shared = outer.clone();
            drop(outer);
            if let Some(shared) = shared {
                shared.release_tab(tab_id);
            }
        }
        #[cfg(not(feature = "engine"))]
        let _ = tab_id;
    }

    /// Drops Linux dmabuf buffers and CPU SHM slots while a tab hides/evicts.
    pub(crate) fn forget_dmabuf_pool(&self, tab_id: u64) {
        self.release_cpu_slots(tab_id);
        #[cfg(all(feature = "engine", target_os = "linux"))]
        {
            let outer = self.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner);
            let shared = outer.clone();
            drop(outer);
            if let Some(shared) = shared {
                shared.request(tab_id, crate::dmabuf::PoolOp::Forget);
            }
        }
    }

    /// Drops Linux dmabuf buffers, tombstone, and CPU SHM slots when a tab closes permanently.
    pub(crate) fn close_dmabuf_pool(&self, tab_id: u64) {
        self.release_cpu_slots(tab_id);
        #[cfg(all(feature = "engine", target_os = "linux"))]
        {
            let outer = self.dmabuf_pools.lock().unwrap_or_else(PoisonError::into_inner);
            let shared = outer.clone();
            drop(outer);
            if let Some(shared) = shared {
                shared.request(tab_id, crate::dmabuf::PoolOp::Close);
            }
        }
    }

    /// Replays `SetTabUnthrottled` and `SetVisibleTabs` after a `CloseTab`+`OpenTab` context switch
    /// (`reopen_tab_as_web` / `reopen_tab_as_preview`) so visibility and RPC holds survive reopen.
    pub(crate) fn replay_tab_lifecycle(&self, tab_id: u64) {
        if !self.is_connected() || !self.caps.tab_lifecycle() {
            return;
        }
        if self.unthrottled_tabs.contains(&tab_id) {
            self.send(HostMsg::SetTabUnthrottled { tab_id, active: true });
        }
        if self.visible_tabs.contains(&tab_id) {
            self.send(HostMsg::SetVisibleTabs { tab_ids: self.visible_tabs.clone() });
        }
    }

    /// Host-authoritative hidden-tab snapshot retention & LRU eviction. Only live, confirmed
    /// engine tabs enter the bounded LRU; eviction clears the desktop surface, forgets the Linux
    /// dmabuf pool, transitions residency to `HiddenSnapshot::Dropped`, and records the evicted
    /// tab id in `drops` so the caller emits `HostMsg::DropHiddenFrame` strictly after
    /// `SetVisibleTabs` / `SetTabUnthrottled` puts the tab into `TabRenderMode::Hidden`.
    fn release_or_retain_hidden(&mut self, tab_id: u64, drops: &mut Vec<u64>) {
        let can_retain = self.is_connected()
            && self.caps.retain_hidden_frame()
            && self
                .tabs
                .iter()
                .any(|t| t.id == tab_id && t.has_engine_tab && t.engine_confirmed);
        if can_retain {
            self.retained_hidden.retain(|&x| x != tab_id);
            self.retained_hidden.push_back(tab_id);
            while self.retained_hidden.len() > MAX_RETAINED_HIDDEN_SURFACES {
                let Some(evicted) = self.retained_hidden.pop_front() else { break };
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == evicted) {
                    t.surface.clear();
                    crate::residency::step(&mut t.residency, crate::residency::ResidencyEvent::DropHiddenSnapshot);
                }
                self.forget_dmabuf_pool(evicted);
                drops.push(evicted);
            }
        } else {
            self.retained_hidden.retain(|&x| x != tab_id);
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                t.surface.clear();
                crate::residency::step(&mut t.residency, crate::residency::ResidencyEvent::DropHiddenSnapshot);
            }
            self.forget_dmabuf_pool(tab_id);
            drops.push(tab_id);
        }
    }

    /// Sends `HostMsg::Resize` ahead of `HostMsg::SetVisibleTabs` for a tab about to become
    /// visible at `(width_pt, height_pt, scale)` so CEF wakes already sized to the target pane
    /// instead of painting a stale-width frame first. Skips device-emulated tabs.
    pub fn pre_resize_tab(&mut self, tab_id: u64, width_pt: f32, height_pt: f32, scale: f32) {
        if !self.is_connected() || width_pt < 1.0 || height_pt < 1.0 || scale <= 0.0 {
            return;
        }
        let scale = scale.max(1.0);
        let mut should_send = false;
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            if t.device.is_some() || !t.has_engine_tab {
                return;
            }
            let changed = t.sent_resize.is_none_or(|(pw, ph, ps)| {
                (pw - width_pt).abs() > 0.5
                    || (ph - height_pt).abs() > 0.5
                    || (ps - scale).abs() > 0.01
            });
            if changed {
                t.viewport_pt = (width_pt, height_pt);
                t.scale = scale;
                t.sent_resize = Some((width_pt, height_pt, scale));
                should_send = true;
            }
        }
        if should_send {
            self.send(HostMsg::Resize { tab_id, width_pt, height_pt, scale });
        }
    }

    /// Updates the exact set of visible browser pane tabs (deduplicated; no-op if unchanged).
    /// When `Ready.retain_hidden_frame` is advertised, recently-hidden tabs retain their last
    /// painted frame up to `MAX_RETAINED_HIDDEN_SURFACES` so switching tabs or closing a tab
    /// never flashes blank on Frame 0.
    pub fn set_visible_tabs(&mut self, ids: &[u64]) {
        let mut next = Vec::with_capacity(ids.len());
        for &id in ids {
            if !next.contains(&id) {
                next.push(id);
            }
        }
        if self.visible_tabs == next {
            return;
        }
        for &id in &next {
            self.retained_hidden.retain(|&x| x != id);
        }
        let can_release = self.caps.tab_lifecycle();
        let hiding: Vec<u64> = self
            .visible_tabs
            .iter()
            .copied()
            .filter(|old_id| !next.contains(old_id) && can_release && !self.unthrottled_tabs.contains(old_id))
            .collect();
        let mut drops = Vec::new();
        for old_id in hiding {
            self.release_or_retain_hidden(old_id, &mut drops);
        }
        self.visible_tabs = next;
        self.sync_all_residency(rune::time::Instant::now());
        if self.audio_prefs.mute_hidden {
            self.sync_all_mutes();
        }
        if !self.is_connected() {
            return;
        }
        if self.caps.tab_lifecycle() {
            self.send(HostMsg::SetVisibleTabs { tab_ids: self.visible_tabs.clone() });
            if self.caps.retain_hidden_frame() {
                for tab_id in drops {
                    self.send(HostMsg::DropHiddenFrame { tab_id });
                }
            }
        } else if let Some(&first) = self.visible_tabs.first()
            && self.focused_tab != Some(first)
        {
            self.focus_tab(first);
        }
    }

    /// Sets or clears the explicit agent RPC unthrottle hold on `tab_id` (deduplicated per tab,
    /// gated on `Ready.tab_lifecycle`).
    pub fn set_tab_unthrottled(&mut self, tab_id: u64, active: bool) {
        let changed = if active {
            self.unthrottled_tabs.insert(tab_id)
        } else {
            self.unthrottled_tabs.remove(&tab_id)
        };
        if !changed {
            return;
        }
        let mut drops = Vec::new();
        if active {
            self.retained_hidden.retain(|&x| x != tab_id);
        } else if self.caps.tab_lifecycle() && !self.visible_tabs.contains(&tab_id) {
            self.release_or_retain_hidden(tab_id, &mut drops);
        }
        self.sync_tab_residency(tab_id, rune::time::Instant::now());
        if self.is_connected() && self.caps.tab_lifecycle() {
            self.send(HostMsg::SetTabUnthrottled { tab_id, active });
            if self.caps.retain_hidden_frame() {
                for dropped_id in drops {
                    self.send(HostMsg::DropHiddenFrame { tab_id: dropped_id });
                }
            }
        }
    }
}
