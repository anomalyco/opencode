//! Per-window `PopupHost` owner and effect executor for the native floating session-tab hover
//! preview card.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use rune::machine::{Effects, Seq};
use rune::popup::{
    PopupDismissReason, PopupFallbackReason, PopupHost, PopupId, PopupNotification, PopupOutcome,
    sanitize_scale_factor,
};
use rune::{Waker, WindowHandle};

use super::machine::{
    DeferredParentReaction, FloatingEffect, FloatingEvent, FloatingState, PopupCardState,
    RetryWake, StagedState, build_spec, popup_card_view, requested_shadow_insets, step_floating,
    supports_shadow_bleed,
};

fn clean_shadow_inset(inset: f32) -> f32 {
    if inset.is_finite() && inset > 0.0 { inset } else { 0.0 }
}

#[cfg(feature = "perf-monitor")]
const LIVE_POPUP_RUNTIME_ESTIMATE_BYTES: usize = 16 * 1024;
#[cfg(feature = "perf-monitor")]
const IDLE_POPUP_HOST_ESTIMATE_BYTES: usize = 512;

/// Explicit latch guaranteeing `on_window_released` / `on_close` teardown cannot be lost if
/// invoked while `PopupInner` is transiently borrowed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ParentRelease {
    #[default]
    Live,
    Pending,
}

#[derive(Default)]
pub(super) struct PopupInner {
    pub(super) parent: Option<WindowHandle>,
    pub(super) waker: Option<Waker>,
    pub(super) wake_epoch: Rc<Cell<u64>>,
    pub(super) parent_release: Rc<Cell<ParentRelease>>,
    pub(super) host: Option<PopupHost>,
    pub(super) seq: Seq,
    pub(super) state: FloatingState,
    pub(super) staged: StagedState,
    pub(super) deferred_parent: DeferredParentReaction,
    pub(super) retry_wake: RetryWake,
    pub(super) allow_shadow_bleed: Option<bool>,
    pub(super) opened_shadow_insets: Option<(PopupId, u32)>,
    pub(super) applied_shadow_insets: Option<(PopupId, u32, u32)>,
}

#[derive(Default)]
pub(super) struct ExecOutcome {
    pub(super) redraw_parent: bool,
    pub(super) rest_tab: Option<String>,
}

impl ExecOutcome {
    /// Folds a later step's outcome into this one: any redraw request sticks and the newest
    /// rested tab wins.
    fn merge(&mut self, next: ExecOutcome) {
        self.redraw_parent |= next.redraw_parent;
        if next.rest_tab.is_some() {
            self.rest_tab = next.rest_tab;
        }
    }
}

impl PopupInner {
    fn step(&mut self, event: FloatingEvent<'_>) -> Effects<FloatingEffect> {
        step_floating(&mut self.seq, &mut self.state, event)
    }

    pub(super) fn nudge_wake(&self) {
        self.wake_epoch.set(self.wake_epoch.get().wrapping_add(1));
        if let Some(w) = &self.waker {
            w();
        }
    }

    pub(super) fn dismiss_floating(&mut self) -> Effects<FloatingEffect> {
        self.step(FloatingEvent::Dismiss)
    }

    pub(super) fn begin_close(&mut self) -> Effects<FloatingEffect> {
        self.step(FloatingEvent::BeginClose)
    }

    pub(super) fn flush_closing(&mut self) -> Effects<FloatingEffect> {
        self.step(FloatingEvent::FlushClosing)
    }

    pub(super) fn sync_previewed_state(&mut self, active: Option<(&str, &str)>) -> Effects<FloatingEffect> {
        self.step(FloatingEvent::SyncPreviewed(active))
    }

    pub(super) fn flush_pending_release(&mut self) -> bool {
        if self.parent_release.replace(ParentRelease::Live) == ParentRelease::Pending {
            self.close_parent();
            true
        } else {
            false
        }
    }

    pub(super) fn has_parent_candidate(&self, window_id: &str) -> bool {
        self.parent.is_some() || (!window_id.is_empty() && crate::windows::handle(window_id).is_some())
    }

    fn ensure_parent(&mut self, window_id: &str) -> Option<WindowHandle> {
        if let Some(p) = &self.parent {
            return Some(p.clone());
        }
        if !window_id.is_empty()
            && let Some(handle) = crate::windows::handle(window_id)
        {
            self.parent = Some(handle.clone());
            return Some(handle);
        }
        None
    }

    pub(super) fn bind_host_waker(host: &mut PopupHost, waker: Option<&Waker>, epoch: &Rc<Cell<u64>>) {
        if let Some(w) = waker.cloned() {
            let ep = Rc::clone(epoch);
            host.set_waker(move || {
                ep.set(ep.get().wrapping_add(1));
                w();
            });
        } else {
            host.clear_waker();
        }
    }

    fn live_popup_id(&self) -> Option<PopupId> {
        match &self.state {
            FloatingState::Native(n) => Some(n.popup_id),
            FloatingState::Closing { popup_id } => Some(*popup_id),
            FloatingState::Closed | FloatingState::Opening(_) | FloatingState::Fallback(_) => None,
        }
    }

    fn allow_shadow_bleed_for(&mut self, window_id: &str) -> bool {
        if let Some(allowed) = self.allow_shadow_bleed {
            return allowed;
        }
        let Some(parent) = self.ensure_parent(window_id) else {
            return false;
        };
        if let Some(allowed) = supports_shadow_bleed(&parent) {
            self.allow_shadow_bleed = Some(allowed);
            allowed
        } else {
            false
        }
    }

    fn recorded_popup_scale(&self, id: PopupId) -> f32 {
        self.applied_shadow_insets
            .filter(|(aid, _, _)| *aid == id)
            .map(|(_, _, scale_bits)| sanitize_scale_factor(f32::from_bits(scale_bits)))
            .or_else(|| self.host.as_ref().map(|h| sanitize_scale_factor(h.scale_factor())))
            .unwrap_or(1.0)
    }

    fn sync_shadow_inset(&mut self, id: PopupId, scale: f32) -> bool {
        let Some(host) = self.host.as_mut() else {
            return false;
        };
        let inset = clean_shadow_inset(host.effective_shadow_insets(id));
        let scale = sanitize_scale_factor(scale);
        let key = (id, inset.to_bits(), scale.to_bits());
        if self.applied_shadow_insets == Some(key) {
            return false;
        }
        let updated = host.update_popup_state::<PopupCardState>(id, move |st| {
            st.shadow_inset = inset;
            st.shadow_inset_scale = scale;
        });
        if updated {
            self.applied_shadow_insets = Some(key);
        }
        updated
    }

    fn clear_shadow_inset(&mut self, id: PopupId) {
        if self.opened_shadow_insets.is_some_and(|(oid, _)| oid == id) {
            self.opened_shadow_insets = None;
        }
        if self.applied_shadow_insets.is_some_and(|(oid, _, _)| oid == id) {
            self.applied_shadow_insets = None;
        }
    }

    fn ensure_host(&mut self, window_id: &str) -> Option<&mut PopupHost> {
        let parent = self.ensure_parent(window_id)?;
        if self.host.is_none() {
            let mut host = PopupHost::for_window(parent);
            Self::bind_host_waker(&mut host, self.waker.as_ref(), &self.wake_epoch);
            self.host = Some(host);
        }
        self.host.as_mut()
    }

    pub(super) fn run_effects(&mut self, window_id: &str, effects: Effects<FloatingEffect>) -> ExecOutcome {
        let mut out = ExecOutcome::default();
        let mut queue: Vec<FloatingEffect> = effects.into_iter().collect();
        let mut idx = 0;
        while idx < queue.len() {
            let effect = std::mem::replace(&mut queue[idx], FloatingEffect::RequestParentRedraw);
            idx += 1;
            match effect {
                FloatingEffect::OpenPopup { attempt, placement, mut card } => {
                    let allow_bleed = self.allow_shadow_bleed_for(window_id);
                    let spec = build_spec(placement, card.zoom, allow_bleed);
                    let requested = spec.get_shadow_insets();
                    let requested_bits = requested.to_bits();
                    let mut open_scale = 1.0_f32;
                    let outcome = match self.ensure_host(window_id) {
                        Some(host) => {
                            host.set_system_dark(card.pal.dark);
                            host.set_srgb_blend(card.srgb_blend);
                            open_scale = sanitize_scale_factor(host.scale_factor());
                            card.requested_shadow_inset = requested;
                            card.shadow_inset_scale = open_scale;
                            host.open_stateful(&spec, move |_| card, popup_card_view)
                        }
                        None => PopupOutcome::FallbackInWindow(PopupFallbackReason::ParentNotAvailable),
                    };
                    if let PopupOutcome::Native(handle) = &outcome {
                        let id = handle.id();
                        self.opened_shadow_insets = Some((id, requested_bits));
                        self.applied_shadow_insets = Some((id, 0.0_f32.to_bits(), open_scale.to_bits()));
                        let _ = self.sync_shadow_inset(id, open_scale);
                    }
                    queue.extend(self.step(match outcome {
                        PopupOutcome::Native(handle) => FloatingEvent::OpenAccepted { attempt, popup_id: handle.id() },
                        PopupOutcome::FallbackInWindow(reason) => FloatingEvent::OpenDeclined { attempt, reason },
                    }));
                }
                FloatingEffect::UpdateCard { popup_id, mut card } => {
                    let requested = self
                        .opened_shadow_insets
                        .filter(|(oid, _)| *oid == popup_id)
                        .map_or(0.0, |(_, bits)| clean_shadow_inset(f32::from_bits(bits)));
                    let scale = self.recorded_popup_scale(popup_id);
                    let applied = if let Some(host) = self.host.as_mut() {
                        host.set_system_dark(card.pal.dark);
                        host.set_srgb_blend(card.srgb_blend);
                        let inset = clean_shadow_inset(host.effective_shadow_insets(popup_id));
                        card.requested_shadow_inset = requested;
                        card.shadow_inset = inset;
                        card.shadow_inset_scale = scale;
                        host.update_popup_state::<PopupCardState>(popup_id, move |st| {
                            *st = card;
                        })
                        .then_some((popup_id, inset.to_bits(), scale.to_bits()))
                    } else {
                        None
                    };
                    if let Some(key) = applied {
                        self.applied_shadow_insets = Some(key);
                    }
                }
                FloatingEffect::Reposition { attempt, popup_id, placement } => {
                    match self.host.as_mut().map(|h| h.reposition(popup_id, placement)) {
                        Some(Ok(_)) => {
                            let scale = self.recorded_popup_scale(popup_id);
                            let _ = self.sync_shadow_inset(popup_id, scale);
                        }
                        None => {}
                        Some(Err(PopupFallbackReason::ParentPopupNotMapped)) => {
                            queue.extend(self.step(FloatingEvent::RepositionNotMapped { attempt, popup_id }));
                        }
                        Some(Err(_)) => {
                            queue.extend(self.step(FloatingEvent::RepositionRejected { attempt, popup_id }));
                        }
                    }
                }
                FloatingEffect::DismissPopup(popup_id) => {
                    self.clear_shadow_inset(popup_id);
                    if let Some(host) = self.host.as_mut() {
                        host.dismiss(popup_id, PopupDismissReason::Programmatic);
                    }
                }
                FloatingEffect::RequestParentRedraw => out.redraw_parent = true,
                FloatingEffect::RestHoveredTab(tab) => out.rest_tab = Some(tab),
            }
        }
        out
    }

    pub(super) fn drain_notifications(&mut self, window_id: &str) -> ExecOutcome {
        let mut out = ExecOutcome::default();
        let Some(host) = self.host.as_mut() else {
            return out;
        };
        let notes = host.poll_events();
        let _ = host.drain_actions();
        let _ = host.take_parent_focus_restore();
        let mut observed_scale: Option<(PopupId, f32)> = None;
        for note in notes {
            let effects = match note {
                PopupNotification::Placed { id, scale_factor, .. } => {
                    observed_scale = Some((id, sanitize_scale_factor(scale_factor)));
                    self.step(FloatingEvent::Placed { popup_id: id })
                }
                PopupNotification::Repositioned { id, scale_factor, .. } => {
                    observed_scale = Some((id, sanitize_scale_factor(scale_factor)));
                    Effects::none()
                }
                PopupNotification::RepositionUnsupported { id } => match &self.state {
                    FloatingState::Native(native) if native.popup_id == id => {
                        let attempt = native.attempt;
                        self.step(FloatingEvent::RepositionRejected { attempt, popup_id: id })
                    }
                    _ => Effects::none(),
                },
                PopupNotification::FallbackRequired { id, reason } => {
                    self.clear_shadow_inset(id);
                    self.step(FloatingEvent::SurfaceFallback { popup_id: id, reason })
                }
                PopupNotification::Dismissed { id, reason } => {
                    self.clear_shadow_inset(id);
                    self.step(FloatingEvent::HostDismissed { popup_id: id, reason })
                }
                _ => Effects::none(),
            };
            if !effects.is_empty() {
                out.merge(self.run_effects(window_id, effects));
            }
        }
        if let Some(id) = self.live_popup_id() {
            let scale = observed_scale
                .filter(|(nid, _)| *nid == id)
                .map_or_else(|| self.recorded_popup_scale(id), |(_, s)| s);
            if self.sync_shadow_inset(id, scale) {
                self.nudge_wake();
            }
        }
        out
    }

    pub(super) fn flush_staged(&mut self, window_id: &str, defer_dismiss: bool) -> ExecOutcome {
        let mut out = ExecOutcome::default();
        let effects = match std::mem::take(&mut self.staged) {
            StagedState::Idle if !defer_dismiss && self.state.is_closing() => self.flush_closing(),
            StagedState::Idle => return out,
            StagedState::DirtyDismiss if defer_dismiss => self.begin_close(),
            StagedState::DirtyDismiss => self.dismiss_floating(),
            StagedState::Dirty(desired) => {
                let allow_bleed = self.allow_shadow_bleed_for(window_id);
                let want_bits = requested_shadow_insets(desired.card.zoom, allow_bleed).to_bits();
                if let Some(id) = self.live_popup_id()
                    && self.opened_shadow_insets.is_some_and(|(oid, bits)| oid == id && bits != want_bits)
                {
                    let dismiss = self.dismiss_floating();
                    if !dismiss.is_empty() {
                        out.merge(self.run_effects(window_id, dismiss));
                    }
                }
                let scale = sanitize_scale_factor(desired.window_scale);
                if let Some(host) = self.ensure_host(window_id) {
                    host.set_scale_factor(scale);
                    host.set_system_dark(desired.card.pal.dark);
                    host.set_srgb_blend(desired.card.srgb_blend);
                }
                if let Some(id) = self.live_popup_id() {
                    let _ = self.sync_shadow_inset(id, scale);
                }
                self.step(FloatingEvent::SyncTarget(Some(&desired)))
            }
        };
        out.merge(self.run_effects(window_id, effects));
        out.merge(self.drain_notifications(window_id));
        out
    }

    pub(super) fn close_parent(&mut self) {
        self.parent_release.set(ParentRelease::Live);
        self.staged = StagedState::Idle;
        self.deferred_parent = DeferredParentReaction::None;
        self.allow_shadow_bleed = None;
        self.opened_shadow_insets = None;
        self.applied_shadow_insets = None;
        let _ = self.dismiss_floating();
        if let Some(host) = self.host.as_mut() {
            host.handle_parent_closed();
            let _ = host.take_notifications();
            let _ = host.drain_actions();
        }
        self.parent = None;
    }

    #[cfg(feature = "perf-monitor")]
    pub(super) fn estimated_bytes(&self) -> usize {
        let host_bytes = match &self.host {
            None => 0,
            Some(host) if host.has_live_popups() => LIVE_POPUP_RUNTIME_ESTIMATE_BYTES,
            Some(_) => IDLE_POPUP_HOST_ESTIMATE_BYTES,
        };
        host_bytes
            .saturating_add(self.state.heap_bytes())
            .saturating_add(self.staged.heap_bytes())
    }
}
