//! Approximate retained-heap accounting for the loaded `.runecap` viewer.

use rune::rewind::capture::viewer::{CaptureViewer, ElementDelta, ElementState};
use rune::rewind::capture::{FrameIntervalSample, SemanticNode, TimelineDelta, TimelineElement, TimelineFrame};

use super::machine::{self, CaptureDrawerState};
use super::CaptureViewerSlot;

impl CaptureViewerSlot {
    /// Approximate heap bytes retained by the currently loaded `.runecap` viewer (`0` when closed).
    pub(crate) fn estimated_bytes(&self) -> usize {
        match &self.state {
            CaptureDrawerState::Closed => 0,
            #[cfg(not(target_arch = "wasm32"))]
            CaptureDrawerState::Picking(picking) => {
                let prev = match picking.previous.as_deref() {
                    Some(machine::OpenContent::Open {
                        source_label,
                        viewer,
                    }) => size_of::<machine::OpenContent>()
                        .saturating_add(source_label.capacity())
                        .saturating_add(viewer_bytes(viewer)),
                    Some(machine::OpenContent::Failed {
                        source_label,
                        message,
                    }) => size_of::<machine::OpenContent>()
                        .saturating_add(source_label.capacity())
                        .saturating_add(message.capacity()),
                    None => 0,
                };
                size_of::<machine::PickingState>().saturating_add(prev)
            }
            #[cfg(not(target_arch = "wasm32"))]
            CaptureDrawerState::Loading(loading) => {
                size_of::<machine::LoadingState>().saturating_add(loading.source_label.capacity())
            }
            CaptureDrawerState::Open(open) => size_of::<machine::OpenState>()
                .saturating_add(open.source_label.capacity())
                .saturating_add(viewer_bytes(&open.viewer)),
            CaptureDrawerState::Failed(failed) => size_of::<machine::FailedState>()
                .saturating_add(failed.source_label.capacity())
                .saturating_add(failed.message.capacity()),
        }
    }
}

fn viewer_bytes(viewer: &CaptureViewer) -> usize {
    let mut total = size_of::<CaptureViewer>();
    let Some(loaded) = viewer.loaded() else {
        return total;
    };
    let analysis = &loaded.analysis;
    let cap = analysis.runecap();
    let frame_deltas_bytes = cap.timeline_frames.iter().fold(0usize, |acc, frame| {
        acc.saturating_add(
            frame
                .deltas
                .capacity()
                .saturating_mul(size_of::<TimelineDelta>()),
        )
    });
    total = total
        .saturating_add(analysis.checkpoint_bytes())
        .saturating_add(
            cap.timeline_frames
                .capacity()
                .saturating_mul(size_of::<TimelineFrame>()),
        )
        .saturating_add(frame_deltas_bytes)
        .saturating_add(
            cap.timeline_elements
                .capacity()
                .saturating_mul(size_of::<TimelineElement>()),
        )
        .saturating_add(
            cap.semantic
                .nodes
                .capacity()
                .saturating_mul(size_of::<SemanticNode>()),
        )
        .saturating_add(
            cap.frame_intervals
                .capacity()
                .saturating_mul(size_of::<FrameIntervalSample>()),
        )
        .saturating_add(
            loaded
                .cached_elements()
                .len()
                .saturating_mul(size_of::<ElementState>()),
        )
        .saturating_add(
            loaded
                .cached_deltas()
                .len()
                .saturating_mul(size_of::<ElementDelta>()),
        )
        .saturating_add(
            loaded
                .overlap_candidates
                .capacity()
                .saturating_mul(size_of::<u32>()),
        );
    total
}
