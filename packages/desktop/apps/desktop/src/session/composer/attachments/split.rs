//! Lazy Wasm split boundary (`#[rune::split("composer_input")]`) for
//! `opencode-feature-composer-input` slash commands and suggestion/history views. Binary
//! attachments, uploads, file handles, and drag-and-drop overlay rendering live in their own
//! `#[rune::split("composer_attachments")]` chunk via `attach_split`.
//!
//! Lightweight state slots (`SUGGEST`, `SHIFT_HELD`, `ALT_HELD`), `Attach`, `Slash`, `Dropzone`,
//! synchronous drag-drop eligibility checks (`accepts_attachments`, `accepts_drop`), inert empty
//! `drop-layer` rendering, `slash_query`/`slash_active`/`directory_active`, and `session_view`
//! attachment helpers remain in `main.wasm` with zero `dyn *Host` vtable references. On native
//! desktop and unsplit web builds, [`eager_module`] returns the initialized `Copy` vtable
//! synchronously in zero frames.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod actions;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod attach_split;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod pending;
mod vtable;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_kernel::Slot;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, Waker};

use crate::App;
use crate::surfaces::split::LoadPhase;
pub(crate) use vtable::ComposerInputModule;

/// Per-window split slot and lazy coordination state (`0` new `App` fields).
pub(super) static COMPOSER_INPUT_SPLIT: Slot<ComposerInputSplit> = Slot::new_untracked_mut();

/// Per-window loader slot and lazy coordination state stored in [`COMPOSER_INPUT_SPLIT`].
pub(crate) struct ComposerInputSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<ComposerInputModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy: lazy::State,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    attach: attach_split::AttachSplit,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for ComposerInputSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_composer_input_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            lazy: lazy::State::default(),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            attach: attach_split::AttachSplit::default(),
            phase: LoadPhase::Idle,
        }
    }
}

#[rune::split("composer_input")]
pub(crate) async fn load_composer_input_module() -> ComposerInputModule {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    opencode_feature_composer_input::slash::register_unicode_requester(lazy::request_unicode_for_slash);
    vtable::build_module()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn eager_module() -> ComposerInputModule {
    static MOD: OnceLock<ComposerInputModule> = OnceLock::new();
    *MOD.get_or_init(vtable::build_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_input_module(s: &App) -> Option<ComposerInputModule> {
    let st = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<ComposerInputModule> {
    if let Some(m) = ready_input_module(s) {
        return Some(m);
    }
    // Expose `attach_only_module` while `composer_attachments` is unsettled (so untouched
    // `dropzone::hover(false)` cancels cold hover loads synchronously with `&mut Tx`) or while an
    // upload is active with `composer_attachments` ready (so untouched `App::cancel_upload` works
    // without loading `composer_input`). `slash_prefetch_ready` checks `ready_input_module`.
    if attach_split::is_unsettled(s) {
        return Some(vtable::attach_only_module());
    }
    let has_uploads = !rune::Tracked::untracked(s.composer_ext.attach.queue_tracked()).uploads.is_empty();
    if has_uploads && attach_split::ready_module(s).is_some() {
        return Some(vtable::attach_only_module());
    }
    None
}

/// Wires the window waker (and, on split `wasm32`, a `jobs.poll`-backed `App::deliverer` wake so
/// chunk completion and deadlines run even when composer systems are gated by `SKIP_QUIET`,
/// `SKIP_DROPZONE_QUIET`, or `SKIP_SLASH_IDLE`).
pub(super) fn setup_waker(s: &mut App, w: Waker) {
    rune::split::set_stale_build_waker(w.clone());
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        lazy::setup_waker(s, w.clone());
        attach_split::setup_waker(s, w);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        #[cfg(target_arch = "wasm32")]
        let _eager = eager_module();
        let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT);
        st.slot.set_waker(w);
        st.phase = LoadPhase::Initialized;
    }
}

pub(super) fn render_slash_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    let hud = crate::shell::focus_mode::enter_overlay_palette(s, cx);
    let p = &*hud;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if lazy::input_ready_tracked(s).is_none() {
        return lazy::render_pending_overlay(s, p, cx, pending::PopoverSlot::Slash);
    }
    crate::slash::commands_view(s, p, cx).into_iter().collect()
}

pub(super) fn render_directory_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    let hud = crate::shell::focus_mode::enter_overlay_palette(s, cx);
    let p = &*hud;
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().directory_view)(s, p, cx).into_iter().collect()
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::input_ready_tracked(s).and_then(|m| (m.directory_view)(s, p, cx)).into_iter().collect()
}

pub(super) fn render_history_overlay(s: &App, cx: &Cx<App>) -> Vec<El> {
    let hud = crate::shell::focus_mode::enter_overlay_palette(s, cx);
    let p = &*hud;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if lazy::input_ready_tracked(s).is_none() {
        return lazy::render_pending_overlay(s, p, cx, pending::PopoverSlot::History);
    }
    crate::suggestions::history::view(s, p, cx).into_iter().collect()
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod lazy {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use rune::{Cx, El, Key, KeyEvent, Tracked, Tx, Waker};
    use session_view::palette::Pal;

    use super::attach_split;
    use super::pending::{
        ComposerOrigin, InputTrigger, PendingSlash, PendingSuggest, PopoverSlot, SURFACE_NAME,
        StalePopover, WakeGate, arm_wake_timer, can_fetch_catalog, composer_visible,
        render_popover, replay_suggest, try_dispatch_slash,
    };
    use super::{
        COMPOSER_INPUT_SPLIT, ComposerInputModule, ComposerInputSplit, ready_input_module,
        ready_module, vtable,
    };
    use crate::App;
    use crate::jobs::Apply;
    use crate::suggestions::SUGGEST;
    use crate::surfaces::split::{LoadPhase, slot_failed_stale, toast_load_failure, wake_app};

    #[derive(Default)]
    pub(super) struct State {
        schedule_poll: Option<Waker>,
        app_waker: Option<Waker>,
        slash_waker: Option<Waker>,
        wake_gate: Arc<WakeGate>,
        pending_suggest: Option<PendingSuggest>,
        stale_popover: Option<StalePopover>,
        pending_slash: Option<PendingSlash>,
        awaiting_slash: Option<PendingSlash>,
        explicit_request: bool,
        failure_toast_shown: bool,
    }

    impl State {
        fn has_replayable_pending(&self) -> bool {
            self.pending_suggest.is_some() || self.pending_slash.is_some()
        }

        fn active_popover(&self, s: &App, tracked: bool) -> Option<PopoverSlot> {
            if let Some(p) = self.pending_suggest.as_ref()
                && let Some(slot) = p.popover_slot()
                && p.is_valid(s, tracked)
            {
                return Some(slot);
            }
            self.stale_popover.as_ref().filter(|st| st.is_valid(s, tracked)).map(|st| st.slot)
        }
    }

    #[derive(Clone, Copy)]
    enum Outcome {
        Pending { loading: bool },
        Failed { stale: bool, show_toast: bool },
        Ready { became_ready: bool },
    }

    #[derive(Clone, Copy, Default)]
    struct DropFlags {
        suggest: bool,
        stale: bool,
        slash: bool,
        awaiting: bool,
    }

    impl DropFlags {
        fn any(self) -> bool {
            self.suggest || self.stale || self.slash || self.awaiting
        }
    }

    struct PollStep {
        changed: bool,
        outcome: Outcome,
        module: Option<ComposerInputModule>,
        app_waker: Option<Waker>,
        slash_waker: Option<Waker>,
        pending_suggest: Option<PendingSuggest>,
        pending_slash: Option<PendingSlash>,
    }

    fn empty_step(changed: bool, outcome: Outcome) -> PollStep {
        PollStep {
            changed,
            outcome,
            module: None,
            app_waker: None,
            slash_waker: None,
            pending_suggest: None,
            pending_slash: None,
        }
    }

    fn is_slot_stale(st: &ComposerInputSplit) -> bool {
        matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
    }

    fn restore_phase_if_idle(st: &mut ComposerInputSplit) {
        if st.lazy.has_replayable_pending() {
            return;
        }
        st.lazy.explicit_request = false;
        if st.phase.is_requested() && !st.slot.is_loading() && !st.slot.is_waiting_retry() {
            st.phase = slot_failed_stale(&st.slot).map_or(LoadPhase::Idle, |stale| LoadPhase::Failed { stale });
        }
    }

    fn drive_requested(st: &mut ComposerInputSplit, tx: &mut Tx) -> bool {
        let LoadPhase::Requested { retry } = st.phase else { return false };
        if st.slot.is_idle() {
            st.phase = LoadPhase::Requested { retry: false };
            return st.slot.load(tx);
        }
        if retry && slot_failed_stale(&st.slot) == Some(false) {
            st.phase = LoadPhase::Requested { retry: false };
            return st.slot.retry(tx);
        }
        false
    }

    fn mark_stale(st: &mut ComposerInputSplit) -> bool {
        let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
        st.phase = LoadPhase::Failed { stale: true };
        st.lazy.explicit_request = false;
        st.lazy.wake_gate.disarm();
        let had_slash = st.lazy.pending_slash.take().is_some();
        let mut had_suggest = false;
        if let Some(p) = st.lazy.pending_suggest.take() {
            had_suggest = true;
            if let Some(slot) = p.popover_slot() {
                let from_input = p.is_input();
                st.lazy.stale_popover = Some(StalePopover { origin: p.into_origin(), slot, from_input });
            }
        }
        !was_stale || had_slash || had_suggest
    }

    fn drop_flags(st: &mut ComposerInputSplit, flags: DropFlags) -> bool {
        let mut changed = false;
        if flags.suggest { changed |= st.lazy.pending_suggest.take().is_some(); }
        if flags.stale { changed |= st.lazy.stale_popover.take().is_some(); }
        if flags.slash { changed |= st.lazy.pending_slash.take().is_some(); }
        if flags.awaiting { changed |= st.lazy.awaiting_slash.take().is_some(); }
        if changed { restore_phase_if_idle(st); }
        changed
    }

    fn clear_flags(s: &mut App, flags: DropFlags) {
        if s.kernel.slots.try_get_mut_untracked(&COMPOSER_INPUT_SPLIT).is_some_and(|st| drop_flags(st, flags)) {
            s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT);
        }
    }

    #[inline]
    pub(super) fn input_ready_tracked(s: &App) -> Option<ComposerInputModule> {
        let st = s.kernel.slots.get(&COMPOSER_INPUT_SPLIT);
        (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
    }

    #[inline]
    pub(crate) fn ready_tracked(s: &App) -> Option<ComposerInputModule> {
        let st = s.kernel.slots.get(&COMPOSER_INPUT_SPLIT);
        if st.phase == LoadPhase::Initialized {
            return st.slot.value().copied();
        }
        match st.attach.ready_module() {
            Some(_) => Some(vtable::attach_only_module()),
            None => None,
        }
    }

    pub(super) fn setup_waker(s: &mut App, w: Waker) {
        let queued = Arc::new(AtomicBool::new(false));
        let deliver = Mutex::new(s.deliverer());
        let schedule: Waker = Arc::new(move || {
            if queued.swap(true, Ordering::AcqRel) { return; }
            let clear = Arc::clone(&queued);
            let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| {
                clear.store(false, Ordering::Release);
                let _polled = poll_input(app, tx);
            });
            match deliver.lock() {
                Ok(send) => send(job),
                Err(poisoned) => (poisoned.into_inner())(job),
            }
        });
        let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT);
        st.lazy.app_waker = Some(w);
        st.lazy.schedule_poll = Some(Arc::clone(&schedule));
        st.slot.set_waker(schedule);
    }

    pub(crate) fn store_slash_waker(s: &mut App, w: Waker) {
        if let Some(m) = ready_input_module(s) {
            (m.slash_set_waker)(s, w);
            return;
        }
        s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT).lazy.slash_waker = Some(w);
    }

    fn has_active_slash_query(s: &App) -> bool {
        s.kernel
            .slots
            .try_untracked(&SUGGEST)
            .is_some_and(|sg| sg.state.commands().is_some_and(|l| !l.query.trim().is_empty()))
    }

    fn on_unicode_settled(s: &App) {
        if !opencode_search::has_unicode_ops() || !has_active_slash_query(s) {
            return;
        }
        s.later(Box::new(|app: &mut App, tx: &mut Tx| {
            if has_active_slash_query(app) {
                tx.instant();
                app.refresh_suggestions(tx);
                app.kernel.slots.touch(&SUGGEST);
            }
        }));
    }

    pub(super) fn request_unicode_for_slash() {
        let _settled = crate::workspace::search::unicode_split::wait_settled(on_unicode_settled);
    }

    fn schedule_poll_now(s: &App) {
        if let Some(schedule) = s
            .kernel
            .slots
            .try_untracked(&COMPOSER_INPUT_SPLIT)
            .and_then(|st| st.lazy.schedule_poll.clone())
        {
            schedule();
        } else {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll_input(app, tx); }));
        }
    }

    fn sync_wake_timer(s: &App, now: f64) {
        let Some(st) = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT) else { return };
        let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite()) else {
            st.lazy.wake_gate.disarm();
            return;
        };
        if let Some(schedule) = st.lazy.schedule_poll.clone() {
            arm_wake_timer(&st.lazy.wake_gate, schedule, due, now);
        }
    }

    pub(super) fn request_load(s: &mut App, explicit: bool, mut tx: Option<&mut Tx>) {
        if ready_input_module(s).is_some() { return; }
        let needs_waker = s
            .kernel
            .slots
            .try_untracked(&COMPOSER_INPUT_SPLIT)
            .is_none_or(|st| st.lazy.schedule_poll.is_none());
        if needs_waker && let Some(w) = Tracked::untracked(&s.waker).clone() {
            setup_waker(s, w);
        }
        let (changed, settled, became_stale) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT);
            let (mut changed, mut became_stale) = (false, false);
            if is_slot_stale(st) {
                if explicit {
                    became_stale = mark_stale(st);
                    changed |= became_stale;
                }
            } else {
                st.lazy.explicit_request |= explicit;
                match st.phase {
                    LoadPhase::Idle => { st.phase = LoadPhase::Requested { retry: false }; changed = true; }
                    LoadPhase::Failed { stale: false } if explicit => {
                        st.lazy.failure_toast_shown = false;
                        st.lazy.wake_gate.disarm();
                        st.phase = LoadPhase::Requested { retry: true };
                        changed = true;
                    }
                    LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { .. } => {}
                }
                if let Some(tx_ref) = tx.as_deref_mut() {
                    changed |= drive_requested(st, tx_ref);
                }
            }
            (changed, st.slot.value().is_some() || st.slot.is_failed(), became_stale)
        };
        if changed { s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT); }
        if became_stale { toast_load_failure(s, SURFACE_NAME, true); return; }
        if let Some(tx_ref) = tx {
            if settled {
                let _polled = poll_input(s, tx_ref);
            } else {
                sync_wake_timer(s, tx_ref.clock());
                if changed { wake_app(s); }
            }
        } else if changed || settled {
            schedule_poll_now(s);
            wake_app(s);
        }
    }

    /// The ready `composer_input` module for a `/` picker outside the composer, requesting its
    /// load when absent (never `attach_only_module`). `retry` also retries a failed load.
    pub(crate) fn ensure_input_module(s: &mut App, retry: bool, tx: &mut Tx) -> Option<ComposerInputModule> {
        request_load(s, retry, Some(tx));
        ready_input_module(s)
    }

    pub(crate) fn request_background_load(s: &mut App, tx: &mut Tx) {
        attach_split::request_load(s, false, Some(tx));
    }

    pub(crate) fn maybe_schedule_background_load(s: &App) {
        attach_split::maybe_schedule_background_load(s);
    }

    pub(super) fn enqueue_slash(s: &mut App, pending: PendingSlash, tx: &mut Tx) {
        let stale = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT);
            if is_slot_stale(st) { let _changed = mark_stale(st); true }
            else { st.lazy.pending_slash = Some(pending); false }
        };
        s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT);
        if stale { toast_load_failure(s, SURFACE_NAME, true); } else { request_load(s, true, Some(tx)); }
    }

    thread_local! {
        static FORCE_SLASH_FETCH: Cell<bool> = const { Cell::new(false) };
    }

    pub(crate) fn forcing_slash_fetch() -> bool {
        FORCE_SLASH_FETCH.with(Cell::get)
    }

    /// Runs `poll_commands` while temporarily permitting `GET /api/command` on empty-directory
    /// live drafts so explicit `/` submits and picks do not skip catalog validation.
    pub(crate) fn poll_commands_for_catalog(s: &mut App, m: ComposerInputModule, tx: &mut Tx) -> bool {
        struct Reset(bool);
        impl Drop for Reset {
            fn drop(&mut self) {
                FORCE_SLASH_FETCH.with(|flag| flag.set(self.0));
            }
        }
        let changed = {
            let _reset = Reset(FORCE_SLASH_FETCH.with(|flag| flag.replace(true)));
            (m.poll_commands)(s, tx)
        };
        crate::tick::record_slash_poll_stamp(s);
        changed
    }

    pub(crate) fn has_pending_attach(s: &App) -> bool {
        attach_split::has_pending_attach(s)
    }

    pub(super) fn queue_suggest(
        s: &mut App,
        dedup_trigger: Option<InputTrigger>,
        build: impl FnOnce(Box<ComposerOrigin>) -> PendingSuggest,
        tx: &mut Tx,
    ) {
        if !composer_visible(s, false) { cancel_suggest(s); return; }
        if let Some(trigger) = dedup_trigger {
            let same_valid = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT).is_some_and(|st| {
                matches!(st.lazy.pending_suggest.as_ref(), Some(PendingSuggest::Input { trigger: cur, .. }) if *cur == trigger)
                    && st.lazy.pending_suggest.as_ref().is_some_and(|p| p.is_valid(s, false))
            });
            if same_valid { return; }
        }
        let item = build(Box::new(ComposerOrigin::capture(s)));
        let stale = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT);
            st.lazy.pending_suggest = Some(item);
            st.lazy.stale_popover = None;
            if is_slot_stale(st) { let _changed = mark_stale(st); true } else { false }
        };
        s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT);
        if stale { toast_load_failure(s, SURFACE_NAME, true); } else { request_load(s, true, Some(tx)); }
    }

    pub(super) fn cancel_input_suggest(s: &mut App) {
        let (drop_suggest, drop_stale) = s
            .kernel
            .slots
            .try_untracked(&COMPOSER_INPUT_SPLIT)
            .map_or((false, false), |st| {
                (
                    st.lazy.pending_suggest.as_ref().is_some_and(PendingSuggest::is_input),
                    st.lazy.stale_popover.as_ref().is_some_and(|p| p.from_input),
                )
            });
        if drop_suggest || drop_stale {
            clear_flags(s, DropFlags { suggest: drop_suggest, stale: drop_stale, ..Default::default() });
        }
    }

    pub(super) fn cancel_suggest(s: &mut App) {
        clear_flags(s, DropFlags { suggest: true, stale: true, ..Default::default() });
    }

    pub(crate) fn cancel_suggest_and_slash(s: &mut App) {
        clear_flags(s, DropFlags { suggest: true, stale: true, slash: true, awaiting: true });
    }

    pub(crate) fn prune_slash_if_invalid(s: &mut App) {
        let Some((drop_slash, drop_await)) = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT).map(|st| {
            (
                st.lazy.pending_slash.as_ref().is_some_and(|p| !p.is_valid(s)),
                st.lazy.awaiting_slash.as_ref().is_some_and(|p| !p.is_valid(s)),
            )
        }) else { return };
        if drop_slash || drop_await {
            clear_flags(s, DropFlags { slash: drop_slash, awaiting: drop_await, ..Default::default() });
        }
    }

    pub(super) fn take_awaiting_slash(s: &mut App) -> Option<PendingSlash> {
        let taken = s.kernel.slots.try_get_mut_untracked(&COMPOSER_INPUT_SPLIT)?.lazy.awaiting_slash.take()?;
        s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT);
        Some(taken)
    }

    pub(super) fn set_awaiting_slash(s: &mut App, slash: PendingSlash) {
        s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT).lazy.awaiting_slash = Some(slash);
        s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT);
    }

    pub(in super::super) fn is_slash_open(s: &App) -> bool {
        let st = s.kernel.slots.get(&COMPOSER_INPUT_SPLIT);
        if st.phase == LoadPhase::Initialized {
            return s.kernel.slots.get(&SUGGEST).state.commands().is_some();
        }
        let has_invalid = st
            .lazy
            .pending_suggest
            .as_ref()
            .is_some_and(|p| p.popover_slot() == Some(PopoverSlot::Slash) && !p.is_valid(s, true))
            || st.lazy.stale_popover.as_ref().is_some_and(|p| p.slot == PopoverSlot::Slash && !p.is_valid(s, true));
        if has_invalid { schedule_poll_now(s); }
        st.lazy.active_popover(s, true) == Some(PopoverSlot::Slash)
    }

    pub(in super::super) fn dismiss_overlay(s: &mut App, _tx: &mut Tx) {
        cancel_suggest_and_slash(s);
    }

    pub(super) fn retry_popover(s: &mut App, tx: &mut Tx) {
        let valid = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT).is_some_and(|st| {
            st.lazy.pending_suggest.as_ref().is_some_and(|p| p.popover_slot().is_some() && p.is_valid(s, false))
        });
        if valid { request_load(s, true, Some(tx)); } else { cancel_suggest(s); }
    }

    pub(crate) fn overlay_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if ev.key != Key::Escape { return false; }
        let (any_pending, any_valid) = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT).map_or((false, false), |st| {
            let pending = st.lazy.pending_suggest.is_some()
                || st.lazy.stale_popover.is_some()
                || st.lazy.pending_slash.is_some()
                || st.lazy.awaiting_slash.is_some();
            let valid = st.lazy.active_popover(s, false).is_some()
                || st.lazy.pending_slash.as_ref().is_some_and(|p| p.is_valid(s))
                || st.lazy.awaiting_slash.as_ref().is_some_and(|p| p.is_valid(s));
            (pending, valid)
        });
        if !any_pending { return false; }
        let consume = any_valid && !s.popup.is_open() && s.kernel.overlays.top().is_none();
        if consume { tx.instant(); }
        cancel_suggest_and_slash(s);
        consume
    }

    pub(super) fn render_pending_overlay(s: &App, p: &Pal, cx: &Cx<App>, slot: PopoverSlot) -> Vec<El> {
        let split = s.kernel.slots.get(&COMPOSER_INPUT_SPLIT);
        let has_for_slot = split.lazy.pending_suggest.as_ref().is_some_and(|i| i.popover_slot() == Some(slot))
            || split.lazy.stale_popover.as_ref().is_some_and(|st| st.slot == slot);
        if !has_for_slot { return Vec::new(); }
        if split.lazy.active_popover(s, true) != Some(slot) {
            schedule_poll_now(s);
            return Vec::new();
        }
        if split.slot.value().is_some() { schedule_poll_now(s); }
        render_popover(split, p, cx, slot)
    }

    fn compute_drops(s: &App, st: &ComposerInputSplit) -> DropFlags {
        DropFlags {
            suggest: st.lazy.pending_suggest.as_ref().is_some_and(|p| !p.is_valid(s, false)),
            stale: st.lazy.stale_popover.as_ref().is_some_and(|p| !p.is_valid(s, false)),
            slash: st.lazy.pending_slash.as_ref().is_some_and(|p| !p.is_valid(s)),
            awaiting: st.lazy.awaiting_slash.as_ref().is_some_and(|p| !p.is_valid(s)),
        }
    }

    fn step_slot(s: &mut App, drops: DropFlags, tx: &mut Tx) -> PollStep {
        let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT);
        let mut changed = drop_flags(st, drops);
        changed |= drive_requested(st, tx);
        changed |= st.slot.poll(tx);
        if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready {
                st.phase = LoadPhase::Initialized;
                st.lazy.explicit_request = false;
                st.lazy.failure_toast_shown = false;
                st.lazy.wake_gate.disarm();
            }
            let app_waker = st.lazy.app_waker.take();
            let slash_waker = st.lazy.slash_waker.take();
            let pending_suggest = st.lazy.pending_suggest.take();
            let pending_slash = st.lazy.pending_slash.take();
            let dropped_stale = st.lazy.stale_popover.take().is_some();
            return PollStep {
                changed: changed || became_ready || pending_suggest.is_some() || pending_slash.is_some() || dropped_stale,
                outcome: Outcome::Ready { became_ready },
                module: Some(module),
                app_waker,
                slash_waker,
                pending_suggest,
                pending_slash,
            };
        }
        if let Some(stale) = slot_failed_stale(&st.slot) {
            st.lazy.wake_gate.disarm();
            let had_valid = st.lazy.has_replayable_pending();
            let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
            let show_toast = transitioned && had_valid && st.lazy.explicit_request && !st.lazy.failure_toast_shown;
            let cleared = if stale {
                mark_stale(st)
            } else {
                st.phase = LoadPhase::Failed { stale: false };
                let mut dropped = st.lazy.pending_slash.take().is_some();
                if st.lazy.pending_suggest.as_ref().is_some_and(|p| p.popover_slot().is_none()) {
                    st.lazy.pending_suggest = None;
                    dropped = true;
                }
                dropped
            };
            st.lazy.explicit_request = false;
            if transitioned { st.lazy.failure_toast_shown |= show_toast; }
            return empty_step(changed || cleared || transitioned, Outcome::Failed { stale, show_toast });
        }
        let loading = st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some();
        empty_step(changed, Outcome::Pending { loading })
    }

    pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let input_changed = poll_input(s, tx);
        let (attach_changed, uploads_polled) = attach_split::poll_with_status(s, tx);
        let uploads_changed = if !uploads_polled && ready_module(s).is_none() {
            attach_split::ready_module(s).is_some_and(|m| (m.poll_uploads)(s, tx))
        } else {
            false
        };
        input_changed || attach_changed || uploads_changed
    }

    fn poll_input(s: &mut App, tx: &mut Tx) -> bool {
        let Some((needs_step, drops)) = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT).map(|st| {
            let needs_step = st.phase.is_requested()
                || st.slot.is_loading()
                || st.slot.is_waiting_retry()
                || (st.phase != LoadPhase::Initialized && st.slot.value().is_some());
            (needs_step, compute_drops(s, st))
        }) else { return false };
        if !needs_step {
            if !drops.any() { return false; }
            let changed = s.kernel.slots.try_get_mut_untracked(&COMPOSER_INPUT_SPLIT)
                .is_some_and(|st| drop_flags(st, drops));
            if changed { s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT); }
            return changed;
        }
        let step = step_slot(s, drops, tx);
        if step.changed { s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT); }
        match step.outcome {
            Outcome::Pending { loading } => {
                if loading { sync_wake_timer(s, tx.clock()); }
                step.changed
            }
            Outcome::Failed { stale, show_toast } => {
                if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
                step.changed
            }
            Outcome::Ready { became_ready } => {
                let Some(module) = step.module else { return step.changed };
                let mut replayed = false;
                if became_ready {
                    if let Some(waker) = step.slash_waker.or(step.app_waker).or_else(|| Tracked::untracked(&s.waker).clone()) {
                        (module.slash_set_waker)(s, waker);
                    }
                    if step.pending_slash.is_some() && can_fetch_catalog(s) {
                        replayed |= poll_commands_for_catalog(s, module, tx);
                    } else {
                        replayed |= (module.poll_commands)(s, tx);
                        crate::tick::record_slash_poll_stamp(s);
                    }
                }
                if let Some(suggest) = step.pending_suggest {
                    replayed |= replay_suggest(s, module, suggest, tx);
                }
                if let Some(slash) = step.pending_slash {
                    let (acted, keep) = try_dispatch_slash(s, module, slash, tx);
                    replayed |= acted;
                    if let Some(remaining) = keep { set_awaiting_slash(s, remaining); }
                }
                step.changed || became_ready || replayed
            }
        }
    }
}
