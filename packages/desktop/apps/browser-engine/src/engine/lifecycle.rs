//! Explicit per-tab visibility, frame-throttling, Tier 2 CDP Freeze, and Tier 3 Hibernate state
//! machine for `EngineManager`.
//!
//! Centralizes `was_hidden`, windowless FPS throttling (1 FPS hidden vs display-matched
//! `pane_fps()` awake), late-frame blocking (`ManagedTab::awake`), keyboard focus restore,
//! Windows D3D11 / Linux dmabuf GPU frame ring release, Chromium Page Lifecycle freeze/unfreeze
//! (`Page.setWebLifecycleState`), and Tier 3 renderer
//! teardown (`HibernateTab`) while preserving completed downloads, staged uploads, and extension
//! discarded tab state.

use std::sync::atomic::Ordering;

use cef::{ImplBrowserHost, PaintElementType};
use serde_json::json;

use super::{EngineManager, ManagedTab};
use crate::wire::EngineMsg;

fn release_tab_gpu_slots(t: &ManagedTab, out_tx: &crate::output::Output) {
    t.cpu_shm.lock().unwrap().release(out_tx);
    #[cfg(windows)]
    if let Some(ring) = &t.frames {
        ring.lock().unwrap().release_slots();
    }
    #[cfg(target_os = "linux")]
    if let Some(ring) = &t.frames {
        let _ = ring.lock().unwrap().step(crate::dmabuf_frames::Event::Released);
    }
    #[cfg(target_os = "macos")]
    t.frames.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Whether the connected host drives visibility explicitly (`SetVisibleTabs` / `SetTabUnthrottled`)
/// or uses legacy single-active `FocusTab` semantics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LifecycleMode {
    #[default]
    Legacy,
    Explicit,
}

/// Pending viewport change received while a tab was hidden (`was_hidden(1)`), applied right
/// after `was_hidden(0)` on wake because Chromium OSR ignores/defers resizes while hidden.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HiddenResize {
    #[default]
    Clean,
    Dimensions,
    ScaleAndDimensions,
}

impl HiddenResize {
    fn merge(self, scale_changed: bool) -> Self {
        if scale_changed || self == Self::ScaleAndDimensions {
            Self::ScaleAndDimensions
        } else {
            Self::Dimensions
        }
    }
}

/// Whether a hidden tab still retains GPU snapshot texture(s) for instant Frame-0 tab switching.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HiddenSnapshot {
    Retained,
    #[default]
    Dropped,
}

/// Explicit per-tab rendering mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TabRenderMode {
    Hidden { frozen: bool, resized: HiddenResize, snapshot: HiddenSnapshot },
    AwakeBackground,
    Visible,
}

impl Default for TabRenderMode {
    fn default() -> Self {
        Self::Hidden {
            frozen: false,
            resized: HiddenResize::Clean,
            snapshot: HiddenSnapshot::Dropped,
        }
    }
}

impl TabRenderMode {
    pub(crate) fn is_awake(self) -> bool {
        !matches!(self, Self::Hidden { .. })
    }

    pub(crate) fn is_frozen(self) -> bool {
        matches!(self, Self::Hidden { frozen: true, .. })
    }
}

/// Records a viewport resize received while hidden through [`step_render_mode`].
pub(crate) fn note_hidden_resize(state: &mut TabRenderMode, scale_changed: bool) {
    let _ = step_render_mode(state, RenderModeEvent::Resized { scale_changed });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderModeEvent {
    Sync { visible: bool, held: bool },
    SetFrozen(bool),
    Resized { scale_changed: bool },
    DropHiddenFrame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderModeEffect {
    None,
    Wake { visible: bool, unfreeze: bool, resized: HiddenResize },
    BecameVisible,
    BecameBackground,
    Sleep,
    DropSnapshot,
    Freeze,
    UnfreezeHidden,
}

fn step_render_mode(state: &mut TabRenderMode, event: RenderModeEvent) -> RenderModeEffect {
    match (*state, event) {
        (TabRenderMode::Hidden { frozen, resized, .. }, RenderModeEvent::Sync { visible: true, .. }) => {
            *state = TabRenderMode::Visible;
            RenderModeEffect::Wake { visible: true, unfreeze: frozen, resized }
        }
        (TabRenderMode::Hidden { frozen, resized, .. }, RenderModeEvent::Sync { visible: false, held: true }) => {
            *state = TabRenderMode::AwakeBackground;
            RenderModeEffect::Wake { visible: false, unfreeze: frozen, resized }
        }
        (TabRenderMode::Hidden { .. }, RenderModeEvent::Sync { visible: false, held: false }) => {
            RenderModeEffect::None
        }
        (TabRenderMode::AwakeBackground, RenderModeEvent::Sync { visible: true, .. }) => {
            *state = TabRenderMode::Visible;
            RenderModeEffect::BecameVisible
        }
        (TabRenderMode::Visible, RenderModeEvent::Sync { visible: false, held: true }) => {
            *state = TabRenderMode::AwakeBackground;
            RenderModeEffect::BecameBackground
        }
        (TabRenderMode::Visible | TabRenderMode::AwakeBackground, RenderModeEvent::Sync { visible: false, held: false }) => {
            *state = TabRenderMode::Hidden {
                frozen: false,
                resized: HiddenResize::Clean,
                snapshot: HiddenSnapshot::Retained,
            };
            RenderModeEffect::Sleep
        }
        (TabRenderMode::Hidden { frozen, resized, snapshot }, RenderModeEvent::Resized { scale_changed }) => {
            *state = TabRenderMode::Hidden {
                frozen,
                resized: resized.merge(scale_changed),
                snapshot,
            };
            RenderModeEffect::None
        }
        (
            TabRenderMode::Hidden { frozen, resized, snapshot: HiddenSnapshot::Retained },
            RenderModeEvent::DropHiddenFrame,
        ) => {
            *state = TabRenderMode::Hidden {
                frozen,
                resized,
                snapshot: HiddenSnapshot::Dropped,
            };
            RenderModeEffect::DropSnapshot
        }
        (TabRenderMode::Hidden { frozen: false, resized, .. }, RenderModeEvent::SetFrozen(true)) => {
            *state = TabRenderMode::Hidden {
                frozen: true,
                resized,
                snapshot: HiddenSnapshot::Dropped,
            };
            RenderModeEffect::Freeze
        }
        (TabRenderMode::Hidden { frozen: true, resized, snapshot }, RenderModeEvent::SetFrozen(false)) => {
            *state = TabRenderMode::Hidden { frozen: false, resized, snapshot };
            RenderModeEffect::UnfreezeHidden
        }
        _ => RenderModeEffect::None,
    }
}

/// Applies `effect` to `t` and returns `Some(frozen)` when `ExtensionHost` should be notified
/// of a frozen-state transition.
fn apply_render_effect(
    next_cdp_id: &std::sync::atomic::AtomicI32,
    out_tx: &crate::output::Output,
    id: u64,
    t: &mut ManagedTab,
    visible: bool,
    focused: bool,
    effect: RenderModeEffect,
) -> Option<bool> {
    if effect == RenderModeEffect::None {
        return None;
    }
    t.shown = visible;

    match effect {
        RenderModeEffect::None => None,
        RenderModeEffect::Freeze => {
            release_tab_gpu_slots(t, out_tx);
            EngineManager::send_internal_cdp_with(
                next_cdp_id,
                &t.host,
                "Page.setWebLifecycleState",
                json!({ "state": "frozen" }),
            );
            Some(true)
        }
        RenderModeEffect::UnfreezeHidden => {
            EngineManager::send_internal_cdp_with(
                next_cdp_id,
                &t.host,
                "Page.setWebLifecycleState",
                json!({ "state": "active" }),
            );
            Some(false)
        }
        RenderModeEffect::Wake { visible, unfreeze, resized } => {
            if unfreeze {
                EngineManager::send_internal_cdp_with(
                    next_cdp_id,
                    &t.host,
                    "Page.setWebLifecycleState",
                    json!({ "state": "active" }),
                );
            }
            t.awake.store(true, Ordering::Release);
            let base = crate::input_fps::pane_fps(id);
            let fps = if crate::input_fps::is_boosted(id) {
                crate::input_fps::AGENT_INPUT_FPS.max(base)
            } else {
                base
            };
            t.host.set_windowless_frame_rate(fps);
            t.host.was_hidden(0);
            match resized {
                HiddenResize::Clean => {}
                HiddenResize::Dimensions => {
                    t.screen_info_sync.step(crate::frame_crop::ScreenInfoEvent::Resized {
                        now: std::time::Instant::now(),
                    });
                    t.host.was_resized();
                }
                HiddenResize::ScaleAndDimensions => {
                    t.screen_info_sync.step(crate::frame_crop::ScreenInfoEvent::Cleared);
                    t.host.notify_screen_info_changed();
                    t.host.was_resized();
                }
            }
            if visible && focused {
                t.set_focus(true);
            }
            t.host.invalidate(PaintElementType::default());
            unfreeze.then_some(false)
        }
        RenderModeEffect::BecameVisible => {
            if focused {
                t.set_focus(true);
            }
            t.host.invalidate(PaintElementType::default());
            None
        }
        RenderModeEffect::BecameBackground => {
            if !t.is_popup {
                t.set_focus(false);
            }
            None
        }
        RenderModeEffect::DropSnapshot => {
            release_tab_gpu_slots(t, out_tx);
            None
        }
        RenderModeEffect::Sleep => {
            // Gate render handler first so late in-flight Viz frames cannot reallocate GPU
            // slots or repopulate the desktop surface while hidden.
            t.awake.store(false, Ordering::Release);
            t.cpu_shm.lock().unwrap().release(out_tx);
            t.screen_info_sync.step(crate::frame_crop::ScreenInfoEvent::Cleared);
            crate::input_fps::clear(id);
            t.set_focus(false);
            t.host.was_hidden(1);
            t.host.set_windowless_frame_rate(1);
            // On Windows trim the 5-slot ring down to 1 last-frame snapshot (80% freed at once);
            // on Linux keep the 3-slot dmabuf pool (clearing any pending resize repaint) until
            // host-authoritative `DropHiddenFrame`, `Freeze`, or disconnect releases it.
            #[cfg(windows)]
            if let Some(ring) = &t.frames {
                ring.lock().unwrap().retain_latest_slot();
            }
            #[cfg(target_os = "linux")]
            if let Some(ring) = &t.frames {
                ring.lock().unwrap().clear_repaint();
            }
            #[cfg(target_os = "macos")]
            t.frames.lock().unwrap_or_else(|e| e.into_inner()).clear();
            None
        }
    }
}

fn has_pending_tab_pick_or_clear(t: &ManagedTab) -> bool {
    if !t.internal_picked.lock().unwrap().is_empty() {
        return true;
    }
    if !t.pending_clears.lock().unwrap().is_empty() {
        return true;
    }
    t.cdp_id_map
        .lock()
        .unwrap()
        .values()
        .any(|pending| matches!(pending, crate::handlers::CdpPending::ClearSite { .. }))
}

impl EngineManager {
    pub(super) fn on_hello_lifecycle(&mut self, tab_lifecycle: bool) {
        self.lifecycle_mode = if tab_lifecycle { LifecycleMode::Explicit } else { LifecycleMode::Legacy };
        self.unthrottled_tabs.clear();
        // Reset any previously frozen tabs so engine and newly connected host start in sync.
        let frozen_ids: Vec<u64> = self
            .tabs
            .iter()
            .filter_map(|(&id, t)| t.render_mode.is_frozen().then_some(id))
            .collect();
        for id in frozen_ids {
            self.handle_freeze_tab(id, false);
        }
        if tab_lifecycle {
            self.visible_tabs.clear();
            self.sync_tab_visibility();
            // A fresh host connection has no previously cached hidden surfaces: release all
            // hidden GPU slots so we start clean with zero orphaned memory.
            let out_tx = &self.out_tx;
            for t in self.tabs.values_mut() {
                if !t.render_mode.is_awake() {
                    let _ = step_render_mode(&mut t.render_mode, RenderModeEvent::DropHiddenFrame);
                    release_tab_gpu_slots(t, out_tx);
                }
            }
        }
    }

    pub(super) fn on_disconnect_lifecycle(&mut self) {
        self.unthrottled_tabs.clear();
        self.visible_tabs.clear();
        self.sync_tab_visibility();
        let out_tx = &self.out_tx;
        for t in self.tabs.values_mut() {
            let _ = step_render_mode(&mut t.render_mode, RenderModeEvent::DropHiddenFrame);
            release_tab_gpu_slots(t, out_tx);
        }
    }

    pub(super) fn on_tab_closed_lifecycle(&mut self, tab_id: u64) {
        self.visible_tabs.remove(&tab_id);
        self.unthrottled_tabs.remove(&tab_id);
        if self.focused_tab == Some(tab_id) {
            self.focused_tab = None;
        }
        crate::input_fps::remove_pane(tab_id);
        #[cfg(target_os = "macos")]
        crate::handlers::clear_macos_tab_accepted_frame(tab_id);
    }

    /// Host-authoritative eviction of a hidden tab's retained GPU snapshot (`HostMsg::DropHiddenFrame`).
    pub(super) fn handle_drop_hidden_frame(&mut self, tab_id: u64) {
        let next_cdp_id = &self.next_cdp_id;
        let out_tx = &self.out_tx;
        let focused = self.focused_tab == Some(tab_id);
        if let Some(t) = self.tabs.get_mut(&tab_id) {
            let effect = step_render_mode(&mut t.render_mode, RenderModeEvent::DropHiddenFrame);
            let _ = apply_render_effect(next_cdp_id, out_tx, tab_id, t, false, focused, effect);
        }
    }

    /// Ensures `tab_id` is unfrozen before executing hidden navigation, reload, or CDP work.
    pub(super) fn ensure_tab_unfrozen(&mut self, tab_id: u64) {
        if self
            .tabs
            .get(&tab_id)
            .is_some_and(|t| t.render_mode.is_frozen())
        {
            self.handle_freeze_tab(tab_id, false);
        }
    }

    /// Whether any managed tab is currently awake (visible or held unthrottled in the background).
    pub fn has_awake_tabs(&self) -> bool {
        self.tabs.values().any(|t| t.render_mode.is_awake())
    }

    /// Whether any background state still requires the 1 Hz dormant fallback pump (unfrozen hidden
    /// tabs, held passkey commands, active downloads, in-flight cookie/profile wipes, mirrors, or
    /// sign-in gates, deferred context loads awaiting init or `poll_picks`, extension
    /// commands/probes, queued picks, pending or in-flight `ClearSite` requests, or active
    /// input-guard probes).
    pub fn has_dormant_work(&self) -> bool {
        if !self.passkey_held.is_empty()
            || self.downloads.has_active()
            || self.cookies.has_in_flight()
            || self.contexts.has_pending_loads()
            || self.extensions.as_ref().is_some_and(crate::extensions::ExtensionHost::has_in_flight)
        {
            return true;
        }
        for t in self.tabs.values() {
            if matches!(t.render_mode, TabRenderMode::Hidden { frozen: false, .. })
                || has_pending_tab_pick_or_clear(t)
            {
                return true;
            }
            if t.input_guard.lock().unwrap().has_active_probe() {
                return true;
            }
        }
        false
    }

    /// Whether every awake tab is settled so macOS `PumpState::AwakeIdle` can relax from 100 ms to
    /// 1 s (matching Windows/Linux): no awake tab loading, no extension popup open, no pending
    /// first-frame acceptance watchdog, no in-flight cookie/profile clear work, no deferred
    /// context loads (pre- or post-init), and no pending pick, `ClearSite` (in-flight or queued),
    /// passkey hold, or resize-settle timer.
    #[cfg(target_os = "macos")]
    pub fn is_awake_settled(&self) -> bool {
        if !self.passkey_held.is_empty()
            || self.cookies.has_in_flight()
            || self.contexts.has_pending_loads()
        {
            return false;
        }
        let software = self.software_mode.is_software();
        for t in self.tabs.values() {
            if has_pending_tab_pick_or_clear(t) {
                return false;
            }
            if !t.render_mode.is_awake() {
                continue;
            }
            if t.is_popup || t.screen_info_sync.wake_at().is_some() {
                return false;
            }
            if !software && t.accel_watchdog.wake_at().is_some() {
                return false;
            }
            if t.snap.lock().unwrap().loading {
                return false;
            }
            if t.input_guard.lock().unwrap().has_active_probe() {
                return false;
            }
        }
        true
    }

    pub(super) fn handle_set_visible_tabs(&mut self, tab_ids: Vec<u64>) {
        self.visible_tabs = tab_ids.into_iter().collect();
        self.sync_tab_visibility();
    }

    pub(super) fn handle_set_tab_unthrottled(&mut self, tab_id: u64, active: bool) {
        if active {
            self.unthrottled_tabs.insert(tab_id);
        } else {
            self.unthrottled_tabs.remove(&tab_id);
        }
        self.sync_tab_visibility();
    }

    pub(super) fn handle_freeze_tab(&mut self, tab_id: u64, frozen: bool) {
        let next_cdp_id = &self.next_cdp_id;
        let out_tx = &self.out_tx;
        let focused = self.focused_tab == Some(tab_id);
        let ext_change = if let Some(t) = self.tabs.get_mut(&tab_id) {
            let effect = step_render_mode(&mut t.render_mode, RenderModeEvent::SetFrozen(frozen));
            let notify = apply_render_effect(next_cdp_id, out_tx, tab_id, t, false, focused, effect);
            notify.filter(|_| !t.isolated && !t.is_popup)
        } else {
            None
        };
        if let Some(is_frozen) = ext_change
            && let Some(ext) = &mut self.extensions
        {
            ext.set_tab_frozen(tab_id, is_frozen);
        }
    }

    /// Tier 3 hibernation: tears down `tab_id`'s CEF browser and renderer process while keeping
    /// completed agent downloads on disk, staged uploads, and `ExtensionHost` discarded tab state.
    pub(super) fn handle_hibernate_tab(&mut self, tab_id: u64) {
        let Some(mut tab) = self.tabs.remove(&tab_id) else {
            return;
        };
        self.on_tab_closed_lifecycle(tab_id);
        if self.prompt_shared.release_trace(tab_id) {
            self.send_internal_cdp(&tab.host, "Tracing.end", json!({}));
        }
        // Gate render handler and stop in-progress downloads/save dialogs without deleting completed files.
        tab.awake.store(false, Ordering::Release);
        tab.cpu_shm.lock().unwrap().release(&self.out_tx);
        tab.download_alive.store(false, Ordering::Release);
        self.downloads.cancel_pending_saves_for_tab(tab_id);
        if self.downloads.has_tab_files(tab_id) {
            let gens = self.hibernated_downloads.entry(tab_id).or_default();
            gens.extend(tab.prior_download_gens.drain(..));
            gens.push(tab.download_gen);
        } else {
            self.downloads.close_tab(tab_id, tab.download_gen);
            for old_gen in tab.prior_download_gens.drain(..) {
                self.downloads.close_tab(tab_id, old_gen);
            }
        }
        self.release_preview(tab_id, tab.preview.as_ref());
        self.permissions.on_tab_closed(tab_id);
        tab.menu.cancel_all();
        tab.prompts.dismiss_all();
        tab.close_cef(true, &self.events);
        self.release_tab_context(tab_id);
        if !tab.isolated
            && !tab.is_popup
            && let Some(ext) = &mut self.extensions
        {
            ext.on_tab_hibernated(tab_id);
        }
    }

    pub(super) fn close_managed_tab(&mut self, tab_id: u64) {
        self.on_tab_closed_lifecycle(tab_id);
        self.permissions.on_tab_closed(tab_id);
        let hibernated_gens = self.hibernated_downloads.remove(&tab_id);
        if let Some(mut tab) = self.tabs.remove(&tab_id) {
            tab.cpu_shm.lock().unwrap().release(&self.out_tx);
            if self.prompt_shared.release_trace(tab_id) {
                self.send_internal_cdp(&tab.host, "Tracing.end", json!({}));
            }
            self.release_preview(tab_id, tab.preview.as_ref());
            tab.menu.cancel_all();
            tab.prompts.dismiss_for_close();
            tab.input_guard.lock().unwrap().reset_all(tab_id, &self.out_tx, "The tab was closed.");
            tab.download_alive.store(false, Ordering::Release);
            tab.close_cef(true, &self.events);
            self.downloads.close_tab(tab_id, tab.download_gen);
            for old_gen in tab.prior_download_gens {
                self.downloads.close_tab(tab_id, old_gen);
            }
            if let Some(gens) = hibernated_gens {
                for old_gen in gens {
                    self.downloads.close_tab(tab_id, old_gen);
                }
            }
            crate::agent::remove_tab_uploads(&self.profile_dir, tab_id);
            self.release_tab_context(tab_id);
            if !tab.isolated
                && !tab.is_popup
                && let Some(ext) = &mut self.extensions
            {
                ext.on_tab_closed(tab_id);
            }
            let _ = self.out_tx.send(EngineMsg::TabClosed { tab_id });
        } else {
            if let Some(gens) = hibernated_gens {
                for old_gen in gens {
                    self.downloads.close_tab(tab_id, old_gen);
                }
            }
            crate::agent::remove_tab_uploads(&self.profile_dir, tab_id);
            if let Some(ext) = &mut self.extensions {
                ext.on_tab_closed(tab_id);
            }
            self.release_tab_context(tab_id);
        }
    }

    /// Cleans up a hibernated (discarded) tab closed by an extension (`chrome.tabs.remove`) and
    /// notifies the app via `EngineMsg::TabClosed`.
    pub(super) fn close_hibernated_tab_from_ext(&mut self, tab_id: u64) {
        let is_discarded = self.extensions.as_ref().is_some_and(|e| e.is_discarded_tab(tab_id));
        if !is_discarded {
            return;
        }
        let had_hibernated = self.hibernated_downloads.remove(&tab_id);
        self.on_tab_closed_lifecycle(tab_id);
        self.permissions.on_tab_closed(tab_id);
        if let Some(gens) = had_hibernated {
            for old_gen in gens {
                self.downloads.close_tab(tab_id, old_gen);
            }
        }
        crate::agent::remove_tab_uploads(&self.profile_dir, tab_id);
        self.release_tab_context(tab_id);
        if tab_id >= 1_000_000 {
            self.unmanaged_ext_tabs = self.unmanaged_ext_tabs.saturating_sub(1);
        }
        if let Some(ext) = &mut self.extensions {
            ext.on_tab_closed(tab_id);
        }
        let _ = self.out_tx.send(EngineMsg::TabClosed { tab_id });
    }

    pub(super) fn handle_focus_tab(&mut self, tab_id: u64) {
        let was_visible = self
            .tabs
            .get(&tab_id)
            .is_some_and(|t| t.render_mode == TabRenderMode::Visible);
        self.focused_tab = Some(tab_id);
        if self.lifecycle_mode == LifecycleMode::Legacy {
            self.visible_tabs.clear();
            self.visible_tabs.insert(tab_id);
        }
        for (&id, t) in &self.tabs {
            t.set_focus(id == tab_id);
        }
        self.sync_tab_visibility();
        // If already visible, `sync_tab_visibility` emitted `None`; keep legacy repaint on FocusTab.
        if was_visible
            && let Some(t) = self.tabs.get(&tab_id)
            && t.render_mode == TabRenderMode::Visible
        {
            t.host.invalidate(PaintElementType::default());
        }
        self.on_tab_focus_extensions(tab_id);
    }

    pub(super) fn handle_ext_focus_tab(&mut self, engine_tab_id: u64) {
        self.focused_tab = Some(engine_tab_id);
        if self.lifecycle_mode == LifecycleMode::Legacy {
            self.visible_tabs.clear();
            self.visible_tabs.insert(engine_tab_id);
        }
        for (&id, t) in &self.tabs {
            t.set_focus(id == engine_tab_id);
        }
        self.sync_tab_visibility();
    }

    pub(super) fn on_tab_opened(&mut self, tab_id: u64, focused: bool, is_popup: bool) {
        if is_popup {
            if let Some(prev) = self.focused_tab.replace(tab_id)
                && prev != tab_id
                && let Some(old) = self.tabs.get(&prev)
            {
                old.clipboard_gate.set_focused(false);
            }
            if let Some(t) = self.tabs.get(&tab_id) {
                t.host.was_hidden(0);
                t.set_focus(true);
            }
        } else if focused {
            self.focused_tab = Some(tab_id);
            if self.lifecycle_mode == LifecycleMode::Legacy {
                self.visible_tabs.clear();
                self.visible_tabs.insert(tab_id);
            }
            for (&id, existing) in &self.tabs {
                if !existing.is_popup {
                    existing.set_focus(id == tab_id);
                }
            }
        } else if self.lifecycle_mode == LifecycleMode::Legacy {
            self.visible_tabs.remove(&tab_id);
        }
        self.sync_tab_visibility();
    }

    pub(super) fn sync_tab_visibility(&mut self) {
        let was_awake = self.has_awake_tabs();
        let legacy = self.lifecycle_mode == LifecycleMode::Legacy;
        let focused_tab = self.focused_tab;
        let next_cdp_id = &self.next_cdp_id;
        let out_tx = &self.out_tx;
        let mut ext_frozen_updates: Vec<(u64, bool)> = Vec::new();
        for (&id, t) in &mut self.tabs {
            let visible = t.is_popup || self.visible_tabs.contains(&id);
            let held = self.unthrottled_tabs.contains(&id)
                || (legacy && t.prompts.agent_driven.load(Ordering::Relaxed));
            let effect = step_render_mode(&mut t.render_mode, RenderModeEvent::Sync { visible, held });
            if let Some(is_frozen) = apply_render_effect(next_cdp_id, out_tx, id, t, visible, focused_tab == Some(id), effect)
                && !t.isolated
                && !t.is_popup
            {
                ext_frozen_updates.push((id, is_frozen));
            }
        }
        if !ext_frozen_updates.is_empty()
            && let Some(ext) = &mut self.extensions
        {
            for (id, is_frozen) in ext_frozen_updates {
                ext.set_tab_frozen(id, is_frozen);
            }
        }
        if !was_awake && self.has_awake_tabs() {
            self.cookies.flush_on_wake(&self.contexts);
        }
    }
}
