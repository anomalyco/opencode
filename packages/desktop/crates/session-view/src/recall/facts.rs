//! Direct structural scrollport facts and probe readings for [`Recall`] and [`Marks`].

use super::{Marks, Recall};

/// Direct structural facts of a timeline scrollport, one bit each, written once per build
/// (`timeline::timeline`) and read only by the desktop's opt-in fast-scroll veto probe. They name
/// what the scrollport *has*, never whether a retained fast path would pass: capture-only
/// predicates (painted coverage, emitted instances, effects) are not observable here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollFacts(pub u16);

impl ScrollFacts {
    /// `ScrollSpec { stick_bottom: true }` on the scrollport root.
    pub const STICK_BOTTOM: u16 = 1;
    /// A configured `ScrollFade` (the bottom fade, with or without a header).
    pub const FADE: u16 = 1 << 1;
    /// The identity header: a sticky child under the viewport, with a top fade below it.
    pub const STICKY_HEADER: u16 = 1 << 2;
    /// An `on_scroll_offset` observer on the scrollport root (paging and message nav).
    pub const ROOT_OBSERVER: u16 = 1 << 3;
    /// An `on_visible_rows` observer on the row stack.
    pub const ROWS_OBSERVER: u16 = 1 << 4;
    /// The row stack is built eagerly (`EAGER_ROWS`), not as a virtual list.
    pub const EAGER_LIST: u16 = 1 << 5;
    /// No row list at all (loading, or a partial output preview).
    pub const NO_LIST: u16 = 1 << 6;
    /// A nested scroller inside the scrollport (the partial output preview).
    pub const NESTED_SCROLLER: u16 = 1 << 7;
    /// Older messages still to land above (the `above` spacer is mounted).
    pub const MORE_ABOVE: u16 = 1 << 8;
    /// Stationary session identity header sits over the timeline's top (wide mode, `top > 0.0`).
    pub const IDENTITY_HEADER: u16 = 1 << 9;
    /// `STICK_BOTTOM` is certified by `rune#6503` threshold bounds when detached from bottom.
    pub const CERTIFIED_STICK_BOTTOM: u16 = 1 << 10;
    /// `ROWS_OBSERVER` (`on_visible_rows`) returns `false` and is certified quiet by `rune#6503`.
    pub const CERTIFIED_ROWS_OBSERVER: u16 = 1 << 11;
    /// The timeline mask protects a floating pill lane above the composer.
    pub const ACTIVITY_LANE: u16 = 1 << 12;
    /// `FADE` is certified by `rune#10183` (1D vertical, blur/stop-free, opaque `bg_base`).
    pub const CERTIFIED_FADE: u16 = 1 << 13;
    /// `STICKY_HEADER` (`header-spacer`) is certified by `rune#10166` (`depth == 0`, unclipped).
    pub const CERTIFIED_STICKY_HEADER: u16 = 1 << 14;
    /// Set on every build, so an unbuilt scrollport is never read as "no blockers".
    pub const BUILT: u16 = 1 << 15;

    /// Structural facts of `timeline` / `timeline_with_top`'s scrollport, paired with
    /// `rune#6503` certification bits so `timeline_veto` separates remaining blockers.
    pub fn timeline(
        header: bool,
        sticky_header: bool,
        list: Option<bool>,
        nested: bool,
        more_above: bool,
    ) -> Self {
        let flag = |on: bool, bit: u16| if on { bit } else { 0 };
        let rows = Self::ROWS_OBSERVER | Self::CERTIFIED_ROWS_OBSERVER;
        Self(
            Self::BUILT
                | Self::STICK_BOTTOM
                | Self::CERTIFIED_STICK_BOTTOM
                | flag(header && !sticky_header, Self::IDENTITY_HEADER)
                | flag(sticky_header, Self::STICKY_HEADER)
                | flag(list.is_some(), rows)
                | flag(list == Some(true), Self::EAGER_LIST)
                | flag(list.is_none(), Self::NO_LIST)
                | flag(nested, Self::NESTED_SCROLLER)
                | flag(more_above, Self::MORE_ABOVE),
        )
    }

    #[inline]
    pub const fn has(self, bit: u16) -> bool {
        self.0 & bit != 0
    }
}

/// One opt-in probe reading of a timeline that moved inside its viewport since the last probe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollProbe {
    pub facts: ScrollFacts,
    /// Points the rows moved inside the viewport (positive: content moved down).
    pub moved: f32,
    /// The rows' bottom stands at the viewport's bottom (following the end).
    pub at_bottom: bool,
}

impl Recall {
    /// Opt-in perf probe over this window's drawn timelines: calls `moved` for each one whose
    /// rows moved inside its viewport since the last probe, and returns how many did. Reads only
    /// the rects the frame already wrote (no tree walk); skipped while the map is borrowed.
    pub fn probe_scroll(&self, moved: &mut dyn FnMut(ScrollProbe)) -> u32 {
        let Ok(marks) = self.marks.try_borrow() else {
            return 0;
        };
        let mut n = 0;
        for m in marks.values() {
            if let Some(p) = m.probe_scroll() {
                n += 1;
                moved(p);
            }
        }
        n
    }

    /// Forgets every probe baseline, so the next probe only sets them (a fresh capture interval).
    pub fn reset_scroll_probe(&self) {
        if let Ok(marks) = self.marks.try_borrow() {
            for m in marks.values() {
                m.probe_top.set(f32::NAN);
            }
        }
    }
}

impl Marks {
    /// Does a composer launch cross any floating pills on this scrollport?
    pub(crate) fn has_activity_lane(&self) -> bool {
        self.facts.get().has(ScrollFacts::ACTIVITY_LANE)
    }

    /// Records the scrollport's direct root facts from this build ([`ScrollFacts::timeline`]).
    #[inline]
    pub fn set_scroll_facts(&self, facts: ScrollFacts) {
        self.facts.set(facts);
    }

    /// How far the rows moved inside the viewport since the last probe (at least a quarter
    /// point), advancing the baseline only on the first probe or once movement reaches 0.25 pt
    /// so sub-0.25 pt ease-tail steps accumulate instead of being discarded.
    fn probe_scroll(&self) -> Option<ScrollProbe> {
        let [_, vy, _, vh] = self.view.get();
        let [_, sy, _, sh] = self.stack.get();
        if vh <= 0.0 || sh <= 0.0 {
            self.probe_top.set(f32::NAN);
            return None;
        }
        let top = sy - vy;
        let prev = self.probe_top.get();
        if prev.is_nan() {
            self.probe_top.set(top);
            return None;
        }
        let moved = top - prev;
        if moved.is_nan() || moved.abs() < 0.25 {
            return None;
        }
        self.probe_top.set(top);
        Some(ScrollProbe {
            facts: self.facts.get(),
            moved,
            at_bottom: sy + sh <= vy + vh + 0.5,
        })
    }
}
