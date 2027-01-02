//! Lazy WebAssembly code-splitting boundary (`#[rune::split("pickers_overlay")]`) for
//! `opencode-pickers` overlay rendering (including Manage models), flyout hover polling, and open-picker entrypoints.
//!
//! Frame-0 composer toolbar triggers (`opencode_pickers::view::triggers`,
//! `opencode_pickers::view::model_trigger`, `opencode_pickers::presets::view::trigger`) stay
//! synchronous in `main.wasm`. On native desktop and unsplit `-Dev` web builds, `eager_module`
//! returns the `OnceLock`-cached `Copy` vtable synchronously in zero frames.

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_kernel::Slot;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_pickers::{Kind, PickerHost, menu};
use opencode_pickers::{hover, view};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::KeyEvent;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, Tx, Waker};
use session_view::palette::Pal;

use crate::App;
use crate::surfaces::split::LoadPhase;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) use lazy::{
    apply_menu_effect_now, cancel_pending, close_picker_with, on_direct_open,
    open_model_picker_for_provider, picker_key, ready_module,
};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use lazy::{dismiss_overlay, overlay_key, poll};

/// Overlay registration id shared with `subagents` stacking and the overlay stack.
pub(super) const OVERLAY_ID: &str = "overlay.pickers";

/// Per-window split slot and pending open state for `pickers_overlay` (`0` new `App` fields).
pub(super) static PICKERS_SPLIT: Slot<PickersSplit> = Slot::new_untracked_mut();

/// `Copy` vtable of plain function pointers returned across `#[rune::split("pickers_overlay")]`.
#[derive(Clone, Copy)]
pub(crate) struct PickersOverlayModule {
    view_layer: fn(&App, &Pal) -> Vec<El>,
    hover_poll: fn(&mut App, f64, &mut Tx) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    picker_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    open_picker_with: fn(&mut App, Kind, menu::Gesture, &mut Tx),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    open_model_picker_for_provider: fn(&mut App, &str, &mut Tx),
}

/// Per-window loader slot and pending open state stored in [`PICKERS_SPLIT`].
pub(super) struct PickersSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<PickersOverlayModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    state: lazy::SplitState,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for PickersSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_pickers_overlay_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            state: lazy::SplitState::default(),
            phase: LoadPhase::Idle,
        }
    }
}

impl PickersSplit {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        self.slot.set_waker(waker);
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn needs_poll(&self) -> bool {
        self.slot.is_loading() || self.phase.is_requested() || self.state.has_active()
    }
}

#[rune::split("pickers_overlay")]
pub(crate) async fn load_pickers_overlay_module() -> PickersOverlayModule {
    #[cfg(target_arch = "wasm32")]
    crate::workspace::search::unicode_split::request_unicode_ops();
    build_module()
}

fn build_module() -> PickersOverlayModule {
    PickersOverlayModule {
        view_layer: view::layer::<App>,
        hover_poll: hover::poll::<App>,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        picker_key: <App as PickerHost>::picker_key,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        open_picker_with: <App as PickerHost>::open_picker_with,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        open_model_picker_for_provider: <App as PickerHost>::open_model_picker_for_provider,
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn eager_module() -> PickersOverlayModule {
    static MOD: OnceLock<PickersOverlayModule> = OnceLock::new();
    *MOD.get_or_init(build_module)
}

/// Marks the picker overlay slot initialized synchronously on native and unsplit `-Dev` builds.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) fn init_eager(s: &mut App) {
    eager_module();
    s.kernel.slots.get_or_default_mut_untracked(&PICKERS_SPLIT).phase = LoadPhase::Initialized;
}

/// Returns `true` when `model_picker.split` has no in-flight load, retry backoff timer, deadline,
/// pending open, failure banner, or direct unloaded picker waiting to start a fetch.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn is_idle(_s: &App) -> bool { true }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn is_idle(s: &App) -> bool {
    if let Some(st) = s.kernel.slots.try_untracked(&PICKERS_SPLIT) {
        if st.phase == LoadPhase::Initialized { return true; }
        if st.needs_poll() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some() {
            return false;
        }
    }
    let (open, manage) = lazy::direct_state_untracked(s);
    open.is_none() && !manage
}

/// Tick handler for `"model_picker.hover"`.
pub(super) fn poll_hover(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { (eager_module().hover_poll)(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = lazy::ready_module(s) {
            return (m.hover_poll)(s, now, tx);
        }
        let (open, manage) = lazy::direct_state_untracked(s);
        (open == Some(Kind::Model) || manage) && lazy::ensure_direct_loaded(s, tx)
    }
}

/// Returns `true` while a picker overlay, manage dialog, or unloaded split placeholder is open.
pub(super) fn is_overlay_open(s: &App) -> bool {
    let pk = &s.composer_ext.pickers;
    if pk.open().is_some() || pk.manage.is_some() {
        return true;
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { false }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let st = s.kernel.slots.get(&PICKERS_SPLIT);
        st.phase != LoadPhase::Initialized && st.state.has_active()
    }
}

/// Renders the open picker overlay directly when ready, or via `LazyView` on split web.
pub(super) fn render_layer(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    let win = crate::palette::pal(s.dark(cx));
    let hud = s.composer_ext.pickers.open().is_some_and(|k| !matches!(k, opencode_pickers::Kind::Project)).then(|| crate::shell::focus_mode::enter_menu_palette(s, cx));
    let p: &opencode_ui::palette::Pal = hud.as_deref().unwrap_or(&win);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { (eager_module().view_layer)(s, p) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let split = s.kernel.slots.get(&PICKERS_SPLIT);
        if split.phase == LoadPhase::Initialized && let Some(m) = split.slot.value().copied() {
            return (m.view_layer)(s, p);
        }
        let Some(target) = lazy::active_target(s, split) else { return Vec::new() };
        if split.phase == LoadPhase::Idle && split.slot.is_idle() {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| { lazy::ensure_direct_loaded(app, tx); }));
        }
        lazy::render_fallback(s, p, cx, split, target)
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy {
    use opencode_i18n::t;
    use opencode_kernel::{AppEnv, AppOverlays};
    use opencode_pickers::{Kind, PickerHost, PickersState, hover, menu};
    use opencode_ui::keymap::base::Bind;
    use opencode_ui::popover::{self, MENU};
    use rune::lazy::{LazyError, LazyView};
    use rune::split::{SplitError, SplitSlot};
    use rune::{Align, Cx, El, Key, KeyEvent, Side, Tx, col, el, row, text};
    use rune_kit::ButtonVariant;
    use session_view::dialog::DialogSize;
    use session_view::palette::Pal;

    use super::{OVERLAY_ID, PICKERS_SPLIT, PickersOverlayModule, PickersSplit};
    use crate::App;
    use crate::surfaces::split::{
        ActionOrigin, LoadPhase, reload_browser_page, skeleton_bar, slot_failed_stale,
        toast_load_failure, wake_app,
    };
    use crate::widgets::{self, DialogKind, Fit};

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum OverlayTarget { Picker(Kind), ModelDialog, Manage }

    impl OverlayTarget {
        /// Returns `(accessible_title, error_noun, toast_surface)`.
        fn labels(self) -> (&'static str, &'static str, &'static str) {
            match self {
                Self::Manage => (t!("dialog.model.manage"), "model manager", "Manage models"),
                Self::ModelDialog | Self::Picker(Kind::Model) => (Kind::Model.choose_label(), "model picker", "Model picker"),
                Self::Picker(kind) => (kind.choose_label(), "picker", "Picker"),
            }
        }
    }

    enum PendingRequest {
        OpenPicker { kind: Kind, gesture: menu::Gesture },
        OpenModelForProvider { provider: String },
        Direct { kind: Kind, effect: menu::Effect },
        DirectManage,
    }

    impl PendingRequest {
        fn target(&self, s: &App) -> OverlayTarget {
            match self {
                Self::OpenPicker { kind, .. } | Self::Direct { kind, .. } => target_for_kind(s, *kind),
                Self::OpenModelForProvider { .. } => OverlayTarget::ModelDialog,
                Self::DirectManage => OverlayTarget::Manage,
            }
        }
    }

    struct PendingOpen { origin: ActionOrigin, request: PendingRequest }
    struct FailedBanner { origin: ActionOrigin, target: OverlayTarget }

    #[derive(Default)]
    pub(super) struct SplitState {
        pending: Option<PendingOpen>,
        failed: Option<FailedBanner>,
        explicit_request: bool,
        failure_toast_shown: bool,
        overlay_pushed: bool,
    }

    impl SplitState {
        pub(super) fn has_active(&self) -> bool { self.pending.is_some() || self.failed.is_some() }
    }

    enum Outcome {
        Pending,
        Failed { stale: bool, show_toast: bool, stale_banner: Option<(PendingRequest, ActionOrigin)> },
        Ready { became_ready: bool, module: PickersOverlayModule, pending: Option<PendingOpen> },
    }

    /// Returns the loaded `pickers_overlay` vtable once initialized on split `wasm32` builds.
    #[inline]
    pub(crate) fn ready_module(s: &App) -> Option<PickersOverlayModule> {
        let st = s.kernel.slots.try_untracked(&PICKERS_SPLIT)?;
        (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
    }

    fn target_for_kind(s: &App, kind: Kind) -> OverlayTarget {
        if kind == Kind::Model && !s.picker_uses_presets() { OverlayTarget::ModelDialog } else { OverlayTarget::Picker(kind) }
    }

    pub(super) fn direct_state_untracked(s: &App) -> (Option<Kind>, bool) {
        let _paused = rune::tracked::Paused::new();
        (s.composer_ext.pickers.open(), s.composer_ext.pickers.manage.is_some())
    }

    fn is_closed_clean(s: &App) -> bool {
        let _paused = rune::tracked::Paused::new();
        let pk = &s.composer_ext.pickers;
        matches!(pk.menu, menu::State::Closed)
            && pk.provider_filter.is_none()
            && pk.collapsed_providers.is_empty()
            && pk.collapsed_providers.capacity() == 0
            && matches!(pk.drawer_pull, opencode_ui::sheet::Pull::Rest)
            && !pk.header_menu.is_open()
            && !pk.search.focused
            && !pk.search.is_composing()
    }

    fn has_active(s: &App) -> bool {
        s.kernel.slots.try_untracked(&PICKERS_SPLIT).is_some_and(|st| st.state.has_active())
    }

    fn has_unloaded_overlay(s: &App) -> bool {
        let (open, manage) = direct_state_untracked(s);
        open.is_some() || manage || has_active(s)
    }

    fn drive_requested(slot: &mut SplitSlot<PickersOverlayModule>, phase: &mut LoadPhase, tx: &mut Tx) -> bool {
        let LoadPhase::Requested { retry } = *phase else { return false };
        if slot.is_idle() {
            return slot.load(tx);
        }
        if retry && slot.is_failed() {
            *phase = LoadPhase::Requested { retry: false };
            return slot.retry(tx);
        }
        false
    }

    fn sync_overlay_stack(s: &mut App, active: bool, return_focus: Option<String>) {
        let prev = s.kernel.slots.try_untracked(&PICKERS_SPLIT).is_some_and(|st| st.state.overlay_pushed);
        if active == prev { return; }
        if active {
            s.kernel.slots.get_or_default_mut_untracked(&PICKERS_SPLIT).state.overlay_pushed = true;
            AppOverlays::on_overlay_opened(s, OVERLAY_ID, return_focus);
            return;
        }
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&PICKERS_SPLIT) {
            st.state.overlay_pushed = false;
        }
        AppOverlays::on_overlay_closed(s, OVERLAY_ID);
    }

    /// Applies `effect` directly to `App` focus and scroll state (mirrors `opencode_pickers::host`).
    pub(crate) fn apply_menu_effect_now(s: &mut App, effect: menu::Effect, tx: &mut Tx) {
        match effect {
            menu::Effect::None => {}
            menu::Effect::FocusModelSearch => {
                <App as PickerHost>::pickers_mut(s).search.focused = true;
                s.composer.focused = false;
            }
            menu::Effect::Focus { key, ring, scroll_option } => {
                s.composer.focused = false;
                if let Some(opt) = scroll_option {
                    tx.scroll_into_view_in(s.picker_menu_scroll_key(), format!("option-{opt}"));
                }
                tx.focus(key, ring);
            }
            menu::Effect::ReturnTrigger { key, ring } => {
                if key == Kind::Agent.key() && !s.picker_show_agent() {
                    s.composer.focused = true;
                } else {
                    s.composer.focused = false;
                    tx.return_focus(key, ring);
                }
            }
            menu::Effect::FocusComposer => s.composer.focused = true,
            menu::Effect::LeaveFocus => s.composer.focused = false,
        }
    }

    fn close_picker_state_only(s: &mut App, reason: menu::CloseReason, tx: &mut Tx) {
        let pk = <App as PickerHost>::pickers_mut(s);
        pk.clear_items_cache();
        let eff = {
            let st: &mut PickersState = pk;
            st.provider_filter = None;
            st.collapsed_providers.clear();
            st.collapsed_providers.shrink_to(0);
            st.drawer_pull = opencode_ui::sheet::Pull::Rest;
            let was_model = matches!(st.menu, menu::State::Model);
            let mut eff = menu::step(&mut st.menu, menu::Event::Close(reason));
            if was_model && matches!(eff, menu::Effect::FocusComposer) && matches!(reason, menu::CloseReason::Escape | menu::CloseReason::Picked) && tx.system_screen_reader() {
                eff = menu::Effect::ReturnTrigger { key: opencode_pickers::Kind::Model.key(), ring: tx.focus_visible() };
            }
            st.hover = hover::Hover::fresh();
            st.header_menu.close();
            eff
        };
        let search = &mut *pk.search;
        search.focused = false;
        search.cancel_composition();
        search.break_history_group();
        apply_menu_effect_now(s, eff, tx);
    }

    fn close_direct_request(s: &mut App, request: &PendingRequest, tx: &mut Tx) {
        match request {
            PendingRequest::Direct { .. } if !is_closed_clean(s) => close_picker_state_only(s, menu::CloseReason::Replaced, tx),
            PendingRequest::DirectManage if direct_state_untracked(s).1 => s.composer_ext.pickers.close_manage(),
            _ => {}
        }
    }

    /// Closes any pending split load or open picker cleanly without re-entering `on_direct_open`.
    pub(crate) fn close_picker_with(s: &mut App, reason: menu::CloseReason, tx: &mut Tx) {
        cancel_pending(s);
        if is_closed_clean(s) {
            s.composer_ext.pickers.clear_items_cache();
            return;
        }
        close_picker_state_only(s, reason, tx);
    }

    fn enqueue_open(s: &mut App, request: PendingRequest, blur: bool, tx: &mut Tx) -> bool {
        let return_focus = tx.focused().map(str::to_owned);
        if blur {
            s.composer.focused = false;
            tx.instant();
        }
        s.sync_history();
        let pending = PendingOpen { origin: ActionOrigin::capture(s), request };
        request_load_inner(s, Some(pending), true, true, return_focus, tx)
    }

    /// Records a direct `PickerHost::open_picker_with` open and defers its focus effect until ready.
    pub(crate) fn on_direct_open(s: &mut App, kind: Kind, effect: menu::Effect, tx: &mut Tx) {
        enqueue_open(s, PendingRequest::Direct { kind, effect }, false, tx);
    }

    /// Clears any pending open request or stale-build banner and resets non-loading `Requested` state.
    pub(crate) fn cancel_pending(s: &mut App) {
        let changed = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&PICKERS_SPLIT) else { return };
            let had_pending = st.state.pending.take().is_some();
            let had_failed = st.state.failed.take().is_some();
            let reset_explicit = std::mem::replace(&mut st.state.explicit_request, false);
            let reset_phase = st.phase.is_requested() && !st.slot.is_loading();
            if reset_phase { st.phase = LoadPhase::Idle; }
            had_pending || had_failed || reset_explicit || reset_phase
        };
        if changed { s.kernel.slots.touch(&PICKERS_SPLIT); }
        sync_overlay_stack(s, false, None);
    }

    fn request_load_inner(
        s: &mut App,
        pending: Option<PendingOpen>,
        allow_retry: bool,
        explicit: bool,
        return_focus: Option<String>,
        tx: &mut Tx,
    ) -> bool {
        let keep_pending = pending.is_none()
            && s.kernel.slots.try_untracked(&PICKERS_SPLIT)
                .and_then(|st| st.state.pending.as_ref())
                .is_some_and(|req| req.origin.matches_foreground(s));
        let (changed, dropped, overlay_active) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&PICKERS_SPLIT);
            let (mut changed, mut dropped) = (false, None);
            if let Some(req) = pending {
                st.state.pending = Some(req);
                st.state.failed = None;
                changed = true;
            } else if !keep_pending {
                dropped = st.state.pending.take().map(|req| req.request);
                changed |= dropped.is_some();
            }
            if st.state.has_active() {
                st.state.explicit_request |= explicit;
                match st.phase {
                    LoadPhase::Idle => { st.phase = LoadPhase::Requested { retry: false }; changed = true; }
                    LoadPhase::Failed { .. } if allow_retry => {
                        st.state.failure_toast_shown = false;
                        st.phase = LoadPhase::Requested { retry: true };
                        changed = true;
                    }
                    _ => {}
                }
                changed |= drive_requested(&mut st.slot, &mut st.phase, tx);
            }
            (changed, dropped, st.state.has_active())
        };
        if let Some(req) = &dropped { close_direct_request(s, req, tx); }
        if changed { s.kernel.slots.touch(&PICKERS_SPLIT); }
        sync_overlay_stack(s, overlay_active, return_focus);
        let settled = s.kernel.slots.try_untracked(&PICKERS_SPLIT)
            .is_some_and(|st| st.slot.value().is_some() || st.slot.is_failed());
        if settled { return changed | poll(s, tx); }
        if changed { wake_app(s); }
        changed
    }

    pub(super) fn ensure_direct_loaded(s: &mut App, tx: &mut Tx) -> bool {
        if ready_module(s).is_some() || has_active(s) { return false; }
        let request = match direct_state_untracked(s) {
            (_, true) if s.settings_open() => { s.composer_ext.pickers.close_manage(); return true; }
            (_, true) => PendingRequest::DirectManage,
            (Some(kind), false) => PendingRequest::Direct { kind, effect: menu::Effect::None },
            (None, false) => return false,
        };
        enqueue_open(s, request, false, tx)
    }

    fn retry_load(s: &mut App, tx: &mut Tx) {
        if !has_active(s) { return; }
        // Pass `None` so `request_load_inner` preserves a still-valid `pending` open across retry.
        request_load_inner(s, None, true, true, None, tx);
    }

    fn trigger_reload(s: &mut App, tx: &mut Tx) {
        if !reload_browser_page() { retry_load(s, tx); }
    }

    fn finish_key_open(s: &App, tx: &mut Tx) {
        match s.composer_ext.pickers.open() {
            Some(Kind::Model) => tx.instant(),
            Some(_) => popover::motion::opening(&s.diag.knobs, tx),
            None => {}
        }
    }

    fn replay_pending(s: &mut App, m: PickersOverlayModule, pending: PendingOpen, tx: &mut Tx) -> bool {
        if !pending.origin.matches_foreground(s) {
            close_direct_request(s, &pending.request, tx);
            return matches!(pending.request, PendingRequest::Direct { .. } | PendingRequest::DirectManage);
        }
        match pending.request {
            PendingRequest::OpenPicker { kind, gesture } => { (m.open_picker_with)(s, kind, gesture, tx); finish_key_open(s, tx); true }
            PendingRequest::OpenModelForProvider { provider } => { (m.open_model_picker_for_provider)(s, &provider, tx); true }
            PendingRequest::Direct { effect, .. } if s.composer_ext.pickers.open().is_some() => { apply_menu_effect_now(s, effect, tx); tx.instant(); true }
            PendingRequest::Direct { .. } => false,
            PendingRequest::DirectManage => { let open = s.composer_ext.pickers.manage.is_some(); if open { tx.instant(); } open }
        }
    }

    /// Polls the `pickers_overlay` split slot, clears invalidated opens, and replays once ready.
    pub(in super::super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let (direct_open, direct_manage) = direct_state_untracked(s);
        let (initialized, needs_step, drop_pending, drop_failed) = match s.kernel.slots.try_untracked(&PICKERS_SPLIT) {
            Some(st) => {
                let drop_pending = st.state.pending.as_ref().is_some_and(|p| {
                    !p.origin.matches_foreground(s)
                        || matches!(p.request, PendingRequest::Direct { .. } if direct_open.is_none())
                        || matches!(p.request, PendingRequest::DirectManage if !direct_manage)
                });
                let drop_failed = st.state.failed.as_ref().is_some_and(|f| !f.origin.matches_foreground(s));
                (st.phase == LoadPhase::Initialized, st.needs_poll(), drop_pending, drop_failed)
            }
            None => (false, false, false, false),
        };
        if initialized { return false; }
        if !needs_step { return (direct_open.is_some() || direct_manage) && ensure_direct_loaded(s, tx); }
        let (changed, dropped, overlay_active, outcome) = step_slot(s, drop_pending, drop_failed, tx);
        if let Some(req) = &dropped { close_direct_request(s, req, tx); }
        if changed { s.kernel.slots.touch(&PICKERS_SPLIT); }
        apply_outcome(s, changed, overlay_active, outcome, tx)
    }

    fn step_slot(s: &mut App, drop_pending: bool, drop_failed: bool, tx: &mut Tx) -> (bool, Option<PendingRequest>, bool, Outcome) {
        let st = s.kernel.slots.get_or_default_mut_untracked(&PICKERS_SPLIT);
        let mut changed = false;
        let dropped = drop_pending.then(|| st.state.pending.take().map(|p| p.request)).flatten();
        if dropped.is_some() { st.state.explicit_request = false; changed = true; }
        if drop_failed && st.state.failed.take().is_some() { changed = true; }
        if dropped.is_some() && st.phase.is_requested() && !st.slot.is_loading() {
            st.phase = LoadPhase::Idle;
            changed = true;
        }
        changed |= drive_requested(&mut st.slot, &mut st.phase, tx);
        changed |= st.slot.poll(tx);
        let outcome = if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready {
                st.phase = LoadPhase::Initialized;
                st.state.explicit_request = false;
                st.state.failure_toast_shown = false;
                changed = true;
            }
            let pending = st.state.pending.take();
            let had_failed = st.state.failed.take().is_some();
            changed |= pending.is_some() || had_failed;
            Outcome::Ready { became_ready, module, pending }
        } else if let Some(stale) = slot_failed_stale(&st.slot) {
            let had_pending = st.state.pending.is_some();
            // Preserve `pending` across retryable failures (`stale == false`); clear on stale.
            let stale_banner = stale.then(|| st.state.pending.take().map(|p| (p.request, p.origin))).flatten();
            let same_failure = st.phase == LoadPhase::Failed { stale };
            if stale_banner.is_none() && same_failure {
                Outcome::Pending
            } else {
                st.phase = LoadPhase::Failed { stale };
                let show_toast = (had_pending || st.state.failed.is_some()) && st.state.explicit_request && !st.state.failure_toast_shown;
                if show_toast { st.state.failure_toast_shown = true; }
                st.state.explicit_request = false;
                changed = true;
                Outcome::Failed { stale, show_toast, stale_banner }
            }
        } else {
            Outcome::Pending
        };
        (changed, dropped, st.state.has_active(), outcome)
    }

    fn apply_outcome(s: &mut App, changed: bool, overlay_active: bool, outcome: Outcome, tx: &mut Tx) -> bool {
        match outcome {
            Outcome::Pending => { sync_overlay_stack(s, overlay_active, None); changed }
            Outcome::Failed { stale, show_toast, stale_banner } => {
                let surface = if let Some((req, origin)) = stale_banner {
                    let target = req.target(s);
                    close_direct_request(s, &req, tx);
                    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&PICKERS_SPLIT) {
                        st.state.failed = Some(FailedBanner { origin, target });
                    }
                    s.kernel.slots.touch(&PICKERS_SPLIT);
                    sync_overlay_stack(s, true, None);
                    target.labels().2
                } else {
                    sync_overlay_stack(s, overlay_active, None);
                    current_surface_name(s)
                };
                if show_toast { toast_load_failure(s, surface, stale); }
                true
            }
            Outcome::Ready { became_ready, module, pending } => {
                sync_overlay_stack(s, false, None);
                let replayed = pending.is_some_and(|req| replay_pending(s, module, req, tx));
                if !replayed && direct_state_untracked(s).1 && s.settings_open() { s.composer_ext.pickers.close_manage(); return true; }
                changed || became_ready || replayed
            }
        }
    }

    fn current_surface_name(s: &App) -> &'static str {
        let Some(st) = s.kernel.slots.try_untracked(&PICKERS_SPLIT) else { return "Picker" };
        if let Some(p) = &st.state.pending { return p.request.target(s).labels().2; }
        st.state.failed.as_ref().map_or("Picker", |f| f.target.labels().2)
    }

    fn open_picker_with(s: &mut App, kind: Kind, gesture: menu::Gesture, tx: &mut Tx) {
        if matches!(kind, Kind::Model | Kind::Effort | Kind::Speed) && <App as PickerHost>::picker_model_disabled(s) { return; }
        if let Some(m) = ready_module(s) { (m.open_picker_with)(s, kind, gesture, tx); return; }
        <App as PickerHost>::picker_prepare_prefs(s);
        if kind == Kind::Model && !s.composer_ext.pickers.has_paid_provider() && <App as PickerHost>::picker_open_unpaid(s, tx) { return; }
        enqueue_open(s, PendingRequest::OpenPicker { kind, gesture }, true, tx);
    }

    /// Opens the provider-filtered model dialog immediately when ready, or defers until chunk load.
    pub(crate) fn open_model_picker_for_provider(s: &mut App, provider: &str, tx: &mut Tx) {
        if <App as PickerHost>::picker_model_disabled(s) { return; }
        if let Some(m) = ready_module(s) { (m.open_model_picker_for_provider)(s, provider, tx); return; }
        enqueue_open(s, PendingRequest::OpenModelForProvider { provider: provider.to_owned() }, true, tx);
    }

    fn closed_picker_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let model_disabled = <App as PickerHost>::picker_model_disabled(s);
        let toolbar_focus = [Kind::Agent, Kind::Model, Kind::Effort, Kind::Speed].into_iter().find(|k| tx.focused() == Some(k.key()));
        if matches!(ev.key, Key::Down | Key::Up) && ev.mods == Default::default() && let Some(kind) = toolbar_focus && !(matches!(kind, Kind::Model | Kind::Effort | Kind::Speed) && model_disabled) {
            let entry = if ev.key == Key::Up { menu::EntryFocus::Last } else { menu::EntryFocus::First };
            open_picker_with(s, kind, menu::Gesture::Keyboard(entry), tx);
            finish_key_open(s, tx);
            return true;
        }
        if Bind::Model.matches_tx(ev, tx) && !model_disabled {
            open_picker_with(s, Kind::Model, menu::Gesture::Keyboard(menu::EntryFocus::First), tx);
            finish_key_open(s, tx);
            return true;
        }
        let cycle = if Bind::Agent.matches_tx(ev, tx) && s.picker_agent_enabled() { Some((Kind::Agent, false)) }
            else if Bind::AgentBack.matches_tx(ev, tx) && s.picker_agent_enabled() { Some((Kind::Agent, true)) }
            else if Bind::Variant.matches_tx(ev, tx) && s.has_effort() && !model_disabled { Some((Kind::Effort, false)) }
            else { None };
        if let Some((kind, backwards)) = cycle {
            <App as PickerHost>::cycle_picker(s, kind, backwards, tx);
            return true;
        }
        false
    }

    /// Split-aware keyboard handler for `App::picker_key`.
    pub(crate) fn picker_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let open = s.composer_ext.pickers.open().is_some();
        if ready_module(s).is_none() && (open || has_unloaded_overlay(s)) { return overlay_key(s, ev, tx); }
        if open && let Some(m) = ready_module(s) { return (m.picker_key)(s, ev, tx); }
        closed_picker_key(s, ev, tx)
    }

    /// Dismisses any loading/failed placeholder and clears any direct unloaded picker state.
    pub(in super::super) fn dismiss_overlay(s: &mut App, tx: &mut Tx) {
        dismiss_overlay_with(s, menu::CloseReason::Escape, tx);
    }

    fn dismiss_overlay_with(s: &mut App, reason: menu::CloseReason, tx: &mut Tx) {
        if ready_module(s).is_some() { return; }
        let (open, had_direct_manage) = direct_state_untracked(s);
        let had_direct_menu = open.is_some();
        if !had_direct_menu && !had_direct_manage && !has_active(s) { return; }
        let prior_focus = s.kernel.overlays.take_dismissed_focus(OVERLAY_ID);
        cancel_pending(s);
        let return_focus = prior_focus.or_else(|| s.kernel.overlays.take_dismissed_focus(OVERLAY_ID));
        if had_direct_menu { close_picker_state_only(s, reason, tx); }
        if had_direct_manage { s.composer_ext.pickers.close_manage(); }
        if reason != menu::CloseReason::Outside {
            match (had_direct_menu, return_focus) {
                (false, Some(key)) => tx.return_focus(key, tx.by_keys()),
                (false, None) => s.composer.focused = true,
                (true, _) => {}
            }
            tx.instant();
        }
    }

    /// Handles Escape, Tab, and Retry/Reload/Close while `pickers_overlay` is unloaded and visible.
    pub(in super::super) fn overlay_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if ready_module(s).is_some() || !has_unloaded_overlay(s) { return false; }
        if ev.key == Key::Escape { dismiss_overlay(s, tx); return true; }
        if !ev.mods.ctrl && !ev.mods.alt && !ev.mods.cmd
            && let Some(stale) = s.kernel.slots.try_untracked(&PICKERS_SPLIT).and_then(|st| slot_failed_stale(&st.slot))
        {
            let primary = if stale { "picker-split-reload" } else { "picker-split-retry" };
            if ev.key == Key::Tab {
                tx.focus(if tx.focused() == Some(primary) { "picker-split-close" } else { primary }, true);
                return true;
            }
            if ev.key == Key::Enter || matches!(&ev.key, Key::Text(t) if t == " ") {
                tx.instant();
                match tx.focused() {
                    Some("picker-split-reload") => trigger_reload(s, tx),
                    Some("picker-split-retry") => retry_load(s, tx),
                    Some("picker-split-close") => dismiss_overlay(s, tx),
                    _ => {}
                }
                return true;
            }
        }
        true
    }

    pub(super) fn active_target(s: &App, split: &PickersSplit) -> Option<OverlayTarget> {
        if let Some(req) = &split.state.pending { return Some(req.request.target(s)); }
        if let Some(banner) = &split.state.failed { return Some(banner.target); }
        let pk = &s.composer_ext.pickers;
        if pk.manage.is_some() { return Some(OverlayTarget::Manage); }
        pk.open().map(|kind| target_for_kind(s, kind))
    }

    pub(super) fn render_fallback(s: &App, p: &Pal, cx: &Cx<App>, split: &PickersSplit, target: OverlayTarget) -> Vec<El> {
        let (title, noun, _) = target.labels();
        let is_modal = match target {
            OverlayTarget::Manage | OverlayTarget::ModelDialog => true,
            OverlayTarget::Picker(kind) => s.picker_uses_drawer(kind),
        };
        let body = LazyView::new(&split.slot)
            .region("picker-split-region", title)
            .region_role("group")
            .placeholder(|| fallback_skeleton(p, is_modal))
            .failed(|err| fallback_failed(p, noun, err))
            .ready(|_| el())
            .finish()
            .w_full();
        if is_modal {
            let size = match target {
                OverlayTarget::Manage | OverlayTarget::ModelDialog | OverlayTarget::Picker(Kind::Model) => DialogSize::Large,
                OverlayTarget::Picker(_) => DialogSize::Normal,
            };
            let win = widgets::dialog_window(cx, AppEnv::zoom(s));
            let card = widgets::dialog_card(p, DialogKind::List).key("picker-split-card").child(body).modal_tx(true, dismiss_overlay);
            return widgets::sized_modal("picker-split-modal", p, size, Fit::Content, win, card);
        }
        let OverlayTarget::Picker(kind) = target else { return Vec::new() };
        let side = if kind == Kind::Model { s.picker_presets_side() } else { Side::Top };
        let surface = popover::surface::<App>(p, MENU, "picker-split-surface", title)
            .w(if kind == Kind::Model { 280.0 } else { 220.0 })
            .child(body);
        vec![
            popover::scrim_with::<App>("picker-split-dismiss", |app: &App| &app.diag.knobs, |app: &mut App, tx| dismiss_overlay_with(app, menu::CloseReason::Outside, tx)).press_on_down().press_focuses_below(),
            popover::place(&s.diag.knobs, surface, kind.key(), side, Align::Start, 6.0),
        ]
    }

    fn fallback_skeleton(p: &Pal, large: bool) -> El {
        let base = col().key("picker-split-skeleton").w_full().padding(16.0).gap(10.0)
            .child(skeleton_bar(p, 130.0, 12.0, 0.8))
            .child(skeleton_bar(p, 160.0, 10.0, 0.5))
            .child(skeleton_bar(p, 110.0, 10.0, 0.4));
        if large { base.child(skeleton_bar(p, 220.0, 10.0, 0.35)).child(skeleton_bar(p, 160.0, 10.0, 0.3)) } else { base }
    }

    fn fallback_failed(p: &Pal, noun: &'static str, err: &LazyError<SplitError>) -> El {
        let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
        let title = if stale { "A new version is available".to_owned() } else { format!("Couldn't load the {noun}") };
        let detail = if stale {
            format!("Reload the page to open the {noun} with the latest build.")
        } else if matches!(err, LazyError::TimedOut) {
            "Loading timed out. Check your connection and try again.".to_owned()
        } else {
            "Check your connection and try again.".to_owned()
        };
        let k = &crate::palette::kit(p);
        let btn = |label: &'static str, variant, key: &'static str, run: fn(&mut App, &mut Tx)| {
            widgets::button(label, variant)
                .on_press(move |s: &mut App, tx: &mut Tx| { tx.instant(); run(s, tx); })
                .build(k)
                .key(key)
        };
        let primary = if stale {
            btn(t!("rune.plugins.reload"), ButtonVariant::Contrast, "picker-split-reload", trigger_reload)
        } else {
            btn(t!("common.retry"), ButtonVariant::Contrast, "picker-split-retry", retry_load)
        };
        let close = btn(t!("common.close"), ButtonVariant::Neutral, "picker-split-close", dismiss_overlay);
        col().key("picker-split-failed").w_full().padding(16.0).gap(10.0)
            .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
            .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
            .child(row().gap(8.0).pt(4.0).child(primary).child(close))
    }
}
