//! Lazy Wasm split loader (`#[rune::split("line_reveal")]`) for `session_view::line_reveal`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds run `watch`/`drip`/`snap`/`bytes` eagerly with zero hook indirection.
//! Reuses the shared [`HookSplitDriver`] (`HookMode::SilentSettle`, matching `table_split.rs`) so
//! `SplitSlot<HookModule>`, waker wiring, deadline gating, and default `SplitSlot` retries compile
//! once in `app_bg.wasm` with `0` new `App` fields, no per-frame poll system, and no `on_close`.
//! On failure the slot settles silently without toasts and streams keep rendering unpaced text.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::{any::Any, time::Duration};

use opencode_kernel::Slot;
use opencode_kit::model::{Message, NoticeKind};
use rune::{Tracked, Tx, WakeKey, Waker};
use session_view::TimelineHost;
use session_view::line_reveal::split_bridge;

use crate::surfaces::split::hook_driver::{
    HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec,
};
use crate::surfaces::split::wake_app;
use crate::{App, send_failed::State};

/// Unique even ASCII `WakeKey` (`b"ln_revl0"`, LSB `0`, disjoint from all other split wake keys).
const LINE_REVEAL_SPLIT_WAKE_KEY: WakeKey = WakeKey::new(0x6c6e_5f72_6576_6c30);
const UNSYNCED_TAIL_SCAN: usize = 32;

static LINE_REVEAL_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

static SPEC: HookSplitSpec = HookSplitSpec {
    slot: &LINE_REVEAL_SPLIT,
    local: &LOCAL,
    wake_key: LINE_REVEAL_SPLIT_WAKE_KEY,
    load: load_boxed,
    poll_fn: poll,
    register_host: || split_bridge::register_host(|| SPEC.wake(), host_is_live),
    has_request: split_bridge::has_request,
    take_requests: || (split_bridge::take_request(), false),
    set_loading: || {},
    set_failed: |_| split_bridge::mark_failed(),
    on_close_discard: None,
    mode: HookMode::SilentSettle,
};

/// Expected-`O(1)` untracked streaming-demand check (`stops`, `running`, `queue.starts`, plus a
/// bounded `<= 32` reverse tail scan while `active_sync` is unsynced).
///
/// Intentional narrow differences from `App::session_busy` / `timeline_live`:
/// - `stops.has(sid)` matches `watch.rs:667` (`!s.is_session_stopped(sid)`), since `StopMachine`
///   only stores `Asked` (`pending`) and `Confirmed` (`confirmed`).
/// - Omits `inbox_busy` (linear scan of `Inbox::items`), `prompt_in_flight` (unbounded reverse
///   scan of `Transcript::messages` for a `User` prompt), and pending-permission `root_of`
///   ancestry walks: none emit streaming assistant tokens until `session.execution.started` or
///   `session.step.started` inserts `sid` into `s.running`.
/// - Unifying this check directly onto `App` next to `session_busy` is deferred to a small
///   follow-up once open PRs `#74135` (`shell/view/session/host/state.rs`) and `#73236` (`app.rs`)
///   merge, avoiding conflicts with both files.
fn is_session_live_fast(s: &App, sid: &str) -> bool {
    let stops = Tracked::untracked(&s.stops);
    if !stops.is_empty() && stops.has(sid) {
        return false;
    }
    let (running, starts) = (Tracked::untracked(&s.running), Tracked::untracked(&s.queue.starts));
    if (!running.is_empty() && running.contains(sid)) || (!starts.is_empty() && starts.has(sid)) {
        return true;
    }
    if stops.active_sync.synced() {
        return false;
    }
    let transcripts = Tracked::untracked(&s.transcripts);
    let Some(t) = (!transcripts.is_empty()).then(|| transcripts.get(sid)).flatten() else {
        return false;
    };
    let unsent = Tracked::untracked(&s.unsent);
    for m in t.messages.iter().rev().take(UNSYNCED_TAIL_SCAN) {
        match m {
            Message::Notice(n) if !matches!(n.kind, NoticeKind::Idle(_)) => continue,
            Message::User { id, .. }
                if matches!(unsent.state(id), Some(State::Waiting | State::Unconfirmed | State::Failed)) =>
            {
                continue;
            }
            Message::Assistant(a) => return a.completed.is_none() && !a.has_error(),
            _ => return false,
        }
    }
    false
}

fn host_is_live(h: &dyn Any, sid: &str) -> bool {
    h.downcast_ref::<App>().is_some_and(|s| is_session_live_fast(s, sid))
}

fn has_live_active(s: &App) -> bool {
    TimelineHost::is_timeline_visible(s)
        && TimelineHost::active_session_id(s)
            .is_some_and(|sid| !TimelineHost::ends(s).is_far_untracked(sid) && is_session_live_fast(s, sid))
}

fn has_live_watched(s: &App, tx: &Tx) -> bool {
    tx.window_visible() && has_live_active(s)
}

/// Installs the split hook table and delegates polling, tail motion, and stamping to `kernel.rs`'s
/// scheduled `line_reveal.poll` system. Touching `s.timeline_fx.line_hold` bumps `line_hold_ver`
/// in `LineRevealStamp` and `TimelineQuietInput` without clearing unrelated app-wide memos (row
/// and session stamps already key directly on `Hold`'s `paced`/`reveal`/`session_stamp`).
fn install_hooks(s: &mut App, tx: &mut Tx) {
    split_bridge::install_hooks::<App>();
    if has_live_watched(s, tx) {
        Tracked::touch(&s.timeline_fx.line_hold);
        tx.wake_after(Duration::ZERO);
        wake_app(s);
    }
}

mod loader {
    use super::install_hooks;
    use crate::surfaces::split::hook_driver::HookModule;

    #[rune::split("line_reveal")]
    pub(super) async fn load_line_reveal_module() -> HookModule {
        HookModule(install_hooks)
    }
}

fn load_boxed() -> HookFuture {
    Box::pin(loader::load_line_reveal_module())
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if split_bridge::has_request()
        && s.kernel.slots.try_untracked(&LINE_REVEAL_SPLIT).is_none()
        && !has_live_watched(s, tx)
    {
        if split_bridge::take_request() {
            split_bridge::release_request();
        }
        return false;
    }
    SPEC.poll(s, tx)
}

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
pub(super) fn setup_waker(s: &mut App, waker: Waker) {
    SPEC.setup_waker(s, waker);
    if !split_bridge::is_settled()
        && !split_bridge::has_request()
        && s.kernel.slots.try_untracked(&LINE_REVEAL_SPLIT).is_none()
        && has_live_active(s)
    {
        split_bridge::request_load();
    }
}
