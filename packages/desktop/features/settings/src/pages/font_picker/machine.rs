//! Explicit state machine for Settings › Appearance's searchable font combo pickers.

/// Which font field in Settings › Appearance owns the active dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontKind {
    Ui,
    Code,
    Terminal,
}

impl FontKind {
    /// Element key of the inline `TextInput` (used as the popover anchor).
    pub const fn key(self) -> &'static str {
        match self {
            Self::Ui => "settings-ui-font-input",
            Self::Code => "settings-code-font-input",
            Self::Terminal => "settings-terminal-font-input",
        }
    }

    /// Element key of the trailing chevron button inside the field.
    pub const fn toggle_key(self) -> &'static str {
        match self {
            Self::Ui => "settings-ui-font-toggle",
            Self::Code => "settings-code-font-toggle",
            Self::Terminal => "settings-terminal-font-toggle",
        }
    }

    /// Element key prefix for rows inside the open dropdown list.
    pub const fn option_prefix(self) -> &'static str {
        match self {
            Self::Ui => "settings-ui-font-opt-",
            Self::Code => "settings-code-font-opt-",
            Self::Terminal => "settings-terminal-font-opt-",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDir {
    Next,
    Prev,
    PageDown(usize),
    PageUp(usize),
    First,
    Last,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Closed,
    Open {
        kind: FontKind,
        /// False when opened by click/chevron so all installed fonts stay visible; becomes true
        /// as soon as the user edits the input to filter.
        filter_active: bool,
        /// Highlighted option ID, or `None` for the first matching option.
        active_id: Option<String>,
    },
}

pub enum Event {
    Opened {
        kind: FontKind,
        current_id: String,
        focus_input: bool,
    },
    Edited {
        kind: FontKind,
    },
    KeyboardNav {
        direction: NavDir,
        filtered_ids: Vec<&'static str>,
    },
    PointerMoved {
        id: String,
    },
    Committed {
        kind: FontKind,
        id: String,
    },
    Closed {
        restore_focus: bool,
    },
    Disposed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    FocusInput(FontKind),
    ScrollIntoView { kind: FontKind, id: String },
    SelectFont { kind: FontKind, id: String },
    OverlayOpened,
    OverlayClosed,
}

impl State {
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Open { .. })
    }

    pub fn is_open_for(&self, kind: FontKind) -> bool {
        matches!(self, Self::Open { kind: open_kind, .. } if *open_kind == kind)
    }

    pub fn open_kind(&self) -> Option<FontKind> {
        match self {
            Self::Open { kind, .. } => Some(*kind),
            Self::Closed => None,
        }
    }

    pub fn filter_active(&self) -> bool {
        matches!(self, Self::Open { filter_active: true, .. })
    }

    pub fn active_id(&self) -> Option<&str> {
        match self {
            Self::Open { active_id, .. } => active_id.as_deref(),
            Self::Closed => None,
        }
    }

    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Opened { kind, current_id, focus_input } => {
                let was_open = self.is_open();
                let active_id = (!current_id.is_empty()).then(|| current_id.clone());
                *self = Self::Open { kind, filter_active: false, active_id };
                let mut eff = Vec::new();
                if !was_open {
                    eff.push(Effect::OverlayOpened);
                }
                if focus_input {
                    eff.push(Effect::FocusInput(kind));
                }
                if !current_id.is_empty() {
                    eff.push(Effect::ScrollIntoView { kind, id: current_id });
                }
                eff
            }
            Event::Edited { kind } => {
                let was_open = self.is_open();
                *self = Self::Open { kind, filter_active: true, active_id: None };
                if was_open {
                    Vec::new()
                } else {
                    vec![Effect::OverlayOpened]
                }
            }
            Event::KeyboardNav { direction, filtered_ids } => {
                let Self::Open { kind, active_id, .. } = self else {
                    return Vec::new();
                };
                if filtered_ids.is_empty() {
                    return Vec::new();
                }
                let next = resolve_nav(direction, active_id.as_deref(), &filtered_ids);
                *active_id = Some(next.to_owned());
                vec![Effect::ScrollIntoView { kind: *kind, id: next.to_owned() }]
            }
            Event::PointerMoved { id } => {
                if let Self::Open { active_id, .. } = self {
                    *active_id = Some(id);
                }
                Vec::new()
            }
            Event::Committed { kind, id } => {
                let was_open = self.is_open();
                *self = Self::Closed;
                let mut eff = vec![Effect::SelectFont { kind, id }];
                if was_open {
                    eff.push(Effect::OverlayClosed);
                    eff.push(Effect::FocusInput(kind));
                }
                eff
            }
            Event::Closed { restore_focus } => {
                let Self::Open { kind, .. } = *self else {
                    return Vec::new();
                };
                *self = Self::Closed;
                let mut eff = vec![Effect::OverlayClosed];
                if restore_focus {
                    eff.push(Effect::FocusInput(kind));
                }
                eff
            }
            Event::Disposed => {
                if !self.is_open() {
                    return Vec::new();
                }
                *self = Self::Closed;
                vec![Effect::OverlayClosed]
            }
        }
    }
}

fn resolve_nav(dir: NavDir, active_id: Option<&str>, ids: &[&'static str]) -> &'static str {
    let len = ids.len();
    let idx = active_id.and_then(|cur| ids.iter().position(|id| *id == cur));
    match dir {
        NavDir::First => ids[0],
        NavDir::Last => ids[len - 1],
        NavDir::Next => match idx {
            None => ids[0],
            Some(i) => ids[(i + 1) % len],
        },
        NavDir::Prev => match idx {
            None => ids[len - 1],
            Some(i) => ids[(i + len - 1) % len],
        },
        NavDir::PageDown(step) => match idx {
            None => 0,
            Some(i) => (i + step).min(len - 1),
        }
        .pipe(|n| ids[n]),
        NavDir::PageUp(step) => match idx {
            None => len - 1,
            Some(i) => i.saturating_sub(step),
        }
        .pipe(|n| ids[n]),
    }
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}

impl Pipe for usize {}
