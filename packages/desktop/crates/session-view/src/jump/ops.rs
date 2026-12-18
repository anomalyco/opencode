//! Non-generic "Jump to latest" state, layout-fit, and interaction helpers outlined from
//! [`super`].

use rune::Tx;
use rune_knobs::Knobs;

use super::{Align, Ends, Fit, GAP, Look, styles};
use crate::TimelineHost;
use crate::follow::Event;
use crate::knobs::{JUMP_IN, JUMP_OUT, JUMP_PLACE, JUMP_RISE};

/// Dyn-compatible host boundary for non-`El` jump helpers in [`super`].
///
/// Kept in this private submodule (never imported into [`super`]) so generic `El` builders in
/// [`super`] never hit method ambiguity with [`TimelineHost`].
pub(super) trait JumpOps: 'static {
    fn knobs(&self) -> &Knobs;
    fn displayed_session_id(&self) -> Option<&str>;
    fn ends(&self) -> &Ends;
    fn ends_mut(&mut self) -> &mut Ends;
    fn reduced_motion(&self) -> bool;
    fn software_decorative_reduced(&self) -> bool;
    fn clock(&self) -> f64;
    fn lane_align(&self) -> Align;
    fn focus_composer(&mut self, tx: &mut Tx);
}

const _: Option<&dyn JumpOps> = None;

impl<S: TimelineHost> JumpOps for S {
    fn knobs(&self) -> &Knobs {
        <S as TimelineHost>::knobs(self)
    }

    fn displayed_session_id(&self) -> Option<&str> {
        <S as TimelineHost>::displayed_session_id(self)
    }

    fn ends(&self) -> &Ends {
        <S as TimelineHost>::ends(self)
    }

    fn ends_mut(&mut self) -> &mut Ends {
        <S as TimelineHost>::ends_mut(self)
    }

    fn reduced_motion(&self) -> bool {
        <S as TimelineHost>::reduced_motion(self)
    }

    fn software_decorative_reduced(&self) -> bool {
        <S as TimelineHost>::software_decorative_reduced(self)
    }

    fn clock(&self) -> f64 {
        <S as TimelineHost>::clock(self)
    }

    fn lane_align(&self) -> Align {
        <S as TimelineHost>::lane_align(self)
    }

    fn focus_composer(&mut self, tx: &mut Tx) {
        <S as TimelineHost>::focus_composer(self, tx);
    }
}

#[inline(never)]
pub(super) fn settle(s: &dyn JumpOps, tx: &mut Tx) {
    super::settle_held(tx, held(s).as_ref());
}

#[inline(never)]
pub(super) fn held(s: &dyn JumpOps) -> Option<(String, String, f32)> {
    let id = s.displayed_session_id()?;
    let (row, at) = s.ends().place(id)?;
    let mut last = s.ends().held.borrow_mut();
    let at = match last.get(id) {
        Some((r, a)) if *r == row && (a - at).abs() < 1.0 => *a,
        _ => at,
    };
    last.insert(id.to_owned(), (row.clone(), at));
    Some((id.to_owned(), row, at))
}

/// How far below its place the button stands while hidden (`translate-y-1`); none under
/// reduced motion.
#[inline(never)]
pub(super) fn rise(s: &dyn JumpOps) -> f32 {
    if quiet(s) {
        0.0
    } else {
        s.knobs().get(&JUMP_RISE)
    }
}

#[inline(never)]
pub(super) fn quiet(s: &dyn JumpOps) -> bool {
    s.reduced_motion() || s.software_decorative_reduced()
}

/// Moves session `id`'s button to `shown` through its [`Look`], if it's drawn.
#[inline(never)]
pub(super) fn show_look(s: &dyn JumpOps, id: &str, shown: bool) {
    let settle = s.knobs().get(&JUMP_IN).max(s.knobs().get(&JUMP_OUT)) as f64;
    if let Some(look) = s.ends().looks.borrow().get(id) {
        look.show(shown, rise(s), quiet(s), || s.clock(), settle);
    }
}

#[inline(never)]
pub(super) fn on_far(s: &mut dyn JumpOps, id: &str, far: bool) -> bool {
    if let Some(changed) = s.ends().try_set_far_detached(id, far) {
        if changed {
            show_look(s, id, far);
        }
        return changed;
    }
    let (was_at_end, was_far) = (s.ends().at_end(id), s.ends().far(id));
    s.ends_mut().set_far(id, far);
    let shown = s.ends().far(id);
    show_look(s, id, shown);
    shown != was_far || s.ends().at_end(id) != was_at_end
}

#[inline(never)]
pub(super) fn on_at_end(s: &mut dyn JumpOps, id: &str, at: bool) -> bool {
    let moved = s.ends().moves(id, Event::AtEnd(at));
    if moved {
        s.ends_mut().set_at_end(id, at);
    }
    moved
}

pub(super) fn fit(
    pills_key: &str,
    style: styles::JumpStyle,
    required: impl FnOnce(f32, f32) -> f32,
) -> Fit {
    let quant4 = |r: [f32; 4]| (r[2] * 0.25).ceil() * 4.0;
    let pills = rune::memo::layout_with(pills_key, quant4);
    let button = style
        .fixed_width()
        .map(|w| (w * 0.25).ceil() * 4.0)
        .or_else(|| rune::memo::layout_with("jump-latest", quant4));
    let need = pills.zip(button).map(|(p, b)| required(p, b));
    let crowded = rune::memo::layout_with("activity-lane", move |r| {
        need.is_some_and(|w| w > quant4(r))
    });
    match (need, crowded) {
        (Some(_), Some(false)) => Fit::Beside,
        (Some(_), Some(true)) => Fit::Above,
        _ => Fit::Measuring,
    }
}

/// `None` puts the button in the activity row; otherwise centre it at this lift.
#[inline(never)]
pub(super) fn floating_fit(
    s: &dyn JumpOps,
    pills_key: Option<&str>,
    style: styles::JumpStyle,
    lift: f32,
) -> (Option<f32>, Fit) {
    let align = s.lane_align();
    let centre = s.knobs().get(&JUMP_PLACE) as usize == 1 || align == Align::End;
    let room = match pills_key {
        None => Fit::Beside,
        Some(_) if centre && align == Align::Center => Fit::Above,
        Some(key) => fit(key, style, |pills, button| {
            if centre {
                2.0 * (pills + GAP) + button
            } else if align == Align::Center {
                pills + 2.0 * (GAP + button)
            } else {
                pills + GAP + button
            }
        }),
    };
    let offset = if room == Fit::Beside {
        centre.then_some(lift)
    } else {
        Some(lift.max(styles::crowded_lift()))
    };
    (offset, room)
}

#[inline(never)]
pub(super) fn footer(s: &dyn JumpOps, id: &str) -> crate::fold::Footer {
    let ends = s.ends();
    let mut looks = ends.looks.borrow_mut();
    if let Some(look) = looks.get(id) {
        return look.footer.clone();
    }
    looks
        .entry(id.to_owned())
        .or_insert_with(|| Look::new(ends.is_far_untracked(id), rise(s)))
        .footer
        .clone()
}

#[inline(never)]
pub(super) fn press(s: &mut dyn JumpOps, session: &str, target: &str, tx: &mut Tx) {
    // Hidden, or fading out, it does nothing (`inert`, `virtualizer.tsx:1171`).
    if !s.ends().far(session) {
        return;
    }
    // Instant snap under reduced motion (`virtualizer.tsx:1168`); keyboard activation
    // moves focus to the composer before this button becomes inert (`virtualizer.tsx:1171`).
    if s.reduced_motion() {
        s.ends_mut().set_at_end(session, true);
        tx.instant();
        tx.scroll_to_y(target.to_owned(), f32::MAX);
    } else {
        tx.scroll_to_bottom(target.to_owned());
    }
    if tx.by_keys() {
        s.focus_composer(tx);
    }
}
