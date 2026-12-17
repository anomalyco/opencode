//! Compact & Send is a choice about the next ordinary prompt, never a picker side effect.
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{CompactionStatus, Message, ModelRef};
use rune::Tracked;

use crate::pickers::PickerHost as _;
use crate::{App, Route, Source};

static CHOICE: opencode_kernel::Slot<Choice> = opencode_kernel::Slot::new();

#[derive(Default)]
enum Choice {
    #[default]
    Automatic,
    Override { switch: u64, enabled: bool },
}

enum Event {
    Toggle(Offer),
    Reset,
}

impl Choice {
    fn step(&mut self, event: Event) {
        *self = match event {
            Event::Toggle(offer) => Self::Override { switch: offer.switch, enabled: !offer.enabled },
            Event::Reset => Self::Automatic,
        };
    }
}

#[derive(Clone, Copy, Hash)]
pub(crate) struct Offer {
    switch: u64,
    pub tokens: u64,
    pub limit: u64,
    pub enabled: bool,
}

/// Both the toolbar and submit path resolve this against the displayed model, including
/// when another client already switched the session and this send needs no model write.
pub(crate) fn offer(s: &App, model: &ModelRef) -> Option<Offer> {
    let Route::Session { id, .. } = Tracked::untracked(&s.route) else { return None };
    if s.busy(id) || s.stopping(id) || s.opening.is_some()
        || s.kernel.slots.untracked(&crate::add_menu::ADD_MENU).shell()
        || Tracked::untracked(&s.composer).text.trim_start().starts_with('/')
        || matches!(*s.source, Source::Live { allow_send: false, .. })
        || Tracked::untracked(&s.inboxes).get(id).is_some_and(|inbox| !inbox.is_empty())
        || Tracked::untracked(&s.unsent).has_unresolved_for_session(id)
        || crate::queue::QueueHost::queue_ops(s).get(id).is_some_and(|q| !matches!(q.state, crate::queue::machine::State::Idle))
    {
        return None;
    }
    let info = s.session_untracked(id)?;
    if info.parent.is_some() || info.has_revert() || info.archived().is_some()
        || !crate::session::meta::flags::compact_on_send(s, &info.directory)
    {
        return None;
    }
    let transcript = Tracked::untracked(&s.transcripts).get(id)?;
    let last = transcript.messages.iter().rev().find(|m| match m {
        Message::Compaction(c) => c.status != CompactionStatus::Failed && s.holds(id, &c.id),
        Message::Assistant(a) => a.completed.is_some() && !a.has_error() && s.holds(id, &a.id),
        _ => false,
    })?;
    let Message::Assistant(a) = last else { return None };
    let from = a.model.as_ref()?;
    if from.provider.is_empty() || from.id.is_empty()
        || (from.provider == model.provider && from.id == model.id)
    {
        return None;
    }
    let tokens = a.tokens()?.context();
    let catalog = s.composer_ext.pickers.catalog_untracked();
    let destination = catalog.models.find_ref(&model.provider, &model.id)?;
    let limit = catalog.limits.get(&destination.key).copied().unwrap_or_default();
    let exceeds = limit > 0 && tokens > limit;
    if (!exceeds && tokens < 25_000) || !s.composer_ext.pickers.is_model_available(model) {
        return None;
    }

    // Scope the override to this checkpoint and destination. Effort is deliberately absent.
    let mut hash = DefaultHasher::new();
    (crate::servers::runtime::active(s), id, &a.id, &model.provider, &model.id).hash(&mut hash);
    let switch = hash.finish();
    let enabled = match s.kernel.slots.try_get(&CHOICE) {
        Some(Choice::Override { switch: key, enabled }) if *key == switch => *enabled,
        _ => exceeds,
    };
    Some(Offer { switch, tokens, limit, enabled })
}

pub(crate) fn toggle(s: &mut App) {
    if let Some(offer) = offer(s, &s.selection().model) {
        s.kernel.slots.get_or_default(&CHOICE).step(Event::Toggle(offer));
    }
}

pub(crate) fn reset(s: &mut App) {
    if matches!(s.kernel.slots.try_untracked(&CHOICE), Some(Choice::Override { .. })) {
        s.kernel.slots.get_mut(&CHOICE).step(Event::Reset);
    }
}
