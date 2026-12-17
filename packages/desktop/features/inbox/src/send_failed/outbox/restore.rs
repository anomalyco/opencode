//! Restoring failed or rejected prompts back into the composer and matching them on retry.

use opencode_ui::prompt_history::Entry;

use super::outbox_action;
use super::super::{Event, Phase, SendFailedHost, Sent, step_send};

fn composer_empty(host: &dyn SendFailedHost) -> bool {
    host.composer().text.is_empty()
        && !host.composer_has_attachments()
        && !host.composer_has_quotes()
        && host.composer_secrets().is_empty()
}

/// Puts a prompt that never went back in the composer, when that's empty.
pub fn restore_draft(host: &mut dyn SendFailedHost, sent: Sent) {
    host.retain_echoes_without(&sent.id);
    host.remove_prompt_history(&sent.draft);
    if composer_empty(host) {
        let caret = sent.draft.text.len();
        sent.draft.put(host.composer_mut(), caret);
        for f in sent.files {
            host.add_composer_file(f);
        }
        for p in sent.paths {
            host.add_composer_path(p);
        }
        if let Some(prompt) = sent.prompt {
            for quote in prompt.comments {
                host.push_composer_quote(quote);
            }
            if !prompt.secrets.is_empty() {
                host.restore_composer_secrets(None, prompt.secrets);
            }
        }
    }
}

pub(crate) fn restore_rejection(host: &mut dyn SendFailedHost, id: &str) {
    let Some(s) = host.unsent().get(id).cloned() else { return };
    if !host.is_session_here(&s.session) {
        // Its session's draft takes it back whole, files, quotes, and secrets too, when that's empty.
        host.remove_prompt_history(&s.draft);
        let (quotes, secrets) = s.prompt.map(|p| (p.comments, p.secrets)).unwrap_or_default();
        if host.restore_inactive_draft(&s.session, s.draft, s.files, s.paths, quotes) && !secrets.is_empty() {
            host.restore_composer_secrets(Some(&s.session), secrets);
        }
        return;
    }
    if composer_empty(host) {
        for entry in host.unsent_mut().sent.iter_mut().filter(|entry| entry.session == s.session && entry.id != id) {
            if let Phase::Failed { restored, .. } = &mut entry.phase {
                *restored = false;
            }
        }
        step_send(host, id, Event::Restored);
    }
    restore_draft(host, s);
}

pub(super) fn matches_restored(host: &dyn SendFailedHost, s: &Sent) -> bool {
    host.is_session_here(&s.session)
        && Entry::of(host.composer()) == s.draft
        && host.composer_files() == s.files.as_slice()
        && host.composer_paths() == s.paths.as_slice()
        && !host.composer_has_context_or_uploads()
        && s.prompt.as_ref().is_some_and(|p| p.comments == host.composer_quotes() && p.secrets == host.composer_secrets())
}

/// Enter on the untouched restored draft is Retry, not a second independently retryable bubble.
pub fn retry_restored(host: &mut dyn SendFailedHost) -> bool {
    let Some((id, compact)) = host
        .unsent()
        .sent
        .iter()
        .rev()
        .find(|s| {
            matches!(s.phase, Phase::Failed { restored: true, .. })
                && matches_restored(host, s)
                && s.prompt.as_ref().is_some_and(|p| host.matches_choice(p))
        })
        .map(|s| (s.id.clone(), s.prompt.as_ref().is_some_and(|p| p.compact)))
    else {
        return false;
    };
    let choice = host.compact_choice();
    if compact && choice.is_none() {
        host.toast_fail(opencode_i18n::t!("rune.composer.compact.unavailable").into(), opencode_i18n::t!("rune.composer.compact.edit").into());
        return true;
    }
    if compact != choice.unwrap_or(false) {
        // A confirmed rejection never reached the inbox. The changed choice is a new send.
        outbox_action(host, &id, "outbox-delete");
        return false;
    }
    outbox_action(host, &id, "outbox-retry");
    true
}

pub(super) fn edit_in_composer(host: &mut dyn SendFailedHost, s: Sent) {
    let mut draft = Entry::of(host.composer());
    if draft.text != s.draft.text {
        if !draft.text.is_empty() {
            draft.text.push_str("\n\n");
        }
        let offset = draft.text.len();
        draft.text.push_str(&s.draft.text);
        draft.pills.extend(s.draft.pills.into_iter().map(|(r, p)| (r.start + offset..r.end + offset, p)));
    }
    let caret = draft.text.len();
    draft.put(host.composer_mut(), caret);
    for f in s.files {
        host.add_composer_file(f);
    }
    for p in s.paths {
        host.add_composer_path(p);
    }
    if let Some(prompt) = s.prompt {
        for quote in prompt.comments {
            if !host.composer_quotes().contains(&quote) {
                host.push_composer_quote(quote);
            }
        }
        if !prompt.secrets.is_empty() {
            host.restore_composer_secrets(None, prompt.secrets);
        }
    }
    if !opencode_ui::style::touch_controls() {
        host.composer_mut().focused = true;
    }
}
