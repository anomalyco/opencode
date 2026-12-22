//! Dedicated lazy WebAssembly code-splitting boundary (`#[rune::split("annotations_ui")]`) for
//! interactive line-comment UI (inline comment cards, v1/v2 draft editors, floating selection
//! toolbar, editor state machine/mentions, and reveal/resync).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop calls
//! `opencode_feature_annotations::line_comments` directly, and unsplit `-Dev` web builds install
//! `CardsHooks` and mark `LineComments::set_ui_ready()` eagerly before Frame 0.
//! Per-window state lives inside [`ANNOTATIONS_SPLIT`] and shares its `App::deliverer()`-backed
//! poll waker (`0` new `App` fields, `0` extra `StateSlots`, `0` explicitly declared `WakeKey`s).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::Cell;
use std::sync::Arc;

use opencode_code_view::notes::Handoff;
use opencode_feature_annotations::line_comments::{
    self, Discarded, HostCast, LineCommentsHost, Range, Spot, machine, selection,
};
use opencode_feature_annotations::quote::comment::{Config, FieldEvent};
use rune::split::{SplitSlot, slot};
use rune::tracked::Paused;
use opencode_kit::servers::ServerKey;
use rune::{Cx, El, Mods, Tracked, Tx};
use rune_kit::diff::Side;
use session_view::palette::Pal;

use super::lazy::{
    SURFACE_NAME, ensure_waker, is_slot_stale, poll_both, replay_ui_pending, schedule_poll_now,
    touch_annotations,
};
use super::{ANNOTATIONS_SPLIT, AnnotationsSplit, LINE_COMMENTS};
use crate::{App, Route, Source};
use crate::surfaces::split::{
    ActionOrigin, LoadPhase, WakeGate, arm_deadline, slot_failed_stale, toast_load_failure,
    wake_app,
};

pub(crate) struct ModalOrigin {
    origin: ActionOrigin, route: Route, nav_index: usize, settings_open: bool,
    requires_composer: bool, narrow_view: Option<String>,
    restore_composer: bool, restore_focus: Option<String>,
}

impl ModalOrigin {
    pub(crate) fn belongs_to_server(&self, key: &ServerKey) -> bool { self.origin.belongs_to_server(key) }
    pub(crate) fn inherit_focus(&mut self, prev: Option<Box<Self>>, prev_valid: bool) {
        let Some(prev) = prev.filter(|_| prev_valid) else { return };
        self.restore_composer |= prev.restore_composer;
        if prev.restore_focus.is_some() { self.restore_focus = prev.restore_focus; }
    }
    pub(crate) fn origin_valid(&self, s: &App, tracked: bool) -> bool {
        let same_route = if tracked { *s.route == self.route } else { *Tracked::untracked(&s.route) == self.route };
        let nav_index = if tracked { s.nav.index() } else { Tracked::untracked(&s.nav).index() };
        let settings_open = if tracked { s.settings_open() }
            else { s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open()) };
        if !self.origin.matches_server(s) || !same_route || nav_index != self.nav_index || settings_open != self.settings_open { return false; }
        if let Some(sid) = self.origin.session.as_deref() && !self.origin.matches_target_session(s, sid) { return false; }
        let check_narrow = || match &self.narrow_view {
            Some(v) => s.narrow() && s.narrow_view() == v,
            None => !s.narrow(),
        };
        let same_narrow = if tracked { check_narrow() } else { let _paused = rune::tracked::Paused::new(); check_narrow() };
        if !same_narrow { return false; }
        if self.requires_composer {
            let ok = if tracked { !crate::location_missing::replaces_composer(s) }
                else { let _paused = rune::tracked::Paused::new(); !crate::location_missing::replaces_composer(s) };
            if !ok { return false; }
        }
        if !tracked { return true; }
        matches!(&*s.source, Source::Live { .. }) == self.origin.server.is_some()
            && self.origin.server.as_ref().is_none_or(|k| crate::servers::runtime::same_peer_key(k, crate::servers::runtime::active(s)))
    }
}

pub(crate) fn composer_dock_visible(s: &App, tracked: bool) -> bool {
    let check = || s.composer_mounted() && (!s.narrow() || s.narrow_view() == crate::narrow::CONVERSATION);
    if tracked { check() } else { let _paused = rune::tracked::Paused::new(); check() }
}

pub(crate) fn begin_modal_origin(s: &mut App, requires_composer: bool, tx: &mut Option<&mut Tx>) -> Option<ModalOrigin> {
    if !matches!(Tracked::untracked(&s.route), Route::Session { .. }) { return None; }
    if requires_composer && { let _paused = rune::tracked::Paused::new(); crate::location_missing::replaces_composer(s) } { return None; }
    let restore_focus = tx.as_deref().and_then(|t| t.focused()).map(str::to_owned).filter(|k| !matches!(
        k.as_str(),
        "annotations-split-retry" | "annotations-split-reload" | "annotations-split-close"
            | "quote-split-retry" | "quote-split-reload" | "quote-split-close"
    ));
    let restore_composer = Tracked::untracked(&s.composer).focused;
    if Tracked::untracked(&s.composer).is_composing() { s.composer.cancel_composition(); }
    if restore_composer { s.composer.focused = false; }
    if let Some(t) = tx.as_deref_mut() && t.focused() == Some("prompt") { t.blur(); }
    // Flush any same-tick route move before capturing `ActionOrigin::nav_index`.
    s.sync_history();
    let origin = { let _paused = rune::tracked::Paused::new(); ActionOrigin::capture(s) };
    let (route, nav_index) = (Tracked::untracked(&s.route).clone(), Tracked::untracked(&s.nav).index());
    let settings_open = s.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open());
    let narrow_view = { let _paused = rune::tracked::Paused::new(); s.narrow().then(|| s.narrow_view().to_owned()) };
    Some(ModalOrigin { origin, route, nav_index, settings_open, requires_composer, narrow_view, restore_composer, restore_focus })
}

pub(crate) fn restore_modal_focus(s: &mut App, ctx: ModalOrigin, restore: bool, tx: Option<&mut Tx>) {
    if !restore || !ctx.origin_valid(s, false) { return; }
    if ctx.restore_composer && composer_dock_visible(s, false) && s.fixture_run.stage.is_none() {
        s.composer.focused = true;
        if let Some(tx) = tx { tx.focus("prompt", false); }
    } else if let Some(key) = ctx.restore_focus && let Some(tx) = tx {
        tx.return_focus(key, tx.focus_visible());
    }
}

type UiTextSelectionFn = for<'a> fn(
    &line_comments::host::Notes,
    &mut dyn LineCommentsHost,
    &str,
    bool,
    Option<(&'a str, Range, bool)>,
    &mut Tx,
);

/// `Copy` vtable of bare `&dyn LineCommentsHost` / `HostCast<App>` function pointers returned
/// across `#[rune::split("annotations_ui")]`, keeping the sole `<App as LineCommentsHost>` vtable
/// inside `annotations.wasm`.
#[derive(Clone, Copy)]
pub(super) struct AnnotationsUiModule {
    pub(super) annotations: fn(&App, &Pal, &Spot, Side, u32, HostCast<App>) -> Vec<El>,
    pub(super) selection_toolbar: fn(&App, &Pal, &mut Cx<App>, HostCast<App>) -> Option<El>,
    pub(super) selection_dispatch: fn(&mut dyn LineCommentsHost, selection::Event, &mut Tx) -> bool,
    pub(super) restore_discarded: fn(&mut dyn LineCommentsHost, Discarded, &mut Tx),
    pub(super) line_comment: fn(&mut dyn LineCommentsHost, &Spot, machine::Event, &mut Tx),
    pub(super) line_comment_field: fn(&mut dyn LineCommentsHost, &Spot, FieldEvent, &mut Tx) -> bool,
    pub(super) line_comment_config: fn(&dyn LineCommentsHost, &Spot) -> Config,
    pub(super) modifiers: fn(&mut dyn LineCommentsHost, Mods, &mut Tx) -> bool,
    pub(super) poll: fn(&mut dyn LineCommentsHost, &mut Tx) -> bool,
    pub(super) handoff: fn(&line_comments::host::Notes, &mut dyn LineCommentsHost, &str, Handoff, &mut Tx),
    pub(super) plus: fn(&line_comments::host::Notes, &mut dyn LineCommentsHost, &str, Option<Side>, u32, &mut Tx),
    pub(super) text_selection: UiTextSelectionFn,
    pub(super) resync_stamp: fn(&App) -> u64,
}

fn build_module() -> AnnotationsUiModule {
    AnnotationsUiModule {
        annotations: line_comments::view::annotations_with::<App>,
        selection_toolbar: selection::toolbar_with::<App>,
        selection_dispatch: selection::dispatch,
        restore_discarded: line_comments::restore_discarded_comment,
        line_comment: line_comments::line_comment,
        line_comment_field: line_comments::line_comment_field,
        line_comment_config: line_comments::line_comment_config,
        modifiers: line_comments::modifiers,
        poll: line_comments::poll,
        handoff: line_comments::host::handoff_dyn,
        plus: line_comments::host::plus_dyn,
        text_selection: line_comments::host::text_selection_dyn,
        resync_stamp: super::super::selection_resync_stamp_impl,
    }
}

// `#[rune::split]` splices the body block into `async move { $block }` for both the native wrapper
// and the generated `const _: ()` wasm32 export (without forwarding outer `fn` attributes there).
#[allow(unused_braces)]
mod loader {
    use super::{AnnotationsUiModule, build_module};

    #[rune::split("annotations_ui")]
    pub(super) async fn load_annotations_ui_module() -> AnnotationsUiModule { build_module() }
}

/// Per-window loader slot and lazy state for `annotations_ui` stored inside [`ANNOTATIONS_SPLIT`].
pub(super) struct UiSplit {
    pub(super) slot: SplitSlot<AnnotationsUiModule>,
    pub(super) phase: LoadPhase,
    wake_gate: Arc<WakeGate>,
    queued_bg_load: Cell<bool>,
    pub(super) explicit_request: bool,
    pub(super) failure_toast_shown: bool,
}

impl Default for UiSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_annotations_ui_module),
            phase: LoadPhase::Idle,
            wake_gate: Arc::default(),
            queued_bg_load: Cell::new(false),
            explicit_request: false,
            failure_toast_shown: false,
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; disarm deadline timers and detach the slot waker.
impl Drop for UiSplit {
    fn drop(&mut self) {
        self.wake_gate.disarm();
        self.slot.clear_waker();
    }
}

#[inline]
pub(super) fn ready_module(s: &App) -> Option<AnnotationsUiModule> {
    let st = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT)?;
    (st.ui.phase == LoadPhase::Initialized).then(|| st.ui.slot.value().copied()).flatten()
}

#[inline]
pub(super) fn is_stale(st: &AnnotationsSplit) -> bool {
    matches!(st.ui.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.ui.slot) == Some(true)
}

#[inline]
pub(super) fn is_any_stale(st: &AnnotationsSplit) -> bool {
    is_slot_stale(st) || is_stale(st)
}

pub(super) fn mark_stale(st: &mut AnnotationsSplit) {
    st.ui.phase = LoadPhase::Failed { stale: true };
    st.ui.wake_gate.disarm();
}

pub(super) fn restore_unstarted_phase(st: &mut AnnotationsSplit) {
    if st.lazy.active_modal().is_none() {
        st.ui.explicit_request = false;
    }
    if st.ui.phase.is_requested() && !st.ui.slot.is_loading() && !st.ui.slot.is_waiting_retry() {
        if let Some(stale) = slot_failed_stale(&st.ui.slot) {
            st.ui.phase = LoadPhase::Failed { stale };
        } else if !st.lazy.has_ui_work() && !st.ui.queued_bg_load.get() {
            st.ui.phase = LoadPhase::Idle;
        }
    }
}

fn sync_wake_timer(s: &App, now: f64) {
    let Some(st) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT) else { return };
    let Some(due) = st.ui.slot.next_wake_at().filter(|d| d.is_finite()) else {
        st.ui.wake_gate.disarm();
        return;
    };
    if let Some(schedule) = st.lazy.schedule_poll.as_ref() {
        arm_deadline(&st.ui.wake_gate, schedule, Some(due), now);
    }
}

/// Schedules a coalesced background download of `annotations_ui` when a rendered code or diff line
/// has a saved comment or active draft while `annotations_ui` is still idle.
pub(super) fn maybe_schedule_background_load(s: &App) {
    let Some(st) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT) else { return };
    if st.ui.phase != LoadPhase::Idle || !st.ui.slot.is_idle() || st.ui.queued_bg_load.get() {
        return;
    }
    st.ui.queued_bg_load.set(true);
    let _paused = Paused::new();
    s.later(Box::new(|app: &mut App, tx: &mut Tx| {
        if let Some(st) = app.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT) {
            st.ui.queued_bg_load.set(false);
        }
        if ready_module(app).is_none() {
            request_load(app, false, false, Some(tx));
        }
    }));
}

pub(super) fn request_load(s: &mut App, allow_retry: bool, explicit: bool, mut tx: Option<&mut Tx>) {
    if ready_module(s).is_some() { return; }
    ensure_waker(s);
    let (changed, settled, need_later) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        let slot_stale = slot_failed_stale(&st.ui.slot) == Some(true);
        let stale = matches!(st.ui.phase, LoadPhase::Failed { stale: true }) || slot_stale;
        if !stale && !is_slot_stale(st) {
            st.ui.explicit_request |= explicit;
        }
        let mut changed = false;
        match st.ui.phase {
            LoadPhase::Idle => {
                st.ui.phase = LoadPhase::Requested { retry: false };
                changed = true;
            }
            LoadPhase::Failed { stale: false } if allow_retry && !slot_stale => {
                st.ui.failure_toast_shown = false;
                st.ui.wake_gate.disarm();
                st.ui.phase = LoadPhase::Requested { retry: true };
                changed = true;
            }
            LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { .. } => {}
        }
        let mut need_later = false;
        if let LoadPhase::Requested { retry } = st.ui.phase && !st.ui.slot.is_waiting_retry() {
            match tx.as_deref_mut() {
                Some(tx) if st.ui.slot.is_idle() => {
                    st.ui.phase = LoadPhase::Requested { retry: false };
                    changed |= st.ui.slot.load(tx);
                }
                Some(tx) if retry && slot_failed_stale(&st.ui.slot) == Some(false) => {
                    st.ui.phase = LoadPhase::Requested { retry: false };
                    changed |= st.ui.slot.retry(tx);
                }
                Some(_) => {}
                None => need_later = true,
            }
        }
        (changed, st.ui.slot.value().is_some() || st.ui.slot.is_failed(), need_later)
    };
    if changed { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); }
    if need_later {
        schedule_poll_now(s);
    } else if let Some(tx) = tx {
        if settled {
            let _polled = poll_both(s, tx);
        } else {
            sync_wake_timer(s, tx.clock());
            if changed { wake_app(s); }
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending { loading: bool },
    Failed { stale: bool, show_toast: bool },
    Ready { became_ready: bool },
}

fn needs_poll_step(st: &AnnotationsSplit) -> bool {
    if st.ui.phase == LoadPhase::Initialized { return false; }
    let recorded = match st.ui.phase {
        LoadPhase::Failed { stale } => Some(stale),
        _ => None,
    };
    let failed = slot_failed_stale(&st.ui.slot);
    st.ui.slot.is_loading()
        || st.ui.slot.is_waiting_retry()
        || st.ui.phase.is_requested()
        || st.ui.slot.value().is_some()
        || (failed.is_some() && failed != recorded)
}

fn step_slot(s: &mut App, tx: &mut Tx) -> (bool, Outcome) {
    let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
    let mut changed = false;
    if let LoadPhase::Requested { retry } = st.ui.phase && !st.ui.slot.is_waiting_retry() {
        if st.ui.slot.is_idle() {
            st.ui.phase = LoadPhase::Requested { retry: false };
            changed |= st.ui.slot.load(tx);
        } else if retry && slot_failed_stale(&st.ui.slot) == Some(false) {
            st.ui.phase = LoadPhase::Requested { retry: false };
            changed |= st.ui.slot.retry(tx);
        }
    }
    changed |= st.ui.slot.poll(tx);
    if st.ui.slot.value().is_some() {
        let became_ready = st.ui.phase != LoadPhase::Initialized;
        if became_ready {
            st.ui.phase = LoadPhase::Initialized;
            st.ui.explicit_request = false;
            st.ui.failure_toast_shown = false;
            st.ui.wake_gate.disarm();
        }
        return (changed || became_ready, Outcome::Ready { became_ready });
    }
    if let Some(stale) = slot_failed_stale(&st.ui.slot) {
        st.ui.wake_gate.disarm();
        let mut cleared = false;
        let mut moved_stale = false;
        if stale {
            cleared |= st.lazy.clear_deferred_ui();
            moved_stale |= st.lazy.move_pending_to_stale();
        }
        let next_phase = LoadPhase::Failed { stale };
        let transitioned = st.ui.phase != next_phase;
        let ann_stale = is_slot_stale(st);
        let has_intent = st.ui.explicit_request || st.lazy.explicit_request || st.lazy.active_modal().is_some();
        let show_toast = if stale {
            transitioned && has_intent && !st.lazy.stale_toast_shown
        } else {
            transitioned && st.ui.explicit_request && !st.ui.failure_toast_shown && !st.lazy.failure_toast_shown && !ann_stale
        };
        if transitioned {
            st.ui.phase = next_phase;
            if stale {
                st.lazy.stale_toast_shown |= show_toast;
            } else {
                st.ui.failure_toast_shown |= show_toast;
            }
            st.ui.explicit_request = false;
        }
        return (changed || cleared || moved_stale || transitioned, Outcome::Failed { stale, show_toast });
    }
    let loading = st.ui.slot.is_loading() || st.ui.slot.is_waiting_retry() || st.ui.slot.next_wake_at().is_some();
    (changed, Outcome::Pending { loading })
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if !s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(needs_poll_step) {
        return false;
    }
    let (changed, outcome) = step_slot(s, tx);
    if changed { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); }
    match outcome {
        Outcome::Pending { loading } => {
            if loading {
                sync_wake_timer(s, tx.clock());
            } else if let Some(st) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT) {
                st.ui.wake_gate.disarm();
            }
            changed
        }
        Outcome::Failed { stale, show_toast } => {
            if changed { touch_annotations(s); }
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
            changed
        }
        Outcome::Ready { became_ready } => {
            if became_ready {
                if s.kernel.slots.contains(&LINE_COMMENTS) {
                    s.kernel.slots.get_mut(&LINE_COMMENTS).set_ui_ready();
                }
                touch_annotations(s);
                tx.invalidate_memos_by_prefix("");
                tx.instant();
            }
            let mut replayed = replay_ui_pending(s, tx);
            if became_ready && let Some(m) = super::ready_module(s) {
                replayed |= (m.lc_poll)(s, tx);
            }
            changed || became_ready || replayed
        }
    }
}
