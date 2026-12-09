//! Unified `22 pt` squircle outline icon tiles with corner status pips and tabular right-hand
//! metadata for standalone timeline event rows (`Settings › Experimental › Timeline icon tiles`).
//!
//! Glyphs come from `icon-lab` through `renderRune`: `Kind::Mono` bodies, `currentColor` only,
//! zero `<mask>`, zero `#hex`. Running and done stay neutral; only Failed (`p.danger`) and
//! Needs you (`p.warning`) take semantic colour.

use std::cell::Cell;

use rune::{Color, El, Icon, LoopSpec, TextStyle, Transition, el, icon, row, text};
use rune_knobs::Knobs;

use crate::palette::Pal;
use crate::style::UI;
use crate::subagent_card;

pub const ROW_H: f32 = 28.0;
pub const CODE_LINE: TextStyle = TextStyle::new(13.0, 440.0).mono().lh(16.0).tracking(-0.04);

const SIZE: f32 = 22.0;
const GLYPH: f32 = 14.0;
const RX: f32 = 6.5;
const PIP: f32 = 8.0;
const PIP_CENTER: f32 = 20.0;
const HALO: f32 = 1.5;

const TIME_FONT: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).features("\"tnum\", \"lnum\"");

/// Which standalone event row a tile leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileKind {
    Subagent,
    Script,
    Shell,
    Rule,
}

/// Lifecycle state shown on the tile's glyph ink and bottom-right corner pip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileState {
    Idle,
    Running,
    Done,
    Waiting,
    Failed,
}

impl TileState {
    fn active_ink(self) -> bool {
        matches!(self, Self::Idle | Self::Running | Self::Waiting | Self::Failed)
    }
}

/// How the `22 pt` squircle frames its `14 pt` outline glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileFrame {
    /// Quiet borderless whisper surface fill (`S3`, default).
    Whisper,
    /// Hairline `1 pt` border ring with no fill (`S1`).
    Border,
}

pub fn frame_of(knobs: &Knobs) -> TileFrame {
    if knobs.get(&crate::knobs::TILE_STYLE).round() as usize == 1 {
        TileFrame::Border
    } else {
        TileFrame::Whisper
    }
}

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

static RUN_RING: Icon = Icon {
    name: "tiles-pip-running-ring",
    view: 8.0,
    body: r#"<circle cx="4" cy="4" r="3.25" fill="none" stroke="currentColor" stroke-width="1.5"/>"#,
};

static RUN_ARC: Icon = Icon {
    name: "tiles-pip-running-arc",
    view: 8.0,
    body: r#"<path d="M4 0.75A3.25 3.25 0 0 1 6.815 5.625" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

pub fn ring_ink(p: &Pal) -> Color {
    p.text.alpha(if p.dark { 0.17 } else { 0.15 })
}

pub fn tint_ink(p: &Pal) -> Color {
    p.text.alpha(if p.dark { 0.075 } else { 0.06 })
}

pub fn glyph_of(kind: TileKind) -> &'static Icon {
    match kind {
        TileKind::Subagent => &ANTENNA_TWIN_O_14,
        TileKind::Script => &BOLT_SF_F_14,
        TileKind::Shell => &PROMPT_O_14,
        TileKind::Rule => &SHIELD_CHECK_O_14,
    }
}

fn pip(p: &Pal, state: TileState, reduced_motion: bool) -> Option<El> {
    let dot = |c: Color| el().size(PIP, PIP).radius(PIP / 2.0).fill(c);
    match state {
        TileState::Idle | TileState::Done => None,
        TileState::Running => {
            let mut arc = icon(&RUN_ARC, PIP).key("arc").absolute(0.0, 0.0).color(p.icon);
            if !reduced_motion {
                arc = arc.looping(LoopSpec::rotation(0.9));
            }
            Some(
                el().size(PIP, PIP)
                    .child(icon(&RUN_RING, PIP).key("ring").absolute(0.0, 0.0).color(p.icon).opacity(0.28))
                    .child(arc),
            )
        }
        TileState::Waiting => Some(dot(p.warning)),
        TileState::Failed => Some(dot(p.danger)),
    }
}

fn face(p: &Pal, frame: TileFrame, kind: TileKind, state: TileState) -> El {
    let ink = if state.active_ink() { p.icon } else { p.icon_muted };
    let t = el().key("tile").size(SIZE, SIZE).radius(RX).center();
    let t = match frame {
        TileFrame::Whisper => {
            let t = t.fill(tint_ink(p));
            if p.forced { t.border(1.0, p.border) } else { t }
        }
        TileFrame::Border => t.border(1.0, if p.forced { p.border } else { ring_ink(p) }),
    };
    t.child(icon(glyph_of(kind), GLYPH).key("glyph").color(ink))
}

/// A `22 pt` squircle tile centred vertically in a `25 x ROW_H` slot with an optional `1.5 pt`
/// page-coloured halo cutout around its bottom-right status pip.
pub fn slot(p: &Pal, frame: TileFrame, kind: TileKind, state: TileState, reduced_motion: bool) -> El {
    let top = ((ROW_H - SIZE) / 2.0).round();
    let r = PIP / 2.0 + HALO;
    el().key("slot")
        .size(SIZE + 3.0, ROW_H)
        .transition(Transition::none())
        .child(el().pin(Some(0.0), Some(top), None, None).child(face(p, frame, kind, state)))
        .children(pip(p, state, reduced_motion).map(|d| {
            el().key("pip")
                .pin(Some(PIP_CENTER - r), Some(top + PIP_CENTER - r), None, None)
                .size(2.0 * r, 2.0 * r)
                .radius(r)
                .fill(p.bg_base)
                .center()
                .child(d)
        }))
}

fn format_duration(ms: i64, running: bool) -> String {
    let ms = ms.max(0);
    if !running && (100..10_000).contains(&ms) && (ms / 100) % 10 != 0 {
        return format!("{:.1}s", ms as f64 / 1000.0);
    }
    subagent_card::elapsed(ms)
}

fn time_slot_min_w(ms: i64) -> f32 {
    thread_local! {
        static CACHE: Cell<(u64, [f32; 3])> = const { Cell::new((u64::MAX, [0.0; 3])) };
    }
    let epoch = rune::text::font_epoch();
    let widths = CACHE.with(|c| {
        let (seen, w) = c.get();
        if seen == epoch {
            return w;
        }
        let m = |s: &str| rune::text::measure(s, &[], TIME_FONT, None).0.ceil();
        let next = [m("00s"), m("00m 00s"), m("00h 00m")];
        c.set((epoch, next));
        next
    });
    let idx = if ms < 60_000 { 0 } else if ms < 3_600_000 { 1 } else { 2 };
    widths[idx]
}

/// Right-aligned tabular duration slot whose `min_w` holds steady across live `9s -> 10s -> 59s`
/// ticks so adjacent `Explore ·` and `Needs you` labels never jitter horizontally, while settled
/// durations hug their natural width.
pub fn time_slot(p: &Pal, ms: i64, running: bool) -> El {
    let mut slot = row()
        .key("time-slot")
        .justify_end()
        .center_y()
        .child(text(format_duration(ms, running)).key("time").font(TIME_FONT).color(p.faint));
    if running {
        slot = slot.min_w(time_slot_min_w(ms));
    }
    slot
}

/// Trailing metadata cluster: optional status word (`Needs you` / `Failed` / `Stopped`), optional
/// specialist agent name (`P3`: non-`General`), and optional tabular elapsed time.
pub fn right_meta(
    p: &Pal,
    word: Option<(&str, Color)>,
    agent: Option<&str>,
    time: Option<(i64, bool)>,
) -> Option<El> {
    let agent = agent.filter(|a| !a.is_empty());
    if word.is_none() && agent.is_none() && time.is_none() {
        return None;
    }
    let mut r = row().key("right").gap(6.0).center_y().transition(Transition::none());
    if let Some((w, ink)) = word {
        let mut t = text(w.to_owned()).key("word").font(UI).color(ink);
        if agent.is_some() || time.is_some() {
            t = t.mr(4.0);
        }
        r = r.child(t);
    }
    if let Some(a) = agent {
        r = r.child(text(a.to_owned()).key("subagent-agent").font(UI).color(p.faint));
        if time.is_some() {
            r = r.child(text("\u{00b7}").key("sep").font(UI).color(p.faint));
        }
    }
    if let Some((ms, running)) = time {
        r = r.child(time_slot(p, ms, running));
    }
    Some(r)
}

/// Full-width standalone event tile row (`slot` + `left` + flexible spacer + optional `right`).
pub fn row_line(key: &'static str, slot_el: El, left: El, right: Option<El>) -> El {
    let mut r = row()
        .key(key)
        .h(ROW_H)
        .w_full()
        .gap(10.0)
        .center_y()
        .transition(Transition::none())
        .child(slot_el)
        .child(left.transition(Transition::none()));
    if let Some(right) = right {
        r = r.child(el().grow(1.0)).child(right);
    }
    r
}
