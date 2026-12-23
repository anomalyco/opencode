//! Safe function-pointer hook table, `annotations`-owned [`SavedCoreOps`] vtable, and load-state
//! tracking for the lazy `annotations_saved` WebAssembly chunk (persisted line-comment JSON
//! decoding, legacy unscoped key migration, tombstone reconciliation, and writeback).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-annotations` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely and
//! call `saved::poll_with(host, ())` directly. Unsplit web builds install both [`SavedCoreOps`] and the live
//! hooks synchronously before Frame 0; split web builds install [`SavedCoreOps`] strictly inside
//! `annotations` (via the parent `#[rune::split("annotations")]` loader calling `install_core_for::<App>`) and call [`install`]
//! exclusively from `annotations_saved` so `<App as LineCommentsHost>` and shared map helpers stay
//! out of `shared.wasm`.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;

use opencode_kit::servers::ServerKey;

use super::saved::Saved;
use super::{EnsureSessionFn, LineComment, LineComments, LineCommentsHost};

/// Load lifecycle mirrored from `opencode-desktop`'s `annotations_saved` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type AsHostMutFn = fn(&mut dyn Any) -> Option<&mut dyn LineCommentsHost>;
type SessionListFn =
    for<'a> fn(&'a LineComments, &dyn LineCommentsHost, &ServerKey, &str) -> Option<&'a [LineComment]>;

/// `Copy` vtable of `annotations`-owned helpers and host-trait coercion invoked indirectly by
/// `annotations_saved` so `<App as LineCommentsHost>` and shared `HashMap`/`HashSet` entry
/// monomorphizations stay inside `annotations.wasm` rather than hoisting into `shared.wasm`.
#[derive(Clone, Copy)]
pub struct SavedCoreOps {
    as_host_mut: AsHostMutFn,
    pub(super) ensure_session: EnsureSessionFn,
    pub(super) resolve_bucket: fn(&dyn LineCommentsHost, &ServerKey) -> ServerKey,
    pub(super) session_has_comments: fn(&LineComments, &ServerKey, &str) -> bool,
    pub(super) session_list: SessionListFn,
    pub(super) touch_saved: fn(&mut Saved, &ServerKey, &str),
}

#[derive(Clone, Copy)]
struct SavedHooks {
    poll: fn(&mut dyn LineCommentsHost, SavedCoreOps) -> bool,
}

thread_local! {
    static CORE_OPS: Cell<Option<SavedCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<SavedHooks>> = const { Cell::new(None) };
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
}

/// Whether `annotations`-owned [`SavedCoreOps`] have been registered.
#[inline]
pub fn has_core_ops() -> bool {
    CORE_OPS.get().is_some()
}

/// Whether both `annotations_saved` hooks and `annotations`-owned core ops are installed.
#[inline]
pub fn is_ready() -> bool {
    HOOKS.get().is_some() && CORE_OPS.get().is_some()
}

/// Whether a prior `annotations_saved` load failed with a stale-build error on this thread.
#[inline]
pub fn is_stale() -> bool {
    matches!(LOAD_STATE.get(), LoadState::Failed { stale: true })
}

/// Updates the mirrored loader phase, preserving terminal `Ready` and stale-build states.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next
        || is_ready()
        || (is_stale() && next != LoadState::Ready)
        || (next == LoadState::Ready && !is_ready())
    {
        return;
    }
    LOAD_STATE.set(next);
}

/// Builds the `annotations`-owned [`SavedCoreOps`] table for host `H`.
///
/// Call only from the `annotations` chunk (or unsplit web startup before Frame 0).
#[inline(never)]
pub fn build_core_ops<H: LineCommentsHost + 'static>() -> SavedCoreOps {
    core_cold::build::<H>()
}

/// Registers the `annotations`-owned [`SavedCoreOps`] table (idempotent; first install wins).
///
/// If `annotations_saved` hooks already arrived first, promotes [`LoadState`] to `Ready`.
#[inline]
pub fn install_core_ops(ops: SavedCoreOps) {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(ops));
    }
    if HOOKS.get().is_some() {
        LOAD_STATE.set(LoadState::Ready);
    }
}

/// Builds and registers [`SavedCoreOps`] for host `H` (idempotent; first install wins).
#[inline(never)]
pub fn install_core_for<H: LineCommentsHost + 'static>() {
    install_core_ops(build_core_ops::<H>());
}

/// Installs the live `SavedHooks` table (idempotent).
///
/// Checks `CORE_OPS` before marking `Ready` and never invokes persistence polling until both
/// `annotations` and `annotations_saved` are present.
#[inline(never)]
pub fn install() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build()));
    }
    if has_core_ops() {
        LOAD_STATE.set(LoadState::Ready);
    }
}

/// Dispatches `saved::poll` once both `annotations_saved` hooks and `CORE_OPS` are installed.
#[inline]
pub(super) fn poll(host: &mut dyn LineCommentsHost) -> bool {
    if let Some(hooks) = HOOKS.get()
        && let Some(core) = CORE_OPS.get()
    {
        return (hooks.poll)(host, core);
    }
    false
}

/// Type-erased variant of `poll` using `annotations`-owned host coercion without introducing a
/// `<H as LineCommentsHost>` vtable into the caller's chunk.
pub fn poll_any(host: &mut dyn Any) -> bool {
    if let Some(hooks) = HOOKS.get()
        && let Some(core) = CORE_OPS.get()
        && let Some(typed) = (core.as_host_mut)(host)
    {
        return (hooks.poll)(typed, core);
    }
    false
}

/// Resets non-terminal loader state when the host window closes before settlement.
///
/// Preserves installed hooks, core ops, `Ready`, and terminal stale-build failure state.
pub fn reset_on_close() {
    if is_ready() || is_stale() {
        return;
    }
    LOAD_STATE.set(LoadState::Idle);
}

mod core_cold {
    use std::any::Any;

    use opencode_kit::servers::ServerKey;

    use super::SavedCoreOps;
    use crate::line_comments::saved::Saved;
    use crate::line_comments::{
        LineComment, LineComments, LineCommentsHost, SessionComments, cards, resolve_bucket,
    };

    fn as_host_mut<H: LineCommentsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn LineCommentsHost> {
        host.downcast_mut::<H>().map(|h| h as &mut dyn LineCommentsHost)
    }

    fn session_has_comments(lc: &LineComments, bucket: &ServerKey, sid: &str) -> bool {
        lc.by_server.get(bucket).and_then(|m| m.get(sid)).is_some_and(|s| !s.list().is_empty())
    }

    fn session_list<'a>(
        lc: &'a LineComments,
        host: &dyn LineCommentsHost,
        srv: &ServerKey,
        sid: &str,
    ) -> Option<&'a [LineComment]> {
        lc.session_matching(srv, sid, |a, b| host.same_peer_key(a, b))
            .map(SessionComments::list)
            .filter(|l| !l.is_empty())
    }

    fn touch_saved(saved: &mut Saved, bucket: &ServerKey, sid: &str) {
        saved.touch(bucket, sid);
    }

    pub(super) fn build<H: LineCommentsHost + 'static>() -> SavedCoreOps {
        SavedCoreOps {
            as_host_mut: as_host_mut::<H>,
            ensure_session: cards::ensure_session,
            resolve_bucket,
            session_has_comments,
            session_list,
            touch_saved,
        }
    }
}

mod cold {
    use super::SavedHooks;
    use crate::line_comments::saved;

    pub(super) fn build() -> SavedHooks {
        SavedHooks { poll: saved::poll_impl }
    }
}
