//! Pinch to zoom (Settings › Preferences, Desktop's `pinchZoom` and `window/zoom-machine.ts`).
//! With it on, a trackpad pinch or Ctrl + mouse wheel zooms the window between 20% and 1000%:
//! - A continuous pinch (or pixel-precise Ctrl + scroll) gathers deltas until they pass 20 px,
//!   then follows from where the zoom stood by 0.2 for each 20 px, and 160 ms without a delta ends
//!   the gesture.
//! - A line-delta Ctrl + mouse wheel (`MagnifyEvent::ticks`) scales immediately by
//!   `NOTCH_STEP^ticks` with no deadzone or 160 ms reset.
//!
//! Either zooms the window without saving the level; the zoom keys and Appearance › Zoom step on
//! from wherever it left the zoom, and turning the setting off puts the saved level back. With it
//! off, a pinch or Ctrl + wheel is declined so Ctrl + scroll falls through to normal scrolling.

use rune::{MagnifyEvent, Tx};

use crate::App;

/// Wheel pixels a continuous gesture gathers before it zooms, and per step of [`STEP`].
const THRESHOLD: f32 = 20.0;
const STEP: f32 = 0.2;
/// Zoom multiplier per vertical line-delta Ctrl + wheel notch (`NOTCH_STEP.powf(ticks)`).
/// Finer than Rune's default `1.2` (`110% -> 132%`, coarser than the `100/110/125%` presets) so
/// Ctrl + wheel can stop at intermediate values between presets (e.g. `110% -> 115.5%`) while
/// staying proportional, reciprocal on round-trips, and consistent for fractional hi-res ticks.
const NOTCH_STEP: f32 = 1.05;
/// A continuous gesture ends this long after its last delta.
const END_S: f64 = 0.16;
pub const MIN: f32 = 0.2;
pub const MAX: f32 = 10.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Gesture {
    #[default]
    Idle,
    /// Deltas gathering until they pass the threshold.
    Gathering { total: f32, last: f64 },
    /// Zooming from `start` by what has come since the threshold.
    Pinching { start: f32, total: f32, last: f64 },
}

#[derive(Clone, Copy, Debug)]
enum Event {
    /// Line-delta Ctrl + mouse wheel notches (positive zooms in).
    Notch { zoom: f32, ticks: f32 },
    /// Continuous pinch or pixel-precise Ctrl + scroll in Chromium wheel pixels (positive zooms out).
    Continuous { zoom: f32, delta: f32, now: f64 },
    /// A saved level was applied (zoom keys, Appearance › Zoom, or turning pinch zoom off).
    Leveled,
}

#[derive(Debug, Default)]
pub struct Pinch {
    gesture: Gesture,
    /// The saved level a pinch moved the window off, until a level is set again.
    level: Option<f32>,
}

impl Pinch {
    fn step(&mut self, event: Event) -> Option<f32> {
        match event {
            // Unlike historical `zoom-machine.ts` (which could not tell a notched mouse wheel from
            // a trackpad pinch in DOM `WheelEvent`), line-delta notches skip the 20 px deadzone and
            // 160 ms reset so the first notch and slow notches are never dropped, and avoid
            // scaling Rune's `1.2^ticks - 1` delta by `-200 / zoom` (rune#1779, rune#7734).
            Event::Notch { zoom, ticks } => {
                if !ticks.is_finite() || ticks == 0.0 {
                    return None;
                }
                self.gesture = Gesture::Idle;
                let target = (zoom * NOTCH_STEP.powf(ticks)).clamp(MIN, MAX);
                (target.is_finite() && target != zoom).then_some(target)
            }
            Event::Continuous { zoom, delta, now } => {
                if !delta.is_finite() {
                    return None;
                }
                let active = match self.gesture {
                    Gesture::Gathering { last, .. } | Gesture::Pinching { last, .. }
                        if now - last <= END_S =>
                    {
                        self.gesture
                    }
                    _ => Gesture::Idle,
                };
                match active {
                    Gesture::Idle => {
                        self.gesture = if delta.abs() < THRESHOLD {
                            Gesture::Gathering {
                                total: delta,
                                last: now,
                            }
                        } else {
                            Gesture::Pinching {
                                start: zoom,
                                total: 0.0,
                                last: now,
                            }
                        };
                        None
                    }
                    Gesture::Gathering { total, .. } if delta == 0.0 => {
                        self.gesture = Gesture::Gathering { total, last: now };
                        None
                    }
                    Gesture::Pinching { start, total, .. } if delta == 0.0 => {
                        self.gesture = Gesture::Pinching {
                            start,
                            total,
                            last: now,
                        };
                        None
                    }
                    Gesture::Gathering { total, .. } => {
                        let total = total + delta;
                        // The gesture zooms from the zoom at the moment it crossed the threshold.
                        self.gesture = if total.abs() < THRESHOLD {
                            Gesture::Gathering { total, last: now }
                        } else {
                            Gesture::Pinching {
                                start: zoom,
                                total: 0.0,
                                last: now,
                            }
                        };
                        None
                    }
                    Gesture::Pinching { start, total, .. } => {
                        let total = total + delta;
                        self.gesture = Gesture::Pinching {
                            start,
                            total,
                            last: now,
                        };
                        let target = (start - total / THRESHOLD * STEP).clamp(MIN, MAX);
                        (target.is_finite() && target != zoom).then_some(target)
                    }
                }
            }
            Event::Leveled => {
                self.gesture = Gesture::Idle;
                self.level = None;
                None
            }
        }
    }

    /// A level is set (the zoom keys, Appearance › Zoom): the window is on its saved zoom again.
    pub fn leveled(&mut self) {
        let _ = self.step(Event::Leveled);
    }
}

/// A continuous pinch or pixel-precise Ctrl + scroll as the wheel pixels Desktop's window sees
/// for it, which Chromium divides by the page's zoom. Pixel-precise Ctrl + scroll reaches Rune as
/// `dy / 200` a point (line-delta mouse wheels carry `MagnifyEvent::ticks` and take the notch path
/// instead). macOS reports a pinch itself, which Chromium turns into a Ctrl + wheel of
/// `-100 ln(1 + delta)` (measured on a Mac: Desktop's pinch zooms less the further in it is).
fn wheel_pixels(ev: &MagnifyEvent, zoom: f32) -> f32 {
    let pixels = if cfg!(target_os = "macos") && !ev.wheel {
        -100.0 * (1.0 + ev.delta).max(0.01).ln()
    } else {
        -ev.delta * 200.0
    };
    pixels / zoom
}

impl App {
    /// A pinch or Ctrl + wheel over the window that nothing inside took (the open diagram and
    /// the browser's page take theirs first). Declined when `pinch_zoom` is off so Ctrl + scroll
    /// (e.g. a Ctrl+Opt push-to-talk hotkey) falls through to normal scrolling.
    pub fn pinch(&mut self, ev: MagnifyEvent, tx: &mut Tx) -> bool {
        if !self.settings.pinch_zoom {
            return false;
        }
        let event = match ev.ticks {
            Some(ticks) if ev.wheel => Event::Notch {
                zoom: *self.zoom,
                ticks,
            },
            _ => Event::Continuous {
                zoom: *self.zoom,
                delta: wheel_pixels(&ev, self.effective_zoom()),
                now: tx.clock(),
            },
        };
        if let Some(zoom) = self.gestures.zoom_pinch.step(event) {
            tx.instant();
            self.gestures.zoom_pinch.level.get_or_insert(*self.zoom);
            *self.zoom = zoom;
        }
        true
    }

    /// Settings › Preferences › Pinch to zoom; turning it off puts the saved zoom back.
    pub fn set_pinch_zoom(&mut self, on: bool, tx: &mut Tx) {
        tx.instant();
        self.change_settings(|s| s.pinch_zoom = on);
        if let Some(level) = self.gestures.zoom_pinch.level.filter(|_| !on) {
            *self.zoom = level;
        }
        if !on {
            self.gestures.zoom_pinch.leveled();
        }
    }
}
