//! Async loader coordination, `WakeGate` scheduling, failure cooldown, and deferred replay for
//! `#[rune::split("add_menu")]` (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Pending `+` menu opens never mount an invisible dismissal scrim or push an `OverlayStack`
//! entry; they cancel on `Escape` (when unblocked), `close_add_menu`, `composer_mode`
//! `ClosePopovers`, `park`, `swap_draft`, route/navigation changes, or server origin invalidation.

#![deny(unsafe_code)]

use std::sync::Arc;

use opencode_kit::client::Prompt;
use opencode_runtime::SendResult;
use rune::tracked::Paused;
use rune::{Tracked, Tx, WakeKey, Waker};

use super::pending::{
    PendingOpen, PendingSubmit, SubmitKind, UiOrigin, composer_ready, composer_replaced,
    surface_is_clear,
};
use super::super::{ADD_MENU, Close, ExecOrigin, MenuEvent};
use super::{ADD_MENU_SPLIT, AddMenuModule, AddMenuSplit, ready_module};
use crate::App;
use crate::send::settle_comment_send;
use crate::submit::ComposerStamp;
use crate::surfaces::split::{
    ActionOrigin, LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, toast_load_failure,
    wake_app,
};

const SURFACE_NAME: &str = "add menu";
const RETRY_COOLDOWN_SECS: f64 = 15.0;
const UNBLOCK_POLL_SECS: f64 = 0.25;
pub(super) const ADD_MENU_WAKE_KEY: WakeKey = WakeKey::new(0x6164_645f_6d6e_7530);

#[derive(Default)]
pub(super) struct State {
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    pending_open: Option<PendingOpen>,
    pending_submit: Option<PendingSubmit>,
    comment: CommentWait,
    last_failed_at: Option<f64>,
    explicit_request: bool,
    failure_toast_shown: bool,
}

impl State {
    pub(super) fn has_pending_open(&self) -> bool {
        self.pending_open.is_some()
    }

    fn has_replayable_pending(&self) -> bool {
        self.pending_open.is_some() || self.pending_submit.is_some() || !matches!(self.comment, CommentWait::Idle)
    }
}

/// A quote comment's `/command` waiting for the chunk. Apart from `pending_submit`: it doesn't
/// depend on the composer's draft, and dropping it must settle the quote editor.
struct PendingComment {
    id: String,
    ui: ActionOrigin,
    prompt: Prompt,
    alternate: bool,
}

impl PendingComment {
    fn is_valid(&self, s: &App) -> bool {
        self.ui.matches_foreground(s) && s.has_composer() && !composer_replaced(s)
    }
}

#[derive(Default)]
enum CommentWait {
    #[default]
    Idle,
    /// [`request_comment`] drives the load and still holds the request.
    Claiming,
    Waiting(Box<PendingComment>),
}

#[derive(Clone, Copy)]
struct DropFlags {
    open: bool,
    submit: bool,
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending,
    Failed { stale: bool, show_toast: bool },
    Ready { became_ready: bool },
}

enum ReplayItem {
    None,
    Open(Box<PendingOpen>),
    Submit(Box<PendingSubmit>),
}

struct PollStep {
    changed: bool,
    outcome: Outcome,
    module: Option<AddMenuModule>,
    replay: ReplayItem,
}

fn is_slot_stale(st: &AddMenuSplit) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: true })
        || slot_failed_stale(&st.slot) == Some(true)
}

fn can_retry(st: &AddMenuSplit, now: f64, explicit: bool) -> bool {
    matches!(st.phase, LoadPhase::Failed { stale: false })
        && slot_failed_stale(&st.slot) == Some(false)
        && (explicit
            || st.lazy.last_failed_at.is_none_or(|prev| now - prev >= RETRY_COOLDOWN_SECS))
}

/// Leaves `comment` for [`settle_comment`], which reports its failure.
fn clear_pending(st: &mut AddMenuSplit) -> bool {
    let had_open = st.lazy.pending_open.take().is_some();
    let had_submit = st.lazy.pending_submit.take().is_some();
    had_open || had_submit
}

fn mark_stale(st: &mut AddMenuSplit) -> bool {
    let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
    st.phase = LoadPhase::Failed { stale: true };
    st.lazy.explicit_request = false;
    st.lazy.wake_gate.disarm();
    let cleared = clear_pending(st);
    !was_stale || cleared
}

fn restore_phase_if_idle(st: &mut AddMenuSplit) {
    if st.lazy.has_replayable_pending() {
        return;
    }
    st.lazy.explicit_request = false;
    st.lazy.wake_gate.disarm();
    if !st.slot.is_loading() && st.phase.is_requested() {
        st.phase = slot_failed_stale(&st.slot)
            .map_or(LoadPhase::Idle, |stale| LoadPhase::Failed { stale });
    }
}

fn drop_invalid(st: &mut AddMenuSplit, flags: DropFlags) -> bool {
    let dropped_open = flags.open && st.lazy.pending_open.take().is_some();
    let dropped_submit = flags.submit && st.lazy.pending_submit.take().is_some();
    let changed = dropped_open || dropped_submit;
    if changed {
        restore_phase_if_idle(st);
    }
    changed
}

fn drive_requested(st: &mut AddMenuSplit, tx: &mut Tx) -> bool {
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

fn ensure_waker(s: &mut App) {
    if s.kernel.slots.try_untracked(&ADD_MENU_SPLIT).is_some_and(|st| st.lazy.schedule_poll.is_some())
    {
        return;
    }
    let Some(window_waker) = Tracked::untracked(&s.waker).clone() else { return };
    rune::split::set_stale_build_waker(window_waker);
    let schedule = build_poll_waker(s, poll);
    let st = s.kernel.slots.get_or_default_mut_untracked(&ADD_MENU_SPLIT);
    st.lazy.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
}

fn schedule_poll_now(s: &App) {
    let schedule = s
        .kernel
        .slots
        .try_untracked(&ADD_MENU_SPLIT)
        .and_then(|st| st.lazy.schedule_poll.clone());
    if let Some(schedule) = schedule {
        schedule();
    } else {
        let _paused = Paused::new();
        s.later(Box::new(|app: &mut App, tx: &mut Tx| {
            let _polled = poll(app, tx);
        }));
    }
}

fn schedule_if_eligible(s: &App) {
    let pending = s.kernel.slots.try_untracked(&ADD_MENU_SPLIT).is_some_and(|st| {
        st.phase == LoadPhase::Initialized && st.lazy.has_replayable_pending()
    });
    if pending && surface_is_clear(s) {
        schedule_poll_now(s);
    }
}

fn cancel_wake_if_idle(s: &App, tx: Option<&mut Tx>) {
    let idle = s
        .kernel
        .slots
        .try_untracked(&ADD_MENU_SPLIT)
        .is_none_or(|st| !st.lazy.has_replayable_pending());
    if !idle {
        return;
    }
    if let Some(tx) = tx {
        tx.cancel_wake(ADD_MENU_WAKE_KEY);
    } else {
        // Callers without `&mut Tx` (such as `composer_mode`) queue one coalesced `poll` so the
        // next `jobs.poll` turn cancels the shared `ADD_MENU_WAKE_KEY` on `Tx`.
        schedule_poll_now(s);
    }
}

fn sync_wake_timer(s: &App, tx: &mut Tx) {
    let now = tx.clock();
    let check_unblock = s.kernel.slots.try_untracked(&ADD_MENU_SPLIT).is_some_and(|st| {
        st.phase == LoadPhase::Initialized && st.lazy.has_replayable_pending()
    });
    let blocked = check_unblock && !surface_is_clear(s);
    let Some(st) = s.kernel.slots.try_untracked(&ADD_MENU_SPLIT) else {
        tx.cancel_wake(ADD_MENU_WAKE_KEY);
        return;
    };
    let due = if !st.lazy.has_replayable_pending() {
        None
    } else if st.phase == LoadPhase::Initialized {
        (blocked && now.is_finite()).then_some(now + UNBLOCK_POLL_SECS)
    } else {
        st.slot.next_wake_at()
    };
    if let Some(d) = due.filter(|d| d.is_finite()) {
        tx.wake_at_key(ADD_MENU_WAKE_KEY, d);
    } else {
        tx.cancel_wake(ADD_MENU_WAKE_KEY);
    }
    let Some(schedule) = st.lazy.schedule_poll.as_ref() else {
        st.lazy.wake_gate.disarm();
        return;
    };
    arm_deadline(&st.lazy.wake_gate, schedule, due, now);
}

fn request_load(s: &mut App, explicit: bool, tx: &mut Tx) {
    ensure_waker(s);
    let now = tx.clock();
    let (changed, settled, became_stale) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ADD_MENU_SPLIT);
        let mut changed = false;
        let mut became_stale = false;
        if is_slot_stale(st) {
            let stale_changed = mark_stale(st);
            became_stale = explicit && stale_changed;
            changed |= stale_changed;
        } else {
            st.lazy.explicit_request |= explicit;
            match st.phase {
                LoadPhase::Idle => {
                    st.phase = LoadPhase::Requested { retry: false };
                    changed = true;
                }
                LoadPhase::Failed { stale: false } if can_retry(st, now, explicit) => {
                    st.lazy.failure_toast_shown = false;
                    st.lazy.wake_gate.disarm();
                    st.phase = LoadPhase::Requested { retry: true };
                    changed = true;
                }
                LoadPhase::Requested { .. }
                | LoadPhase::Initialized
                | LoadPhase::Failed { .. } => {}
            }
            changed |= drive_requested(st, tx);
            if st.slot.is_waiting_retry() {
                changed |= st.slot.poll(tx);
            }
        }
        (changed, st.slot.value().is_some() || st.slot.is_failed(), became_stale)
    };
    if changed {
        s.kernel.slots.touch(&ADD_MENU_SPLIT);
    }
    if became_stale {
        tx.cancel_wake(ADD_MENU_WAKE_KEY);
        fail_comment(s);
        toast_load_failure(s, SURFACE_NAME, true);
        return;
    }
    if settled {
        let _polled = poll(s, tx);
    } else {
        sync_wake_timer(s, tx);
        if changed {
            wake_app(s);
        }
    }
}

pub(super) fn request_open(
    s: &mut App,
    keyboard: bool,
    focus_menu: bool,
    explicit: bool,
    tx: &mut Tx,
) {
    if s.kernel.slots.try_untracked(&ADD_MENU).is_none_or(|am| am.shell() || am.open()) {
        return;
    }
    if composer_replaced(s) {
        discard_pending_open(s, Some(tx));
        return;
    }
    let now = tx.clock();
    if !explicit
        && s.kernel.slots.try_untracked(&ADD_MENU_SPLIT).is_some_and(|st| {
            matches!(st.phase, LoadPhase::Failed { stale: false }) && !can_retry(st, now, false)
        })
    {
        return;
    }
    let Some(ui) = UiOrigin::capture(s) else { return };
    let is_stale = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ADD_MENU_SPLIT);
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            true
        } else {
            st.lazy.pending_open = Some(PendingOpen { ui, keyboard, focus_menu });
            false
        }
    };
    s.kernel.slots.touch(&ADD_MENU_SPLIT);
    if is_stale {
        tx.cancel_wake(ADD_MENU_WAKE_KEY);
        fail_comment(s);
        if explicit {
            toast_load_failure(s, SURFACE_NAME, true);
        }
    } else {
        request_load(s, explicit, tx);
    }
}

fn request_submit(s: &mut App, alternate: bool, kind: SubmitKind, tx: &mut Tx) {
    if composer_replaced(s) {
        discard_all_pending(s, Some(tx));
        return;
    }
    let Some(ui) = UiOrigin::capture(s) else { return };
    let (text, stamp) = {
        let _paused = Paused::new();
        (s.composer.text.clone(), ComposerStamp::of(s))
    };
    let is_stale = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ADD_MENU_SPLIT);
        if is_slot_stale(st) {
            let _changed = mark_stale(st);
            true
        } else {
            st.lazy.pending_open = None;
            st.lazy.pending_submit = Some(PendingSubmit { ui, text, stamp, alternate, kind });
            false
        }
    };
    s.kernel.slots.touch(&ADD_MENU_SPLIT);
    if is_stale {
        tx.cancel_wake(ADD_MENU_WAKE_KEY);
        fail_comment(s);
        toast_load_failure(s, SURFACE_NAME, true);
    } else {
        request_load(s, true, tx);
    }
}

pub(super) fn request_command(s: &mut App, prompt: Prompt, alternate: bool, tx: &mut Tx) {
    request_submit(s, alternate, SubmitKind::Command(Box::new(prompt)), tx);
}

/// Holds a quote comment's `/command` until the chunk loads. Its id, once sent or held; a held
/// one that can't go later fails through [`settle_comment_send`].
pub(super) fn request_comment(s: &mut App, mut prompt: Prompt, alternate: bool, tx: &mut Tx) -> Option<String> {
    if composer_replaced(s) || !s.has_composer() {
        return None;
    }
    fail_comment(s);
    let id = prompt.id.get_or_insert_with(opencode_kit::client::message_id).clone();
    let ui = ActionOrigin::capture(s);
    s.kernel.slots.get_or_default_mut_untracked(&ADD_MENU_SPLIT).lazy.comment = CommentWait::Claiming;
    request_load(s, true, tx);
    let st = s.kernel.slots.get_or_default_mut_untracked(&ADD_MENU_SPLIT);
    st.lazy.comment = CommentWait::Idle;
    if !st.phase.is_requested() {
        return match ready_module(s) {
            Some(m) => (m.send_command)(s, prompt, ExecOrigin::Comment, alternate, tx),
            None => {
                sync_wake_timer(s, tx);
                None
            }
        };
    }
    st.lazy.comment = CommentWait::Waiting(Box::new(PendingComment { id: id.clone(), ui, prompt, alternate }));
    Some(id)
}

fn take_comment(s: &mut App) -> Option<Box<PendingComment>> {
    let st = s.kernel.slots.try_get_mut_untracked(&ADD_MENU_SPLIT)?;
    match std::mem::take(&mut st.lazy.comment) {
        CommentWait::Waiting(item) => {
            restore_phase_if_idle(st);
            s.kernel.slots.touch(&ADD_MENU_SPLIT);
            Some(item)
        }
        other => {
            st.lazy.comment = other;
            None
        }
    }
}

fn fail_comment(s: &mut App) {
    if let Some(item) = take_comment(s) {
        settle_comment_send(s, &item.id, SendResult::Failed);
    }
}

/// Sends the held comment command once the chunk is ready, or fails it once it can't go.
fn settle_comment(s: &mut App, tx: &mut Tx) -> bool {
    let Some(st) = s.kernel.slots.try_untracked(&ADD_MENU_SPLIT) else { return false };
    let CommentWait::Waiting(item) = &st.lazy.comment else { return false };
    let valid = item.is_valid(s);
    if valid && st.phase.is_requested() {
        return false;
    }
    let Some(item) = take_comment(s) else { return false };
    let PendingComment { id, prompt, alternate, .. } = *item;
    sync_wake_timer(s, tx);
    let sent = ready_module(s)
        .filter(|_| valid)
        .and_then(|m| (m.send_command)(s, prompt, ExecOrigin::Comment, alternate, tx));
    if sent.is_none() {
        settle_comment_send(s, &id, SendResult::Failed);
    } else if s.fixture_run.stage.is_some() {
        settle_comment_send(s, &id, SendResult::Accepted);
    }
    true
}

pub(super) fn request_shell(s: &mut App, alternate: bool, tx: &mut Tx) {
    request_submit(s, alternate, SubmitKind::Shell, tx);
}

fn take_pending_open(s: &mut App, tx: Option<&mut Tx>) -> Option<PendingOpen> {
    let taken = s.kernel.slots.try_get_mut_untracked(&ADD_MENU_SPLIT).and_then(|st| {
        let item = st.lazy.pending_open.take()?;
        restore_phase_if_idle(st);
        Some(item)
    });
    if taken.is_some() {
        s.kernel.slots.touch(&ADD_MENU_SPLIT);
        cancel_wake_if_idle(s, tx);
    }
    taken
}

fn take_all_pending(
    s: &mut App,
    tx: Option<&mut Tx>,
) -> (Option<PendingOpen>, Option<PendingSubmit>) {
    let taken = s.kernel.slots.try_get_mut_untracked(&ADD_MENU_SPLIT).map(|st| {
        let open = st.lazy.pending_open.take();
        let submit = st.lazy.pending_submit.take();
        if open.is_some() || submit.is_some() {
            restore_phase_if_idle(st);
        }
        (open, submit)
    });
    let Some((open, submit)) = taken else { return (None, None) };
    if open.is_some() || submit.is_some() {
        s.kernel.slots.touch(&ADD_MENU_SPLIT);
        cancel_wake_if_idle(s, tx);
    }
    (open, submit)
}

pub(super) fn discard_pending_open(s: &mut App, tx: Option<&mut Tx>) {
    let _discarded = take_pending_open(s, tx);
}

pub(super) fn discard_all_pending(s: &mut App, tx: Option<&mut Tx>) {
    let _discarded = take_all_pending(s, tx);
}

pub(super) fn cancel_pending_open(s: &mut App, why: Close, tx: &mut Tx) {
    let Some(pending) = take_pending_open(s, Some(tx)) else { return };
    if why == Close::Keys && pending.is_valid(s) && surface_is_clear(s) {
        s.composer.focused = false;
        tx.focus("add", pending.keyboard);
    }
}

pub(super) fn cancel_on_escape(s: &mut App, tx: &mut Tx) -> bool {
    let has_pending = s
        .kernel
        .slots
        .try_untracked(&ADD_MENU_SPLIT)
        .is_some_and(|st| st.lazy.pending_open.is_some() || st.lazy.pending_submit.is_some());
    if !has_pending || !surface_is_clear(s) {
        return false;
    }
    let (open, submit) = take_all_pending(s, Some(tx));
    let open_valid = open.as_ref().is_some_and(|item| item.is_valid(s));
    let submit_valid = submit.as_ref().is_some_and(|item| item.is_valid(s));
    if let Some(item) = open && open_valid {
        tx.instant();
        s.composer.focused = false;
        tx.focus("add", item.keyboard);
        return true;
    }
    if submit_valid {
        tx.instant();
        return true;
    }
    false
}

pub(super) fn observe_trigger(s: &App) {
    let Some(st) = s.kernel.slots.try_untracked(&ADD_MENU_SPLIT) else { return };
    if !st.lazy.has_replayable_pending() {
        return;
    }
    let ready = st.phase == LoadPhase::Initialized || st.slot.value().is_some();
    let stale = st.lazy.pending_open.as_ref().is_some_and(|p| !p.is_valid(s))
        || st.lazy.pending_submit.as_ref().is_some_and(|p| !p.is_valid(s))
        || matches!(&st.lazy.comment, CommentWait::Waiting(p) if ready || !p.is_valid(s));
    if stale || (ready && surface_is_clear(s)) {
        schedule_poll_now(s);
    }
}

fn step_slot(s: &mut App, drops: DropFlags, surface_clear: bool, tx: &mut Tx) -> PollStep {
    let now = tx.clock();
    let st = s.kernel.slots.get_or_default_mut_untracked(&ADD_MENU_SPLIT);
    let mut changed = drop_invalid(st, drops);
    if st.phase != LoadPhase::Initialized {
        if st.lazy.has_replayable_pending() {
            changed |= drive_requested(st, tx);
            changed |= st.slot.poll(tx);
        } else if (st.slot.is_loading() && !st.slot.is_waiting_retry())
            || st.slot.value().is_some()
            || st.slot.is_failed()
        {
            changed |= st.slot.poll(tx);
        }
    }
    if let Some(module) = st.slot.value().copied() {
        let became_ready = st.phase != LoadPhase::Initialized;
        if became_ready {
            st.phase = LoadPhase::Initialized;
            st.lazy.explicit_request = false;
            st.lazy.failure_toast_shown = false;
            st.lazy.last_failed_at = None;
            st.lazy.wake_gate.disarm();
        }
        let replay = if surface_clear && let Some(item) = st.lazy.pending_submit.take() {
            ReplayItem::Submit(Box::new(item))
        } else if surface_clear && let Some(item) = st.lazy.pending_open.take() {
            ReplayItem::Open(Box::new(item))
        } else {
            ReplayItem::None
        };
        let had_replay = !matches!(replay, ReplayItem::None);
        return PollStep {
            changed: changed || became_ready || had_replay,
            outcome: Outcome::Ready { became_ready },
            module: Some(module),
            replay,
        };
    }
    if let Some(stale) = slot_failed_stale(&st.slot) {
        st.lazy.wake_gate.disarm();
        let had_intent = st.lazy.has_replayable_pending();
        let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
        let show_toast = transitioned
            && had_intent
            && st.lazy.explicit_request
            && !st.lazy.failure_toast_shown;
        let cleared = if stale {
            mark_stale(st)
        } else {
            st.phase = LoadPhase::Failed { stale: false };
            st.lazy.last_failed_at = Some(now);
            clear_pending(st)
        };
        st.lazy.explicit_request = false;
        if transitioned {
            st.lazy.failure_toast_shown |= show_toast;
        }
        return PollStep {
            changed: changed || cleared || transitioned,
            outcome: Outcome::Failed { stale, show_toast },
            module: None,
            replay: ReplayItem::None,
        };
    }
    PollStep { changed, outcome: Outcome::Pending, module: None, replay: ReplayItem::None }
}

fn replay_open(s: &mut App, m: AddMenuModule, item: PendingOpen, tx: &mut Tx) -> bool {
    if !item.ui.matches(s)
        || !surface_is_clear(s)
        || !composer_ready(s)
        || s.kernel.slots.try_untracked(&ADD_MENU).is_none_or(|am| am.shell() || am.open())
    {
        return false;
    }
    if item.focus_menu {
        (m.open_add_menu)(s, item.keyboard, tx);
        if s.kernel.slots.get(&ADD_MENU).open() {
            crate::popover::motion::toggled(&s.diag.knobs, tx, true);
            return true;
        }
        return false;
    }
    (m.add_menu)(s, MenuEvent::Opened { keyboard: item.keyboard }, tx);
    s.kernel.slots.get(&ADD_MENU).open()
}

fn replay_submit(s: &mut App, m: AddMenuModule, item: PendingSubmit, tx: &mut Tx) -> bool {
    if !item.is_valid(s) || !surface_is_clear(s) || !composer_ready(s) {
        return false;
    }
    let typed = !s.composer.text.is_empty();
    let alternate = item.alternate;
    match item.kind {
        SubmitKind::Command(prompt) => {
            s.record_sent(|app| {
                (m.send_command)(app, *prompt, ExecOrigin::Composer, alternate, tx);
            });
        }
        SubmitKind::Shell => {
            s.record_sent(|app| (m.submit_shell)(app, alternate, tx));
        }
    }
    if s.narrow() && typed && s.composer.text.is_empty() {
        s.composer.focused = false;
    }
    true
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let polled = poll_slot(s, tx);
    settle_comment(s, tx) || polled
}

fn poll_slot(s: &mut App, tx: &mut Tx) -> bool {
    let surface_clear = surface_is_clear(s);
    let Some((needs_step, drops)) =
        s.kernel.slots.try_untracked(&ADD_MENU_SPLIT).map(|st| {
            let pending = st.lazy.has_replayable_pending();
            let in_flight = st.slot.is_loading() && !st.slot.is_waiting_retry();
            let needs = (pending && (st.phase.is_requested() || st.slot.is_waiting_retry()))
                || in_flight
                || (st.phase != LoadPhase::Initialized && st.slot.value().is_some())
                || (st.phase == LoadPhase::Initialized && pending && surface_clear);
            let flags = DropFlags {
                open: st.lazy.pending_open.as_ref().is_some_and(|p| !p.is_valid(s)),
                submit: st.lazy.pending_submit.as_ref().is_some_and(|p| !p.is_valid(s)),
            };
            (needs, flags)
        })
    else {
        return false;
    };
    if !needs_step {
        if drops.open || drops.submit {
            let changed = s
                .kernel
                .slots
                .try_get_mut_untracked(&ADD_MENU_SPLIT)
                .is_some_and(|st| drop_invalid(st, drops));
            if changed {
                s.kernel.slots.touch(&ADD_MENU_SPLIT);
            }
            schedule_if_eligible(s);
            sync_wake_timer(s, tx);
            return changed;
        }
        sync_wake_timer(s, tx);
        return false;
    }
    let step = step_slot(s, drops, surface_clear, tx);
    if step.changed {
        s.kernel.slots.touch(&ADD_MENU_SPLIT);
    }
    match step.outcome {
        Outcome::Pending => {
            sync_wake_timer(s, tx);
            step.changed
        }
        Outcome::Failed { stale, show_toast } => {
            sync_wake_timer(s, tx);
            if show_toast {
                toast_load_failure(s, SURFACE_NAME, stale);
            }
            step.changed
        }
        Outcome::Ready { became_ready } => {
            let Some(module) = step.module else { return step.changed };
            let replayed = match step.replay {
                ReplayItem::None => false,
                ReplayItem::Open(item) => replay_open(s, module, *item, tx),
                ReplayItem::Submit(item) => replay_submit(s, module, *item, tx),
            };
            schedule_if_eligible(s);
            sync_wake_timer(s, tx);
            step.changed || became_ready || replayed
        }
    }
}
