//! The theme picker's explicit state machine: open/closed, keyboard and pointer navigation,
//! and the hover warmup and settle timers (`packages/app/src/settings/appearance/theme-picker-machine.ts`).

use std::cell::Cell;

use rune::TextEdit;

/// `HOVER_WARMUP_MS = 180` (`theme-picker-machine.ts:1`).
const HOVER_WARMUP_SECS: f64 = 0.180;
/// `HOVER_SETTLE_MS = 35` (`theme-picker-machine.ts:3`).
const HOVER_SETTLE_SECS: f64 = 0.035;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavSource {
    Init,
    Keyboard,
    Pointer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDir {
    Next,
    Prev,
    First,
    Last,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Preview {
    #[default]
    Idle,
    Warming { id: String, attempt: u64, due: f64 },
    Active { id: String, settling: Option<(String, u64, f64)> },
}

impl Preview {
    pub(super) fn next_due(&self) -> Option<f64> {
        match self {
            Self::Idle => None,
            Self::Warming { due, .. } => Some(*due),
            Self::Active { settling, .. } => settling.as_ref().map(|(_, _, due)| *due),
        }
    }
}

/// Explicit state machine matching `ThemePickerState` (`theme-picker-machine.ts:16-24`).
#[derive(Default)]
pub enum State {
    #[default]
    Closed,
    /// Deferred `cancel_wake` after `dispose` ran without a `Tx` while a wake was armed.
    Cancelling,
    Open {
        query: TextEdit,
        active_id: String,
        nav_source: NavSource,
        preview: Preview,
        /// Cached keyed-wake deadline (`Cell` avoids bumping `SETTINGS_PAGES` on dedup/re-arm).
        armed_clock: Cell<Option<f64>>,
    },
}

pub enum Event {
    Opened { committed_id: String },
    Closed { restore_focus: bool },
    QueryChanged { filtered_ids: Vec<String> },
    KeyboardNav { direction: NavDir, filtered_ids: Vec<String> },
    PointerMoved { id: String, now: f64 },
    Tick { now: f64 },
    Committed { id: String },
    Disposed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    WakeAt(f64),
    ThemeSelect(String),
    FocusInput,
    FocusTrigger,
    ScrollIntoView(String),
    OverlayOpened,
    OverlayClosed,
}

impl State {
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Open { .. })
    }

    /// Currently previewed theme id, if hover warmup/settle or keyboard nav activated one.
    pub fn preview_id(&self) -> Option<&str> {
        match self {
            Self::Open { preview: Preview::Active { id, .. }, .. } => Some(id.as_str()),
            _ => None,
        }
    }

    pub fn blur(&mut self) {
        if let Self::Open { query, .. } = self {
            query.focused = false;
        }
    }

    pub(crate) fn query_mut(&mut self) -> Option<&mut TextEdit> {
        match self {
            Self::Open { query, .. } => Some(query),
            Self::Closed | Self::Cancelling => None,
        }
    }

    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Opened { committed_id } => {
                let was_open = self.is_open();
                let mut query = TextEdit::new("");
                query.focused = true;
                let scroll = committed_id.clone();
                *self = Self::Open {
                    query,
                    active_id: committed_id,
                    nav_source: NavSource::Init,
                    preview: Preview::Idle,
                    armed_clock: Cell::new(None),
                };
                let mut eff = Vec::new();
                if !was_open {
                    eff.push(Effect::OverlayOpened);
                }
                eff.push(Effect::FocusInput);
                eff.push(Effect::ScrollIntoView(scroll));
                eff
            }
            Event::Committed { id } => {
                let was_open = self.is_open();
                *self = Self::Closed;
                let mut eff = vec![Effect::ThemeSelect(id)];
                if was_open {
                    eff.push(Effect::OverlayClosed);
                    eff.push(Effect::FocusTrigger);
                }
                eff
            }
            Event::Closed { restore_focus } => {
                if !self.is_open() {
                    return Vec::new();
                }
                *self = Self::Closed;
                let mut eff = vec![Effect::OverlayClosed];
                if restore_focus {
                    eff.push(Effect::FocusTrigger);
                }
                eff
            }
            Event::Disposed => match self {
                Self::Open { armed_clock, .. } => {
                    let next = if armed_clock.get().is_some() {
                        Self::Cancelling
                    } else {
                        Self::Closed
                    };
                    *self = next;
                    vec![Effect::OverlayClosed]
                }
                Self::Closed | Self::Cancelling => Vec::new(),
            },
            Event::QueryChanged { filtered_ids } => {
                let Self::Open { active_id, preview, .. } = self else { return Vec::new() };
                if filtered_ids.is_empty() {
                    active_id.clear();
                    *preview = Preview::Idle;
                    return Vec::new();
                }
                if !filtered_ids.iter().any(|x| x == active_id) {
                    *active_id = filtered_ids[0].clone();
                }
                match preview {
                    Preview::Idle => {}
                    Preview::Warming { id, .. } => {
                        if !filtered_ids.iter().any(|x| x == id) {
                            *preview = Preview::Idle;
                        }
                    }
                    Preview::Active { id, settling } => {
                        if !filtered_ids.iter().any(|x| x == id) {
                            *preview = Preview::Active { id: active_id.clone(), settling: None };
                        } else if settling.as_ref().is_some_and(|(sid, _, _)| !filtered_ids.iter().any(|x| x == sid)) {
                            *settling = None;
                        }
                    }
                }
                Vec::new()
            }
            Event::KeyboardNav { direction, filtered_ids } => {
                let Self::Open { active_id, nav_source, preview, .. } = self else { return Vec::new() };
                if filtered_ids.is_empty() {
                    return Vec::new();
                }
                let next_id = resolve_nav(direction, active_id, &filtered_ids);
                *active_id = next_id.clone();
                *nav_source = NavSource::Keyboard;
                *preview = Preview::Active { id: next_id.clone(), settling: None };
                vec![Effect::ScrollIntoView(next_id)]
            }
            Event::PointerMoved { id, now } => {
                let Self::Open { active_id, nav_source, preview, .. } = self else { return Vec::new() };
                *active_id = id.clone();
                *nav_source = NavSource::Pointer;
                match preview {
                    Preview::Idle => {
                        let due = now + HOVER_WARMUP_SECS;
                        *preview = Preview::Warming { id, attempt: 1, due };
                        vec![Effect::WakeAt(due)]
                    }
                    Preview::Warming { id: wid, attempt, due } => {
                        if *wid == id {
                            return Vec::new();
                        }
                        let next_attempt = *attempt + 1;
                        let next_due = now + HOVER_WARMUP_SECS;
                        *wid = id;
                        *attempt = next_attempt;
                        *due = next_due;
                        vec![Effect::WakeAt(next_due)]
                    }
                    Preview::Active { id: aid, settling } => {
                        if settling.as_ref().is_some_and(|(sid, _, _)| *sid == id) {
                            return Vec::new();
                        }
                        if *aid == id {
                            *settling = None;
                            return Vec::new();
                        }
                        let next_attempt = settling.as_ref().map_or(1, |(_, a, _)| a + 1);
                        let next_due = now + HOVER_SETTLE_SECS;
                        *settling = Some((id, next_attempt, next_due));
                        vec![Effect::WakeAt(next_due)]
                    }
                }
            }
            Event::Tick { now } => {
                let Self::Open { preview, .. } = self else { return Vec::new() };
                match preview {
                    Preview::Warming { id, due, .. } if now + 1e-6 >= *due => {
                        let target = id.clone();
                        *preview = Preview::Active { id: target, settling: None };
                        Vec::new()
                    }
                    Preview::Active { id, settling } => {
                        if let Some((sid, _, due)) = settling.as_ref()
                            && now + 1e-6 >= *due
                        {
                            *id = sid.clone();
                            *settling = None;
                            return Vec::new();
                        }
                        preview.next_due().map(Effect::WakeAt).into_iter().collect()
                    }
                    _ => preview.next_due().map(Effect::WakeAt).into_iter().collect(),
                }
            }
        }
    }
}

fn resolve_nav(dir: NavDir, active_id: &str, ids: &[String]) -> String {
    let len = ids.len();
    match dir {
        NavDir::First => ids[0].clone(),
        NavDir::Last => ids[len - 1].clone(),
        NavDir::Next | NavDir::Prev => {
            let idx = ids.iter().position(|x| x == active_id);
            match idx {
                None => if dir == NavDir::Next { ids[0].clone() } else { ids[len - 1].clone() },
                Some(i) => {
                    let next = if dir == NavDir::Next { (i + 1) % len } else { (i + len - 1) % len };
                    ids[next].clone()
                }
            }
        }
    }
}
