//! Shared editor access and placement for the command and mention lists.

use std::cell::Ref;
use std::ops::Deref;

use rune::{Cx, TextEdit};

/// A read of either a window field or an editor in a shared store. The
/// borrow guard keeps the latter alive without copying its undo history.
pub enum ComposerEdit<'a> {
    Direct(&'a TextEdit),
    Stored(Ref<'a, TextEdit>),
    /// An empty, unfocused field for a suggestion list whose owner disappeared.
    Detached(Box<TextEdit>),
}

impl Deref for ComposerEdit<'_> {
    type Target = TextEdit;

    /// Borrow the field for the lifetime of this read.
    fn deref(&self) -> &TextEdit {
        match self {
            Self::Direct(edit) => edit,
            Self::Stored(edit) => edit,
            Self::Detached(edit) => edit,
        }
    }
}

/// The owning card and the space its timeline can spare for a popup.
pub struct ComposerPlacement {
    pub anchor: String,
    pub width: f32,
    pub boundary: Option<f32>,
}

impl ComposerPlacement {
    /// Measure the card in window `cx`. An embedded `scope` names a separate
    /// card and timeline; without one the main conversation owns the popup.
    pub fn read<S: 'static>(cx: &Cx<S>, scope: Option<&str>) -> Self {
        let anchor = scope.map_or_else(|| "composer".to_owned(), |key| format!("{key}-composer"));
        let width = cx.layout_with(&anchor, |r| r[2].max(0.0).round().to_bits()).map_or(0.0, f32::from_bits);
        let boundary = match scope {
            None => super::composer_boundary(cx),
            Some(key) => cx.layout_with(&format!("scroll-{key}"), |r| r[3].round().to_bits()).map(f32::from_bits),
        };
        Self { anchor, width, boundary }
    }
}
