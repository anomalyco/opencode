//! Safe `Copy` function-pointer table and single-source dispatch wrappers separating the lazy
//! `subagent_shells` WebAssembly chunk from `subagents`-owned `lib`, `cache`, `jobs`, `marks`,
//! `ownership`, and `<H as SubagentsHost>` vtable items.
//!
//! `opencode-feature-subagents` has no `build.rs` check-cfg for split web builds, so `wasm` and
//! [`wasm::CoreSubagentsOps`] are gated strictly on `#[cfg(target_arch = "wasm32")]`. Native
//! builds invoke each underlying single-source helper directly; `wasm32` builds dispatch through
//! `CORE_OPS` registered once by `subagents` (and eagerly before Frame 0 on unsplit web builds),
//! returning a safe no-op, `None`, `false`, or empty value without panicking if called before
//! registration.

#![forbid(unsafe_code)]

use rune::El;
use session_view::palette::Pal;
use session_view::tools::Call;

use super::capsule::Counts;
use super::{FollowStampVersions, Shell, StopTarget};
use crate::SubagentsHost;
use crate::activity::{Kind, Work};

#[cfg(target_arch = "wasm32")]
pub(super) use self::wasm::{apply_reply, as_host, as_host_mut, with_host_mut, with_host_mut_or};

fn has_owned_job_core(host: &dyn SubagentsHost, id: &str) -> bool {
    crate::jobs::owned_by(host, id).next().is_some()
}

fn shell_activity_live_core(
    host: &dyn SubagentsHost,
    session: &str,
    call: &Call<'_>,
    shell: &str,
    note: bool,
) -> bool {
    super::ownership::activity(host, session, call, shell, note).live()
}

fn mark_lead_core(p: &Pal, kind: Kind) -> El {
    crate::marks::lead(p, kind, None)
}

#[inline]
pub(super) fn work(host: &dyn SubagentsHost) -> Work {
    #[cfg(target_arch = "wasm32")]
    {
        wasm::get().map_or_else(Work::default, |core| (core.work)(host))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::work_core(host)
    }
}

#[inline]
pub(super) fn replace(host: &mut dyn SubagentsHost, scope: &str, directory: &str, list: Vec<Shell>) {
    #[cfg(target_arch = "wasm32")]
    if let Some(core) = wasm::get() {
        (core.replace)(host, scope, directory, list);
    }
    #[cfg(not(target_arch = "wasm32"))]
    super::replace(host, scope, directory, list);
}

#[inline]
pub(super) fn counts(host: &dyn SubagentsHost, id: &str) -> Counts {
    #[cfg(target_arch = "wasm32")]
    {
        wasm::get().map_or((0, 0, 0), |core| (core.counts)(host, id))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::counts(host, id)
    }
}

#[inline]
pub(super) fn live_counts(host: &dyn SubagentsHost, id: &str) -> Counts {
    #[cfg(target_arch = "wasm32")]
    {
        wasm::get().map_or((0, 0, 0), |core| (core.live_counts)(host, id))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::live_counts(host, id)
    }
}

#[inline]
pub(super) fn subtree_running(host: &dyn SubagentsHost, id: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        wasm::get().is_some_and(|core| (core.subtree_running)(host, id))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::subtree_running(host, id)
    }
}

#[inline]
pub(super) fn has_owned_job(host: &dyn SubagentsHost, id: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        wasm::get().is_some_and(|core| (core.has_owned_job)(host, id))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        has_owned_job_core(host, id)
    }
}

#[inline]
pub(super) fn follow_stamp_parts(host: &dyn SubagentsHost) -> Option<FollowStampVersions> {
    #[cfg(target_arch = "wasm32")]
    {
        wasm::get().and_then(|core| (core.follow_stamp_parts)(host))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::follow_stamp_parts(host)
    }
}

#[inline]
pub(super) fn shell_activity_live(
    host: &dyn SubagentsHost,
    session: &str,
    call: &Call<'_>,
    shell: &str,
    note: bool,
) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        wasm::get().is_some_and(|core| (core.shell_activity_live)(host, session, call, shell, note))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        shell_activity_live_core(host, session, call, shell, note)
    }
}

#[inline]
pub(super) fn subagent_stop_target(host: &dyn SubagentsHost, key: String) -> Option<StopTarget> {
    #[cfg(target_arch = "wasm32")]
    {
        wasm::get().map(|core| (core.subagent_stop_target)(host, key))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Some(super::subagent_stop_target(host, key))
    }
}

#[inline]
pub(super) fn script_code(host: &dyn SubagentsHost, session: &str, job_id: &str) -> Option<String> {
    #[cfg(target_arch = "wasm32")]
    {
        wasm::get().and_then(|core| (core.script_code)(host, session, job_id))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::jobs::script_code(host, session, job_id)
    }
}

#[inline]
pub(super) fn mark_lead(p: &Pal, kind: Kind) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        wasm::get().map_or_else(rune::el, |core| (core.mark_lead)(p, kind))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        mark_lead_core(p, kind)
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) mod wasm {
    use std::any::Any;
    use std::cell::Cell;

    use rune::El;
    use session_view::palette::Pal;
    use session_view::tools::Call;

    use super::super::capsule::Counts;
    use super::super::{FollowStampVersions, Shell, StopTarget, SubagentReply, split_bridge};
    use super::{has_owned_job_core, mark_lead_core, shell_activity_live_core};
    use crate::SubagentsHost;
    use crate::activity::{Kind, Work};

    type AsHostFn = fn(&dyn Any) -> Option<&dyn SubagentsHost>;
    type AsHostMutFn = fn(&mut dyn Any) -> Option<&mut dyn SubagentsHost>;
    type ApplyReplyFn = fn(&mut dyn Any, SubagentReply);
    type WorkFn = fn(&dyn SubagentsHost) -> Work;
    type ReplaceFn = fn(&mut dyn SubagentsHost, &str, &str, Vec<Shell>);
    type CountsFn = fn(&dyn SubagentsHost, &str) -> Counts;
    type HostStrBoolFn = fn(&dyn SubagentsHost, &str) -> bool;
    type FollowStampFn = fn(&dyn SubagentsHost) -> Option<FollowStampVersions>;
    type ShellActivityLiveFn = fn(&dyn SubagentsHost, &str, &Call<'_>, &str, bool) -> bool;
    type SubagentStopTargetFn = fn(&dyn SubagentsHost, String) -> StopTarget;
    type ScriptCodeFn = fn(&dyn SubagentsHost, &str, &str) -> Option<String>;
    type MarkLeadFn = fn(&Pal, Kind) -> El;

    /// `Copy` table of `subagents`-owned core helpers invoked indirectly by `subagent_shells`.
    #[derive(Clone, Copy)]
    pub struct CoreSubagentsOps {
        as_subagents_host: AsHostFn,
        as_subagents_host_mut: AsHostMutFn,
        apply_reply: ApplyReplyFn,
        pub(super) work: WorkFn,
        pub(super) replace: ReplaceFn,
        pub(super) counts: CountsFn,
        pub(super) live_counts: CountsFn,
        pub(super) subtree_running: HostStrBoolFn,
        pub(super) has_owned_job: HostStrBoolFn,
        pub(super) follow_stamp_parts: FollowStampFn,
        pub(super) shell_activity_live: ShellActivityLiveFn,
        pub(super) subagent_stop_target: SubagentStopTargetFn,
        pub(super) script_code: ScriptCodeFn,
        pub(super) mark_lead: MarkLeadFn,
    }

    thread_local! {
        static CORE_OPS: Cell<Option<CoreSubagentsOps>> = const { Cell::new(None) };
    }

    /// Registers the `subagents` core helper table (idempotent) for host `H`.
    ///
    /// Must run before Frame 0 and before [`split_bridge::install_for`] on unsplit `wasm32`
    /// builds, and synchronously inside `subagents`'s module loader on split `wasm32` builds.
    #[inline(never)]
    pub fn install_core_for<H: SubagentsHost + 'static>() {
        if CORE_OPS.get().is_none() {
            CORE_OPS.set(Some(build::<H>()));
        }
    }

    /// Whether [`install_core_for`] has registered the `subagents` core helper table.
    #[inline]
    pub fn is_core_installed() -> bool {
        CORE_OPS.get().is_some()
    }

    #[inline]
    pub(super) fn get() -> Option<CoreSubagentsOps> {
        CORE_OPS.get()
    }

    #[inline]
    pub(in super::super) fn as_host(host: &dyn Any) -> Option<&dyn SubagentsHost> {
        (CORE_OPS.get()?.as_subagents_host)(host)
    }

    #[inline]
    pub(in super::super) fn as_host_mut(host: &mut dyn Any) -> Option<&mut dyn SubagentsHost> {
        (CORE_OPS.get()?.as_subagents_host_mut)(host)
    }

    #[inline]
    pub(in super::super) fn apply_reply(host: &mut dyn Any, reply: SubagentReply) {
        if let Some(core) = CORE_OPS.get() {
            (core.apply_reply)(host, reply);
        }
    }

    #[inline]
    pub(in super::super) fn with_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn SubagentsHost)) {
        if let Some(h) = as_host_mut(host) {
            f(h);
        }
    }

    #[inline]
    pub(in super::super) fn with_host_mut_or<R>(
        host: &mut dyn Any,
        default: R,
        f: impl FnOnce(&mut dyn SubagentsHost) -> R,
    ) -> R {
        match as_host_mut(host) {
            Some(h) => f(h),
            None => default,
        }
    }

    fn build<H: SubagentsHost + 'static>() -> CoreSubagentsOps {
        CoreSubagentsOps {
            as_subagents_host: as_host_impl::<H>,
            as_subagents_host_mut: as_host_mut_impl::<H>,
            apply_reply: apply_reply_impl::<H>,
            work: super::super::work_core,
            replace: super::super::replace,
            counts: crate::counts,
            live_counts: crate::live_counts,
            subtree_running: crate::subtree_running,
            has_owned_job: has_owned_job_core,
            follow_stamp_parts: super::super::follow_stamp_parts,
            shell_activity_live: shell_activity_live_core,
            subagent_stop_target: super::super::subagent_stop_target,
            script_code: crate::jobs::script_code,
            mark_lead: mark_lead_core,
        }
    }

    fn as_host_impl<H: SubagentsHost + 'static>(host: &dyn Any) -> Option<&dyn SubagentsHost> {
        host.downcast_ref::<H>().map(|s| s as &dyn SubagentsHost)
    }

    fn as_host_mut_impl<H: SubagentsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn SubagentsHost> {
        host.downcast_mut::<H>().map(|s| s as &mut dyn SubagentsHost)
    }

    fn apply_reply_impl<H: SubagentsHost + 'static>(host: &mut dyn Any, reply: SubagentReply) {
        if let Some(s) = host.downcast_mut::<H>() {
            split_bridge::apply_shell_reply(s, reply);
        }
    }
}
