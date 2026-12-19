//! Desktop adapter over `opencode_runtime::machines::memory_reclaim::sweep`.

use opencode_runtime::machines::memory_reclaim::sweep as runtime;
pub(crate) use opencode_runtime::machines::memory_reclaim::sweep::MemorySweep;
pub(super) use opencode_runtime::machines::memory_reclaim::sweep::{
    InputActivity, InputEvent, SweepEvent,
};
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(target_os = "windows", target_os = "macos"))
))]
pub(super) use opencode_runtime::machines::memory_reclaim::sweep::{SweepEffect, step_sweep};

/// Window after an `input_waiting` poll during which `InputActivity` retains its timestamp.
/// Windows keeps `2.0 s` so active `SegmentHeap` compaction can enforce `>= 2.0 s` input
/// quiescence while `ActiveTrim` keeps its `0.5 s` burst deferral.
#[cfg(target_os = "windows")]
const INPUT_RETENTION_SECS: f64 = 2.0;
#[cfg(not(target_os = "windows"))]
const INPUT_RETENTION_SECS: f64 = runtime::INPUT_QUIET_SECS;

pub(super) fn step_input_activity(state: &mut InputActivity, event: InputEvent) {
    runtime::step_input_activity(state, event, INPUT_RETENTION_SECS);
}

/// Narrowed sweep effect for targets without Linux's `SharpDrop` fast-purge path.
#[cfg(any(target_arch = "wasm32", target_os = "windows", target_os = "macos"))]
pub(super) enum SweepEffect {
    None,
    Run,
}

#[cfg(any(target_arch = "wasm32", target_os = "windows", target_os = "macos"))]
pub(super) fn step_sweep(state: &mut MemorySweep, event: SweepEvent) -> SweepEffect {
    match runtime::step_sweep(state, event) {
        runtime::SweepEffect::Run => SweepEffect::Run,
        // `SharpDrop` is only emitted on Linux/other-Unix targets.
        runtime::SweepEffect::None
        | runtime::SweepEffect::Schedule(_)
        | runtime::SweepEffect::RunFastDrop { .. } => SweepEffect::None,
    }
}
