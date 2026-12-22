//! Subagent tile status presentation, tabular elapsed durations, and trailing metadata layout.

use std::cell::Cell;

use rune::{Align, Color, El, LiveText, TextStyle, Transition, row, text};

use super::{SubagentStage, SubagentTimer, TileState, TileStatus};
use crate::palette::Pal;
use crate::style::UI;
use crate::subagent_card;

const TIME_FONT: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).features("\"tnum\", \"lnum\"");

/// Trailing status word placed in [`right_meta`].
#[derive(Clone, Copy, Debug)]
pub enum RightWord {
    /// Standoff status label (`Needs you`, `Failed`, or `Stopped` in `Today` mode): adds extra right margin without `·`.
    Alert(&'static str, Color),
    /// Quiet monochrome lifecycle label (`Done`, `Updated`, `Started`, `Stopped`): joins with `·`.
    Status(&'static str, Color),
}

impl RightWord {
    pub fn text(self) -> &'static str {
        match self {
            Self::Alert(w, _) | Self::Status(w, _) => w,
        }
    }
}

/// Resolved presentation for a subagent tile row under `status`.
pub struct SubagentPresentation {
    pub tile_state: TileState,
    pub inline_verb: Option<&'static str>,
    pub right_word: Option<RightWord>,
    pub a11y_word: &'static str,
}

pub fn present_subagent(
    p: &Pal,
    stage: SubagentStage,
    status: TileStatus,
    fallback_word: &'static str,
) -> SubagentPresentation {
    let quiet = |tile_state, word, a11y_word, today_alert, check_pip_label| {
        let (inline_verb, right_word) = match status {
            TileStatus::Today if today_alert => (None, Some(RightWord::Alert(word, p.muted))),
            TileStatus::RightLabel => (None, Some(RightWord::Status(word, p.muted))),
            TileStatus::CheckPip if check_pip_label => (None, Some(RightWord::Status(word, p.muted))),
            TileStatus::InlineVerb => (Some(word), None),
            TileStatus::Today | TileStatus::CheckPip => (None, None),
        };
        SubagentPresentation { tile_state, inline_verb, right_word, a11y_word }
    };

    match stage {
        SubagentStage::Waiting => {
            let w = opencode_i18n::t!("navigation.section.attention");
            SubagentPresentation {
                tile_state: TileState::Waiting,
                inline_verb: None,
                right_word: Some(RightWord::Alert(w, p.warning)),
                a11y_word: w,
            }
        }
        SubagentStage::Failed => {
            let w = opencode_i18n::t!("ui.toolErrorCard.failed");
            SubagentPresentation {
                tile_state: TileState::Failed,
                inline_verb: None,
                right_word: Some(RightWord::Alert(w, p.danger)),
                a11y_word: w,
            }
        }
        SubagentStage::Running => SubagentPresentation {
            tile_state: TileState::Running,
            inline_verb: None,
            right_word: None,
            a11y_word: fallback_word,
        },
        SubagentStage::RunningUpdated => {
            let w = opencode_i18n::t!("ui.timeline.subagent.updated");
            quiet(TileState::Running, w, w, false, true)
        }
        SubagentStage::Updated => {
            let w = opencode_i18n::t!("ui.timeline.subagent.updated");
            quiet(TileState::Updated, w, w, false, false)
        }
        SubagentStage::Started => {
            let w = opencode_i18n::t!("ui.timeline.event.started");
            quiet(TileState::Idle, w, w, false, false)
        }
        SubagentStage::Done => quiet(
            TileState::Done,
            opencode_i18n::t!("session.child.status.succeeded"),
            opencode_i18n::t!("ui.timeline.subagent.completed"),
            false,
            false,
        ),
        SubagentStage::Stopped => {
            let w = opencode_i18n::t!("ui.timeline.event.stopped");
            quiet(TileState::Stopped, w, w, true, true)
        }
    }
}

/// Resolved presentation for a finished background Code Mode script notice row under `status`,
/// matching subagent `Done` / `Failed` / `Stopped` rules across `Today`, `Right label`,
/// `Inline verb`, and `Check pip`.
pub fn present_script(
    p: &Pal,
    outcome: opencode_kit::model::Outcome,
    status: TileStatus,
) -> SubagentPresentation {
    use opencode_kit::model::Outcome;
    let stage = match outcome {
        Outcome::Completed => SubagentStage::Done,
        Outcome::Error => SubagentStage::Failed,
        Outcome::Cancelled => SubagentStage::Stopped,
    };
    present_subagent(p, stage, status, "")
}

fn format_duration(ms: i64, running: bool) -> String {
    let ms = ms.max(0);
    if !running && (100..10_000).contains(&ms) && (ms / 100) % 10 != 0 {
        return format!("{:.1}s", ms as f64 / 1000.0);
    }
    subagent_card::elapsed(ms)
}

fn format_coarse(ms: i64) -> String {
    let t = (ms / 1000).max(0);
    match t {
        0..10 => "<10s".to_owned(),
        10..60 => format!("{}s", (t / 10) * 10),
        60..3600 => format!("{}m", t / 60),
        _ => format!("{}h {:02}m", t / 3600, t / 60 % 60),
    }
}

/// Formats a running subagent's live elapsed duration for `mode`, matching [`time_slot`].
pub fn format_live_time(ms: i64, mode: SubagentTimer) -> String {
    if mode == SubagentTimer::Coarse {
        format_coarse(ms)
    } else {
        format_duration(ms, true)
    }
}

/// Width-reservation tier matching [`time_slot_min_w`]: `0` for `< 60 s`, `1` for `< 1 h`,
/// `2` for `< 100 h`, `3` for `>= 100 h`.
#[inline]
pub fn time_slot_tier(ms: i64) -> u8 {
    if ms < 60_000 {
        0
    } else if ms < 3_600_000 {
        1
    } else if ms < 360_000_000 {
        2
    } else {
        3
    }
}

fn time_slot_min_w(ms: i64) -> f32 {
    thread_local! {
        static CACHE: Cell<(u64, [f32; 5])> = const { Cell::new((u64::MAX, [0.0; 5])) };
    }
    let epoch = rune::text::font_epoch();
    let widths = CACHE.with(|c| {
        let (seen, w) = c.get();
        if seen == epoch {
            return w;
        }
        let m = |s: &str| rune::text::measure(s, &[], TIME_FONT, None).0.ceil();
        let next = [m("00s").max(m("0.0s")), m("00m 00s"), m("00h 00m"), m("000h 00m"), m("<10s")];
        c.set((epoch, next));
        next
    });
    match time_slot_tier(ms) {
        0 => widths[4].max(widths[0]),
        1 => widths[1],
        2 => widths[2],
        _ => widths[3],
    }
}

/// Inputs for rendering a tile row's trailing elapsed time slot.
#[derive(Clone, Copy, Debug)]
pub struct TimeSpec<'a> {
    pub key: Option<&'a str>,
    pub ms: i64,
    pub running: bool,
    pub mode: SubagentTimer,
    pub reduced_motion: bool,
    /// Optional live-text binding for non-rolling running timers so 1 Hz ticks repaint in place
    /// inside the tier's reserved width without rebuilding the row or timeline.
    pub live: Option<&'a LiveText>,
}

/// Right-aligned tabular duration slot whose `min_w` holds steady across live `9s -> 10s -> 59s`
/// ticks and knob switches so adjacent `Explore ·` and `Needs you` labels never jitter
/// horizontally, including the final fractional-second label.
pub fn time_slot(p: &Pal, spec: TimeSpec<'_>) -> El {
    let min_w = time_slot_min_w(spec.ms);
    let body = if spec.running
        && spec.mode != SubagentTimer::Rolling
        && let Some(live) = spec.live
    {
        text(&*live.get())
            .key(spec.key.unwrap_or("time").to_owned())
            .w(min_w)
            .align(Align::End)
            .font(TIME_FONT)
            .color(p.faint)
            .live_text(live)
    } else {
        let label = if spec.running {
            format_live_time(spec.ms, spec.mode)
        } else {
            format_duration(spec.ms, false)
        };
        if spec.running
            && spec.mode == SubagentTimer::Rolling
            && !spec.reduced_motion
            && let Some(key) = spec.key
        {
            let secs = (spec.ms.max(0) / 1000) as f64;
            crate::odometer::odometer_end(key, label, secs, TIME_FONT, p.faint)
        } else {
            text(label).key(spec.key.unwrap_or("time").to_owned()).font(TIME_FONT).color(p.faint)
        }
    };
    row().key("time-slot").justify_end().center_y().min_w(min_w).child(body)
}

/// Trailing metadata cluster: optional status word (`Needs you` / `Failed` / `Done` / `Updated` /
/// `Started` / `Stopped`), optional specialist agent name (`P3`: non-`General`), and optional
/// tabular elapsed time, in `[word] · [agent] · [time]` order.
///
/// In `SubagentTimer::Hidden` a running timer reveals on row hover/focus instead, and it moves to
/// the **left** of the word (`1s · Updated`): the cluster is the row's last child, so it grows
/// leftward and the word keeps the right margin flush at rest with no reserved gap beside it, and
/// revealing it never shifts the word.
pub fn right_meta(
    p: &Pal,
    word: Option<RightWord>,
    agent: Option<&str>,
    time: Option<TimeSpec<'_>>,
) -> Option<El> {
    let agent = agent.filter(|a| !a.is_empty());
    if word.is_none() && agent.is_none() && time.is_none() {
        return None;
    }
    // A pointer that can't hover (a touch screen) shows the time at rest, where it always belongs.
    let leading_time = time.is_some_and(|t| t.mode == SubagentTimer::Hidden) && !crate::style::hover_none();
    let mut r = row().key("right").gap(6.0).center_y().transition(Transition::none());
    let mut need_dot_before_time = false;
    if leading_time && let Some(spec) = time {
        // Hover-only timer: `[time]` leads the word so the word holds the right margin at rest.
        let mut lead = row().key("time-lead").gap(6.0).center_y().child(time_slot(p, spec));
        if matches!(word, Some(RightWord::Alert(..))) {
            lead = lead.mr(4.0);
        } else if word.is_some() || agent.is_some() {
            lead = lead.child(text("\u{00b7}").key("sep").font(UI).color(p.faint));
        }
        r = r.child(if spec.running { lead.group_opacity(0.0, 1.0) } else { lead });
    }
    if let Some(word) = word {
        match word {
            RightWord::Alert(w, ink) => {
                let mut t = text(w.to_owned()).key("word").font(UI).color(ink);
                if agent.is_some() || (time.is_some() && !leading_time) {
                    t = t.mr(4.0);
                }
                r = r.child(t);
            }
            RightWord::Status(w, ink) => {
                r = r.child(text(w.to_owned()).key("word").font(UI).color(ink));
                if agent.is_some() {
                    r = r.child(text("\u{00b7}").key("word-sep").font(UI).color(p.faint));
                } else if time.is_some() && !leading_time {
                    need_dot_before_time = true;
                }
            }
        }
    }
    if let Some(a) = agent {
        r = r.child(text(a.to_owned()).key("subagent-agent").font(UI).color(p.faint));
        if time.is_some() && !leading_time {
            need_dot_before_time = true;
        }
    }
    if !leading_time && let Some(spec) = time {
        let mut tail = row().key("time-tail").gap(6.0).center_y();
        if need_dot_before_time {
            tail = tail.child(text("\u{00b7}").key("sep").font(UI).color(p.faint));
        }
        tail = tail.child(time_slot(p, spec));
        r = r.child(tail);
    }
    Some(r)
}
