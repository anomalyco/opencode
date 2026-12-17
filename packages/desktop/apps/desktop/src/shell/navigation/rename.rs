//! A navigation group's inline rename (`Idle -> Arming -> Editing -> Idle`).

use rune::TextEdit;

#[derive(Default)]
pub enum Rename {
    #[default]
    Idle,
    Arming { group: String, field: TextEdit },
    Editing { group: String, field: TextEdit },
}

pub enum RenameEvent<'a> {
    Start { group: &'a str, name: &'a str },
    Focused(bool),
    Done,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RenameEffect {
    None,
    Focus,
}

impl Rename {
    pub fn editing(&self, group: &str) -> Option<&TextEdit> {
        match self {
            Rename::Arming { group: g, field } | Rename::Editing { group: g, field } if g == group => Some(field),
            _ => None,
        }
    }

    pub fn step(&mut self, event: RenameEvent<'_>) -> RenameEffect {
        match (std::mem::take(self), event) {
            (_, RenameEvent::Start { group, name }) => {
                let mut field = TextEdit::new(name);
                field.set_selection(0, field.text.len());
                *self = Rename::Arming { group: group.to_owned(), field };
                RenameEffect::Focus
            }
            (Rename::Arming { group, field }, RenameEvent::Focused(true))
            | (Rename::Editing { group, field }, RenameEvent::Focused(true)) => {
                *self = Rename::Editing { group, field };
                RenameEffect::None
            }
            (Rename::Arming { group, field }, RenameEvent::Focused(false)) => {
                *self = Rename::Arming { group, field };
                RenameEffect::Focus
            }
            (Rename::Editing { .. }, RenameEvent::Focused(false))
            | (_, RenameEvent::Done)
            | (Rename::Idle, RenameEvent::Focused(_)) => RenameEffect::None,
        }
    }
}
