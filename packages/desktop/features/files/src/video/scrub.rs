//! The timeline drag of a video clip: Chromium's range input, as an explicit state machine.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PreviewSeek { Sent(f64), Pending(f64) }

impl PreviewSeek {
    pub fn at(self) -> f64 { match self { Self::Sent(t) | Self::Pending(t) => t } }
}

/// The timeline's drag (Chromium's range input): where it points, where it started (for cancel),
/// and whether the clip played when it started, so it plays on once let go.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Scrub {
    #[default]
    Idle,
    Dragging { preview: PreviewSeek, origin: f64, resume: bool },
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ScrubEvent {
    Down { at: f64, origin: f64, playing: bool },
    Move { at: f64 },
    Frame,
    Up { at: f64, cancelled: bool },
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ScrubEffects { pub(super) pause: bool, pub(super) play: bool, pub(super) seek: Option<f64> }

pub(super) fn step_scrub(state: &mut Scrub, event: ScrubEvent) -> ScrubEffects {
    match (*state, event) {
        (Scrub::Idle, ScrubEvent::Down { at, origin, playing }) => {
            *state = Scrub::Dragging { preview: PreviewSeek::Sent(at), origin, resume: playing };
            ScrubEffects { pause: playing, play: false, seek: Some(at) }
        }
        (Scrub::Dragging { preview, origin, resume }, ScrubEvent::Down { at, .. } | ScrubEvent::Move { at }) => {
            if at != preview.at() {
                *state = Scrub::Dragging { preview: PreviewSeek::Pending(at), origin, resume };
            }
            ScrubEffects::default()
        }
        (Scrub::Dragging { preview: PreviewSeek::Pending(at), origin, resume }, ScrubEvent::Frame) => {
            *state = Scrub::Dragging { preview: PreviewSeek::Sent(at), origin, resume };
            ScrubEffects { pause: false, play: false, seek: Some(at) }
        }
        (Scrub::Dragging { preview, origin, resume }, ScrubEvent::Up { at, cancelled }) => {
            let target = if cancelled { origin } else { at };
            *state = Scrub::Idle;
            let already_sent = matches!(preview, PreviewSeek::Sent(t) if t == target);
            ScrubEffects { pause: false, play: resume, seek: (!already_sent).then_some(target) }
        }
        _ => ScrubEffects::default(),
    }
}
