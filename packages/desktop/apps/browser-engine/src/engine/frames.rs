//! Frame-pacing, resize repaint recovery, trailing screen-info sync, and Linux dmabuf recovery
//! helpers for `EngineManager`.

#[cfg(target_os = "linux")]
use std::sync::atomic::Ordering;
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
    ) -> (crate::handlers::FrameRing, bool, crate::popup_paint::CpuPopupState) {
        use std::sync::{Arc, Mutex};
        #[cfg(not(windows))]
        let _ = tab_id;
        #[cfg(windows)]
        let frames: crate::handlers::FrameRing = self
            .gpu
            .clone()
            .map(|gpu| Arc::new(Mutex::new(crate::d3d_frames::TabFrames::new(gpu, tab_id))));
        #[cfg(target_os = "linux")]
        let frames: crate::handlers::FrameRing = self.transport.frames().map(|f| Arc::new(Mutex::new(f)));
        #[cfg(target_os = "macos")]
        let frames: crate::handlers::FrameRing = Arc::new(Mutex::new(crate::frame_crop::RepaintNeed::Idle));
        #[cfg(windows)]
        let shared_texture = frames.is_some();
        #[cfg(target_os = "linux")]
        let shared_texture = self.transport.uses_shared_texture();
        #[cfg(target_os = "macos")]
        let shared_texture = true;
        #[cfg(target_os = "linux")]
        let cpu_popup = if shared_texture {
            Default::default()
        } else {
            crate::popup_paint::CpuPopupState::with_dmabuf(&frames, self.events.clone())
        };
        #[cfg(not(target_os = "linux"))]
        let cpu_popup = crate::popup_paint::CpuPopupState::default();
        (frames, shared_texture, cpu_popup)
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
        crate::frame_crop::step_repaint(
            &mut t.frames.lock().unwrap(),
            crate::frame_crop::RepaintEvent::Resized,
        );
        if !t.render_mode.is_awake() {
            super::lifecycle::note_hidden_resize(&mut t.render_mode, scale_changed);
        } else {
            t.host.notify_move_or_resize_started();
            if scale_changed {
                t.screen_info_sync.step(ScreenInfoEvent::Cleared);
                t.host.notify_screen_info_changed();
            } else {
                t.screen_info_sync.step(ScreenInfoEvent::Resized { now: Instant::now() });
            }
            t.host.was_resized();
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
        let tab_wake = self
            .tabs
            .values()
            .filter_map(|t| {
                #[cfg(any(windows, target_os = "linux"))]
                let frame_wake = t.frames.as_ref().and_then(|ring| ring.lock().unwrap().wake_at(now, slot_retry));
                #[cfg(target_os = "macos")]
                let frame_wake = t.frames.lock().unwrap().wake_at(now, slot_retry);
                let screen_wake = t.screen_info_sync.wake_at();
                match (frame_wake, screen_wake) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                }
            })
            .min();
        #[cfg(target_os = "linux")]
        let tab_wake = match (tab_wake, self.accel_watchdog.wake_at()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        tab_wake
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
            #[cfg(any(windows, target_os = "linux"))]
            if let Some(ring) = &t.frames
                && ring.lock().unwrap().poll_repaint(now)
            {
                t.host.invalidate(PaintElementType::default());
            }
            #[cfg(target_os = "macos")]
            if crate::frame_crop::step_repaint(
                &mut t.frames.lock().unwrap(),
                crate::frame_crop::RepaintEvent::Poll { now, has_free_slot: true },
            ) == crate::frame_crop::RepaintEffect::Invalidate
            {
                t.host.invalidate(PaintElementType::default());
            }
        }
        #[cfg(target_os = "linux")]
        {
            let has_visible_accel_tab = self.transport.uses_shared_texture()
                && self.tabs.values().any(|t| {
                    t.frames.is_some()
                        && !t.is_popup
                        && t.awake.load(Ordering::Acquire)
                        && t.render_mode == super::lifecycle::TabRenderMode::Visible
                });
            match self.accel_watchdog.poll(now, has_visible_accel_tab, self.transport.seen_accelerated_paint()) {
                crate::dmabuf_frames::WatchdogEffect::None => {}
                crate::dmabuf_frames::WatchdogEffect::NudgeInvalidate => {
                    for t in self.tabs.values() {
                        if t.frames.is_some()
                            && !t.is_popup
                            && t.awake.load(Ordering::Acquire)
                            && t.render_mode == super::lifecycle::TabRenderMode::Visible
                        {
                            t.host.invalidate(PaintElementType::default());
                        }
                    }
                }
                crate::dmabuf_frames::WatchdogEffect::FailToBgra => {
                    self.frames_failed(crate::dmabuf_frames::Failure::Read(
                        "Chromium delivered no accelerated frames within 3s".into(),
                    ));
                }
            }
        }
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
                for (&tab_id, t) in &self.tabs {
                    let Some(ring) = &t.frames else { continue };
                    let effects = ring.lock().unwrap().step(Event::ReadBack);
                    self.run_frames(tab_id, effects);
                }
            }
            Some(TransportEffect::ReopenTabs) => {
                let ids: Vec<u64> = self.tabs.keys().copied().collect();
                for tab_id in ids {
                    let Some(tab) = self.tabs.remove(&tab_id) else { continue };
                    // Gate the closing render handler before reopening the same `tab_id` so a late
                    // accelerated paint cannot race against the new BGRA browser.
                    tab.awake.store(false, Ordering::Release);
                    self.release_preview(tab_id, tab.preview.as_ref());
                    let was_agent = tab.prompts.agent_driven.load(Ordering::Acquire);
                    self.permissions.on_tab_closed(tab_id);
                    tab.menu.cancel_all();
                    tab.prompts.dismiss_all();
                    tab.download_alive.store(false, Ordering::Release);
                    tab.host.close_browser(1);
                    self.downloads.close_tab(tab_id, tab.download_gen);
                    for old_gen in tab.prior_download_gens {
                        self.downloads.close_tab(tab_id, old_gen);
                    }
                    if !tab.isolated && !tab.is_popup
                        && let Some(ext) = &mut self.extensions
                    {
                        ext.on_tab_closed(tab_id);
                    }
                    self.release_tab_context(tab_id);
                    let url = tab.snap.lock().unwrap().url.clone();
                    let v = tab.view_state.lock().unwrap().clone();
                    let roots = tab.file_roots.lock().unwrap().clone();
                    let allow_ext = tab.allow_extension_pages && !was_agent;
                    let ctx = tab.context.clone();
                    let focused = match self.lifecycle_mode {
                        super::lifecycle::LifecycleMode::Explicit => self.focused_tab == Some(tab_id),
                        super::lifecycle::LifecycleMode::Legacy => tab.shown,
                    };
                    self.open_tab(
                        tab_id,
                        &url,
                        v.width_pt,
                        v.height_pt,
                        v.scale,
                        focused,
                        roots,
                        ctx,
                        tab.preview_spec,
                        was_agent,
                        tab.isolated,
                        allow_ext,
                        tab.is_popup,
                        None,
                    );
                    if !self.tabs.contains_key(&tab_id) {
                        self.release_tab_context(tab_id);
                    }
                }
            }
            None => {}
        }
    }
}
