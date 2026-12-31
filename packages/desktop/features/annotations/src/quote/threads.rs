//! Quotes taken in a `/btw` side thread: they wait in that thread's own composer, not the session's.

use opencode_kit::model::PromptComment;
use rune::Tx;

use super::{Origin, Pending, QuoteHost, Quotes, machine};

impl Quotes {
    /// [`Self::push_from`] into side thread `thread`'s composer.
    pub fn push_to_thread(&mut self, thread: String, comment: PromptComment, source: Vec<rune::TextMark>) -> u64 {
        self.next += 1;
        self.threads.push((thread, Pending { key: self.next, comment, source }));
        self.next
    }

    /// The comments waiting in side thread `thread`'s composer.
    pub fn thread_items<'a>(&'a self, thread: &'a str) -> impl Iterator<Item = &'a Pending> {
        self.threads.iter().filter(move |(id, _)| id == thread).map(|(_, item)| item)
    }

    /// The side thread whose composer holds `key`.
    pub(crate) fn thread_of(&self, key: u64) -> Option<&str> {
        self.threads.iter().find(|(_, item)| item.key == key).map(|(id, _)| id.as_str())
    }

    /// [`Self::take`] for side thread `thread`'s composer.
    pub fn take_thread(&mut self, thread: &str) -> Vec<Pending> {
        self.keep_typed();
        if self.comment.key().and_then(|key| self.thread_of(key)) == Some(thread) {
            self.comment = machine::Comment::Closed;
        }
        let (taken, rest) = std::mem::take(&mut self.threads).into_iter().partition(|(id, _)| id == thread);
        self.threads = rest;
        let taken: Vec<(String, Pending)> = taken;
        taken.into_iter().map(|(_, item)| item).collect()
    }

    /// Puts back what [`Self::take_thread`] took, ahead of anything quoted since.
    pub fn restore_thread(&mut self, thread: &str, items: Vec<Pending>) {
        self.threads.splice(0..0, items.into_iter().map(|item| (thread.to_owned(), item)));
    }
}

/// The session a selection in `origin` belongs to: a side thread's own, else the routed one.
pub(super) fn origin_session<'a>(host: &'a dyn QuoteHost, origin: &'a Origin) -> Option<&'a str> {
    match origin {
        Origin::Thread(id) => Some(id),
        Origin::Timeline | Origin::MarkdownFile { .. } => host.quote_session(),
    }
}

/// The side thread the watched selection is in.
pub(super) fn selected_thread(host: &dyn QuoteHost) -> Option<&str> {
    match &host.quotes().selection.as_ref()?.origin {
        Origin::Thread(id) => Some(id),
        Origin::Timeline | Origin::MarkdownFile { .. } => None,
    }
}

/// Whether the open editor's quote waits in a side thread that isn't on screen, so there is nothing
/// for the editor to stand beside.
pub(super) fn editor_hidden(host: &dyn QuoteHost) -> bool {
    let q = host.quotes();
    q.comment.key().and_then(|key| q.thread_of(key)).is_some_and(|id| !host.thread_takes_quotes(id))
}

/// Focuses the composer a quote went to: side thread `thread`'s, else the session's.
pub(super) fn focus_composer(host: &mut dyn QuoteHost, thread: Option<&str>, tx: &mut Tx) {
    match thread {
        Some(id) => tx.focus(format!("prompt-{id}"), false),
        None => host.set_composer_focused(true),
    }
}
