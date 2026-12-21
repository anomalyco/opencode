//! Lazy WebAssembly code-splitting boundary (`#[rune::split("send_failed")]`) for
//! `opencode-feature-inbox::send_failed` (durable outbox I/O, receipt polling, retry/edit
//! recovery, and per-message send status footers).
//!
//! `opencode-feature-inbox` has no `build.rs` check-cfg for `rune_wasm_split`, so its
//! `send_failed::split_bridge` compiles under `target_arch = "wasm32"`. Unsplit `wasm32` builds
//! install hooks synchronously via [`install_eager`] before Frame 0; split `wasm32` builds wire
//! [`setup_waker`] and [`on_close`] through `HookSplitSpec` while keeping `inbox.wasm` and
//! `app_bg.wasm` free of `send_failed` bodies and `<App as SendFailedHost>` vtable coercions.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(crate) fn install_eager() {
    opencode_feature_inbox::send_failed::split_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(crate) fn ensure_eager() {
    if !opencode_feature_inbox::send_failed::split_bridge::is_ready() {
        install_eager();
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) use imp::{
    LoadRetry, admitted_send, check_sends, drop_cancelled, drop_session, enqueue_prepared,
    enqueue_prompt, footer, footer_version, footer_version_tag, is_ready, is_stale,
    judge_sends_by_inbox, judge_sends_by_page, listen_outbox, load_phase_and_request, load_retry,
    newest_send, on_close, on_send_result, open_outbox, outbox_action, poll_sends, pump_outbox,
    release_prepared, reload_or_toast, request_from_probe, request_load, restore_draft, retry_load,
    retry_restored, send_failed, setup_waker, show_outbox, tick_outbox,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    use opencode_feature_inbox::send_failed::split_bridge::{self, LoadState};
    use opencode_feature_inbox::send_failed::{
        self, Phase, SendFailedHost, SendResult, Sent, State,
    };
    use opencode_kernel::Slot;
    use opencode_kit::client::Write;
    use opencode_kit::model::Message;
    use opencode_kit::servers::ServerKey;
    use opencode_kit::wire_error::WireError;
    use opencode_ui::palette::Pal;
    use rune::{El, Tracked, Tx, WakeKey, Waker};

    use super::super::fallback::{
        composer_fingerprint, delete_outbox_row, restore_draft_lite, start_target_fingerprint,
    };
    use super::super::ledger::{
        CancelledEntry, FailedUnjournaled, PersistLedger, clear_committed_ledger, persist_state,
        remove_in_flight,
    };
    use super::super::split::{fail_pending_stale, on_persist_failed, with_server_or_active};
    use crate::queue::split::lazy::{
        PendingAction, PendingOutboxAction, PendingSend, PendingSendFailed, PendingSendId,
        RETRY_COOLDOWN_SECS, SendOp, drain_queue_pending,
    };
    use crate::queue::split::{INBOX_SPLIT, ready_module};
    use crate::surfaces::split::LoadPhase;
    use crate::surfaces::split::hook_driver::{
        self, HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant,
    };
    use crate::{App, Route};

    /// Unique even ASCII `WakeKey` (`b"snd_fail"`, LSB `0`).
    const SEND_FAILED_WAKE_KEY: WakeKey = WakeKey::new(0x736e_645f_6661_696c);
    const SURFACE_NAME: &str = "Outbox";

    /// Retry disposition after a transient `send_failed` chunk load failure.
    pub(crate) enum LoadRetry { Skip, Wait(f64), Now }

    type AppStrBoolFn = fn(&mut App, &str) -> bool;
    type AppPairBoolFn = fn(&mut App, &str, &str) -> bool;
    type AppEnqueueFn = fn(&mut App, Sent, Write) -> bool;
    type AppRemapFn = fn(&mut App, &str, &[(String, String)]);

    #[derive(Clone, Copy)]
    struct SendFailedModule {
        send_failed: fn(&mut App, &str, &WireError) -> bool,
        check_sends: fn(&mut App),
        poll_sends: fn(&mut App) -> bool,
        judge_sends_by_page: fn(&mut App, &str, &[Message]) -> bool,
        judge_sends_by_inbox: fn(&mut App, &str, &[String]) -> bool,
        admitted_send: AppStrBoolFn,
        accept_send: AppStrBoolFn,
        drop_cancelled: AppPairBoolFn,
        drop_session: AppPairBoolFn,
        open_outbox: fn(&mut App),
        listen_outbox: fn(&App),
        show_outbox: fn(&mut App),
        enqueue_prepared: AppEnqueueFn,
        release_prepared: fn(&mut App, &str, Option<String>),
        enqueue_prompt: AppEnqueueFn,
        enqueue_prompt_first: AppEnqueueFn,
        remap_first_after: AppRemapFn,
        steer_waiting_outbox: AppPairBoolFn,
        tick_outbox: fn(&mut App, &mut Tx) -> bool,
        pump_outbox: fn(&mut App) -> bool,
        restore_draft: fn(&mut App, Sent),
        retry_restored: fn(&mut App) -> bool,
        outbox_action: fn(&mut App, &str, &str),
        newest_send: fn(&App, Option<&str>) -> Option<String>,
        footer: fn(&App, &Pal, &str) -> Option<El>,
        footer_version: fn(&App, &str) -> u64,
        on_send_result: fn(&mut App, &str, SendResult),
    }

    static SEND_FAILED_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static MODULE: Cell<Option<SendFailedModule>> = const { Cell::new(None) };
        static RETRY_UNTIL: Cell<f64> = const { Cell::new(0.0) };
        static LATER_QUEUED: Cell<bool> = const { Cell::new(false) };
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &SEND_FAILED_SPLIT,
        local: &LOCAL,
        wake_key: SEND_FAILED_WAKE_KEY,
        load: load_boxed,
        poll_fn: poll,
        register_host: || {
            split_bridge::register_host(|| SPEC.wake(), |h| hook_driver::reload_or_toast(h, SURFACE_NAME));
        },
        has_request: split_bridge::has_request,
        take_requests: split_bridge::take_requests,
        set_loading: || split_bridge::set_state(LoadState::Loading),
        set_failed: |stale| split_bridge::set_state(LoadState::Failed { stale }),
        on_close_discard: Some(split_bridge::reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(on_failed),
            on_retry_pending: Some(on_retry_pending),
        },
    };

    fn has_unsent(s: &App) -> bool {
        Tracked::untracked(&s.unsent).session_ids().next().is_some()
    }

    fn schedule_later(s: &App) {
        if LATER_QUEUED.replace(true) { return; }
        s.later(Box::new(|app: &mut App, tx: &mut Tx| {
            LATER_QUEUED.set(false);
            let _ran = SPEC.poll(app, tx);
        }));
    }

    fn matches_base(base: &Option<String>, durable_base: &Option<String>) -> bool {
        base.is_none() || durable_base.as_deref() == base.as_deref()
    }

    fn partition_send_pending(pending: &mut VecDeque<PendingAction>) -> VecDeque<PendingAction> {
        let mut sends = VecDeque::new();
        let mut keep = VecDeque::new();
        for action in std::mem::take(pending) {
            if action.is_send() { sends.push_back(action); } else { keep.push_back(action); }
        }
        *pending = keep;
        sends
    }

    fn on_retry_pending(s: &mut App, tx: &mut Tx) {
        RETRY_UNTIL.set(0.0);
        if split_bridge::has_deferred() || has_unsent(s) { invalidate_instant(tx); }
    }

    fn on_failed(s: &mut App, tx: &mut Tx, changed: bool) {
        if !changed { return; }
        if split_bridge::is_stale() {
            handle_stale_failure(s, tx);
            if split_bridge::has_deferred() || has_unsent(s) { invalidate_instant(tx); }
            return;
        }
        let now = tx.clock();
        RETRY_UNTIL.set(if now.is_finite() { now + RETRY_COOLDOWN_SECS } else { 0.0 });
        let had_slot = if let Some(st) = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT) {
            st.lazy.pending.retain(|a| !a.is_send() || (a.is_durable() && a.token_alive()));
            true
        } else {
            false
        };
        if had_slot { s.kernel.slots.touch(&INBOX_SPLIT); }
        if split_bridge::has_deferred() || has_unsent(s) { invalidate_instant(tx); }
    }

    fn handle_stale_failure(s: &mut App, tx: &mut Tx) {
        let pending_drops = split_bridge::take_pending_drops();
        let pending_ids = split_bridge::take_pending_send_ids();
        split_bridge::clear_pending_non_drops();
        let taken: Option<(VecDeque<PendingAction>, Arc<Mutex<PersistLedger>>)> = {
            s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT).map(|st| {
                st.lazy.probe_hit.store(false, Ordering::Release);
                (partition_send_pending(&mut st.lazy.pending), Arc::clone(&st.lazy.in_flight))
            })
        };
        if let Some((mut sends, ledger)) = taken {
            s.kernel.slots.touch(&INBOX_SPLIT);
            for (base, _, id) in &pending_drops {
                sends.retain(|a| {
                    let drop_it = matches!(a, PendingAction::Send(x) if x.sent.id == *id && matches_base(base, &x.durable_base));
                    if drop_it && let PendingAction::Send(x) = a { remove_in_flight(&ledger, &x.origin.server, &x.sent.id); }
                    !drop_it
                });
            }
            let mut accepted: Vec<(ServerKey, Option<String>, String)> = Vec::new();
            for (base, id, _) in &pending_ids {
                sends.retain(|a| {
                    let hit = matches!(a, PendingAction::Send(x) if x.sent.id == *id && matches_base(base, &x.durable_base));
                    if hit && let PendingAction::Send(x) = a {
                        remove_in_flight(&ledger, &x.origin.server, &x.sent.id);
                        accepted.push((x.origin.server.clone(), x.durable_base.clone(), x.sent.id.clone()));
                    }
                    !hit
                });
            }
            for (server, durable_base, id) in accepted {
                if let Some(base) = durable_base { delete_outbox_row(base, id.clone()); }
                with_server_or_active(s, &server, |s| {
                    if let Some(mut sent) = s.unsent.take(&id) {
                        sent.phase = Phase::Accepted;
                        s.unsent.note(sent);
                    }
                });
            }
            if !sends.is_empty() { fail_pending_stale(s, sends); }
        }
        if let Some(m) = ready_module(s) { drain_queue_pending(s, m, tx); }
    }

    fn build_module() -> SendFailedModule {
        SendFailedModule {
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
            remap_first_after: |s, sid, moved| send_failed::remap_first_after(s, sid, moved),
            steer_waiting_outbox: |s, sid, id| send_failed::steer_waiting_outbox(s, sid, id),
            tick_outbox: |s, tx| send_failed::tick_outbox(s, tx),
            pump_outbox: |s| send_failed::pump_outbox(s),
            restore_draft: |s, sent| send_failed::restore_draft(s, sent),
            retry_restored: |s| send_failed::retry_restored(s),
            outbox_action: |s, id, action| send_failed::outbox_action(s, id, action),
            newest_send: |s, before| send_failed::newest_send(s, before),
            footer: send_failed::view::footer::<App>,
            footer_version: |s, id| send_failed::view::footer_version(s, id),
            on_send_result: App::on_send_result_impl,
        }
    }

    struct PendingOutbox {
        sends: VecDeque<PendingAction>,
        opened: Vec<ServerKey>,
        cancelled: Vec<CancelledEntry>,
        failed: Vec<FailedUnjournaled>,
        ledger: Arc<Mutex<PersistLedger>>,
        probe_hit: bool,
    }

    fn take_pending_outbox(s: &mut App) -> Option<PendingOutbox> {
        let taken = s.kernel.slots.try_get_mut_untracked(&INBOX_SPLIT).map(|st| {
            st.lazy.stale_journaled.clear();
            clear_committed_ledger(&st.lazy.in_flight);
            st.lazy.last_sent_id = None;
            PendingOutbox {
                sends: partition_send_pending(&mut st.lazy.pending),
                opened: std::mem::take(&mut st.lazy.opened_outbox),
                cancelled: std::mem::take(&mut st.lazy.cancelled_outbox),
                failed: std::mem::take(&mut st.lazy.failed_unjournaled),
                ledger: Arc::clone(&st.lazy.in_flight),
                probe_hit: st.lazy.probe_hit.swap(false, Ordering::AcqRel),
            }
        });
        if taken.is_some() { s.kernel.slots.touch(&INBOX_SPLIT); }
        taken
    }

    fn for_outbox_base(s: &mut App, opened: &[ServerKey], base: Option<&str>, mut f: impl FnMut(&mut App)) {
        let active = s.checkout.active_untracked().clone();
        let mut applied = false;
        for key in std::iter::once(&active).chain(opened) {
            with_server_or_active(s, key, |s| {
                if !applied && SendFailedHost::outbox_server(s).as_deref() == base {
                    f(s);
                    applied = true;
                }
            });
            if applied { return; }
        }
    }

    fn install_hooks(s: &mut App, tx: &mut Tx) {
        split_bridge::install_for::<App>();
        let module = build_module();
        MODULE.set(Some(module));
        RETRY_UNTIL.set(0.0);
        let pending_drops = split_bridge::take_pending_drops();
        let pending_ids = split_bridge::take_pending_send_ids();
        let pending_steers = split_bridge::take_pending_steers();
        let pending_remaps = split_bridge::take_pending_remaps();
        let (opened, probe_hit, mut sends, cancelled, mut failed, ledger) = match take_pending_outbox(s) {
            Some(st) => (st.opened, st.probe_hit, st.sends, st.cancelled, st.failed, Some(st.ledger)),
            None => (Vec::new(), false, VecDeque::new(), Vec::new(), Vec::new(), None),
        };
        for (base, _, id) in &pending_drops {
            sends.retain(|a| {
                let drop_it = matches!(a, PendingAction::Send(x) if x.sent.id == *id && matches_base(base, &x.durable_base));
                if drop_it && let PendingAction::Send(x) = a && let Some(ref l) = ledger { remove_in_flight(l, &x.origin.server, &x.sent.id); }
                !drop_it
            });
            failed.retain(|f| f.entry.id != *id);
        }
        for key in &opened {
            with_server_or_active(s, key, |s| { (module.open_outbox)(s); (module.listen_outbox)(s); });
        }
        for c in cancelled {
            with_server_or_active(s, &c.server, |s| { let _dropped = (module.drop_cancelled)(s, &c.session, &c.id); });
        }
        for (base, session, id) in &pending_drops {
            for_outbox_base(s, &opened, base.as_deref(), |s| { let _dropped = (module.drop_cancelled)(s, session, id); });
        }
        for FailedUnjournaled { origin, entry } in failed {
            if !origin.token_alive() { continue; }
            with_server_or_active(s, &origin.server, |s| {
                if origin.matches_checkout(s) && s.unsent.get(&entry.id).is_none() { s.unsent.note(entry); }
            });
        }
        for action in sends { replay_send_action(s, module, action, tx); }
        for (base, session, moved) in pending_remaps {
            for_outbox_base(s, &opened, base.as_deref(), |s| { (module.remap_first_after)(s, &session, &moved); });
        }
        for (base, session, id) in pending_steers {
            for_outbox_base(s, &opened, base.as_deref(), |s| { let _ok = (module.steer_waiting_outbox)(s, &session, &id); });
        }
        for (base, id, admitted) in pending_ids {
            for_outbox_base(s, &opened, base.as_deref(), |s| {
                let _ok = if admitted { (module.admitted_send)(s, &id) } else { (module.accept_send)(s, &id) };
            });
        }
        if probe_hit {
            for key in &opened {
                with_server_or_active(s, key, |s| { let _p = (module.poll_sends)(s); (module.show_outbox)(s); let _m = (module.pump_outbox)(s); });
            }
        }
        if let Some(m) = ready_module(s) { drain_queue_pending(s, m, tx); }
        if split_bridge::take_deferred() || has_unsent(s) { tx.invalidate_memos_by_prefix(""); }
        tx.instant();
    }

    fn replay_send_action(s: &mut App, m: SendFailedModule, action: PendingAction, tx: &mut Tx) {
        if !action.token_alive() { return; }
        match action {
            PendingAction::Send(send) => {
                let PendingSend { origin, sent, write, admitted, first, .. } = *send;
                let (pending, committed, any_failed) = s.kernel.slots.try_untracked(&INBOX_SPLIT)
                    .map_or((0, false, false), |st| persist_state(&st.lazy.in_flight, &origin.server, &sent.id));
                if any_failed && pending == 0 && !committed { let _recovered = on_persist_failed(s, &origin.server, &sent.id); return; }
                let mut handed_off = None;
                with_server_or_active(s, &origin.server, |s| {
                    if !origin.matches_checkout(s) { return; }
                    let id = sent.id.clone();
                    let session = sent.session.clone();
                    let ok = if admitted && first { (m.enqueue_prompt_first)(s, sent, write) } else { (m.enqueue_prompt)(s, sent, write) };
                    if ok {
                        handed_off = Some(id.clone());
                        if admitted && s.unsent.state(&id) == Some(State::Waiting) {
                            if let Some(ib) = s.inboxes.get_mut(&session) { ib.remove(&id); }
                            (m.show_outbox)(s);
                        }
                    }
                });
                if let Some(id) = handed_off && let Some(st) = s.kernel.slots.try_untracked(&INBOX_SPLIT) {
                    remove_in_flight(&st.lazy.in_flight, &origin.server, &id);
                }
            }
            PendingAction::ReplayStart(r) => if let Some(guard) = r.guard
                && r.origin.matches_foreground(s)
                && composer_fingerprint(s) == guard.draft_fp
                && start_target_fingerprint(s) == guard.target_fp
                && matches!(Tracked::untracked(&s.route), Route::Draft(_))
            {
                s.submit(false, tx);
            },
            PendingAction::SendFailed(f) => {
                let PendingSendFailed { origin, id, error } = *f;
                with_server_or_active(s, &origin.server, |s| { if origin.matches_checkout(s) { let _ran = (m.send_failed)(s, &id, &error); } });
            }
            PendingAction::SendId(x) => {
                let PendingSendId { origin, id, op } = *x;
                with_server_or_active(s, &origin.server, |s| {
                    if origin.matches_checkout(s) {
                        let _ran = match op { SendOp::Admitted => (m.admitted_send)(s, &id), SendOp::Accept => (m.accept_send)(s, &id) };
                    }
                });
            }
            PendingAction::OutboxAction(a) => {
                let PendingOutboxAction { origin, id, action } = *a;
                with_server_or_active(s, &origin.server, |s| { if origin.matches_checkout(s) && s.unsent.durable(&id).is_some() { (m.outbox_action)(s, &id, &action); } });
            }
            _ => {}
        }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("send_failed")]
        pub(super) async fn load_send_failed_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_send_failed_module()) }
    fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
    pub(crate) fn setup_waker(s: &mut App, waker: Waker) {
        LATER_QUEUED.set(false);
        SPEC.setup_waker(s, waker);
    }

    /// Disarms timers, discards transient bridge state, and resets `HookSplitDriver` on close.
    pub(crate) fn on_close(s: &mut App) {
        RETRY_UNTIL.set(0.0);
        LATER_QUEUED.set(false);
        SPEC.on_close(s);
        if !split_bridge::is_ready()
            && !split_bridge::is_stale()
            && let Some(driver) = s.kernel.slots.try_get_mut_untracked(&SEND_FAILED_SPLIT)
        {
            *driver = HookSplitDriver::default();
        }
    }

    #[inline] pub(crate) fn is_ready() -> bool { MODULE.get().is_some() }
    #[inline] pub(crate) fn is_stale() -> bool { split_bridge::is_stale() }
    #[inline] pub(crate) fn request_from_probe() -> bool { split_bridge::request_load() }
    #[inline] pub(crate) fn footer_version_tag() -> u64 { split_bridge::state_tag() }

    pub(crate) fn request_load(s: &mut App, allow_retry: bool, tx: Option<&mut Tx>) {
        if MODULE.get().is_some() { return; }
        let woken = match split_bridge::state() {
            LoadState::Failed { stale: false } if allow_retry => {
                RETRY_UNTIL.set(0.0);
                split_bridge::request_retry()
            }
            LoadState::Failed { .. } => return,
            LoadState::Idle | LoadState::Loading | LoadState::Ready => split_bridge::request_load(),
        };
        if let Some(tx) = tx {
            let _ran = SPEC.poll(s, tx);
        } else if !woken {
            schedule_later(s);
        }
    }

    pub(crate) fn load_phase_and_request(s: &App) -> LoadPhase {
        let state = split_bridge::state();
        let woken = split_bridge::defer_load();
        if state == LoadState::Idle && !woken { schedule_later(s); }
        match state {
            LoadState::Idle | LoadState::Loading => LoadPhase::Requested { retry: false },
            LoadState::Ready => LoadPhase::Initialized,
            LoadState::Failed { stale } => LoadPhase::Failed { stale },
        }
    }

    pub(crate) fn load_retry(s: &App) -> LoadRetry {
        if crate::reconnect::down(s) || split_bridge::state() != LoadState::Failed { stale: false } {
            return LoadRetry::Skip;
        }
        let now = *s.clock;
        if !now.is_finite() { return LoadRetry::Skip; }
        let until = RETRY_UNTIL.get();
        if until.is_finite() && until > now && until - now <= RETRY_COOLDOWN_SECS {
            LoadRetry::Wait(until - now)
        } else {
            LoadRetry::Now
        }
    }

    pub(crate) fn retry_load(s: &mut App, tx: &mut Tx) {
        tx.instant();
        request_load(s, true, Some(tx));
    }

    pub(crate) fn reload_or_toast(s: &mut App, tx: &mut Tx) {
        tx.instant();
        hook_driver::reload_or_toast(s, SURFACE_NAME);
    }

    macro_rules! dispatch {
        ($field:ident ( $($arg:expr),* $(,)? )) => {{
            if let Some(m) = MODULE.get() { (m.$field)($($arg),*); }
        }};
        ($field:ident ( $($arg:expr),* $(,)? ), $fallback:expr) => {{
            if let Some(m) = MODULE.get() { (m.$field)($($arg),*) } else { $fallback }
        }};
    }

    pub(crate) fn send_failed(s: &mut App, id: &str, err: &WireError) -> bool { dispatch!(send_failed(s, id, err), super::super::split::send_failed(s, id, err)) }
    pub(crate) fn check_sends(s: &mut App) { dispatch!(check_sends(s), super::super::split::check_sends(s)) }
    pub(crate) fn poll_sends(s: &mut App) -> bool { dispatch!(poll_sends(s), false) }
    pub(crate) fn judge_sends_by_page(s: &mut App, sid: &str, msgs: &[Message]) -> bool { dispatch!(judge_sends_by_page(s, sid, msgs), super::super::split::judge_sends_by_page(s, msgs)) }
    pub(crate) fn judge_sends_by_inbox(s: &mut App, sid: &str, ids: &[String]) -> bool { dispatch!(judge_sends_by_inbox(s, sid, ids), super::super::split::judge_sends_by_inbox(s, sid, ids)) }
    pub(crate) fn admitted_send(s: &mut App, id: &str) -> bool { dispatch!(admitted_send(s, id), super::super::split::send_id_op(s, id, SendOp::Admitted)) }
    pub(crate) fn drop_cancelled(s: &mut App, sid: &str, id: &str) -> bool { dispatch!(drop_cancelled(s, sid, id), false) }
    pub(crate) fn drop_session(s: &mut App, sid: &str) -> bool { dispatch!(drop_session(s, sid), false) }
    pub(crate) fn open_outbox(s: &mut App) { dispatch!(open_outbox(s), super::super::split::open_outbox(s)) }
    pub(crate) fn listen_outbox(s: &App) { dispatch!(listen_outbox(s)) }
    pub(crate) fn show_outbox(s: &mut App) { dispatch!(show_outbox(s), super::super::split::show_outbox(s)) }
    pub(crate) fn enqueue_prepared(s: &mut App, sent: Sent, w: Write) -> bool { dispatch!(enqueue_prepared(s, sent, w), super::super::split::enqueue_start(s, sent, &w)) }
    pub(crate) fn release_prepared(s: &mut App, id: &str, dir: Option<String>) { dispatch!(release_prepared(s, id, dir)) }
    pub(crate) fn enqueue_prompt(s: &mut App, sent: Sent, w: Write) -> bool { dispatch!(enqueue_prompt(s, sent, w), super::super::split::enqueue_prompt(s, sent, w)) }
    pub(crate) fn tick_outbox(s: &mut App, tx: &mut Tx) -> bool { dispatch!(tick_outbox(s, tx), super::super::split::tick_outbox(s, tx)) }
    pub(crate) fn pump_outbox(s: &mut App) -> bool { dispatch!(pump_outbox(s), super::super::split::pump_outbox(s)) }
    pub(crate) fn restore_draft(s: &mut App, sent: Sent) { dispatch!(restore_draft(s, sent), restore_draft_lite(s, sent)) }
    pub(crate) fn retry_restored(s: &mut App) -> bool { dispatch!(retry_restored(s), false) }
    pub(crate) fn outbox_action(s: &mut App, id: &str, action: &str) { dispatch!(outbox_action(s, id, action), super::super::split::outbox_action(s, id, action)) }
    pub(crate) fn newest_send(s: &App, before: Option<&str>) -> Option<String> { dispatch!(newest_send(s, before), super::super::split::newest_send(s, before)) }
    pub(crate) fn footer(s: &App, p: &Pal, id: &str) -> Option<El> { dispatch!(footer(s, p, id), super::super::split::footer(s, p, id)) }
    pub(crate) fn footer_version(s: &App, id: &str) -> u64 { dispatch!(footer_version(s, id), super::super::split::footer_version(s, id)) }
    pub(crate) fn on_send_result(s: &mut App, id: &str, result: SendResult) { dispatch!(on_send_result(s, id, result)) }
}
