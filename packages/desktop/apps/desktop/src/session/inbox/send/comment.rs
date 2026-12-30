//! Sending one quote or comment on its own, beside the composer's draft, and settling the slash
//! commands a quote's comment runs.

use opencode_runtime::SendResult;
use rune::{TextEdit, Tx};

use super::{PromptOrigin, SubmitMode};
use crate::quote::QUOTE;
use crate::{App, Route};

/// What became of the slash command a quote's comment holds, before any server command goes out.
pub(super) enum CommentSlash {
    /// No built-in command took it: it goes to the server.
    Server,
    /// A built-in command took it and consumed the quote if it ran.
    Handled,
    /// `/btw` waits for its plugin to load; [`settle_comment_send`] reports under this id.
    #[cfg(target_arch = "wasm32")]
    Waiting(String),
}

/// Settles the quote editor waiting on `id`. A command has no outbox row to fall back on, so a
/// failed quote whose editor was detached by a tab switch goes back to its session's draft.
pub(crate) fn settle_comment_send(s: &mut App, id: &str, result: SendResult) {
    let Some((key, session, detached, item)) = s.kernel.slots.try_untracked(&QUOTE).and_then(|q| {
        if q.comment.send()?.1 != Some(id) {
            return None;
        }
        let (session, _, detached) = q.comment.sending_owner()?;
        let item = if result == SendResult::Failed { q.comment.sending_item().cloned() } else { None };
        Some((q.comment.key()?, session.map(str::to_owned), detached, item))
    }) else {
        return;
    };
    let active = s.checkout.active_untracked().clone();
    let here = session.as_deref().is_none_or(|sid| {
        matches!(&*s.route, Route::Session { server, id }
            if id == sid && crate::servers::runtime::same_peer_key(server, &active))
    });
    if !here && !detached {
        s.kernel.slots.get_mut(&QUOTE).comment.detach();
    }
    crate::quote::send_result(s, id, result);
    let (Some(item), Some(session)) = (item, session) else { return };
    if !crate::queue::owns_session_draft(s, &session)
        || s.kernel.slots.get(&QUOTE).items.iter().any(|i| i.key == key)
    {
        return;
    }
    if here {
        let q = s.kernel.slots.get_mut(&QUOTE);
        if !q.items.iter().any(|i| i.comment == item.comment) {
            q.push_from(item.comment, item.source);
        }
    } else if !s.composer_holds(&session) {
        let r = s.kernel.slots.get_mut(&crate::restore::RESTORE);
        let parked = r.parked.entry(session.clone()).or_default();
        if !parked.quotes.contains(&item.comment) {
            parked.quotes.push(item.comment);
            if r.draft_owner(&session).is_none() {
                r.set_draft_owner(session, active);
            }
            r.note_parked_drafts_changed();
        }
    }
}

impl App {
    /// Desktop's `quote.send` (`composer/machine.ts` `quote`, `submit.ts:144-166`): a prompt of
    /// quote `key` alone, with its comment, in the delivery Return doesn't use.
    pub(crate) fn send_quote(&mut self, key: u64, launch_from: Option<&str>, tx: &mut Tx) -> Option<Option<String>> {
        self.send_comment(key, true, launch_from, tx)
    }

    /// Desktop's `comment.send` (`submit.ts:383-409`, `UP-137` `#65264`): sends one attached
    /// quote, browser note, or file/review line comment as its own prompt without disturbing the
    /// composer draft, other attachments, or other file/review line comments. Uses
    /// `SubmitMode::Alternate` when `alternate` is true (timeline/terminal quotes) and
    /// `SubmitMode::Default` when false (browser, file, review comments — Enter's delivery).
    ///
    /// A quote whose comment is a slash command runs that command with the quote instead.
    pub(crate) fn send_comment(&mut self, key: u64, alternate: bool, launch_from: Option<&str>, tx: &mut Tx) -> Option<Option<String>> {
        let quote = self.kernel.slots.get(&QUOTE).items.iter().find(|q| q.key == key)?.clone();
        // The command leaves the outgoing copy's comment, so it isn't repeated in the quote.
        let mut outgoing = quote.clone();
        let slash = outgoing
            .comment
            .quote_mut()
            .and_then(|q| q.comment.take_if(|c| self.quote_slash_runnable(c)));
        let before = self.newest_send(None);
        // What the composer holds steps aside while the comment goes on its own.
        let composer = std::mem::replace(&mut *self.composer, TextEdit::new(slash.as_deref().map_or("", str::trim)));
        let saved_lc = self.active_session_id().map(str::to_owned).and_then(|sid| {
            let server = self.comment_server_for_session(&sid);
            let list = self
                .kernel
                .slots
                .get(&crate::line_comments::LINE_COMMENTS)
                .session_matching(&server, &sid, crate::servers::runtime::same_peer_key)?
                .list()
                .to_vec();
            Some((server, sid, list))
        });
        let q = self.kernel.slots.get_mut(&QUOTE);
        let others: Vec<_> = q.items.iter().filter(|q| q.key != key).cloned().collect();
        q.items = vec![outgoing];
        let comment = std::mem::take(&mut q.comment);
        let files = std::mem::take(&mut self.composer_ext.attach.files);
        let paths = std::mem::take(&mut self.composer_ext.attach.paths);
        let context = std::mem::take(&mut self.composer_ext.attach.context);
        let mode = if alternate { SubmitMode::Alternate } else { SubmitMode::Default };
        let sent = self.send_prompt(mode, PromptOrigin::Comment(launch_from), tx);
        if let Some((server, sid, list)) = saved_lc
            && let Some(session) = self
                .kernel
                .slots
                .get_mut(&crate::line_comments::LINE_COMMENTS)
                .session_mut_matching(&server, &sid, crate::servers::runtime::same_peer_key)
        {
            session.replace_list(list);
        }
        let q = self.kernel.slots.get_mut(&QUOTE);
        let went = q.items.is_empty();
        q.comment = comment;
        q.items = others;
        // In its place, until its send settles.
        let at = q.items.iter().position(|q| q.key > key).unwrap_or(q.items.len());
        q.items.insert(at, quote);
        *self.composer = composer;
        self.composer_ext.attach.files = files;
        self.composer_ext.attach.paths = paths;
        self.composer_ext.attach.context = context;
        if slash.is_none() {
            return went.then(|| self.newest_send(before.as_deref()));
        }
        match sent {
            // A story acts as if it sent and never answers.
            Some(_) if self.fixture_run.stage.is_some() => Some(None),
            Some(id) => Some(Some(id)),
            None => went.then_some(None),
        }
    }

    /// Runs the built-in command `text` names with the lone quote `send_comment` left in place.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn run_comment_slash(&mut self, text: &str, mode: SubmitMode, tx: &mut Tx) -> Option<CommentSlash> {
        if self.run_slash_with_mode(text, mode, tx) {
            return Some(CommentSlash::Handled);
        }
        (self.server_supports_command_context() && self.slash_command(text).is_some()).then_some(CommentSlash::Server)
    }

    /// On the web, `run_slash_with_mode` defers through the composer's own replay, and a `/btw`
    /// queued behind its loading plugin gives no sign of it, so both are dispatched from here.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn run_comment_slash(&mut self, text: &str, _mode: SubmitMode, tx: &mut Tx) -> Option<CommentSlash> {
        if self.slash_command(text).is_some() {
            return self.server_supports_command_context().then_some(CommentSlash::Server);
        }
        let (name, args) = crate::slash::parse_slash(text)?;
        // `/side` is `/btw`'s alias in `opencode_feature_composer_input::slash`.
        if !matches!(name, "btw" | "side") || args.is_empty() {
            return None;
        }
        let quotes = self.kernel.slots.get(&QUOTE).quotes();
        let input = opencode_kit::quote::model_text(args, &quotes);
        let id = opencode_kit::client::message_id();
        let waiter = BtwWaiter { id: Some(id.clone()), deliver: self.deliverer() };
        match crate::plugin_host::run_slash_then(self, "btw.ask", &input, Some(args), tx, move |app| waiter.ran(app)) {
            crate::plugin_host::SlashRun::Ran => {
                drop(self.kernel.slots.get_mut(&QUOTE).take());
                self.composer.clear();
                Some(CommentSlash::Handled)
            }
            crate::plugin_host::SlashRun::Queued => Some(CommentSlash::Waiting(id)),
            crate::plugin_host::SlashRun::Failed | crate::plugin_host::SlashRun::NotHandled => None,
        }
    }
}

/// The callback of a quote's `/btw`. The plugin host drops it unrun when a queued run is
/// cancelled or fails, which fails the send.
#[cfg(target_arch = "wasm32")]
struct BtwWaiter<F: Fn(crate::jobs::Apply)> {
    /// The unsettled send's id.
    id: Option<String>,
    deliver: F,
}

#[cfg(target_arch = "wasm32")]
impl<F: Fn(crate::jobs::Apply)> BtwWaiter<F> {
    fn ran(mut self, s: &mut App) {
        if let Some(id) = self.id.take() {
            settle_comment_send(s, &id, SendResult::Accepted);
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl<F: Fn(crate::jobs::Apply)> Drop for BtwWaiter<F> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            (self.deliver)(Box::new(move |s: &mut App, _: &mut Tx| settle_comment_send(s, &id, SendResult::Failed)));
        }
    }
}
