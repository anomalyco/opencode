//! Lazy WebAssembly code-splitting boundary (`#[rune::split("inbox")]`) for `opencode-feature-inbox`.
//!
//! `QUEUE_OPS`, `QUEUE_DRAG`, `QUEUE_RUNS`, `QUEUE_HOLD`, and `App::unsent` stay eagerly available
//! in `main.wasm` so idle reads remain `O(1)`. On split web builds, all queue/outbox state
//! machines, views, receipt checks, rewrite jobs, and the `<App as QueueHost>` /
//! `<App as SendFailedHost>` vtables stay behind `#[rune::split("inbox")]` (queue) and
//! `#[rune::split("send_failed")]` (outbox/receipts/footers, via `crate::send_failed::driver`). On native desktop and
//! unsplit web builds, `eager_module` returns the initialized `Copy` vtable synchronously in zero
//! frames.

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_feature_inbox::queue::{ConfirmedEdit, Removed, machine};
use opencode_feature_inbox::send_failed::Sent;
use opencode_kernel::Slot;
use opencode_kit::client::{Prompt, Write};
use opencode_kit::model::{Delivery, InboxItem, Message};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_ui::palette::Pal;
use rune::split::{SplitSlot, slot};
use rune::{El, KeyEvent, Live, Tx, Waker};

use crate::App;
use crate::surfaces::split::LoadPhase;

/// Per-window split slot and load state for the `inbox` Wasm chunk (`0` new `App` fields).
pub(crate) static INBOX_SPLIT: Slot<InboxSplit> = Slot::new_untracked_mut();

type CardCaption = Box<dyn Fn(&Pal) -> El>;
type SettleResult = Result<(), Option<WireError>>;
type QueueSettledFn = fn(&mut App, &str, u32, SettleResult, Option<&mut Tx>);
type EnqueueTarget = Option<(String, Live<f32>)>;
type EnqueueTargetFn = fn(&mut App, &str, &str, &mut Tx) -> EnqueueTarget;

/// `Copy` vtable of plain function pointers returned across `#[rune::split("inbox")]`.
#[derive(Clone, Copy)]
pub(crate) struct InboxModule {
    apply_inbox: fn(&mut App, &str, &serde_json::Value, &str) -> bool,
    inbox_landed: fn(&mut App, &str, &serde_json::Value, &str) -> bool,
    inbox_listed: fn(&mut App, &str, &[serde_json::Value], u64),
    prompt_delivered: fn(&mut App, &str, &str) -> Option<InboxItem>,
    prompt_delivered_landed: fn(&mut App, &str, &str, bool),
    settle_inbox: fn(&mut App, &str, &[String]),
    admit_with: fn(&mut App, &str, Prompt, Delivery, bool) -> bool,
    first_queued: fn(&mut App, &str, &str, Vec<String>, bool),
    first_steerable: fn(&App, &str) -> Option<machine::Row>,
    steer_first: fn(&mut App, &str),
    steer_queued: fn(&mut App, &str, &str),
    queue_pending: fn(&mut App, &str, &str, &mut Tx),
    withdraw: fn(&mut App, &str, &str, &mut Tx),
    unwithdraw: fn(&mut App, &str, Removed),
    undo_queued: fn(&mut App, &str, &str),
    reorder_queued: fn(&mut App, &str, Vec<String>),
    queue_settled: QueueSettledFn,
    poll_timers: fn(&mut App, &mut Tx) -> bool,
    poll_timers_parked: fn(&mut App, &mut Tx) -> bool,
    rows: fn(&App, &str) -> Vec<machine::Row>,
    panel: fn(&App, &Pal, &str, bool) -> El,
    dismiss_row: fn(&App, &str, Option<&mut Tx>),
    flush_descents: fn(&mut App, &mut Tx) -> bool,
    launch_row_steer: fn(&App, &str, &str, &str, &str, &mut Tx),
    enqueue_target: EnqueueTargetFn,
    enqueue_card: fn(&mut App, &str, &str, &str, CardCaption, &mut Tx),
    edit_queued: fn(&mut App, &str, &str) -> bool,
    confirm_edit: fn(&mut App, bool) -> ConfirmedEdit,
    key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    park_edit: fn(&mut App, &str),
    resume_edit: fn(&mut App, &str),
    leave_edit: fn(&mut App, &str),
    leave_edits: fn(&mut App),
    leave_removed_queue: fn(&mut App, &str, &mut machine::Queue),
}

/// Per-window loader slot and split coordination state stored in [`INBOX_SPLIT`].
pub(crate) struct InboxSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    pub(crate) slot: SplitSlot<InboxModule>,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    pub(crate) phase: LoadPhase,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) lazy: lazy::State,
}

impl Default for InboxSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_inbox_module), phase: LoadPhase::Idle,
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))] lazy: lazy::State::default(),
        }
    }
}

// `#[rune::split]` splices the body block into `async move { $block }` for both the native wrapper
// and the generated `const _: ()` wasm32 export (without forwarding outer `fn` attributes there).
#[allow(unused_braces)]
mod loader {
    use super::{InboxModule, build_module};

    #[rune::split("inbox")]
    pub(super) async fn load_inbox_module() -> InboxModule { build_module() }
}

fn build_module() -> InboxModule {
    InboxModule {
        apply_inbox: |s, ty, data, sid| opencode_feature_inbox::queue::apply_inbox(s, ty, data, sid),
        inbox_landed: |s, ty, data, sid| opencode_feature_inbox::queue::inbox_landed(s, ty, data, sid),
        inbox_listed: |s, sid, rows, since| opencode_feature_inbox::queue::inbox_listed(s, sid, rows, since),
        prompt_delivered: |s, sid, id| opencode_feature_inbox::queue::prompt_delivered(s, sid, id),
        prompt_delivered_landed: |s, sid, id, had| opencode_feature_inbox::queue::prompt_delivered_landed(s, sid, id, had),
        settle_inbox: |s, sid, fetched| opencode_feature_inbox::queue::settle_inbox(s, sid, fetched),
        admit_with: |s, sid, prompt, delivery, first| opencode_feature_inbox::queue::admit_with(s, sid, prompt, delivery, first),
        first_queued: |s, sid, id, after, force| opencode_feature_inbox::queue::first_queued(s, sid, id, after, force),
        first_steerable: |s, sid| opencode_feature_inbox::queue::first_steerable(s, sid),
        steer_first: |s, sid| opencode_feature_inbox::queue::steer_first(s, sid),
        steer_queued: |s, sid, id| opencode_feature_inbox::queue::steer_queued(s, sid, id),
        queue_pending: |s, sid, id, tx| opencode_feature_inbox::queue::queue_pending(s, sid, id, tx),
        withdraw: |s, sid, id, tx| opencode_feature_inbox::queue::withdraw(s, sid, id, tx),
        unwithdraw: |s, sid, removed| opencode_feature_inbox::queue::unwithdraw(s, sid, removed),
        undo_queued: |s, sid, id| opencode_feature_inbox::queue::undo_queued(s, sid, id),
        reorder_queued: |s, sid, ids| opencode_feature_inbox::queue::reorder_queued(s, sid, ids),
        queue_settled: |s, sid, attempt, res, tx| opencode_feature_inbox::queue::queue_settled(s, sid, attempt, res, tx),
        poll_timers: |s, tx| opencode_feature_inbox::queue::poll_timers(s, tx),
        poll_timers_parked: |s, tx| opencode_feature_inbox::queue::poll_timers_parked(s, tx),
        rows: |s, sid| opencode_feature_inbox::queue::rows(s, sid),
        panel: opencode_feature_inbox::queue::panel::<App>,
        dismiss_row: |s, sid, tx| opencode_feature_inbox::queue::dismiss_row(s, sid, tx),
        flush_descents: |s, tx| opencode_feature_inbox::queue::flush_descents(s, tx),
        launch_row_steer: |s, sid, from, id, target, tx| opencode_feature_inbox::queue::launch_row_steer(s, sid, from, id, target, tx),
        enqueue_target: |s, sid, id, tx| opencode_feature_inbox::queue::view::enqueue_target(s, sid, id, tx),
        enqueue_card: |s, sid, prompt, file, caption, tx| {
            opencode_feature_inbox::queue::transfer::enqueue_card(s, sid, prompt, file, caption, tx);
        },
        edit_queued: |s, sid, id| opencode_feature_inbox::queue::edit_queued(s, sid, id),
        confirm_edit: |s, alt| opencode_feature_inbox::queue::confirm_edit(s, alt),
        key: |s, ev, tx| opencode_feature_inbox::queue::key(s, ev, tx),
        park_edit: |s, sid| opencode_feature_inbox::queue::park_edit(s, sid),
        resume_edit: |s, sid| opencode_feature_inbox::queue::resume_edit(s, sid),
        leave_edit: |s, sid| opencode_feature_inbox::queue::leave_edit(s, sid),
        leave_edits: |s| opencode_feature_inbox::queue::leave_edits(s),
        leave_removed_queue: |s, sid, q| opencode_feature_inbox::queue::leave_removed_queue(s, sid, q),
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn eager_module() -> InboxModule {
    static MOD: OnceLock<InboxModule> = OnceLock::new();
    *MOD.get_or_init(|| {
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        crate::send_failed::driver::install_eager();
        build_module()
    })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<InboxModule> {
    let st = s.kernel.slots.try_untracked(&INBOX_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

/// Attaches the window waker to the split loader (initializing eagerly on native/unsplit web).
pub(super) fn set_waker(s: &mut App, waker: Waker) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        let _ = eager_module();
        let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
        st.slot.set_waker(waker);
        st.phase = LoadPhase::Initialized;
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy::setup_waker(s, waker);
}

pub(super) fn poll_sends_tick(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ = tx; s.poll_sends() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let drained = crate::send_failed::driver::sync_and_drain(s, tx);
        let loaded = lazy::poll_load(s, tx);
        lazy::maybe_retry_queue_backlog(s, tx);
        let polled = s.poll_sends();
        drained || loaded || polled
    }
}

pub(super) fn cancel_for_server(s: &mut App, server: &ServerKey) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let _ = (s, server);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    crate::send_failed::ledger::cancel_for_server(s, server);
}

pub(super) fn cancel_for_sessions(s: &mut App, server: &ServerKey, ids: &[String]) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let _ = (s, server, ids);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    crate::send_failed::ledger::cancel_for_sessions(s, server, ids);
}

/// Captures the post-restore composer fingerprint for a deferred `Draft` start once `send.rs` has
/// returned stripped `paths` and `context` back into the composer (or drops it when disallowed).
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn seal_replay_start(s: &mut App, allow: bool) { lazy::seal_replay_start(s, allow); }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn attach_pending_context(s: &mut App, id: &str, context: Vec<opencode_runtime::ContextFile>) { lazy::attach_pending_context(s, id, context); }

macro_rules! dispatch {
    ($s:expr, $field:ident ( $($arg:expr),* $(,)? )) => {{
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (eager_module().$field)($($arg),*);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = ready_module($s) { (m.$field)($($arg),*); }
    }};
    ($s:expr, $field:ident ( $($arg:expr),* $(,)? ) , $fallback:expr) => {{
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (eager_module().$field)($($arg),*) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = ready_module($s) { (m.$field)($($arg),*) } else { $fallback }
    }};
}

pub(super) fn rows(s: &App, sid: &str) -> Vec<machine::Row> { dispatch!(s, rows(s, sid), crate::send_failed::split::rows(s, sid)) }
pub(super) fn panel(s: &App, p: &Pal, sid: &str, busy: bool) -> El { dispatch!(s, panel(s, p, sid, busy), crate::send_failed::split::panel(s, p, sid)) }
pub(super) fn dismiss_row(s: &App, sid: &str, tx: Option<&mut Tx>) { dispatch!(s, dismiss_row(s, sid, tx)) }
pub(super) fn flush_descents(s: &mut App, tx: &mut Tx) -> bool { dispatch!(s, flush_descents(s, tx), false) }
pub(super) fn first_steerable(s: &App, sid: &str) -> Option<machine::Row> { dispatch!(s, first_steerable(s, sid), None) }
pub(super) fn launch_row_steer(s: &App, sid: &str, from: &str, id: &str, target: &str, tx: &mut Tx) { dispatch!(s, launch_row_steer(s, sid, from, id, target, tx), tx.instant()) }
pub(super) fn enqueue_target(s: &mut App, sid: &str, id: &str, tx: &mut Tx) -> EnqueueTarget { dispatch!(s, enqueue_target(s, sid, id, tx), None) }
pub(super) fn enqueue_card(s: &mut App, sid: &str, prompt: &str, file: &str, caption: impl Fn(&Pal) -> El + 'static, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().enqueue_card)(s, sid, prompt, file, Box::new(caption), tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.enqueue_card)(s, sid, prompt, file, Box::new(caption), tx); }
}
pub(super) fn prompt_delivered(s: &mut App, sid: &str, id: &str) -> Option<InboxItem> { dispatch!(s, prompt_delivered(s, sid, id), crate::send_failed::split::prompt_delivered(s, sid, id)) }
macro_rules! dispatch_mut {
    ($s:expr, $field:ident ( $($arg:expr),* $(,)? )) => {{
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (eager_module().$field)($($arg),*);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = ready_module($s) { (m.$field)($($arg),*); crate::send_failed::driver::sync_bridge($s); }
    }};
    ($s:expr, $field:ident ( $($arg:expr),* $(,)? ) , $fallback:expr) => {{
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (eager_module().$field)($($arg),*) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = ready_module($s) { let out = (m.$field)($($arg),*); crate::send_failed::driver::sync_bridge($s); out } else { $fallback }
    }};
}

macro_rules! dispatch_ordered {
    ($s:expr, $field:ident ( $($arg:expr),* $(,)? ) , $fallback:expr) => {{
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (eager_module().$field)($($arg),*) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = ready_module($s) && !lazy::has_pending_actions($s) {
            let out = (m.$field)($($arg),*);
            crate::send_failed::driver::sync_bridge($s);
            out
        } else { $fallback }
    }};
}

pub(super) fn prompt_delivered_landed(s: &mut App, sid: &str, id: &str, had: bool) { dispatch_mut!(s, prompt_delivered_landed(s, sid, id, had), crate::send_failed::split::prompt_delivered_landed(s, sid, id, had)) }
pub(super) fn apply_inbox(s: &mut App, ty: &str, data: &serde_json::Value, sid: &str) -> bool { dispatch_mut!(s, apply_inbox(s, ty, data, sid), crate::send_failed::split::apply_inbox(s, ty, data, sid)) }
pub(super) fn inbox_landed(s: &mut App, ty: &str, data: &serde_json::Value, sid: &str) -> bool { dispatch_mut!(s, inbox_landed(s, ty, data, sid), crate::send_failed::split::inbox_landed(s, ty, data, sid)) }
pub(super) fn inbox_listed(s: &mut App, sid: &str, rows: &[serde_json::Value], since: u64) { dispatch_mut!(s, inbox_listed(s, sid, rows, since), crate::send_failed::split::inbox_listed(s, sid, rows, since)) }
pub(super) fn settle_inbox(s: &mut App, sid: &str, fetched: &[String]) { dispatch!(s, settle_inbox(s, sid, fetched), crate::send_failed::split::settle_inbox(s, sid, fetched)) }
pub(super) fn admit_with(s: &mut App, sid: &str, prompt: Prompt, delivery: Delivery, first: bool) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if (s.can_write() && !crate::send_failed::driver::is_ready()) || lazy::has_pending_actions(s) {
        return crate::send_failed::split::admit_with(s, sid, prompt, delivery, first);
    }
    dispatch_mut!(s, admit_with(s, sid, prompt, delivery, first), crate::send_failed::split::admit_with(s, sid, prompt, delivery, first))
}
pub(super) fn first_queued(s: &mut App, sid: &str, id: &str, after: Vec<String>, force: bool) { dispatch_ordered!(s, first_queued(s, sid, id, after, force), crate::send_failed::split::first_queued(s, sid, id, after, force)) }
pub(super) fn steer_first(s: &mut App, sid: &str) { dispatch_ordered!(s, steer_first(s, sid), crate::send_failed::split::steer_first(s, sid)) }
pub(super) fn steer_queued(s: &mut App, sid: &str, id: &str) { dispatch_ordered!(s, steer_queued(s, sid, id), crate::send_failed::split::queue_item_op(s, sid, id, lazy::ItemOp::Steer, None)) }
pub(super) fn queue_pending(s: &mut App, sid: &str, id: &str, tx: &mut Tx) { dispatch_ordered!(s, queue_pending(s, sid, id, tx), crate::send_failed::split::queue_item_op(s, sid, id, lazy::ItemOp::QueuePending, Some(tx))) }
pub(super) fn withdraw(s: &mut App, sid: &str, id: &str, tx: &mut Tx) { dispatch_ordered!(s, withdraw(s, sid, id, tx), crate::send_failed::split::queue_item_op(s, sid, id, lazy::ItemOp::Withdraw, Some(tx))) }
pub(super) fn unwithdraw(s: &mut App, sid: &str, removed: Removed) { dispatch_ordered!(s, unwithdraw(s, sid, removed), crate::send_failed::split::unwithdraw(s, sid, removed)) }
pub(super) fn undo_queued(s: &mut App, sid: &str, id: &str) { dispatch_ordered!(s, undo_queued(s, sid, id), crate::send_failed::split::queue_draft_op(s, sid, id, false, None)) }
pub(super) fn reorder_queued(s: &mut App, sid: &str, ids: Vec<String>) { dispatch_ordered!(s, reorder_queued(s, sid, ids), crate::send_failed::split::reorder_queued(s, sid, ids)) }
pub(super) fn queue_settled(s: &mut App, sid: &str, attempt: u32, res: SettleResult, tx: Option<&mut Tx>) { dispatch_mut!(s, queue_settled(s, sid, attempt, res, tx)) }
pub(super) fn poll_timers(s: &mut App, tx: &mut Tx) -> bool { dispatch!(s, poll_timers(s, tx), false) }
pub(super) fn poll_timers_parked(s: &mut App, tx: &mut Tx) -> bool { dispatch!(s, poll_timers_parked(s, tx), false) }
pub(super) fn edit_queued(s: &mut App, sid: &str, id: &str) -> bool { dispatch_ordered!(s, edit_queued(s, sid, id), crate::send_failed::split::edit_queued(s, sid, id)) }
pub(super) fn confirm_edit(s: &mut App, alt: bool) -> ConfirmedEdit { dispatch!(s, confirm_edit(s, alt), ConfirmedEdit::None) }
pub(super) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if lazy::has_pending_actions(s) && s.queue_editing().is_none() {
        return crate::send_failed::split::key(s, ev, tx);
    }
    dispatch_mut!(s, key(s, ev, tx), crate::send_failed::split::key(s, ev, tx))
}
pub(super) fn park_edit(s: &mut App, sid: &str) { dispatch!(s, park_edit(s, sid)) }
pub(super) fn resume_edit(s: &mut App, sid: &str) { dispatch!(s, resume_edit(s, sid)) }
pub(super) fn leave_edit(s: &mut App, sid: &str) { dispatch!(s, leave_edit(s, sid)) }
pub(super) fn leave_edits(s: &mut App) { dispatch!(s, leave_edits(s)) }
pub(super) fn leave_removed_queue(s: &mut App, sid: &str, q: &mut machine::Queue) { dispatch!(s, leave_removed_queue(s, sid, q)) }
macro_rules! dispatch_send {
    ($field:ident ( $($arg:expr),* $(,)? )) => {{
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        crate::send_failed::driver::ensure_eager();
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_inbox::send_failed::$field($($arg),*) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { crate::send_failed::driver::$field($($arg),*) }
    }};
}

pub(crate) fn send_failed(s: &mut App, id: &str, err: &WireError) -> bool { dispatch_send!(send_failed(s, id, err)) }
pub(crate) fn check_sends(s: &mut App) { dispatch_send!(check_sends(s)) }
pub(crate) fn poll_sends(s: &mut App) -> bool { dispatch_send!(poll_sends(s)) }
pub(crate) fn judge_sends_by_page(s: &mut App, sid: &str, msgs: &[Message]) -> bool { dispatch_send!(judge_sends_by_page(s, sid, msgs)) }
pub(crate) fn judge_sends_by_inbox(s: &mut App, sid: &str, ids: &[String]) -> bool { dispatch_send!(judge_sends_by_inbox(s, sid, ids)) }
pub(crate) fn admitted_send(s: &mut App, id: &str) -> bool { dispatch_send!(admitted_send(s, id)) }
pub(crate) fn open_outbox(s: &mut App) { dispatch_send!(open_outbox(s)) }
pub(crate) fn listen_outbox(s: &App) { dispatch_send!(listen_outbox(s)) }
pub(crate) fn show_outbox(s: &mut App) { dispatch_send!(show_outbox(s)) }
pub(crate) fn enqueue_prepared(s: &mut App, sent: Sent, w: Write) -> bool { dispatch_send!(enqueue_prepared(s, sent, w)) }
pub(crate) fn release_prepared(s: &mut App, id: &str, dir: Option<String>) { dispatch_send!(release_prepared(s, id, dir)) }
pub(crate) fn enqueue_prompt(s: &mut App, sent: Sent, w: Write) -> bool { dispatch_send!(enqueue_prompt(s, sent, w)) }
pub(crate) fn tick_outbox(s: &mut App, tx: &mut Tx) -> bool { dispatch_send!(tick_outbox(s, tx)) }
pub(crate) fn pump_outbox(s: &mut App) -> bool { dispatch_send!(pump_outbox(s)) }
pub(crate) fn restore_draft(s: &mut App, sent: Sent) { dispatch_send!(restore_draft(s, sent)) }
pub(crate) fn retry_restored(s: &mut App) -> bool { dispatch_send!(retry_restored(s)) }
pub(crate) fn outbox_action(s: &mut App, id: &str, action: &str) { dispatch_send!(outbox_action(s, id, action)) }
pub(crate) fn newest_send(s: &App, before: Option<&str>) -> Option<String> { dispatch_send!(newest_send(s, before)) }
pub(crate) fn footer(s: &App, p: &Pal, id: &str) -> Option<El> { dispatch_send!(footer(s, p, id)) }
pub(crate) fn footer_version(s: &App, id: &str) -> u64 { dispatch_send!(footer_version(s, id)) }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod lazy {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use opencode_feature_inbox::queue::Removed;
    use opencode_feature_inbox::send_failed::{Sent, split_bridge::{self, BridgeOp}};
    use opencode_kit::client::Write;
    use opencode_kit::servers::ServerKey;
    use opencode_kit::wire_error::WireError;
    use opencode_runtime::ContextFile;
    use opencode_runtime::machines::send_failed::Operation;
    use rune::{Tracked, Tx, Waker};

    use super::{INBOX_SPLIT, InboxModule};
    use crate::jobs::Apply;
    use crate::send_failed::fallback::{WakeGate, composer_fingerprint, start_target_fingerprint, sync_wake_timer};
    use crate::send_failed::ledger::{
        CancelledEntry, FailedUnjournaled, PersistLedger, RestoredContext, ServerOrigin,
        StaleJournaled, attach_in_flight_context, remove_in_flight,
    };
    use crate::send_failed::split::with_server_or_active;
    use crate::servers::runtime::same_peer_key;
    use crate::surfaces::split::{
        ActionOrigin, LoadPhase, MAX_PENDING_ACTIONS, reload_browser_page, slot_failed_stale,
        toast_load_failure, wake_app,
    };
    use crate::{App, Route};

    #[derive(Clone, Copy)]
    pub(crate) enum ItemOp { SteerFirst, Steer, QueuePending, Withdraw }

    #[derive(Clone, Copy)]
    pub(crate) enum SendOp { Admitted, Accept }

    pub(crate) struct PendingSend {
        pub(crate) origin: ServerOrigin, pub(crate) sent: Sent, pub(crate) context: Vec<ContextFile>,
        pub(crate) write: Write, pub(crate) operation: Operation, pub(crate) why: String,
        pub(crate) admitted: bool, pub(crate) first: bool, pub(crate) durable_base: Option<String>,
        pub(crate) seq: i64, pub(crate) persist_failed: Arc<AtomicBool>,
    }
    pub(crate) struct PendingFirst {
        pub(crate) origin: ServerOrigin, pub(crate) session: String, pub(crate) session_known: bool,
        pub(crate) session_dir: Option<String>, pub(crate) id: String, pub(crate) after: Vec<String>,
        pub(crate) force: bool,
    }
    pub(crate) struct PendingItem { pub(crate) origin: ActionOrigin, pub(crate) session: String, pub(crate) id: String, pub(crate) op: ItemOp }
    pub(crate) struct PendingDraft { pub(crate) origin: ActionOrigin, pub(crate) session: String, pub(crate) id: String, pub(crate) draft_fp: u64, pub(crate) edit: bool }
    pub(crate) struct PendingReorder { pub(crate) origin: ActionOrigin, pub(crate) session: String, pub(crate) revision: u64, pub(crate) expected_order: Vec<String>, pub(crate) ids: Vec<String> }
    pub(crate) struct PendingUnwithdraw { pub(crate) origin: ServerOrigin, pub(crate) session: String, pub(crate) session_known: bool, pub(crate) session_dir: Option<String>, pub(crate) removed: Removed, pub(crate) draft_fp: u64 }
    #[derive(Clone, Copy)]
    pub(crate) struct StartGuard { pub(crate) draft_fp: u64, pub(crate) target_fp: u64 }
    pub(crate) struct PendingReplayStart { pub(crate) origin: ActionOrigin, pub(crate) guard: Option<StartGuard> }
    pub(crate) struct PendingSendFailed { pub(crate) origin: ServerOrigin, pub(crate) id: String, pub(crate) error: WireError }
    pub(crate) struct PendingSendId { pub(crate) origin: ServerOrigin, pub(crate) id: String, pub(crate) op: SendOp }
    pub(crate) struct PendingOutboxAction { pub(crate) origin: ServerOrigin, pub(crate) id: String, pub(crate) action: String }

    pub(crate) enum PendingAction {
        Send(Box<PendingSend>), First(Box<PendingFirst>), Item(Box<PendingItem>),
        Draft(Box<PendingDraft>), Reorder(Box<PendingReorder>), Unwithdraw(Box<PendingUnwithdraw>),
        ReplayStart(Box<PendingReplayStart>), SendFailed(Box<PendingSendFailed>),
        SendId(Box<PendingSendId>), OutboxAction(Box<PendingOutboxAction>),
        Bridge(Box<BridgeOp>),
    }

    impl PendingAction {
        pub(crate) fn is_durable(&self) -> bool { matches!(self, Self::Send(_) | Self::First(_) | Self::Unwithdraw(_) | Self::SendFailed(_) | Self::SendId(_) | Self::Bridge(_)) }
        pub(crate) fn is_send(&self) -> bool { matches!(self, Self::Send(_) | Self::SendFailed(_) | Self::SendId(_) | Self::OutboxAction(_) | Self::ReplayStart(_) | Self::Bridge(_)) }
        pub(crate) fn token_alive(&self) -> bool {
            match self {
                Self::Send(x) => x.origin.token_alive(), Self::First(x) => x.origin.token_alive(),
                Self::Unwithdraw(x) => x.origin.token_alive(), Self::SendFailed(x) => x.origin.token_alive(),
                Self::SendId(x) => x.origin.token_alive(), Self::OutboxAction(x) => x.origin.token_alive(),
                Self::Item(x) => x.origin.token_alive(), Self::Draft(x) => x.origin.token_alive(),
                Self::Reorder(x) => x.origin.token_alive(), Self::ReplayStart(x) => x.origin.token_alive(),
                Self::Bridge(_) => true,
            }
        }
        pub(crate) fn belongs_to_server(&self, key: &ServerKey) -> bool {
            match self {
                Self::Send(x) => x.origin.belongs_to_server(key), Self::First(x) => x.origin.belongs_to_server(key),
                Self::Unwithdraw(x) => x.origin.belongs_to_server(key), Self::SendFailed(x) => x.origin.belongs_to_server(key),
                Self::SendId(x) => x.origin.belongs_to_server(key), Self::OutboxAction(x) => x.origin.belongs_to_server(key),
                Self::Item(x) => x.origin.belongs_to_server(key), Self::Draft(x) => x.origin.belongs_to_server(key),
                Self::Reorder(x) => x.origin.belongs_to_server(key), Self::ReplayStart(x) => x.origin.belongs_to_server(key),
                Self::Bridge(_) => false,
            }
        }
        pub(crate) fn session(&self) -> Option<&str> {
            match self {
                Self::Send(x) => Some(&x.sent.session), Self::First(x) => Some(&x.session),
                Self::Item(x) => Some(&x.session), Self::Draft(x) => Some(&x.session),
                Self::Reorder(x) => Some(&x.session), Self::Unwithdraw(x) => Some(&x.session),
                Self::Bridge(op) => match op.as_ref() {
                    BridgeOp::Steer { session, .. } | BridgeOp::Remap { session, .. } => Some(session),
                    BridgeOp::Enqueue { sent, .. } => Some(&sent.session),
                    BridgeOp::SendId { .. } => None,
                },
                _ => None,
            }
        }
    }

    pub(crate) const RETRY_COOLDOWN_SECS: f64 = 5.0;

    #[derive(Default)]
    pub(crate) struct State {
        pub(crate) schedule_poll: Option<Waker>,
        pub(crate) wake_gate: Arc<WakeGate>,
        pub(crate) probe_hit: Arc<AtomicBool>,
        pub(crate) opened_outbox: Vec<ServerKey>,
        pub(crate) probed_outbox: Vec<(ServerKey, String)>,
        pub(crate) cancelled_outbox: VecDeque<CancelledEntry>,
        pub(crate) cancelled_sessions: VecDeque<(ServerKey, String)>,
        pub(crate) in_flight: Arc<Mutex<PersistLedger>>,
        pub(crate) stale_journaled: Vec<StaleJournaled>,
        pub(crate) failed_unjournaled: Vec<FailedUnjournaled>,
        pub(crate) restored_context: Vec<RestoredContext>,
        pub(crate) pending: VecDeque<PendingAction>,
        pub(crate) last_sent_id: Option<(ServerKey, String, String)>,
        explicit_request: bool,
        failure_toast_shown: bool,
        retry_until: f64,
        pub(crate) drain_queued: Cell<bool>,
        pub(crate) view_requested: Cell<bool>,
    }

    pub(crate) fn has_pending_actions(s: &App) -> bool {
        split_bridge::has_staged() || s.kernel.slots.try_untracked(&INBOX_SPLIT).is_some_and(|st| !st.lazy.pending.is_empty())
    }

    pub(crate) fn push_pending(s: &mut App, action: PendingAction) {
        crate::send_failed::driver::sync_bridge(s);
        let queue = &mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending;
        if queue.len() >= MAX_PENDING_ACTIONS {
            let Some(pos) = queue.iter().position(|a| !a.is_durable()) else { return };
            let _evicted = queue.remove(pos);
        }
        queue.push_back(action);
    }

    fn is_queued(s: &App, sid: &str, id: &str) -> bool { Tracked::untracked(&s.inboxes).get(sid).is_some_and(|ib| ib.queued().any(|i| i.id == id)) }
    fn is_steering(s: &App, sid: &str, id: &str) -> bool { Tracked::untracked(&s.inboxes).get(sid).is_some_and(|ib| ib.steering().any(|i| i.id == id)) }
    fn has_inbox_item(s: &App, sid: &str, id: &str) -> bool { Tracked::untracked(&s.inboxes).get(sid).is_some_and(|ib| ib.items.iter().any(|i| i.id == id)) }

    pub(super) fn setup_waker(s: &mut App, _w: Waker) {
        let queued = Arc::new(AtomicBool::new(false));
        let deliver = Mutex::new(s.deliverer());
        let schedule: Waker = Arc::new(move || {
            if queued.swap(true, Ordering::AcqRel) { return; }
            let clear = Arc::clone(&queued);
            let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| {
                clear.store(false, Ordering::Release);
                poll_load(app, tx);
            });
            match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
        });
        let run_now = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
            st.lazy.schedule_poll = Some(Arc::clone(&schedule));
            st.slot.set_waker(Arc::clone(&schedule));
            st.slot.is_loading() || st.slot.is_waiting_retry() || st.phase.is_requested()
                || st.slot.value().is_some() || st.slot.is_failed()
        };
        if run_now { schedule(); }
    }

    fn schedule_poll_now(s: &App) {
        if let Some(f) = s.kernel.slots.try_untracked(&INBOX_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) { f(); }
        else { s.later(Box::new(|app: &mut App, tx: &mut Tx| { poll_load(app, tx); })); }
    }

    pub(crate) fn request_load(s: &mut App, allow_retry: bool, explicit: bool, mut tx: Option<&mut Tx>) {
        let (changed, settled, need_later) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
            st.lazy.view_requested.set(false);
            if !matches!(st.phase, LoadPhase::Failed { stale: true }) { st.lazy.explicit_request |= explicit; }
            let mut changed = false;
            match st.phase {
                LoadPhase::Idle => { st.phase = LoadPhase::Requested { retry: false }; changed = true; }
                LoadPhase::Failed { stale: false } if allow_retry => {
                    if explicit { st.lazy.failure_toast_shown = false; }
                    st.lazy.wake_gate.disarm();
                    st.phase = LoadPhase::Requested { retry: true }; changed = true;
                }
                LoadPhase::Failed { .. } | LoadPhase::Requested { .. } | LoadPhase::Initialized => {}
            }
            let mut need_later = false;
            if let LoadPhase::Requested { retry } = st.phase {
                match tx.as_deref_mut() {
                    Some(tx) if st.slot.is_idle() => { changed |= st.slot.load(tx); }
                    Some(tx) if retry && st.slot.is_failed() => { st.phase = LoadPhase::Requested { retry: false }; changed |= st.slot.retry(tx); }
                    Some(_) => {}
                    None => { need_later = true; }
                }
            }
            (changed, st.slot.value().is_some() || st.slot.is_failed(), need_later)
        };
        if changed { s.kernel.slots.touch(&INBOX_SPLIT); }
        if need_later { schedule_poll_now(s); } else if let Some(tx) = tx { if settled { poll_load(s, tx); } else { sync_wake_timer(s, tx); if changed { wake_app(s); } } }
    }

    pub(crate) fn retry_load(s: &mut App, tx: &mut Tx) { tx.instant(); request_load(s, true, true, Some(tx)); }
    pub(crate) fn reload_or_toast(s: &mut App, tx: &mut Tx) { tx.instant(); if !reload_browser_page() { toast_load_failure(s, "Outbox", true); } }
    pub(crate) fn is_stale(s: &App) -> bool { s.kernel.slots.try_untracked(&INBOX_SPLIT).is_some_and(|st| matches!(st.phase, LoadPhase::Failed { stale: true })) }

    pub(crate) fn take_pending_send_entry(s: &mut App, server: &ServerKey, id: &str) -> Option<PendingSend> {
        let entry = {
            let st = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT)?;
            let pos = st.lazy.pending.iter().position(|a| matches!(a, PendingAction::Send(x) if same_peer_key(&x.origin.server, server) && x.sent.id == id))?;
            let entry = match st.lazy.pending.remove(pos) { Some(PendingAction::Send(x)) => *x, _ => return None };
            remove_in_flight(&st.lazy.in_flight, server, id);
            if st.lazy.last_sent_id.as_ref().is_some_and(|(k, _, lid)| same_peer_key(k, server) && lid == id) { st.lazy.last_sent_id = None; }
            entry
        };
        s.kernel.slots.touch(&INBOX_SPLIT);
        crate::send_failed::driver::schedule_drain_if_ready(s);
        Some(entry)
    }

    pub(crate) fn take_pending_send(s: &mut App, server: &ServerKey, id: &str) -> Option<String> { take_pending_send_entry(s, server, id).map(|e| e.sent.session) }

    pub(crate) fn take_stale_journaled(s: &mut App, server: &ServerKey, id: &str) -> Option<StaleJournaled> {
        let st = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT)?;
        let pos = st.lazy.stale_journaled.iter().position(|x| same_peer_key(&x.origin.server, server) && x.id == id)?;
        remove_in_flight(&st.lazy.in_flight, server, id);
        let item = st.lazy.stale_journaled.swap_remove(pos);
        s.kernel.slots.touch(&INBOX_SPLIT);
        Some(item)
    }

    pub(crate) fn record_failed_unjournaled(s: &mut App, item: FailedUnjournaled) {
        let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
        st.lazy.failed_unjournaled.retain(|x| !(same_peer_key(&x.origin.server, &item.origin.server) && x.entry.id == item.entry.id));
        st.lazy.failed_unjournaled.push(item);
    }

    pub(crate) fn take_failed_unjournaled(s: &mut App, server: &ServerKey, id: &str) -> Option<FailedUnjournaled> {
        let st = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT)?;
        st.lazy.restored_context.retain(|x| !(same_peer_key(&x.server, server) && x.id == id));
        let pos = st.lazy.failed_unjournaled.iter().position(|x| same_peer_key(&x.origin.server, server) && x.entry.id == id)?;
        let item = st.lazy.failed_unjournaled.swap_remove(pos);
        s.kernel.slots.touch(&INBOX_SPLIT);
        Some(item)
    }

    pub(crate) fn record_restored_context(s: &mut App, rc: RestoredContext) {
        let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
        st.lazy.restored_context.retain(|x| !(same_peer_key(&x.server, &rc.server) && x.id == rc.id));
        st.lazy.restored_context.push(rc);
    }

    pub(super) fn attach_pending_context(s: &mut App, id: &str, context: Vec<ContextFile>) {
        let server = s.checkout.active_untracked();
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) else { return };
        attach_in_flight_context(&st.lazy.in_flight, server, id, context.clone());
        if let Some(PendingAction::Send(x)) = st.lazy.pending.iter_mut().find(|a| matches!(a, PendingAction::Send(x) if same_peer_key(&x.origin.server, server) && x.sent.id == id)) {
            x.context = context;
        }
    }

    pub(super) fn seal_replay_start(s: &mut App, allow: bool) {
        let guard = (allow && matches!(Tracked::untracked(&s.route), Route::Draft(_)))
            .then(|| StartGuard { draft_fp: composer_fingerprint(s), target_fp: start_target_fingerprint(s) });
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) else { return };
        if let Some(guard) = guard {
            for action in st.lazy.pending.iter_mut().rev() {
                if let PendingAction::ReplayStart(req) = action && req.guard.is_none() { req.guard = Some(guard); return; }
            }
        } else {
            st.lazy.pending.retain(|a| !matches!(a, PendingAction::ReplayStart(req) if req.guard.is_none()));
        }
    }

    pub(super) fn maybe_retry_queue_backlog(s: &mut App, tx: &mut Tx) {
        if crate::reconnect::down(s) { return; }
        let info = s.kernel.slots.try_untracked(&INBOX_SPLIT).and_then(|st| {
            let has_q = st.lazy.pending.iter().any(|a| !a.is_send());
            (has_q && !st.slot.is_waiting_retry() && matches!(st.phase, LoadPhase::Failed { stale: false }))
                .then_some(st.lazy.retry_until)
        });
        let Some(until) = info else { return };
        let now = tx.clock();
        if !now.is_finite() { return; }
        if until.is_finite() && until > now && until - now <= RETRY_COOLDOWN_SECS {
            tx.wake_after(std::time::Duration::from_secs_f64(until - now));
            return;
        }
        request_load(s, true, false, Some(tx));
    }

    pub(super) fn poll_load(s: &mut App, tx: &mut Tx) -> bool {
        let (needs_step, prune_tokens) = match s.kernel.slots.try_untracked(&INBOX_SPLIT) {
            Some(st) => {
                let needs = st.slot.is_loading() || st.slot.is_waiting_retry() || st.phase.is_requested();
                let prune = !needs && st.lazy.pending.iter().any(|a| !a.token_alive());
                (needs, prune)
            }
            None => (false, false),
        };
        if !needs_step {
            if prune_tokens {
                if let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) {
                    st.lazy.pending.retain(PendingAction::token_alive);
                }
                s.kernel.slots.touch(&INBOX_SPLIT);
                let _ran = crate::send_failed::driver::drain_pending(s, tx);
                return true;
            }
            return false;
        }
        enum Outcome { Pending, Failed { stale: bool, show_toast: bool }, Ready { became_ready: bool } }
        struct PollStep { changed: bool, dropped: bool, outcome: Outcome }
        let now = tx.clock();
        let step = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
            st.lazy.view_requested.set(false);
            let mut changed = false;
            if let LoadPhase::Requested { retry } = st.phase {
                if st.slot.is_idle() { changed |= st.slot.load(tx); }
                else if retry && st.slot.is_failed() { st.phase = LoadPhase::Requested { retry: false }; changed |= st.slot.retry(tx); }
            }
            changed |= st.slot.poll(tx);
            if st.slot.value().is_some() {
                let became_ready = st.phase != LoadPhase::Initialized;
                if became_ready { st.phase = LoadPhase::Initialized; st.lazy.failure_toast_shown = false; st.lazy.retry_until = 0.0; st.lazy.wake_gate.disarm(); }
                st.lazy.explicit_request = false;
                PollStep { changed: changed || became_ready, dropped: false, outcome: Outcome::Ready { became_ready } }
            } else if let Some(stale) = slot_failed_stale(&st.slot) {
                st.lazy.wake_gate.disarm();
                let before = st.lazy.pending.len();
                if stale {
                    st.lazy.pending.retain(PendingAction::is_send);
                } else {
                    st.lazy.pending.retain(|a| a.is_send() || (a.is_durable() && a.token_alive()));
                }
                let dropped = st.lazy.pending.len() != before;
                let same_failure = st.phase == LoadPhase::Failed { stale };
                let outcome = if same_failure {
                    st.lazy.explicit_request = false;
                    Outcome::Pending
                } else {
                    st.phase = LoadPhase::Failed { stale };
                    st.lazy.retry_until = if stale || !now.is_finite() { 0.0 } else { now + RETRY_COOLDOWN_SECS };
                    let show_toast = st.lazy.explicit_request && !st.lazy.failure_toast_shown;
                    st.lazy.failure_toast_shown |= show_toast;
                    st.lazy.explicit_request = false;
                    changed = true;
                    Outcome::Failed { stale, show_toast }
                };
                PollStep { changed: changed || dropped, dropped, outcome }
            } else {
                let before = st.lazy.pending.len();
                st.lazy.pending.retain(PendingAction::token_alive);
                let dropped = st.lazy.pending.len() != before;
                PollStep { changed: changed || dropped, dropped, outcome: Outcome::Pending }
            }
        };
        if step.changed { s.kernel.slots.touch(&INBOX_SPLIT); }
        let mut drained = if step.dropped { crate::send_failed::driver::drain_pending(s, tx) } else { false };
        match step.outcome {
            Outcome::Pending => { sync_wake_timer(s, tx); step.changed || drained }
            Outcome::Failed { stale, show_toast } => {
                if show_toast { toast_load_failure(s, "Outbox", stale); }
                true
            }
            Outcome::Ready { became_ready } => {
                drained |= crate::send_failed::driver::drain_pending(s, tx);
                step.changed || became_ready || drained
            }
        }
    }

    pub(crate) fn replay_queue_action(s: &mut App, m: InboxModule, action: PendingAction, tx: &mut Tx) -> bool {
        if !action.token_alive() { return false; }
        let mut ran = false;
        match action {
            PendingAction::First(f) => {
                let PendingFirst { origin, session, session_known, session_dir, id, after, force } = *f;
                with_server_or_active(s, &origin.server, |s| {
                    if origin.matches_checkout_session(s, &session, session_known, session_dir.as_deref()) {
                        (m.first_queued)(s, &session, &id, after, force);
                        ran = true;
                    }
                });
            }
            PendingAction::Item(a) => if a.origin.matches_target_session(s, &a.session) {
                match a.op {
                    ItemOp::SteerFirst if Tracked::untracked(&s.inboxes).get(&a.session).and_then(|ib| ib.queued().next()).is_some_and(|i| i.id == a.id) => { (m.steer_first)(s, &a.session); ran = true; }
                    ItemOp::Steer if is_queued(s, &a.session, &a.id) => { (m.steer_queued)(s, &a.session, &a.id); ran = true; }
                    ItemOp::QueuePending if is_steering(s, &a.session, &a.id) => { (m.queue_pending)(s, &a.session, &a.id, tx); ran = true; }
                    ItemOp::Withdraw if has_inbox_item(s, &a.session, &a.id) => { (m.withdraw)(s, &a.session, &a.id, tx); ran = true; }
                    _ => {}
                }
            },
            PendingAction::Draft(a) => if a.origin.matches_foreground(s) && composer_fingerprint(s) == a.draft_fp && is_queued(s, &a.session, &a.id) {
                if a.edit { ran = (m.edit_queued)(s, &a.session, &a.id); } else { (m.undo_queued)(s, &a.session, &a.id); ran = true; }
            },
            PendingAction::Reorder(r) => if r.origin.matches_target_session(s, &r.session)
                && Tracked::untracked(&s.inboxes).get(&r.session).is_some_and(|ib| {
                    ib.revision() == r.revision
                        && ib.queued().map(|i| i.id.as_str()).eq(r.expected_order.iter().map(String::as_str))
                })
            {
                (m.reorder_queued)(s, &r.session, r.ids);
                ran = true;
            },
            PendingAction::Unwithdraw(u) => {
                let PendingUnwithdraw { origin, session, session_known, session_dir, removed, draft_fp } = *u;
                with_server_or_active(s, &origin.server, |s| {
                    if origin.matches_checkout_session(s, &session, session_known, session_dir.as_deref())
                        && (s.busy(&session) || composer_fingerprint(s) == draft_fp)
                    {
                        (m.unwithdraw)(s, &session, removed);
                        ran = true;
                    }
                });
            }
            PendingAction::Send(_) | PendingAction::ReplayStart(_) | PendingAction::SendFailed(_) | PendingAction::SendId(_) | PendingAction::OutboxAction(_) | PendingAction::Bridge(_) => {}
        }
        ran
    }
}
