//! The composer's quote-comment editor as Desktop runs it: which quote's editor is open and its
//! send (`transitionQuoteComment`, `packages/app/src/composer/quote-comment-machine.ts`), and the
//! compact comment field's own keys, held modifier and `@` file list
//! (`transitionLineCommentEditor`, `packages/ui/src/data-display/line-comment/machine.ts`).

use rune::TextEdit;
use rune::machine::{Attempt, Effects, Seq};

pub use opencode_ui::compact_comment::{
    Config, Field, FieldEffect, FieldEvent, FieldKey, MENTION_LIMIT, MENTION_TIMEOUT, Mention, Token, field_step,
    token,
};

pub use super::editor::slash::SlashState;
use super::editor::slash::{self, SlashEvent};
use super::Pending;

/// Where the editor stands when it replaced the Quote toolbar: the quoted text's line boxes,
/// relative to the first text they cover (`ComposerQuoteAnchor`), so it follows its source.
#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    pub bounds: Bounds,
    /// The first selected text's key path.
    pub path: String,
    /// The quoted lines' boxes, each `[x, y, w, h]` from `path`'s top left.
    pub rects: Vec<[f32; 4]>,
    pub short: bool,
    pub backward: bool,
}

/// What the editor stays inside, beside its source (`quotePosition`'s `bounds`).
#[derive(Clone, Debug, PartialEq)]
pub enum Bounds {
    /// This session's timeline, under its header and over the composer; the editor goes out
    /// of sight with the text.
    Timeline(String),
    /// The element with this key, whole (a terminal's pane: official `packages/gui-plugins/src/
    /// terminal/quote-machine.ts` `quotePosition`): the editor is pinned to its bottom edge
    /// where neither side fits, and stands at the composer once its source no longer holds.
    Element(String),
}

/// What an open editor holds: its quote, the draft (the saved comment until edited), where it
/// came from, and the field's own state.
#[derive(Clone, Debug)]
pub struct Editing {
    pub key: u64,
    pub draft: TextEdit,
    pub anchor: Option<Anchor>,
    pub field: Field,
}

/// `QuoteCommentState`.
#[derive(Clone, Debug, Default)]
pub enum Comment {
    #[default]
    Closed,
    Open { key: u64, draft: TextEdit, anchor: Option<Anchor>, field: Field, slash: SlashState },
    /// A direct send of the draft is in flight: the field is read-only and chip toggles do
    /// nothing until the send's result comes back (`SendResult`) for `prompt`, the id it went
    /// out under. Once handed to the host, `item` holds the quote outside `Quotes::items` so
    /// other sessions cannot display, remove, or persist it.
    Sending {
        key: u64,
        attempt: Attempt,
        draft: TextEdit,
        anchor: Option<Anchor>,
        field: Field,
        prompt: Option<String>,
        session: Option<String>,
        server: Option<String>,
        detached: bool,
        item: Option<Box<Pending>>,
    },
    /// The send didn't go: the draft stays, with an alert until the next edit.
    Failed { key: u64, draft: TextEdit, anchor: Option<Anchor>, field: Field, slash: SlashState },
}

pub enum Event {
    /// A quote's editor opens: from its chip (no anchor), or in place of the toolbar.
    Opened { key: u64, saved: String, anchor: Option<Anchor> },
    Closed,
    /// The draft changed (`draft.changed`).
    Edited,
    /// The draft goes out with the prompt (`send.requested`).
    SendRequested { session: Option<String>, server: Option<String> },
    /// The send went out under prompt id `prompt`; its result settles it.
    SendOut { attempt: Attempt, prompt: String },
    SendSettled { attempt: Attempt, sent: bool },
    /// The quotes still in the composer (`retained`).
    Retained(Vec<u64>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Send the prompt with this quote's comment (`send.run`).
    Send { attempt: Attempt, key: u64, comment: String },
}

impl Comment {
    pub fn key(&self) -> Option<u64> {
        match self {
            Comment::Closed => None,
            Comment::Open { key, .. } | Comment::Sending { key, .. } | Comment::Failed { key, .. } => Some(*key),
        }
    }

    pub fn draft(&self) -> Option<&TextEdit> {
        match self {
            Comment::Closed => None,
            Comment::Open { draft, .. } | Comment::Sending { draft, .. } | Comment::Failed { draft, .. } => Some(draft),
        }
    }

    pub fn draft_mut(&mut self) -> Option<&mut TextEdit> {
        match self {
            Comment::Closed => None,
            Comment::Open { draft, .. } | Comment::Sending { draft, .. } | Comment::Failed { draft, .. } => Some(draft),
        }
    }

    pub fn anchor(&self) -> Option<&Anchor> {
        match self {
            Comment::Closed => None,
            Comment::Open { anchor, .. } | Comment::Sending { anchor, .. } | Comment::Failed { anchor, .. } => anchor.as_ref(),
        }
    }

    pub fn field(&self) -> Option<&Field> {
        match self {
            Comment::Closed => None,
            Comment::Open { field, .. } | Comment::Sending { field, .. } | Comment::Failed { field, .. } => Some(field),
        }
    }

    pub fn field_mut(&mut self) -> Option<&mut Field> {
        match self {
            Comment::Closed => None,
            Comment::Open { field, .. } | Comment::Sending { field, .. } | Comment::Failed { field, .. } => Some(field),
        }
    }

    /// The inline `/` picker: only an editable draft has one, so a send or close drops it.
    pub fn slash(&self) -> Option<&SlashState> {
        match self {
            Comment::Open { slash, .. } | Comment::Failed { slash, .. } => Some(slash),
            Comment::Closed | Comment::Sending { .. } => None,
        }
    }

    pub(crate) fn slash_mut(&mut self) -> Option<&mut SlashState> {
        match self {
            Comment::Open { slash, .. } | Comment::Failed { slash, .. } => Some(slash),
            Comment::Closed | Comment::Sending { .. } => None,
        }
    }

    pub fn sending(&self) -> bool {
        matches!(self, Comment::Sending { .. })
    }

    /// The send in flight: its attempt, and the prompt id it went out under once it did.
    pub fn send(&self) -> Option<(Attempt, Option<&str>)> {
        match self {
            Comment::Sending { attempt, prompt, .. } => Some((*attempt, prompt.as_deref())),
            _ => None,
        }
    }

    /// Owning `(session, server)` recorded when sending started, and whether a tab or server
    /// switch detached the in-flight send from its originating composer.
    pub fn sending_owner(&self) -> Option<(Option<&str>, Option<&str>, bool)> {
        match self {
            Comment::Sending { session, server, detached, .. } => {
                Some((session.as_deref(), server.as_deref(), *detached))
            }
            _ => None,
        }
    }

    pub fn is_detached(&self) -> bool {
        matches!(self, Comment::Sending { detached: true, .. })
    }

    pub fn detach(&mut self) {
        if let Comment::Sending { detached, .. } = self {
            *detached = true;
        }
    }

    /// The in-flight quote held outside `Quotes::items` while `Comment::Sending` is active.
    pub fn sending_item(&self) -> Option<&Pending> {
        match self {
            Comment::Sending { item, .. } => item.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn set_sending_item(&mut self, pending: Pending) {
        if let Comment::Sending { item, .. } = self {
            *item = Some(Box::new(pending));
        }
    }

    pub(crate) fn take_sending_item(&mut self) -> Option<Pending> {
        match self {
            Comment::Sending { item, .. } => item.take().map(|p| *p),
            _ => None,
        }
    }

    pub fn failed(&self) -> bool {
        matches!(self, Comment::Failed { .. })
    }

    fn take(&mut self) -> Option<Editing> {
        match std::mem::take(self) {
            Comment::Closed => None,
            Comment::Open { key, draft, anchor, field, .. }
            | Comment::Sending { key, draft, anchor, field, .. }
            | Comment::Failed { key, draft, anchor, field, .. } => {
                Some(Editing { key, draft, anchor, field })
            }
        }
    }
}

pub fn step(seq: &mut Seq, state: &mut Comment, event: Event) -> Effects<Effect> {
    if let Event::Retained(keys) = &event {
        if state.key().is_some_and(|k| !keys.contains(&k)) {
            *state = Comment::Closed;
        }
        return Effects::none();
    }
    if let Comment::Sending { attempt, prompt, .. } = state {
        if let Event::SendOut { attempt: a, prompt: id } = event {
            if a == *attempt {
                *prompt = Some(id);
            }
            return Effects::none();
        }
        let Event::SendSettled { attempt: a, sent } = event else { return Effects::none() };
        if a != *attempt {
            return Effects::none();
        }
        let Some(e) = state.take() else { return Effects::none() };
        *state = if sent {
            Comment::Closed
        } else {
            Comment::Failed { key: e.key, draft: e.draft, anchor: e.anchor, field: e.field, slash: SlashState::Idle }
        };
        return Effects::none();
    }
    match event {
        Event::Opened { key, saved, anchor } => {
            if state.key() == Some(key) {
                if let Comment::Open { anchor: a, slash: s, .. } | Comment::Failed { anchor: a, slash: s, .. } = state {
                    *a = anchor;
                    slash::step(s, SlashEvent::Reset);
                }
                return Effects::none();
            }
            let mut draft = TextEdit::new(&saved);
            draft.focused = true;
            *state = Comment::Open { key, draft, anchor, field: Field::default(), slash: SlashState::Idle };
            Effects::none()
        }
        Event::Closed => {
            *state = Comment::Closed;
            Effects::none()
        }
        Event::Edited => {
            if state.failed()
                && let Comment::Failed { key, draft, anchor, field, slash } = std::mem::take(state)
            {
                *state = Comment::Open { key, draft, anchor, field, slash };
            }
            Effects::none()
        }
        Event::SendRequested { session, server } => {
            let Some(e) = state.take() else { return Effects::none() };
            let attempt = seq.next();
            let comment = e.draft.text.trim().to_owned();
            let key = e.key;
            *state = Comment::Sending {
                key,
                attempt,
                draft: e.draft,
                anchor: e.anchor,
                field: e.field,
                prompt: None,
                session,
                server,
                detached: false,
                item: None,
            };
            Effects::one(Effect::Send { attempt, key, comment })
        }
        Event::SendOut { .. } | Event::SendSettled { .. } | Event::Retained(_) => Effects::none(),
    }
}
