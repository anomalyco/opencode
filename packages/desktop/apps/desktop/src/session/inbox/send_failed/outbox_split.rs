//! Lazy WebAssembly code-splitting boundary (`#[rune::split("inbox_send_failed")]`) for failed-send
//! recovery, delivery receipt checks, and the durable prompt outbox.
//!
//! Per-window split state ([`OutboxSplit`]) lives directly on `InboxSplit` inside `INBOX_SPLIT` and
//! shares its coalesced `App::deliverer()`-backed poll waker (`0` new `App` fields, `0` new
//! `StateSlots`, `0` explicitly declared `WakeKey`s; note `SplitSlot::new_with` calls
//! `mint_wake_key()` internally). On native desktop and unsplit `wasm32` builds, calls dispatch
//! directly to `opencode_feature_inbox::send_failed` (installing `split_bridge` core ops and hooks
//! eagerly before use on unsplit `wasm32`).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_feature_inbox::send_failed::Sent;
use opencode_kit::{client::Write, model::Message, wire_error::WireError};
use rune::Tx;

use crate::App;

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(crate) fn install_eager() {
    use opencode_feature_inbox::send_failed::split_bridge;
    split_bridge::install_core_ops(split_bridge::build_core_ops());
    split_bridge::install_for::<App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) use imp::{
    OutboxSplit, PendingOutbox, PendingOutboxAction, PendingReplayStart, PendingSend,
    PendingSendFailed, PendingSendId, RetryState, SendOp, as_host, as_host_mut,
    attach_pending_context, defer_steer_waiting, footer_unloaded, install_core_when_loaded,
    is_stale, on_close, poll_load, push_non_send, ready_module, record_failed_unjournaled,
    record_restored_context, request_load, seal_replay_start, take_failed_unjournaled,
    take_pending_send, take_pending_send_entry, take_stale_journaled,
};

macro_rules! dispatch_outbox {
    ($s:expr, $field:ident ( $($arg:expr),* $(,)? )) => {{
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            #[cfg(target_arch = "wasm32")]
            install_eager();
            opencode_feature_inbox::send_failed::$field($($arg),*);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = ready_module($s) { (m.$field)($($arg),*); }
    }};
    ($s:expr, $field:ident ( $($arg:expr),* $(,)? ), $fallback:expr) => {{
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            #[cfg(target_arch = "wasm32")]
            install_eager();
            opencode_feature_inbox::send_failed::$field($($arg),*)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = ready_module($s) { (m.$field)($($arg),*) } else { $fallback }
    }};
}

pub(super) fn send_failed(s: &mut App, id: &str, err: &WireError) -> bool { dispatch_outbox!(s, send_failed(s, id, err), super::split::send_failed(s, id, err)) }
pub(crate) fn check_sends(s: &mut App) { dispatch_outbox!(s, check_sends(s), imp::check_sends_unloaded(s)) }
pub(super) fn poll_sends(s: &mut App) -> bool { dispatch_outbox!(s, poll_sends(s), false) }
pub(super) fn judge_sends_by_page(s: &mut App, sid: &str, msgs: &[Message]) -> bool { dispatch_outbox!(s, judge_sends_by_page(s, sid, msgs), super::split::judge_sends_by_page(s, msgs)) }
pub(super) fn judge_sends_by_inbox(s: &mut App, sid: &str, ids: &[String]) -> bool { dispatch_outbox!(s, judge_sends_by_inbox(s, sid, ids), super::split::judge_sends_by_inbox(s, sid, ids)) }
pub(super) fn admitted_send(s: &mut App, id: &str) -> bool { dispatch_outbox!(s, admitted_send(s, id), super::split::send_id_op(s, id, SendOp::Admitted)) }
pub(super) fn open_outbox(s: &mut App) { dispatch_outbox!(s, open_outbox(s), imp::open_outbox_unloaded(s)) }
pub(super) fn listen_outbox(s: &App) { dispatch_outbox!(s, listen_outbox(s)) }
pub(super) fn show_outbox(s: &mut App) { dispatch_outbox!(s, show_outbox(s), imp::show_outbox_unloaded(s)) }
pub(super) fn enqueue_prepared(s: &mut App, sent: Sent, w: Write) -> bool { dispatch_outbox!(s, enqueue_prepared(s, sent, w), super::split::enqueue_start(s, sent, &w)) }
pub(super) fn release_prepared(s: &mut App, id: &str, dir: Option<String>) { dispatch_outbox!(s, release_prepared(s, id, dir)) }
pub(super) fn enqueue_prompt(s: &mut App, sent: Sent, w: Write) -> bool { dispatch_outbox!(s, enqueue_prompt(s, sent, w), super::split::enqueue_prompt(s, sent, w)) }
pub(super) fn tick_outbox(s: &mut App, tx: &mut Tx) -> bool { dispatch_outbox!(s, tick_outbox(s, tx), imp::tick_outbox_unloaded(s, tx)) }
pub(super) fn pump_outbox(s: &mut App) -> bool { dispatch_outbox!(s, pump_outbox(s), imp::pump_outbox_unloaded(s)) }
pub(super) fn restore_draft(s: &mut App, sent: Sent) { dispatch_outbox!(s, restore_draft(s, sent), super::fallback::restore_draft_lite(s, sent)) }
pub(super) fn retry_restored(s: &mut App) -> bool { dispatch_outbox!(s, retry_restored(s), false) }
pub(super) fn outbox_action(s: &mut App, id: &str, action: &str) { dispatch_outbox!(s, outbox_action(s, id, action), super::split::outbox_action(s, id, action)) }
pub(super) fn newest_send(s: &App, before: Option<&str>) -> Option<String> { dispatch_outbox!(s, newest_send(s, before), imp::newest_send_unloaded(s, before)) }
pub(super) fn footer_version(s: &App, id: &str) -> u64 { dispatch_outbox!(s, footer_version(s, id), imp::footer_version_unloaded(s, id)) }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use opencode_feature_inbox::send_failed::{self, Phase, SendFailedHost, Sent};
    use opencode_kit::async_task::try_block_on_ready;
    use opencode_kit::{client::Write, model::Message, servers::ServerKey, wire_error::WireError};
    use opencode_runtime::ContextFile;
    use opencode_runtime::machines::send_failed::Operation;
    use opencode_ui::palette::Pal;
    use rune::split::{SplitSlot, slot};
    use rune::{El, Tracked, Tx};

    use crate::jobs::Apply;
    use crate::queue::split::INBOX_SPLIT;
    use crate::queue::split::lazy::schedule_poll_now;
    use crate::send_failed::fallback::{
        composer_fingerprint, footer_el, probe_outbox_non_empty, start_target_fingerprint,
        sync_load_wake,
    };
    use crate::send_failed::ledger::{
        CancelledEntry, FailedUnjournaled, PersistLedger, RestoredContext, ServerOrigin,
        StaleJournaled, attach_in_flight_context, clear_committed_ledger, persist_state,
        remove_in_flight,
    };
    use crate::send_failed::split::{fail_pending_stale, on_persist_failed, with_server_or_active};
    use crate::servers::runtime::same_peer_key;
    use crate::surfaces::split::{
        ActionOrigin, LoadPhase, MAX_PENDING_ACTIONS, WakeGate, arm_deadline, reload_browser_page,
        slot_failed_stale, toast_load_failure, wake_app,
    };
    use crate::{App, Route, Source};

    const RETRY_COOLDOWN_SECS: f64 = 5.0;
    const SURFACE_NAME: &str = "Outbox";

    /// `Copy` vtable of plain function pointers returned across `#[rune::split("inbox_send_failed")]`.
    #[derive(Clone, Copy)]
    pub(crate) struct OutboxModule {
        as_host: fn(&App) -> &dyn SendFailedHost,
        as_host_mut: fn(&mut App) -> &mut dyn SendFailedHost,
        pub(super) send_failed: fn(&mut App, &str, &WireError) -> bool,
        pub(super) check_sends: fn(&mut App),
        pub(super) poll_sends: fn(&mut App) -> bool,
        pub(super) judge_sends_by_page: fn(&mut App, &str, &[Message]) -> bool,
        pub(super) judge_sends_by_inbox: fn(&mut App, &str, &[String]) -> bool,
        pub(super) admitted_send: fn(&mut App, &str) -> bool,
        accept_send: fn(&mut App, &str) -> bool,
        pub(crate) drop_cancelled: fn(&mut App, &str, &str) -> bool,
        pub(crate) drop_session: fn(&mut App, &str) -> bool,
        pub(super) open_outbox: fn(&mut App),
        pub(super) listen_outbox: fn(&App),
        pub(super) show_outbox: fn(&mut App),
        pub(super) enqueue_prepared: fn(&mut App, Sent, Write) -> bool,
        pub(super) release_prepared: fn(&mut App, &str, Option<String>),
        pub(super) enqueue_prompt: fn(&mut App, Sent, Write) -> bool,
        enqueue_prompt_first: fn(&mut App, Sent, Write) -> bool,
        pub(super) tick_outbox: fn(&mut App, &mut Tx) -> bool,
        pub(super) pump_outbox: fn(&mut App) -> bool,
        pub(super) restore_draft: fn(&mut App, Sent),
        pub(super) retry_restored: fn(&mut App) -> bool,
        pub(super) outbox_action: fn(&mut App, &str, &str),
        pub(super) newest_send: fn(&App, Option<&str>) -> Option<String>,
        pub(super) footer_version: fn(&App, &str) -> u64,
    }

    fn as_host_impl(s: &App) -> &dyn SendFailedHost { s }
    fn as_host_mut_impl(s: &mut App) -> &mut dyn SendFailedHost { s }

    fn build_module() -> OutboxModule {
        send_failed::split_bridge::install_for::<App>();
        OutboxModule {
            as_host: as_host_impl,
            as_host_mut: as_host_mut_impl,
            send_failed: |s, id, err| send_failed::send_failed(s, id, err),
            check_sends: |s| send_failed::check_sends(s),
            poll_sends: |s| send_failed::poll_sends(s),
            judge_sends_by_page: |s, sid, msgs| send_failed::judge_sends_by_page(s, sid, msgs),
            judge_sends_by_inbox: |s, sid, ids| send_failed::judge_sends_by_inbox(s, sid, ids),
            admitted_send: |s, id| send_failed::admitted_send(s, id),
            accept_send: |s, id| send_failed::accept_send(s, id),
            drop_cancelled: |s, sid, id| send_failed::drop_cancelled(s, sid, id),
            drop_session: |s, sid| send_failed::outbox::drop_session(s, sid),
            open_outbox: |s| send_failed::open_outbox(s),
            listen_outbox: |s| send_failed::listen_outbox(s),
            show_outbox: |s| send_failed::show_outbox(s),
            enqueue_prepared: |s, sent, w| send_failed::enqueue_prepared(s, sent, w),
            release_prepared: |s, id, dir| send_failed::release_prepared(s, id, dir),
            enqueue_prompt: |s, sent, w| send_failed::enqueue_prompt(s, sent, w),
            enqueue_prompt_first: |s, sent, w| send_failed::enqueue_prompt_first(s, sent, w),
            tick_outbox: |s, tx| send_failed::tick_outbox(s, tx),
            pump_outbox: |s| send_failed::pump_outbox(s),
            restore_draft: |s, sent| send_failed::restore_draft(s, sent),
            retry_restored: |s| send_failed::retry_restored(s),
            outbox_action: |s, id, action| send_failed::outbox_action(s, id, action),
            newest_send: |s, before| send_failed::newest_send(s, before),
            footer_version: |s, id| send_failed::footer_version(s, id),
        }
    }

    // `#[rune::split]` splices the body block into `async move { $block }` for the generated
    // `const _: ()` wasm32 export without forwarding outer `fn` attributes there.
    #[allow(unused_braces)]
    mod core_loader {
        use opencode_feature_inbox::send_failed::split_bridge::{self, SendFailedCoreOps};

        #[rune::split("inbox", symbol = "inbox_send_failed_core_ops")]
        pub(super) async fn load_inbox_send_failed_core_ops() -> SendFailedCoreOps {
            split_bridge::build_core_ops()
        }
    }

    #[allow(unused_braces)]
    mod loader {
        use super::{OutboxModule, build_module};

        #[rune::split("inbox_send_failed")]
        pub(super) async fn load_outbox_module() -> OutboxModule { build_module() }
    }

    #[derive(Clone, Copy)]
    pub(crate) enum SendOp { Admitted, Accept }

    #[derive(Clone, Copy, Default)]
    pub(crate) enum RetryState { #[default] Idle, Cooldown { until: f64 } }

    #[derive(Clone, Copy)]
    struct StartGuard { draft_fp: u64, target_fp: u64 }

    pub(crate) struct PendingSend {
        pub(crate) origin: ServerOrigin, pub(crate) sent: Sent, pub(crate) context: Vec<ContextFile>,
        pub(crate) write: Write, pub(crate) operation: Operation, pub(crate) why: String,
        pub(crate) admitted: bool, pub(crate) first: bool, pub(crate) durable_base: Option<String>,
        pub(crate) seq: i64, pub(crate) persist_failed: Arc<AtomicBool>,
    }
    pub(crate) struct PendingReplayStart { origin: ActionOrigin, guard: Option<StartGuard> }
    impl PendingReplayStart {
        pub(crate) fn new(origin: ActionOrigin) -> Self { Self { origin, guard: None } }
    }
    pub(crate) struct PendingSendFailed { pub(crate) origin: ServerOrigin, pub(crate) id: String, pub(crate) error: WireError }
    pub(crate) struct PendingSendId { pub(crate) origin: ServerOrigin, pub(crate) id: String, pub(crate) op: SendOp }
    pub(crate) struct PendingOutboxAction { pub(crate) origin: ServerOrigin, pub(crate) id: String, pub(crate) action: String }
    pub(crate) struct PendingSteerWaiting { origin: ActionOrigin, session: String, id: String }

    pub(crate) enum PendingOutbox {
        Send(Box<PendingSend>),
        ReplayStart(Box<PendingReplayStart>),
        SendFailed(Box<PendingSendFailed>),
        SendId(Box<PendingSendId>),
        OutboxAction(Box<PendingOutboxAction>),
        SteerWaiting(Box<PendingSteerWaiting>),
    }

    impl PendingOutbox {
        fn is_durable(&self) -> bool { matches!(self, Self::Send(_) | Self::SendFailed(_) | Self::SendId(_)) }
        pub(crate) fn token_alive(&self) -> bool {
            match self {
                Self::Send(x) => x.origin.token_alive(), Self::ReplayStart(x) => x.origin.token_alive(),
                Self::SendFailed(x) => x.origin.token_alive(), Self::SendId(x) => x.origin.token_alive(),
                Self::OutboxAction(x) => x.origin.token_alive(), Self::SteerWaiting(x) => x.origin.token_alive(),
            }
        }
        pub(crate) fn belongs_to_server(&self, key: &ServerKey) -> bool {
            match self {
                Self::Send(x) => x.origin.belongs_to_server(key), Self::ReplayStart(x) => x.origin.belongs_to_server(key),
                Self::SendFailed(x) => x.origin.belongs_to_server(key), Self::SendId(x) => x.origin.belongs_to_server(key),
                Self::OutboxAction(x) => x.origin.belongs_to_server(key), Self::SteerWaiting(x) => x.origin.belongs_to_server(key),
            }
        }
        pub(crate) fn session(&self) -> Option<&str> {
            match self {
                Self::Send(x) => Some(&x.sent.session),
                Self::SteerWaiting(x) => Some(&x.session),
                _ => None,
            }
        }
    }

    /// Per-window loader slot and durable recovery state stored inside `INBOX_SPLIT`.
    pub(crate) struct OutboxSplit {
        pub(crate) slot: SplitSlot<OutboxModule>,
        pub(crate) phase: LoadPhase,
        wake_gate: Arc<WakeGate>,
        pub(crate) probe_hit: Arc<AtomicBool>,
        pub(crate) opened_outbox: Vec<ServerKey>,
        pub(crate) probed_outbox: Vec<(ServerKey, String)>,
        pub(crate) cancelled_outbox: Vec<CancelledEntry>,
        pub(crate) in_flight: Arc<Mutex<PersistLedger>>,
        pub(crate) stale_journaled: Vec<StaleJournaled>,
        pub(crate) failed_unjournaled: Vec<FailedUnjournaled>,
        pub(crate) restored_context: Vec<RestoredContext>,
        pub(crate) pending: VecDeque<PendingOutbox>,
        pub(crate) last_sent_id: Option<(ServerKey, String, String)>,
        pub(crate) retry: RetryState,
        explicit_request: bool,
        failure_toast_shown: bool,
    }

    impl Default for OutboxSplit {
        fn default() -> Self {
            Self {
                slot: slot(loader::load_outbox_module),
                phase: LoadPhase::Idle,
                wake_gate: Arc::default(),
                probe_hit: Arc::new(AtomicBool::new(false)),
                opened_outbox: Vec::new(),
                probed_outbox: Vec::new(),
                cancelled_outbox: Vec::new(),
                in_flight: Arc::new(Mutex::new(PersistLedger::default())),
                stale_journaled: Vec::new(),
                failed_unjournaled: Vec::new(),
                restored_context: Vec::new(),
                pending: VecDeque::new(),
                last_sent_id: None,
                retry: RetryState::Idle,
                explicit_request: false,
                failure_toast_shown: false,
            }
        }
    }

    impl Drop for OutboxSplit {
        fn drop(&mut self) {
            self.wake_gate.disarm();
            self.slot.clear_waker();
        }
    }

    impl OutboxSplit {
        pub(crate) fn needs_setup_wake(&self) -> bool {
            self.slot.is_loading() || self.slot.is_waiting_retry() || self.phase.is_requested()
                || self.probe_hit.load(Ordering::Acquire) || self.slot.value().is_some() || self.slot.is_failed()
        }
    }

    #[inline]
    pub(crate) fn ready_module(s: &App) -> Option<OutboxModule> {
        let st = s.kernel.slots.try_untracked(&INBOX_SPLIT)?;
        (st.outbox.phase == LoadPhase::Initialized).then(|| st.outbox.slot.value().copied()).flatten()
    }

    #[inline]
    pub(crate) fn as_host(s: &App) -> Option<&dyn SendFailedHost> {
        ready_module(s).map(|m| (m.as_host)(s))
    }

    #[inline]
    pub(crate) fn as_host_mut(s: &mut App) -> Option<&mut dyn SendFailedHost> {
        ready_module(s).map(|m| (m.as_host_mut)(s))
    }

    pub(crate) fn install_core_when_loaded() -> bool {
        if send_failed::split_bridge::has_core_ops() { return true; }
        if rune::split::is_chunk_loaded("inbox")
            && let Some(Ok(ops)) = try_block_on_ready(core_loader::load_inbox_send_failed_core_ops())
        {
            send_failed::split_bridge::install_core_ops(ops);
            return true;
        }
        false
    }

    pub(crate) fn on_close(s: &mut App) {
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) {
            st.outbox.wake_gate.disarm();
            st.outbox.slot.clear_waker();
        }
    }

    pub(crate) fn is_stale(s: &App) -> bool {
        s.kernel.slots.try_untracked(&INBOX_SPLIT).is_some_and(|st| matches!(st.outbox.phase, LoadPhase::Failed { stale: true }))
    }

    pub(crate) fn push_non_send(queue: &mut VecDeque<PendingOutbox>, action: PendingOutbox) {
        if queue.len() >= MAX_PENDING_ACTIONS {
            let Some(pos) = queue.iter().position(|a| !matches!(a, PendingOutbox::Send(_))) else { return };
            queue.remove(pos);
        }
        queue.push_back(action);
    }

    pub(crate) fn defer_steer_waiting(s: &mut App, sid: &str, id: &str) {
        if is_stale(s) { toast_load_failure(s, SURFACE_NAME, true); return; }
        s.sync_history();
        let entry = PendingSteerWaiting { origin: ActionOrigin::capture_for_session(s, Some(sid)), session: sid.to_owned(), id: id.to_owned() };
        push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).outbox.pending, PendingOutbox::SteerWaiting(Box::new(entry)));
        request_load(s, true, true, None);
    }

    fn sync_wake_timer(s: &App, tx: &mut Tx) {
        let Some(st) = s.kernel.slots.try_untracked(&INBOX_SPLIT) else { return };
        let Some(schedule) = st.lazy.schedule_poll.as_ref() else { st.outbox.wake_gate.disarm(); return };
        arm_deadline(&st.outbox.wake_gate, schedule, st.outbox.slot.next_wake_at(), tx.clock());
    }

    pub(crate) fn request_load(s: &mut App, allow_retry: bool, explicit: bool, mut tx: Option<&mut Tx>) {
        let (changed, settled, need_later) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
            let o = &mut st.outbox;
            if !matches!(o.phase, LoadPhase::Failed { stale: true }) { o.explicit_request |= explicit; }
            let mut changed = false;
            match o.phase {
                LoadPhase::Idle => { o.phase = LoadPhase::Requested { retry: false }; o.retry = RetryState::Idle; changed = true; }
                LoadPhase::Failed { stale: false } if allow_retry => {
                    if explicit { o.failure_toast_shown = false; }
                    o.wake_gate.disarm(); o.retry = RetryState::Idle;
                    o.phase = LoadPhase::Requested { retry: true }; changed = true;
                }
                LoadPhase::Failed { .. } | LoadPhase::Requested { .. } | LoadPhase::Initialized => {}
            }
            let mut need_later = false;
            if let LoadPhase::Requested { retry } = o.phase {
                match tx.as_deref_mut() {
                    Some(tx) if o.slot.is_idle() => { changed |= o.slot.load(tx); }
                    Some(tx) if retry && o.slot.is_failed() => { o.phase = LoadPhase::Requested { retry: false }; changed |= o.slot.retry(tx); }
                    Some(_) => {}
                    None => { need_later = true; }
                }
            }
            (changed, o.slot.value().is_some() || o.slot.is_failed(), need_later)
        };
        if changed { s.kernel.slots.touch(&INBOX_SPLIT); }
        if need_later {
            schedule_poll_now(s);
        } else if let Some(tx) = tx {
            if settled { let _polled = poll_load(s, tx); }
            else { sync_wake_timer(s, tx); if changed { wake_app(s); } }
        }
    }

    fn retry_load(s: &mut App, tx: &mut Tx) { tx.instant(); request_load(s, true, true, Some(tx)); }
    fn reload_or_toast(s: &mut App, tx: &mut Tx) { tx.instant(); if !reload_browser_page() { toast_load_failure(s, SURFACE_NAME, true); } }

    pub(crate) fn take_pending_send_entry(s: &mut App, server: &ServerKey, id: &str) -> Option<PendingSend> {
        let entry = {
            let st = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT)?;
            let pos = st.outbox.pending.iter().position(|a| matches!(a, PendingOutbox::Send(x) if same_peer_key(&x.origin.server, server) && x.sent.id == id))?;
            let entry = match st.outbox.pending.remove(pos) { Some(PendingOutbox::Send(x)) => *x, _ => return None };
            remove_in_flight(&st.outbox.in_flight, server, id);
            if st.outbox.last_sent_id.as_ref().is_some_and(|(k, _, lid)| same_peer_key(k, server) && lid == id) { st.outbox.last_sent_id = None; }
            entry
        };
        s.kernel.slots.touch(&INBOX_SPLIT);
        Some(entry)
    }

    pub(crate) fn take_pending_send(s: &mut App, server: &ServerKey, id: &str) -> Option<String> { take_pending_send_entry(s, server, id).map(|e| e.sent.session) }

    pub(crate) fn take_stale_journaled(s: &mut App, server: &ServerKey, id: &str) -> Option<StaleJournaled> {
        let st = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT)?;
        let pos = st.outbox.stale_journaled.iter().position(|x| same_peer_key(&x.origin.server, server) && x.id == id)?;
        remove_in_flight(&st.outbox.in_flight, server, id);
        let item = st.outbox.stale_journaled.swap_remove(pos);
        s.kernel.slots.touch(&INBOX_SPLIT);
        Some(item)
    }

    pub(crate) fn record_failed_unjournaled(s: &mut App, item: FailedUnjournaled) {
        let o = &mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).outbox;
        o.failed_unjournaled.retain(|x| !(same_peer_key(&x.origin.server, &item.origin.server) && x.entry.id == item.entry.id));
        o.failed_unjournaled.push(item);
    }

    pub(crate) fn take_failed_unjournaled(s: &mut App, server: &ServerKey, id: &str) -> Option<FailedUnjournaled> {
        let st = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT)?;
        st.outbox.restored_context.retain(|x| !(same_peer_key(&x.server, server) && x.id == id));
        let pos = st.outbox.failed_unjournaled.iter().position(|x| same_peer_key(&x.origin.server, server) && x.entry.id == id)?;
        let item = st.outbox.failed_unjournaled.swap_remove(pos);
        s.kernel.slots.touch(&INBOX_SPLIT);
        Some(item)
    }

    pub(crate) fn record_restored_context(s: &mut App, rc: RestoredContext) {
        let o = &mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).outbox;
        o.restored_context.retain(|x| !(same_peer_key(&x.server, &rc.server) && x.id == rc.id));
        o.restored_context.push(rc);
    }

    pub(crate) fn attach_pending_context(s: &mut App, id: &str, context: Vec<ContextFile>) {
        let server = s.checkout.active_untracked();
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) else { return };
        attach_in_flight_context(&st.outbox.in_flight, server, id, context.clone());
        if let Some(PendingOutbox::Send(x)) = st.outbox.pending.iter_mut().find(|a| matches!(a, PendingOutbox::Send(x) if same_peer_key(&x.origin.server, server) && x.sent.id == id)) {
            x.context = context;
        }
    }

    pub(crate) fn seal_replay_start(s: &mut App, allow: bool) {
        let guard = (allow && matches!(Tracked::untracked(&s.route), Route::Draft(_)))
            .then(|| StartGuard { draft_fp: composer_fingerprint(s), target_fp: start_target_fingerprint(s) });
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) else { return };
        if let Some(guard) = guard {
            for action in st.outbox.pending.iter_mut().rev() {
                if let PendingOutbox::ReplayStart(req) = action && req.guard.is_none() { req.guard = Some(guard); return; }
            }
        } else {
            st.outbox.pending.retain(|a| !matches!(a, PendingOutbox::ReplayStart(req) if req.guard.is_none()));
        }
    }

    pub(crate) fn poll_load(s: &mut App, tx: &mut Tx) -> bool {
        let (needs_step, prune_tokens) = match s.kernel.slots.try_untracked(&INBOX_SPLIT) {
            Some(st) => {
                let o = &st.outbox;
                let probe = o.phase == LoadPhase::Idle && o.probe_hit.load(Ordering::Acquire) && !o.opened_outbox.is_empty();
                let needs = o.slot.is_loading() || o.slot.is_waiting_retry() || o.phase.is_requested() || probe;
                let prune = !needs && o.pending.iter().any(|a| !a.token_alive());
                (needs, prune)
            }
            None => (false, false),
        };
        if !needs_step {
            if prune_tokens && let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) {
                st.outbox.pending.retain(PendingOutbox::token_alive);
                s.kernel.slots.touch(&INBOX_SPLIT);
                return true;
            }
            return false;
        }
        enum Outcome { Pending, Failed { stale: bool, show_toast: bool }, Ready { became_ready: bool } }
        struct PollStep {
            changed: bool, outcome: Outcome, module: Option<OutboxModule>,
            pending: VecDeque<PendingOutbox>, opened: Vec<ServerKey>,
            cancelled: Vec<CancelledEntry>, failed: Vec<FailedUnjournaled>, probe_hit: bool,
        }
        let now = *s.clock;
        let step = {
            let o = &mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).outbox;
            let mut changed = false;
            if o.phase == LoadPhase::Idle && o.probe_hit.load(Ordering::Acquire) && !o.opened_outbox.is_empty() {
                o.phase = LoadPhase::Requested { retry: false }; o.retry = RetryState::Idle; changed = true;
            }
            if let LoadPhase::Requested { retry } = o.phase {
                if o.slot.is_idle() { changed |= o.slot.load(tx); }
                else if retry && o.slot.is_failed() { o.phase = LoadPhase::Requested { retry: false }; changed |= o.slot.retry(tx); }
            }
            changed |= o.slot.poll(tx);
            if let Some(module) = o.slot.value().copied() {
                let became_ready = o.phase != LoadPhase::Initialized;
                if became_ready {
                    o.phase = LoadPhase::Initialized; o.failure_toast_shown = false; o.retry = RetryState::Idle;
                    o.wake_gate.disarm(); o.stale_journaled.clear(); clear_committed_ledger(&o.in_flight);
                }
                o.explicit_request = false;
                o.last_sent_id = None;
                let pending = std::mem::take(&mut o.pending);
                let opened = if became_ready { std::mem::take(&mut o.opened_outbox) } else { Vec::new() };
                let cancelled = if became_ready { std::mem::take(&mut o.cancelled_outbox) } else { Vec::new() };
                let failed = if became_ready { std::mem::take(&mut o.failed_unjournaled) } else { Vec::new() };
                let probe_hit = o.probe_hit.swap(false, Ordering::AcqRel);
                PollStep { changed: changed || became_ready || !pending.is_empty(), outcome: Outcome::Ready { became_ready }, module: Some(module), pending, opened, cancelled, failed, probe_hit }
            } else if let Some(stale) = slot_failed_stale(&o.slot) {
                o.wake_gate.disarm();
                let pending = if stale {
                    o.probe_hit.store(false, Ordering::Release);
                    std::mem::take(&mut o.pending)
                } else {
                    o.pending.retain(|a| a.is_durable() && a.token_alive());
                    VecDeque::new()
                };
                let same_failure = o.phase == LoadPhase::Failed { stale };
                let outcome = if same_failure {
                    o.explicit_request = false;
                    Outcome::Pending
                } else {
                    o.phase = LoadPhase::Failed { stale };
                    o.retry = if stale || !now.is_finite() { RetryState::Idle } else { RetryState::Cooldown { until: now + RETRY_COOLDOWN_SECS } };
                    let has_sends = !pending.is_empty() || o.pending.iter().any(|a| matches!(a, PendingOutbox::Send(_)));
                    let show_toast = (o.explicit_request || has_sends) && !o.failure_toast_shown;
                    o.failure_toast_shown |= show_toast;
                    o.explicit_request = false;
                    changed = true;
                    Outcome::Failed { stale, show_toast }
                };
                PollStep { changed: changed || !pending.is_empty(), outcome, module: None, pending, opened: Vec::new(), cancelled: Vec::new(), failed: Vec::new(), probe_hit: false }
            } else {
                o.pending.retain(PendingOutbox::token_alive);
                PollStep { changed, outcome: Outcome::Pending, module: None, pending: VecDeque::new(), opened: Vec::new(), cancelled: Vec::new(), failed: Vec::new(), probe_hit: false }
            }
        };
        if step.changed { s.kernel.slots.touch(&INBOX_SPLIT); }
        match step.outcome {
            Outcome::Pending => { sync_wake_timer(s, tx); step.changed }
            Outcome::Failed { stale, show_toast } => {
                if stale && !step.pending.is_empty() { fail_pending_stale(s, step.pending); }
                if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
                true
            }
            Outcome::Ready { became_ready } => {
                let Some(module) = step.module else { return step.changed };
                if became_ready {
                    let _core = install_core_when_loaded();
                    init_loaded(s, module, &step.opened, step.cancelled, step.failed);
                    Tracked::touch(&s.unsent);
                }
                let mut replayed = false;
                for action in step.pending {
                    let ran = replay_action(s, module, action, tx);
                    replayed = replayed || ran;
                }
                if became_ready && step.probe_hit {
                    for key in &step.opened {
                        with_server_or_active(s, key, |s| { let _p = (module.poll_sends)(s); (module.show_outbox)(s); let _pump = (module.pump_outbox)(s); });
                    }
                }
                step.changed || became_ready || replayed
            }
        }
    }

    fn init_loaded(s: &mut App, m: OutboxModule, opened: &[ServerKey], cancelled: Vec<CancelledEntry>, failed: Vec<FailedUnjournaled>) {
        for key in opened { with_server_or_active(s, key, |s| { (m.open_outbox)(s); (m.listen_outbox)(s); }); }
        // Install unloaded cancellations into `Store::Reading`'s fence and restore unjournaled
        // failed entries wiped by `open_outbox`'s `Log::default()` reset before draining snapshots.
        for c in cancelled {
            with_server_or_active(s, &c.server, |s| { let _d = (m.drop_cancelled)(s, &c.session, &c.id); });
        }
        for FailedUnjournaled { origin, entry } in failed {
            if !origin.token_alive() { continue; }
            with_server_or_active(s, &origin.server, |s| { if origin.matches_checkout(s) && s.unsent.get(&entry.id).is_none() { s.unsent.note(entry); } });
        }
    }

    fn replay_action(s: &mut App, m: OutboxModule, action: PendingOutbox, tx: &mut Tx) -> bool {
        if !action.token_alive() { return false; }
        let mut ran = false;
        match action {
            PendingOutbox::Send(send) => {
                let PendingSend { origin, sent, write, admitted, first, .. } = *send;
                let (pending, committed, any_failed) = s.kernel.slots.try_untracked(&INBOX_SPLIT)
                    .map_or((0, false, false), |st| persist_state(&st.outbox.in_flight, &origin.server, &sent.id));
                if any_failed && pending == 0 && !committed { return on_persist_failed(s, &origin.server, &sent.id); }
                let mut handed_off = None;
                with_server_or_active(s, &origin.server, |s| {
                    if !origin.matches_checkout(s) { return; }
                    let id = sent.id.clone();
                    let session = sent.session.clone();
                    let ok = if admitted && first { (m.enqueue_prompt_first)(s, sent, write) } else { (m.enqueue_prompt)(s, sent, write) };
                    if ok {
                        handed_off = Some(id.clone());
                        if admitted && s.unsent.state(&id) == Some(send_failed::State::Waiting) {
                            if let Some(ib) = s.inboxes.get_mut(&session) { ib.remove(&id); }
                            (m.show_outbox)(s);
                        }
                    }
                    ran = ok;
                });
                if let Some(id) = handed_off && let Some(st) = s.kernel.slots.try_untracked(&INBOX_SPLIT) {
                    remove_in_flight(&st.outbox.in_flight, &origin.server, &id);
                }
            }
            PendingOutbox::ReplayStart(r) => if let Some(guard) = r.guard
                && r.origin.matches_foreground(s)
                && composer_fingerprint(s) == guard.draft_fp
                && start_target_fingerprint(s) == guard.target_fp
                && matches!(Tracked::untracked(&s.route), Route::Draft(_))
            {
                s.submit(false, tx);
                ran = true;
            },
            PendingOutbox::SendFailed(f) => {
                let PendingSendFailed { origin, id, error } = *f;
                with_server_or_active(s, &origin.server, |s| { if origin.matches_checkout(s) { ran = (m.send_failed)(s, &id, &error); } });
            }
            PendingOutbox::SendId(x) => {
                let PendingSendId { origin, id, op } = *x;
                with_server_or_active(s, &origin.server, |s| {
                    if origin.matches_checkout(s) { ran = match op { SendOp::Admitted => (m.admitted_send)(s, &id), SendOp::Accept => (m.accept_send)(s, &id) }; }
                });
            }
            PendingOutbox::OutboxAction(a) => {
                let PendingOutboxAction { origin, id, action } = *a;
                with_server_or_active(s, &origin.server, |s| { if origin.matches_checkout(s) && s.unsent.durable(&id).is_some() { (m.outbox_action)(s, &id, &action); ran = true; } });
            }
            PendingOutbox::SteerWaiting(x) => if x.origin.matches_target_session(s, &x.session)
                && Tracked::untracked(&s.inboxes).get(&x.session).and_then(|ib| ib.queued().next()).is_some_and(|i| i.id == x.id)
            {
                s.steer_first_queued(&x.session);
                ran = true;
            },
        }
        ran
    }

    pub(super) fn open_outbox_unloaded(s: &mut App) {
        let key = s.checkout.active_untracked().clone();
        let live_send = matches!(Tracked::untracked(&s.source), Source::Live { allow_send: true, .. });
        let base = if live_send && s.persists() { SendFailedHost::outbox_server(s) } else { None };
        let probe = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
            if live_send && !st.outbox.opened_outbox.iter().any(|k| same_peer_key(k, &key)) { st.outbox.opened_outbox.push(key.clone()); }
            base.and_then(|base| {
                if st.outbox.probed_outbox.iter().any(|(k, b)| same_peer_key(k, &key) && b == &base) { None } else {
                    st.outbox.probed_outbox.push((key, base.clone()));
                    Some((base, Arc::clone(&st.outbox.probe_hit), st.lazy.schedule_poll.clone()))
                }
            })
        };
        if let Some((base, hit, schedule)) = probe {
            let adopt = if base == ServerKey::SIDECAR || base.starts_with("sidecar:") || base.contains("://") { SendFailedHost::outbox_sidecar_adopt(s).0 } else { Vec::new() };
            let settle = base.strip_prefix("sidecar:").filter(|_| !adopt.is_empty()).map(str::to_owned);
            let deliver = Mutex::new(s.deliverer());
            probe_outbox_non_empty(base, adopt, move |non_empty| {
                if !non_empty {
                    if let Some(canon) = settle {
                        let job: Apply = Box::new(move |app: &mut App, _| if app.persists() { crate::send_failed::mark_outbox_sidecar_settled(&canon); });
                        match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
                    }
                    return;
                }
                hit.store(true, Ordering::Release);
                if let Some(sched) = schedule { sched(); } else {
                    let job: Apply = Box::new(|app: &mut App, tx: &mut Tx| {
                        if ready_module(app).is_none() { request_load(app, false, false, Some(tx)); }
                    });
                    match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
                }
            });
        }
    }

    enum LoadRetry { Skip, Wait(f64), Now }

    fn outbox_load_retry(s: &App) -> LoadRetry {
        if crate::reconnect::down(s) { return LoadRetry::Skip; }
        let Some(st) = s.kernel.slots.try_untracked(&INBOX_SPLIT) else { return LoadRetry::Skip };
        let o = &st.outbox;
        if !matches!(o.phase, LoadPhase::Failed { stale: false }) || o.slot.is_waiting_retry() { return LoadRetry::Skip; }
        let now = *s.clock;
        if !now.is_finite() { return LoadRetry::Skip; }
        match o.retry {
            RetryState::Cooldown { until } if until.is_finite() && until > now && until - now <= RETRY_COOLDOWN_SECS => LoadRetry::Wait(until),
            RetryState::Idle | RetryState::Cooldown { .. } => LoadRetry::Now,
        }
    }

    fn has_probe_hit(s: &App) -> bool {
        s.kernel.slots.try_untracked(&INBOX_SPLIT).is_some_and(|st| st.outbox.probe_hit.load(Ordering::Acquire) && !st.outbox.opened_outbox.is_empty())
    }

    pub(super) fn tick_outbox_unloaded(s: &mut App, tx: &mut Tx) -> bool {
        let unsent = Tracked::untracked(&s.unsent);
        let mut wait_until = None;
        if (unsent.session_ids().next().is_some() && (unsent.waiting_for_link() || unsent.slow_writes(*s.clock))) || has_probe_hit(s) {
            let retry = match outbox_load_retry(s) {
                LoadRetry::Now => true,
                LoadRetry::Wait(until) => { wait_until = Some(until); false }
                LoadRetry::Skip => false,
            };
            request_load(s, retry, false, Some(&mut *tx));
        }
        sync_load_wake(s, wait_until, tx);
        false
    }

    pub(super) fn pump_outbox_unloaded(s: &mut App) -> bool {
        if Tracked::untracked(&s.unsent).waiting_for_link() || has_probe_hit(s) {
            let retry = matches!(outbox_load_retry(s), LoadRetry::Now);
            request_load(s, retry, false, None);
        }
        false
    }

    pub(super) fn check_sends_unloaded(s: &mut App) {
        if Tracked::untracked(&s.unsent).waiting_for_link() { request_load(s, false, false, None); }
    }

    pub(super) fn show_outbox_unloaded(s: &mut App) {
        if Tracked::untracked(&s.unsent).session_ids().next().is_some() { request_load(s, false, false, None); }
    }

    pub(super) fn newest_send_unloaded(s: &App, before: Option<&str>) -> Option<String> {
        let active = s.checkout.active_untracked();
        s.kernel.slots.try_untracked(&INBOX_SPLIT)?.outbox.last_sent_id.as_ref()
            .filter(|(k, _, id)| same_peer_key(k, active) && Some(id.as_str()) != before)
            .map(|(_, _, id)| id.clone())
    }

    pub(super) fn footer_version_unloaded(s: &App, id: &str) -> u64 {
        if s.unsent.get(id).is_none() { return 0; }
        let tag = s.kernel.slots.try_get(&INBOX_SPLIT).map_or(0u64, |st| match st.outbox.phase {
            LoadPhase::Idle => 0, LoadPhase::Requested { .. } => 1, LoadPhase::Initialized => 2,
            LoadPhase::Failed { stale: false } => 3, LoadPhase::Failed { stale: true } => 4,
        });
        tag | 8
    }

    pub(crate) fn footer_unloaded(s: &App, p: &Pal, id: &str) -> Option<El> {
        let sent = s.unsent.get(id)?;
        if matches!(sent.phase, Phase::Accepted | Phase::Preparing) { return None; }
        let phase = s.kernel.slots.try_get(&INBOX_SPLIT).map_or(LoadPhase::Idle, |st| st.outbox.phase);
        let sending_ok = sent.journaled && !sent.inbox && !sent.creates();
        footer_el(p, id, phase, sending_ok, retry_load, reload_or_toast)
    }
}
