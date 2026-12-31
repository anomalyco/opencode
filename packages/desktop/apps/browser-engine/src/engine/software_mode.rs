//! Cross-platform software OSR mode and bounded first-displayable-frame watchdog for `EngineManager`.
//!
//! Tracks whether the engine renders tabs via accelerated shared textures or software BGRA
//! (`shared_texture_enabled = 0`) and enforces a bounded one-shot downgrade when a visible
//! accelerated tab expecting content fails to deliver an accepted/displayable frame within
//! `ACCEL_FAIL_DELAY` (3 s, nudging that tab once with `invalidate` at 1.5 s). Tracked per tab:
//! resets cleanly on visibility loss, disarms per tab for the active host generation once host
//! acceptance is confirmed (never reloading static pages), re-arms on host reconnect or for later
//! tabs, and never loops.

use std::sync::atomic::Ordering;
#[cfg(not(target_os = "linux"))]
use std::time::Duration;
use std::time::Instant;

use cef::{ImplBrowserHost, PaintElementType};

use super::EngineManager;
use super::lifecycle::{LifecycleMode, TabRenderMode};

#[cfg(not(target_os = "linux"))]
const ACCEL_NUDGE_DELAY: Duration = Duration::from_millis(1500);
#[cfg(not(target_os = "linux"))]
const ACCEL_FAIL_DELAY: Duration = Duration::from_millis(3000);

/// Engine-wide OSR presentation mode (one-way `Accelerated -> Software`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RenderTransportMode {
    Accelerated,
    Software,
}

#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FirstFrameWatchdog {
    #[default]
    Idle,
    Waiting {
        generation: u64,
        nudge_at: Instant,
        fail_at: Instant,
        nudged: bool,
    },
    Delivered {
        generation: u64,
    },
    Tripped,
}

#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchdogEffect {
    None,
    NudgeInvalidate,
    DowngradeToSoftware,
}

#[cfg(not(target_os = "linux"))]
impl FirstFrameWatchdog {
    pub(crate) fn wake_at(self) -> Option<Instant> {
        match self {
            Self::Waiting { nudge_at, nudged: false, .. } => Some(nudge_at),
            Self::Waiting { fail_at, nudged: true, .. } => Some(fail_at),
            Self::Idle | Self::Delivered { .. } | Self::Tripped => None,
        }
    }

    fn poll(
        &mut self,
        now: Instant,
        visible_accel_tab: bool,
        generation: u64,
        accepted: bool,
    ) -> WatchdogEffect {
        if *self == Self::Tripped {
            return WatchdogEffect::None;
        }
        if accepted {
            *self = Self::Delivered { generation };
            return WatchdogEffect::None;
        }
        if matches!(*self, Self::Delivered { generation: prev } if prev == generation) {
            return WatchdogEffect::None;
        }
        if !visible_accel_tab {
            *self = Self::Idle;
            return WatchdogEffect::None;
        }
        match *self {
            Self::Idle | Self::Delivered { .. } => {
                *self = Self::Waiting {
                    generation,
                    nudge_at: now + ACCEL_NUDGE_DELAY,
                    fail_at: now + ACCEL_FAIL_DELAY,
                    nudged: false,
                };
                WatchdogEffect::None
            }
            Self::Waiting { generation: prev, .. } if prev != generation => {
                *self = Self::Waiting {
                    generation,
                    nudge_at: now + ACCEL_NUDGE_DELAY,
                    fail_at: now + ACCEL_FAIL_DELAY,
                    nudged: false,
                };
                WatchdogEffect::None
            }
            Self::Waiting { fail_at, .. } if now >= fail_at => {
                *self = Self::Tripped;
                WatchdogEffect::DowngradeToSoftware
            }
            Self::Waiting { generation, nudge_at, fail_at, nudged: false } if now >= nudge_at => {
                *self = Self::Waiting { generation, nudge_at, fail_at, nudged: true };
                WatchdogEffect::NudgeInvalidate
            }
            Self::Waiting { .. } | Self::Tripped => WatchdogEffect::None,
        }
    }
}

/// Engine-wide software-mode state + host-connection generation for per-tab watchdogs.
pub(crate) struct SoftwareModeState {
    mode: RenderTransportMode,
    generation: u64,
}

impl SoftwareModeState {
    pub(crate) fn new(initial_software: bool) -> Self {
        crate::input_fps::set_software_mode(initial_software);
        let mode = if initial_software {
            RenderTransportMode::Software
        } else {
            RenderTransportMode::Accelerated
        };
        Self { mode, generation: 1 }
    }

    pub(crate) fn is_software(&self) -> bool {
        self.mode == RenderTransportMode::Software
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Advances the host generation on reconnect so every visible tab's watchdog re-verifies
    /// host frame acceptance against the newly connected app.
    pub(crate) fn note_host_reset(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
    }

    /// One-way transition to software OSR mode; returns `true` only on the first transition.
    pub(crate) fn mark_software(&mut self) -> bool {
        if self.mode == RenderTransportMode::Software {
            return false;
        }
        self.mode = RenderTransportMode::Software;
        crate::input_fps::set_software_mode(true);
        true
    }
}

impl EngineManager {
    /// Clamps every awake tab's windowless frame rate after entering software OSR mode so
    /// software visual production stays bounded to `input_fps::SOFTWARE_MAX_FPS`.
    pub(super) fn clamp_awake_tabs_fps(&self) {
        for (&tab_id, t) in &self.tabs {
            if t.render_mode.is_awake() {
                t.host.set_windowless_frame_rate(crate::input_fps::pane_fps(tab_id));
            }
        }
    }

    /// Steps the per-tab bounded first-displayable-frame watchdog on all platforms.
    ///
    /// One tab's delivery never disarms later tabs or host reconnects: each visible accelerated
    /// tab tracks its own watchdog state and host-acceptance confirmation under the active host
    /// generation.
    pub(super) fn poll_software_watchdog(&mut self, now: Instant) {
        if self.software_mode.is_software() {
            return;
        }
        let generation = self.software_mode.generation();
        #[cfg(target_os = "linux")]
        {
            if !self.transport.uses_shared_texture() {
                return;
            }
            let mut failed = false;
            for t in self.tabs.values_mut() {
                let visible_accel = t.frames.is_some()
                    && !t.is_popup
                    && t.awake.load(Ordering::Acquire)
                    && t.render_mode == TabRenderMode::Visible;
                let accepted = t
                    .frames
                    .as_ref()
                    .is_some_and(|ring| ring.lock().unwrap().has_accepted_frame());
                match t.accel_watchdog.poll(now, visible_accel, generation, accepted) {
                    crate::dmabuf_frames::WatchdogEffect::None => {}
                    crate::dmabuf_frames::WatchdogEffect::NudgeInvalidate => {
                        t.host.invalidate(PaintElementType::default());
                    }
                    crate::dmabuf_frames::WatchdogEffect::FailToBgra => {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                self.frames_failed(crate::dmabuf_frames::Failure::Read(
                    "Chromium delivered no host-accepted accelerated frame within 3s".into(),
                ));
            }
        }
        #[cfg(windows)]
        {
            use crate::d3d_frames::TabDelivery;
            if self.gpu.is_none() {
                return;
            }
            let mut fail_reason: Option<&'static str> = None;
            for t in self.tabs.values_mut() {
                let has_layout_rect = {
                    let v = t.view_state.lock().unwrap();
                    v.width_pt > 1.0 && v.height_pt > 1.0
                };
                let delivery = t.frames.as_ref().map_or(TabDelivery::AwaitingPaint, |ring| {
                    ring.lock().unwrap().poll_delivery(now)
                });
                let is_visible_tab = t.frames.is_some()
                    && !t.is_popup
                    && t.awake.load(Ordering::Acquire)
                    && t.render_mode == TabRenderMode::Visible
                    && has_layout_rect;
                if is_visible_tab && delivery == TabDelivery::CopyFailed {
                    fail_reason = Some(
                        "Windows D3D11 failed to open/share CEF accelerated texture; recovering to software OSR",
                    );
                    break;
                }
                let accepted = delivery == TabDelivery::Accepted;
                let visible_accel = is_visible_tab && delivery == TabDelivery::PendingHostAccept;
                match t.accel_watchdog.poll(now, visible_accel, generation, accepted) {
                    WatchdogEffect::None => {}
                    WatchdogEffect::NudgeInvalidate => {
                        t.host.invalidate(PaintElementType::default());
                    }
                    WatchdogEffect::DowngradeToSoftware => {
                        fail_reason = Some(
                            "Windows D3D11 delivered no host-accepted accelerated frame within 3s",
                        );
                        break;
                    }
                }
            }
            if let Some(reason) = fail_reason {
                self.downgrade_to_software_mode(reason);
            }
        }
        #[cfg(target_os = "macos")]
        {
            let mut failed = false;
            for (&tab_id, t) in &mut self.tabs {
                let has_layout_rect = {
                    let v = t.view_state.lock().unwrap();
                    v.width_pt > 1.0 && v.height_pt > 1.0
                };
                let accepted = crate::handlers::seen_macos_tab_accepted_frame(tab_id);
                let (loading, page_crashed) = {
                    let s = t.snap.lock().unwrap();
                    (s.loading, s.load_error.as_deref() == Some("page_crashed"))
                };
                let ready_not_crashed = t.context_ready.load(Ordering::Acquire)
                    && !t.deferred_initial.load(Ordering::Acquire)
                    && !page_crashed;
                let attempted = crate::handlers::seen_macos_tab_attempted_accel_frame(tab_id);
                let visible_accel = !t.is_popup
                    && t.awake.load(Ordering::Acquire)
                    && t.render_mode == TabRenderMode::Visible
                    && has_layout_rect
                    && ready_not_crashed
                    && (attempted || !loading)
                    && !accepted;
                match t.accel_watchdog.poll(now, visible_accel, generation, accepted) {
                    WatchdogEffect::None => {}
                    WatchdogEffect::NudgeInvalidate => {
                        t.host.invalidate(PaintElementType::default());
                    }
                    WatchdogEffect::DowngradeToSoftware => {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                self.downgrade_to_software_mode(
                    "macOS IOSurface delivered no accepted accelerated frame within 3s",
                );
            }
        }
    }

    /// Switches the engine into software BGRA OSR (`CpuFrame`) when a connected host explicitly
    /// negotiates `software_frames = true` (e.g. a pure-CPU Rune host attaching to an accelerated
    /// sidecar). One-way and idempotent.
    pub(super) fn request_software_mode(&mut self, reason: &str) {
        if self.software_mode.is_software() {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            self.frames_failed(crate::dmabuf_frames::Failure::Read(reason.to_owned()));
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.downgrade_to_software_mode(reason);
        }
    }

    /// One-shot downgrade from accelerated shared textures to software BGRA OSR (`shared_texture_enabled = 0`)
    /// on Windows and macOS, preserving every open tab's URL, viewport, isolation context, preview grant,
    /// zoom, and completed downloads. Never loops.
    #[cfg(not(target_os = "linux"))]
    pub(super) fn downgrade_to_software_mode(&mut self, reason: &str) {
        if !self.software_mode.mark_software() {
            return;
        }
        eprintln!("browser engine: switching to software OSR ({reason})");
        #[cfg(windows)]
        {
            self.gpu = None;
        }
        self.reopen_tabs_for_transport_change();
        self.clamp_awake_tabs_fps();
    }

    /// Reopens all live tabs cleanly under the engine's current transport (used once on Linux
    /// `TransportEffect::ReopenTabs` and on Windows/macOS one-shot software downgrade), preserving
    /// URL, viewport, isolation context, preview spec, zoom, and completed downloads.
    pub(super) fn reopen_tabs_for_transport_change(&mut self) {
        let ids: Vec<u64> = self.tabs.keys().copied().collect();
        for tab_id in ids {
            let Some(mut tab) = self.tabs.remove(&tab_id) else {
                continue;
            };
            // Gate the closing render handler before reopening the same `tab_id` so a late
            // accelerated paint cannot race against the new software BGRA browser.
            tab.awake.store(false, Ordering::Release);
            tab.cpu_shm.lock().unwrap().release(&self.out_tx);
            self.release_preview(tab_id, tab.preview.as_ref());
            let was_agent = tab.prompts.agent_driven.load(Ordering::Acquire);
            let was_cdp_armed = tab.cdp_armed;
            let was_app_attached = tab.cdp_ledger.lock().unwrap().app_attached;
            self.permissions.on_tab_closed(tab_id);
            tab.menu.cancel_all();
            tab.prompts.dismiss_for_close();
            tab.download_alive.store(false, Ordering::Release);
            tab.close_cef(true, &self.events);
            if self.downloads.has_tab_files(tab_id) {
                let gens = self.hibernated_downloads.entry(tab_id).or_default();
                gens.extend(tab.prior_download_gens);
                gens.push(tab.download_gen);
            } else {
                self.downloads.close_tab(tab_id, tab.download_gen);
                for old_gen in tab.prior_download_gens {
                    self.downloads.close_tab(tab_id, old_gen);
                }
            }
            if !tab.isolated
                && !tab.is_popup
                && let Some(ext) = &mut self.extensions
            {
                ext.on_tab_closed(tab_id);
            }
            self.release_tab_context(tab_id);
            let (url, prev_zoom) = {
                let snap = tab.snap.lock().unwrap();
                (snap.url.clone(), snap.zoom)
            };
            let v = tab.view_state.lock().unwrap().clone();
            let roots = tab.file_roots.lock().unwrap().clone();
            let allow_ext = tab.allow_extension_pages && !was_agent;
            let ctx = tab.context.clone();
            let focused = match self.lifecycle_mode {
                LifecycleMode::Explicit => self.focused_tab == Some(tab_id),
                LifecycleMode::Legacy => tab.shown,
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
            if self.tabs.contains_key(&tab_id) {
                if was_cdp_armed || was_app_attached {
                    self.ensure_tab_cdp_armed(tab_id, false);
                }
                if let Some(reopened) = self.tabs.get(&tab_id) {
                    if was_app_attached {
                        reopened.cdp_ledger.lock().unwrap().app_attached = true;
                        self.send_internal_cdp(&reopened.host, "Log.enable", serde_json::json!({}));
                        self.send_internal_cdp(
                            &reopened.host,
                            "Network.enable",
                            serde_json::json!({
                                "maxTotalBufferSize": 5_242_880,
                                "maxResourceBufferSize": 1_048_576,
                                "maxPostDataSize": 20_000,
                            }),
                        );
                    }
                    if (prev_zoom - 1.0).abs() > 0.001 {
                        let level = prev_zoom.max(0.25).ln() / 1.2f64.ln();
                        reopened.host.set_zoom_level(level);
                        reopened.snap.lock().unwrap().zoom = prev_zoom;
                    }
                }
            } else {
                self.release_tab_context(tab_id);
            }
        }
    }
}
