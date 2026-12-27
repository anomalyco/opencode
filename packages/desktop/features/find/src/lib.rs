//! Find in a session (⌘F): Desktop's `TimelineSearchBar` and `createTimelineSearchController`
//! (`session/timeline/search-bar.tsx`, `search-controller.ts`).
//!
//! Matches are indexed across the whole visible transcript (mounted or not), cached per message
//! so streaming replies only re-scan the changed part, and hashed per row so `rune::memo` only
//! rebuilds mounted rows whose highlights or active match actually changed.
//!
//! All crate entrypoints operate on non-generic `&dyn FindHost` / `&mut dyn FindHost`, keeping
//! thin `H: FindHost + 'static` wrappers strictly at `rune::El` / `MenuItem` callback boundaries
//! in [`view`].

#![forbid(unsafe_code)]

mod anchor;
pub mod machine;
pub mod matches;
pub mod preview;
pub mod scan;
pub mod transcript_index;
pub mod view;

use std::borrow::Cow;
use std::sync::Arc;

use opencode_kit::model::Transcript;
use opencode_ui::keymap::Bind;
use rune::{HighlightLayoutBatch, Key, KeyEvent, Latest, TextEdit, Tx, WakeKey, Waker};
use session_view::disclosure::Disclosures;

use machine::{CopyWake, OpenWarmup};
pub use machine::{Anchor, Effect, Event, OpenFind, State, WakeEffect, transition};

/// Replaceable, cancellable per-window wake key for deferred empty-query open warmup (`"findopdf"`).
pub(crate) const FIND_OPEN_DEFER_WAKE_KEY: WakeKey = WakeKey::new(0x6669_6e64_6f70_6466);
/// Replaceable, cancellable per-window wake key for incremental transcript copy slices (`"findcpy0"`).
pub(crate) const FIND_COPY_WAKE_KEY: WakeKey = WakeKey::new(0x6669_6e64_6370_7930);

/// Wake cancellations deferred when `sync_index` runs without `&mut Tx`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PendingCancel { #[default] None, OpenDefer, Copy, Both }

impl PendingCancel {
    pub(crate) fn record(&mut self, effect: WakeEffect) {
        *self = match (*self, effect) {
            (Self::None, WakeEffect::CancelOpenDefer) => Self::OpenDefer,
            (Self::None, WakeEffect::CancelCopy) => Self::Copy,
            (Self::Copy, WakeEffect::CancelOpenDefer) | (Self::OpenDefer, WakeEffect::CancelCopy) => Self::Both,
            (cur, _) => cur,
        };
    }
}
pub use matches::{ACTIVE_KEY, markdown_mark, seek_active, text_mark, unfold_if_hidden};
pub use preview::{HoverZone, Preview, PreviewEffect, PreviewEvent, PreviewMode, Zone};
use scan::{Answer, Copying};
pub use scan::sync_index;
pub use transcript_index::{Index, KEY_BUDGET, Kind, Results, RowHit, Source, TranscriptIndex, retire, row_hash};
pub use view::{bar, menu_items, preview_overlay};

/// Host callback receiving a batched post-layout highlight geometry read for viewport anchoring.
pub type HighlightBatchCallback = Box<dyn FnOnce(&mut dyn FindHost, HighlightLayoutBatch, &mut Tx)>;

/// Object-safe host boundary for session timeline Find (`⌘F` / `Ctrl+F`).
pub trait FindHost: opencode_kernel::AppEnv {
    fn find(&self) -> &Find;
    fn find_mut(&mut self) -> &mut Find;

    /// Whether the window is currently on Home (where `⌘F` / Edit › Find focuses Home search).
    fn is_home(&self) -> bool {
        false
    }

    /// Loaded transcript for `session`, if any.
    fn transcript(&self, session: &str) -> Option<&Transcript>;
    /// Unpacks any local cold transcript chunks before scanning `session` (Ctrl/Cmd+F, Edit › Find).
    fn prepare_full_transcript(&mut self, _session: &str) {}
    /// Monotonic version that changes whenever `session`'s transcript changes.
    fn transcript_version(&self, session: &str) -> u64;
    /// Stable identity of the host's active transcript store, disambiguating identical session IDs
    /// across different servers or stores.
    fn transcript_source_id(&self) -> u64 {
        0
    }
    /// Revert point message ID for `session`, if any (`SessionInfo::revert`).
    fn session_revert(&self, _session: &str) -> Option<&str> {
        None
    }
    /// Whether `session`'s active run has been locally stopped by the user.
    fn is_session_stopped(&self, _session: &str) -> bool {
        false
    }
    /// Whether a plugin renders fenced code blocks of `language` (e.g. `"ui"` for Rune UI outlines).
    fn code_block_lang(&self, language: &str) -> bool {
        language == "ui"
    }

    /// Prompt text as shown in user bubble `id` (e.g. with `@` mention tokens formatted).
    fn bubble_text<'a>(&self, _id: &str, body: &'a str) -> Cow<'a, str> {
        Cow::Borrowed(body)
    }

    /// Timeline disclosure states (used to unfold long user prompts hiding an active match).
    fn expanded(&self) -> &Disclosures;
    fn expanded_mut(&mut self) -> &mut Disclosures;
    /// Whether long user prompts are folded in the timeline.
    fn fold_user_messages(&self) -> bool {
        true
    }
    /// Whether `User message Markdown` (`⌘⇧K` › Timeline) is enabled.
    fn user_markdown_enabled(&self) -> bool {
        session_view::user_markdown::enabled()
    }
    /// Whether fenced code blocks soft-wrap in the timeline (matches `fold::view` height checks).
    fn wrap_code_blocks(&self) -> bool {
        false
    }
    /// Whether Find match previews are enabled.
    fn find_previews_enabled(&self) -> bool {
        false
    }

    /// Mutable access to the composer's focused flag (cleared when Find opens and focuses its input).
    fn composer_focused_mut(&mut self) -> &mut bool;

    /// Keys of timeline rows currently visible on screen for `session` (from its last drawn frame).
    fn visible_timeline_rows(&self, _session: &str) -> Vec<String> {
        Vec::new()
    }
    /// Borrows the keys of timeline rows currently visible on screen for `session` without cloning.
    /// Defaults to forwarding [`Self::visible_timeline_rows`] for external implementors.
    fn with_visible_timeline_rows(&self, session: &str, visit: &mut dyn FnMut(&[String])) {
        let rows = self.visible_timeline_rows(session);
        visit(&rows);
    }
    /// Nearest timeline row keys `(prev_before_viewport, next_after_viewport)` satisfying `accept`
    /// when `visible_timeline_rows(session)` contains only non-indexed rows (e.g. a tall tool group).
    fn surrounding_timeline_rows(
        &self,
        _session: &str,
        _accept: &dyn Fn(&str) -> bool,
    ) -> (Option<String>, Option<String>) {
        (None, None)
    }
    /// Sticky session header height (`HEADER_H` or `0.0`) covering the top of `scroll-{session}`.
    fn timeline_header_inset(&self, _session: &str) -> f32 {
        0.0
    }
    /// Last drawn rect `[x, y, w, h]` of `scroll-{session}` in window points.
    fn timeline_view_drawn_rect(&self, _session: &str) -> Option<[f32; 4]> {
        None
    }
    /// Last drawn rect `[x, y, w, h]` of timeline row `row_key` in window points.
    fn timeline_row_drawn_rect(&self, _session: &str, _row_key: &str) -> Option<[f32; 4]> {
        None
    }
    /// Schedules a batched post-layout geometry read for `keys` inside `scroll-{session}`,
    /// returning `true` when queued.
    fn read_timeline_highlights(
        &mut self,
        _session: &str,
        _keys: Vec<String>,
        _tx: &mut Tx,
        _done: HighlightBatchCallback,
    ) -> bool {
        false
    }
    /// Last laid-out timeline viewport rect `[x, y, w, h]` in window points.
    fn timeline_view_rect(&self) -> Option<[f32; 4]> {
        None
    }
    /// Last laid-out session page rect `[x, y, w, h]` in window points.
    fn timeline_page_rect(&self) -> Option<[f32; 4]> {
        None
    }
    /// Whether the active session's timeline (and its Find bar) is currently shown.
    /// In narrow windows this is false while a panel tab (such as Changes or Terminal) is active.
    fn timeline_visible(&self) -> bool {
        true
    }
    /// Ensures the active session's timeline is visible before Find opens (for example switching
    /// back from a narrow-window panel tab and closing narrow drawers covering the conversation).
    fn reveal_timeline(&mut self, _session: &str, _tx: &mut Tx) {}

    /// Whether `session` may still have older unloaded transcript pages above the loaded slice.
    fn has_unloaded_older_messages(&self, _session: &str) -> bool {
        false
    }
    /// Requests the next older page of messages for `session`.
    fn read_older_messages(&mut self, _session: &str, _tx: &mut Tx) {}

    /// Whether the Settings overlay is currently open (suspends Find shortcuts and index syncing).
    fn settings_open(&self) -> bool {
        false
    }
    /// Whether a session is still opening (suspends Find shortcuts).
    fn session_opening(&self) -> bool {
        false
    }
    /// Closes any open inline picker before Find opens.
    fn close_picker(&mut self) {}
    /// Focuses Home's session search input (`⌘F` / Edit › Find on Home).
    fn focus_home_search(&mut self, _tx: &mut Tx) {}
    /// Fallback handler for unhandled keys inside the Find input (e.g. switcher & global shortcuts).
    fn handle_input_fallback_key(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool {
        false
    }

    /// BCP-47 language tag used for locale-aware search folding (e.g. Turkish/Azerbaijani `I`).
    fn search_fold_language(&self) -> &str {
        opencode_i18n::locale().tag()
    }
    /// Monotonic root view-build counter used to defer empty-query open warmup past the opening frame.
    fn view_runs(&self) -> u64 {
        0
    }
}

#[derive(Default)]
pub struct Find {
    pub state: State,
    pub input: TextEdit,

    pub(crate) indexer: Latest<Arc<Index>>,
    pub(crate) matcher: Latest<(u64, String, Arc<Results>)>,
    pub(crate) pending_cancel: PendingCancel,
}

impl Find {
    pub fn set_waker(&mut self, waker: Waker) {
        self.indexer.set_waker(waker.clone());
        self.matcher.set_waker(waker);
    }

    pub fn is_open(&self) -> bool {
        matches!(self.state, State::Open(_))
    }

    pub fn is_focused(&self) -> bool {
        self.is_open() && self.input.focused
    }

    pub(crate) fn open(&self) -> Option<&OpenFind> {
        match &self.state {
            State::Open(open) => Some(open),
            State::Closed => None,
        }
    }

    pub(crate) fn open_mut(&mut self) -> Option<&mut OpenFind> {
        match &mut self.state {
            State::Open(open) => Some(open),
            State::Closed => None,
        }
    }

    /// A closed Find holds nothing: cancel its workers and retire uniquely-owned pipeline buffers
    /// off-thread when they reach the 64 KiB threshold.
    pub(crate) fn finish_close(&mut self, open: Box<OpenFind>) {
        self.input.clear();
        self.indexer.cancel();
        self.matcher.cancel();
        let OpenFind {
            session,
            checked,
            copying,
            source,
            index,
            answer,
            matching,
            anchor,
            source_id: _,
            active: _,
            indexing: _,
            preview: _,
            warmup: _,
            copy_wake: _,
        } = *open;
        let matching_query = match matching {
            scan::Matching::Idle => None,
            scan::Matching::Running { query, .. } => Some(query),
        };
        let anchor_msg = match anchor {
            Anchor::Message(msg) => Some(msg),
            _ => None,
        };
        let checked_session = checked.map(|((_, s, _, _), _)| s);
        let extra_bytes = session
            .capacity()
            .saturating_add(checked_session.as_ref().map_or(0, String::capacity))
            .saturating_add(matching_query.as_ref().map_or(0, String::capacity))
            .saturating_add(anchor_msg.as_ref().map_or(0, String::capacity));
        scan::retire_pipeline_with(
            copying,
            source,
            index,
            answer,
            (session, checked_session, matching_query, anchor_msg),
            extra_bytes,
        );
    }

    pub fn query(&self) -> &str {
        self.input.text.trim()
    }

    pub fn count(&self) -> usize {
        self.results().map_or(0, |r| r.total)
    }

    /// The worker is still matching the rows off screen: the count isn't known yet.
    pub fn counting(&self) -> bool {
        self.open().is_some_and(|o| matches!(o.answer, Answer::Waiting { .. } | Answer::Partial { .. }))
    }

    pub fn active_index(&self) -> usize {
        let active = self.open().map_or(0, |o| o.active);
        active.min(self.count().saturating_sub(1))
    }

    pub fn preview_open(&self) -> bool {
        self.open().is_some_and(|o| o.preview.is_open())
    }

    pub fn preview_pinned(&self) -> bool {
        self.open().is_some_and(|o| o.preview.is_pinned())
    }

    pub(crate) fn preview_count(&self) -> usize {
        self.complete_results().map_or(0, |r| r.total)
    }

    pub fn preview_index(&self) -> Option<usize> {
        let total = self.preview_count();
        if total == 0 {
            return None;
        }
        Some(self.open()?.preview.index()?.min(total - 1))
    }

    pub(crate) fn preview_lit(&self) -> Option<(Box<str>, usize)> {
        let (h, local) = self.complete_results()?.locate(self.preview_index()?)?;
        Some((h.key.clone(), local))
    }

    /// Approximate owned heap bytes retained by Find (query input, open source copy, transcript
    /// search index, and current match results, deduplicating shared `Arc<Source>`).
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self.input.text.capacity();
        let Some(open) = self.open() else { return total };
        total = total
            .saturating_add(std::mem::size_of::<OpenFind>())
            .saturating_add(open.session.capacity())
            .saturating_add(open.checked.as_ref().map_or(0, |((_, s, _, _), _)| s.capacity()));
        match &open.copying {
            Copying::Idle => {}
            Copying::Running { next, .. } | Copying::Done(next) => {
                total = total.saturating_add(next.estimated_bytes());
            }
        }
        if let Some(idx) = &open.index {
            total = total
                .saturating_add(std::mem::size_of::<Index>())
                .saturating_add(idx.estimated_bytes());
        }
        if let Some(src) = &open.source
            && !open.index.as_ref().is_some_and(|idx| Arc::ptr_eq(src, &idx.source))
        {
            total = total
                .saturating_add(std::mem::size_of::<Source>())
                .saturating_add(src.estimated_bytes());
        }
        match &open.answer {
            Answer::None => {}
            Answer::Waiting { query } => total = total.saturating_add(query.capacity()),
            Answer::Partial { query, results } | Answer::Complete { query, results, .. } => {
                total = total
                    .saturating_add(query.capacity())
                    .saturating_add(std::mem::size_of::<Results>())
                    .saturating_add(results.estimated_bytes());
                let shared = open.source.as_ref().is_some_and(|s| Arc::ptr_eq(s, &results.source))
                    || open.index.as_ref().is_some_and(|i| Arc::ptr_eq(&i.source, &results.source));
                if !shared {
                    total = total
                        .saturating_add(std::mem::size_of::<Source>())
                        .saturating_add(results.source.estimated_bytes());
                }
            }
        }
        if let scan::Matching::Running { query, .. } = &open.matching {
            total = total.saturating_add(query.capacity());
        }
        if let Anchor::Message(m) = &open.anchor {
            total = total.saturating_add(m.capacity());
        }
        total
    }
}

/// Connects the window waker to Find's background index and match workers.
pub fn setup(s: &mut dyn FindHost, waker: Waker) {
    s.find_mut().set_waker(waker);
}

/// Whether the Find bar is open and its input field holds keyboard focus.
pub fn is_focused(s: &dyn FindHost) -> bool {
    s.find().is_focused()
}

pub(crate) fn run_wake_effect(effect: WakeEffect, tx: &mut Tx) {
    match effect {
        WakeEffect::ArmOpenDeferNow => tx.wake_after_key(FIND_OPEN_DEFER_WAKE_KEY, std::time::Duration::ZERO),
        WakeEffect::ArmOpenDeferAt(due) => tx.wake_at_key(FIND_OPEN_DEFER_WAKE_KEY, due),
        WakeEffect::CancelOpenDefer => tx.cancel_wake(FIND_OPEN_DEFER_WAKE_KEY),
        WakeEffect::ArmCopyNow => tx.wake_after_key(FIND_COPY_WAKE_KEY, std::time::Duration::ZERO),
        WakeEffect::CancelCopy => tx.cancel_wake(FIND_COPY_WAKE_KEY),
    }
}

fn flush_pending_cancels(s: &mut dyn FindHost, tx: &mut Tx) {
    let pending = s.find().pending_cancel;
    if pending == PendingCancel::None { return; }
    s.find_mut().pending_cancel = PendingCancel::None;
    if matches!(pending, PendingCancel::OpenDefer | PendingCancel::Both) { tx.cancel_wake(FIND_OPEN_DEFER_WAKE_KEY); }
    if matches!(pending, PendingCancel::Copy | PendingCancel::Both) { tx.cancel_wake(FIND_COPY_WAKE_KEY); }
}

/// Steps Find's machine and carries out what it asks.
pub(crate) fn apply_event(s: &mut dyn FindHost, event: Event<'_>, tx: &mut Tx) {
    flush_pending_cancels(s, tx);
    let switching = match &event {
        Event::Open { source_id, session } | Event::SessionChanged { source_id, session } => {
            s.find().open().is_some_and(|o| (o.source_id, o.session.as_str()) != (*source_id, *session))
        }
        _ => false,
    };
    if switching {
        let f = s.find_mut();
        f.indexer.cancel();
        f.matcher.cancel();
        if let Some(open) = f.open_mut() {
            scan::retire_pipeline(open);
        }
    }
    let effects = s.find_mut().state.step(event);
    for effect in effects {
        match effect {
            Effect::FocusInput => {
                *s.composer_focused_mut() = false;
                let input = &mut s.find_mut().input;
                input.focused = true;
                let len = input.text.len();
                input.set_selection(0, len);
            }
            // Desktop leaves nothing focused once the bar closes, by Escape or its button
            // (`blur-input`; `esc-find`).
            Effect::BlurInput => {
                let input = &mut s.find_mut().input;
                input.focused = false;
                input.cancel_composition();
                // The bar's field leaves the tree: under a screen reader return to the session heading instead of limbo.
                if tx.system_screen_reader() { tx.return_focus("title-heading", false); } else { tx.blur(); }
            }
            Effect::Reveal => seek_active(s, tx),
            Effect::RequestPoll => tx.request_poll(),
            Effect::Release(open) => s.find_mut().finish_close(open),
            // `retire_pipeline` already drained superseded session state before `step`.
            Effect::RetireAnswer(_) => {}
            Effect::Preview(effect) => preview::run_effect(effect, tx),
            Effect::Wake(effect) => run_wake_effect(effect, tx),
        }
    }
}

fn set_warmup(s: &mut dyn FindHost, next: OpenWarmup, wake: Option<WakeEffect>, tx: &mut Tx) {
    let changed = s.find().open().is_some_and(|o| o.warmup != next);
    if changed && let Some(open) = s.find_mut().open_mut() { open.warmup = next; }
    if let Some(effect) = wake { run_wake_effect(effect, tx); }
}

fn sync_copy_wake(s: &mut dyn FindHost, copy_advanced: bool, tx: &mut Tx) {
    let Some((running, armed)) = s.find().open().map(|o| {
        (copy_advanced && matches!(o.copying, Copying::Running { .. }), o.copy_wake == CopyWake::Armed)
    }) else { return };
    if running {
        if !armed && let Some(open) = s.find_mut().open_mut() { open.copy_wake = CopyWake::Armed; }
        // Always re-arm on an advancing slice: Rune drains a due wake when the frame begins.
        run_wake_effect(WakeEffect::ArmCopyNow, tx);
    } else if armed {
        if let Some(open) = s.find_mut().open_mut() { open.copy_wake = CopyWake::Idle; }
        run_wake_effect(WakeEffect::CancelCopy, tx);
    }
}

pub(crate) fn sync_and_wake(s: &mut dyn FindHost, tx: &mut Tx) {
    flush_pending_cancels(s, tx);
    let current = scan::sync_session(s, Some(tx));
    let paused = s.settings_open();
    let deferred = step_open_warmup(s, current.as_deref(), paused, tx);
    let advanced = !deferred && !paused && scan::sync_index_for(s, current, Some(tx));
    sync_copy_wake(s, advanced, tx);
}

fn step_open_warmup(s: &mut dyn FindHost, current: Option<&str>, paused: bool, tx: &mut Tx) -> bool {
    let (warmup, empty) = { let f = s.find(); (f.open().map_or(OpenWarmup::Ready, |o| o.warmup), f.query().is_empty()) };
    if warmup == OpenWarmup::Ready { return false; }
    let (mut next, deferred, wake) = if !empty {
        (OpenWarmup::NeedsPrepare, paused, warmup.is_deferred().then_some(WakeEffect::CancelOpenDefer))
    } else {
        let mut next = warmup;
        let (deferred, wake) = next.poll(s.view_runs(), tx.clock(), paused);
        (next, deferred, wake)
    };
    let prepare = !paused && !deferred && next == OpenWarmup::NeedsPrepare && current.is_some();
    if prepare { next = OpenWarmup::Ready; }
    set_warmup(s, next, wake, tx);
    if prepare && let Some(id) = current { s.prepare_full_transcript(id); }
    deferred
}

fn open_inner(s: &mut dyn FindHost, immediate: bool, sync_now: bool, tx: &mut Tx) {
    let Some(id) = s.active_session_id().map(str::to_owned) else { return };
    s.reveal_timeline(&id, tx);
    s.close_picker();
    let source_id = s.transcript_source_id();
    apply_event(s, Event::Open { source_id, session: &id }, tx);
    let (empty, paused) = (s.find().query().is_empty(), s.settings_open());
    let (warmup, cold) = s.find().open().map_or((OpenWarmup::Ready, false), |o| {
        (o.warmup, o.index.is_none() && matches!(o.indexing, scan::Indexing::Idle) && matches!(o.copying, Copying::Idle))
    });
    if !immediate && empty && cold {
        if paused {
            set_warmup(s, OpenWarmup::NeedsPrepare, warmup.is_deferred().then_some(WakeEffect::CancelOpenDefer), tx);
        } else if !warmup.is_deferred() {
            let view_run = s.view_runs();
            set_warmup(s, OpenWarmup::Pending { view_run }, Some(WakeEffect::ArmOpenDeferNow), tx);
        }
    } else {
        set_warmup(s, OpenWarmup::Ready, warmup.is_deferred().then_some(WakeEffect::CancelOpenDefer), tx);
        s.prepare_full_transcript(&id);
        if sync_now { sync_and_wake(s, tx); }
    }
    tx.instant();
}

/// Opens Find in the active session (or focuses and selects its query when already open).
pub fn open(s: &mut dyn FindHost, tx: &mut Tx) {
    open_inner(s, false, true, tx);
}

/// Opens Find on `query` with message `message`'s first match lit and in view once the
/// matches are known: a search result's jump to what matched.
pub fn open_at(s: &mut dyn FindHost, query: &str, message: &str, tx: &mut Tx) {
    open_inner(s, true, false, tx);
    if !s.find().is_open() {
        return;
    }
    s.find_mut().input.replace_text(query.to_owned());
    if s.find().query().is_empty() {
        apply_event(s, Event::QueryChanged { empty: true }, tx);
    } else {
        apply_event(s, Event::TargetMessage { message }, tx);
    }
    sync_and_wake(s, tx);
}

/// Edit › Find menu action: opens session Find on a session route, or focuses Home search on Home.
pub fn open_from_menu(s: &mut dyn FindHost, tx: &mut Tx) {
    if s.active_session_id().is_some() {
        open(s, tx);
    } else if s.is_home() {
        s.focus_home_search(tx);
    }
}

/// Closes Find, clearing the query and highlights; nothing keeps the focus.
pub fn close(s: &mut dyn FindHost, tx: &mut Tx) {
    if !s.find().is_open() {
        return;
    }
    // The bar goes as it came, at once, and the header's crumbs take its room back with it.
    tx.instant();
    apply_event(s, Event::Close, tx);
}

/// Steps forward (`1`) or backward (`-1`) through the session's matches, wrapping around.
pub fn step(s: &mut dyn FindHost, delta: i32, tx: &mut Tx) {
    if !s.timeline_visible() {
        return;
    }
    sync_and_wake(s, tx);
    let count = s.find().count();
    if count == 0 && tx.system_screen_reader() && !s.find().counting() && !s.find().query().is_empty() {
        tx.announce(opencode_i18n::t!("dialog.jump.noMatches"), rune::LiveRegion::Polite);
    }
    apply_event(s, Event::Move { delta, count }, tx);
}

/// Called from `find-input`'s `on_input_change`: updates matches and anchors to the first actually
/// visible occurrence in the viewport (no scroll), else first below, else last above. Whitespace
/// that leaves the trimmed query unchanged keeps the current match.
pub fn typed(s: &mut dyn FindHost, tx: &mut Tx) {
    if s.find().open().is_some_and(|o| matches!(o.anchor, Anchor::Message(_))) {
        apply_event(s, Event::ClearTarget, tx);
    }
    let same = {
        let f = s.find();
        let q = f.query();
        if q.is_empty() {
            f.open().is_some_and(|o| {
                matches!(o.answer, Answer::None)
                    && o.active == 0
                    && matches!(o.anchor, Anchor::Settled)
                    && !o.preview.is_open()
                    && matches!(o.indexing, scan::Indexing::Idle)
                    && matches!(o.matching, scan::Matching::Idle)
            })
        } else {
            f.answered() == Some(q)
        }
    };
    if same {
        tx.instant();
        return;
    }
    let empty = s.find().query().is_empty();
    apply_event(s, Event::QueryChanged { empty }, tx);
    sync_and_wake(s, tx);
    if s.find().count() == 0 {
        tx.instant();
    }
}

/// Polls Find's background index/match workers, older-page target reads, and incremental row copy.
pub fn poll(s: &mut dyn FindHost, tx: &mut Tx) -> bool {
    flush_pending_cancels(s, tx);
    let landed = scan::land(s, tx);
    // Find opened on a message that isn't loaded: the page before the oldest loaded one is read,
    // as the reader's scroll to the top would, until the message is in or nothing is left.
    if scan::target_waits(s)
        && let Some(id) = s.active_session_id().map(str::to_owned)
    {
        s.read_older_messages(&id, tx);
    }
    if !s.find().is_open() {
        return landed;
    }
    let current = scan::sync_session(s, Some(tx));
    if !s.find().is_open() {
        return true;
    }
    let was = {
        let f = s.find();
        (f.open().and_then(|o| o.checked.as_ref().map(|c| c.1)), f.count(), f.counting())
    };
    let paused = s.settings_open();
    let deferred = step_open_warmup(s, current.as_deref(), paused, tx);
    let copy_advanced = !deferred && !paused && scan::sync_index_for(s, current, Some(tx));
    let reveal_ran = flush_pending_reveal(s, tx);
    let close_stale = (s.find().preview_open()
        && (!s.find_previews_enabled() || !s.timeline_visible() || paused))
        || (s.find().preview_pinned() && !s.find().input.focused);
    let preview_ran = if close_stale {
        preview::dispatch(s, PreviewEvent::Close, Some(tx))
    } else if s.find().open().and_then(|o| o.preview.closing_due()).is_some() {
        preview::dispatch(s, PreviewEvent::CloseDue { now: tx.clock() }, Some(tx))
    } else {
        false
    };
    // A copy under way goes on next frame only while syncing is actively advancing it
    // (opening Settings pauses syncing, so cancel the keyed wake instead of spinning while paused).
    sync_copy_wake(s, copy_advanced, tx);
    let f = s.find();
    let Some(open) = f.open() else {
        return true;
    };
    let copying = copy_advanced && matches!(open.copying, Copying::Running { .. });
    landed
        || reveal_ran
        || preview_ran
        || copying
        || (open.checked.as_ref().map(|c| c.1), f.count(), f.counting()) != was
}

fn flush_pending_reveal(s: &mut dyn FindHost, tx: &mut Tx) -> bool {
    let Some(open) = s.find().open() else { return false };
    // Keep the pending selection until the current transcript has been indexed. The old
    // answer and old index may still agree with each other while both are stale.
    if !matches!(open.copying, Copying::Idle) || !matches!(open.indexing, scan::Indexing::Idle) {
        return false;
    }
    match open.anchor {
        Anchor::PendingReveal if tx.input_waiting() => {
            apply_event(s, Event::DeferReveal, tx);
            true
        }
        Anchor::PendingReveal | Anchor::RevealAfterInput => {
            if !s.timeline_visible() {
                let active = s.find().active_index();
                apply_event(s, Event::AnchorSettled { active, scroll: false }, tx);
            } else if anchor::active_occurrence_still_valid(s) {
                apply_event(s, Event::CommitReveal, tx);
            } else {
                apply_event(s, Event::DeferViewport { ticket: None }, tx);
            }
            true
        }
        _ => false,
    }
}

/// Global Find shortcuts: ⌘F opens Find in a session or focuses session search on Home;
/// ⌘G and ⇧⌘G step while session Find is open.
pub fn shortcut(s: &mut dyn FindHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.settings_open() || s.session_opening() {
        return false;
    }
    if Bind::Find.matches_tx(ev, tx) {
        if s.active_session_id().is_some() {
            open(s, tx);
            return true;
        }
        if s.is_home() {
            s.focus_home_search(tx);
            return true;
        }
        return false;
    }
    let delta = [(Bind::FindNext, 1), (Bind::FindPrev, -1)].into_iter().find(|(b, _)| b.matches_tx(ev, tx));
    if let Some((_, d)) = delta.filter(|_| s.active_session_id().is_some() && s.find().is_open() && s.timeline_visible()) {
        step(s, d, tx);
        return true;
    }
    false
}

/// Escape when Find is open (outside a busy composer's stop).
pub fn dismiss_key(s: &mut dyn FindHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let take = ev.key == Key::Escape && s.find().is_open() && s.active_session_id().is_some() && s.timeline_visible();
    // Desktop leaves nothing focused once Escape closes the bar (`esc-find`).
    if take {
        if s.find_previews_enabled() && s.find().preview_pinned() {
            if preview::dispatch(s, PreviewEvent::Close, Some(tx)) {
                tx.instant();
            }
        } else {
            close(s, tx);
        }
    }
    take
}

/// Key handler for `find-input`.
pub fn input_key(s: &mut dyn FindHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.find().input.is_composing() {
        return false;
    }
    if ev.key == Key::Escape {
        if s.find_previews_enabled() && s.find().preview_pinned() {
            if preview::dispatch(s, PreviewEvent::Close, Some(tx)) {
                tx.instant();
            }
        } else {
            close(s, tx);
        }
        return true;
    }
    let m = ev.mods;
    if !m.alt && !m.cmd && !m.ctrl {
        let delta = match ev.key {
            Key::Enter => Some(if m.shift { -1 } else { 1 }),
            Key::Down if !m.shift => Some(1),
            Key::Up if !m.shift => Some(-1),
            _ => None,
        };
        if let Some(d) = delta {
            step(s, d, tx);
            return true;
        }
    }
    s.handle_input_fallback_key(ev, tx)
}
