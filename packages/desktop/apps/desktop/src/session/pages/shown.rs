//! A window that shows a session nothing is reading, and the loading row's Retry (`session_pages.poll`).

impl crate::App {
    /// A window that shows a session with no messages and nothing reading them (a window restored
    /// or imported whose open never ran) reads them now, as a click on its tab does. Its loading
    /// row then ends in the messages or a stated error with Retry, never in a spinner that lasts.
    /// Once per session while it stays shown: the row's Retry asks again (`retry_open`). The
    /// session's mark goes when the route leaves it or its messages land, so coming back to it, or
    /// its pages being evicted, reads it again instead of leaving the page without messages.
    pub(super) fn read_shown_session(&mut self, tx: &mut rune::Tx) -> bool {
        crate::launch::saved::page_tab::left(self);
        let shown = match &*self.route {
            crate::Route::Session { id, .. } => Some(id.as_str()),
            _ => None,
        };
        if self.launch.shown_read.as_deref().is_some_and(|read| shown != Some(read) || self.transcripts.contains_key(read)) {
            self.launch.shown_read = None;
        }
        let crate::Route::Session { id, server } = &*self.route else { return false };
        if *server != *crate::servers::runtime::active(self) || !self.live() || self.pages.pool.is_none() || self.opening.is_some() || self.transcripts.contains_key(id) || self.queue.starts.has(id) {
            return false;
        }
        if self.launch.shown_read.as_deref() == Some(id.as_str()) {
            return false;
        }
        let id = id.clone();
        self.launch.shown_read = Some(id.clone());
        self.begin_open(&id, tx);
        true
    }

    /// The loading row's Retry: the session's messages are read again.
    pub fn retry_open(&mut self, id: &str, tx: &mut rune::Tx) {
        *self.opening = None;
        self.launch.shown_read = None;
        self.begin_open(id, tx);
    }

    /// Drops a `PageResult` produced under an older connection epoch before send reconciliation,
    /// transcript merging, or error handling, while requeuing any foreground/history read still awaited.
    pub(super) fn discard_obsolete_page(&mut self, result: super::PageOutcome, tx: &mut rune::Tx) -> bool {
        let (id, read_of, explicit_open) = match result {
            Ok(page) => (page.key.id.clone(), page.read_of.clone(), page.explicit_open),
            Err((key, read_of, explicit_open, _)) => (key.id, read_of, explicit_open),
        };
        match read_of {
            super::bridge::ReadOf::Newest => {
                let awaiting_open = self.opening.as_ref().is_some_and(|o| o.id == id && !o.received() && o.error().is_none());
                let wanted_live = explicit_open && !crate::reconnect::down(self) && (self.route == crate::Route::here(id.clone()) || self.transcripts.contains_key(&id));
                if (awaiting_open || wanted_live) && !self.queue.starts.has(&id)
                    && let Some(pages) = &self.pages.pool
                {
                    pages.request(self.page_key(&id), true);
                }
                false
            }
            super::bridge::ReadOf::Before(cursor) => {
                if self.pages.bridges.get(&id).is_some_and(|h| h.awaits(&cursor)) {
                    self.pages.bridges.remove(&id);
                    let wanted_live = !crate::reconnect::down(self) && (self.route == crate::Route::here(id.clone()) || self.transcripts.contains_key(&id));
                    if wanted_live && !self.queue.starts.has(&id) && let Some(pages) = &self.pages.pool {
                        pages.request(self.page_key(&id), true);
                    }
                }
                self.step_history(&id, super::machines::HistoryEvent::Discarded { sent: &cursor, now: rune::time::Instant::now() }, tx)
            }
            super::bridge::ReadOf::One => false,
        }
    }
}
