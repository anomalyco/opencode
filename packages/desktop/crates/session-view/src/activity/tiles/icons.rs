//! `icon-lab` monochrome glyphs and `8 pt` corner status pip icons for timeline event tiles.
//!
//! `Kind::Mono` bodies, `currentColor` only, zero `<mask>`, zero `#hex`.

use rune::Icon;

use super::TileKind;

pub static ANTENNA_TWIN_O_14: Icon = Icon {
    name: "tiles-antenna-twin-14",
    view: 14.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 6.333A2.333 2.333 0 0 1 4.833 4L9.167 4A2.333 2.333 0 0 1 11.5 6.333L11.5 9.167A2.333 2.333 0 0 1 9.167 11.5L4.833 11.5A2.333 2.333 0 0 1 2.5 9.167Z"/><path d="M5 4L4 1.5"/><path d="M9 4L10 1.5"/><path d="M5.5 6.5L5.5 8.5"/><path d="M8.5 6.5L8.5 8.5"/><path d="M5.339 3.5L5.79 3.5L5.691 3.493L5.594 3.471L5.502 3.435L5.416 3.385L5.338 3.324L5.271 3.252L5.214 3.17L5.171 3.081Z" fill="currentColor" stroke="none"/><path d="M8.661 3.5L8.21 3.5L8.309 3.493L8.406 3.471L8.498 3.435L8.584 3.385L8.662 3.324L8.729 3.252L8.786 3.17L8.829 3.081Z" fill="currentColor" stroke="none"/></g>"#,
};

pub static BOLT_SF_F_14: Icon = Icon {
    name: "tiles-bolt-sf-filled-14",
    view: 14.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1" stroke-linecap="round" stroke-linejoin="round"><path d="M7.472 1.735L3.345 7.562Q3.319 7.6 3.263 7.661Q2.959 8 3.593 8L5.882 8Q6.708 8 6.606 8.986L6.211 12.142Q6.125 12.833 6.528 12.265L10.655 6.438Q10.681 6.4 10.737 6.339Q11.041 6 10.407 6L8.118 6Q7.292 6 7.394 5.014L7.789 1.859Q7.875 1.167 7.472 1.735Z" fill="currentColor"/></g>"#,
};

pub static PROMPT_O_14: Icon = Icon {
    name: "tiles-prompt-14",
    view: 14.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1" stroke-linecap="round" stroke-linejoin="round"><path d="M3 2.5L6.433 5.718A0.729 0.729 0 0 1 6.433 6.782L3 10"/><path d="M8 10L12.5 10"/></g>"#,
};

pub static SHIELD_CHECK_O_14: Icon = Icon {
    name: "tiles-shield-check-14",
    view: 14.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1" stroke-linecap="round" stroke-linejoin="round"><path d="M7.264 1.561L11.035 3.028Q11.5 3.208 11.5 3.707L11.5 6.417Q11.5 10.362 7.299 12.401Q7 12.547 6.701 12.401Q2.5 10.362 2.5 6.417L2.5 3.707Q2.5 3.208 2.965 3.028L6.736 1.561Q7 1.458 7.264 1.561Z"/><path d="M5 7L6.056 7.704A0.729 0.729 0 0 0 6.916 7.667L9 6"/></g>"#,
};

pub(super) static RUN_RING: Icon = Icon {
    name: "tiles-pip-running-ring",
    view: 8.0,
    body: r#"<circle cx="4" cy="4" r="3.25" fill="none" stroke="currentColor" stroke-width="1.5"/>"#,
};

pub(super) static RUN_ARC: Icon = Icon {
    name: "tiles-pip-running-arc",
    view: 8.0,
    body: r#"<path d="M4 0.75A3.25 3.25 0 0 1 6.815 5.625" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

pub(super) static DONE_CHECK: Icon = Icon {
    name: "tiles-pip-done-check",
    view: 8.0,
    body: r#"<path d="M1.4 4.25L3.15 6L6.6 2.2" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub(super) static UPDATE_RING: Icon = Icon {
    name: "tiles-pip-updated-ring",
    view: 8.0,
    body: r#"<circle cx="4" cy="4" r="2.75" fill="none" stroke="currentColor" stroke-width="1.35"/><circle cx="4" cy="4" r="1.1" fill="currentColor"/>"#,
};

pub fn glyph_of(kind: TileKind) -> &'static Icon {
    match kind {
        TileKind::Subagent => &ANTENNA_TWIN_O_14,
        TileKind::Script => &BOLT_SF_F_14,
        TileKind::Shell => &PROMPT_O_14,
        TileKind::Rule => &SHIELD_CHECK_O_14,
    }
}
