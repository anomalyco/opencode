//! Dedicated lazy WebAssembly code-splitting boundary (`#[rune::split("annotations_saved")]`) for
//! persisted line-comment JSON decoding, legacy unscoped key migration, tombstone reconciliation,
//! and dirty storage writeback.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop calls
//! `saved::poll_with(host, ())` directly, and unsplit `-Dev` web builds install `SavedCoreOps` and
//! `SavedHooks` eagerly before Frame 0 alongside `CardsHooks`. Per-window state lives inside
//! [`ANNOTATIONS_SPLIT`] and shares its `App::deliverer()`-backed poll waker (`0` new `App`
//! fields, `0` extra `StateSlots`, `0` explicitly declared `WakeKey`s — `slot(...)` mints its wake
//! key internally).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::sync::Arc;

use opencode_feature_annotations::line_comments::saved_bridge::{self, LoadState};
use opencode_feature_annotations::line_comments::{LineComments, saved};
use opencode_kit::async_task::try_block_on_ready;
use rune::Tx;
use rune::split::{SplitSlot, is_chunk_loaded, slot};

use super::lazy::{
    SURFACE_NAME, ensure_waker, is_slot_stale, poll_both, schedule_poll_now, touch_annotations,
};
use super::{ANNOTATIONS_SPLIT, AnnotationsSplit, LINE_COMMENTS};
use crate::App;
use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, slot_failed_stale, toast_load_failure, wake_app,
};

#[derive(Clone, Copy)]
pub(super) struct SavedModule(fn());

fn install_hooks() {
    saved_bridge::install();
}

// `#[rune::split]` splices the body block into `async move { $block }` for both the native wrapper
// and the generated `const _: ()` wasm32 export (without forwarding outer `fn` attributes there).
#[allow(unused_braces)]
mod core_loader {
    use opencode_feature_annotations::line_comments::saved_bridge::{self, SavedCoreOps};

    use crate::App;

    #[rune::split("annotations", symbol = "annotations_saved_core_ops")]
    pub(super) async fn load_annotations_saved_core_ops() -> SavedCoreOps {
        saved_bridge::build_core_ops::<App>()
    }
}

#[allow(unused_braces)]
mod loader {
    use super::{SavedModule, install_hooks};

    #[rune::split("annotations_saved")]
    pub(super) async fn load_annotations_saved_module() -> SavedModule { SavedModule(install_hooks) }
}

/// Per-window loader slot and lazy state for `annotations_saved` stored inside
/// [`ANNOTATIONS_SPLIT`].
pub(super) struct SavedSplit {
    pub(super) slot: SplitSlot<SavedModule>,
    phase: LoadPhase,
    wake_gate: Arc<WakeGate>,
    last_attempted_seq: u64,
    attempted_for_rows: bool,
}

impl Default for SavedSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_annotations_saved_module),
            phase: LoadPhase::Idle,
            wake_gate: Arc::default(),
            last_attempted_seq: 0,
            attempted_for_rows: false,
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; disarm deadline timers, detach the slot waker,
// and reset non-terminal bridge state without constructing a `Tx`.
impl Drop for SavedSplit {
    fn drop(&mut self) {
        self.wake_gate.disarm();
        self.slot.clear_waker();
        saved_bridge::reset_on_close();
    }
}

#[inline]
pub(super) fn is_ready() -> bool {
    saved_bridge::is_ready()
}

fn install_core_when_loaded() {
    if !saved_bridge::has_core_ops()
        && is_chunk_loaded("annotations")
        && let Some(Ok(ops)) = try_block_on_ready(core_loader::load_annotations_saved_core_ops())
    {
        saved_bridge::install_core_ops(ops);
    }
}

fn storage_has_comment_rows() -> bool {
    crate::storage::keys(saved::NAMESPACE)
        .is_none_or(|keys| keys.iter().any(|k| k.starts_with(saved::KEY_PREFIX)))
}

fn sync_wake_timer(s: &App, now: f64) {
    let Some(st) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT) else { return };
    let Some(due) = st.saved.slot.next_wake_at().filter(|d| d.is_finite()) else {
        st.saved.wake_gate.disarm();
        return;
    };
    if let Some(schedule) = st.lazy.schedule_poll.as_ref() {
        arm_deadline(&st.saved.wake_gate, schedule, Some(due), now);
    }
}

/// Requests `annotations_saved` strictly when persisted `comments:` rows (scoped or legacy) exist
/// or `LineComments.saved` holds dirty edits, an in-flight read, or pre-read tombstones.
///
/// Transient load failures stay idle until a fresh persistence mutation bumps `saved_mutation_seq`
/// or previously unchecked storage reports persisted rows.
pub(super) fn sync_demand(s: &mut App, tx: Option<&mut Tx>) {
    if !s.persists() { return; }
    install_core_when_loaded();
    if saved_bridge::is_ready() { return; }
    let bridge_stale = saved_bridge::is_stale();
    let (checked, mut checked_empty, ann_stale, slot_stale, phase, last_seq, attempted_rows) = s
        .kernel
        .slots
        .try_untracked(&ANNOTATIONS_SPLIT)
        .map_or((false, false, false, false, LoadPhase::Idle, 0, false), |st| {
            (
                st.lazy.saved_checked,
                st.lazy.saved_checked_empty,
                is_slot_stale(st),
                slot_failed_stale(&st.saved.slot) == Some(true),
                st.saved.phase,
                st.saved.last_attempted_seq,
                st.saved.attempted_for_rows,
            )
        });
    if phase == LoadPhase::Initialized {
        return;
    }
    let saved_stale = bridge_stale || slot_stale || matches!(phase, LoadPhase::Failed { stale: true });
    if ann_stale || saved_stale {
        handle_stale_demand(s, bridge_stale, saved_stale, phase);
        return;
    }
    let storage_ready = crate::storage::is_ready();
    if !checked && storage_ready {
        let has_rows = storage_has_comment_rows();
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        st.lazy.saved_checked = true;
        st.lazy.saved_checked_empty = !has_rows;
        checked_empty = !has_rows;
    }
    let checked_now = checked || storage_ready;
    let has_rows = checked_now && !checked_empty;
    let (has_dirty, is_reading, has_tombstones, seq) = s
        .kernel
        .slots
        .try_untracked(&LINE_COMMENTS)
        .map_or((false, false, false, 0), |lc| {
            (lc.saved_has_dirty(), lc.saved_is_reading(), lc.saved_has_tombstones(), lc.saved_mutation_seq())
        });
    let tombstones_active = has_tombstones && checked_now && !checked_empty;
    if !(has_rows || has_dirty || is_reading || tombstones_active) {
        return;
    }
    let allow_retry = (seq != last_seq && (has_dirty || tombstones_active)) || (has_rows && !attempted_rows);
    let can_drive = phase == LoadPhase::Idle || (matches!(phase, LoadPhase::Failed { stale: false }) && allow_retry);
    if !can_drive {
        return;
    }
    {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        st.saved.last_attempted_seq = seq;
        st.saved.attempted_for_rows |= has_rows;
    }
    request_load(s, allow_retry, tx);
}

fn handle_stale_demand(s: &mut App, bridge_stale: bool, saved_stale: bool, phase: LoadPhase) {
    let mut synced = false;
    if saved_stale {
        if !bridge_stale {
            saved_bridge::set_state(LoadState::Failed { stale: true });
        }
        if !matches!(phase, LoadPhase::Failed { stale: true }) {
            let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
            st.saved.phase = LoadPhase::Failed { stale: true };
            st.saved.wake_gate.disarm();
            synced = true;
        }
    }
    let has_dirty = s
        .kernel
        .slots
        .try_untracked(&LINE_COMMENTS)
        .is_some_and(LineComments::saved_has_dirty);
    let show_toast = has_dirty && {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        !std::mem::replace(&mut st.lazy.stale_toast_shown, true)
    };
    if synced {
        s.kernel.slots.touch(&ANNOTATIONS_SPLIT);
    }
    if show_toast {
        toast_load_failure(s, SURFACE_NAME, true);
    }
}

fn request_load(s: &mut App, allow_retry: bool, mut tx: Option<&mut Tx>) {
    if is_ready() { return; }
    ensure_waker(s);
    let (changed, settled, need_later) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
        let slot_stale = slot_failed_stale(&st.saved.slot) == Some(true);
        let mut changed = false;
        match st.saved.phase {
            LoadPhase::Idle => {
                st.saved.phase = LoadPhase::Requested { retry: false };
                changed = true;
            }
            LoadPhase::Failed { stale: false } if allow_retry && !slot_stale => {
                st.saved.wake_gate.disarm();
                st.saved.phase = LoadPhase::Requested { retry: true };
                changed = true;
            }
            LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { .. } => {}
        }
        let mut need_later = false;
        if let LoadPhase::Requested { retry } = st.saved.phase && !st.saved.slot.is_waiting_retry() {
            match tx.as_deref_mut() {
                Some(tx) if st.saved.slot.is_idle() => {
                    st.saved.phase = LoadPhase::Requested { retry: false };
                    changed |= st.saved.slot.load(tx);
                }
                Some(tx) if retry && slot_failed_stale(&st.saved.slot) == Some(false) => {
                    st.saved.phase = LoadPhase::Requested { retry: false };
                    changed |= st.saved.slot.retry(tx);
                }
                Some(_) => {}
                None => need_later = true,
            }
        }
        if st.saved.slot.is_loading() || st.saved.slot.is_waiting_retry() {
            saved_bridge::set_state(LoadState::Loading);
        }
        (changed, st.saved.slot.value().is_some() || st.saved.slot.is_failed(), need_later)
    };
    if changed { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); }
    if need_later {
        schedule_poll_now(s);
    } else if let Some(tx) = tx {
        if settled {
            let _polled = poll_both(s, tx);
        } else {
            sync_wake_timer(s, tx.clock());
            if changed { wake_app(s); }
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Pending { loading: bool },
    Failed { stale: bool, show_toast: bool },
    Ready { became_ready: bool, module: SavedModule },
}

fn needs_poll_step(st: &AnnotationsSplit) -> bool {
    if st.saved.phase == LoadPhase::Initialized { return false; }
    let recorded = match st.saved.phase {
        LoadPhase::Failed { stale } => Some(stale),
        _ => None,
    };
    let failed = slot_failed_stale(&st.saved.slot);
    st.saved.slot.is_loading()
        || st.saved.slot.is_waiting_retry()
        || st.saved.phase.is_requested()
        || st.saved.slot.value().is_some()
        || (failed.is_some() && failed != recorded)
}

fn step_slot(s: &mut App, tx: &mut Tx) -> (bool, Outcome) {
    let (has_dirty, seq) = s
        .kernel
        .slots
        .try_untracked(&LINE_COMMENTS)
        .map_or((false, 0), |lc| (LineComments::saved_has_dirty(lc), LineComments::saved_mutation_seq(lc)));
    let st = s.kernel.slots.get_or_default_mut_untracked(&ANNOTATIONS_SPLIT);
    let mut changed = false;
    if let LoadPhase::Requested { retry } = st.saved.phase && !st.saved.slot.is_waiting_retry() {
        if st.saved.slot.is_idle() {
            st.saved.phase = LoadPhase::Requested { retry: false };
            changed |= st.saved.slot.load(tx);
        } else if retry && slot_failed_stale(&st.saved.slot) == Some(false) {
            st.saved.phase = LoadPhase::Requested { retry: false };
            changed |= st.saved.slot.retry(tx);
        }
    }
    changed |= st.saved.slot.poll(tx);
    if let Some(module) = st.saved.slot.value().copied() {
        let became_ready = st.saved.phase != LoadPhase::Initialized;
        if became_ready {
            st.saved.phase = LoadPhase::Initialized;
            st.saved.wake_gate.disarm();
        }
        return (changed || became_ready, Outcome::Ready { became_ready, module });
    }
    if let Some(stale) = slot_failed_stale(&st.saved.slot) {
        st.saved.wake_gate.disarm();
        st.saved.last_attempted_seq = seq;
        let next_phase = LoadPhase::Failed { stale };
        let transitioned = st.saved.phase != next_phase;
        let show_toast = stale && !st.lazy.stale_toast_shown && has_dirty;
        if transitioned {
            st.saved.phase = next_phase;
            saved_bridge::set_state(LoadState::Failed { stale });
        }
        if show_toast {
            st.lazy.stale_toast_shown = true;
        }
        return (changed || transitioned, Outcome::Failed { stale, show_toast });
    }
    let loading = st.saved.slot.is_loading() || st.saved.slot.is_waiting_retry() || st.saved.slot.next_wake_at().is_some();
    if loading {
        saved_bridge::set_state(LoadState::Loading);
    }
    (changed, Outcome::Pending { loading })
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if !s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT).is_some_and(needs_poll_step) {
        return false;
    }
    let (changed, outcome) = step_slot(s, tx);
    if changed { s.kernel.slots.touch(&ANNOTATIONS_SPLIT); }
    match outcome {
        Outcome::Pending { loading } => {
            if loading {
                sync_wake_timer(s, tx.clock());
            } else if let Some(st) = s.kernel.slots.try_untracked(&ANNOTATIONS_SPLIT) {
                st.saved.wake_gate.disarm();
            }
            changed
        }
        Outcome::Failed { stale, show_toast } => {
            if changed { touch_annotations(s); }
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
            changed
        }
        Outcome::Ready { became_ready, module } => {
            let mut replayed = false;
            if became_ready {
                install_core_when_loaded();
                (module.0)();
                touch_annotations(s);
                if s.persists() && let Some(m) = super::ready_module(s) {
                    replayed = (m.lc_poll_saved)(s);
                    if replayed { touch_annotations(s); }
                    wake_app(s);
                }
            }
            changed || became_ready || replayed
        }
    }
}
