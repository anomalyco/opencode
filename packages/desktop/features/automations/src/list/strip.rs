//! Restrained Whisper run-sequence strips shared by the automation list and detail pane.

use opencode_i18n::t;
use opencode_kit::model::AutomationOutcome;
use opencode_ui::palette::Pal;
use rune::{Color, Direction, El, FocusGroupAxis, col, el, row};

use super::super::format::format_date;
use super::super::source::{Entry, tick_from_row};
use super::super::{RunTick, State};

pub(crate) const ROW_STRIP_LEN: usize = 24;
pub(crate) const COMPACT_STRIP_LEN: usize = 16;
pub(crate) const NARROW_STRIP_LEN: usize = 14;

const ROW_SLOT_W: f32 = 5.0;
const ROW_BAR_W: f32 = 3.0;
const ROW_SLOT_H: f32 = 17.0;
const DETAIL_SLOT_H: f32 = 14.5;

/// Localized outcome word using existing `opencode-i18n` keys.
pub(crate) fn outcome_label(outcome: AutomationOutcome) -> &'static str {
    match outcome {
        AutomationOutcome::Fired => t!("ui.timeline.activity.ran"),
        AutomationOutcome::Failed => t!("automations.note.failed"),
        AutomationOutcome::Late => t!("rune.automations.outcome.late"),
        AutomationOutcome::Skipped => t!("rune.automations.outcome.skipped"),
        AutomationOutcome::Disabled => t!("rune.automations.outcome.disabled"),
        AutomationOutcome::Expired => t!("automations.status.expired"),
    }
}

/// Returns observed run ticks for `entry`, or a single-tick fallback from the row's latest
/// outcome before any history has accumulated. Never synthesizes older runs.
pub(crate) fn effective_runs<'a>(
    st: &'a State,
    entry: &Entry,
    fallback: &'a mut Option<RunTick>,
) -> &'a [RunTick] {
    if let Some(ticks) = st.recent_runs.get(&entry.key)
        && !ticks.is_empty()
    {
        return ticks.as_slice();
    }
    *fallback = tick_from_row(&entry.row);
    match fallback.as_ref() {
        Some(tick) => std::slice::from_ref(tick),
        None => &[],
    }
}

/// Resolves the active run index, defaulting to the newest run when none is pinned.
pub(crate) fn active_run_index(selected_run: Option<usize>, len: usize) -> Option<usize> {
    selected_run.filter(|&i| i < len).or_else(|| len.checked_sub(1))
}

/// Whisper palette bar height (for list rows) and fill color.
/// Forced/readable modes use unmixed semantic tokens; light themes deepen mixes for white surfaces.
pub(crate) fn bar_style(p: &Pal, tick: &RunTick, active: bool) -> (f32, Color) {
    if p.forced || p.readable {
        return match tick.outcome {
            AutomationOutcome::Fired if tick.quiet => (8.0, if active { p.success } else { p.muted }),
            AutomationOutcome::Fired => (11.0, p.success),
            AutomationOutcome::Skipped => (4.0, if active { p.muted } else { p.faint }),
            AutomationOutcome::Expired => (5.0, if active { p.muted } else { p.faint }),
            AutomationOutcome::Late | AutomationOutcome::Disabled => (13.0, p.warning),
            AutomationOutcome::Failed => (14.0, p.danger),
        };
    }
    if !p.dark {
        return match tick.outcome {
            AutomationOutcome::Fired if tick.quiet => {
                let (m, bg) = if active { (0.48, 0.14) } else { (0.58, 0.34) };
                (8.0, p.success.mix(p.muted, m).mix(p.bg_base, bg))
            }
            AutomationOutcome::Fired => {
                let c = if active {
                    p.success.mix(p.muted, 0.34).mix(p.text, 0.06)
                } else {
                    p.success.mix(p.muted, 0.46).mix(p.bg_base, 0.16)
                };
                (11.0, c)
            }
            AutomationOutcome::Skipped => (4.0, if active { p.muted } else { p.faint.mix(p.bg_base, 0.22) }),
            AutomationOutcome::Expired => (5.0, if active { p.muted } else { p.faint.mix(p.bg_base, 0.16) }),
            AutomationOutcome::Late | AutomationOutcome::Disabled => {
                (13.0, p.warning.mix(p.text, if active { 0.34 } else { 0.24 }))
            }
            AutomationOutcome::Failed => {
                let c = if active {
                    p.danger.mix(p.text, 0.08)
                } else {
                    p.danger.mix(p.muted, 0.14).mix(p.bg_base, 0.06)
                };
                (14.0, c)
            }
        };
    }
    match tick.outcome {
        AutomationOutcome::Fired if tick.quiet => {
            let (m, bg) = if active { (0.62, 0.48) } else { (0.74, 0.76) };
            (8.0, p.success.mix(p.muted, m).mix(p.bg_base, bg))
        }
        AutomationOutcome::Fired => {
            let (m, bg) = if active { (0.54, 0.30) } else { (0.68, 0.54) };
            (11.0, p.success.mix(p.muted, m).mix(p.bg_base, bg))
        }
        AutomationOutcome::Skipped => {
            (4.0, if active { p.muted } else { p.icon_faint.mix(p.bg_base, 0.45) })
        }
        AutomationOutcome::Expired => {
            (5.0, if active { p.muted } else { p.icon_faint.mix(p.bg_base, 0.40) })
        }
        AutomationOutcome::Late | AutomationOutcome::Disabled => {
            let (m, bg) = if active { (0.20, 0.18) } else { (0.30, 0.34) };
            (13.0, p.warning.mix(p.muted, m).mix(p.bg_base, bg))
        }
        AutomationOutcome::Failed => {
            let (m, bg) = if active { (0.12, 0.12) } else { (0.22, 0.26) };
            (14.0, p.danger.mix(p.muted, m).mix(p.bg_base, bg))
        }
    }
}

fn empty_fill(p: &Pal) -> Color {
    if p.forced || p.readable {
        p.faint
    } else if p.dark {
        p.border.mix(p.icon_faint, 0.14)
    } else {
        p.border.mix(p.icon_faint, 0.30)
    }
}

fn detail_bar_height(tick: &RunTick) -> f32 {
    match tick.outcome {
        AutomationOutcome::Fired if tick.quiet => 7.0,
        AutomationOutcome::Fired => 10.0,
        AutomationOutcome::Skipped => 3.5,
        AutomationOutcome::Expired => 4.5,
        AutomationOutcome::Late | AutomationOutcome::Disabled => 11.5,
        AutomationOutcome::Failed => 12.0,
    }
}

fn bar_tooltip(tick: &RunTick) -> String {
    format!("{}, {}", format_date(tick.at_ms), outcome_label(tick.outcome))
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Tally {
    pub failed: usize,
    pub late: usize,
    pub disabled: usize,
    pub skipped: usize,
}

pub(crate) fn tally(ticks: &[RunTick], slots: usize) -> Tally {
    let shown = if ticks.len() > slots { &ticks[ticks.len() - slots..] } else { ticks };
    let mut out = Tally::default();
    for tick in shown {
        match tick.outcome {
            AutomationOutcome::Failed => out.failed += 1,
            AutomationOutcome::Late => out.late += 1,
            AutomationOutcome::Disabled => out.disabled += 1,
            AutomationOutcome::Skipped => out.skipped += 1,
            AutomationOutcome::Fired | AutomationOutcome::Expired => {}
        }
    }
    out
}

/// Fixed-width bottom-aligned run strip for a list row (`3px` bars in `5px` hit targets).
pub(crate) fn row_strip(
    p: &Pal,
    ticks: &[RunTick],
    slots: usize,
    active_run: Option<usize>,
    mut wire: impl FnMut(El, usize) -> El,
) -> El {
    let shown = if ticks.len() > slots { &ticks[ticks.len() - slots..] } else { ticks };
    let offset = ticks.len().saturating_sub(shown.len());
    let empty = slots - shown.len();
    let pip = empty_fill(p);

    let mut strip = row()
        .role("group")
        .focus_group()
        .focus_group_axis(FocusGroupAxis::Horizontal)
        .w(slots as f32 * ROW_SLOT_W)
        .h(ROW_SLOT_H)
        .gap(0.0)
        .items_end()
        .dir(Direction::Ltr);

    for _ in 0..empty {
        strip = strip.child(
            col()
                .w(ROW_SLOT_W)
                .h(ROW_SLOT_H)
                .justify_end()
                .items_center()
                .pb(2.5)
                .a11y_hidden()
                .child(el().w(ROW_BAR_W).h(2.0).radius(1.0).fill(pip)),
        );
    }

    for (i, tick) in shown.iter().enumerate() {
        let idx = offset + i;
        let is_active = active_run == Some(idx);
        let (h, fill) = bar_style(p, tick, is_active);
        let tip = bar_tooltip(tick);
        let underline = if is_active {
            el().w(ROW_BAR_W).h(1.0).radius(0.5).fill(p.text)
        } else {
            el().w(ROW_BAR_W).h(1.0)
        };
        let slot = col()
            .w(ROW_SLOT_W)
            .h(ROW_SLOT_H)
            .justify_end()
            .items_center()
            .gap(1.5)
            .role("button")
            .label(tip.clone())
            .help(tip)
            .help_above()
            .tab_index(-1)
            .focus_selected(is_active)
            .child(el().w(ROW_BAR_W).h(h).radius(1.0).fill(fill).a11y_hidden())
            .child(underline.a11y_hidden());
        strip = strip.child(wire(slot, idx));
    }
    strip
}

/// Fluid full-width 32-bar run strip (`12px` max bar height) for the right detail pane.
pub(crate) fn detail_strip(
    p: &Pal,
    ticks: &[RunTick],
    slots: usize,
    gap: f32,
    active_run: Option<usize>,
    mut wire: impl FnMut(El, usize) -> El,
) -> El {
    let shown = if ticks.len() > slots { &ticks[ticks.len() - slots..] } else { ticks };
    let offset = ticks.len().saturating_sub(shown.len());
    let empty = slots - shown.len();
    let pip = empty_fill(p);

    let mut strip = row()
        .key("auto-detail-strip")
        .role("group")
        .focus_group()
        .focus_group_axis(FocusGroupAxis::Horizontal)
        .w_full()
        .h(DETAIL_SLOT_H)
        .gap(gap)
        .items_end()
        .dir(Direction::Ltr);

    for _ in 0..empty {
        strip = strip.child(
            col()
                .w(0.0)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h(DETAIL_SLOT_H)
                .justify_end()
                .pb(2.5)
                .a11y_hidden()
                .child(el().w_full().h(2.0).radius(1.0).fill(pip)),
        );
    }

    for (i, tick) in shown.iter().enumerate() {
        let idx = offset + i;
        let is_active = active_run == Some(idx);
        let (_, fill) = bar_style(p, tick, is_active);
        let h = detail_bar_height(tick);
        let tip = bar_tooltip(tick);
        let underline = if is_active {
            el().w_full().h(1.0).radius(0.5).fill(p.text)
        } else {
            el().w_full().h(1.0)
        };
        let slot = col()
            .w(0.0)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(DETAIL_SLOT_H)
            .justify_end()
            .gap(1.5)
            .role("button")
            .label(tip.clone())
            .help(tip)
            .help_above()
            .focus_selected(is_active)
            .child(el().w_full().h(h).radius(1.0).fill(fill).a11y_hidden())
            .child(underline.a11y_hidden());
        strip = strip.child(wire(slot, idx));
    }
    strip
}
