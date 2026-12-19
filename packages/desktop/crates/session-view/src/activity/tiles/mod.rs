//! Unified `22 pt` squircle outline icon tiles with corner status pips and tabular right-hand
//! metadata for standalone timeline event rows (`Settings › Experimental › Timeline icon tiles`).
//!
//! Glyphs come from `icon-lab` through `renderRune`: `Kind::Mono` bodies, `currentColor` only,
//! zero `<mask>`, zero `#hex`. Running, updated, started, stopped, and done stay strictly
//! monochrome; only Failed (`p.danger`) and Needs you (`p.warning`) take semantic colour.

mod icons;
mod meta;
mod motion;

use rune::{Color, El, TextStyle, Transition, el, icon, row};
use rune_knobs::{Knob, Knobs};

pub use icons::{
    ANTENNA_TWIN_O_14, BOLT_SF_F_14, IMAGE_O_14, INFO_O_14, PROMPT_O_14, SHIELD_CHECK_O_14, VIDEO_O_14, glyph_of,
};
pub use meta::{RightWord, SubagentPresentation, TimeSpec, format_live_time, present_script, present_subagent, right_meta, time_slot, time_slot_tier};

use crate::palette::Pal;

pub const ROW_H: f32 = 28.0;
/// Horizontal gap between the `22 pt` tile slot and the row's label/title, matching untiled
/// `subagent_classic`'s `8 pt` gap while still leaving `6 pt` clear past the widest corner pip.
pub const TILE_GAP: f32 = 8.0;
/// Vertical inset from `ROW_H` to the `22 pt` squircle tile's top and bottom edges (`(28 - 22) / 2`).
pub const TILE_INSET: f32 = (ROW_H - SIZE) / 2.0;
pub const CODE_LINE: TextStyle = TextStyle::new(13.0, 440.0).mono().lh(16.0).tracking(-0.04);

pub(super) const SIZE: f32 = 22.0;
const GLYPH: f32 = 14.0;
pub(super) const RX: f32 = 6.5;

/// Which standalone event row a tile leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileKind {
    Subagent,
    Script,
    Shell,
    /// Instructions a session picked up, and nothing else: a shield with a check.
    Rule,
    /// A generated image's notice.
    Image,
    /// A generated video's notice.
    Video,
    /// A notice that only tells: a restart, a job's report, a plain line.
    Info,
}

/// Lifecycle state shown on the tile's glyph ink and bottom-right corner pip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileState {
    Idle,
    Running,
    Updated,
    Done,
    Stopped,
    Waiting,
    Failed,
}

impl TileState {
    fn active_ink(self, status: TileStatus) -> bool {
        matches!(self, Self::Idle | Self::Running | Self::Waiting | Self::Failed)
            || (self == Self::Updated && status != TileStatus::Today)
    }
}

/// Explicit subagent event lifecycle resolved before applying [`TileStatus`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentStage {
    Running,
    RunningUpdated,
    Updated,
    Started,
    Done,
    Stopped,
    Waiting,
    Failed,
}

/// How the `22 pt` squircle frames its `14 pt` outline glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileFrame {
    /// Quiet borderless whisper surface fill (`S3`, default).
    Whisper,
    /// Hairline `1 pt` border ring with no fill (`S1`).
    Border,
}

/// How running icon tiles show live activity (all strictly monochrome).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileRunning {
    CornerSpinner,
    SheenSweep,
    BorderBreath,
    SoftDot,
    MicroGrid,
    Calm,
    CornerPing,
    CornerOrbit,
    CornerCross,
    FourCorners,
}

/// How running subagent elapsed durations update in the right column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentTimer {
    Snap,
    Rolling,
    Coarse,
    Hidden,
}

/// How non-running (and `Updated`) subagent tile states read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileStatus {
    Today,
    RightLabel,
    InlineVerb,
    CheckPip,
}

/// Snapshot of tile appearance knobs and per-row animation context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileOpts {
    pub frame: TileFrame,
    pub running: TileRunning,
    pub timer: SubagentTimer,
    pub status: TileStatus,
    pub stagger: usize,
    pub reduced_motion: bool,
}

impl TileOpts {
    pub fn from_knobs(knobs: &Knobs, stagger: usize, reduced_motion: bool) -> Self {
        Self {
            frame: frame_of(knobs),
            running: running_of(knobs),
            timer: timer_of(knobs),
            status: status_of(knobs),
            stagger,
            reduced_motion,
        }
    }
}

fn choice_of<T: Copy>(knobs: &Knobs, knob: &Knob, values: &[T]) -> T {
    let idx = knobs.get(knob).round() as usize;
    values.get(idx).copied().unwrap_or(values[0])
}

pub fn frame_of(knobs: &Knobs) -> TileFrame {
    choice_of(knobs, &crate::knobs::TILE_STYLE, &[TileFrame::Whisper, TileFrame::Border])
}

pub fn running_of(knobs: &Knobs) -> TileRunning {
    choice_of(
        knobs,
        &crate::knobs::TILE_RUNNING,
        &[
            TileRunning::CornerSpinner,
            TileRunning::SheenSweep,
            TileRunning::BorderBreath,
            TileRunning::SoftDot,
            TileRunning::MicroGrid,
            TileRunning::Calm,
            TileRunning::CornerPing,
            TileRunning::CornerOrbit,
            TileRunning::CornerCross,
            TileRunning::FourCorners,
        ],
    )
}

pub fn timer_of(knobs: &Knobs) -> SubagentTimer {
    choice_of(
        knobs,
        &crate::knobs::SUBAGENT_TIMER,
        &[SubagentTimer::Snap, SubagentTimer::Rolling, SubagentTimer::Coarse, SubagentTimer::Hidden],
    )
}

pub fn status_of(knobs: &Knobs) -> TileStatus {
    choice_of(
        knobs,
        &crate::knobs::TILE_STATUS,
        &[TileStatus::Today, TileStatus::RightLabel, TileStatus::InlineVerb, TileStatus::CheckPip],
    )
}

/// Packed stamp of all 4 tile knobs for `TurnStamp` row-memo invalidation.
pub fn knobs_stamp(knobs: &Knobs) -> u16 {
    (frame_of(knobs) as u16)
        | ((running_of(knobs) as u16) << 2)
        | ((timer_of(knobs) as u16) << 6)
        | ((status_of(knobs) as u16) << 9)
}

/// Quantizes `ms` for `subagent_row_stamp` so `Coarse` mode skips wasted 1 Hz row rebuilds.
/// Returns `None` when `ms < 0` so clock-skewed rows rebuild once elapsed time reaches zero.
pub fn stamp_ms(knobs: &Knobs, ms: Option<i64>, running: bool) -> Option<i64> {
    let ms = ms.filter(|&ms| ms >= 0)?;
    if running && timer_of(knobs) == SubagentTimer::Coarse {
        let bucket = if ms < 60_000 { 10_000 } else { 60_000 };
        Some((ms / bucket) * bucket)
    } else {
        Some(ms)
    }
}

pub fn ring_ink(p: &Pal) -> Color {
    p.text.alpha(if p.dark { 0.17 } else { 0.15 })
}

pub fn tint_ink(p: &Pal) -> Color {
    p.text.alpha(if p.dark { 0.075 } else { 0.06 })
}

fn face(
    p: &Pal,
    opts: TileOpts,
    glyph: &'static rune::Icon,
    state: TileState,
    cutout: Option<icons::Cutout>,
) -> El {
    let ink = if state.active_ink(opts.status) { p.icon } else { p.icon_muted };
    let mut t = el().key("tile").size(SIZE, SIZE).center();
    match (opts.frame, cutout) {
        (TileFrame::Whisper, None) => {
            t = t.radius(RX).fill(tint_ink(p));
            if p.forced {
                t = t.border(1.0, p.border);
            }
        }
        (TileFrame::Border, None) => {
            t = t.radius(RX).border(1.0, if p.forced { p.border } else { ring_ink(p) });
        }
        (TileFrame::Whisper, Some(cut)) => {
            t = t.child(
                icon(cut.fill_icon(), SIZE)
                    .key("tile-fill")
                    .absolute(0.0, 0.0)
                    .color(tint_ink(p))
                    .mirror_in_rtl()
                    .inert()
                    .a11y_hidden(),
            );
            if p.forced {
                t = t.child(
                    icon(cut.border_icon(), SIZE)
                        .key("tile-border")
                        .absolute(0.0, 0.0)
                        .color(p.border)
                        .mirror_in_rtl()
                        .inert()
                        .a11y_hidden(),
                );
            }
        }
        (TileFrame::Border, Some(cut)) => {
            let border_ink = if p.forced { p.border } else { ring_ink(p) };
            t = t.child(
                icon(cut.border_icon(), SIZE)
                    .key("tile-border")
                    .absolute(0.0, 0.0)
                    .color(border_ink)
                    .mirror_in_rtl()
                    .inert()
                    .a11y_hidden(),
            );
        }
    }
    if state == TileState::Running && opts.running == TileRunning::SheenSweep {
        t = t.clip_rounded(RX).child(motion::sheen_layer(p, opts));
    }
    if state == TileState::Running && opts.running == TileRunning::BorderBreath {
        t = t.child(motion::breath_layer(p, opts));
    }
    if state == TileState::Running && opts.running == TileRunning::FourCorners {
        t = t.child(motion::corner_ticks_layer(p, opts));
    }
    t.child(icon(glyph, GLYPH).key("glyph").color(ink))
}

/// A `22 pt` squircle tile centred vertically in a `22 x ROW_H` slot with a true `1.5 pt`
/// notched corner cutout around any bottom-right status or running badge (which overhangs cleanly
/// by up to `2 pt` with zero opaque background patch).
pub fn slot(p: &Pal, opts: TileOpts, kind: TileKind, state: TileState) -> El {
    slot_with_glyph(p, opts, kind, state, glyph_of(kind))
}

pub(super) fn slot_with_glyph(p: &Pal, opts: TileOpts, kind: TileKind, state: TileState, glyph: &'static rune::Icon) -> El {
    let top = TILE_INSET.round();
    let badge = motion::corner_badge(p, opts, kind, state, top);
    let cutout = badge.as_ref().map(|(c, _)| *c);
    el().key("slot")
        .size(SIZE, ROW_H)
        .transition(Transition::none())
        .child(el().pin(Some(0.0), Some(top), None, None).child(face(p, opts, glyph, state, cutout)))
        .children(badge.map(|(_, b)| b))
}

/// Symmetric horizontal overhang (pt) for an interactive tile row's hover highlight so the
/// `22 pt` icon tile sits comfortably inside the tint with zero horizontal layout shift.
pub const HOVER_INSET: f32 = 6.0;
pub const HOVER_RADIUS: f32 = 6.0;

fn row_line_raw(key: &'static str, slot_el: El, left: El, right: Option<El>) -> El {
    let mut r = row()
        .key(key)
        .h(ROW_H)
        .min_w(0.0)
        .gap(TILE_GAP)
        .center_y()
        .transition(Transition::none())
        .child(slot_el)
        .child(left.transition(Transition::none()));
    if let Some(right) = right {
        r = r.child(el().grow(1.0)).child(right);
    }
    r
}

/// Full-width standalone event tile row (`slot` + `left` + flexible spacer + optional `right`).
pub fn row_line(key: &'static str, slot_el: El, left: El, right: Option<El>) -> El {
    row_line_raw(key, slot_el, left, right).w_full()
}

/// Interactive standalone event tile row placed inside `col().w_full()`: omits `.w_full()` so the
/// symmetric `HOVER_INSET` negative horizontal margins widen the instant `p.hover` highlight across
/// both edges without shifting the `22 pt` icon tile or trailing metadata.
pub fn hoverable_row_line(
    p: &Pal,
    key: &'static str,
    slot_el: El,
    left: El,
    right: Option<El>,
) -> El {
    use crate::focus::FocusExt;
    row_line_raw(key, slot_el, left, right)
        .self_stretch()
        .ml(-HOVER_INSET)
        .mr(-HOVER_INSET)
        .px(HOVER_INSET)
        .radius(HOVER_RADIUS)
        .hover(p.hover)
        .hover_group_focus()
        .hover_motion(crate::style::INSTANT, crate::style::INSTANT)
        .focus_default(p)
}
