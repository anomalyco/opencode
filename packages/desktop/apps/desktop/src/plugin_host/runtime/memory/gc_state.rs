//! Desktop adapter over [`opencode_runtime::machines::vm_gc`].

use opencode_runtime::machines::vm_gc as runtime;
pub(super) use opencode_runtime::machines::vm_gc::{
    AppHalfCursor, AppHalfEvent, GcDecision, GcEvent, OversizedCursorEvent, OversizedGcEvent,
    OversizedGcGate, VmGcAction, step_app_half_cursor, step_gc_cursor, step_oversized_cursor,
    step_oversized_gate, step_vm_gc,
};

/// Desktop watermark wrapper carrying the live-VM sampler (`VmActivity::sample`) without an orphan
/// inherent impl on the runtime type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VmActivity(runtime::VmActivity);

impl VmActivity {
    pub(super) fn sample(
        script: &dyn opencode_plugin_runtime::machines::LiveVm,
        half: &super::super::plugin::Half,
    ) -> Self {
        let m = script.metrics();
        Self(runtime::VmActivity::new(
            m.vm_calls,
            m.renders,
            m.rows,
            script.version(),
            half.epoch.get(),
        ))
    }
}

pub(crate) type GcSlot = runtime::GcSlot<VmActivity>;
pub(super) type VmGcState = runtime::VmGcState<VmActivity>;
pub(super) type VmGcEvent = runtime::VmGcEvent<VmActivity>;
