//! Per-window `PopupHost` owner and effect executor for the native floating session-tab hover
//! preview card.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use rune::machine::{Effects, Seq};
use rune::popup::{
    PopupDismissReason, PopupFallbackReason, PopupHost, PopupNotification, PopupOutcome,
};
use rune::{Waker, WindowHandle};

use super::machine::{
    DeferredParentReaction, FloatingEffect, FloatingEvent, FloatingState, PopupCardState,
    RetryWake, StagedState, build_spec, popup_card_view, step_floating,
};

const LIVE_POPUP_RUNTIME_ESTIMATE_BYTES: usize = 16 * 1024;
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
}

pub(super) struct ExecOutcome {
    pub(super) redraw_parent: bool,
    pub(super) rest_tab: Option<String>,
}

impl PopupInner {
    pub(super) fn nudge_wake(&self) {
        self.wake_epoch.set(self.wake_epoch.get().wrapping_add(1));
        if let Some(w) = &self.waker {
            w();
        }
    }

    pub(super) fn dismiss_floating(&mut self) -> Effects<FloatingEffect> {
        step_floating(&mut self.seq, &mut self.state, FloatingEvent::Dismiss)
    }

    pub(super) fn sync_previewed_state(
        &mut self,
        active: Option<(&str, &str)>,
    ) -> Effects<FloatingEffect> {
        step_floating(
            &mut self.seq,
            &mut self.state,
            FloatingEvent::SyncPreviewed(active),
        )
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
        self.parent.is_some()
            || (!window_id.is_empty() && crate::windows::handle(window_id).is_some())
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

    pub(super) fn bind_host_waker(
        host: &mut PopupHost,
        waker: Option<&Waker>,
        epoch: &Rc<Cell<u64>>,
    ) {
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

    fn ensure_host(&mut self, window_id: &str) -> Option<&mut PopupHost> {
        let parent = self.ensure_parent(window_id)?;
        if self.host.is_none() {
            let mut host = PopupHost::for_window(parent);
            Self::bind_host_waker(&mut host, self.waker.as_ref(), &self.wake_epoch);
            self.host = Some(host);
        }
        self.host.as_mut()
    }

    pub(super) fn run_effects(
        &mut self,
        window_id: &str,
        effects: Effects<FloatingEffect>,
    ) -> ExecOutcome {
        let mut out = ExecOutcome {
            redraw_parent: false,
            rest_tab: None,
        };
        let mut queue: Vec<FloatingEffect> = effects.into_iter().collect();
        let mut idx = 0;
        while idx < queue.len() {
            let effect = std::mem::replace(&mut queue[idx], FloatingEffect::RequestParentRedraw);
            idx += 1;
            match effect {
                FloatingEffect::OpenPopup {
                    attempt,
                    placement,
                    card,
                } => {
                    let spec = build_spec(placement);
                    let outcome = match self.ensure_host(window_id) {
                        Some(host) => {
                            host.set_system_dark(card.pal.dark);
                            host.set_srgb_blend(card.srgb_blend);
                            host.open_stateful(&spec, move |_| card, popup_card_view)
                        }
                        None => {
                            PopupOutcome::FallbackInWindow(PopupFallbackReason::ParentNotAvailable)
                        }
                    };
                    let follow = match outcome {
                        PopupOutcome::Native(handle) => step_floating(
                            &mut self.seq,
                            &mut self.state,
                            FloatingEvent::OpenAccepted {
                                attempt,
                                popup_id: handle.id(),
                            },
                        ),
                        PopupOutcome::FallbackInWindow(reason) => step_floating(
                            &mut self.seq,
                            &mut self.state,
                            FloatingEvent::OpenDeclined { attempt, reason },
                        ),
                    };
                    queue.extend(follow);
                }
                FloatingEffect::UpdateCard { popup_id, card } => {
                    if let Some(host) = self.host.as_mut() {
                        host.set_system_dark(card.pal.dark);
                        host.set_srgb_blend(card.srgb_blend);
                        let _ = host.update_popup_state::<PopupCardState>(popup_id, move |st| {
                            *st = card;
                        });
                    }
                }
                FloatingEffect::Reposition {
                    attempt,
                    popup_id,
                    placement,
                } => {
                    let res = self
                        .host
                        .as_mut()
                        .map(|h| h.reposition(popup_id, placement));
                    match res {
                        Some(Ok(_)) | None => {}
                        Some(Err(PopupFallbackReason::ParentPopupNotMapped)) => {
                            queue.extend(step_floating(
                                &mut self.seq,
                                &mut self.state,
                                FloatingEvent::RepositionNotMapped { attempt, popup_id },
                            ));
                        }
                        Some(Err(_)) => {
                            queue.extend(step_floating(
                                &mut self.seq,
                                &mut self.state,
                                FloatingEvent::RepositionRejected { attempt, popup_id },
                            ));
                        }
                    }
                }
                FloatingEffect::DismissPopup(popup_id) => {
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
        let mut out = ExecOutcome {
            redraw_parent: false,
            rest_tab: None,
        };
        let Some(host) = self.host.as_mut() else {
            return out;
        };
        let notes = host.poll_events();
        let _ = host.drain_actions();
        let _ = host.take_parent_focus_restore();
        for note in notes {
            let effects = match note {
                PopupNotification::Placed { id, .. } => step_floating(
                    &mut self.seq,
                    &mut self.state,
                    FloatingEvent::Placed { popup_id: id },
                ),
                PopupNotification::RepositionUnsupported { id } => match &self.state {
                    FloatingState::Native {
                        attempt, popup_id, ..
                    } if *popup_id == id => {
                        let attempt = *attempt;
                        step_floating(
                            &mut self.seq,
                            &mut self.state,
                            FloatingEvent::RepositionRejected {
                                attempt,
                                popup_id: id,
                            },
                        )
                    }
                    _ => Effects::none(),
                },
                PopupNotification::FallbackRequired { id, reason } => step_floating(
                    &mut self.seq,
                    &mut self.state,
                    FloatingEvent::SurfaceFallback {
                        popup_id: id,
                        reason,
                    },
                ),
                PopupNotification::Dismissed { id, reason } => step_floating(
                    &mut self.seq,
                    &mut self.state,
                    FloatingEvent::HostDismissed {
                        popup_id: id,
                        reason,
                    },
                ),
                _ => Effects::none(),
            };
            if !effects.is_empty() {
                let step_out = self.run_effects(window_id, effects);
                out.redraw_parent |= step_out.redraw_parent;
                if step_out.rest_tab.is_some() {
                    out.rest_tab = step_out.rest_tab;
                }
            }
        }
        out
    }

    pub(super) fn flush_staged(&mut self, window_id: &str) -> ExecOutcome {
        let mut out = ExecOutcome {
            redraw_parent: false,
            rest_tab: None,
        };
        match std::mem::take(&mut self.staged) {
            StagedState::Idle => return out,
            StagedState::DirtyDismiss => {
                let effects = self.dismiss_floating();
                let step_out = self.run_effects(window_id, effects);
                out.redraw_parent |= step_out.redraw_parent;
                out.rest_tab = step_out.rest_tab;
            }
            StagedState::Dirty(desired) => {
                if let Some(host) = self.ensure_host(window_id) {
                    host.set_scale_factor(desired.window_scale);
                    host.set_system_dark(desired.card.pal.dark);
                    host.set_srgb_blend(desired.card.srgb_blend);
                }
                let effects = step_floating(
                    &mut self.seq,
                    &mut self.state,
                    FloatingEvent::SyncTarget(Some(&desired)),
                );
                let step_out = self.run_effects(window_id, effects);
                out.redraw_parent |= step_out.redraw_parent;
                out.rest_tab = step_out.rest_tab;
            }
        }
        let drained = self.drain_notifications(window_id);
        out.redraw_parent |= drained.redraw_parent;
        if drained.rest_tab.is_some() {
            out.rest_tab = drained.rest_tab;
        }
        out
    }

    pub(super) fn close_parent(&mut self) {
        self.parent_release.set(ParentRelease::Live);
        self.staged = StagedState::Idle;
        self.deferred_parent = DeferredParentReaction::None;
        let _ = self.dismiss_floating();
        if let Some(host) = self.host.as_mut() {
            host.handle_parent_closed();
            let _ = host.take_notifications();
            let _ = host.drain_actions();
        }
        self.parent = None;
    }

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
