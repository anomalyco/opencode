//! Incremental transcript row copying, background index/match scheduling, and result landing
//! for session timeline Find.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use opencode_kit::model::{Message, Part};
use rune::Tx;
use rune_kit::search::Fold;

use crate::anchor::{COLD_RETRIES, start_viewport_anchor};
use crate::machine::Anchor;
use crate::preview::PreviewEvent;
use crate::transcript_index::{
    Index, KEY_BUDGET, Kind, Results, Source, SourcePrefix, retire_arc_source, retire_if_large,
    retire_index, retire_pipeline_parts, retire_results, retire_source,
};
use crate::{Effect, Event, FindHost, OpenFind, State, apply_event};

/// What the matches are: none; waiting for the transcript's index to land; provisional matches on
/// screen while the worker matches the rest; or every row's, for the transcript of shape `shape`.
#[derive(Default)]
pub(crate) enum Answer {
    #[default]
    None,
    Waiting { query: String },
    Partial { query: String, results: Arc<Results> },
    Complete { query: String, shape: u64, results: Arc<Results> },
}

/// What a copy of the transcript is checked against: its transcript store id, session, version
/// (with whether it streams and whether outlines read as words) and how many messages show.
pub(crate) type CopyKey = (u64, String, u64, usize);

/// Rows copied a frame (`find_shape`): ~4 ms at 100,000 messages.
pub(crate) const COPY_BUDGET: usize = 16_384;
/// Maximum UTF-8 bytes copied per UI frame in [`copy_rows`] so giant prose/code turns never stall a frame.
pub(crate) const COPY_BYTE_BUDGET: usize = 256 * 1024;

pub(crate) struct CopyHashes { hash: DefaultHasher, extras_gen: u64, fp: Option<DefaultHasher> }

/// Find's copy of the open transcript's rows: none under way; under way, `done` messages read
/// and hashed as it goes; or done.
#[derive(Default)]
pub(crate) enum Copying {
    #[default]
    Idle,
    Running {
        source_id: u64,
        session: String,
        flags: u8,
        structural_rev: u64,
        first_id: Option<String>,
        last_copied_id: Option<String>,
        last_prompt: Option<u32>,
        next: Source,
        done: usize,
        hashes: Box<CopyHashes>,
    },
    Done(Source),
}

/// Find's index worker: idle, or making the index of transcript shape `shape`. It has its own
/// worker, so keys arriving faster than a large index builds never restart the build.
#[derive(Default, PartialEq)]
pub(crate) enum Indexing {
    #[default]
    Idle,
    Running { shape: u64 },
}

/// Find's match worker: idle, or matching `query` in the index of shape `shape`.
#[derive(Default, PartialEq)]
pub(crate) enum Matching {
    #[default]
    Idle,
    Running { shape: u64, query: String },
}

type LitSnapshot = (Box<str>, usize, Option<Vec<Range<usize>>>);

fn str_sig(s: &str, tag: Option<u64>) -> u64 {
    let b = s.as_bytes();
    let mut h = DefaultHasher::new();
    (b.len(), tag).hash(&mut h);
    if tag.is_none() && b.len() <= 4096 {
        b.hash(&mut h);
    } else {
        b[..b.len().min(32)].hash(&mut h);
        b[b.len().saturating_sub(32)..].hash(&mut h);
    }
    h.finish()
}

fn search_fold(s: &dyn FindHost) -> Fold {
    Fold::for_language(s.search_fold_language())
}

fn capture_lit(s: &dyn FindHost) -> (Option<LitSnapshot>, Option<(Box<str>, usize)>) {
    let f = s.find();
    let need_ranges = f
        .open()
        .is_some_and(|o| matches!(o.anchor, Anchor::PendingReveal | Anchor::RevealAfterInput));
    let lit = f.lit().map(|(h, local)| {
        let ranges = need_ranges.then(|| h.ranges.get(local).cloned()).flatten();
        (h.key.clone(), local, ranges)
    });
    (lit, f.lit_start())
}

fn retire_query(query: String) {
    let cap = query.capacity();
    retire_if_large(query, cap);
}

fn split_answer(answer: Answer) -> (Option<String>, Option<Arc<Results>>) {
    match answer {
        Answer::None => (None, None),
        Answer::Waiting { query } => (Some(query), None),
        Answer::Partial { query, results } | Answer::Complete { query, results, .. } => (Some(query), Some(results)),
    }
}

fn retire_answer(answer: Answer) {
    let (query, results) = split_answer(answer);
    if let Some(query) = query { retire_query(query); }
    if let Some(results) = results { retire_results(results); }
}

fn copying_bytes(copying: &Copying) -> usize {
    match copying {
        Copying::Idle => 0,
        Copying::Running { session, first_id, last_copied_id, next, .. } => next
            .estimated_bytes()
            .saturating_add(session.capacity())
            .saturating_add(first_id.as_ref().map_or(0, String::capacity))
            .saturating_add(last_copied_id.as_ref().map_or(0, String::capacity))
            .saturating_add(std::mem::size_of::<CopyHashes>()),
        Copying::Done(source) => source.estimated_bytes(),
    }
}

fn retire_copying(copying: Copying) {
    if !matches!(copying, Copying::Idle) {
        let bytes = copying_bytes(&copying);
        retire_if_large(copying, bytes);
    }
}

/// Retires pipeline buffers plus `extra` (sized by `extra_bytes`) via the 64 KiB ownership gate.
pub(crate) fn retire_pipeline_with<T: Send + 'static>(
    copying: Copying, source: Option<Arc<Source>>, index: Option<Arc<Index>>,
    answer: Answer, extra: T, extra_bytes: usize,
) {
    let empty = matches!(copying, Copying::Idle) && source.is_none() && index.is_none() && matches!(answer, Answer::None);
    if extra_bytes == 0 && empty { return; }
    let (query, results) = split_answer(answer);
    let bytes = extra_bytes
        .saturating_add(copying_bytes(&copying))
        .saturating_add(query.as_ref().map_or(0, String::capacity));
    retire_pipeline_parts((extra, copying, query), bytes, source, index, results);
}

/// Drains and retires superseded session pipeline state before a session-reset machine step.
pub(crate) fn retire_pipeline(open: &mut OpenFind) {
    retire_pipeline_with(
        std::mem::take(&mut open.copying), std::mem::take(&mut open.source),
        std::mem::take(&mut open.index), std::mem::take(&mut open.answer), (), 0,
    );
}

fn retire_landed(index: Option<Arc<Index>>, matched: Option<(u64, String, Arc<Results>)>) {
    if let Some(index) = index {
        retire_index(index);
    }
    if let Some((_, query, results)) = matched {
        retire_query(query);
        retire_results(results);
    }
}

fn clear_empty_query(s: &mut dyn FindHost, tx: Option<&mut Tx>, drop_copying: bool) {
    let (has_answer, has_copying, preview_open, unsettled) = match s.find().open() {
        Some(open) => (
            !matches!(open.answer, Answer::None),
            drop_copying && !matches!(open.copying, Copying::Idle),
            open.preview.is_open(),
            !matches!(open.anchor, Anchor::Settled),
        ),
        None => return,
    };
    if (has_answer || has_copying)
        && let Some(open) = s.find_mut().open_mut()
    {
        if has_answer {
            retire_answer(std::mem::take(&mut open.answer));
        }
        if has_copying {
            retire_copying(std::mem::take(&mut open.copying));
        }
    }
    if preview_open {
        crate::preview::dispatch(s, PreviewEvent::Close, tx);
    }
    if unsettled {
        drop(s.find_mut().state.step(Event::AnchorSettled { active: 0, scroll: false }));
    }
}

fn clear_answer_and_probe(s: &mut dyn FindHost, tx: Option<&mut Tx>) {
    let (has_answer, preview_open, has_pending_anchor) = match s.find().open() {
        Some(open) => (
            !matches!(open.answer, Answer::None),
            open.preview.is_open(),
            matches!(open.anchor, Anchor::Probing { .. } | Anchor::PendingReveal | Anchor::RevealAfterInput),
        ),
        None => return,
    };
    if has_answer
        && let Some(open) = s.find_mut().open_mut()
    {
        retire_answer(std::mem::take(&mut open.answer));
    }
    if preview_open {
        crate::preview::dispatch(s, PreviewEvent::Close, tx);
    }
    if has_pending_anchor {
        drop(s.find_mut().state.step(Event::DeferViewport { ticket: None }));
    }
}

fn sync_preview(
    s: &mut dyn FindHost,
    lit: Option<(Box<str>, usize)>,
    prefer_active: bool,
    tx: Option<&mut Tx>,
) {
    if !s.find().preview_open() {
        return;
    }
    let total = s.find().preview_count();
    let active = s.find().active_index();
    let index = if prefer_active {
        active
    } else {
        lit.as_ref()
            .and_then(|(k, l)| s.find().complete_results()?.place(k, *l))
            .unwrap_or_else(|| s.find().preview_index().unwrap_or(active))
    };
    crate::preview::dispatch(s, PreviewEvent::Sync { index, total }, tx);
}

fn settle_or_sync(s: &mut dyn FindHost, active: usize, scroll: bool, tx: Option<&mut Tx>) {
    if let Some(tx) = tx {
        apply_event(s, Event::AnchorSettled { active, scroll }, tx);
    } else if !scroll {
        drop(s.find_mut().state.step(Event::AnchorSettled { active, scroll: false }));
    } else {
        drop(s.find_mut().state.step(Event::MatchesSynced { kept: Some(active) }));
    }
}

/// Centralized anchoring resolution whenever an `Answer::Complete` is ready (synchronously on a
/// keystroke, via catch-up in `poll`, or landing from the background match worker).
fn resolve_complete(
    s: &mut dyn FindHost,
    is_current: bool,
    lit: Option<LitSnapshot>,
    prev_lit: Option<(Box<str>, usize)>,
    tx: Option<&mut Tx>,
) {
    let Some(anchor) = s.find().open().map(|o| o.anchor.clone()) else { return };
    let count = s.find().count();
    let kept_place = lit.as_ref().and_then(|(k, l, _)| s.find().results()?.place(k, *l));
    match anchor {
        Anchor::Message(id) => {
            if let Some(active) = s.find().results().and_then(|r| r.first_in_message(&id)) {
                settle_or_sync(s, active, count > 0, tx);
            } else if is_current && !target_waits(s) {
                settle_or_sync(s, 0, count > 0, tx);
            } else if s.find().open().is_some_and(|o| o.active != kept_place.unwrap_or(0)) {
                drop(s.find_mut().state.step(Event::MatchesSynced { kept: kept_place }));
            }
        }
        Anchor::Query(_) | Anchor::Probing { .. } => {
            if count > 0 {
                if let Some(tx) = tx {
                    start_viewport_anchor(s, prev_lit, COLD_RETRIES, tx);
                } else {
                    drop(s.find_mut().state.step(Event::DeferViewport { ticket: None }));
                    drop(s.find_mut().state.step(Event::MatchesSynced { kept: kept_place }));
                }
            } else if is_current {
                settle_or_sync(s, 0, false, tx);
            } else {
                drop(s.find_mut().state.step(Event::DeferViewport { ticket: None }));
                drop(s.find_mut().state.step(Event::MatchesSynced { kept: None }));
            }
        }
        Anchor::PendingReveal | Anchor::RevealAfterInput => {
            let kept = lit.as_ref().and_then(|(k, l, rs)| {
                s.find().results()?.place_matching(k, *l, rs.as_deref()?)
            });
            if kept.is_some() {
                drop(s.find_mut().state.step(Event::MatchesSynced { kept }));
            } else if count > 0
                && let Some(tx) = tx
            {
                start_viewport_anchor(s, prev_lit, COLD_RETRIES, tx);
            } else if is_current && count == 0 {
                settle_or_sync(s, 0, false, tx);
            } else {
                drop(s.find_mut().state.step(Event::MatchesSynced { kept: None }));
            }
        }
        Anchor::Settled => {
            drop(s.find_mut().state.step(Event::MatchesSynced { kept: kept_place }));
        }
    }
}

/// Find's target is a message the open session hasn't loaded, and older pages remain.
pub(crate) fn target_waits(s: &dyn FindHost) -> bool {
    let Some(open) = s.find().open() else { return false };
    let (Anchor::Message(message), Some(id)) = (&open.anchor, s.active_session_id()) else {
        return false;
    };
    if (open.source_id, open.session.as_str()) != (s.transcript_source_id(), id) {
        return false;
    }
    let loaded = s.transcript(id).is_some_and(|t| t.contains_hot_id(message));
    !loaded && s.has_unloaded_older_messages(id)
}

/// Keeps Find's session up with the route: another session's timeline keeps Find open on
/// that session's matches (`session.changed`), and leaving the session view closes it, as
/// Desktop's search goes with its session screen (`disposed`).
fn sync_session(s: &mut dyn FindHost, mut tx: Option<&mut Tx>) -> Option<String> {
    let Some(id) = s.active_session_id().map(str::to_owned) else {
        let dirty = {
            let f = s.find();
            f.is_open() || !f.input.text.is_empty() || f.input.focused
        };
        if dirty {
            let f = s.find_mut();
            for effect in f.state.step(Event::Left) {
                match effect {
                    Effect::Release(open) => f.finish_close(open),
                    Effect::RetireAnswer(_) => {}
                    Effect::Preview(e) => {
                        if let Some(tx) = tx.as_deref_mut() {
                            crate::preview::run_effect(e, tx);
                        }
                    }
                    Effect::FocusInput | Effect::BlurInput | Effect::Reveal | Effect::RequestPoll => {}
                }
            }
            f.input.clear();
            f.input.focused = false;
        }
        return None;
    };
    let source_id = s.transcript_source_id();
    if s.find().open().is_some_and(|o| o.source_id != source_id || o.session != id) {
        let f = s.find_mut();
        f.indexer.cancel();
        f.matcher.cancel();
        if let Some(open) = f.open_mut() {
            retire_pipeline(open);
        }
        for effect in f.state.step(Event::SessionChanged { source_id, session: &id }) {
            match effect {
                // `retire_pipeline` already drained superseded session state before `step`.
                Effect::RetireAnswer(_) => {}
                Effect::Release(open) => f.finish_close(open),
                Effect::Preview(e) => {
                    if let Some(tx) = tx.as_deref_mut() {
                        crate::preview::run_effect(e, tx);
                    }
                }
                Effect::FocusInput | Effect::BlurInput | Effect::Reveal | Effect::RequestPoll => {}
            }
        }
    }
    Some(id)
}

/// Brings Find's index and matches up to the open session and the query. A key matches at
/// most [`KEY_BUDGET`] rows itself: past that, it lights the rows on screen and the worker
/// matches the rest (and makes the index when the transcript changed).
pub fn sync_index(s: &mut dyn FindHost) {
    sync_index_with(s, None);
}

/// [`sync_index`], also scheduling viewport highlight probes or target reveals on `tx` when given.
/// Returns `true` when this call advanced an incremental row copy that still has slices left.
pub(crate) fn sync_index_with(s: &mut dyn FindHost, mut tx: Option<&mut Tx>) -> bool {
    let current = sync_session(s, tx.as_deref_mut());
    // Settings covers the session, which keeps its Find as it was.
    if s.settings_open() {
        return false;
    }
    let current = current.unwrap_or_default();
    if !s.find().is_open() || current.is_empty() {
        clear_answer_and_probe(s, tx);
        return false;
    }
    let skip_empty_rebuild = {
        let f = s.find();
        f.query().is_empty()
            && f.open().is_some_and(|o| o.index.is_some() || matches!(o.indexing, Indexing::Running { .. }))
    };
    if skip_empty_rebuild {
        // Keep the existing (or in-flight) index warm without re-copying or re-indexing on every
        // streaming delta; `open.checked` remains at its last copied key so typing a non-empty
        // query immediately detects the newer revision in `find_shape` and rebuilds.
        clear_empty_query(s, tx, true);
        return false;
    }
    let (shape, copy_advanced) = find_shape(s, &current);
    let Some(shape) = shape else {
        clear_answer_and_probe(s, tx);
        return copy_advanced;
    };
    let q = s.find().query().to_owned();
    let indexed = s.find().open().is_some_and(|o| o.index.as_ref().is_some_and(|i| i.source.shape == shape));
    let waiting = s.find().open().is_some_and(|o| matches!(o.answer, Answer::Waiting { .. }));
    let copying = s.find().open().is_some_and(|o| !matches!(o.copying, Copying::Idle));
    if q.is_empty() {
        clear_empty_query(s, tx, false);
    } else if s.find().answered() != Some(q.as_str()) || (indexed && waiting) {
        let query_changed = s.find().answered() != Some(q.as_str());
        let (lit, prev_lit) = capture_lit(s);
        let preview_lit = (!query_changed).then(|| s.find().preview_lit()).flatten();
        let fold = search_fold(s);
        let current_index = indexed.then(|| s.find().open().and_then(|o| o.index.clone())).flatten();
        let answer = match current_index {
            Some(index) => match index.candidates_within(&q, KEY_BUDGET) {
                Some(rows) => Answer::Complete { query: q.clone(), shape, results: Arc::new(index.search(&rows, &q, fold)) },
                // Provisional highlights for rows on screen only; viewport anchoring runs once
                // `Answer::Complete` lands from the background worker.
                None => Answer::Partial {
                    query: q.clone(),
                    results: Arc::new(index.search(&rows_on_screen(s, &current, &index), &q, fold)),
                },
            },
            None => Answer::Waiting { query: q.clone() },
        };
        let is_complete = matches!(answer, Answer::Complete { .. });
        let f = s.find_mut();
        if let State::Open(open) = &mut f.state {
            retire_answer(std::mem::replace(&mut open.answer, answer));
            if is_complete && let Matching::Running { query, .. } = std::mem::take(&mut open.matching) {
                f.matcher.cancel();
                retire_query(query);
            }
        }
        if is_complete {
            resolve_complete(s, !copying, lit, prev_lit, tx.as_deref_mut());
        } else {
            let kept = prev_lit
                .as_ref()
                .and_then(|(k, b)| s.find().results()?.at_byte(k, *b))
                .or_else(|| lit.as_ref().and_then(|(k, l, _)| s.find().results()?.place(k, *l)));
            drop(s.find_mut().state.step(Event::DeferViewport { ticket: None }));
            drop(s.find_mut().state.step(Event::MatchesSynced { kept }));
        }
        sync_preview(s, preview_lit, query_changed, tx);
    } else if let Some(tx) = tx
        && let Some(ans_shape) = s.find().open().and_then(|o| match (&o.anchor, &o.answer) {
            (Anchor::Message(_), Answer::Complete { shape: s, .. }) => Some(*s),
            (Anchor::Query(_), Answer::Complete { shape: s, .. }) if *s == shape && !copying => Some(*s),
            _ => None,
        })
    {
        resolve_complete(s, ans_shape == shape && !copying, None, None, Some(tx));
    }
    // The index for this shape, once (keys never restart it).
    if !indexed && s.find().open().is_some_and(|o| o.indexing != (Indexing::Running { shape })) {
        let f = s.find_mut();
        if let State::Open(open) = &mut f.state {
            open.indexing = Indexing::Running { shape };
            let source = open.source.clone().unwrap_or_default();
            let prev = open.index.clone();
            f.indexer.request((source, prev), |(source, prev): (Arc<Source>, Option<Arc<Index>>)| {
                Arc::new(Index::build(source, prev.as_deref()))
            });
        }
    }
    // Every match of the query, when a key couldn't match it all (or matched it on the last
    // shape), once the index for this shape is in.
    if !q.is_empty() && indexed {
        let should_match = s.find().open().is_some_and(|open| {
            let stale = matches!(&open.answer, Answer::Complete { shape: ans_shape, .. } if *ans_shape != shape);
            let running = matches!(&open.matching, Matching::Running { shape: ms, query: mq } if *ms == shape && mq == &q);
            (matches!(open.answer, Answer::Partial { .. }) || stale) && !running && open.index.is_some()
        });
        if should_match {
            request_match(s, q);
        }
    }
    copy_advanced
}

fn request_match(s: &mut dyn FindHost, query: String) {
    let fold = search_fold(s);
    let f = s.find_mut();
    let State::Open(open) = &mut f.state else { retire_query(query); return };
    let Some(index) = open.index.clone() else { retire_query(query); return };
    open.matching = Matching::Running { shape: index.source.shape, query: query.clone() };
    f.matcher.request((index, query), move |(index, q): (Arc<Index>, String)| {
        let results = Arc::new(index.search(&index.candidates(&q), &q, fold));
        (index.source.shape, q, results)
    });
}

/// The open transcript's shape, once its rows are copied into [`crate::OpenFind::source`]. A change is
/// copied a slice a frame ([`COPY_BUDGET`] rows that changed), so opening Find on 100,000
/// messages spreads its copy over a few frames; the shape before stays meanwhile.
fn find_shape(s: &mut dyn FindHost, current: &str) -> (Option<u64>, bool) {
    let key = {
        let Some(t) = s.transcript(current) else { return (None, false) };
        let revert = s.session_revert(current);
        let shown = t.visible_len(revert);
        // Outlines read as their words only while a plugin draws them (Rune UI).
        let outlines = s.code_block_lang("ui");
        let user_md = s.user_markdown_enabled();
        let live = t.busy() && !s.is_session_stopped(current) && revert.is_none();
        let source_id = s.transcript_source_id();
        let version = s.transcript_version(current);
        let flags = u64::from(live) << 2 | u64::from(outlines) << 1 | u64::from(user_md);
        (source_id, current.to_owned(), version << 3 | flags, shown)
    };
    if let Some((shape, stale_copy)) = s.find().open().and_then(|o| {
        let (k, shape) = o.checked.as_ref()?;
        (*k == key).then_some((*shape, !matches!(o.copying, Copying::Idle)))
    }) {
        if stale_copy && let Some(open) = s.find_mut().open_mut() {
            retire_copying(std::mem::take(&mut open.copying));
        }
        return (Some(shape), false);
    }
    let Some(open) = s.find_mut().open_mut() else { return (None, false) };
    let prev = (open.source_id == key.0 && open.session == current).then(|| open.source.clone()).flatten();
    let copying = std::mem::take(&mut open.copying);
    let copying = copy_rows(s, &key, copying, prev.as_deref());
    drop(prev);
    let Some(open) = s.find_mut().open_mut() else {
        retire_copying(copying);
        return (None, false);
    };
    let before = open.checked.as_ref().map(|c| c.1).filter(|_| open.source.as_ref().is_some_and(|src| src.shape != 0));
    match copying {
        Copying::Done(source) => {
            let shape = source.shape;
            if open.source.as_ref().is_none_or(|src| src.shape != shape) {
                if let Some(prev) = open.source.replace(Arc::new(source)) {
                    retire_arc_source(prev);
                }
            } else {
                retire_source(source);
            }
            open.checked = Some((key, shape));
            (Some(shape), false)
        }
        running => {
            let active = matches!(running, Copying::Running { .. });
            open.copying = running;
            (before, active)
        }
    }
}

/// Copies the session's searchable rows (`u-{id}` and `t-{a.id}-{n}`, in timeline order; a
/// reply still streaming keeps its last part even while empty), [`COPY_BUDGET`] rows a call.
/// A copy under way goes on over the transcript as it is now, so one that changes every frame
/// still lands; the next change starts another.
fn copy_rows(s: &dyn FindHost, key: &CopyKey, copying: Copying, prev: Option<&Source>) -> Copying {
    let current = key.1.as_str();
    let Some(t) = s.transcript(current) else { return Copying::Idle };
    let shown = key.3.min(t.messages.len());
    let cur_flags = (key.2 & 0b111) as u8;
    let (live, outlines, user_md) = ((cur_flags & 4) != 0, (cur_flags & 2) != 0, (cur_flags & 1) != 0);
    let cur_rev = t.structural_rev();
    let cur_extras = opencode_kit::model::prompt_extras_generation();
    let cur_first = t.messages.first().map(Message::id);
    let stamp = (key.0, cur_flags, cur_rev, cur_extras);
    let hash_bubble = |id: &str, body: &str, h: &mut DefaultHasher| s.bubble_text(id, body).hash(h);
    let (mut next, mut done, mut hash, mut last_prompt, mut fp, mut prefix_snap) = match copying {
        Copying::Running {
            source_id, session, flags, structural_rev, first_id, last_copied_id, last_prompt, next, done, hashes,
        } if source_id == key.0 && session == current && flags == cur_flags && structural_rev == cur_rev
            && hashes.extras_gen == cur_extras && done <= shown && first_id.as_deref() == cur_first
            && (done == 0 || last_copied_id.as_deref() == t.messages.get(done - 1).map(Message::id)) =>
        {
            let CopyHashes { hash, fp, .. } = *hashes;
            (next, done, hash, last_prompt, fp, None)
        }
        other => {
            retire_copying(other);
            if let Some((next, meta)) = prev.and_then(|p| Source::reuse_prefix(&t.messages[..shown], p, stamp, &hash_bubble)) {
                let (done, hash, last_prompt) = (meta.msgs, meta.hash.clone(), meta.last_prompt);
                (next, done, hash, last_prompt, None, Some(meta))
            } else {
                let mut hash = DefaultHasher::new();
                (live, outlines, user_md).hash(&mut hash);
                let next = if shown == 0 { Source::new(0) } else { Source::with_capacity_from(prev) };
                (next, 0, hash, None, Some(DefaultHasher::new()), None)
            }
        }
    };
    let last_reply = live
        .then(|| shown.checked_sub(1).filter(|&i| matches!(t.messages[i], Message::Assistant(_))))
        .flatten();
    let mut copied_bytes = 0usize;
    let push = |next: &mut Source, hash: &mut DefaultHasher, bytes: &mut usize,
                id: &str, n: u32, kind: Kind, body: &str, tag: Option<u64>, prompt: Option<u32>| {
        let sig = str_sig(body, tag);
        (id, n, kind as u8, sig).hash(hash);
        *bytes = bytes.saturating_add(body.len());
        next.push(id, n, kind, body, sig, prompt);
    };
    let budget = next.len() + COPY_BUDGET;
    while done < shown && next.len() < budget && copied_bytes < COPY_BYTE_BUDGET {
        if done + 1 == shown {
            if shown >= 2 && prefix_snap.is_none() {
                prefix_snap = fp.as_ref().map(|h| SourcePrefix {
                    stamp, msgs: done, rows: next.len(), last_prompt, hash: hash.clone(), fp: h.finish(),
                });
            }
        } else if fp.as_mut().is_some_and(|h| !Source::hash_prefix_msg(&t.messages[done], h, &hash_bubble)) {
            fp = None;
        }
        match &t.messages[done] {
            Message::Assistant(a) => {
                let mut texts = 0u32;
                for (pi, part) in a.parts.iter().enumerate() {
                    let Part::Text { text } = part else { continue };
                    let n = texts;
                    texts += 1;
                    if text.is_blank() && !(last_reply == Some(done) && pi + 1 == a.parts.len()) {
                        continue;
                    }
                    let text_cow = text.as_cow();
                    let kind = if outlines && text.may_have_fence() && (text_cow.contains("```ui") || text_cow.contains("~~~ui")) { Kind::Outline } else { Kind::Reply };
                    let tag = a.part_gen(pi).map(std::num::NonZeroU64::get).or_else(|| text.is_settled().then(|| text.content_hash()));
                    push(&mut next, &mut hash, &mut copied_bytes, &a.id, n, kind, &text_cow, tag, last_prompt);
                }
            }
            Message::User { id, text } if !text.is_blank() || !opencode_kit::model::user_comments(id).is_empty() => {
                last_prompt = Some(next.len() as u32);
                let text_cow = text.as_cow();
                let tag = (text.is_settled() || text.len() <= 4096).then(|| text.content_hash());
                if user_md && session_view::user_markdown::has_markdown(&text_cow) {
                    push(&mut next, &mut hash, &mut copied_bytes, id, 0, Kind::UserMarkdown, &text_cow, tag, None);
                } else {
                    let shown = s.bubble_text(id, &text_cow);
                    let btag = tag.filter(|_| matches!(shown, std::borrow::Cow::Borrowed(_)));
                    push(&mut next, &mut hash, &mut copied_bytes, id, 0, Kind::Bubble, &shown, btag, None);
                }
            }
            Message::User { .. } | Message::Note { .. } | Message::Compaction(_) => {
                last_prompt = None;
            }
            _ => {}
        }
        done += 1;
    }
    if done < shown {
        let last_copied_id = done.checked_sub(1).and_then(|i| t.messages.get(i)).map(|m| m.id().to_owned());
        let hashes = Box::new(CopyHashes { hash, extras_gen: cur_extras, fp });
        return Copying::Running {
            source_id: key.0, session: current.to_owned(), flags: cur_flags, structural_rev: cur_rev,
            first_id: cur_first.map(str::to_owned), last_copied_id, last_prompt, next, done, hashes,
        };
    }
    next.len().hash(&mut hash);
    next.shape = hash.finish().max(1);
    if let Some(prefix) = prefix_snap { next.set_prefix(prefix); }
    next.compact();
    Copying::Done(next)
}

/// Rows of `index` the timeline shows now (its last drawn frame).
fn rows_on_screen(s: &dyn FindHost, session: &str, index: &Index) -> Vec<usize> {
    let mut rows: Vec<usize> = s.visible_timeline_rows(session).iter().filter_map(|k| index.row_of(k)).collect();
    rows.sort_unstable();
    rows.dedup();
    rows
}

/// Lands the worker's index and matches: true when what shows changed.
pub(crate) fn land(s: &mut dyn FindHost, tx: &mut Tx) -> bool {
    let (index, matched) = {
        let f = s.find();
        (f.indexer.take(), f.matcher.take())
    };
    if index.is_none() && matched.is_none() {
        return false;
    }
    let (accept_index, accept_match) = {
        let active_source = s.transcript_source_id();
        let active_sid = s.active_session_id();
        let Some(open) = s.find().open() else {
            retire_landed(index, matched);
            return false;
        };
        if open.source_id != active_source || active_sid != Some(open.session.as_str()) {
            retire_landed(index, matched);
            return false;
        }
        let accept_index = index
            .as_ref()
            .is_some_and(|idx| open.indexing == Indexing::Running { shape: idx.source.shape });
        let accept_match = matched.as_ref().is_some_and(|(shape, query, _)| {
            matches!(&open.matching, Matching::Running { shape: ms, query: mq } if *ms == *shape && mq == query)
        });
        (accept_index, accept_match)
    };
    if !accept_index && !accept_match {
        retire_landed(index, matched);
        return false;
    }
    let (lit, prev_lit) = capture_lit(s);
    let preview_lit = s.find().preview_lit();
    let landed = {
        let f = s.find_mut();
        let mut changed = false;
        if let Some(index) = index {
            if accept_index
                && let Some(open) = f.open_mut()
            {
                if let Some(prev) = open.index.replace(index) {
                    retire_index(prev);
                }
                open.indexing = Indexing::Idle;
                changed = true;
            } else {
                retire_index(index);
            }
        }
        let Some((shape, query, results)) = matched else {
            return changed;
        };
        if !accept_match {
            retire_results(results);
            return changed;
        }
        if let Some(open) = f.open_mut() {
            open.matching = Matching::Idle;
        }
        if f.query() != query {
            retire_results(results);
            return true;
        }
        let Some(open) = f.open_mut() else {
            retire_results(results);
            return false;
        };
        // Reject matcher results built against an older or absent index; re-kick matching against
        // the installed index when it is not already answered completely for this query.
        let installed = open.index.as_ref().map(|idx| idx.source.shape);
        if installed != Some(shape) {
            retire_results(results);
            let done = query.is_empty()
                || installed.is_none_or(|cur| {
                    matches!(&open.answer, Answer::Complete { query: aq, shape: ans, .. } if aq == &query && *ans == cur)
                });
            if done {
                retire_query(query);
                return true;
            }
            Err(query)
        } else {
            let out = (open.source_id, open.session.clone(), shape);
            retire_answer(std::mem::replace(&mut open.answer, Answer::Complete { query, shape, results }));
            Ok(out)
        }
    };
    let (source_id, session, shape) = match landed {
        Ok(out) => out,
        Err(query) => {
            request_match(s, query);
            return true;
        }
    };
    if s.transcript_source_id() != source_id || s.active_session_id() != Some(session.as_str()) {
        return true;
    }
    let (current_shape, _) = find_shape(s, &session);
    let is_current = current_shape == Some(shape)
        && s.find().open().is_some_and(|o| matches!(o.copying, Copying::Idle));
    resolve_complete(s, is_current, lit, prev_lit, Some(tx));
    sync_preview(s, preview_lit, false, Some(tx));
    true
}
