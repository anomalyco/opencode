//! Per-window `PopupHost` bridge and lifecycle hooks for the session-tab hover preview card.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::sync::Arc;

    use opencode_ui::palette::Pal;
    use rune::{Cx, Tx, Waker};

    use super::super::card::CardContent;
    use super::super::host::TabPreviewHost;
    use super::super::preview::clear_preview;

    #[derive(Default)]
    pub struct TabPreviewPopup;

    pub fn setup_waker(_: &dyn TabPreviewHost, _: Waker) {}

    #[inline]
    pub fn wake_epoch(_: &dyn TabPreviewHost) -> u64 {
        0
    }

    #[cfg(feature = "perf-monitor")]
    #[inline]
    pub fn estimated_bytes(_: &dyn TabPreviewHost) -> usize {
        0
    }

    pub fn trim_idle(_: &dyn TabPreviewHost) {}

    pub fn on_visibility(host: &mut dyn TabPreviewHost, shown: bool, tx: &mut Tx) {
        if !shown {
            clear_preview(host, tx);
        }
    }

    pub fn on_close(_: &dyn TabPreviewHost) {}

    pub(in super::super) fn sync_previewed(
        _: &dyn TabPreviewHost,
        _: Option<(&str, &str)>,
        _: &mut Tx,
    ) {
    }

    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn try_stage_native<H: 'static>(
        _: &dyn TabPreviewHost,
        _: &str,
        _: &str,
        _: bool,
        _: &CardContent,
        _: &Arc<Pal>,
        _: &mut Cx<H>,
    ) -> bool {
        false
    }

    pub(in super::super) fn stage_none(_: &dyn TabPreviewHost) {}

    pub(in super::super) fn poll(
        _: &dyn TabPreviewHost,
        _: f64,
        _: &mut Tx,
    ) -> (bool, Option<String>) {
        (false, None)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::Arc;

    use opencode_ui::palette::Pal;
    use rune::popup::{PopupHost, sanitize_scale_factor};
    use rune::{Cx, Tx, WakeKey, Waker, WindowHandle};

    use super::super::card::CardContent;
    use super::super::host::TabPreviewHost;
    use super::super::machine::{
        DeferredParentReaction, DesiredNativePopup, PopupCardState, RetryWake, RetryWakeEffect,
        StagedState, build_placement, step_retry_wake,
    };
    use super::super::popup_host::{ParentRelease, PopupInner};
    use super::super::preview::{clear_preview, clear_preview_on_blur};

    const POPUP_RETRY_WAKE_KEY: WakeKey = WakeKey::new(0x7461_6270_706f_7072);

    #[derive(Clone)]
    pub struct PopupBridge {
        inner: Rc<RefCell<PopupInner>>,
        wake_epoch: Rc<Cell<u64>>,
        parent_release: Rc<Cell<ParentRelease>>,
    }

    impl Default for PopupBridge {
        fn default() -> Self {
            Self::new()
        }
    }

    impl PopupBridge {
        pub fn new() -> Self {
            let wake_epoch = Rc::new(Cell::new(0));
            let parent_release = Rc::new(Cell::new(ParentRelease::Live));
            let inner = PopupInner {
                wake_epoch: Rc::clone(&wake_epoch),
                parent_release: Rc::clone(&parent_release),
                ..PopupInner::default()
            };
            Self {
                inner: Rc::new(RefCell::new(inner)),
                wake_epoch,
                parent_release,
            }
        }

        pub fn on_window(&self, handle: &WindowHandle) {
            self.parent_release.set(ParentRelease::Live);
            if let Ok(mut guard) = self.inner.try_borrow_mut() {
                let inner = &mut *guard;
                inner.parent = Some(handle.clone());
                inner.allow_shadow_bleed = None;
                if let Some(host) = inner.host.as_mut() {
                    host.bind_window(handle.clone());
                    PopupInner::bind_host_waker(host, inner.waker.as_ref(), &inner.wake_epoch);
                }
            }
        }

        pub fn on_window_released(&self) {
            match self.inner.try_borrow_mut() {
                Ok(mut guard) => guard.close_parent(),
                Err(_) => {
                    self.parent_release.set(ParentRelease::Pending);
                    self.wake_epoch.set(self.wake_epoch.get().wrapping_add(1));
                }
            }
        }
    }

    #[derive(Default)]
    pub struct TabPreviewPopup {
        bridge: PopupBridge,
    }

    impl TabPreviewPopup {
        /// Replaces the popup bridge installed for this window's preview slot.
        pub fn set_bridge(&mut self, bridge: PopupBridge) {
            self.bridge = bridge;
        }
    }

    pub fn setup_waker(host: &dyn TabPreviewHost, waker: Waker) {
        let Some(slot) = host.try_popup_untracked() else {
            return;
        };
        let mut guard = slot.bridge.inner.borrow_mut();
        let inner = &mut *guard;
        inner.waker = Some(waker.clone());
        if let Some(popup_host) = inner.host.as_mut() {
            PopupInner::bind_host_waker(popup_host, Some(&waker), &inner.wake_epoch);
        }
    }

    #[inline]
    pub fn wake_epoch(host: &dyn TabPreviewHost) -> u64 {
        host.try_popup_untracked()
            .map_or(0, |slot| slot.bridge.wake_epoch.get())
    }

    #[cfg(feature = "perf-monitor")]
    #[inline]
    pub fn estimated_bytes(host: &dyn TabPreviewHost) -> usize {
        let popup = host
            .try_popup_untracked()
            .and_then(|slot| {
                slot.bridge
                    .inner
                    .try_borrow()
                    .ok()
                    .map(|i| i.estimated_bytes())
            })
            .unwrap_or(0);
        popup.saturating_add(host.preview_untracked().measure_cache_bytes())
    }

    pub fn trim_idle(host: &dyn TabPreviewHost) {
        let clear_cache = match host.try_popup_untracked() {
            None => true,
            Some(slot) => {
                let Ok(mut guard) = slot.bridge.inner.try_borrow_mut() else {
                    return;
                };
                let inner = &mut *guard;
                if inner.flush_pending_release() {
                    inner.host = None;
                    true
                } else if inner.state.is_closed()
                    && matches!(inner.staged, StagedState::Idle)
                    && !inner.deferred_parent.is_pending()
                {
                    if inner.host.as_ref().is_some_and(|h| !h.has_live_popups()) {
                        inner.host = None;
                    }
                    true
                } else {
                    false
                }
            }
        };
        if clear_cache {
            host.preview_untracked().clear_measure_cache();
        }
    }

    fn dismiss_now(host: &dyn TabPreviewHost, tx: &mut Tx) {
        let Some(slot) = host.try_popup_untracked() else {
            return;
        };
        let mut guard = slot.bridge.inner.borrow_mut();
        let inner = &mut *guard;
        if inner.flush_pending_release() {
            if step_retry_wake(&mut inner.retry_wake, None) == RetryWakeEffect::Cancel {
                tx.cancel_wake(POPUP_RETRY_WAKE_KEY);
            }
            return;
        }
        inner.staged = StagedState::Idle;
        inner.deferred_parent = DeferredParentReaction::None;
        let effects = inner.dismiss_floating();
        if !effects.is_empty() {
            let _ = inner.run_effects(host, effects);
            let _ = inner.drain_notifications(host);
        }
        if inner.state.is_closed()
            && inner.host.as_ref().is_none_or(|h| !h.has_live_popups())
            && step_retry_wake(&mut inner.retry_wake, None) == RetryWakeEffect::Cancel
        {
            tx.cancel_wake(POPUP_RETRY_WAKE_KEY);
        }
    }

    pub(in super::super) fn sync_previewed(
        host: &dyn TabPreviewHost,
        active: Option<(&str, &str)>,
        tx: &mut Tx,
    ) {
        let Some(slot) = host.try_popup_untracked() else {
            return;
        };
        let mut guard = slot.bridge.inner.borrow_mut();
        let inner = &mut *guard;
        if inner.flush_pending_release() {
            if step_retry_wake(&mut inner.retry_wake, None) == RetryWakeEffect::Cancel {
                tx.cancel_wake(POPUP_RETRY_WAKE_KEY);
            }
            return;
        }
        if active.is_none() {
            inner.staged = StagedState::Idle;
            inner.deferred_parent = DeferredParentReaction::None;
        } else if let StagedState::Dirty(d) = &inner.staged
            && Some((d.tab.as_str(), d.anchor.as_str())) != active
        {
            inner.staged = StagedState::Idle;
        }
        let was_closing = inner.state.is_closing();
        let effects = inner.sync_previewed_state(active);
        if !effects.is_empty() {
            let _ = inner.run_effects(host, effects);
            let _ = inner.drain_notifications(host);
        }
        if active.is_none() && inner.state.is_closing() {
            if !was_closing {
                inner.nudge_wake();
            }
            tx.wake_after(std::time::Duration::ZERO);
        }
        if inner.state.is_closed()
            && inner.host.as_ref().is_none_or(|h| !h.has_live_popups())
            && step_retry_wake(&mut inner.retry_wake, None) == RetryWakeEffect::Cancel
        {
            tx.cancel_wake(POPUP_RETRY_WAKE_KEY);
        }
    }

    pub fn on_window_focus(host: &mut dyn TabPreviewHost, focused: bool, tx: &mut Tx) {
        if !focused {
            clear_preview_on_blur(host, tx);
        }
        let host: &dyn TabPreviewHost = host;
        let Some(slot) = host.try_popup_untracked() else {
            return;
        };
        let mut guard = slot.bridge.inner.borrow_mut();
        let inner = &mut *guard;
        if inner.flush_pending_release() {
            if step_retry_wake(&mut inner.retry_wake, None) == RetryWakeEffect::Cancel {
                tx.cancel_wake(POPUP_RETRY_WAKE_KEY);
            }
            return;
        }
        if !focused {
            inner.staged = StagedState::Idle;
            inner.deferred_parent = DeferredParentReaction::None;
            let effects = inner.dismiss_floating();
            if !effects.is_empty() {
                let _ = inner.run_effects(host, effects);
            }
        }
        if let Some(popup_host) = inner.host.as_mut() {
            popup_host.handle_parent_focus_changed(focused);
            let _ = popup_host.take_notifications();
        }
        if !focused && step_retry_wake(&mut inner.retry_wake, None) == RetryWakeEffect::Cancel {
            tx.cancel_wake(POPUP_RETRY_WAKE_KEY);
        }
    }

    pub fn on_visibility(host: &mut dyn TabPreviewHost, shown: bool, tx: &mut Tx) {
        if !shown {
            clear_preview(host, tx);
            dismiss_now(host, tx);
        }
    }

    pub fn on_close(host: &dyn TabPreviewHost) {
        host.preview_untracked().clear_measure_cache();
        let Some(slot) = host.try_popup_untracked() else {
            return;
        };
        slot.bridge.on_window_released();
    }

    pub(in super::super) fn stage_none(host: &dyn TabPreviewHost) {
        let Some(slot) = host.try_popup_untracked() else {
            return;
        };
        let mut guard = slot.bridge.inner.borrow_mut();
        let inner = &mut *guard;
        if inner.flush_pending_release() {
            return;
        }
        let has_live =
            !inner.state.is_closed() || inner.host.as_ref().is_some_and(PopupHost::has_live_popups);
        if has_live {
            inner.staged = StagedState::DirtyDismiss;
            inner.nudge_wake();
        } else {
            inner.staged = StagedState::Idle;
        }
    }

    struct StageReq<'a> {
        tab: &'a str,
        anchor: &'a str,
        vertical: bool,
        content: &'a CardContent,
        pal: &'a Arc<Pal>,
    }

    struct StageCx<'a> {
        system_text_scale: &'a dyn Fn() -> f32,
        env_scale: &'a dyn Fn() -> f32,
        window_layout: &'a dyn Fn(&str) -> Option<[f32; 4]>,
        window_size: &'a dyn Fn() -> (f32, f32),
    }

    #[inline(never)]
    fn try_stage_native_in(host: &dyn TabPreviewHost, req: StageReq<'_>, cx: &StageCx<'_>) -> bool {
        if !host.wants_native_popup() {
            host.preview_untracked().clear_measure_cache();
            stage_none(host);
            return false;
        }
        let Some(slot) = host.try_popup_untracked() else {
            host.preview_untracked().clear_measure_cache();
            return false;
        };
        let zoom = host
            .effective_zoom_for((cx.system_text_scale)())
            .clamp(0.25, 4.0);
        let window_scale = sanitize_scale_factor((cx.env_scale)() / zoom);
        // Read-only eligibility check during render: never construct `PopupHost`, attach native
        // parent handles, or mutate `set_scale_factor` inside `view`.
        let eligible = {
            let inner = slot.bridge.inner.borrow();
            slot.bridge.parent_release.get() == ParentRelease::Live
                && !inner.state.is_fallback_for(req.tab, req.anchor)
                && inner.has_parent_candidate(host)
                && inner
                    .host
                    .as_ref()
                    .is_none_or(PopupHost::is_native_supported)
        };
        if !eligible {
            host.preview_untracked().clear_measure_cache();
            stage_none(host);
            return false;
        }
        let Some(anchor_view) = (cx.window_layout)(req.anchor) else {
            stage_none(host);
            return true;
        };
        let dir = host.ui_direction();
        let card_view_size = host.preview_untracked().measure_card(req.content, dir);
        let win_view_size = (cx.window_size)();
        let Some(placement) = build_placement(
            anchor_view,
            card_view_size,
            win_view_size,
            zoom,
            req.vertical,
            dir,
        ) else {
            stage_none(host);
            return true;
        };
        let desired = DesiredNativePopup {
            tab: req.tab.to_owned(),
            anchor: req.anchor.to_owned(),
            placement,
            window_scale,
            card: PopupCardState {
                content: req.content.clone(),
                pal: Arc::clone(req.pal),
                srgb_blend: rune::theme::blends_srgb(),
                zoom,
                dir,
                requested_shadow_inset: 0.0,
                shadow_inset: 0.0,
                shadow_inset_scale: window_scale,
            },
        };
        let mut guard = slot.bridge.inner.borrow_mut();
        let inner = &mut *guard;
        if inner.state.matches_desired(&desired) {
            inner.staged = StagedState::Idle;
            return true;
        }
        inner.staged = StagedState::Dirty(Box::new(desired));
        inner.nudge_wake();
        true
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn try_stage_native<H: 'static>(
        host: &dyn TabPreviewHost,
        tab: &str,
        anchor: &str,
        vertical: bool,
        content: &CardContent,
        pal: &Arc<Pal>,
        cx: &mut Cx<H>,
    ) -> bool {
        let cx: &Cx<H> = cx;
        try_stage_native_in(
            host,
            StageReq {
                tab,
                anchor,
                vertical,
                content,
                pal,
            },
            &StageCx {
                system_text_scale: &|| cx.system_text_scale(),
                env_scale: &|| cx.env().scale,
                window_layout: &|key| cx.window_layout(key),
                window_size: &|| cx.window_size(),
            },
        )
    }

    pub fn on_frame_drawn(host: &dyn TabPreviewHost) {
        let Some(slot) = host.try_popup_untracked() else {
            return;
        };
        let Ok(mut guard) = slot.bridge.inner.try_borrow_mut() else {
            return;
        };
        let inner = &mut *guard;
        if inner.flush_pending_release()
            || (matches!(inner.staged, StagedState::Idle) && !inner.state.is_closing())
        {
            return;
        }
        let out = inner.flush_staged(host, false);
        let _ = inner.flush_pending_release();
        inner
            .deferred_parent
            .record(out.redraw_parent, out.rest_tab);
        let needs_retry = inner
            .host
            .as_ref()
            .is_some_and(PopupHost::has_retryable_frames);
        if inner.deferred_parent.is_pending() || needs_retry {
            inner.nudge_wake();
        }
    }

    pub(in super::super) fn poll(
        host: &dyn TabPreviewHost,
        now: f64,
        tx: &mut Tx,
    ) -> (bool, Option<String>) {
        if !host.wants_native_popup() {
            dismiss_now(host, tx);
            return (false, None);
        }
        let Some(slot) = host.try_popup_untracked() else {
            return (false, None);
        };
        let bridge = slot.bridge.clone();
        let mut guard = bridge.inner.borrow_mut();
        let inner = &mut *guard;
        if inner.flush_pending_release() {
            if step_retry_wake(&mut inner.retry_wake, None) == RetryWakeEffect::Cancel {
                tx.cancel_wake(POPUP_RETRY_WAKE_KEY);
            }
            return (false, None);
        }
        let has_work = !matches!(inner.staged, StagedState::Idle)
            || inner.deferred_parent.is_pending()
            || !inner.state.is_closed()
            || inner.retry_wake == RetryWake::Armed
            || inner.host.as_ref().is_some_and(PopupHost::has_live_popups);
        if !has_work {
            return (false, None);
        }
        let (mut redraw, mut rest_tab) = match std::mem::take(&mut inner.deferred_parent) {
            DeferredParentReaction::None => (false, None),
            DeferredParentReaction::Redraw => (true, None),
            DeferredParentReaction::RestTab { tab, redraw } => (redraw, Some(tab)),
        };
        let defer_dismiss = tx.input_waiting();
        let staged_out = inner.flush_staged(host, defer_dismiss);
        let drained_out = inner.drain_notifications(host);
        let _ = inner.flush_pending_release();
        if defer_dismiss && inner.state.is_closing() {
            tx.wake_after(std::time::Duration::ZERO);
        }
        redraw |= staged_out.redraw_parent || drained_out.redraw_parent;
        if let Some(tab) = drained_out.rest_tab.or(staged_out.rest_tab) {
            rest_tab = Some(tab);
        }
        let deadline = inner
            .host
            .as_mut()
            .and_then(|host| host.next_retry_deadline(now));
        match step_retry_wake(&mut inner.retry_wake, deadline) {
            RetryWakeEffect::None => {}
            RetryWakeEffect::WakeAt(due) => tx.wake_at_key(POPUP_RETRY_WAKE_KEY, due),
            RetryWakeEffect::Cancel => tx.cancel_wake(POPUP_RETRY_WAKE_KEY),
        }
        (redraw, rest_tab)
    }
}

#[cfg(feature = "perf-monitor")]
pub use imp::estimated_bytes;
#[cfg(not(target_arch = "wasm32"))]
pub use imp::{PopupBridge, on_frame_drawn, on_window_focus};
pub use imp::{TabPreviewPopup, on_close, on_visibility, setup_waker, trim_idle, wake_epoch};
pub(super) use imp::{poll, stage_none, sync_previewed, try_stage_native};
