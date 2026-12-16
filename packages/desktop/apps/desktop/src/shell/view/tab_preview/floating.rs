//! Per-window `PopupHost` bridge and lifecycle hooks for the session-tab hover preview card.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::sync::Arc;

    use opencode_kernel::Slot;
    use opencode_ui::palette::Pal;
    use rune::{Cx, Tx};

    use super::super::card::CardContent;
    use crate::App;

    #[derive(Default)]
    pub(in super::super) struct TabPreviewPopup;

    pub(in super::super) static TAB_PREVIEW_POPUP: Slot<TabPreviewPopup> = Slot::new();

    #[derive(Clone, Default)]
    pub(in super::super) struct PopupBridge;

    pub(in super::super) fn setup_waker(_: &mut App, _: rune::Waker) {}

    #[inline]
    pub(crate) fn wake_epoch(_: &App) -> u64 {
        0
    }

    #[cfg(feature = "perf-monitor")]
    #[inline]
    pub(crate) fn estimated_bytes(_: &App) -> usize {
        0
    }

    pub(crate) fn trim_idle(_: &App) {}

    pub(crate) fn on_visibility(s: &mut App, shown: bool, tx: &mut Tx) {
        if !shown {
            s.clear_preview(tx);
        }
    }

    pub(in super::super) fn on_close(_: &mut App) {}

    #[inline]
    pub(in super::super) fn bridge_of(_: &App) -> PopupBridge {
        PopupBridge
    }

    pub(in super::super) fn dismiss_from_scroll(_: &PopupBridge) {}
    pub(in super::super) fn sync_previewed(_: &App, _: Option<(&str, &str)>, _: &mut Tx) {}

    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn try_stage_native(
        _: &App,
        _: &str,
        _: &str,
        _: bool,
        _: &CardContent,
        _: &Arc<Pal>,
        _: &mut Cx<App>,
    ) -> bool {
        false
    }

    pub(in super::super) fn stage_none(_: &App) {}

    pub(in super::super) fn poll(_: &mut App, _: f64, _: &mut Tx) -> (bool, Option<String>) {
        (false, None)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::Arc;

    use opencode_kernel::Slot;
    use opencode_ui::palette::Pal;
    use rune::popup::{PopupHost, sanitize_scale_factor};
    use rune::{Cx, Tx, WakeKey, Waker, WindowHandle};

    use super::super::card::CardContent;
    use super::super::host::{ParentRelease, PopupInner};
    use super::super::machine::{
        DeferredParentReaction, DesiredNativePopup, PopupCardState, RetryWake, RetryWakeEffect,
        StagedState, build_placement, measure_card_view_size, step_retry_wake,
    };
    use super::super::wants_native_popup;
    use crate::App;

    const POPUP_RETRY_WAKE_KEY: WakeKey = WakeKey::new(0x7461_6270_706f_7072);

    #[derive(Clone)]
    pub(crate) struct PopupBridge {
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
        pub(crate) fn new() -> Self {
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

        pub(crate) fn on_window(&self, handle: &WindowHandle) {
            self.parent_release.set(ParentRelease::Live);
            if let Ok(mut guard) = self.inner.try_borrow_mut() {
                let inner = &mut *guard;
                inner.parent = Some(handle.clone());
                if let Some(host) = inner.host.as_mut() {
                    host.bind_window(handle.clone());
                    PopupInner::bind_host_waker(host, inner.waker.as_ref(), &inner.wake_epoch);
                }
            }
        }

        pub(crate) fn on_window_released(&self) {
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
    pub(in super::super) struct TabPreviewPopup {
        bridge: PopupBridge,
    }

    pub(in super::super) static TAB_PREVIEW_POPUP: Slot<TabPreviewPopup> = Slot::new();

    pub(crate) fn install(app: &mut App, bridge: PopupBridge) {
        app.kernel.slots.get_or_default(&TAB_PREVIEW_POPUP).bridge = bridge;
    }

    pub(in super::super) fn setup_waker(app: &mut App, waker: Waker) {
        let bridge = bridge_of(app);
        let mut guard = bridge.inner.borrow_mut();
        let inner = &mut *guard;
        inner.waker = Some(waker.clone());
        if let Some(host) = inner.host.as_mut() {
            PopupInner::bind_host_waker(host, Some(&waker), &inner.wake_epoch);
        }
    }

    #[inline]
    pub(crate) fn wake_epoch(app: &App) -> u64 {
        app.kernel
            .slots
            .try_untracked(&TAB_PREVIEW_POPUP)
            .map_or(0, |slot| slot.bridge.wake_epoch.get())
    }

    #[cfg(feature = "perf-monitor")]
    #[inline]
    pub(crate) fn estimated_bytes(app: &App) -> usize {
        app.kernel
            .slots
            .try_untracked(&TAB_PREVIEW_POPUP)
            .and_then(|slot| {
                slot.bridge
                    .inner
                    .try_borrow()
                    .ok()
                    .map(|i| i.estimated_bytes())
            })
            .unwrap_or(0)
    }

    pub(crate) fn trim_idle(app: &App) {
        let Some(slot) = app.kernel.slots.try_untracked(&TAB_PREVIEW_POPUP) else {
            return;
        };
        let Ok(mut guard) = slot.bridge.inner.try_borrow_mut() else {
            return;
        };
        let inner = &mut *guard;
        if inner.flush_pending_release() {
            inner.host = None;
            return;
        }
        if inner.state.is_closed()
            && matches!(inner.staged, StagedState::Idle)
            && !inner.deferred_parent.is_pending()
            && inner.host.as_ref().is_some_and(|h| !h.has_live_popups())
        {
            inner.host = None;
        }
    }

    #[inline]
    pub(in super::super) fn bridge_of(app: &App) -> PopupBridge {
        app.kernel
            .slots
            .untracked(&TAB_PREVIEW_POPUP)
            .bridge
            .clone()
    }

    pub(in super::super) fn dismiss_from_scroll(bridge: &PopupBridge) {
        let Ok(mut guard) = bridge.inner.try_borrow_mut() else {
            return;
        };
        let inner = &mut *guard;
        if inner.flush_pending_release() {
            return;
        }
        let had_open = !inner.state.is_closed()
            || matches!(inner.staged, StagedState::Dirty(_))
            || inner.host.as_ref().is_some_and(PopupHost::has_live_popups);
        if !had_open {
            return;
        }
        inner.staged = StagedState::Idle;
        let effects = inner.dismiss_floating();
        let _ = inner.run_effects("", effects);
        let _ = inner.drain_notifications("");
        inner.nudge_wake();
    }

    fn dismiss_now(app: &App, tx: &mut Tx) {
        let Some(slot) = app.kernel.slots.try_untracked(&TAB_PREVIEW_POPUP) else {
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
            let win_id = &rune::Tracked::untracked(&app.window).id;
            let _ = inner.run_effects(win_id, effects);
            let _ = inner.drain_notifications(win_id);
        }
        if inner.state.is_closed()
            && inner.host.as_ref().is_none_or(|h| !h.has_live_popups())
            && step_retry_wake(&mut inner.retry_wake, None) == RetryWakeEffect::Cancel
        {
            tx.cancel_wake(POPUP_RETRY_WAKE_KEY);
        }
    }

    pub(in super::super) fn sync_previewed(app: &App, active: Option<(&str, &str)>, tx: &mut Tx) {
        let Some(slot) = app.kernel.slots.try_untracked(&TAB_PREVIEW_POPUP) else {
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
            let win_id = &rune::Tracked::untracked(&app.window).id;
            let _ = inner.run_effects(win_id, effects);
            let _ = inner.drain_notifications(win_id);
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

    pub(crate) fn on_window_focus(app: &mut App, focused: bool, tx: &mut Tx) {
        if !focused {
            app.clear_preview(tx);
        }
        let Some(slot) = app.kernel.slots.try_untracked(&TAB_PREVIEW_POPUP) else {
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
                let win_id = &rune::Tracked::untracked(&app.window).id;
                let _ = inner.run_effects(win_id, effects);
            }
        }
        if let Some(host) = inner.host.as_mut() {
            host.handle_parent_focus_changed(focused);
            let _ = host.take_notifications();
        }
        if !focused && step_retry_wake(&mut inner.retry_wake, None) == RetryWakeEffect::Cancel {
            tx.cancel_wake(POPUP_RETRY_WAKE_KEY);
        }
    }

    pub(crate) fn on_visibility(app: &mut App, shown: bool, tx: &mut Tx) {
        if !shown {
            app.clear_preview(tx);
            dismiss_now(app, tx);
        }
    }

    pub(in super::super) fn on_close(app: &mut App) {
        let Some(slot) = app.kernel.slots.try_untracked(&TAB_PREVIEW_POPUP) else {
            return;
        };
        slot.bridge.on_window_released();
    }

    pub(in super::super) fn stage_none(app: &App) {
        let Some(slot) = app.kernel.slots.try_untracked(&TAB_PREVIEW_POPUP) else {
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

    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn try_stage_native(
        app: &App,
        tab: &str,
        anchor: &str,
        vertical: bool,
        content: &CardContent,
        pal: &Arc<Pal>,
        cx: &mut Cx<App>,
    ) -> bool {
        if !wants_native_popup(app) {
            stage_none(app);
            return false;
        }
        let Some(slot) = app.kernel.slots.try_untracked(&TAB_PREVIEW_POPUP) else {
            return false;
        };
        let zoom = app.effective_zoom_for(cx.system_text_scale()).clamp(0.25, 4.0);
        let window_scale = sanitize_scale_factor(cx.env().scale / zoom);
        let win_id = &rune::Tracked::untracked(&app.window).id;
        // Read-only eligibility check during render: never construct `PopupHost`, attach native
        // parent handles, or mutate `set_scale_factor` inside `view`.
        let eligible = {
            let inner = slot.bridge.inner.borrow();
            slot.bridge.parent_release.get() == ParentRelease::Live
                && !inner.state.is_fallback_for(tab, anchor)
                && inner.has_parent_candidate(win_id)
                && inner
                    .host
                    .as_ref()
                    .is_none_or(PopupHost::is_native_supported)
        };
        if !eligible {
            stage_none(app);
            return false;
        }
        let Some(anchor_view) = cx.window_layout(anchor) else {
            stage_none(app);
            return true;
        };
        let dir = crate::view::ui_direction();
        let card_view_size = measure_card_view_size(content, dir);
        let win_view_size = cx.window_size();
        let Some(placement) = build_placement(
            anchor_view,
            card_view_size,
            win_view_size,
            zoom,
            vertical,
            dir,
        ) else {
            stage_none(app);
            return true;
        };
        let desired = DesiredNativePopup {
            tab: tab.to_owned(),
            anchor: anchor.to_owned(),
            placement,
            window_scale,
            card: PopupCardState {
                content: content.clone(),
                pal: Arc::clone(pal),
                srgb_blend: rune::theme::blends_srgb(),
                zoom,
                dir,
            },
        };
        let mut guard = slot.bridge.inner.borrow_mut();
        let inner = &mut *guard;
        if inner.state.matches_desired(&desired) {
            inner.staged = StagedState::Idle;
            return true;
        }
        inner.staged = StagedState::Dirty(desired);
        inner.nudge_wake();
        true
    }

    pub(crate) fn on_frame_drawn(app: &App) {
        let Some(slot) = app.kernel.slots.try_untracked(&TAB_PREVIEW_POPUP) else {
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
        let win_id = &rune::Tracked::untracked(&app.window).id;
        let out = inner.flush_staged(win_id, false);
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

    pub(in super::super) fn poll(app: &mut App, now: f64, tx: &mut Tx) -> (bool, Option<String>) {
        if !wants_native_popup(app) {
            dismiss_now(app, tx);
            return (false, None);
        }
        let Some(slot) = app.kernel.slots.try_untracked(&TAB_PREVIEW_POPUP) else {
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
        let win_id = rune::Tracked::untracked(&app.window).id.clone();
        let defer_dismiss = tx.input_waiting();
        let staged_out = inner.flush_staged(&win_id, defer_dismiss);
        let drained_out = inner.drain_notifications(&win_id);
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

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use imp::{PopupBridge, install, on_frame_drawn, on_window_focus};
#[cfg(feature = "perf-monitor")]
pub(crate) use imp::estimated_bytes;
pub(crate) use imp::{on_visibility, trim_idle, wake_epoch};
pub(super) use imp::{
    TAB_PREVIEW_POPUP, bridge_of, dismiss_from_scroll, on_close, poll, setup_waker, stage_none,
    sync_previewed, try_stage_native,
};
