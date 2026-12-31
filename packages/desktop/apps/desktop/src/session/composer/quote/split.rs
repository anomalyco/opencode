//! Lazy WebAssembly code-splitting boundary (`#[rune::split("annotations_ui", symbol = "composer_quote")]`) for
//! `opencode-feature-annotations::quote` (timeline/Markdown/terminal quote toolbar, composer
//! comment cards, and floating quote-comment editor), decoupled from `#[rune::split("annotations")]`.
//!
//! Native desktop calls `opencode_feature_annotations::quote` directly with zero indirection.
//! Unsplit `wasm32` builds install `QuoteModule` eagerly via `OnceLock`. While unloaded on split
//! `wasm32`, active timeline/Markdown selections are buffered in `QUOTE_SPLIT` so right-click
//! Copy/Quote and `context.addSelection` stay synchronous, empty composer quote docks return
//! `Vec::new()` in O(1) without loading the chunk, and restored or freshly attached quote cards
//! render immediately via `session_view` while `annotations_ui` warms on demand (file-only line
//! comment cards do not trigger `QUOTE_SPLIT` to request `annotations_ui`).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
use std::sync::OnceLock;

#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_annotations::quote;
use opencode_feature_annotations::quote::comment::Anchor;
use opencode_feature_annotations::quote::{SelectionUpdate, SendResult};
use rune::{Cx, El, Mods, SelectionChange, TextMark, Tx, Waker};
use serde_json::Value;
use session_view::palette::Pal;

#[cfg(target_arch = "wasm32")]
use super::vtable::{QuoteModule, build_module};
use crate::App;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod loader {
    use super::{QuoteModule, build_module};

    #[rune::split("annotations_ui", symbol = "composer_quote")]
    pub(super) async fn load_composer_quote_module() -> QuoteModule { build_module() }
}

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
fn eager_module() -> QuoteModule {
    static MOD: OnceLock<QuoteModule> = OnceLock::new();
    *MOD.get_or_init(build_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
fn ready_module(s: &App) -> Option<QuoteModule> { lazy::ready_module(s) }

macro_rules! dispatch {
    ($s:expr, $native:expr, |$m:ident| $wasm:expr, $unloaded:expr) => {{
        #[cfg(not(target_arch = "wasm32"))]
        { $native }
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        { let $m = eager_module(); $wasm }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some($m) = ready_module($s) { $wasm } else { $unloaded }
    }};
}

pub(crate) fn setup_waker(s: &mut App, w: Waker) {
    #[cfg(not(target_arch = "wasm32"))]
    quote::setup(s, w);
    #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
    (eager_module().init_state)(s, Some(w));
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::setup_waker(s, w);
}

pub(crate) fn is_editor_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { s.kernel.slots.get(&super::QUOTE).comment.key().is_some() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::is_editor_open(s)
}

pub(crate) fn is_toolbar_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { s.kernel.slots.get(&super::QUOTE).offered() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { lazy::is_ready_tracked(s) && s.kernel.slots.get(&super::QUOTE).offered() }
}

pub(crate) fn is_escape_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { s.kernel.slots.get(&super::QUOTE).offered() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::is_escape_open(s)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn is_pending_modal_open(s: &App) -> bool { lazy::is_pending_modal_open(s) }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn swallow_pending_key(s: &App, ev: &rune::KeyEvent, tx: &Tx) -> bool {
    lazy::is_pending_modal_open(s) && super::split_pending::swallow_key(ev, tx)
}

pub(crate) fn render_editor_overlay(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    dispatch!(s, { let p = crate::shell::focus_mode::enter_overlay_palette(s, cx); quote::editor::view::<App>(s, &p, cx).into_iter().collect() }, |m| { let p = crate::shell::focus_mode::enter_overlay_palette(s, cx); (m.editor_view)(s, &p, cx).into_iter().collect() }, lazy::render_pending_overlay(s, cx))
}
pub(crate) fn render_toolbar_overlay(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    dispatch!(s, { let p = crate::shell::focus_mode::enter_overlay_palette(s, cx); quote::toolbar::<App>(s, &p, cx).into_iter().collect() }, |m| { let p = crate::shell::focus_mode::enter_overlay_palette(s, cx); (m.toolbar)(s, &p, cx).into_iter().collect() }, lazy::toolbar_unloaded(s))
}
pub(super) fn chips(s: &App, p: &Pal, thread: Option<&str>) -> Vec<El> {
    dispatch!(s, quote::cards::chips::<App>(s, p, thread), |m| (m.chips)(s, p, thread), lazy::chips_unloaded(s, p, thread))
}
pub(super) fn editor_modifiers(s: &mut App, mods: Mods, tx: &mut Tx) -> bool {
    dispatch!(s, quote::editor::modifiers(s, mods, tx), |m| (m.editor_modifiers)(s, mods, tx), false)
}
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(super) fn add(s: &mut App, comment: bool, tx: &mut Tx) { quote::add(s, comment, tx); }
pub(super) fn can_quote(s: &App, selected: &str) -> bool {
    dispatch!(s, quote::can_quote(s, selected), |m| (m.can_quote)(s, selected), super::split_pending::can_quote(s, selected))
}
pub(super) fn can_quote_active_markdown(s: &App) -> bool {
    dispatch!(s, quote::can_quote_active_markdown(s), |m| (m.can_quote_active_markdown)(s), lazy::can_quote_active_markdown_unloaded(s))
}
pub(super) fn dismiss(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    { quote::dismiss(s, tx) }
    #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
    { (eager_module().dismiss)(s, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let lc = crate::line_comments::split::lazy::dismiss_pending(s, true, Some(tx));
        let q = if let Some(m) = ready_module(s) { (m.dismiss)(s, tx) } else { lazy::clear_pending(s, true, true, Some(tx)) };
        lc || q
    }
}
pub(super) fn markdown_selection_changed(s: &mut App, sid: &str, path: &str, scroll_key: &str, up: SelectionUpdate<'_>, tx: &mut Tx) {
    dispatch!(s, quote::markdown_selection_changed(s, sid, path, scroll_key, up, tx), |m| (m.markdown_selection_changed)(s, sid, path, scroll_key, up, tx), lazy::markdown_selection_changed_unloaded(s, sid, path, scroll_key, up, tx));
}
pub(super) fn marks(s: &App) -> Vec<TextMark> {
    dispatch!(s, quote::marks(s), |m| (m.marks)(s), lazy::marks_unloaded(s))
}

/// Polls the `composer_quote` loader slot on split `wasm32` before driving `quote::poll`.
///
/// Reuses the existing `"quote.poll"` schedule entry (`SKIP_QUIET`) alongside its `jobs.poll`
/// deliverer wake, preserving fast-exit certification with zero new scheduled system IDs.
pub(super) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    { quote::poll(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
    { (eager_module().poll)(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let split_changed = lazy::poll(s, tx);
        let quote_changed = ready_module(s).is_some_and(|m| (m.poll)(s, now, tx));
        split_changed || quote_changed
    }
}
pub(super) fn quote_active_markdown(s: &mut App, tx: &mut Tx) -> bool {
    dispatch!(s, quote::quote_active_markdown(s, tx), |m| (m.active_markdown)(s, tx), lazy::quote_active_markdown_unloaded(s, tx))
}
pub(super) fn quote_selected(s: &mut App, selected: &str, tx: &mut Tx) {
    dispatch!(s, quote::quote_selected(s, selected, tx), |m| (m.selected)(s, selected, tx), lazy::quote_selected_unloaded(s, selected, tx));
}
pub(super) fn quote_selected_from(s: &mut App, selected: &str, src: Value, comment: bool, anchor: Option<Anchor>, tx: &mut Tx) {
    dispatch!(s, quote::quote_selected_from(s, selected, src, comment, anchor, tx), |m| (m.selected_from)(s, selected, src, comment, anchor, tx), lazy::quote_selected_from_unloaded(s, selected, src, comment, anchor, tx));
}
pub(super) fn selected_in(s: &App, message: &str) -> Option<String> {
    dispatch!(s, quote::selected_in(s, message), |m| (m.selected_in)(s, message), lazy::selected_in_unloaded(s, message))
}
pub(super) fn selection_changed(s: &mut App, session: &str, change: &SelectionChange, tx: &mut Tx) {
    dispatch!(s, quote::selection_changed(s, session, change, tx), |m| (m.selection_changed)(s, session, change, tx), lazy::selection_changed_unloaded(s, session, change, tx));
}
pub(super) fn send_result(s: &mut App, id: &str, result: SendResult) {
    dispatch!(s, quote::send_result(s, id, result), |m| (m.send_result)(s, id, result), ());
}
pub(super) fn typed(s: &mut App, tx: &mut Tx) {
    dispatch!(s, quote::typed(s, tx), |m| (m.typed)(s, tx), lazy::typed_unloaded(s, tx));
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod lazy {
    use std::cell::Cell;
    use std::sync::Arc;

    use opencode_feature_annotations::quote::cards::chip_key;
    use opencode_feature_annotations::quote::comment::Anchor;
    use opencode_feature_annotations::quote::{QuoteHost, SelectionUpdate, file_source, quote_text};
    use opencode_i18n::t;
    use opencode_kernel::Slot;
    use opencode_kit::servers::ServerKey;
    use rune::lazy::LazyView;
    use rune::split::{SplitSlot, slot};
    use rune::{Cx, El, SelectionChange, TextMark, Tracked, Tx, WakeKey, Waker};
    use serde_json::Value;
    use session_view::palette::Pal;

    use super::super::split_pending::{self, AttachQuote, PendingSelection, push_quote, replay_selection};
    use super::super::QUOTE;
    use super::{QuoteModule, loader};
    use crate::line_comments::split::lazy::{ModalOrigin, begin_modal_origin, restore_modal_focus};
    use crate::surfaces::split::{
        ActionOrigin, LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale,
        toast_load_failure, wake_app,
    };
    use crate::{App, Route};

    /// Unique even ASCII `WakeKey` (`b"cmp_qte0"`, LSB `0`) for `composer_quote` retry/timeout wakes.
    const COMPOSER_QUOTE_WAKE_KEY: WakeKey = WakeKey::new(0x636d_705f_7174_6530);
    const SURFACE_NAME: &str = "quotes";

    /// Per-window split slot and lazy state for `composer_quote` (`0` new `App` fields).
    /// Accessed via `try_get` / `try_untracked` / `try_get_mut_untracked` /
    /// `get_or_default_mut_untracked` because `AnnotationsFeature::register` stays untouched.
    static QUOTE_SPLIT: Slot<QuoteSplit> = Slot::new_untracked_mut();

    struct PendingOpen { ctx: Box<ModalOrigin>, key: u64, anchor: Option<Anchor> }
    struct StaleModal { ctx: Box<ModalOrigin>, key: u64 }

    struct QuoteSplit {
        slot: SplitSlot<QuoteModule>, phase: LoadPhase,
        schedule_poll: Option<Waker>, window_waker: Option<Waker>, wake_gate: Arc<WakeGate>,
        pending_open: Option<Box<PendingOpen>>, stale_modal: Option<StaleModal>,
        selection: Option<PendingSelection>,
        explicit_request: bool, failure_toast_shown: bool, queued_bg_load: Cell<bool>,
    }

    impl Default for QuoteSplit {
        fn default() -> Self {
            Self {
                slot: slot(loader::load_composer_quote_module).with_wake_key(COMPOSER_QUOTE_WAKE_KEY),
                phase: LoadPhase::Idle, schedule_poll: None, window_waker: None, wake_gate: Arc::default(),
                pending_open: None, stale_modal: None, selection: None,
                explicit_request: false, failure_toast_shown: false, queued_bg_load: Cell::new(false),
            }
        }
    }

    // `apps/web` never calls `scheduler.run_close`; disarm timers and detach the slot waker on drop.
    impl Drop for QuoteSplit {
        fn drop(&mut self) { self.wake_gate.disarm(); self.slot.clear_waker(); }
    }

    impl QuoteSplit {
        fn active_modal(&self) -> Option<&ModalOrigin> {
            self.pending_open.as_deref().map(|p| &*p.ctx).or_else(|| self.stale_modal.as_ref().map(|m| &*m.ctx))
        }
        fn required_quote_key(&self) -> Option<u64> {
            self.pending_open.as_deref().map(|p| p.key).or_else(|| self.stale_modal.as_ref().map(|m| m.key))
        }
        fn active_modal_item_exists(&self, s: &App, tracked: bool) -> bool {
            let Some(key) = self.required_quote_key() else { return true };
            let q = if tracked { Some(s.kernel.slots.get(&QUOTE)) } else { s.kernel.slots.try_untracked(&QUOTE) };
            q.and_then(|q| q.item(key)).is_some_and(|it| it.comment.quote().is_some())
        }
        fn active_modal_open(&self, s: &App, tracked: bool) -> bool {
            self.active_modal().is_some_and(|c| c.origin_valid(s, tracked)) && self.active_modal_item_exists(s, tracked)
        }
        fn active_anchor(&self) -> String { self.required_quote_key().map_or_else(|| "composer-dock".to_owned(), chip_key) }
        fn take_modal(&mut self) -> Option<Box<ModalOrigin>> {
            self.pending_open.take().map(|p| p.ctx).or_else(|| self.stale_modal.take().map(|m| m.ctx))
        }
        fn is_active(&self) -> bool { self.slot.is_loading() || self.slot.is_waiting_retry() }
        fn is_stale(&self) -> bool { matches!(self.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&self.slot) == Some(true) }
        fn clear_waker(&mut self) { self.wake_gate.disarm(); self.schedule_poll = None; self.slot.clear_waker(); }
        fn restore_unstarted_phase(&mut self) {
            if self.phase.is_requested() && !self.is_active() {
                if let Some(stale) = slot_failed_stale(&self.slot) { self.phase = LoadPhase::Failed { stale }; }
                else if self.selection.is_none() { self.phase = LoadPhase::Idle; }
            }
        }
    }

    #[derive(Clone, Copy)]
    enum Outcome { Pending { active: bool, due: Option<f64> }, Failed { stale: bool, show_toast: bool }, Ready { became_ready: bool } }

    struct PollStep {
        changed: bool, outcome: Outcome, module: Option<QuoteModule>, waker: Option<Waker>,
        pending_open: Option<Box<PendingOpen>>, pending_selection: Option<PendingSelection>,
    }

    #[inline]
    pub(super) fn ready_module(s: &App) -> Option<QuoteModule> {
        let st = s.kernel.slots.try_untracked(&QUOTE_SPLIT)?;
        (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
    }
    #[inline]
    pub(super) fn is_ready_tracked(s: &App) -> bool {
        s.kernel.slots.try_get(&QUOTE_SPLIT).is_some_and(|st| st.phase == LoadPhase::Initialized)
    }
    fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }
    fn touch_quote(s: &App) { if s.kernel.slots.contains(&QUOTE) { s.kernel.slots.touch(&QUOTE); } }
    pub(super) fn toolbar_unloaded(s: &App) -> Vec<El> { let _slot = s.kernel.slots.try_get(&QUOTE_SPLIT); Vec::new() }
    pub(super) fn marks_unloaded(s: &App) -> Vec<TextMark> {
        let _slot = s.kernel.slots.try_get(&QUOTE_SPLIT); let _quotes = s.kernel.slots.get(&QUOTE); Vec::new()
    }
    fn pending_card_key(s: &App) -> Option<u64> {
        let st = s.kernel.slots.try_untracked(&QUOTE_SPLIT)?;
        st.active_modal().is_some_and(|c| c.origin_valid(s, false)).then(|| st.required_quote_key()).flatten()
    }
    fn remove_quote_card(s: &mut App, key: u64) {
        s.kernel.slots.get_mut(&QUOTE).remove(key);
        if s.kernel.slots.try_untracked(&QUOTE_SPLIT).and_then(QuoteSplit::required_quote_key) == Some(key) {
            let _cancelled = cancel_pending(s, false, None);
        }
    }
    pub(super) fn is_editor_open(s: &App) -> bool {
        let Some(st) = s.kernel.slots.try_get(&QUOTE_SPLIT) else { return false };
        if st.phase == LoadPhase::Initialized { s.kernel.slots.get(&QUOTE).comment.key().is_some() } else { st.active_modal_open(s, true) }
    }
    pub(super) fn is_pending_modal_open(s: &App) -> bool {
        s.kernel.slots.try_get(&QUOTE_SPLIT).is_some_and(|st| st.phase != LoadPhase::Initialized && st.active_modal_open(s, true))
    }
    pub(super) fn is_escape_open(s: &App) -> bool {
        let Some(st) = s.kernel.slots.try_get(&QUOTE_SPLIT) else { return false };
        if st.phase == LoadPhase::Initialized { s.kernel.slots.get(&QUOTE).offered() }
        else { st.active_modal_open(s, true) || st.selection.as_ref().is_some_and(|sel| sel.is_valid(s)) }
    }

    pub(super) fn setup_waker(s: &mut App, w: Waker) {
        rune::split::set_stale_build_waker(w.clone());
        let schedule = build_poll_waker(s, poll);
        let ready = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&QUOTE_SPLIT);
            if st.phase == LoadPhase::Initialized { st.slot.value().copied() } else {
                st.window_waker = Some(w.clone());
                if !st.is_stale() { st.schedule_poll = Some(Arc::clone(&schedule)); st.slot.set_waker(schedule); }
                None
            }
        };
        if let Some(m) = ready { (m.init_state)(s, Some(w)); }
    }

    fn ensure_waker(s: &mut App) {
        let (need_poll, need_win) = s.kernel.slots.try_untracked(&QUOTE_SPLIT)
            .map_or((true, true), |st| (st.schedule_poll.is_none() && !st.is_stale(), st.window_waker.is_none()));
        if !need_poll && !need_win { return; }
        let win = if need_win { Tracked::untracked(&s.waker).clone() } else { None };
        if let Some(w) = &win { rune::split::set_stale_build_waker(w.clone()); }
        let schedule = if need_poll { Some(build_poll_waker(s, poll)) } else { None };
        let st = s.kernel.slots.get_or_default_mut_untracked(&QUOTE_SPLIT);
        if st.window_waker.is_none() { st.window_waker = win; }
        if st.schedule_poll.is_none() && !st.is_stale() && let Some(sched) = schedule {
            st.schedule_poll = Some(Arc::clone(&sched)); st.slot.set_waker(sched);
        }
    }

    fn schedule_poll_now(s: &App) {
        if let Some(schedule) = s.kernel.slots.try_untracked(&QUOTE_SPLIT).and_then(|st| st.schedule_poll.clone()) { schedule(); }
        else { s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); })); }
    }

    fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>) {
        let valid = due.filter(|d| d.is_finite());
        if let Some(st) = s.kernel.slots.try_untracked(&QUOTE_SPLIT) {
            match st.schedule_poll.as_ref() {
                Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, tx.clock()),
                None => st.wake_gate.disarm(),
            }
        }
        match valid { Some(d) => tx.wake_at_key(COMPOSER_QUOTE_WAKE_KEY, d), None => tx.cancel_wake(COMPOSER_QUOTE_WAKE_KEY) }
    }

    fn request_load(s: &mut App, allow_retry: bool, explicit: bool, mut tx: Option<&mut Tx>) {
        ensure_waker(s);
        let (changed, settled, need_later, active_due) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&QUOTE_SPLIT);
            let slot_stale = slot_failed_stale(&st.slot) == Some(true);
            let is_stale = matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_stale;
            let mut changed = false;
            if !is_stale {
                st.explicit_request |= explicit;
                match st.phase {
                    LoadPhase::Idle => { st.phase = LoadPhase::Requested { retry: false }; changed = true; }
                    LoadPhase::Failed { stale: false } if allow_retry => {
                        st.failure_toast_shown = false; st.wake_gate.disarm();
                        st.phase = LoadPhase::Requested { retry: true }; changed = true;
                    }
                    _ => {}
                }
            }
            let mut need_later = slot_stale && !matches!(st.phase, LoadPhase::Failed { stale: true }) && tx.is_none();
            if let LoadPhase::Requested { retry } = st.phase {
                match tx.as_deref_mut() {
                    Some(t) if !st.slot.is_waiting_retry() && st.slot.is_idle() => {
                        st.phase = LoadPhase::Requested { retry: false }; changed |= st.slot.load(t);
                    }
                    Some(t) if !st.slot.is_waiting_retry() && retry && slot_failed_stale(&st.slot) == Some(false) => {
                        st.phase = LoadPhase::Requested { retry: false }; changed |= st.slot.retry(t);
                    }
                    Some(_) => {}
                    None => need_later = true,
                }
            }
            (changed, st.slot.value().is_some() || st.slot.is_failed(), need_later, st.is_active().then(|| st.slot.next_wake_at()).flatten())
        };
        if changed { s.kernel.slots.touch(&QUOTE_SPLIT); }
        if need_later { schedule_poll_now(s); }
        else if let Some(tx) = tx {
            if settled { let _polled = poll(s, tx); }
            else { sync_wake(s, tx, active_due); if changed { wake_app(s); } }
        }
    }

    fn maybe_schedule_background_load(s: &App) {
        let Some(st) = s.kernel.slots.try_untracked(&QUOTE_SPLIT) else { return };
        if st.phase == LoadPhase::Idle && st.slot.is_idle() && !st.queued_bg_load.replace(true) {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| {
                if let Some(slot) = app.kernel.slots.try_untracked(&QUOTE_SPLIT) { slot.queued_bg_load.set(false); }
                if ready_module(app).is_none() { request_load(app, false, false, Some(tx)); }
            }));
        }
    }

    fn request_open(s: &mut App, key: u64, anchor: Option<Anchor>, mut tx: Option<&mut Tx>) {
        let Some(mut ctx) = begin_modal_origin(s, true, &mut tx) else { return };
        let _cancelled = crate::line_comments::split::lazy::cancel_pending(s, false, None);
        let prev_valid = s.kernel.slots.try_untracked(&QUOTE_SPLIT)
            .and_then(QuoteSplit::active_modal).is_some_and(|c| c.origin_valid(s, false));
        let (is_stale, was_open) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&QUOTE_SPLIT);
            let is_stale = st.is_stale();
            let prev = st.take_modal();
            let was_open = prev_valid && prev.is_some();
            ctx.inherit_focus(prev, prev_valid);
            let ctx = Box::new(ctx);
            if is_stale {
                st.phase = LoadPhase::Failed { stale: true }; st.explicit_request = false;
                st.clear_waker(); st.stale_modal = Some(StaleModal { ctx, key });
            } else { st.pending_open = Some(Box::new(PendingOpen { ctx, key, anchor })); }
            (is_stale, was_open)
        };
        s.kernel.slots.touch(&QUOTE_SPLIT);
        touch_quote(s);
        if is_stale {
            if let Some(t) = tx.as_deref_mut() { t.cancel_wake(COMPOSER_QUOTE_WAKE_KEY); }
            if !was_open { toast_load_failure(s, SURFACE_NAME, true); }
            return;
        }
        request_load(s, true, true, tx);
    }

    fn retry_load(s: &mut App, tx: &mut Tx) {
        let valid = s.kernel.slots.try_untracked(&QUOTE_SPLIT).is_some_and(|st| {
            st.pending_open.as_deref().is_some_and(|p| p.ctx.origin_valid(s, false)) && st.active_modal_item_exists(s, false)
        });
        if valid { request_load(s, true, true, Some(tx)); } else { let _cancelled = clear_pending(s, true, false, Some(tx)); }
    }
    fn on_bg_dismiss(s: &mut App, tx: &mut Tx) { let _cancelled = clear_pending(s, true, false, Some(tx)); }
    fn on_close_dismiss(s: &mut App, tx: &mut Tx) { let _cancelled = clear_pending(s, true, true, Some(tx)); }

    pub(crate) fn cancel_pending(s: &mut App, restore: bool, tx: Option<&mut Tx>) -> bool { clear_pending(s, false, restore, tx) }

    pub(super) fn clear_pending(s: &mut App, clear_selection: bool, restore: bool, mut tx: Option<&mut Tx>) -> bool {
        let (had_any, removed, disarm) = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&QUOTE_SPLIT) else { return false };
            let removed = st.take_modal();
            let had_sel = clear_selection && st.selection.take().is_some();
            if removed.is_some() { st.explicit_request = false; }
            if st.active_modal().is_none() { st.restore_unstarted_phase(); }
            let disarm = !st.is_active();
            if disarm { st.wake_gate.disarm(); }
            (removed.is_some() || had_sel, removed, disarm)
        };
        if !had_any { return false; }
        s.kernel.slots.touch(&QUOTE_SPLIT);
        touch_quote(s);
        if disarm && let Some(t) = tx.as_deref_mut() { t.cancel_wake(COMPOSER_QUOTE_WAKE_KEY); }
        if let Some(removed) = removed { restore_modal_focus(s, *removed, restore, tx); }
        true
    }

    pub(crate) fn forget_server(s: &mut App, key: &ServerKey) {
        let changed = {
            let Some(st) = s.kernel.slots.try_get_mut_untracked(&QUOTE_SPLIT) else { return };
            let mut changed = false;
            if st.active_modal().is_some_and(|c| c.belongs_to_server(key)) {
                st.explicit_request = false; changed |= st.take_modal().is_some();
            }
            if st.selection.as_ref().is_some_and(|sel| sel.origin().belongs_to_server(key)) { st.selection = None; changed = true; }
            if st.active_modal().is_none() { st.restore_unstarted_phase(); }
            if !st.is_active() { st.wake_gate.disarm(); }
            changed
        };
        if changed { s.kernel.slots.touch(&QUOTE_SPLIT); touch_quote(s); }
    }

    pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let now = tx.clock();
        let Some((needs_step, waiting, due, drop_modal, drop_sel)) = s.kernel.slots.try_untracked(&QUOTE_SPLIT).map(|st| {
            let waiting = st.slot.is_waiting_retry();
            let due = st.slot.next_wake_at();
            let failed_stale = slot_failed_stale(&st.slot);
            let recorded = match st.phase { LoadPhase::Failed { stale } => Some(stale), _ => None };
            let needs_step = st.phase != LoadPhase::Initialized && (
                (!waiting && (st.phase.is_requested() || st.slot.is_loading()))
                || (waiting && is_due(due, now))
                || (failed_stale.is_some() && failed_stale != recorded)
                || st.slot.value().is_some()
            );
            let drop_modal = st.active_modal().is_some_and(|c| !c.origin_valid(s, false)) || !st.active_modal_item_exists(s, false);
            let drop_sel = st.selection.as_ref().is_some_and(|sel| !sel.is_valid(s));
            (needs_step, waiting, due, drop_modal, drop_sel)
        }) else { return false };
        if !needs_step {
            let mut touched = false;
            if (drop_modal || drop_sel) && let Some(st) = s.kernel.slots.try_get_mut_untracked(&QUOTE_SPLIT) {
                if drop_modal { st.explicit_request = false; touched |= st.take_modal().is_some(); }
                if drop_sel { touched |= st.selection.take().is_some(); }
                if st.active_modal().is_none() { st.restore_unstarted_phase(); }
            }
            if waiting { sync_wake(s, tx, due); }
            if touched { s.kernel.slots.touch(&QUOTE_SPLIT); touch_quote(s); return true; }
            return false;
        }
        ensure_waker(s);
        let step = step_slot(s, tx, now, drop_modal, drop_sel);
        if step.changed { s.kernel.slots.touch(&QUOTE_SPLIT); }
        apply_step(s, step, tx)
    }

    fn step_slot(s: &mut App, tx: &mut Tx, now: f64, drop_modal: bool, drop_sel: bool) -> PollStep {
        let st = s.kernel.slots.get_or_default_mut_untracked(&QUOTE_SPLIT);
        let waiting = st.slot.is_waiting_retry();
        let drove = match (st.phase, waiting) {
            (LoadPhase::Requested { .. }, false) if st.slot.is_idle() => {
                st.phase = LoadPhase::Requested { retry: false }; st.slot.load(tx)
            }
            (LoadPhase::Requested { retry: true }, false) if slot_failed_stale(&st.slot) == Some(false) => {
                st.phase = LoadPhase::Requested { retry: false }; st.slot.retry(tx)
            }
            _ => false,
        };
        let poll_now = (!waiting && st.slot.is_loading()) || (waiting && is_due(st.slot.next_wake_at(), now)) || st.slot.value().is_some();
        let changed = drove || (poll_now && st.slot.poll(tx));
        if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready {
                st.phase = LoadPhase::Initialized; st.explicit_request = false;
                st.failure_toast_shown = false; st.queued_bg_load.set(false); st.clear_waker();
            }
            let pending_open = st.pending_open.take();
            let dropped_stale = st.stale_modal.take().is_some();
            return PollStep {
                changed: changed || became_ready || pending_open.is_some() || dropped_stale,
                outcome: Outcome::Ready { became_ready }, module: Some(module),
                waker: became_ready.then(|| st.window_waker.take()).flatten(),
                pending_open, pending_selection: st.selection.take(),
            };
        }
        let empty = |c, outcome| PollStep { changed: c, outcome, module: None, waker: None, pending_open: None, pending_selection: None };
        if let Some(stale) = slot_failed_stale(&st.slot) {
            st.queued_bg_load.set(false);
            if stale { st.clear_waker(); } else { st.wake_gate.disarm(); }
            let dropped_sel = (stale || drop_sel) && st.selection.take().is_some();
            let (dropped_modal, moved_stale) = if drop_modal {
                st.explicit_request = false; (st.take_modal().is_some(), false)
            } else if stale && let Some(p) = st.pending_open.take() {
                st.stale_modal = Some(StaleModal { ctx: p.ctx, key: p.key }); (false, true)
            } else { (false, false) };
            let next_phase = LoadPhase::Failed { stale };
            let transitioned = st.phase != next_phase;
            let show_toast = transitioned && !drop_modal && st.explicit_request && !st.failure_toast_shown;
            if transitioned { st.phase = next_phase; st.failure_toast_shown |= show_toast; st.explicit_request = false; }
            return empty(changed || dropped_sel || dropped_modal || moved_stale || transitioned, Outcome::Failed { stale, show_toast });
        }
        let dropped_sel = drop_sel && st.selection.take().is_some();
        let dropped_modal = if drop_modal { st.explicit_request = false; st.take_modal().is_some() } else { false };
        if st.active_modal().is_none() { st.restore_unstarted_phase(); }
        empty(changed || dropped_sel || dropped_modal, Outcome::Pending { active: st.is_active(), due: st.slot.next_wake_at() })
    }

    fn apply_step(s: &mut App, step: PollStep, tx: &mut Tx) -> bool {
        match step.outcome {
            Outcome::Pending { active, due } => {
                sync_wake(s, tx, active.then_some(due).flatten());
                if step.changed { wake_app(s); }
                step.changed
            }
            Outcome::Failed { stale, show_toast } => {
                sync_wake(s, tx, None);
                if step.changed { touch_quote(s); wake_app(s); }
                if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
                step.changed
            }
            Outcome::Ready { became_ready } => {
                sync_wake(s, tx, None);
                let Some(module) = step.module else { return step.changed };
                let mut replayed = false;
                if became_ready {
                    let waker = step.waker.or_else(|| Tracked::untracked(&s.waker).clone());
                    (module.init_state)(s, waker);
                    touch_quote(s);
                }
                if let Some(sel) = step.pending_selection { replayed |= replay_selection(s, module, sel, tx); }
                if let Some(open) = step.pending_open && open.ctx.origin_valid(s, false) {
                    let ok = s.kernel.slots.try_untracked(&QUOTE)
                        .and_then(|q| q.item(open.key)).is_some_and(|it| it.comment.quote().is_some());
                    if ok { (module.editor_open)(s, open.key, open.anchor); replayed = true; }
                }
                let changed = step.changed || became_ready || replayed;
                if changed { wake_app(s); }
                changed
            }
        }
    }

    fn clear_selection_if(s: &mut App, pred: impl FnOnce(&PendingSelection) -> bool) -> bool {
        let hit = s.kernel.slots.try_get_mut_untracked(&QUOTE_SPLIT).is_some_and(|st| {
            let matches_sel = st.selection.as_ref().is_some_and(pred);
            if matches_sel { st.selection = None; if st.active_modal().is_none() { st.restore_unstarted_phase(); } }
            matches_sel
        });
        if hit { s.kernel.slots.touch(&QUOTE_SPLIT); }
        hit
    }
    fn clear_timeline(s: &mut App) { let _cleared = clear_selection_if(s, |sel| matches!(sel, PendingSelection::Timeline { .. })); }
    fn clear_markdown(s: &mut App, path: &str, scroll_key: &str) -> bool {
        clear_selection_if(s, |sel| matches!(sel, PendingSelection::Markdown { path: p, scroll_key: sk, .. } if p == path && sk == scroll_key))
    }
    fn take_selection(s: &mut App) -> Option<PendingSelection> {
        let prev = {
            let st = s.kernel.slots.try_get_mut_untracked(&QUOTE_SPLIT)?;
            let prev = st.selection.take()?;
            if st.active_modal().is_none() { st.restore_unstarted_phase(); }
            prev
        };
        s.kernel.slots.touch(&QUOTE_SPLIT);
        Some(prev)
    }
    fn store_selection(s: &mut App, sel: PendingSelection, tx: &mut Tx) {
        let idle = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&QUOTE_SPLIT);
            st.selection = Some(sel);
            st.phase == LoadPhase::Idle && st.slot.is_idle()
        };
        s.kernel.slots.touch(&QUOTE_SPLIT);
        if idle { request_load(s, false, false, Some(tx)); }
    }
    fn attach_quote(s: &mut App, req: AttachQuote, tx: &mut Tx) {
        let (key, comment, anchor) = push_quote(s, req, tx);
        if comment { request_open(s, key, anchor, Some(tx)); } else { request_load(s, false, false, Some(tx)); }
    }
    fn toggle_quote_card(s: &mut App, key: u64, tx: &mut Tx) {
        tx.instant();
        if let Some(m) = ready_module(s) {
            if s.kernel.slots.get(&QUOTE).comment.key() == Some(key) {
                s.kernel.slots.get_mut(&QUOTE).keep_typed(); (m.editor_close)(s, false);
            } else { (m.editor_open)(s, key, None); }
            return;
        }
        if pending_card_key(s) == Some(key) { let _cancelled = cancel_pending(s, true, Some(tx)); }
        else { request_open(s, key, None, Some(tx)); }
    }

    pub(super) fn chips_unloaded(s: &App, p: &Pal, thread: Option<&str>) -> Vec<El> {
        let q = s.kernel.slots.get(&QUOTE);
        let items: Vec<_> = thread.map_or_else(|| q.items.iter().collect(), |id| q.thread_items(id).collect());
        if items.is_empty() { return Vec::new(); }
        let _slot = s.kernel.slots.try_get(&QUOTE_SPLIT);
        if split_pending::has_quote_card(&items) { maybe_schedule_background_load(s); }
        let active_lc = crate::line_comments::split::lazy::pending_card_key(s, false);
        split_pending::render_chips(s, p, q, items.into_iter(), pending_card_key(s), active_lc, toggle_quote_card, remove_quote_card)
    }

    pub(super) fn selection_changed_unloaded(s: &mut App, timeline: &str, change: &SelectionChange, tx: &mut Tx) {
        if change.dragging() { clear_timeline(s); tx.live_only(); return; }
        let Some(sel) = change.selection() else { clear_timeline(s); tx.live_only(); return; };
        let thread = QuoteHost::thread_takes_quotes(s, timeline).then_some(timeline);
        let Some(session) = thread.or_else(|| QuoteHost::quote_session(s)).map(str::to_owned) else { clear_timeline(s); tx.live_only(); return; };
        if !sel.truncated() && sel.text().trim().is_empty() { clear_timeline(s); tx.live_only(); return; }
        let unchanged = s.kernel.slots.try_untracked(&QUOTE_SPLIT).and_then(|st| st.selection.as_ref())
            .is_some_and(|prev| prev.is_same_timeline(&session, sel.truncated(), sel.backward(), sel.text()));
        if unchanged {
            if let Some(st) = s.kernel.slots.try_get_mut_untracked(&QUOTE_SPLIT)
                && let Some(PendingSelection::Timeline { change: prev_c, .. }) = &mut st.selection
            { *prev_c = change.clone(); }
            tx.live_only(); return;
        }
        s.sync_history();
        let origin = ActionOrigin::capture(s);
        store_selection(s, PendingSelection::Timeline { origin, session, change: change.clone() }, tx);
    }

    pub(super) fn markdown_selection_changed_unloaded(s: &mut App, sid: &str, path: &str, scroll_key: &str, up: SelectionUpdate<'_>, tx: &mut Tx) {
        if matches!(up, SelectionUpdate::Cleared) || QuoteHost::quote_session(s) != Some(sid) || !QuoteHost::markdown_quote_visible(s, sid, path) {
            if !clear_markdown(s, path, scroll_key) { tx.live_only(); }
            return;
        }
        match up {
            SelectionUpdate::Dragging => { let _cleared = clear_markdown(s, path, scroll_key); tx.live_only(); }
            SelectionUpdate::Selected { text, truncated, backward, ident, marks } => {
                if !truncated && text.trim().is_empty() { let _cleared = clear_markdown(s, path, scroll_key); tx.live_only(); return; }
                s.sync_history();
                let origin = ActionOrigin::capture(s);
                store_selection(s, PendingSelection::Markdown {
                    origin, session: sid.to_owned(), path: path.to_owned(),
                    scroll_key: scroll_key.to_owned(), text: text.into_owned(), truncated, backward, ident, marks,
                }, tx);
            }
            SelectionUpdate::Cleared => {}
        }
    }

    pub(super) fn selected_in_unloaded(s: &App, message: &str) -> Option<String> {
        s.kernel.slots.try_untracked(&QUOTE_SPLIT)?.selection.as_ref()?.selected_in(s, message)
    }
    pub(super) fn can_quote_active_markdown_unloaded(s: &App) -> bool {
        s.kernel.slots.try_get(&QUOTE_SPLIT).and_then(|st| st.selection.as_ref()).is_some_and(|sel| sel.can_quote_active_markdown(s))
    }
    pub(super) fn quote_active_markdown_unloaded(s: &mut App, tx: &mut Tx) -> bool {
        if !can_quote_active_markdown_unloaded(s) { return false; }
        let Some(PendingSelection::Markdown { path, text, marks, .. }) = take_selection(s) else { return false };
        let (clean, truncated) = quote_text(&text);
        if truncated || clean.is_empty() { return false; }
        attach_quote(s, AttachQuote { text: clean, source: Some(file_source(&path)), marks, comment: false, anchor: None, thread: None }, tx);
        true
    }
    /// The side thread the buffered selection is in.
    pub(crate) fn pending_thread(s: &App) -> Option<String> {
        let Some(PendingSelection::Timeline { session, .. }) = &s.kernel.slots.try_untracked(&QUOTE_SPLIT)?.selection else { return None };
        QuoteHost::thread_takes_quotes(s, session).then(|| session.clone())
    }
    pub(super) fn quote_selected_unloaded(s: &mut App, selected: &str, tx: &mut Tx) {
        let (clean, truncated) = quote_text(selected);
        let thread = pending_thread(s);
        if (QuoteHost::quote_session(s).is_none() && thread.is_none()) || truncated || clean.is_empty() { return; }
        let marks = split_pending::timeline_marks(take_selection(s));
        attach_quote(s, AttachQuote { text: clean, source: None, marks, comment: false, anchor: None, thread }, tx);
    }
    pub(super) fn quote_selected_from_unloaded(s: &mut App, selected: &str, src: Value, comment: bool, anchor: Option<Anchor>, tx: &mut Tx) {
        let (clean, truncated) = quote_text(selected);
        if QuoteHost::quote_session(s).is_none() || truncated || clean.is_empty() { return; }
        drop(take_selection(s));
        attach_quote(s, AttachQuote { text: clean, source: Some(src), marks: Vec::new(), comment, anchor: anchor.filter(|_| comment), thread: None }, tx);
    }
    pub(super) fn typed_unloaded(s: &mut App, tx: &mut Tx) {
        if take_selection(s).is_some() { tx.clear_text_selection(); }
    }

    pub(super) fn render_pending_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
        let Some(split) = s.kernel.slots.try_get(&QUOTE_SPLIT) else { return Vec::new() };
        let Some(ctx) = split.active_modal() else { return Vec::new() };
        if !ctx.origin_valid(s, true) || !split.active_modal_item_exists(s, true) { schedule_poll_now(s); return Vec::new(); }
        let Route::Session { server, .. } = &*s.route else { schedule_poll_now(s); return Vec::new(); };
        if !crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s)) { schedule_poll_now(s); return Vec::new(); }
        if split.slot.value().is_some() { schedule_poll_now(s); }
        let hud = crate::shell::focus_mode::enter_overlay_palette(s, cx);
        let p = &*hud;
        let body = LazyView::new(&split.slot).region("quote-split-region", t!("session.quote.addComment")).region_role("group")
            .placeholder(|| split_pending::skeleton(p))
            .failed(|err| split_pending::failed(p, err, SURFACE_NAME, retry_load, on_close_dismiss))
            .ready(|_| split_pending::skeleton(p))
            .finish().w_full();
        let preferred = split.active_anchor();
        split_pending::place(s, cx, p, &preferred, body, on_bg_dismiss, on_close_dismiss)
    }
}
