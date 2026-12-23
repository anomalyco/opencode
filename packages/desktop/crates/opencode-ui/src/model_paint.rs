//! Paintable drag-to-toggle state machine for model visibility lists
//! (`packages/app/src/providers/models/paint-machine.ts`, `paint.ts`, `opencode#67754`).
//!
//! Pressing a model row with the primary mouse/pen button toggles it immediately and enters
//! `Painting` with that new boolean value; every other model row crossed while dragging receives
//! the same value until release or cancel. Touch taps and keyboard activations stay on their
//! normal click paths.

use std::cell::RefCell;
use std::collections::HashMap;

/// Explicit state of a paintable visibility drag (`ModelPaintState`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Idle,
    Painting { visible: bool, last: String },
    SuppressClick,
}

/// Input event to [`step`] (`ModelPaintEvent`).
pub enum Event<'a> {
    RowPressed { key: &'a str, visible: bool },
    RowEntered { key: &'a str },
    PointerReleased,
    PointerCancelled,
    PointerIgnored,
    ClickConsumed,
    Disposed,
}

/// Output side effect returned by [`step`] (`ModelPaintEffect`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effect {
    pub key: String,
    pub visible: bool,
}

/// Pure transition matching `transitionModelPaint` (`paint-machine.ts:45-78`).
pub fn step(state: &mut State, event: Event<'_>) -> Option<Effect> {
    match event {
        Event::Disposed => {
            *state = State::Idle;
            None
        }
        Event::PointerIgnored | Event::ClickConsumed => {
            if matches!(state, State::SuppressClick) {
                *state = State::Idle;
            }
            None
        }
        Event::RowPressed { key, visible } => {
            if matches!(state, State::Painting { .. }) {
                return None;
            }
            let next = !visible;
            *state = State::Painting { visible: next, last: key.to_owned() };
            Some(Effect { key: key.to_owned(), visible: next })
        }
        Event::PointerCancelled => {
            if matches!(state, State::Painting { .. }) {
                *state = State::Idle;
            }
            None
        }
        Event::PointerReleased => {
            if matches!(state, State::Painting { .. }) {
                *state = State::SuppressClick;
            }
            None
        }
        Event::RowEntered { key } => {
            let State::Painting { visible, last } = state else { return None };
            if last == key {
                return None;
            }
            key.clone_into(last);
            Some(Effect { key: key.to_owned(), visible: *visible })
        }
    }
}

/// Holds the paint machine state plus last-laid-out row rectangles in zoomed view coordinates.
#[derive(Default)]
pub struct PaintTracker {
    pub state: State,
    rects: RefCell<HashMap<String, [f32; 4]>>,
}

impl PaintTracker {
    /// Records row `key`'s laid-out rectangle (`[x, y, w, h]`) without mutating tracked state.
    pub fn record_rect(&self, key: &str, rect: [f32; 4]) {
        let mut rects = self.rects.borrow_mut();
        if let Some(current) = rects.get_mut(key) {
            *current = rect;
        } else {
            rects.insert(key.to_owned(), rect);
        }
    }

    /// Key of the row most recently pressed or entered while drag-painting, if any.
    pub fn active_key(&self) -> Option<&str> {
        match &self.state {
            State::Painting { last, .. } => Some(last.as_str()),
            State::Idle | State::SuppressClick => None,
        }
    }

    /// Prunes cached row rects whose keys fail `keep` (for example, unmounted offscreen,
    /// filtered, or collapsed rows) without mutating tracked state so stale rects never overlap
    /// newly mounted rows during drag-painting.
    pub fn retain_keys(&self, mut keep: impl FnMut(&str) -> bool) {
        let mut rects = self.rects.borrow_mut();
        rects.retain(|k, _| keep(k.as_str()));
        if rects.len().saturating_mul(4) < rects.capacity() && rects.capacity() > 32 {
            let target = rects.len().saturating_mul(2);
            rects.shrink_to(target);
        }
    }

    /// Finds the model key whose laid-out row contains `pt` (in zoomed view coordinates).
    pub fn hit(&self, pt: [f32; 2]) -> Option<String> {
        let [px, py] = pt;
        self.rects.borrow().iter().find_map(|(k, &[x, y, w, h])| {
            (px >= x && px <= x + w && py >= y && py <= y + h).then(|| k.clone())
        })
    }

    /// All rows crossed between samples receive the pressed row's new value. The segment
    /// already tells us which rows we're entering, so unlike single-point hits this doesn't
    /// need to update `last` (or invalidate the tracked settings page on each move).
    pub fn sweep(&self, from: [f32; 2], to: [f32; 2], needs_change: &dyn Fn(&str, bool) -> bool) -> Vec<Effect> {
        let State::Painting { visible, .. } = self.state else { return Vec::new() };
        if from == to {
            return Vec::new();
        }
        self.rects.borrow().iter()
            .filter(|(key, rect)| crosses(from, to, **rect) && needs_change(key, visible))
            .map(|(key, _)| Effect { key: key.clone(), visible })
            .collect()
    }

    /// Whether a drag-paint gesture is currently in progress.
    pub fn painting(&self) -> bool {
        matches!(self.state, State::Painting { .. })
    }

    /// Whether the click following a painted press should be suppressed so rows never double-toggle.
    pub fn suppresses_click(&self) -> bool {
        matches!(self.state, State::Painting { .. } | State::SuppressClick)
    }

    /// Advances the state machine and returns any visibility mutation effect.
    pub fn step(&mut self, event: Event<'_>) -> Option<Effect> {
        step(&mut self.state, event)
    }

    /// Resets active paint state and cached row rects when leaving the list.
    pub fn reset(&mut self) {
        let _ = self.step(Event::Disposed);
        self.rects.borrow_mut().clear();
    }
}

/// Clip the segment to the row's vertical span before checking its horizontal extent.
fn crosses([x0, y0]: [f32; 2], [x1, y1]: [f32; 2], [x, y, w, h]: [f32; 4]) -> bool {
    if y > y0.max(y1) || y + h < y0.min(y1) {
        return false;
    }
    // The preceding event already handled the row containing the segment's start.
    if x0 >= x && x0 <= x + w && y0 >= y && y0 <= y + h {
        return false;
    }
    let at = |edge: f32| x0 + (x1 - x0) * ((edge - y0) / (y1 - y0)).clamp(0.0, 1.0);
    let (a, b) = if y0 == y1 { (x0, x1) } else { (at(y), at(y + h)) };
    a.min(b) <= x + w && a.max(b) >= x
}
