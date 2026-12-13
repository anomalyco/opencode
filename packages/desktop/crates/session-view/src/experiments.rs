//! Streaming motion controls for the timeline: input pacing, bottom-edge feather, and word fade.

use rune::growth::{StreamEdge, edge};
use rune_knobs::{Group, Knob, Knobs};

/// Input pacing for arrived text deltas.
pub const PACER: Knob = Knob::choice("Input pacer", &["Drip", "Off"], 0)
    .about("How arrived text deltas release to layout")
    .hints(&["Smooth leaky-bucket drip", "Render every delta immediately"]);

/// Vertical bottom soft-edge feather height in points.
pub const FEATHER: Knob = Knob::new("Feather", 0.0, 48.0, 24.0)
    .step(2.0)
    .about("Points the vertical bottom edge feathers over");

/// Per-word ink fade duration in seconds.
pub const WORD_FADE_S: Knob = Knob::new("Word fade", 0.0, 0.36, 0.18)
    .step(0.02)
    .about("Seconds a newly revealed word fades in");

pub const GROUP: Group = Group::new("Streaming motion", "motion-experiments", &[PACER, FEATHER, WORD_FADE_S]).under("Timeline");

/// Whether Adaptive Drip is active.
pub fn drip(k: &Knobs) -> bool {
    k.get(&PACER).round() as usize == 0
}

/// The timeline stack's vertical `StreamEdge` for the C^2 streaming climb.
pub fn stream_edge(k: &Knobs) -> StreamEdge {
    let feather = k.get(&FEATHER).clamp(0.0, 64.0);
    let fade = k.get(&WORD_FADE_S).clamp(0.0, 0.4);
    StreamEdge {
        mask_max: feather,
        floor: 0.0,
        shrink: 240.0,
        clip: true,
        overflow: false,
        word_fade: fade,
        line_lag: false,
        ..edge::FEATHER
    }
}

/// Like [`stream_edge`], suppressing decorative per-word ink fade and vertical bottom-edge
/// feather when `suppress_decorative` is active on settled software renderers.
pub fn stream_edge_for(k: &Knobs, suppress_decorative: bool) -> StreamEdge {
    if suppress_decorative {
        StreamEdge {
            mask_max: 0.0,
            floor: 0.0,
            shrink: 240.0,
            clip: false,
            overflow: false,
            word_fade: 0.0,
            line_lag: false,
            ..edge::FEATHER
        }
    } else {
        stream_edge(k)
    }
}

/// Memo version key capturing every knob that changes streaming row layout or reveal.
pub fn version_key(k: &Knobs) -> (bool, u32, u32) {
    (drip(k), k.get(&FEATHER).to_bits(), k.get(&WORD_FADE_S).to_bits())
}
