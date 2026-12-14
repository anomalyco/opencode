//! The document's [`Content`] state machine and its selected-line range.

use rune_kit::line_selection::Lines;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileLineSelection {
    /// 1-based start line.
    pub start: u32,
    /// 1-based end line.
    pub end: u32,
}

impl From<Lines<u32>> for FileLineSelection {
    fn from(l: Lines<u32>) -> Self { Self { start: l.start, end: l.end } }
}

impl From<FileLineSelection> for Lines<u32> {
    fn from(s: FileLineSelection) -> Self { Self { start: s.start, end: s.end } }
}

/// What the document holds: Desktop's `packages/app/src/workspaces/files/content-machine.ts`
/// `FileEntryState` (`loading`, `ready` as text or binary, `missing`, `error`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Content {
    #[default]
    Loading,
    Text { size: usize },
    Binary { size: usize },
    Missing,
    /// Its read failed (not a missing file): headline and detail shown in the view.
    Failed { what: String, why: String },
}

/// Events driving a document's [`Content`] state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentEvent {
    LoadedText { size: usize },
    LoadedBinary { size: usize },
    Missing,
    Failed { what: String, why: String },
}

/// Effects returned by [`Content::step`] for [`super::CodeDocState`] to apply to its text buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentEffect {
    KeepText,
    ClearText,
}

impl Content {
    pub fn step(&mut self, event: ContentEvent) -> ContentEffect {
        let (next, effect) = match event {
            ContentEvent::LoadedText { size } => (Self::Text { size }, ContentEffect::KeepText),
            ContentEvent::LoadedBinary { size } => (Self::Binary { size }, ContentEffect::ClearText),
            ContentEvent::Missing => (Self::Missing, ContentEffect::ClearText),
            ContentEvent::Failed { what, why } => (Self::Failed { what, why }, ContentEffect::ClearText),
        };
        *self = next;
        effect
    }

    pub fn is_loading(&self) -> bool { matches!(self, Self::Loading) }
    pub fn is_text(&self) -> bool { matches!(self, Self::Text { .. }) }
    pub fn is_binary(&self) -> bool { matches!(self, Self::Binary { .. }) }
    pub fn is_missing(&self) -> bool { matches!(self, Self::Missing) }
    pub fn is_failed(&self) -> bool { matches!(self, Self::Failed { .. }) }
    pub fn has_content(&self) -> bool { matches!(self, Self::Text { .. } | Self::Binary { .. }) }

    /// The loaded file's size in bytes (0 while loading, missing, or failed).
    pub fn size_bytes(&self) -> usize {
        match self {
            Self::Text { size } | Self::Binary { size } => *size,
            Self::Loading | Self::Missing | Self::Failed { .. } => 0,
        }
    }
}

impl FileLineSelection {
    pub fn ordered(self) -> (u32, u32) {
        (self.start.min(self.end), self.start.max(self.end))
    }

    pub fn contains(self, line: u32) -> bool {
        let (a, b) = self.ordered();
        (a..=b).contains(&line)
    }
}
