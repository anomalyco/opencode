//! Compact & Send is a choice about the next ordinary prompt, never a picker side effect.
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{CompactionStatus, Message, ModelRef};
use rune::Tracked;

use crate::pickers::PickerHost as _;
use crate::{App, Route, Source};

// Retain the choice through queue undo, rejection and edits. A new assistant
// response or a committed checkpoint ends its lifetime without a send-time reset.
pub(crate) static CHOICES: opencode_kernel::Slot<HashMap<u64, (u64, bool)>> = opencode_kernel::Slot::new();

#[derive(Clone, Copy, Hash)]
pub(crate) struct Offer {
    session: u64,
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
        || matches!(*s.source, Source::Live { allow_send: false, .. })
        || Tracked::untracked(&s.inboxes).get(id).is_some_and(|inbox| !inbox.is_empty())
        || Tracked::untracked(&s.unsent).has_in_flight_for_session(id)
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
    if let Some((name, _)) = opencode_feature_composer_input::slash::parse_slash(Tracked::untracked(&s.composer).text.trim_start())
        && opencode_feature_composer_input::slash::slash_list_shared(s).iter().any(|item| item.name == name)
    {
        return None;
    }
    let transcript = Tracked::untracked(&s.transcripts).get(id)?;
    let last = transcript.messages.iter().rev().find(|m| match m {
        Message::Compaction(c) => c.status == CompactionStatus::Completed && s.holds(id, &c.id),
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
    let tokens = session_view::usage::last_with_usage(transcript, None, |mid| s.holds(id, mid))?.1.context();
    let catalog = s.composer_ext.pickers.catalog_untracked();
    let destination = catalog.models.find_ref(&model.provider, &model.id)?;
    let limit = catalog.limits.get(&destination.key).copied().unwrap_or_default();
    let exceeds = limit > 0 && tokens > limit;
    if (!exceeds && tokens < 25_000) || !s.composer_ext.pickers.is_model_available(model) {
        return None;
    }

    // Scope the override to this checkpoint and destination. Effort is deliberately absent.
    let mut hash = DefaultHasher::new();
    (crate::servers::runtime::active(s), id).hash(&mut hash);
    let session = hash.finish();
    (&a.id, &model.provider, &model.id).hash(&mut hash);
    let switch = hash.finish();
    let enabled = match s.kernel.slots.get(&CHOICES).get(&session) {
        Some(&(key, enabled)) if key == switch => enabled,
        _ => exceeds,
    };
    Some(Offer { session, switch, tokens, limit, enabled })
}

pub(crate) fn toggle(s: &mut App) {
    if let Some(offer) = offer(s, &s.selection().model) {
        s.kernel.slots.get_mut(&CHOICES).insert(offer.session, (offer.switch, !offer.enabled));
    }
}
