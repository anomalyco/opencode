//! Session open lifecycle (`begin_open`, `poll_open`, `cancel_open`), windows showing a session
//! nothing is reading yet, Retry, and obsolete-epoch requeueing (`session_pages.poll`).

use crate::pickers::PickerHost as _;

use rune::time::Instant;

use super::{
    HOLD, HistoryEffect, HistoryEvent, Key, OpenEvent, Opening, Page, Pages, QueueState, STALL_AFTER, STILL_TRYING,
    Stall, State, is_timed_history, ready,
};

impl Pages {
    /// Drops cached ready entries, queued cursor-paginated jobs, failed cooldowns, and bridge user
    /// tracking for `id` when its pagination cursors are invalidated (revert, compaction, or
    /// `400 InvalidCursorError`).
    pub(super) fn invalidate_session(&self, id: &str) {
        let mut dropped = Vec::new();
        {
            let mut guard = self.shared.lock_mut();
            let QueueState::Running(q) = &mut *guard else { return };
            ready::evict_id(&mut q.ready, id, &mut dropped);
            q.jobs.retain(|j| !(j.key.id == id && j.cursor.is_some() && j.one.is_none()));
            q.failed.retain(|k, _| k.id != id);
            q.bridge_users.remove(id);
        }
        if !dropped.is_empty() {
            opencode_ui::drop_off_ui(dropped);
        }
    }

    /// Whether `key` is already loaded (or live-synced + adopted), queued, or in flight at the
    /// current epoch so hover prefetch needs no timer or worker wake.
    pub(super) fn has_cached_or_inflight(&self, key: &Key, synced: bool) -> bool {
        if key.updated == 0 {
            return false;
        }
        let guard = self.shared.lock();
        let QueueState::Running(q) = &*guard else { return false };
        ready::has_key(&q.ready, key, q.epoch)
            || (synced
                && q.ready.entries.iter().any(|e| {
                    matches!(e, ready::ReadyEntry::Adopted(p) if p.epoch == q.epoch && p.key == *key && p.explicit_open)
                }))
            || q.active.contains(&(q.epoch, key.clone(), None, true))
            || q.active.contains(&(q.epoch, key.clone(), None, false))
            || q.jobs.iter().any(|j| j.epoch == q.epoch && j.key == *key && j.cursor.is_none() && j.one.is_none())
    }
}

impl State {
    /// Whether session `id` currently holds `cursor` in any non-exhausted history state.
    pub(super) fn history_has_cursor(&self, id: &str, cursor: &str) -> bool {
        self.histories.has_cursor(self.server(), id, cursor)
    }

    /// Seeds `History::Exhausted` for a newly client-started session whose first message is already
    /// in memory, so neither its initial read nor later `reload_session`s re-enter `Expanding`.
    pub(crate) fn mark_exhausted(&mut self, id: &str) {
        let server = self.server().to_owned();
        let _ = self.histories.step(&server, id, HistoryEvent::Replaced { cursor: None });
    }

    /// Discards stored pagination cursors, gaps, held bridges, and cached pages for `id` so
    /// subsequent reads start from a clean cursor-less page.
    pub(crate) fn invalidate_cursors(&mut self, id: &str) {
        let server = self.server().to_owned();
        self.histories.forget(&server, id);
        self.gaps.remove(id);
        self.remove_bridge(id);
        self.cursor_recovered.remove(id);
        if let Some(pool) = &self.pool {
            pool.invalidate_session(id);
        }
    }
}

impl crate::App {
    pub(crate) fn page_key(&self, id: &str) -> Key {
        let updated = self.session(id)
            .or_else(|| self.kernel.slots.get(&crate::switcher::SWITCHER).loaded.iter().find(|s| s.id == id))
            .or_else(|| self.inbox_archived().iter().find(|s| s.id == id))
            .map_or(0, |s| s.updated.max(s.busy.unwrap_or(0)).max(s.idle.unwrap_or(0)));
        Key { id: id.to_owned(), updated }
    }

    /// Notes an unloaded `session.revert.committed` boundary so the next `ReadOf::Newest` drops
    /// stale pre-revert messages while preserving local echoes and newly arrived live messages.
    pub(crate) fn note_unloaded_revert(&mut self, sid: &str, to: &str) {
        let Some(t) = rune::Tracked::untracked(&self.transcripts).get(sid) else { return };
        if (t.messages.is_empty() && !t.has_cold()) || t.contains_id(to) {
            return;
        }
        let stale: std::collections::HashSet<Box<str>> = t
            .messages
            .iter()
            .map(opencode_kit::model::Message::id)
            .filter(|&mid| !self.composer_ext.attach.echoes.iter().any(|(s, id, _)| s.as_str() == sid && id.as_str() == mid))
            .map(Box::from)
            .collect();
        self.pages.revert_replace.insert(sid.to_owned(), stale);
    }

    /// Requests a fresh inbox listing after `session.revert.committed` when pending items existed:
    /// non-monotonic IDs (such as automation prompts `msg_aut_*`) may sort past `to` in either
    /// direction (`opencode#68219`).
    pub(crate) fn reread_inbox(&mut self, sid: &str) {
        self.send_inbox_request(sid);
    }

    /// Resets stored pagination cursors after server-confirmed revert or compaction events and
    /// refreshes the routed session (or any resident session with an unloaded revert boundary)
    /// without a cursor so history re-seeds cleanly.
    pub(crate) fn pages_on_history_event(&mut self, ty: &str, sid: &str) {
        if !matches!(
            ty,
            "session.revert.staged"
                | "session.revert.cleared"
                | "session.revert.committed"
                | "session.compaction.ended"
        ) {
            return;
        }
        self.pages.invalidate_cursors(sid);
        if self.route == crate::Route::here(sid.to_owned()) || self.pages.revert_replace.contains_key(sid) {
            self.reload_session(sid);
        }
    }

    pub(crate) fn reload_session(&self, id: &str) {
        if self.queue.starts.has(id) { return; }
        let crate::Source::Live { requests: Some(r), .. } = &*self.source else { return };
        crate::windows::peer::watch_session(self, id);
        match &self.pages.pool {
            Some(pages) => {
                let active = self.route == crate::Route::here(id.to_owned())
                    || self.opening.as_ref().is_some_and(|o| o.id == id);
                if active {
                    pages.request(self.page_key(id), true);
                } else {
                    pages.request_resident(self.page_key(id));
                }
            }
            None => {
                r.send(opencode_kit::client::Request::Session(id.to_owned())).ok();
            }
        }
    }

    fn resolve_prefetch_target<'a>(&'a self, key: &'a str) -> Option<(opencode_kit::servers::ServerKey, &'a str)> {
        let server = crate::servers::runtime::active(self);
        let id = match self.tab(key) {
            Some(t) if t.is_draft() || t.server != *server => return None,
            Some(t) => t.id.as_str(),
            None if is_remote_tab_uid(key) => return None,
            None => key,
        };
        Some((server.clone(), id))
    }

    fn is_prefetch_cached(&self, id: &str) -> bool {
        if self.queue.starts.has(id) {
            return true;
        }
        let Some(pages) = &self.pages.pool else { return false };
        let has_t = rune::Tracked::untracked(&self.transcripts).contains_key(id);
        let synced = has_t && self.pages.sync.live(id) && !self.launch.cold_transcripts.contains_key(id);
        let healthy_synced = synced && !crate::reconnect::down(self);
        if healthy_synced && self.route == crate::Route::here(id.to_owned()) {
            return true;
        }
        pages.has_cached_or_inflight(&self.page_key(id), healthy_synced)
    }

    fn prefetch_session_id(&self, id: &str) {
        // A session near the pointer or the keyboard: what its screen draws from plugins starts ahead.
        crate::plugin_host::dormant::near_session(self, id);
        self.prefetch_page(id);
    }

    pub fn prefetch_session(&self, key: &str) {
        // A draft tab has no session to read yet, and another server's tab reads as it opens.
        let Some((_, id)) = self.resolve_prefetch_target(key) else { return };
        self.prefetch_session_id(id);
    }

    /// Debounced hover prefetch: avoids firing `prefetch_session` and dormant-plugin wakes on
    /// every row passing under a stationary pointer during trackpad/wheel scrolling.
    pub(crate) fn hover_prefetch(&self, key: &str, inside: bool, tx: &mut rune::Tx) {
        let event = if inside {
            match self.resolve_prefetch_target(key).filter(|(_, id)| !self.is_prefetch_cached(id)) {
                Some((server, id)) => HoverPrefetchEvent::Enter { key, server, id, target: HoverTarget::Session, now: tx.clock() },
                None => HoverPrefetchEvent::Clear,
            }
        } else {
            HoverPrefetchEvent::Leave { key }
        };
        let effect = {
            let mut st = self.kernel.slots.untracked(&HOVER_PREFETCH).0.borrow_mut();
            step_hover_prefetch(&mut st, event)
        };
        apply_hover_prefetch(self, effect, tx);
    }

    pub(crate) fn hover_detail(&self, session: &str, key: &str, inside: bool, tx: &mut rune::Tx) {
        let event = if inside {
            if !self.lazy_history_enabled() { return; }
            HoverPrefetchEvent::Enter {
                key, id: session, target: HoverTarget::Detail,
                server: crate::servers::runtime::active(self).clone(), now: tx.clock(),
            }
        } else {
            HoverPrefetchEvent::Leave { key }
        };
        let effect = step_hover_prefetch(&mut self.kernel.slots.untracked(&HOVER_PREFETCH).0.borrow_mut(), event);
        apply_hover_prefetch(self, effect, tx);
    }

    /// Cancels any pending hover prefetch (e.g. when scroll starts or window blurs).
    pub(crate) fn clear_hover_prefetch(&self, tx: &mut rune::Tx) {
        let effect = {
            let mut st = self.kernel.slots.untracked(&HOVER_PREFETCH).0.borrow_mut();
            step_hover_prefetch(&mut st, HoverPrefetchEvent::Clear)
        };
        apply_hover_prefetch(self, effect, tx);
    }

    /// Reads session `id`'s newest page on the speculative lane, as launch warms the newest
    /// sessions: no one is near it, so nothing else starts for it.
    pub fn prefetch_page(&self, id: &str) {
        if self.queue.starts.has(id) { return; }
        if let Some(pages) = &self.pages.pool { crate::windows::peer::watch_session(self, id); pages.request(self.page_key(id), false); }
    }

    /// Runs before Rune's list focus traversal; start the next highlighted row's read now.
    pub fn prefetch_navigation(&self, ids: &[String], index: usize, ev: &rune::KeyEvent) -> bool {
        use rune::Key;
        if ids.is_empty() { return false; }
        let next = match ev.key {
            Key::Down | Key::Tab if !ev.mods.shift => (index + 1).min(ids.len() - 1),
            Key::Up | Key::Tab => index.saturating_sub(1),
            Key::Home => 0,
            Key::End => ids.len() - 1,
            _ => index,
        };
        self.prefetch_session(&ids[next]);
        false
    }

    pub fn open_page(&mut self, id: &str, tx: &mut rune::Tx) {
        if self.queue.starts.has(id) { return; }
        if !self.transcripts.contains_key(id) { let srv = self.pages.server().to_owned(); self.pages.histories.forget(&srv, id); self.pages.gaps.remove(id); self.pages.remove_bridge(id); self.pages.cursor_recovered.remove(id); }
        rune::Tracked::untracked(&self.pages).sync_protected_tabs(rune::Tracked::version(&self.tabs), crate::servers::runtime::active(self), rune::Tracked::untracked(&self.tabs));
        let Some(pages) = &self.pages.pool else { return };
        let has_t = self.transcripts.contains_key(id);
        let synced = has_t && self.pages.sync.live(id) && !self.launch.cold_transcripts.contains_key(id);
        let key = self.page_key(id);
        let cur_epoch = pages.epoch();
        let cached = if synced { pages.peek(id).map_or(ready::OpenCache::Miss, ready::OpenCache::Adopted) } else { pages.take_for_open(id) };
        let fresh = matches!(&cached, ready::OpenCache::ClaimedDelivery(e) | ready::OpenCache::Cached(e) if e.page.epoch == cur_epoch && e.page.key == key && e.page.explicit_open)
            || (has_t && matches!(&cached, ready::OpenCache::Adopted(p) if p.epoch == cur_epoch && p.key == key && p.explicit_open));
        if !synced || key.updated == 0 || crate::reconnect::down(self) || !fresh { crate::windows::peer::watch_session(self, id); pages.request(key, true); }
        match cached {
            ready::OpenCache::ClaimedDelivery(entry) => {
                if entry.page.epoch == cur_epoch
                    && (entry.page.explicit_open || !self.pages.sync.live(&entry.page.key.id))
                {
                    self.judge_sends_by_page(&entry.page.key.id, entry.messages());
                    self.check_sends();
                }
                self.show_page_owned(*entry, !fresh, tx);
            }
            ready::OpenCache::Cached(entry) => self.show_page_owned(*entry, !fresh, tx),
            ready::OpenCache::Adopted(page) if synced => self.schedule_history(&page, tx),
            ready::OpenCache::Adopted(_) | ready::OpenCache::Miss => {}
        }
    }
    pub fn cancel_open(&mut self, tx: &mut rune::Tx) {
        if let Some(opening) = self.opening.take() {
            *self.route = opening.from;
            let active = match &*self.route {
                crate::Route::Session { id, server } if server == crate::servers::runtime::active(self) => Some(id.as_str()),
                _ => None,
            };
            rune::Tracked::untracked(&self.pages).set_active(active);
            crate::session::meta::open::on_cancel_open(self, tx);
            let _ = self.show_draft();
            session_view::jump::settle(self, tx);
        }
    }

    pub fn begin_open(&mut self, id: &str, tx: &mut rune::Tx) {
        self.begin_open_mode(id, crate::session::meta::open::OpenMode::Immediate, tx);
    }

    pub(crate) fn begin_open_mode(&mut self, id: &str, mode: crate::session::meta::open::OpenMode, tx: &mut rune::Tx) {
        self.close_picker(false);
        crate::pill_menu::dismiss(self);
        let from = self.opening.as_ref().filter(|o| !o.loading()).map_or_else(|| (*self.route).clone(), |o| o.from.clone());
        *self.opening = Some(Opening::new(id, from, self.transcripts.contains_key(id), *self.clock));
        self.open_now_mode(id, mode, tx);
        self.open_page(id, tx);
        self.poll_open(tx);
        if self.opening.is_some() { tx.wake_after(HOLD); }
    }

    pub(crate) fn poll_open(&mut self, tx: &mut rune::Tx) -> bool {
        let Some(opening) = rune::Tracked::untracked(&self.opening) else { return false };
        if *rune::Tracked::untracked(&self.route) != opening.from
            && *rune::Tracked::untracked(&self.route) != crate::Route::here(opening.id.clone())
        {
            *self.opening = None;
            return false;
        }
        let id = opening.id.clone();
        let ready = opening.received()
            && rune::Tracked::untracked(&self.transcripts)
                .get(&id)
                .is_some_and(|t| {
                    #[cfg(not(target_arch = "wasm32"))]
                    if self.lazy_history_enabled() {
                        return self.composer_ext.attach.store.transcript_layout_ready(t);
                    }
                    self.composer_ext.attach.transcript_ready(t)
                });
        if ready {
            *self.opening = None;
            // Mount the finished transcript at its end, or where it was read, without
            // resetting input or focus.
            session_view::jump::settle(self, tx);
            self.land_place(&id, tx);
            if let Some(page) = self.pages.pool.as_ref().and_then(|p| p.peek(&id)) { self.schedule_history(&page, tx); }
            return true;
        }
        let expired = opening.expired(self.live(), *self.clock);
        if expired && self.opening.as_mut().is_some_and(|o| o.step(OpenEvent::Expired)) {
            session_view::jump::settle(self, tx);
            return true;
        }
        false
    }

    /// The session on screen with its messages painted (not held, not loading), for traces.
    pub fn painted_session(&self) -> Option<(&str, usize)> {
        let crate::Route::Session { id, .. } = &*self.route else { return None };
        if self.opening.is_some() { return None; }
        Some((id, self.transcripts.get(id).map_or(0, |t| t.messages.len())))
    }

    pub fn loading_session(&self, id: &str) -> bool {
        self.opening.as_ref().is_some_and(|o| o.id == id && o.loading())
    }

    /// The held transcript is read-only; the route and composer already belong to the target.
    pub(crate) fn displayed_session<'a>(&'a self, id: &'a str) -> Option<&'a str> {
        match self.opening.as_ref().filter(|o| o.id == id && !o.loading()) {
            Some(o) => match &o.from { crate::Route::Session { id: from, .. } => Some(from), _ => None },
            None => Some(id),
        }
    }

    /// A window that shows a session with no messages and nothing reading them (a window restored
    /// or imported whose open never ran) reads them now, as a click on its tab does. Its loading
    /// row then ends in the messages or a stated error with Retry, never in a spinner that lasts.
    /// Once per session while it stays shown: the row's Retry asks again (`retry_open`). The
    /// session's mark goes when the route leaves it or its messages land, so coming back to it, or
    /// its pages being evicted, reads it again instead of leaving the page without messages.
    pub(super) fn read_shown_session(&mut self, tx: &mut rune::Tx) -> bool {
        crate::launch::saved::page_tab::left(self);
        if rune::Tracked::untracked(&self.launch).shown_read.is_some() {
            let shown = match rune::Tracked::untracked(&self.route) {
                crate::Route::Session { id, .. } => Some(id.as_str()),
                _ => None,
            };
            let clear = rune::Tracked::untracked(&self.launch)
                .shown_read
                .as_deref()
                .is_some_and(|read| shown != Some(read) || rune::Tracked::untracked(&self.transcripts).contains_key(read));
            if clear {
                self.launch.shown_read = None;
            }
        }
        let crate::Route::Session { id, server } = rune::Tracked::untracked(&self.route) else { return false };
        if *server != *crate::servers::runtime::active(self)
            || rune::Tracked::untracked(&self.transcripts).contains_key(id)
            || crate::session::meta::open::is_page_load_deferred(self, server, id)
        {
            return false;
        }
        let id = id.clone();
        if rune::Tracked::untracked(&self.pages).has_loaded(&id) {
            let active_srv = crate::servers::runtime::active(self).clone();
            crate::restore::clear_boot_preview(self, &active_srv, &id);
        } else if crate::restore::hydrate_boot_preview(self, &id) {
            if self.live() && rune::Tracked::untracked(&self.pages).has_pool() {
                self.open_page(&id, tx);
            }
            session_view::jump::settle(self, tx);
            return true;
        }
        if !self.live()
            || !rune::Tracked::untracked(&self.pages).has_pool()
            || rune::Tracked::untracked(&self.opening).is_some()
            || rune::Tracked::untracked(&self.queue.starts).has(&id)
            || rune::Tracked::untracked(&self.launch).shown_read.as_deref() == Some(id.as_str())
        {
            return false;
        }
        self.launch.shown_read = Some(id.clone());
        self.begin_open(&id, tx);
        true
    }

    /// Says once, calmly, that the server has stayed silent, and takes it back when it answers.
    pub(super) fn tell_stall(&mut self) -> bool {
        let pages = rune::Tracked::untracked(&self.pages);
        if pages.stall == Stall::Quiet && pages.pool.as_ref().is_none_or(|p| !p.is_stalled()) {
            return false;
        }
        // A connection drop or an unsent prompt already has an inline status. A slow page
        // read from the same outage must not also cover the composer with a waiting toast.
        let silent = if self.unsent.waiting_for_link() || crate::reconnect::down(self) {
            None
        } else {
            rune::Tracked::untracked(&self.pages).pool.as_ref().and_then(Pages::stalled_for)
        };
        let after = rune::Tracked::untracked(&self.pages).stall_after.unwrap_or(STALL_AFTER);
        let cur = rune::Tracked::untracked(&self.pages).stall;
        match (silent, cur) {
            (Some(for_how_long), Stall::Quiet) if for_how_long >= after => {
                self.pages.stall = Stall::Told { toast: crate::status_toast::waiting(self, STILL_TRYING) };
                true
            }
            (None, Stall::Told { toast }) => {
                self.pages.stall = Stall::Quiet;
                crate::status_toast::dismiss_id(self, toast);
                true
            }
            _ => false,
        }
    }

    /// The event stream is back: the silence is over, whatever the open session's read says.
    pub(crate) fn stream_back(&mut self) {
        if let Some(pool) = &rune::Tracked::untracked(&self.pages).pool {
            pool.forgive();
        }
        self.tell_stall();
    }

    pub(crate) fn stream_lost(&self) {
        if let Some(pool) = &rune::Tracked::untracked(&self.pages).pool {
            pool.clear_ready();
        }
    }

    pub(super) fn schedule_history(&mut self, page: &Page, tx: &mut rune::Tx) {
        let id = &page.key.id;
        if self.route == crate::Route::here(id.clone()) && !page.history {
            if page.cursor.is_none() {
                // Only stamp `History::Exhausted` from an authoritative, non-empty, non-stale
                // newest page when no newer explicit read is in flight, so cached/speculative or
                // empty pre-prompt reads can never lock out a real server cursor arriving next.
                let authoritative = page.explicit_open
                    && !page.stubs.is_empty()
                    && !crate::reconnect::down(self)
                    && self.pages.pool.as_ref().is_none_or(|pool| page.epoch == pool.epoch() && !pool.is_fetching_newest(id))
                    && self.page_key(id).updated <= page.key.updated;
                if !authoritative {
                    return;
                }
            }
            // Give the latest page its first frame before expanding history, or mark short
            // complete sessions `Exhausted` immediately once an authoritative read lands.
            let id = id.clone();
            let oldest = crate::context_window::oldest_position(&page.stubs);
            self.step_history(
                &id,
                HistoryEvent::Latest { key: page.key.clone(), cursor: page.cursor.as_deref(), oldest, now: Instant::now() },
                tx,
            );
        }
    }

    /// Steps `id`'s history and carries out what it asks for. True when what shows changed.
    pub(super) fn step_history(&mut self, id: &str, event: HistoryEvent<'_>, tx: &mut rune::Tx) -> bool {
        let server = self.pages.server().to_owned();
        let effects = self.pages.histories.step(&server, id, event);
        if is_timed_history(self.pages.histories.get(&server, id)) {
            self.pages.has_timed.set(true);
        }
        let mut changed = false;
        for effect in effects {
            match effect {
                HistoryEffect::Read { key, cursor, limit } => {
                    let key = key.unwrap_or_else(|| self.page_key(id));
                    if let Some(pages) = &self.pages.pool {
                        pages.history(key, cursor, limit);
                    }
                }
                HistoryEffect::WakeAfter(after) => tx.wake_after(after),
                HistoryEffect::Settle => {
                    if self.route == crate::Route::here(id.to_owned()) {
                        session_view::jump::settle(self, tx);
                    }
                }
                HistoryEffect::Repaint => changed = true,
            }
        }
        changed
    }

    /// Adopts a sole-owner `OwnedPage` delivered from `pool.results` with zero-clone move,
    /// preserving full `open_now` initialization when a restored/imported routed session lands its
    /// first page before `read_shown_session` runs, and upgrading speculative prefetches.
    pub(super) fn land_polled_page(&mut self, owned: Box<super::OwnedPage>, tx: &mut rune::Tx) {
        let id = owned.page.key.id.clone();
        let routed = self.route == crate::Route::here(id.clone());
        let had_transcript = self.transcripts.contains_key(&id);
        let needs_open = routed
            && !owned.page.history
            && !had_transcript
            && self.opening.is_none()
            && self.live()
            && !self.queue.starts.has(&id)
            && self.launch.shown_read.as_deref() != Some(id.as_str());
        let speculative_routed = routed && !owned.page.explicit_open && !owned.page.history;
        if needs_open {
            self.close_picker(false);
            crate::pill_menu::dismiss(self);
            self.launch.shown_read = Some(id.clone());
            self.open_now(&id, tx);
        }
        self.show_page_owned(*owned, false, tx);
        if speculative_routed
            && self.live()
            && !self.queue.starts.has(&id)
            && !self.pages.sync.live(&id)
            && !self.pages.has_pending_or_ready(&id)
            && let Some(pool) = &self.pages.pool
        {
            pool.request(self.page_key(&id), true);
        }
    }

    /// The loading row's Retry: the session's messages are read again.
    pub fn retry_open(&mut self, id: &str, tx: &mut rune::Tx) {
        *self.opening = None;
        self.launch.shown_read = None;
        self.begin_open(id, tx);
    }

    /// Drops a `DeliveredOutcome` produced under an older connection epoch before send
    /// reconciliation, transcript merging, or error handling, while requeuing any foreground/history
    /// read still awaited and unpinning obsolete `Ready` slots for normal eviction.
    pub(super) fn discard_obsolete_delivered(&mut self, outcome: super::DeliveredOutcome, tx: &mut rune::Tx) -> bool {
        let (id, read_of, explicit_open) = match outcome {
            super::DeliveredOutcome::Direct(owned) => {
                let meta = (owned.page.key.id.clone(), owned.page.read_of.clone(), owned.page.explicit_open);
                opencode_ui::drop_off_ui(owned);
                meta
            }
            super::DeliveredOutcome::Ready { slot_id, key, explicit_open, read_of } => {
                if let Some(pool) = &self.pages.pool {
                    pool.settle_unadopted_delivery(slot_id);
                }
                (key.id, read_of, explicit_open)
            }
            super::DeliveredOutcome::Err((key, read_of, explicit_open, _)) => (key.id, read_of, explicit_open),
        };
        match read_of {
            super::bridge::ReadOf::Newest => {
                let awaiting_open = self.opening.as_ref().is_some_and(|o| o.id == id && !o.received() && o.error().is_none());
                let is_active = self.route == crate::Route::here(id.clone()) || awaiting_open;
                if is_active
                    && (awaiting_open || (explicit_open && !crate::reconnect::down(self)))
                    && !self.queue.starts.has(&id)
                    && let Some(pages) = &self.pages.pool
                {
                    crate::windows::peer::watch_session(self, &id);
                    pages.request(self.page_key(&id), true);
                } else if explicit_open
                    && !crate::reconnect::down(self)
                    && !self.queue.starts.has(&id)
                    && self.transcripts.contains_key(&id)
                    && self.transcript_edits.has_unhealed_gap(&id)
                {
                    self.reload_session(&id);
                }
                false
            }
            super::bridge::ReadOf::Before(cursor) => {
                if self.pages.bridges.get(&id).is_some_and(|h| h.awaits(&cursor)) {
                    self.pages.remove_bridge(&id);
                    if let Some(pages) = &self.pages.pool {
                        pages.evict_ready(&id);
                    }
                    let relevant = self.route == crate::Route::here(id.clone())
                        || self.opening.as_ref().is_some_and(|o| o.id == id)
                        || self.transcripts.contains_key(&id);
                    if relevant && !crate::reconnect::down(self) && !self.queue.starts.has(&id) {
                        self.reload_session(&id);
                    }
                }
                let changed = self.step_history(&id, super::machines::HistoryEvent::Discarded { sent: &cursor, now: rune::time::Instant::now() }, tx);
                if changed && rune::Tracked::untracked(&self.timeline_fx.ends).due(&id) {
                    tx.wake_after(std::time::Duration::ZERO);
                }
                changed
            }
            super::bridge::ReadOf::One(_) => {
                if !crate::reconnect::down(self) && self.route == crate::Route::here(id.clone()) {
                    self.hydrate_loaded(&id);
                }
                false
            }
        }
    }
}

/// How long the pointer must rest on a row before hover-triggered prefetch fires, so trackpad
/// flings scrolling dozens of rows under a stationary cursor never trigger prefetch/plugin storms.
const HOVER_PREFETCH_DELAY_SECS: f64 = 0.12;
const HOVER_PREFETCH_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x686f_7670_7265_6674);

/// Whether `key` has the `"{id}~{8-lowercase-hex}"` shape produced by [`crate::tabs::session_uid`]
/// for non-sidecar servers (so a closed/unresolvable remote tab UID is never mistaken for a raw
/// session ID when `App::tab(key)` returns `None`).
fn is_remote_tab_uid(key: &str) -> bool {
    key.rsplit_once('~').is_some_and(|(id, hex)| {
        !id.is_empty()
            && hex.len() == 8
            && hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum HoverTarget { Session, Detail }

#[derive(Clone, Debug, Default, PartialEq)]
enum HoverPrefetchState {
    #[default]
    Idle,
    Pending {
        key: String,
        server: opencode_kit::servers::ServerKey,
        id: String,
        target: HoverTarget,
        due: f64,
    },
}

enum HoverPrefetchEvent<'a> {
    Enter {
        key: &'a str,
        server: opencode_kit::servers::ServerKey,
        id: &'a str,
        target: HoverTarget,
        now: f64,
    },
    Leave {
        key: &'a str,
    },
    Clear,
    Tick {
        now: f64,
    },
}

enum HoverPrefetchEffect {
    None,
    WakeAt(f64),
    CancelWake,
    Prefetch {
        target: HoverTarget,
        key: String,
        server: opencode_kit::servers::ServerKey,
        id: String,
    },
}

fn step_hover_prefetch(state: &mut HoverPrefetchState, event: HoverPrefetchEvent<'_>) -> HoverPrefetchEffect {
    match event {
        HoverPrefetchEvent::Enter { key, server, id, target, now } => {
            let due = now + HOVER_PREFETCH_DELAY_SECS;
            *state = HoverPrefetchState::Pending {
                key: key.to_owned(),
                server,
                id: id.to_owned(),
                target,
                due,
            };
            HoverPrefetchEffect::WakeAt(due)
        }
        HoverPrefetchEvent::Leave { key } => {
            if matches!(state, HoverPrefetchState::Pending { key: pending, .. } if pending == key) {
                *state = HoverPrefetchState::Idle;
                HoverPrefetchEffect::CancelWake
            } else {
                HoverPrefetchEffect::None
            }
        }
        HoverPrefetchEvent::Clear => {
            if matches!(state, HoverPrefetchState::Pending { .. }) {
                *state = HoverPrefetchState::Idle;
                HoverPrefetchEffect::CancelWake
            } else {
                HoverPrefetchEffect::None
            }
        }
        HoverPrefetchEvent::Tick { now } => match state {
            HoverPrefetchState::Idle => HoverPrefetchEffect::None,
            HoverPrefetchState::Pending { due, .. } if now + 1e-6 < *due => HoverPrefetchEffect::WakeAt(*due),
            HoverPrefetchState::Pending { .. } => {
                let HoverPrefetchState::Pending { server, id, target, key, .. } = std::mem::take(state) else { unreachable!() };
                HoverPrefetchEffect::Prefetch { server, id, target, key }
            }
        },
    }
}

/// Untracked debouncer for pointer-hover session prefetches (`RefCell` keeps transient hover
/// enter/leave transitions from bumping `Tracked` or triggering view commits).
#[derive(Default)]
pub(crate) struct HoverPrefetch(std::cell::RefCell<HoverPrefetchState>);

impl HoverPrefetch {
    pub(crate) fn is_pending(&self) -> bool {
        matches!(*self.0.borrow(), HoverPrefetchState::Pending { .. })
    }
}

pub(crate) static HOVER_PREFETCH: opencode_kernel::Slot<HoverPrefetch> = opencode_kernel::Slot::new();

fn apply_hover_prefetch(s: &crate::App, effect: HoverPrefetchEffect, tx: &mut rune::Tx) {
    match effect {
        HoverPrefetchEffect::None => {}
        HoverPrefetchEffect::WakeAt(due) => tx.wake_at_key(HOVER_PREFETCH_WAKE_KEY, due),
        HoverPrefetchEffect::CancelWake => tx.cancel_wake(HOVER_PREFETCH_WAKE_KEY),
        HoverPrefetchEffect::Prefetch { server, id, target, key } => {
            if *crate::servers::runtime::active(s) == server {
                match target {
                    HoverTarget::Session => s.prefetch_session_id(&id),
                    HoverTarget::Detail => s.prefetch_detail(&id, &key),
                }
            }
        }
    }
}

pub(crate) fn poll_hover_prefetch(s: &mut crate::App, now: f64, tx: &mut rune::Tx) -> bool {
    let effect = {
        let mut st = s.kernel.slots.untracked(&HOVER_PREFETCH).0.borrow_mut();
        step_hover_prefetch(&mut st, HoverPrefetchEvent::Tick { now })
    };
    apply_hover_prefetch(s, effect, tx);
    false
}