//! Classifies live SSE event types by how they affect transcript version signals.

/// True for pure intra-step SSE delta events that never alter message count, step completion,
/// assistant failure/error state, token usage, or compaction state (`Sessions.Changed` invariant).
#[inline]
pub(super) fn is_intra_step_delta_event(ty: &str) -> bool {
    matches!(
        ty,
        "session.text.delta"
            | "session.reasoning.delta"
            | "session.step.streamed"
            | "session.tool.progress"
    )
}

/// True for SSE event types that add a `Message::User` turn boundary or settle an open tool,
/// step, shell, compaction, or execution (excludes hot text/reasoning streaming deltas).
pub(super) fn is_pack_boundary_event(ty: &str) -> bool {
    matches!(
        ty,
        "session.prompted"
            | "session.user.message"
            | "session.tool.success"
            | "session.tool.failed"
            | "session.step.ended"
            | "session.step.failed"
            | "session.compaction.ended"
            | "session.compaction.failed"
            | "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted"
            | "session.shell.ended"
    )
}
