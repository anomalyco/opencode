//! Safe `Copy` function-pointer table and single-source-of-truth dispatch wrappers separating the
//! lazy `inbox_rewrite` WebAssembly chunk from `inbox`-owned core queue and `send_failed` helpers.
//!
//! `opencode-feature-inbox` has no `build.rs` check-cfg for split web builds, so `CoreQueueHooks`
//! is gated strictly on `#[cfg(target_arch = "wasm32")]`. Native builds call each underlying
//! `inbox` helper directly; `wasm32` builds dispatch through `CORE_HOOKS` registered once by
//! `inbox` (and eagerly before Frame 0 on unsplit web builds), returning a safe no-op, `None`, or
//! empty value without panicking if ever invoked before registration.

#![forbid(unsafe_code)]

use opencode_kit::model::{Delivery, InboxItem, InboxRead};
use rune::machine::Attempt;

use super::QueueHost;
use super::edit::Draft;
use super::machine::{AdmittedPose, Effect, Event, Operation, Row};
use super::run::Listing;
use crate::send_failed::SendFailedHost;

fn activate_operation_impl(host: &dyn QueueHost, session: &str, operation: Operation) -> Operation {
    super::machine::activate(operation, &super::edit::base_rows(host, session))
}

fn is_acting_impl(host: &dyn QueueHost, session: &str, id: &str) -> bool {
    host.queue_ops().get(session).is_some_and(|q| q.acting(id))
}

fn bump_edit_gen_impl(host: &mut dyn QueueHost, session: String, id: &str) {
    host.queue_ops_mut().entry(session).or_default().bump_edit_gen(id);
}

fn note_admitted_pose_impl(host: &mut dyn QueueHost, session: &str, attempt: Attempt, pose: AdmittedPose) {
    if let Some(q) = host.queue_ops_mut().get_mut(session) {
        q.note_admitted_pose(attempt, pose);
    }
}

fn running_steered_edit_id_impl(host: &dyn QueueHost, session: &str, attempt: Attempt) -> Option<String> {
    host.queue_ops()
        .get(session)
        .and_then(|q| q.running())
        .and_then(|(a, o)| match o {
            Operation::Edit(e) if a == attempt && e.delivery == Delivery::Steer => Some(e.moved_id.clone()),
            _ => None,
        })
}

fn begin_background_read_impl(host: &mut dyn QueueHost, session: &str) -> Option<InboxRead> {
    Some(host.inboxes_mut().entry(session.to_owned()).or_default().begin_background_read())
}

#[inline]
pub(super) fn step_queue(host: &mut dyn QueueHost, session: &str, event: Event) {
    #[cfg(target_arch = "wasm32")]
    if let Some(core) = wasm::get() {
        (core.step_queue)(host, session, event);
    }
    #[cfg(not(target_arch = "wasm32"))]
    super::step_queue(host, session, event);
}

#[inline]
pub(super) fn apply_draft_effect(host: &mut dyn QueueHost, session: &str, effect: Effect) -> Option<Effect> {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.apply_draft_effect)(host, session, effect),
            None => Some(effect),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::edit::apply_draft_effect(host, session, effect)
    }
}

#[inline]
pub(super) fn sync_queue(host: &mut dyn QueueHost, session: &str, show: Option<String>) {
    #[cfg(target_arch = "wasm32")]
    if let Some(core) = wasm::get() {
        (core.sync_queue)(host, session, show);
    }
    #[cfg(not(target_arch = "wasm32"))]
    super::sync_queue(host, session, show);
}

#[inline]
pub(super) fn reconcile(host: &mut dyn QueueHost, session: &str) {
    #[cfg(target_arch = "wasm32")]
    if let Some(core) = wasm::get() {
        (core.reconcile)(host, session);
    }
    #[cfg(not(target_arch = "wasm32"))]
    super::transfer::reconcile(host, session);
}

#[inline]
pub(super) fn rows(host: &dyn QueueHost, session: &str) -> Vec<Row> {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.rows)(host, session),
            None => Vec::new(),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::edit::rows(host, session)
    }
}

#[inline]
pub(super) fn activate_operation(host: &dyn QueueHost, session: &str, operation: Operation) -> Operation {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.activate_operation)(host, session, operation),
            None => operation,
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        activate_operation_impl(host, session, operation)
    }
}

#[inline]
pub(super) fn composer_draft(host: &dyn QueueHost) -> Draft {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.composer_draft)(host),
            None => Draft::default(),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::edit::composer_draft(host)
    }
}

#[inline]
pub(super) fn is_acting(host: &dyn QueueHost, session: &str, id: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.is_acting)(host, session, id),
            None => false,
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        is_acting_impl(host, session, id)
    }
}

#[inline]
pub(super) fn bump_edit_gen(host: &mut dyn QueueHost, session: String, id: &str) {
    #[cfg(target_arch = "wasm32")]
    if let Some(core) = wasm::get() {
        (core.bump_edit_gen)(host, session, id);
    }
    #[cfg(not(target_arch = "wasm32"))]
    bump_edit_gen_impl(host, session, id);
}

#[inline]
pub(super) fn note_admitted_pose(host: &mut dyn QueueHost, session: &str, attempt: Attempt, pose: AdmittedPose) {
    #[cfg(target_arch = "wasm32")]
    if let Some(core) = wasm::get() {
        (core.note_admitted_pose)(host, session, attempt, pose);
    }
    #[cfg(not(target_arch = "wasm32"))]
    note_admitted_pose_impl(host, session, attempt, pose);
}

#[inline]
pub(super) fn running_steered_edit_id(host: &dyn QueueHost, session: &str, attempt: Attempt) -> Option<String> {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.running_steered_edit_id)(host, session, attempt),
            None => None,
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        running_steered_edit_id_impl(host, session, attempt)
    }
}

#[inline]
pub(super) fn item_role(host: &dyn QueueHost, session: &str, id: &str) -> Option<Delivery> {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.item_role)(host, session, id),
            None => None,
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::run::item_role(host, session, id)
    }
}

#[inline]
pub(super) fn retire_cancelled(host: &mut dyn QueueHost, session: &str, hidden: &[String]) {
    #[cfg(target_arch = "wasm32")]
    if let Some(core) = wasm::get() {
        (core.retire_cancelled)(host, session, hidden);
    }
    #[cfg(not(target_arch = "wasm32"))]
    super::run::retire_cancelled(host, session, hidden);
}

#[inline]
pub(super) fn apply_listing(listed: Listing, host: &mut dyn QueueHost, session: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.apply_listing)(listed, host, session),
            None => false,
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        listed.apply(host, session)
    }
}

#[inline]
pub(super) fn begin_background_read(host: &mut dyn QueueHost, session: &str) -> Option<InboxRead> {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.begin_background_read)(host, session),
            None => None,
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        begin_background_read_impl(host, session)
    }
}

#[inline]
pub(super) fn put_back(host: &mut dyn QueueHost, session: &str, item: InboxItem, at: usize) {
    #[cfg(target_arch = "wasm32")]
    if let Some(core) = wasm::get() {
        (core.put_back)(host, session, item, at);
    }
    #[cfg(not(target_arch = "wasm32"))]
    super::restore::put_back(host, session, item, at);
}

#[inline]
pub(super) fn retire_restores(host: &mut dyn SendFailedHost) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.retire_restores)(host),
            None => false,
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::restore::retire_restores(host)
    }
}

#[inline]
pub(super) fn pump_outbox(host: &mut dyn SendFailedHost) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        match wasm::get() {
            Some(core) => (core.pump_outbox)(host),
            None => false,
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::send_failed::pump_outbox(host)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) mod wasm {
    use std::any::Any;
    use std::cell::Cell;

    use opencode_kit::model::{Delivery, InboxItem, InboxRead};
    use rune::machine::Attempt;

    use super::{
        activate_operation_impl, begin_background_read_impl, bump_edit_gen_impl, is_acting_impl,
        note_admitted_pose_impl, running_steered_edit_id_impl,
    };
    use crate::queue::QueueHost;
    use crate::queue::edit::Draft;
    use crate::queue::machine::{AdmittedPose, Effect, Event, Operation, Row};
    use crate::queue::run::Listing;
    use crate::send_failed::SendFailedHost;

    type AsHostMutFn = fn(&mut dyn Any) -> Option<&mut dyn QueueHost>;
    type StepQueueFn = fn(&mut dyn QueueHost, &str, Event);
    type ApplyDraftEffectFn = fn(&mut dyn QueueHost, &str, Effect) -> Option<Effect>;
    type SyncQueueFn = fn(&mut dyn QueueHost, &str, Option<String>);
    type ReconcileFn = fn(&mut dyn QueueHost, &str);
    type RowsFn = fn(&dyn QueueHost, &str) -> Vec<Row>;
    type ActivateOperationFn = fn(&dyn QueueHost, &str, Operation) -> Operation;
    type ComposerDraftFn = fn(&dyn QueueHost) -> Draft;
    type IsActingFn = fn(&dyn QueueHost, &str, &str) -> bool;
    type BumpEditGenFn = fn(&mut dyn QueueHost, String, &str);
    type NoteAdmittedPoseFn = fn(&mut dyn QueueHost, &str, Attempt, AdmittedPose);
    type RunningSteeredEditIdFn = fn(&dyn QueueHost, &str, Attempt) -> Option<String>;
    type ItemRoleFn = fn(&dyn QueueHost, &str, &str) -> Option<Delivery>;
    type RetireCancelledFn = fn(&mut dyn QueueHost, &str, &[String]);
    type ApplyListingFn = fn(Listing, &mut dyn QueueHost, &str) -> bool;
    type BeginBackgroundReadFn = fn(&mut dyn QueueHost, &str) -> Option<InboxRead>;
    type PutBackFn = fn(&mut dyn QueueHost, &str, InboxItem, usize);
    type SendFailedBoolFn = fn(&mut dyn SendFailedHost) -> bool;

    /// `Copy` table of `inbox`-owned core helpers invoked indirectly by `inbox_rewrite`.
    #[derive(Clone, Copy)]
    pub struct CoreQueueHooks {
        as_host_mut: AsHostMutFn,
        pub(super) step_queue: StepQueueFn,
        pub(super) apply_draft_effect: ApplyDraftEffectFn,
        pub(super) sync_queue: SyncQueueFn,
        pub(super) reconcile: ReconcileFn,
        pub(super) rows: RowsFn,
        pub(super) activate_operation: ActivateOperationFn,
        pub(super) composer_draft: ComposerDraftFn,
        pub(super) is_acting: IsActingFn,
        pub(super) bump_edit_gen: BumpEditGenFn,
        pub(super) note_admitted_pose: NoteAdmittedPoseFn,
        pub(super) running_steered_edit_id: RunningSteeredEditIdFn,
        pub(super) item_role: ItemRoleFn,
        pub(super) retire_cancelled: RetireCancelledFn,
        pub(super) apply_listing: ApplyListingFn,
        pub(super) begin_background_read: BeginBackgroundReadFn,
        pub(super) put_back: PutBackFn,
        pub(super) retire_restores: SendFailedBoolFn,
        pub(super) pump_outbox: SendFailedBoolFn,
    }

    thread_local! {
        static CORE_HOOKS: Cell<Option<CoreQueueHooks>> = const { Cell::new(None) };
    }

    /// Registers the `inbox` core helper table (idempotent) for host `H`.
    ///
    /// Must run before Frame 0 and before [`crate::queue::rewrite_bridge::install`] on unsplit
    /// `wasm32` builds, and synchronously inside `inbox`'s `build_module` on split `wasm32` builds.
    #[inline(never)]
    pub fn install_core_hooks<H: QueueHost + 'static>() {
        if CORE_HOOKS.get().is_none() {
            CORE_HOOKS.set(Some(build::<H>()));
        }
    }

    #[inline]
    pub(super) fn get() -> Option<CoreQueueHooks> {
        CORE_HOOKS.get()
    }

    #[inline]
    pub(crate) fn as_host_mut(host: &mut dyn Any) -> Option<&mut dyn QueueHost> {
        let core = CORE_HOOKS.get()?;
        (core.as_host_mut)(host)
    }

    fn build<H: QueueHost + 'static>() -> CoreQueueHooks {
        CoreQueueHooks {
            as_host_mut: as_host_mut_impl::<H>,
            step_queue: crate::queue::step_queue,
            apply_draft_effect: crate::queue::edit::apply_draft_effect,
            sync_queue: crate::queue::sync_queue,
            reconcile: crate::queue::transfer::reconcile,
            rows: crate::queue::edit::rows,
            activate_operation: activate_operation_impl,
            composer_draft: crate::queue::edit::composer_draft,
            is_acting: is_acting_impl,
            bump_edit_gen: bump_edit_gen_impl,
            note_admitted_pose: note_admitted_pose_impl,
            running_steered_edit_id: running_steered_edit_id_impl,
            item_role: crate::queue::run::item_role,
            retire_cancelled: crate::queue::run::retire_cancelled,
            apply_listing: Listing::apply,
            begin_background_read: begin_background_read_impl,
            put_back: crate::queue::restore::put_back,
            retire_restores: crate::queue::restore::retire_restores,
            pump_outbox: crate::send_failed::split_bridge::pump_outbox,
        }
    }

    fn as_host_mut_impl<H: QueueHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn QueueHost> {
        host.downcast_mut::<H>().map(|s| s as &mut dyn QueueHost)
    }
}
