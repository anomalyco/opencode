//! Frame-pacing, resize repaint recovery, trailing screen-info sync, and Linux dmabuf recovery
//! helpers for `EngineManager`.

use std::time::{Duration, Instant};

use cef::{ImplBrowserHost, PaintElementType};

use super::EngineManager;
use crate::frame_crop::ScreenInfoEvent;

impl EngineManager {
    /// Builds the per-tab frame ring, CEF `shared_texture_enabled` flag, and CPU popup state for
    /// a newly created browser tab.
    pub(super) fn new_tab_frame_state(
        &self,
        tab_id: u64,
    ) -> (
        crate::handlers::FrameRing,
        bool,
        crate::popup_paint::CpuPopupState,
        std::sync::Arc<std::sync::Mutex<crate::cpu_transport::TabCpuShm>>,
    ) {
        use std::sync::{Arc, Mutex};
        #[cfg(windows)]
        let frames: crate::handlers::FrameRing = self
            .gpu
            .clone()
            .map(|gpu| Arc::new(Mutex::new(crate::d3d_frames::TabFrames::new(gpu, tab_id))));
        #[cfg(target_os = "linux")]
        let frames: crate::handlers::FrameRing = self.transport.frames().map(|f| Arc::new(Mutex::new(f)));
        #[cfg(target_os = "macos")]
        let shared_texture = !self.software_mode.is_software();
        #[cfg(target_os = "macos")]
        let frames: crate::handlers::FrameRing =
            Arc::new(Mutex::new(crate::mac_popup::TabFrames::new(shared_texture)));
        #[cfg(windows)]
        let shared_texture = frames.is_some() && !self.software_mode.is_software();
        #[cfg(target_os = "linux")]
        let shared_texture = self.transport.uses_shared_texture() && !self.software_mode.is_software();
        let cpu_shm = Arc::new(Mutex::new(crate::cpu_transport::TabCpuShm::new(
            tab_id,
            self.cpu_shm_enabled,
        )));
        #[cfg(target_os = "linux")]
        let cpu_popup = if shared_texture {
            crate::popup_paint::CpuPopupState::default().with_cpu_shm(cpu_shm.clone())
        } else {
            crate::popup_paint::CpuPopupState::with_dmabuf(&frames, self.events.clone())
                .with_cpu_shm(cpu_shm.clone())
        };
        #[cfg(not(target_os = "linux"))]
        let cpu_popup = crate::popup_paint::CpuPopupState::default().with_cpu_shm(cpu_shm.clone());
        (frames, shared_texture, cpu_popup, cpu_shm)
    }

    pub fn handle_cpu_shm_grant(&mut self, mut grant: crate::cpu_transport::ShmGrantPayload) {
        let tab_id = grant.tab_id;
        let generation = grant.generation;
        if let Some(t) = self.tabs.get(&tab_id) {
            if t.cpu_shm.lock().unwrap().on_grant(grant, &self.out_tx) && t.render_mode.is_awake() {
                t.host.invalidate(PaintElementType::VIEW);
            }
        } else {
            if self.cpu_shm_enabled {
                grant.close_validated_handles();
            }
            drop(grant);
            if generation != 0 {
                let _ = self.out_tx.send(crate::wire::EngineMsg::CpuShmRelease { tab_id, generation });
            }
        }
    }

    pub(super) fn handle_cpu_shm_deny(&mut self, tab_id: u64, request_id: u64) {
        if let Some(t) = self.tabs.get(&tab_id)
            && t.cpu_shm.lock().unwrap().on_deny(request_id)
            && t.render_mode.is_awake()
        {
            t.host.invalidate(PaintElementType::VIEW);
        }
    }

    pub(super) fn handle_cpu_shm_ack(
        &mut self,
        tab_id: u64,
        generation: u64,
        slot: u32,
        seq: u64,
        accepted: bool,
        need_keyframe: bool,
    ) {
        if let Some(t) = self.tabs.get(&tab_id)
            && t.cpu_shm.lock().unwrap().on_ack(generation, slot, seq, accepted, need_keyframe)
            && t.render_mode.is_awake()
        {
            t.host.invalidate(PaintElementType::VIEW);
        }
    }

    pub(super) fn handle_cpu_shm_reset(&mut self, tab_id: u64, generation: u64) {
        if let Some(t) = self.tabs.get(&tab_id)
            && t.cpu_shm.lock().unwrap().on_reset(generation)
            && t.render_mode.is_awake()
        {
            t.host.invalidate(PaintElementType::VIEW);
        }
    }

    /// Applies a viewport resize to `tab_id`, avoiding duplicate `notify_screen_info_changed()`
    /// roundtrips on constant-DPI drags while scheduling a trailing screen-info sync once settled.
    pub(super) fn handle_resize_tab(&mut self, tab_id: u64, width_pt: f32, height_pt: f32, scale: f32) {
        let Some(t) = self.tabs.get_mut(&tab_id) else {
            return;
        };
        let (next_w, next_h, next_scale) = (width_pt.max(1.0), height_pt.max(1.0), scale.max(1.0));
        let (changed, scale_changed) = {
            let mut v = t.view_state.lock().unwrap();
            let sc = (v.scale - next_scale).abs() > 0.01;
            let d = (v.width_pt - next_w).abs() > 0.5 || (v.height_pt - next_h).abs() > 0.5 || sc;
            if d {
                v.width_pt = next_w;
                v.height_pt = next_h;
                v.scale = next_scale;
            }
            (d, sc)
        };
        if !changed {
            return;
        }
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(ring) = &t.frames {
            ring.lock().unwrap().on_resize();
        }
        #[cfg(target_os = "macos")]
        let repaint_popup = t.frames.lock().unwrap_or_else(|e| e.into_inner()).on_resize(scale_changed);
        if !t.render_mode.is_awake() {
            super::lifecycle::note_hidden_resize(&mut t.render_mode, scale_changed);
        } else {
            #[cfg(not(target_os = "macos"))]
            t.host.notify_move_or_resize_started();
            if scale_changed {
                t.screen_info_sync.step(ScreenInfoEvent::Cleared);
                t.host.notify_screen_info_changed();
            } else {
                t.screen_info_sync.step(ScreenInfoEvent::Resized { now: Instant::now() });
            }
            t.host.was_resized();
            #[cfg(target_os = "macos")]
            if repaint_popup {
                t.host.invalidate(PaintElementType::VIEW);
                t.host.invalidate(PaintElementType::POPUP);
            }
        }
        self.on_tab_resize_extensions(tab_id, width_pt, height_pt);
    }

    /// Updates the display-matched off-screen frame rate for one pane (`tab_id`), or for legacy
    /// hosts omitting `tab_id`, every awake non-boosted tab without an explicit per-pane rate.
    pub(super) fn set_frame_rate(&self, tab_id: Option<u64>, fps: u32) {
        if let Some(tab_id) = tab_id {
            let Some(clamped) = crate::input_fps::set_pane_fps(tab_id, fps) else { return };
            if let Some(t) = self.tabs.get(&tab_id)
                && t.render_mode.is_awake()
                && !crate::input_fps::is_boosted(tab_id)
            {
                t.host.set_windowless_frame_rate(clamped);
            }
        } else {
            let Some(clamped) = crate::input_fps::set_default_fps(fps) else { return };
            for (&tab_id, t) in &self.tabs {
                if !crate::input_fps::has_pane_fps(tab_id)
                    && t.render_mode.is_awake()
                    && !crate::input_fps::is_boosted(tab_id)
                {
                    t.host.set_windowless_frame_rate(clamped);
                }
            }
        }
    }

    /// Earliest instant at which the main loop must wake to service a slot-free retry, a
    /// skipped-frame fallback repaint, or a trailing `notify_screen_info_changed()` settle tick.
    pub fn next_frame_wake(&self, now: Instant, slot_retry: Duration) -> Option<Instant> {
        let software = self.software_mode.is_software();
        self.tabs
            .values()
            .filter_map(|t| {
                #[cfg(any(windows, target_os = "linux"))]
                let frame_wake = t.frames.as_ref().and_then(|ring| ring.lock().unwrap().wake_at(now, slot_retry));
                #[cfg(target_os = "macos")]
                let frame_wake = t.frames.lock().unwrap().wake_at(now, slot_retry);
                let screen_wake = t.screen_info_sync.wake_at();
                let watchdog_wake = (!software).then(|| t.accel_watchdog.wake_at()).flatten();
                let shm_wake = t.cpu_shm.lock().unwrap().wake_at();
                [frame_wake, screen_wake, watchdog_wake, shm_wake].into_iter().flatten().min()
            })
            .min()
    }

    /// Prunes retired shared textures, runs fallback repaints for tabs waiting on a free texture
    /// slot or an unscaled post-resize frame, and flushes settled `notify_screen_info_changed()`.
    pub fn poll_frames(&mut self) {
        let now = Instant::now();
        crate::input_fps::relax(now);
        for t in self.tabs.values_mut() {
            if t.screen_info_sync.step(ScreenInfoEvent::Poll { now }) {
                t.host.notify_screen_info_changed();
            }
            if t.cpu_shm.lock().unwrap().poll_timeout(now) && t.render_mode.is_awake() {
                t.host.invalidate(PaintElementType::VIEW);
            }
            #[cfg(any(windows, target_os = "linux"))]
            if let Some(ring) = &t.frames
                && ring.lock().unwrap().poll_repaint(now)
            {
                t.host.invalidate(PaintElementType::default());
            }
            #[cfg(target_os = "macos")]
            if t.frames.lock().unwrap_or_else(|e| e.into_inner()).poll_repaint(now) {
                t.host.invalidate(PaintElementType::default());
            }
        }
        self.poll_software_watchdog(now);
    }

    /// Linux: runs tab `tab_id`'s frame effects.
    #[cfg(target_os = "linux")]
    pub(super) fn run_frames(&self, tab_id: u64, effects: Vec<crate::dmabuf_frames::Effect>) {
        let host = self.tabs.get(&tab_id).map(|t| &t.host);
        let events = self.events.clone();
        crate::dmabuf_frames::run(effects, tab_id, &self.out_tx, host, &move |f| {
            let _ = events.send(crate::Event::FramesFailed(f));
        });
    }

    /// Linux: frames can't come the way they do; the engine's transport moves on.
    #[cfg(target_os = "linux")]
    pub fn frames_failed(&mut self, failure: crate::dmabuf_frames::Failure) {
        use crate::dmabuf_frames::{Event, TransportEffect};
        match self.transport.step(failure) {
            Some(TransportEffect::ReadBackTabs) => {
                if matches!(self.transport, crate::dmabuf_frames::Transport::Bgra)
                    && self.software_mode.mark_software()
                {
                    self.clamp_awake_tabs_fps();
                } else if matches!(self.transport, crate::dmabuf_frames::Transport::Readback(_)) {
                    for t in self.tabs.values_mut() {
                        t.accel_watchdog = crate::dmabuf_frames::AccelWatchdog::Idle;
                    }
                }
                for (&tab_id, t) in &self.tabs {
                    let Some(ring) = &t.frames else { continue };
                    let effects = ring.lock().unwrap().step(Event::ReadBack);
                    self.run_frames(tab_id, effects);
                }
            }
            Some(TransportEffect::ReopenTabs) => {
                if matches!(self.transport, crate::dmabuf_frames::Transport::Bgra) {
                    let _ = self.software_mode.mark_software();
                }
                self.reopen_tabs_for_transport_change();
                if self.software_mode.is_software() {
                    self.clamp_awake_tabs_fps();
                }
            }
            None => {}
        }
    }
}
