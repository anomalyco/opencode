//! Read-only `PoseOnly` scroll certification for [`CodeViewer`](super::CodeViewer) (`C9-2`
//! Phase 1: the narrow Files source pilot).
//!
//! The host picks the window's one retained scroll owner and the layer id. This module only
//! says whether the document itself is in a state a pose-only scroll may replay, and gives a key
//! that changes whenever its pixels may change. State the document cannot see (keyboard focus in
//! the rows, a native text selection, pointer capture, dirty or queued work) stays with Rune's
//! own per-frame vetoes (`virtual_window.rs` focused rows and selection pins, `retained/pose.rs`
//! text selection and pending work), which this never relaxes.

use std::hash::{DefaultHasher, Hash, Hasher};

use rune::El;
use rune::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};

use super::state::CodeDocState;

/// Whether a [`CodeViewer`](super::CodeViewer) is the route that may hold the window's
/// `PoseOnly` scroll layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PoseRoute {
    /// Every other viewer (docked and plugin `ui.codeView` tabs included): unchanged.
    #[default]
    Baseline,
    /// The narrow Files source route. It always builds the stationary root and stage, so a
    /// veto flipping on or off never changes the scroll container's place in the tree; the
    /// layer attaches only while `Some`.
    Pilot(Option<RetainedLayerId>),
}

impl PoseRoute {
    /// Drops the layer unless the document is eligible and its line comments are quiet
    /// (`notes_quiet` runs only for a pilot holding a layer).
    pub(crate) fn certify(self, st: &CodeDocState, notes_quiet: impl FnOnce() -> bool) -> Self {
        match self {
            Self::Pilot(Some(id)) if st.pose_scroll_eligible() && notes_quiet() => {
                Self::Pilot(Some(id))
            }
            Self::Pilot(_) => Self::Pilot(None),
            Self::Baseline => Self::Baseline,
        }
    }

    pub(crate) fn spec(self) -> Option<RetainedLayerSpec> {
        match self {
            // Rune resolves the populated range from the live `ScrollState`, as Files HTML does.
            Self::Pilot(Some(id)) => Some(
                RetainedLayerSpec::new(id)
                    .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0)),
            ),
            Self::Pilot(None) | Self::Baseline => None,
        }
    }
}

/// The pilot's root: the stationary `bg_base` fill under a hard rectangular clip
/// (`clip_soft(0.0)`), then an intermediate stage holding the scroll container, as Files HTML's
/// certified view (`features/files/src/html.rs`). No rounded mask on the moving viewport.
pub(crate) fn pilot_root(root_key: String, bg: rune::Color, scroll: El) -> El {
    let stage = format!("{root_key}-stage");
    rune::col()
        .key(root_key)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .corners([0.0, 0.0, 10.0, 10.0])
        .fill(bg)
        .clip_soft(0.0)
        .child(
            rune::col()
                .key(stage)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(scroll),
        )
}

impl CodeDocState {
    /// Whether this document's own state allows a `PoseOnly` vertical scroll layer: loaded,
    /// wrapped text with settled syntax colours, Find closed, no selected lines and no press on
    /// the line numbers. Hosts certify ownership on this before the view builds; the viewer adds
    /// the measured overflow (`Self::pose_scroll_eligible`) once the build has committed it.
    ///
    /// Unwrapped text (two-axis scroll, edge fade and a sticky gutter) never is.
    pub fn pose_scroll_candidate(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::pose_scroll_candidate(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.pose_scroll_candidate_impl()
    }

    pub(super) fn pose_scroll_candidate_impl(&self) -> bool {
        self.content.is_text()
            && self.wrap()
            && self.line_count() > 0
            && !self.find_open()
            && self.selection().is_none()
            && !self.line_gesture_active()
            && !self.has_pending_highlights_impl()
    }

    /// [`Self::pose_scroll_candidate`] whose rows overflow the measured viewport now: the live
    /// `v_overflows` the build commits (`ScrollMetrics::begin_build`), so an unmeasured first
    /// frame (`view_h == 0`) says no and the first measured overflowing build says yes.
    pub fn pose_scroll_eligible(&self) -> bool {
        let m = &self.scroll;
        self.pose_scroll_candidate() && m.view_w.get() > 0.0 && m.v_overflows()
    }

    /// A key that changes whenever this document's rows may draw differently: its text and line
    /// identities, a settled syntax chunk, selection or overflow flip (`rev`), Find's state, wrap,
    /// and the viewport width the rows wrap to. O(1): no line, chunk or document scan.
    pub fn pose_scroll_key(&self) -> u64 {
        #[cfg(target_arch = "wasm32")]
        {
            return super::split_bridge::pose_scroll_key(self);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.pose_scroll_key_impl()
    }

    pub(super) fn pose_scroll_key_impl(&self) -> u64 {
        let m = &self.scroll;
        let mut h = DefaultHasher::new();
        (
            self.path(),
            self.content_id,
            self.rev,
            self.keys_rev,
            self.pose_epoch,
            self.hovered_line,
            self.wrap(),
            self.line_count(),
            self.digits(),
            m.view_w.get().to_bits(),
            self.web_syntax_version(),
        )
            .hash(&mut h);
        h.finish()
    }
}
