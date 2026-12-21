//! Pure state machine (`Capture`, `Event`, `Effect`) for Settings › Shortcuts capture, inline
//! conflict confirmation, and key-search filtering (`keybinds/machine.ts`).

use std::borrow::Cow;

use opencode_ui::keymap::sequence;
use rune::{Chord, ChordMod, KeySequence, TextEdit};

use super::cache::InstanceId;
use super::conflicts::{ConflictCheck, ConflictTarget};
use super::LEADER_KEY_ID;

/// Whether `chord` carries a shortcut modifier suitable for a terminal leader prefix.
/// Disallows bare and Shift-only keys so normal terminal typing can never be locked out.
pub(super) fn has_leader_modifier(chord: Chord) -> bool {
    chord.has(ChordMod::Primary)
        || chord.has(ChordMod::Ctrl)
        || chord.has(ChordMod::Alt)
        || chord.has(ChordMod::Super)
        || chord.has(ChordMod::Hyper)
}

pub(super) fn capture_button_key(id: &str) -> Cow<'static, str> {
    if id == LEADER_KEY_ID {
        Cow::Borrowed("shortcut-button-terminal-leader-key")
    } else {
        Cow::Owned(format!("shortcut-button-{id}"))
    }
}

#[derive(Default)]
pub struct State {
    pub filter: TextEdit,
    pub capture: Capture,
    pub(super) instance_id: InstanceId,
}

/// Recording a shortcut (`KeybindCaptureState`), resolving a replaceable conflict inline, or
/// recording keys to filter the shortcuts list (`opencode#63521`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Capture {
    #[default]
    Idle,
    /// Idle, and this command's row was just saved: it offers + to add a key (`idle.recent`).
    Saved(String),
    /// The next key becomes command `id`'s shortcut, added to `prefix` (from +).
    Recording { id: String, prefix: Vec<Chord> },
    /// Inline conflict confirmation for command `id` binding `strokes`. Every entry in `conflicts`
    /// is a listed command whose clashing alternative(s) will be removed on Replace; cancelling
    /// restores `Recording` with `previous_prefix`.
    Conflict {
        id: String,
        strokes: Vec<Chord>,
        conflicts: Vec<ConflictTarget>,
        previous_prefix: Vec<Chord>,
    },
    /// Read-only key-search capture: pressed chords filter the shortcuts list without rebinding.
    SearchRecord { strokes: Vec<Chord> },
}

/// What happens to a recording (`KeybindCaptureEvent`); the driver classifies a pressed key.
pub enum Event {
    Toggled(String),
    Extended { id: String, chord: Vec<Chord> },
    SearchToggled,
    SearchCleared,
    Cancelled,
    ConfirmReplace,
    Unbind(String),
    ResetOne(String),
    Reset,
    Escape,
    Backspace,
    Stroke { chord: Chord, conflicts: ConflictCheck },
}

/// What a transition asks of the page (`KeybindCaptureEffect`).
pub enum Effect {
    Bind { id: String, spec: String },
    Replace { id: String, spec: String, conflicts: Vec<ConflictTarget> },
    ResetOne(String),
    Reset,
    ConflictToast { keys: String, titles: Vec<String> },
    SetFilter(String),
    Focus { key: String, ring: bool },
}

impl Capture {
    pub fn recording(&self) -> Option<&str> {
        match self {
            Self::Recording { id, .. } => Some(id),
            _ => None,
        }
    }

    pub fn is_capturing(&self) -> bool {
        matches!(self, Self::Recording { .. } | Self::SearchRecord { .. })
    }

    pub fn is_conflicting(&self) -> bool {
        matches!(self, Self::Conflict { .. })
    }

    pub(super) fn conflict(&self) -> Option<(&str, &[Chord], &[ConflictTarget])> {
        match self {
            Self::Conflict { id, strokes, conflicts, .. } => Some((id, strokes, conflicts)),
            _ => None,
        }
    }

    pub fn search_strokes(&self) -> Option<&[Chord]> {
        match self {
            Self::SearchRecord { strokes } => Some(strokes),
            _ => None,
        }
    }

    pub(super) fn prefix(&self) -> &[Chord] {
        match self {
            Self::Recording { prefix, .. } => prefix,
            _ => &[],
        }
    }

    fn search_seed(&self) -> Vec<Effect> {
        match self {
            Self::SearchRecord { strokes } if !strokes.is_empty() => {
                vec![Effect::SetFilter(sequence::label(strokes))]
            }
            _ => Vec::new(),
        }
    }

    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Unbind(id) => {
                *self = Self::Idle;
                vec![Effect::Bind { id, spec: "none".into() }]
            }
            Event::ResetOne(id) => {
                *self = Self::Idle;
                vec![Effect::ResetOne(id)]
            }
            Event::Reset => {
                *self = Self::Idle;
                vec![Effect::Reset]
            }
            Event::ConfirmReplace => match std::mem::take(self) {
                Self::Conflict { id, strokes, conflicts, .. } => {
                    let Ok(seq) = KeySequence::from_chords(strokes) else { return Vec::new() };
                    let key = capture_button_key(&id).into_owned();
                    *self = Self::Saved(id.clone());
                    vec![
                        Effect::Replace { id, spec: seq.to_string(), conflicts },
                        Effect::Focus { key, ring: false },
                    ]
                }
                other => {
                    *self = other;
                    Vec::new()
                }
            },
            Event::Toggled(id) => match self {
                Self::Recording { id: now, .. } if *now == id => {
                    *self = Self::Idle;
                    Vec::new()
                }
                _ => {
                    let effects = self.search_seed();
                    *self = Self::Recording { id, prefix: Vec::new() };
                    effects
                }
            },
            Event::Extended { id, chord } => {
                let effects = self.search_seed();
                *self = Self::Recording { id, prefix: chord };
                effects
            }
            Event::SearchToggled => match self {
                Self::SearchRecord { .. } => {
                    let effects = self.search_seed();
                    *self = Self::Idle;
                    effects
                }
                _ => {
                    *self = Self::SearchRecord { strokes: Vec::new() };
                    vec![Effect::SetFilter(String::new())]
                }
            },
            Event::SearchCleared => {
                if let Self::SearchRecord { strokes } = self {
                    strokes.clear();
                }
                Vec::new()
            }
            Event::Escape => match std::mem::take(self) {
                // Cancel the conflict bar and resume recording with the previous prefix.
                Self::Conflict { id, previous_prefix, .. } => {
                    let key = capture_button_key(&id).into_owned();
                    *self = Self::Recording { id, prefix: previous_prefix };
                    vec![Effect::Focus { key, ring: false }]
                }
                prev @ Self::SearchRecord { .. } => prev.search_seed(),
                Self::Recording { .. } => Vec::new(),
                other => {
                    *self = other;
                    Vec::new()
                }
            },
            Event::Cancelled => {
                if self.is_capturing() || self.is_conflicting() {
                    *self = Self::Idle;
                }
                Vec::new()
            }
            Event::Backspace => match self {
                Self::Recording { id, prefix } => {
                    if prefix.pop().is_none() {
                        let id = std::mem::take(id);
                        *self = Self::Idle;
                        return vec![Effect::Bind { id, spec: "none".into() }];
                    }
                    Vec::new()
                }
                Self::SearchRecord { strokes } => {
                    strokes.clear();
                    Vec::new()
                }
                Self::Idle | Self::Saved(_) | Self::Conflict { .. } => Vec::new(),
            },
            Event::Stroke { chord, conflicts } => self.step_stroke(chord, conflicts),
        }
    }

    fn step_stroke(&mut self, chord: Chord, conflicts: ConflictCheck) -> Vec<Effect> {
        match self {
            Self::Recording { id, prefix } => {
                if id.as_str() == LEADER_KEY_ID {
                    if !has_leader_modifier(chord) {
                        return Vec::new();
                    }
                    let id = std::mem::take(id);
                    *self = Self::Idle;
                    return vec![Effect::Bind { id, spec: chord.to_string() }];
                }
                let mut strokes = prefix.clone();
                strokes.push(chord);
                match conflicts {
                    ConflictCheck::Blocked(titles) => {
                        vec![Effect::ConflictToast { keys: sequence::label(&strokes), titles }]
                    }
                    ConflictCheck::Replaceable(targets) => {
                        let id = std::mem::take(id);
                        let previous_prefix = std::mem::take(prefix);
                        let key = format!("shortcut-replace-{id}");
                        *self = Self::Conflict { id, strokes, conflicts: targets, previous_prefix };
                        vec![Effect::Focus { key, ring: true }]
                    }
                    ConflictCheck::None => {
                        let Ok(seq) = KeySequence::from_chords(strokes) else { return Vec::new() };
                        let id = std::mem::take(id);
                        *self = Self::Saved(id.clone());
                        vec![Effect::Bind { id, spec: seq.to_string() }]
                    }
                }
            }
            Self::SearchRecord { strokes } => {
                if strokes.len() >= sequence::MAX_STROKES {
                    strokes.clear();
                }
                strokes.push(chord);
                Vec::new()
            }
            Self::Idle | Self::Saved(_) | Self::Conflict { .. } => Vec::new(),
        }
    }
}
