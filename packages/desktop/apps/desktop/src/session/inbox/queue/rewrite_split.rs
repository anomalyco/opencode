//! Lazy WebAssembly code-splitting boundary (`#[rune::split("inbox_rewrite")]`) for queue edit,
//! reorder, queue-first activation, unwithdraw, and `opencode_kit::client::rewrite` job execution.
//!
//! `opencode-feature-inbox` has no `build.rs` check-cfg for `rune_wasm_split`, so
//! `queue::rewrite_bridge` compiles strictly under `target_arch = "wasm32"`. Unsplit `wasm32`
//! builds call [`install_eager`] before Frame 0; split builds drive loads via `HookSplitSpec`
//! (`HookMode::Retryable`, `StaleToast::Once`) with `0` new `App` fields, leaving `send_failed`
//! and normal queue display, steer, and cancel intact inside `inbox`.

#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() { opencode_feature_inbox::queue::rewrite_bridge::install(); }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{cancel_for_server, cancel_for_sessions, on_close, poll_if_pending, setup_waker, spawn_restore, spawn_rewrite};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::any::Any;
    use std::cell::{Cell, RefCell};
    use opencode_feature_inbox::queue::rewrite_bridge::{self, LoadState, PendingAction};
    use opencode_feature_inbox::queue::{QueueReply, RestoreTask, RewriteTask, execute_restore, execute_rewrite};
    use opencode_kernel::Slot;
    use opencode_kit::servers::ServerKey;
    use rune::tracked::Paused;
    use rune::{Tracked, Tx, WakeKey, Waker};
    use super::super::{QUEUE_OPS, drafts, machine, split};
    use crate::App;
    use crate::send_failed::fallback::composer_fingerprint;
    use crate::send_failed::ledger::ServerOrigin;
    use crate::send_failed::split::with_server_or_active;
    use crate::servers::runtime::same_peer_key;
    use crate::surfaces::split::ActionOrigin;
    use crate::surfaces::split::hook_driver::{HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast};

    /// Unique even ASCII `WakeKey` (`b"inb_rwrt"`, LSB `0`, disjoint from all other split keys).
    const INBOX_REWRITE_WAKE_KEY: WakeKey = WakeKey::new(0x696e_625f_7277_7274);
    const SURFACE_NAME: &str = "queued prompt editing";
    const MAX_ORIGINS: usize = 40;

    pub(in super::super) type ApplyReplyFn = fn(&mut App, QueueReply, &mut Tx);
    #[derive(Clone, Copy)]
    struct ExecHooks {
        spawn_restore: fn(&App, ServerKey, RestoreTask, ApplyReplyFn),
        spawn_rewrite: fn(&App, ServerKey, RewriteTask, ApplyReplyFn),
    }
    enum CapturedOrigin {
        Foreground { origin: ActionOrigin, draft_fp: u64 },
        Server { origin: ServerOrigin, session_known: bool, session_dir: Option<String>, draft_fp: u64 },
    }

    static DRIVER: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static EXEC_HOOKS: Cell<Option<ExecHooks>> = const { Cell::new(None) };
        static NEXT_ORIGIN: Cell<u64> = const { Cell::new(0) };
        static ORIGINS: RefCell<Vec<(u64, CapturedOrigin)>> = const { RefCell::new(Vec::new()) };
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &DRIVER, local: &LOCAL, wake_key: INBOX_REWRITE_WAKE_KEY, load: load_boxed, poll_fn: drive_poll,
        register_host: || rewrite_bridge::register_host(|| SPEC.wake(), capture_origin, matches_origin_server, drop_origin),
        has_request: rewrite_bridge::has_request, take_requests: rewrite_bridge::take_requests,
        set_loading: || rewrite_bridge::set_state(LoadState::Loading),
        set_failed: |stale| rewrite_bridge::set_state(LoadState::Failed { stale }),
        on_close_discard: Some(|| { rewrite_bridge::reset_on_close(); clear_origins(); }),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME, stale_toast: StaleToast::Once, on_retry_pending: None,
            on_failed: Some(|s, tx, _| {
                rewrite_bridge::cancel_all_pending();
                clear_origins();
                let _reset = rewrite_bridge::take_driver_reset();
                reset_unsettled_driver(s);
                tx.cancel_wake(INBOX_REWRITE_WAKE_KEY);
            }),
        },
    };

    fn with_origin<R>(id: u64, f: impl FnOnce(&CapturedOrigin) -> R) -> Option<R> {
        ORIGINS.with(|c| c.borrow().iter().find(|(k, _)| *k == id).map(|(_, o)| f(o)))
    }
    fn take_origin(id: u64) -> Option<CapturedOrigin> {
        ORIGINS.with(|c| { let mut list = c.borrow_mut(); let pos = list.iter().position(|(k, _)| *k == id)?; Some(list.swap_remove(pos).1) })
    }
    fn drop_origin(id: u64) { let _removed = take_origin(id); }
    fn clear_origins() { ORIGINS.with(|c| c.borrow_mut().clear()); }

    fn capture_origin(any: &mut dyn Any, session: &str, foreground: bool) -> u64 {
        let Some(s) = any.downcast_mut::<App>() else { return 0 };
        let id = NEXT_ORIGIN.with(|c| { let next = c.get().wrapping_add(1).max(1); c.set(next); next });
        let entry = if foreground {
            let _paused = Paused::new();
            s.sync_history();
            CapturedOrigin::Foreground { origin: ActionOrigin::capture_for_session(s, Some(session)), draft_fp: composer_fingerprint(s) }
        } else {
            let (session_known, session_dir) = s.session_untracked(session)
                .map_or((false, None), |i| (true, (!i.directory.is_empty()).then(|| i.directory.as_str().to_owned())));
            CapturedOrigin::Server { origin: ServerOrigin::capture(s), session_known, session_dir, draft_fp: composer_fingerprint(s) }
        };
        ORIGINS.with(|c| { let mut list = c.borrow_mut(); if list.len() >= MAX_ORIGINS { list.remove(0); } list.push((id, entry)); });
        id
    }
    fn matches_origin_server(any: &mut dyn Any, id: u64) -> bool {
        any.downcast_ref::<App>().is_some_and(|s| with_origin(id, |o| match o {
            CapturedOrigin::Foreground { origin, .. } => origin.matches_server(s),
            CapturedOrigin::Server { origin, .. } => origin.matches_checkout(s),
        }).unwrap_or(false))
    }
    fn draft_allows_unwithdraw(s: &App, sid: &str, draft_fp: u64) -> bool {
        let _paused = Paused::new();
        s.busy(sid) || !drafts::composer_holds_session(s, sid) || composer_fingerprint(s) == draft_fp
    }
    fn foreground_action_valid(s: &App, a: &PendingAction, origin: &ActionOrigin, draft_fp: u64) -> bool {
        if !origin.matches_foreground(s) || !origin.matches_target_session(s, a.session()) { return false; }
        match a {
            PendingAction::Edit { session, id, .. } => composer_fingerprint(s) == draft_fp
                && Tracked::untracked(&s.inboxes).get(session.as_str()).is_some_and(|ib| ib.queued().any(|i| i.id == *id)),
            PendingAction::Reorder { session, revision, expected_order, .. } => {
                let busy = s.kernel.slots.try_untracked(&QUEUE_OPS)
                    .is_some_and(|ops| ops.for_server(s.checkout.active_untracked()).get(session.as_str()).is_some_and(machine::Queue::busy));
                !busy && Tracked::untracked(&s.inboxes).get(session.as_str()).is_some_and(|ib| ib.revision() == *revision && ib.queued().map(|i| i.id.as_str()).eq(expected_order.iter().map(String::as_str)))
            }
            PendingAction::Unwithdraw { .. } => false,
        }
    }
    fn keep_server_entry(s: &App, active: &ServerKey, id: u64, sid: &str, check_draft: bool) -> bool {
        with_origin(id, |o| match o {
            CapturedOrigin::Server { origin, session_known, session_dir, draft_fp } => origin.token_alive()
                && (!same_peer_key(&origin.server, active) || (origin.matches_checkout_session(s, sid, *session_known, session_dir.as_deref()) && (!check_draft || draft_allows_unwithdraw(s, sid, *draft_fp)))),
            CapturedOrigin::Foreground { .. } => false,
        }).unwrap_or(false)
    }
    fn prune_stale_pending(s: &App) {
        let active = s.checkout.active_untracked();
        let _changed = rewrite_bridge::retain_pending(
            |f| keep_server_entry(s, active, f.origin_id, &f.session, false),
            |a| match a {
                PendingAction::Unwithdraw { origin_id, session, .. } => keep_server_entry(s, active, *origin_id, session, true),
                other => with_origin(other.origin_id(), |o| match o {
                    CapturedOrigin::Foreground { origin, draft_fp } => foreground_action_valid(s, other, origin, *draft_fp),
                    CapturedOrigin::Server { .. } => false,
                }).unwrap_or(false),
            },
        );
    }

    fn reset_unsettled_driver(s: &mut App) {
        if matches!(rewrite_bridge::load_state(), LoadState::Ready | LoadState::Failed { stale: true }) { return; }
        if let Some(driver) = s.kernel.slots.try_get_mut_untracked(&DRIVER) { driver.disarm(); *driver = HookSplitDriver::default(); }
    }
    fn cancel_and_reset(s: &mut App, tx: Option<&mut Tx>) {
        rewrite_bridge::cancel_all_pending();
        clear_origins();
        if !rewrite_bridge::take_driver_reset() { return; }
        reset_unsettled_driver(s);
        if let Some(tx) = tx { tx.cancel_wake(INBOX_REWRITE_WAKE_KEY); return; }
        let _paused = Paused::new();
        s.later(Box::new(|_, tx| { if rewrite_bridge::load_state() != LoadState::Loading { tx.cancel_wake(INBOX_REWRITE_WAKE_KEY); } }));
    }
    fn sync_pending(s: &mut App, tx: &mut Tx) -> bool {
        if rewrite_bridge::take_driver_reset() { reset_unsettled_driver(s); tx.cancel_wake(INBOX_REWRITE_WAKE_KEY); }
        prune_stale_pending(s);
        if !rewrite_bridge::has_pending() { cancel_and_reset(s, Some(tx)); return false; }
        true
    }

    fn reply_job(key: ServerKey, reply: QueueReply, apply: ApplyReplyFn) -> crate::jobs::Apply {
        Box::new(move |app: &mut App, tx: &mut Tx| { let _done = crate::servers::runtime::with_server(app, &key, |app| apply(app, reply, tx)); })
    }
    fn spawn_restore_impl(s: &App, key: ServerKey, task: RestoreTask, apply: ApplyReplyFn) {
        s.job_async(move |srv| async move { reply_job(key, execute_restore(&srv, task).await, apply) });
    }
    fn spawn_rewrite_impl(s: &App, key: ServerKey, task: RewriteTask, apply: ApplyReplyFn) {
        let deliver = s.deliverer();
        s.job_async(move |srv| async move {
            let pk = key.clone();
            let reply = execute_rewrite(&srv, task, move |update| deliver(reply_job(pk.clone(), update, apply))).await;
            reply_job(key, reply, apply)
        });
    }

    fn run_on_server(s: &mut App, id: u64, sid: &str, f: impl FnOnce(&mut App, u64) -> bool) -> bool {
        let Some(CapturedOrigin::Server { origin, session_known, session_dir, draft_fp }) = take_origin(id) else { return false };
        if !origin.token_alive() { return false; }
        let mut ran = false;
        with_server_or_active(s, &origin.server, |s| {
            if origin.matches_checkout_session(s, sid, session_known, session_dir.as_deref()) { ran = f(s, draft_fp); }
        });
        ran
    }
    fn replay_action(s: &mut App, action: PendingAction) -> bool {
        if let PendingAction::Unwithdraw { origin_id, session, removed } = action {
            return run_on_server(s, origin_id, &session, |s, fp| {
                let ok = draft_allows_unwithdraw(s, &session, fp);
                if ok { split::unwithdraw(s, &session, removed); }
                ok
            });
        }
        let Some(CapturedOrigin::Foreground { origin, draft_fp }) = take_origin(action.origin_id()) else { return false };
        if !foreground_action_valid(s, &action, &origin, draft_fp) { return false; }
        match action {
            PendingAction::Edit { session, id, .. } => split::edit_queued(s, &session, &id),
            PendingAction::Reorder { session, ids, .. } => { split::reorder_queued(s, &session, ids); true }
            PendingAction::Unwithdraw { .. } => false,
        }
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        EXEC_HOOKS.set(Some(ExecHooks { spawn_restore: spawn_restore_impl, spawn_rewrite: spawn_rewrite_impl }));
        rewrite_bridge::install();
        let pending = rewrite_bridge::take_pending();
        let mut replayed = false;
        for f in pending.first {
            replayed |= run_on_server(s, f.origin_id, &f.session, |s, _| { split::first_queued(s, &f.session, &f.id, f.after, f.force); true });
        }
        if let Some(action) = pending.action { replayed |= replay_action(s, action); }
        clear_origins();
        if replayed { if s.kernel.slots.try_untracked(&QUEUE_OPS).is_some() { s.kernel.slots.touch(&QUEUE_OPS); } tx.instant(); }
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;
        #[rune::split("inbox_rewrite")]
        pub(super) async fn load_inbox_rewrite_module() -> HookModule { HookModule(install_hooks) }
    }

    fn cancel_matching(s: &mut App, server: &ServerKey, ids: Option<&[String]>) {
        if rewrite_bridge::is_ready() || !rewrite_bridge::has_pending() { return; }
        let active = same_peer_key(s.checkout.active_untracked(), server);
        let keep = |id: u64, sid: &str| ids.is_some_and(|l| !l.iter().any(|x| x.as_str() == sid)) || with_origin(id, |o| match o {
            CapturedOrigin::Foreground { origin, .. } => !(origin.belongs_to_server(server) || (active && origin.server.is_none())),
            CapturedOrigin::Server { origin, .. } => !origin.belongs_to_server(server),
        }).unwrap_or(false);
        let _changed = rewrite_bridge::retain_pending(|f| keep(f.origin_id, &f.session), |a| keep(a.origin_id(), a.session()));
        if !rewrite_bridge::has_pending() { cancel_and_reset(s, None); }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_inbox_rewrite_module()) }
    fn drive_poll(s: &mut App, tx: &mut Tx) -> bool { !rewrite_bridge::is_ready() && sync_pending(s, tx) && SPEC.poll(s, tx) }
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
    pub(in super::super) fn poll_if_pending(s: &mut App, tx: &mut Tx) -> bool {
        !rewrite_bridge::is_ready() && rewrite_bridge::needs_poll() && sync_pending(s, tx) && rewrite_bridge::has_request() && SPEC.poll(s, tx)
    }
    pub(in super::super) fn cancel_for_server(s: &mut App, server: &ServerKey) { cancel_matching(s, server, None); }
    pub(in super::super) fn cancel_for_sessions(s: &mut App, server: &ServerKey, ids: &[String]) { cancel_matching(s, server, Some(ids)); }
    pub(in super::super) fn on_close(s: &mut App) { SPEC.on_close(s); clear_origins(); if rewrite_bridge::take_driver_reset() { reset_unsettled_driver(s); } }
    pub(in super::super) fn spawn_restore(s: &App, key: ServerKey, task: RestoreTask, apply: ApplyReplyFn) { if let Some(e) = EXEC_HOOKS.get() { (e.spawn_restore)(s, key, task, apply); } }
    pub(in super::super) fn spawn_rewrite(s: &App, key: ServerKey, task: RewriteTask, apply: ApplyReplyFn) { if let Some(e) = EXEC_HOOKS.get() { (e.spawn_rewrite)(s, key, task, apply); } }
}
