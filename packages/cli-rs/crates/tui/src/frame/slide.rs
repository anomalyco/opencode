//! The floating sidebar slides in from its edge and back out (`drawer-slide`, with `quiet-chrome`): in a handful of
//! steps on the app's animation clock, easing out, and only where frames reach the terminal whole.

use std::time::Instant;

use crate::prelude::*;

/// A whole slide, from the edge to the panel's place.
pub const DURATION: Duration = Duration::from_millis(96);
/// The positions a whole slide steps through after its start.
pub const STEPS: u32 = 4;

/// A panel on its way in (`to` 1) or out (`to` 0), measured in how open it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slide {
    from: f64,
    to: f64,
    start: Instant,
    length: Duration,
}

impl Slide {
    /// A slide from `from` to `to` starting `now`; part of the way takes that part of [`DURATION`].
    pub fn new(now: Instant, from: f64, to: f64) -> Self {
        Self { from, to, start: now, length: DURATION.mul_f64((to - from).abs().min(1.0)) }
    }

    /// How open the panel is at `now`: 0 at its edge, out of sight, and 1 in its place. It moves in [`STEPS`]
    /// steps over the slide, easing out, and starts where it was.
    pub fn openness(&self, now: Instant) -> f64 {
        if self.done(now) {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(self.start).as_secs_f64() / self.length.as_secs_f64();
        let step = (elapsed * f64::from(STEPS)).ceil() / f64::from(STEPS);
        self.from + (self.to - self.from) * (1.0 - (1.0 - step).powi(3))
    }

    pub fn done(&self, now: Instant) -> bool {
        now >= self.start + self.length
    }

    /// Where the slide ends: 1 in, 0 out.
    pub fn target(&self) -> f64 {
        self.to
    }

    /// The slide turned toward `to` from wherever the panel is `now`.
    pub fn toward(&self, now: Instant, to: f64) -> Self {
        Self::new(now, self.openness(now), to)
    }
}

/// The cells a panel `width` wide stands off its place, toward its edge, at `openness`.
pub fn offset(width: u16, openness: f64) -> u16 {
    ((1.0 - openness.clamp(0.0, 1.0)) * f64::from(width)).round() as u16
}

/// Whether a floating panel slides: `quiet-chrome` and `drawer-slide` are on, motion runs, and the terminal
/// shows frames whole. A multiplexer or a remote link can tear a frame, and without synchronized output any terminal
/// can; there the panel appears at once.
pub(crate) fn slides(tui: &Tui) -> bool {
    tui.settings.experiment("quiet-chrome")
        && tui.settings.experiment("drawer-slide")
        && opencode_ui::motion::enabled(tui.config().info.animations)
        && (tui.frame.atomic_frames.get() || atomic(&tui.app))
}

/// Whether the terminal presents each frame whole: it has synchronized output, locally, outside a multiplexer.
fn atomic(app: &App) -> bool {
    use opentui::native::{CapabilityFlags, Multiplexer};
    app.session().capabilities().is_ok_and(|capabilities| {
        capabilities.flags.contains(CapabilityFlags::SYNC)
            && !capabilities.flags.contains(CapabilityFlags::REMOTE)
            && capabilities.multiplexer == Multiplexer::None
    })
}

/// A panel's slide while one runs.
#[derive(Default)]
pub(crate) struct Slider {
    slide: Cell<Option<Slide>>,
    running: Cell<bool>,
}

impl Slider {
    pub(crate) fn current(&self) -> Option<Slide> {
        self.slide.get()
    }

    /// Ends any slide where it is; the caller puts the panel in place.
    pub(crate) fn stop(&self) {
        self.slide.set(None);
    }

    /// Runs `slide` on the app's animation clock: `apply` takes the panel's openness at once and on each frame, and
    /// `landed` where it ended. A slide set while one runs takes over from it.
    pub(crate) fn run(
        self: &Rc<Self>,
        tui: &Tui,
        slide: Slide,
        apply: impl Fn(&Tui, f64) + 'static,
        landed: impl Fn(&Tui, f64) + 'static,
    ) {
        self.slide.set(Some(slide));
        apply(tui, slide.openness(tui.app.now()));
        tui.app.request_redraw();
        if self.running.replace(true) {
            return;
        }
        let (slider, weak) = (self.clone(), tui.weak());
        tui.app.animate(move |_, _| {
            let (Some(tui), Some(slide)) = (weak.upgrade(), slider.slide.get()) else {
                slider.running.set(false);
                return false;
            };
            let now = tui.app.now();
            apply(&tui, slide.openness(now));
            if !slide.done(now) {
                return true;
            }
            slider.slide.set(None);
            slider.running.set(false);
            landed(&tui, slide.target());
            false
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slide_moves_one_way_and_lands_in_time_at_every_width() {
        let start = Instant::now();
        for width in 1..=120 {
            for (from, to) in [(0.0, 1.0), (1.0, 0.0)] {
                let slide = Slide::new(start, from, to);
                let at = |ms: u64| offset(width, slide.openness(start + Duration::from_millis(ms)));
                let offsets: Vec<u16> = (0..=200).map(at).collect();
                let toward = |pair: &[u16]| if to > from { pair[0] >= pair[1] } else { pair[0] <= pair[1] };
                assert!(offsets.windows(2).all(toward), "{width} {from}->{to}: {offsets:?}");
                assert_eq!(offsets[0], offset(width, from), "{width}: starts at its edge or place");
                assert_eq!(at(DURATION.as_millis() as u64), offset(width, to), "{width}: lands in time");
                assert!(slide.done(start + DURATION));
            }
        }
    }
}
