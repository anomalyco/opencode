//! Non-generic disclosure transition, anchor, sweep, and poll helpers compiled once inside
//! `session-view` behind [`DisclosureOps`].

#![forbid(unsafe_code)]

use opencode_ui::virtual_key::with_prefixed_key;
use rune::machine::Effects;
use rune::{Spring, Tx};
use rune_knobs::Knobs;

use super::{
    Disclosure, Disclosures, Effect, Event, FOLD_MOTION, FOLD_SPEED, FOLD_TRAVEL_CAP,
    open_tail_secs, shut_secs,
};
use crate::TimelineHost;
use crate::jump::Ends;

/// Dyn-compatible host boundary for non-generic disclosure helpers in this module.
///
/// Read-only methods inspect `TimelineHost::expanded` and `TimelineHost::ends` without calling
/// `expanded_mut` or `ends_mut` so tracked-state slots stay clean until a mutation happens.
pub(super) trait DisclosureOps: 'static {
    fn expanded(&self) -> &Disclosures;
    fn expanded_mut(&mut self) -> &mut Disclosures;
    fn active_session_id(&self) -> Option<&str>;
    fn ends(&self) -> &Ends;
    fn ends_mut(&mut self) -> &mut Ends;
    fn knobs(&self) -> &Knobs;
    fn clock(&self) -> f64;
    fn smooth_timeline(&self) -> bool;
    fn reduced_motion(&self) -> bool;
    fn software_decorative_reduced(&self) -> bool;
    fn more_above(&self, session: &str) -> bool;
}

const _: Option<&dyn DisclosureOps> = None;

impl<S: TimelineHost> DisclosureOps for S {
    fn expanded(&self) -> &Disclosures {
        <S as TimelineHost>::expanded(self)
    }
    fn expanded_mut(&mut self) -> &mut Disclosures {
        <S as TimelineHost>::expanded_mut(self)
    }
    fn active_session_id(&self) -> Option<&str> {
        <S as TimelineHost>::active_session_id(self)
    }
    fn ends(&self) -> &Ends {
        <S as TimelineHost>::ends(self)
    }
    fn ends_mut(&mut self) -> &mut Ends {
        <S as TimelineHost>::ends_mut(self)
    }
    fn knobs(&self) -> &Knobs {
        <S as TimelineHost>::knobs(self)
    }
    fn clock(&self) -> f64 {
        <S as TimelineHost>::clock(self)
    }
    fn smooth_timeline(&self) -> bool {
        <S as TimelineHost>::smooth_timeline(self)
    }
    fn reduced_motion(&self) -> bool {
        <S as TimelineHost>::reduced_motion(self)
    }
    fn software_decorative_reduced(&self) -> bool {
        <S as TimelineHost>::software_decorative_reduced(self)
    }
    fn more_above(&self, session: &str) -> bool {
        <S as TimelineHost>::more_above(self, session)
    }
}

/// Decision for how a lazy virtualized tool-group press resolves its staged tail slice.
#[derive(Clone, Copy, Debug)]
pub(super) enum GroupTailPlan {
    Fold,
    Ready((usize, usize)),
    Measure(f32),
}

#[inline(never)]
fn apply_tail_effect(ends: &Ends, active_sid: Option<&str>, tx: Option<&mut Tx>, effect: Effect) {
    match effect {
        Effect::WakeAt(_) => {}
        Effect::StartTail { session, group } => {
            ends.recall.marks(&session).start_group_contact(&group);
        }
        Effect::ClearTail {
            session,
            group,
            drop_contact,
        } => {
            let Some(marks) = ends.recall.get(&session) else {
                return;
            };
            marks.clear_tail_anchor(&group);
            if !super::scope::is_file_diff_key(&group) {
                if drop_contact {
                    marks.clear_group_contact(&group);
                } else {
                    marks.release_group_trigger(&group);
                }
            }
        }
        Effect::SettleTail {
            session,
            group,
            rise,
        } => {
            let Some(marks) = ends.recall.get(&session) else {
                return;
            };
            let anchor = marks.take_tail_anchor(&session, &group, rise);
            let detached = active_sid == Some(&*session) && !ends.at_end(&session);
            if super::scope::is_file_diff_key(&group) {
                if detached && let (Some(tx), Some(anchor)) = (tx, anchor) {
                    tx.keep_on_screen(anchor);
                }
                return;
            }
            if detached && let (Some(tx), Some(anchor)) = (tx, anchor) {
                if marks.group_spans_sticky_top(&group) {
                    marks.hold_group_trigger(&group);
                } else {
                    marks.release_group_trigger(&group);
                }
                // The first retained wrapper gains its predecessor's gap; anchor its inner content.
                tx.keep_on_screen(format!(
                    "{}/content",
                    crate::turns::group_step_path(&group, &anchor)
                ));
            } else {
                marks.release_group_trigger(&group);
            }
        }
    }
}

#[inline(never)]
fn apply_effects(
    s: &mut dyn DisclosureOps,
    mut tx: Option<&mut Tx>,
    now: Option<f64>,
    effects: Effects<Effect>,
) {
    for effect in effects {
        match effect {
            Effect::WakeAt(_) => {
                if let Some(tx) = tx.as_deref_mut() {
                    s.expanded().sync_wake(now, tx);
                }
            }
            other => apply_tail_effect(s.ends(), s.active_session_id(), tx.as_deref_mut(), other),
        }
    }
}

#[inline(never)]
pub(super) fn toggle_expanded(s: &mut dyn DisclosureOps, key: &str) -> bool {
    let opening = !s.expanded().contains(key);
    let sid = s.active_session_id().map(str::to_owned);
    let fx = s.expanded_mut().step_for(
        sid.as_deref(),
        key,
        if opening { Event::Open } else { Event::Forget },
    );
    apply_effects(s, None, None, fx);
    s.expanded().set_fold_mask(key, !opening, false);
    opening
}

#[inline(never)]
pub(super) fn is_open(s: &dyn DisclosureOps, key: &str, default: bool) -> bool {
    s.expanded().0.get(key).map_or(default, Disclosure::open)
}

#[inline(never)]
pub(super) fn set_open(s: &mut dyn DisclosureOps, key: &str, open: bool) {
    shut_or_open(s, key, open, true);
}

#[inline(never)]
pub(super) fn settle_open(s: &mut dyn DisclosureOps, tx: &mut Tx, key: &str) {
    if !s.expanded().has_timed()
        || !matches!(s.expanded().0.get(key), Some(Disclosure::Opening { .. }))
    {
        return;
    }
    let now = s.clock();
    let effects = s.expanded_mut().step(key, Event::SettleOpen);
    apply_effects(s, Some(tx), Some(now), effects);
    s.expanded().sync_wake(Some(now), tx);
}

#[inline(never)]
pub(super) fn settle_shut(s: &mut dyn DisclosureOps, tx: &mut Tx, key: &str) -> bool {
    if !s.expanded().has_timed() {
        return false;
    }
    let Some(&Disclosure::Shutting { default_open, .. }) = s.expanded().0.get(key) else {
        return false;
    };
    let now = s.clock();
    let sid = s.active_session_id().map(str::to_owned);
    let effects = s
        .expanded_mut()
        .step_for(sid.as_deref(), key, Event::Shut { default_open });
    apply_effects(s, Some(tx), Some(now), effects);
    s.expanded().sync_wake(Some(now), tx);
    true
}

#[inline(never)]
fn shut_or_open(s: &mut dyn DisclosureOps, key: &str, open: bool, default_open: bool) {
    let sid = s.active_session_id().map(str::to_owned);
    let fx = s.expanded_mut().step_for(
        sid.as_deref(),
        key,
        if open {
            Event::Open
        } else {
            Event::Shut { default_open }
        },
    );
    apply_effects(s, None, None, fx);
    s.expanded().set_fold_mask(key, !open, false);
}

#[inline(never)]
pub(super) fn springing(s: &dyn DisclosureOps) -> bool {
    s.smooth_timeline()
        && !s.reduced_motion()
        && !s.software_decorative_reduced()
        && s.knobs().get(&FOLD_MOTION) < 0.5
}

#[inline(never)]
fn travel_in(ends: &Ends, active_id: Option<&str>, row: &str, hint: f32) -> f32 {
    let Some(marks) = active_id.and_then(|id| ends.recall.get(id)) else {
        return hint;
    };
    let head = if row.starts_with("cmp-") {
        marks
            .header_height(&format!("{row}/bar"))
            .unwrap_or(crate::compaction::WORDS)
    } else {
        28.0
    };
    // Less the header the row keeps while shut (`bar`'s drawn `over + WORDS + under`, else 28 pt).
    marks.height(row).map_or(hint, |h| (h - head).max(0.0))
}

/// Whether `header` targets a sticky header child inside `row` (`c-*/trigger`, `cm-*/bar`,
/// `r-*/head`, `tail-*/lane`) that Rune's `fold_hidden_above` + `give_way` can hold on close.
#[inline]
fn sticky_header(row: &str, header: &str) -> bool {
    header != row && header.contains('/')
}

#[inline(never)]
fn sticky_header_stuck_in(ends: &Ends, active_id: Option<&str>, row: &str, header: &str) -> bool {
    sticky_header(row, header)
        && active_id
            .and_then(|id| ends.recall.get(id))
            .is_some_and(|m| m.is_header_stuck(header))
}

#[inline(never)]
fn sweeps_end_metrics(ends: &Ends, id: &str, row: &str, hint: f32) -> (f32, Option<f32>) {
    (
        travel_in(ends, Some(id), row, hint),
        ends.recall.get(id).and_then(|m| m.scrolled_above()),
    )
}

#[inline(never)]
pub(super) fn sweeps_end(s: &dyn DisclosureOps, row: &str, hint: f32) -> bool {
    let Some(id) = s.active_session_id().filter(|id| s.ends().at_end(id)) else {
        return false;
    };
    let cap = s.knobs().get(&FOLD_TRAVEL_CAP);
    let (dist, above) = sweeps_end_metrics(s.ends(), id, row, hint);
    if dist <= cap {
        return false;
    }
    if s.more_above(id) {
        return true;
    }
    // Closing at the pinned end only pulls rows above down as far as the timeline is scrolled past its top.
    above.map_or(dist, |a| dist.min(a)) > cap
}

#[inline(never)]
fn pinned_end_viewport(s: &dyn DisclosureOps) -> Option<f32> {
    let id = s.active_session_id().filter(|id| s.ends().at_end(id))?;
    s.ends()
        .recall
        .get(id)?
        .viewport_height()
        .filter(|&vh| vh > 0.0)
}

/// The height a planned row is taken at when a caller knows only the row count: a 28 pt trigger
/// plus its 4 pt gap (`turns::ROW_MIN_H`).
const TAIL_ROW_H: f32 = 32.0;

#[inline(never)]
pub(super) fn tail_skip_by(
    vh: f32,
    rows: usize,
    row_h: &mut dyn FnMut(usize) -> f32,
) -> Option<usize> {
    /// Room kept below the viewport so the last row lands with its header pinned at the top.
    const STICK_BUFFER: f32 = 64.0;
    if !vh.is_finite() || vh <= 0.0 || rows <= 1 {
        return None;
    }
    let mut kept_h = 0.0;
    let mut kept = 0usize;
    for i in (0..rows).rev() {
        let h = row_h(i);
        kept_h += if h.is_finite() && h > 0.0 {
            h
        } else {
            TAIL_ROW_H
        };
        kept += 1;
        if kept_h >= vh + STICK_BUFFER {
            break;
        }
    }
    // Always keep at least the last row mounted, however tall it draws.
    let skip = rows.saturating_sub(kept.max(1));
    (skip > 0).then_some(skip)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn apply_press_in_row(
    s: &mut dyn DisclosureOps,
    tx: &mut Tx,
    key: &str,
    opening: bool,
    default_open: bool,
    row: &str,
    hold: &str,
    hint: f32,
) {
    let held = sticky_header_stuck_in(s.ends(), s.active_session_id(), row, hold);
    if springing(s) && (opening || held || !sweeps_end(s, row, hint)) {
        fold_to(s, key, opening, default_open);
        anchor_fold(s, tx, opening, row, hold, held);
    } else {
        tx.instant();
        shut_or_open(s, key, opening, default_open);
        anchor(s, tx, opening, hold, hold);
    }
}

#[inline(never)]
pub(super) fn set_in_row(
    s: &mut dyn DisclosureOps,
    tx: &mut Tx,
    key: &str,
    default_open: bool,
    row: &str,
    hold: &str,
    hint: f32,
) {
    let opening = !is_open(s, key, default_open);
    apply_press_in_row(s, tx, key, opening, default_open, row, hold, hint);
}

#[inline(never)]
pub(super) fn open_file_diff(
    s: &mut dyn DisclosureOps,
    tx: &mut Tx,
    key: &str,
    default_open: bool,
    row: &str,
    hold: &str,
    hint: f32,
) {
    let opening = !is_open(s, key, default_open);
    if opening
        && springing(s)
        && let Some(vh) = pinned_end_viewport(s)
        && let Some(sid) = s.active_session_id().map(str::to_owned)
    {
        const STICK_BUFFER: f32 = 64.0;
        let keep = ((vh + STICK_BUFFER) / crate::tools::DIFF_ROW_H).ceil().max(1.0) as usize;
        let now = s.clock();
        let until = now + shut_secs(s.knobs());
        let fx = s.expanded_mut().step_for(
            Some(&sid),
            key,
            Event::OpenTail {
                session: &sid,
                until,
                skip: keep,
                end: usize::MAX,
            },
        );
        apply_effects(s, Some(tx), Some(now), fx);
        s.expanded().set_fold_mask(key, false, true);
        return;
    }
    apply_press_in_row(s, tx, key, opening, default_open, row, hold, hint);
}

#[inline(never)]
pub(super) fn collapse_in_row(
    s: &mut dyn DisclosureOps,
    tx: &mut Tx,
    key: &str,
    default_open: bool,
    row: &str,
    hold: &str,
    hint: f32,
) {
    if !is_open(s, key, default_open) || is_shutting(s, key) {
        return;
    }
    apply_press_in_row(s, tx, key, false, default_open, row, hold, hint);
}

#[inline(never)]
fn step_follow_disclosure(
    ends: &mut Ends,
    tx: &mut Tx,
    id: Option<&str>,
    opening: bool,
    row: &str,
    header: &str,
) {
    if let Some(crate::follow::Effect::Keep(key)) = ends.step(
        id,
        crate::follow::Event::Disclosure {
            opening,
            row,
            header,
        },
    ) {
        tx.keep_on_screen(key);
    }
}

#[inline(never)]
fn anchor_fold(
    s: &mut dyn DisclosureOps,
    tx: &mut Tx,
    opening: bool,
    row: &str,
    header: &str,
    hold_at_end: bool,
) {
    // Disclosure is a no-op in Following (follow::step). Avoid mutating Tracked<Ends> at the end.
    let ro: &dyn DisclosureOps = s;
    if ro
        .active_session_id()
        .is_some_and(|id| ro.ends().at_end(id))
    {
        if !opening && hold_at_end {
            tx.keep_on_screen(header.to_owned());
        }
        return;
    }
    let id = s.active_session_id().map(str::to_owned);
    step_follow_disclosure(s.ends_mut(), tx, id.as_deref(), opening, row, header);
}

#[inline(never)]
pub(super) fn anchor(
    s: &mut dyn DisclosureOps,
    tx: &mut Tx,
    opening: bool,
    row: &str,
    header: &str,
) {
    anchor_fold(s, tx, opening, row, header, false);
}

#[inline(never)]
pub(super) fn anchor_grow(
    s: &mut dyn DisclosureOps,
    tx: &mut Tx,
    opening: bool,
    row: &str,
    header: &str,
) {
    let id = s.active_session_id().map(str::to_owned);
    if id.as_deref().is_some_and(|id| s.ends().at_end(id)) {
        if opening {
            tx.keep_on_screen(row.to_owned());
        }
        return;
    }
    step_follow_disclosure(s.ends_mut(), tx, id.as_deref(), opening, row, header);
}

#[inline(never)]
pub(super) fn is_shutting(s: &dyn DisclosureOps, key: &str) -> bool {
    matches!(s.expanded().get(key), Some(Disclosure::Shutting { .. }))
}

/// Safety-net fallback deadline for `Disclosure::Opening` if the row unmounts or the tab hides
/// before `El::on_growth_settled` fires. Steep `Lift::Easing` slopes clamp Rune's `stage_eps`
/// down to `1/128`, so a very tall staged open can take just over `2.2×` the stretched
/// `Stage::RideTo` spring duration to land; `4.0×` (`~2.22 s` at 900 pt) stays safely past
/// settle while normal opens still hand off on the exact landing frame. Returns `0.0` when motion
/// is reduced or `FOLD_SPEED` is zero so opening settles immediately.
fn open_fold_secs(s: &dyn DisclosureOps) -> f64 {
    let fold_speed = crate::knobs::secs(s.knobs(), &FOLD_SPEED);
    if s.reduced_motion()
        || s.software_decorative_reduced()
        || !fold_speed.is_finite()
        || fold_speed <= 0.0
    {
        return 0.0;
    }
    let vh = s
        .active_session_id()
        .and_then(|id| s.ends().recall.get(id))
        .and_then(|m| m.viewport_height())
        .filter(|vh| vh.is_finite() && *vh > 0.0)
        .map_or(900.0_f64, f64::from);
    4.0 * fold_speed.max(0.32 * (vh.max(900.0) / 300.0).sqrt())
}

#[inline(never)]
fn fold_to(s: &mut dyn DisclosureOps, key: &str, opening: bool, default_open: bool) -> bool {
    let event = if opening && key.starts_with("r-") {
        let secs = open_fold_secs(s);
        if secs <= 0.0 {
            Event::Open
        } else {
            Event::OpenFold {
                until: s.clock() + secs,
            }
        }
    } else if opening {
        Event::Open
    } else {
        Event::Fold {
            until: s.clock() + shut_secs(s.knobs()),
            default_open,
        }
    };
    // The fold's own wake comes from `poll`, which runs after every event.
    let sid = s.active_session_id().map(str::to_owned);
    let fx = s.expanded_mut().step_for(sid.as_deref(), key, event);
    apply_effects(s, None, None, fx);
    s.expanded().set_fold_mask(key, !opening, true);
    opening
}

#[inline(never)]
pub(super) fn flip_fold(s: &mut dyn DisclosureOps, key: &str) -> bool {
    let opening = !s.expanded().contains(key);
    fold_to(s, key, opening, false)
}

#[inline(never)]
pub(super) fn press_fold(
    s: &mut dyn DisclosureOps,
    tx: &mut Tx,
    key: &str,
    row: &str,
    header: &str,
    hint: f32,
) -> bool {
    let open = s.expanded().contains(key);
    let staged_tail = open
        && s.expanded()
            .opening_tail_skip(key)
            .is_some_and(|skip| skip > 0);
    let held = !staged_tail && sticky_header_stuck_in(s.ends(), s.active_session_id(), row, header);
    if springing(s) && !(open && !held && !staged_tail && sweeps_end(s, row, hint)) {
        let opening = flip_fold(s, key);
        anchor_fold(s, tx, opening, row, header, held);
        opening
    } else {
        tx.instant();
        let opening = toggle_expanded(s, key);
        anchor(s, tx, opening, row, header);
        opening
    }
}

#[inline(never)]
pub(super) fn press_group_fold(s: &mut dyn DisclosureOps, tx: &mut Tx, key: &str, hint: f32) {
    with_prefixed_key(key, "/trigger", |trigger| {
        press_fold(s, tx, key, key, trigger, hint);
    });
}

#[inline(never)]
pub(super) fn plan_group_open(s: &dyn DisclosureOps, key: &str) -> GroupTailPlan {
    let open = s.expanded().contains(key);
    if !springing(s) || open {
        return GroupTailPlan::Fold;
    }
    if is_shutting(s, key) {
        return s
            .expanded()
            .opening_tail_range(key)
            .map_or(GroupTailPlan::Fold, GroupTailPlan::Ready);
    }
    pinned_end_viewport(s).map_or(GroupTailPlan::Fold, GroupTailPlan::Measure)
}

#[inline(never)]
pub(super) fn finish_group_press(
    s: &mut dyn DisclosureOps,
    tx: &mut Tx,
    session: Option<&str>,
    key: &str,
    hint: f32,
    range: Option<(usize, usize)>,
) {
    if let Some((skip, end)) = range.filter(|&(n, _)| n > 0) {
        let owner = session
            .map(str::to_owned)
            .or_else(|| s.active_session_id().map(str::to_owned));
        if let Some(sid) = owner.as_deref() {
            let now = s.clock();
            let until = now + open_tail_secs(s.knobs());
            let fx = s.expanded_mut().step_for(
                Some(sid),
                key,
                Event::OpenTail {
                    session: sid,
                    until,
                    skip,
                    end,
                },
            );
            apply_effects(s, Some(tx), Some(now), fx);
            // Land the sticky header's opaque `bg_base` fill immediately so rising steps never bleed.
            tx.color_motion(Spring::NONE);
            return;
        }
    }
    press_group_fold(s, tx, key, hint);
}

#[inline(never)]
pub(super) fn toggle_group_rows(
    s: &mut dyn DisclosureOps,
    tx: &mut Tx,
    key: &str,
    hint: f32,
    rows: usize,
) {
    let range = match plan_group_open(s, key) {
        GroupTailPlan::Fold => None,
        GroupTailPlan::Ready(range) => Some(range),
        GroupTailPlan::Measure(vh) => {
            tail_skip_by(vh, rows, &mut |_| TAIL_ROW_H).map(|skip| (skip, rows))
        }
    };
    finish_group_press(s, tx, None, key, hint, range);
}

#[inline(never)]
pub(super) fn collapse_group(s: &mut dyn DisclosureOps, tx: &mut Tx, key: &str) {
    if !s.expanded().contains(key) || is_shutting(s, key) {
        return;
    }
    press_group_fold(s, tx, key, 0.0);
}

#[inline(never)]
fn poll_inspect(
    expanded: &Disclosures,
    active_sid: Option<&str>,
    ends: &Ends,
    now: f64,
    tx: &mut Tx,
) -> (bool, Vec<String>) {
    let Some(due) = expanded.next_due() else {
        expanded.3.sync_wake(Some(now), None, tx);
        return (false, Vec::new());
    };
    let mut detached = Vec::new();
    // drawn_rect_into follows springs every frame. on_drawn_layout only
    // reports once they rest, which is too late to brake at the sticky line.
    for (key, d) in &expanded.0 {
        let Disclosure::OpeningTail { session, until, .. } = d else {
            continue;
        };
        if super::scope::is_file_diff_key(key) {
            continue;
        }
        if active_sid == Some(&**session) && !ends.at_end(session) {
            // Due tails settle in Event::Tick below; settle the rest now so rows never pop in below the header.
            if *until > now + 1e-9 {
                detached.push(key.clone());
            }
            continue;
        }
        if let Some(m) = ends.recall.get(session) {
            m.sample_group_trigger(key);
        }
    }
    let due_now = due <= now + 1e-9;
    if !due_now && detached.is_empty() {
        expanded.3.sync_wake(Some(now), Some(due), tx);
    }
    (due_now, detached)
}

#[inline(never)]
pub(super) fn poll(s: &mut dyn DisclosureOps, now: f64, tx: &mut Tx) -> bool {
    let (due_now, detached) = poll_inspect(s.expanded(), s.active_session_id(), s.ends(), now, tx);
    if !due_now && detached.is_empty() {
        return false;
    }
    if due_now {
        let effects = s.expanded_mut().step("", Event::Tick { now });
        apply_effects(s, Some(tx), Some(now), effects);
    }
    for key in detached {
        let effects = s.expanded_mut().step(&key, Event::SettleTail { now });
        apply_effects(s, Some(tx), Some(now), effects);
    }
    s.expanded().sync_wake(Some(now), tx);
    true
}
