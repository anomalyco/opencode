//! The "Removed from queue" toast's Undo: the prompt goes back into the queue where it was, as
//! the server held it (its words, files, mentions and metadata), not into the composer.

use std::sync::{Arc, OnceLock};

use opencode_kit::client::rewrite::Progress;
use opencode_kit::client::{PathAttachment, Prompt, Server, message_id};
use opencode_kit::model::{self, Attachment, Delivery, InboxItem, InboxRead, PromptComment};
use opencode_kit::wire_error::WireError;
use serde_json::Value;

use super::QueueHost;
use super::machine::Effect;
use super::run::{Listing, QueueJob, QueueReply};
use crate::send_failed::{self, SendFailedHost};

/// A prompt taken out of the queue, kept for as long as its toast offers it back.
#[derive(Clone, Debug, PartialEq)]
pub struct Removed {
    pub text: String,
    pub files: Vec<Attachment>,
    pub paths: Vec<PathAttachment>,
    pub comments: Vec<PromptComment>,
    pub delivery: Delivery,
    /// Its payload as the server held it; None for one it never listed (a fixture's).
    pub payload: Option<Value>,
    /// Its place among the queued prompts.
    pub at: usize,
}

impl From<Removed> for super::machine::Draft {
    fn from(removed: Removed) -> Self {
        Self {
            caret: removed.text.len(),
            entry: opencode_ui::prompt_history::Entry { text: removed.text, pills: Vec::new() },
            files: removed.files,
            paths: removed.paths,
            quotes: removed.comments,
            ..Default::default()
        }
    }
}

/// One entry per Undo in the shared outbox, including overlapping Undos in sibling windows.
pub(crate) struct RestoreFence {
    pub(crate) session: String,
    finished: OnceLock<Vec<String>>,
}

impl RestoreFence {
    pub(crate) fn ready(&self) -> bool { self.finished.get().is_some() }
}

/// Travels from the job to its UI reply. Even if either is discarded, the outbox
/// gets every cancellation confirmed so far before it can retry this session.
pub struct RestoreGuard {
    fence: Arc<RestoreFence>,
    hidden: Vec<String>,
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        self.fence.finished.get_or_init(|| std::mem::take(&mut self.hidden));
    }
}

pub(crate) fn retire_restores(host: &mut dyn SendFailedHost) -> bool {
    let mut changed = false;
    while let Some(index) = host.unsent_untracked().restores.iter().position(|r| r.ready()) {
        let fence = Arc::clone(&host.unsent_untracked().restores[index]);
        let Some(hidden) = fence.finished.get() else { break };
        for id in hidden {
            send_failed::drop_cancelled(host, &fence.session, id);
        }
        host.unsent_mut().restores.swap_remove(index);
        changed = true;
    }
    changed
}

/// Off-thread re-admission of a [`Removed`] prompt, run with [`execute_restore`].
pub struct RestoreTask {
    session: String,
    id: String,
    removed: Removed,
    read: InboxRead,
    guard: RestoreGuard,
}

/// Undo on a removed prompt's toast.
pub fn unwithdraw(host: &mut dyn QueueHost, session: &str, removed: Removed) {
    #[cfg(target_arch = "wasm32")]
    super::rewrite_bridge::unwithdraw(host, session, removed);
    #[cfg(not(target_arch = "wasm32"))]
    unwithdraw_impl(host, session, removed);
}

#[inline(never)]
pub(super) fn unwithdraw_impl(host: &mut dyn QueueHost, session: &str, removed: Removed) {
    if !host.queue_can_wait(session) {
        return to_composer(host, session, removed, opencode_i18n::t!("rune.queue.restoredToComposer"), "");
    }
    let id = message_id();
    let item = InboxItem { id: id.clone(), text: removed.text.clone(), delivery: removed.delivery, files: removed.files.clone() };
    model::set_user_files(&id, removed.files.clone());
    if !removed.comments.is_empty() {
        model::set_user_comments(&id, removed.comments.clone());
    }
    if !removed.paths.is_empty() {
        opencode_kit::mention::set_user_path_attachments(&id, removed.paths.clone());
    }
    if let Some(payload) = removed.payload.as_ref() {
        model::set_inbox_payload(&id, payload.clone());
    }
    super::core_ops::put_back(host, session, item, removed.at);
    host.on_peer_touch();
    if host.is_fixture() {
        return;
    }
    if !host.can_write() {
        apply_restored(host, session, &id, Err(None), removed);
        return;
    }
    let Some(read) = super::core_ops::begin_background_read(host, session) else {
        apply_restored(host, session, &id, Err(None), removed);
        return;
    };
    let fence = Arc::new(RestoreFence { session: session.to_owned(), finished: OnceLock::new() });
    if let Some(sf) = host.send_failed_mut() {
        sf.unsent_mut().restores.push(Arc::clone(&fence));
    }
    host.spawn_queue_job(QueueJob::Restore(RestoreTask {
        session: session.to_owned(),
        id,
        removed,
        read,
        guard: RestoreGuard { fence, hidden: Vec::new() },
    }));
}

/// Runs a [`RestoreTask`] against `srv` off the UI thread.
pub async fn execute_restore(srv: &Server, task: RestoreTask) -> QueueReply {
    let RestoreTask { session, id, removed, read, mut guard } = task;
    let body = match &removed.payload {
        Some(payload) => opencode_kit::client::rewrite::readmission(&session, payload, removed.delivery.as_str()),
        None => {
            let body_text = opencode_kit::prompt::path_lines(&removed.text, &removed.paths);
            let text = opencode_kit::quote::model_text(&body_text, &removed.comments);
            let prompt = Prompt {
                text,
                files: opencode_kit::prompt::attachment_inputs(&removed.files),
                display_text: Some(removed.text.clone()),
                attachments: removed.paths.clone(),
                comments: removed.comments.clone(),
                ..Default::default()
            };
            let mut body = prompt.body();
            body["delivery"] = removed.delivery.as_str().into();
            if removed.delivery == Delivery::Queue {
                body["resume"] = false.into();
            }
            body
        }
    };
    let result = srv.restore_queued_with_progress(&session, &id, &body, removed.at, &mut |progress| {
        if let Progress::Hidden(id) = progress {
            guard.hidden.push(id);
        }
    }).await;
    let listed = Listing::fetch(srv, &session, read).await;
    QueueReply::Restored { session, id, result: result.map_err(Some), guard, listed, removed: Box::new(removed) }
}

/// The restore's answer: the queue as the server lists it now, or, refused, the words back in
/// the composer with why.
pub(super) fn apply_restored(
    host: &mut dyn QueueHost,
    session: &str,
    id: &str,
    result: Result<(), Option<WireError>>,
    removed: Removed,
) {
    let Err(why) = result else { return };
    if let Some(inbox) = host.inboxes_mut().get_mut(session) {
        inbox.remove(id);
    }
    model::set_user_files(id, Vec::new());
    model::set_user_comments(id, Vec::new());
    opencode_kit::mention::set_user_path_attachments(id, Vec::new());
    model::forget_inbox_payload(id);
    host.on_peer_touch();
    let title = opencode_i18n::t!("rune.queue.restoreFailed");
    match why {
        Some(e) => {
            to_composer(host, session, removed, "", "");
            host.toast_failed_wire(title, &e);
        }
        None => to_composer(host, session, removed, title, opencode_i18n::t!("rune.send.disconnected")),
    }
}

/// `item` back at index `at` among `session`'s queued prompts (after its steers otherwise).
pub(super) fn put_back(host: &mut dyn QueueHost, session: &str, item: InboxItem, at: usize) {
    let inbox = host.inboxes_mut().entry(session.to_owned()).or_default();
    let queued: Vec<usize> = inbox.items.iter().enumerate().filter(|(_, i)| i.delivery == Delivery::Queue).map(|(k, _)| k).collect();
    let index = match (item.delivery, queued.get(at)) {
        (Delivery::Queue, Some(&k)) => k,
        _ => inbox.items.len(),
    };
    inbox.insert_at(index, item);
}

/// The words and files go back into `session`'s composer.
fn to_composer(host: &mut dyn QueueHost, session: &str, removed: Removed, title: &str, description: &str) {
    let _rest = super::core_ops::apply_draft_effect(
        host,
        session,
        Effect::Merge(removed.into()),
    );
    if !title.is_empty() {
        host.toast_say(title.into(), description.into());
    }
}
