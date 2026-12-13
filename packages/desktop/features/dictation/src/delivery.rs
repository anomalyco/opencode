//! Keep a completed take off the worker and out of other editors until its owner returns.
use rune::{TextEdit, Tx};

use crate::machine::{Delivery, Phase};
use crate::{DictationHost, DictationTarget, Problem, view};

/// Consume exactly once, before calling back into the host's send path.
pub(super) fn deliver(host: &mut dyn DictationHost, tx: &mut Tx) -> bool {
    let Phase::Ready { target, .. } = &host.dictation().phase else { return false };
    if host.dictation_target().as_ref() != Some(target.as_ref()) {
        return false;
    }
    let Phase::Ready { target, words, delivery } = std::mem::replace(&mut host.dictation_mut().phase, Phase::Idle)
        else { unreachable!() };
    let text = words.trim();
    let dictation_only = if text.is_empty() {
        false
    } else {
        let Some(editor) = host.dictation_editor() else {
            host.dictation_mut().phase = Phase::Ready { target, words, delivery };
            return false;
        };
        insert(editor, text)
    };
    tx.animated();
    tx.follow_edge();
    match delivery {
        Delivery::Final { send: Some(kind), preview_drawn } if matches!(*target, DictationTarget::Prompt { .. }) => {
            // Only the origin comes from the preview. The final transcript owns the sent text.
            host.submit_prompt(kind, (dictation_only && preview_drawn).then_some(view::HEARD_KEY), tx);
        }
        Delivery::TimedOut => {
            let says = if text.is_empty() {
                opencode_i18n::t!("rune.dictation.timedOutEmpty")
            } else {
                opencode_i18n::t!("rune.dictation.timedOut")
            };
            host.dictation_mut().fail(Problem { says: says.to_owned(), fix: None });
        }
        _ => {}
    }
    true
}

/// The words at the caret, replacing a selection, with a space from the text either side. A stale
/// byte offset from a caret that moved under it is clamped to a character boundary before reading.
/// Returns whether this put words into an empty editor.
fn insert(c: &mut TextEdit, words: &str) -> bool {
    let was_empty = c.text.is_empty();
    let (start, end) = (c.anchor.min(c.focus), c.anchor.max(c.focus));
    let start = c.text.floor_char_boundary(start.min(c.text.len()));
    let end = c.text.floor_char_boundary(end.max(start).min(c.text.len()));
    let before = c.text[..start].chars().next_back().is_some_and(|ch| !ch.is_whitespace());
    let after = c.text.get(end..).and_then(|t| t.chars().next()).is_some_and(|ch| !ch.is_whitespace());
    let mut put = String::new();
    if before {
        put.push(' ');
    }
    put.push_str(words);
    if after {
        put.push(' ');
    }
    c.insert(&put);
    was_empty
}
