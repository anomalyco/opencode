//! Shared virtualized session timeline: message rows, assistant turn folding, streamed line
//! reveal, disclosure glides, scroll follower, and edge fades (`p255`).

use opencode_kit::model::{self, InboxItem, Message, Part, Transcript};
use rune::{El, GrowthSpec, ScrollSpec, Tx, col, el, row, text};

use crate::TimelineHost;
use crate::compaction::Run;
use crate::palette::Pal;
use crate::style::UI;
use crate::turns::{self, Block, Entry, Step};

pub mod attachments;
mod delivery;
mod dividers;
pub(crate) mod group_hash;
pub(crate) mod lru;
pub mod parts;
mod projection;
pub mod rhythm;
mod row_build;
mod stamp_cache;
mod row_height;
mod span;
mod tls;
mod turn_cache;
pub mod tail;
pub mod user_markdown;
mod wrap;

pub use dividers::divider_runs;
pub use parts::*;
pub use tail::*;
pub use projection::{Projection, TurnMeta, poll as projection_poll, rows, wanted as projection_wanted};
pub(crate) use row_height::{math_version_tracked, note_math_changed};
pub(crate) use tls::rest_trim;
pub use tls::tls_cache_bytes;

thread_local! {
    pub static ROW_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static EAGER_ROWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn timeline_reset_row_builds() {
    ROW_BUILDS.set(0);
}

pub fn timeline_row_builds() -> usize {
    ROW_BUILDS.get()
}

/// One timeline row's content, before it becomes a growth-stack child.
#[derive(Clone, PartialEq)]
pub struct RowSpec {
    pub key: String,
    pub content: RowContent,
    pub streaming: bool,
}

/// Cold payload for [`RowContent::Turn`], boxed so non-turn rows (`User`, `TurnText`,
/// `TurnFooter`, `Error`, `Notice`) never pay for turn metadata.
#[derive(Clone, PartialEq)]
pub struct TurnRow {
    pub block: u32,
    pub edges: rhythm::Edges,
    pub kind: TurnRowKind,
    pub live: bool,
    pub shimmers: bool,
}

/// Cold payload for [`RowContent::TurnTail`] (at most one per active session).
#[derive(Clone, PartialEq)]
pub struct TurnTailDetail {
    pub run: Box<str>,
    pub tail: f32,
    pub busy: bool,
}

/// Cold payload for [`RowContent::TurnDiff`] (at most one per turn with changed files).
#[derive(Clone, PartialEq)]
pub struct TurnDiffDetail {
    pub idle: u32,
    pub pt: f32,
    pub files: Box<[String]>,
}

#[derive(Clone, PartialEq)]
pub enum RowContent {
    /// Standalone inter-row vertical gap (`TimelineRow.TurnGap`, `timeline-next/projection.ts`),
    /// keeping inter-turn and pre-divider spacing outside collapsible rows' `.clip_soft(0.0)`
    /// fold boxes while preserving zero shift when older history prepends above row 0.
    Gap { height: f32, divider: Option<crate::compaction::Beside> },
    /// `top`: the room over its bubble (`prompt_images`, or `4 pt` in a joined prompt run).
    User { message: usize, above: bool, below: bool, top: f32 },
    /// An undelivered steer: the bubble it becomes once delivered, muted and marked Pending,
    /// under the same row key so delivery keeps it in place.
    Pending { id: String, above: bool, below: bool, top: f32 },
    /// The single right-aligned "Pending" footer sitting in its own row below all undelivered
    /// steers so new steers inserting above push it smoothly downward without ever clipping or
    /// remounting it.
    PendingFooter,
    /// A switched agent or model, a move, updated instructions (`turn_errors`), and what sits
    /// beside it should it draw as a divider, and the room over it as a line (`rhythm`).
    Notice { message: u32, alongside: Option<u32>, from: Option<u32>, run: Run, pt: f32 },
    /// A background shell or subagent that came back, its message still waiting in the inbox:
    /// the notice it shows as once delivered, under the same row key, and the room over it.
    PendingNotice(Box<str>, bool, f32),
    /// The turn's last step's error. A retry the server waits to try shows in the turn's tail.
    Error { message: usize, pt: f32 },
    Compaction { message: u32, piece: crate::compaction::Piece, run: Run },
    /// A compaction the server admitted but hasn't started.
    CompactionQueued(Run),
    /// Between a stopped step and the steps the run went on with: Interrupted.
    TurnDivider(Run),
    TurnText { message: usize, part: usize, live: bool, pt: f32 },
    /// Block `detail.block` of the turn in messages `start..end`, and its place in the rhythm from
    /// the fold that made it (`detail.edges`), so spacing the rows never folds the turn again.
    Turn { start: usize, end: usize, pt: f32, detail: Box<TurnRow> },
    /// The running turn's tail (`tail::turn_tail`): the status line while it runs (`busy`),
    /// sealing in place as the reply's footer when it ends. `detail.run`: the run's first prompt,
    /// which keys its fades, so a steer delivered mid-run keeps them and a new run lands at once.
    /// `detail.tail`: the clearance Working keeps above the activity pill, held inside this row so
    /// it glides with the run instead of snapping the room under the timeline.
    TurnTail { reply: Option<u32>, anchor: u32, detail: Box<TurnTailDetail> },
    /// A finished turn's settled footer (`tail::settled_tail`), under the same `tail-{turn}` key.
    /// `sources`: it leads with the Sources chip, read once here so its spacing (`rhythm`) and
    /// what it draws agree.
    TurnFooter { reply: Option<u32>, anchor: u32, interrupted: bool, sources: bool },
    /// A prompt's images, and a group's tool-result images (by tool call ids in `start..end`):
    /// built, and so fetched and decoded, only when the row mounts.
    UserImages { id: String, pt: f32 },
    ToolImages { start: u32, end: u32, tools: Box<[String]> },
    /// Changed files: the run that ended at message `detail.idle` (its idle marker), from prompt
    /// `from`, which changed `detail.files`.
    /// `detail.pt`: the room over Changed files (`pt-4`, less what the reply's footer leaves under it).
    TurnDiff { from: Box<str>, detail: Box<TurnDiffDetail> },
}

/// Direct block kind on [`TurnRow`] so virtual rows reconstruct their steps from `loc` /
/// `group` without re-folding the turn.
#[derive(Clone, PartialEq)]
pub enum TurnRowKind {
    Group {
        after_changes: bool,
        group: std::rc::Rc<[turns::Loc]>,
        /// Disclosure key when different from [`RowSpec::key`] (thought-only or work-only group);
        /// `None` when the disclosure key equals `RowSpec::key`.
        fold: Option<Box<str>>,
    },
    Events { group: std::rc::Rc<[turns::Loc]> },
    Subagent { loc: turns::Loc },
    Question { loc: turns::Loc },
    Secret { loc: turns::Loc },
    Thought { thinking: bool, group: std::rc::Rc<[turns::Loc]> },
    Calls { kind: turns::Calls, after_changes: bool, script_loc: Option<turns::Loc>, group: std::rc::Rc<[turns::Loc]> },
    Fallback {
        /// Disclosure key when a non-direct `Block::Group` differs from [`RowSpec::key`]
        /// (thought-only or work-only group); `None` otherwise.
        fold: Option<Box<str>>,
    },
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<RowContent>() <= 32);
    assert!(std::mem::size_of::<RowSpec>() <= 64);
    assert!(std::mem::size_of::<TurnRow>() <= 64);
};
/// The shell ID of a composer (`!`) shell command message (`Message::Note`).
fn user_shell_id(m: &Message) -> Option<&str> {
    let Message::Note { step, .. } = m else { return None };
    step.parts.iter().find_map(|p| match p {
        Part::Tool(t) => t.payload.summary().shell_id().filter(|id| !id.is_empty()),
        _ => None,
    })
}

/// The shell ID carried by a non-subagent finished shell notice.
fn finished_shell_id(n: &model::Notice) -> Option<&str> {
    match &n.kind {
        model::NoticeKind::Finished(f) if !f.subagent => f.shell.as_deref().filter(|id| !id.is_empty()),
        _ => None,
    }
}

/// Lazily indexed composer (`!`) shell IDs in a transcript slice, so shell completion notices
/// echoing a user shell message (`echoesUserShell`, `timeline-next/rules.ts`) are skipped in
/// O(1) without scanning transcripts that have no shell notices.
pub(crate) struct UserShells<'a> {
    messages: &'a [Message],
    ids: Option<std::collections::HashSet<&'a str>>,
}

impl<'a> UserShells<'a> {
    pub(crate) fn new(messages: &'a [Message]) -> Self {
        Self { messages, ids: None }
    }

    pub(crate) fn echoes(&mut self, n: &model::Notice) -> bool {
        let Some(shell_id) = finished_shell_id(n) else { return false };
        let ids = self.ids.get_or_insert_with(|| self.messages.iter().filter_map(user_shell_id).collect());
        ids.contains(shell_id)
    }
}

/// Whether `n` is a shell completion notice echoing a composer (`!`) shell command (`Message::Note`)
/// already present in `messages` (`echoesUserShell`, `timeline-next/rules.ts`).
pub(crate) fn echoes_user_shell(n: &model::Notice, messages: &[Message]) -> bool {
    let Some(shell_id) = finished_shell_id(n) else { return false };
    messages.iter().any(|m| user_shell_id(m) == Some(shell_id))
}

/// A turn's messages as its entries, one for each: its steps, the notices that fold with its
/// work, and what it passes over.
pub fn entries<'a>(messages: &'a [Message], detail: &crate::detail::Detail) -> Vec<Entry<'a>> {
    entries_in(messages, messages, detail)
}

/// Like [`entries`], checking echoed composer-shell notices against the full visible transcript
/// `all` so a delivered notice in a later turn or span still sees its originating `Message::Note`.
pub(crate) fn entries_in<'a>(all: &[Message], messages: &'a [Message], detail: &crate::detail::Detail) -> Vec<Entry<'a>> {
    let mut user_shells = UserShells::new(all);
    messages.iter().map(|m| match m {
        Message::Assistant(a) => Entry::Step(a),
        Message::Note { step, .. } => Entry::Step(step),
        Message::Notice(n) if n.kind == model::NoticeKind::Idle => Entry::Idle,
        Message::Notice(n) if user_shells.echoes(n) => Entry::Skip,
        Message::Notice(n) if crate::detail::notice_folds(n, detail) => Entry::Notice(n),
        _ => Entry::Skip,
    }).collect()
}

/// A turn heading's words take at most this many characters of the prompt.
const TURN_WORDS: usize = 80;

/// What a reader hears of a turn: "Prompt 3 of 12: " and the prompt's first line, cut to
/// [`TURN_WORDS`] characters. Its heading's name, and what Previous and Next message say. While
/// older messages aren't loaded (`more`), the count from the start isn't known, so the place is
/// counted from the latest prompt instead ("Prompt 3 from the end: "), which stays true.
pub fn turn_words((turn, turns): (usize, usize), more: bool, text: &str) -> String {
    let first: String = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(TURN_WORDS).collect();
    if more {
        return opencode_i18n::t!("rune.a11y.turnFromEnd", back = turns + 1 - turn, text = first);
    }
    opencode_i18n::t!("rune.a11y.turn", turn = turn, turns = turns, text = first)
}

/// Prompt `message`'s place among the transcript's prompts, 1-based, and how many there are,
/// for its turn heading. Counted once per transcript as it stands (its session, length and last
/// message), not per row build.
type TurnOfKey = (String, usize, Option<String>);
type TurnOfCache = (Option<TurnOfKey>, Vec<usize>);

thread_local! {
    static TURN_OF: std::cell::RefCell<TurnOfCache> = const { std::cell::RefCell::new((None, Vec::new())) };
}

pub(super) fn rest_turn_of(kept: &[(u64, String)]) {
    TURN_OF.with(|c| {
        let Ok(mut g) = c.try_borrow_mut() else { return };
        let keep = g.0.as_ref().is_some_and(|(sid, _, _)| kept.iter().any(|(_, id)| id == sid));
        if !keep {
            g.0 = None;
            g.1.clear();
            g.1.shrink_to_fit();
        } else if g.1.capacity() > g.1.len().max(16).saturating_mul(2) {
            let len = g.1.len();
            g.1.shrink_to(len);
        }
    });
}

pub(super) fn turn_of_cache_bytes() -> usize {
    TURN_OF.with(|c| {
        c.try_borrow().map_or(0, |g| {
            let key = g.0.as_ref().map_or(0, |(s, _, l)| {
                s.capacity().saturating_add(l.as_ref().map_or(0, String::capacity))
            });
            key.saturating_add(g.1.capacity().saturating_mul(std::mem::size_of::<usize>()))
        })
    })
}

fn with_prompt_indices<R>(t: &Transcript, f: impl FnOnce(&[usize]) -> R) -> R {
    let last = t.messages.last().map(|m| m.id());
    TURN_OF.with(|c| {
        let mut c = c.borrow_mut();
        let same = c.0.as_ref().is_some_and(|(s, n, l)| *s == t.session && *n == t.messages.len() && l.as_deref() == last);
        if !same {
            c.1.clear();
            c.1.extend(t.messages.iter().enumerate().filter(|(_, m)| matches!(m, Message::User { .. })).map(|(i, _)| i));
            c.0 = Some((t.session.clone(), t.messages.len(), last.map(str::to_owned)));
        }
        f(&c.1)
    })
}

pub fn turn_of(t: &Transcript, message: usize) -> (usize, usize) {
    with_prompt_indices(t, |ps| (ps.partition_point(|&i| i < message) + 1, ps.len()))
}

/// Nearest `Message::User` ID strictly before `message`, in `O(log prompts)` via `TURN_OF`.
pub(super) fn prompt_before<'a>(t: &'a Transcript, message: usize) -> Option<&'a str> {
    let idx = with_prompt_indices(t, |ps| ps.partition_point(|&i| i < message).checked_sub(1).map(|k| ps[k]))?;
    t.messages.get(idx).map(Message::id)
}



/// Desktop's `tailSize`, the room under the timeline's last row (`virtualizer.tsx:156-160`, its
/// `paddingEnd`): 36 pt Working lane, 14 pt gap, 32 pt activity pill (44 on touch) and 10 pt
/// composer gap. The run's turn's tail (`tail::turn_tail`) holds the Working lane, and
/// activity pills float inside the rest so they never push rows above or double-count the lane.
const TAIL: f32 = 92.0;
/// Viewport multiplier kept mounted either side of the timeline's virtual window.
pub(crate) const BOTTOM_OVERSCAN: f32 = 0.5;

/// The timeline, running down to the composer under the pills' `lane` (`jump::over`): at its end
/// its last row stands over the lane, clear of the fade into the composer. A session `header`
/// scrolls with it and sticks over its top, as Desktop's (`virtualizer.tsx:1157-1177`, the
/// scroll view, then the header, then the rows): rows scroll under it and fade out over the
/// 16 points below it (`session-identity-header.tsx:50-66`), and the rows' own headers stick
/// under it.
pub fn timeline<S: TimelineHost>(s: &S, p: &Pal, id: &str, t: Option<&Transcript>, lane: f32, header: Option<El>) -> El {
    // A place coming back (`crate::returning`) lands in the commit whose transcript has its row,
    // the one that first draws the rows: until then the timeline keeps its loading look rather
    // than draw its end and then move to the place.
    let t = t.filter(|_| !s.ends().due(id));
    let sticky = if header.is_some() { crate::style::HEADER_H } else { 0.0 };
    crate::style::set_sticky_top(sticky);
    crate::knobs::sync_tables(s.knobs());
    let e = crate::experiments::stream_edge(s.knobs());
    let specs = t.map(|t| rows(s, t)).unwrap_or_default();
    let working_foot = crate::working::LANE - crate::working::LANE_TEXT_TOP - crate::working::LINE;
    let fade_floor = (crate::jump::fade(s, lane) - working_foot).max(crate::jump::fade(s, 0.0));
    let mut stack = col()
        .key("timeline")
        .w_full()
        .center()
        .px(crate::style::sides() / 2.0)
        .pt(crate::style::timeline_top())
        // Constant: Working's clearance over the activity pill lives in the run's turn's tail
        // (`RowContent::TurnTail`), which glides, so the room under the timeline never snaps.
        .pb(((if crate::style::hover_none() { 104.0 } else { TAIL }) - crate::working::LANE).max(fade_floor))
        // One selection across the whole timeline, as a page's: a drag runs from a prompt
        // through tools and replies, Cmd+A takes every message, and Shift+Arrow / Home / End
        // extend it (Rune's `selection_extend_key`, as a browser's page). No caret browsing: a
        // click in a reply drew a text caret there, as if the reply could be typed into, while
        // typing went to the composer.
        .selection_group(true)
        .tab_index(-1).no_focus_ring()
        .on_selection_change(S::on_timeline_selection_change)
        // While a panel's spring moves the timeline's edge, rows take the width they land at,
        // so their text wraps once, and glide from where the first in view was
        // (`virtualizer.tsx:254-268`, `panel-motion.ts` `holdLandingWidth`).
        .hold_landing_width()
        // Rows stack on whole points, as Desktop's virtualizer rounds each row's measured
        // height and places it at the running total (`virtualizer.tsx:362,370,1081`).
        .whole_rows()
        .growth(GrowthSpec { spring: crate::knobs::growth(s.knobs()), edge: e });
    let eager = EAGER_ROWS.get();
    // Where it's drawn, for its place when it shows again (`recall`).
    let marks = s.ends().recall.marks(id);
    marks.set_header(sticky);
    stack = marks.stack(stack);
    if t.is_some() {
        let (marks, keys) = (marks.clone(), specs.clone());
        stack = stack.on_visible_rows(move |_: &mut S, shown| {
            marks.set_at_top(shown.start == 0);
            marks.shown(
                (shown.start.min(keys.len())..shown.end.min(keys.len()))
                    .filter_map(|i| keys.get(i).filter(|r| !matches!(r.content, RowContent::Gap { .. })).map(|r| r.key.as_str())),
            );
            false
        });
    }
    let latest_copy = t.and_then(|t| parts::latest_copy_message(s, t));
    let scroll_key = format!("scroll-{id}");
    // Eager construction is the benchmark and regression-test reference.
    if eager && let Some(t) = t {
        stack = stack.virtualize(80.0).children((0..specs.len()).filter_map(|i| specs.get(i)).map(|r| {
            let el = r.build(s, p, t, &specs, e.word_fade, latest_copy).key(r.key.clone());
            if matches!(r.content, RowContent::Gap { .. }) { el } else { marks.row(&r.key, el) }
        }));
    } else if t.is_some() {
        let layout_info = row_height::layout(s, p, &scroll_key);
        let layout = layout_info.hash;
        let focus_key = scroll_key.clone();
        let height_id = id.to_owned();
        let (height_marks, height_keys) = (marks.clone(), specs.clone());
        let row_ctx = stamp_cache::TimelineRowCtx::new(s, p, id, t, sticky, layout, e.word_fade, latest_copy);
        let est_setup = layout_info.col_w.map(|col_w| {
            (
                col_w,
                id.to_owned(),
                specs.clone(),
                row_ctx.fold_user,
                row_ctx.wrap_code,
                t.and_then(|t| row_height::settling_from(s, t)),
            )
        });
        let keys = specs.clone();
        let id = id.to_owned();
        let p = *p;
        let n = specs.len();
        let marks = marks.clone();
        // A projection kept from the last build has the keys it had: the list needn't ask each
        // row's again.
        let version = specs.generation;
        // Skip scanning `0..specs.len()` in `sync_known_heights_checked` and
        // `sync_row_estimates_checked` on steady-state commits (composer typing, `plugin:perf`
        // ticks, unchanged warm tab returns) for hosts that expose a transcript version.
        // Unversioned hosts (e.g. storyboards) omit the stamps and keep per-commit scanning.
        let has_version = s.transcript_version(&id).is_some();
        let heights_ver = has_version
            .then(|| row_height::heights_version(s, &id, &specs, &marks, layout));
        let estimates_ver = has_version
            .then(|| row_height::estimates_version(s, &id, &specs, layout));
        stack = stack.virtual_rows(
            n,
            80.0,
            move |_: &S, i| keys.get(i).map_or_else(|| "".into(), |r| r.key.clone().into()),
            move |s: &S, i| {
                // Rows build after this returns, maybe beside another timeline's.
                crate::style::set_sticky_top(sticky);
                row_ctx.table_knobs.apply();
                let Some(r) = specs.get(i) else { return col() };
                if matches!(r.content, RowContent::Gap { .. }) {
                    return s
                        .with_transcript(&id, |t| r.build_with(s, &p, t, &specs, &row_ctx, None, None))
                        .unwrap_or_else(el);
                }
                // A row that leaves the mounted range takes its focused control with it: the
                // viewport takes focus then, without scrolling, so the scroll keys keep working
                // (official `session/timeline/virtualizer.tsx`, opencode#65921), not a control
                // somewhere else.
                let highlighted = row_ctx.highlighted_row.as_deref() == Some(r.key.as_str());
                s.with_transcript(&id, |t| {
                    let settle_eligible = i < specs.stable_rows && !r.streaming && !EAGER_ROWS.get();
                    if settle_eligible {
                        let find_ver = s.find_row_version(&r.key);
                        if let Some(hit) = stamp_cache::lookup(s, t, r, &specs, &row_ctx, find_ver) {
                            if hit.hold_math && let Some(m) = s.math_client() {
                                m.hold();
                            }
                            let mark_id = marks.prepare_row(&r.key, hit.shape);
                            let shell = row_build::RowShell {
                                highlighted,
                                marks: &marks,
                                shaped: hit.shape.is_some(),
                                mark_id,
                                focus_key: &focus_key,
                            };
                            let combined = stamp_cache::combine_shell_ver(hit.ver_hash, Some(shell));
                            return rune::memo(r.key.as_str(), combined, || {
                                let build = || r.build_unmemoized(s, &p, t, &specs, row_ctx.fade, row_ctx.latest_copy);
                                let el = if hit.collect_math { rune_kit::math::collect(&r.key, build) } else { build() };
                                r.apply_shell(&p, Some(shell), el)
                            });
                        }
                        let shape = row_height::shape(s, t, r, layout);
                        let mark_id = marks.prepare_row(&r.key, shape);
                        let shell = row_build::RowShell {
                            highlighted,
                            marks: &marks,
                            shaped: shape.is_some(),
                            mark_id,
                            focus_key: &focus_key,
                        };
                        let write = stamp_cache::CacheWrite { shape, find_ver };
                        return r.build_with(s, &p, t, &specs, &row_ctx, Some(shell), Some(write));
                    }
                    let shape = row_height::shape(s, t, r, layout);
                    let mark_id = marks.prepare_row(&r.key, shape);
                    let shell = row_build::RowShell {
                        highlighted,
                        marks: &marks,
                        shaped: shape.is_some(),
                        mark_id,
                        focus_key: &focus_key,
                    };
                    r.build_with(s, &p, t, &specs, &row_ctx, Some(shell), None)
                }).unwrap_or_else(|| {
                    let row_el = if highlighted { col().fill(p.accent.alpha(0.12)).radius(8.0) } else { col() };
                    marks.row_shaped(&r.key, row_el, None).focus_return(focus_key.clone())
                })
            },
        ).virtual_rows_version(version)
            // Desktop mounts the visible rows plus a small overscan (`packages/app/src/
            // session/timeline/virtualizer.tsx`, `defaultRangeExtractor` with overscan: 2).
            // Rune's generic pinned-list default forces at least 32 rows to mount. A chat
            // row can be many screens of Markdown, making every tab visit shape and lay out
            // dozens of invisible replies. Use a viewport budget instead, including at end.
            .virtual_overscan(BOTTOM_OVERSCAN, 0.25)
            // Switching back starts from the heights this tab already drew, rather than
            // mounting a screenful of 80 pt estimates that may each be 2,000 pt replies.
            .virtual_row_heights(move |s: &S, i| {
                if i >= height_keys.stable_rows { return None; }
                let r = height_keys.get(i)?;
                // A gap is fixed height, not measured: answer it exactly instead of letting the
                // list fall back to its 80 pt uniform estimate for an unmounted row.
                if let RowContent::Gap { height, divider } = &r.content {
                    return Some(RowSpec::gap_height(s, *height, *divider));
                }
                s.with_transcript(&height_id, |t| {
                    height_marks.height_for(&r.key, || {
                        if height_keys.stable_rows >= height_keys.len() { row_height::shape(s, t, r, layout) }
                        else { row_height::prefix_shape(s, t, r, layout) }
                    })
                }).flatten()
            });
        if let Some(hv) = heights_ver {
            stack = stack.virtual_row_heights_version(hv);
        }
        // Unmeasured-only conservative lower-bound estimates for cold opens (`rune#4183`): never
        // clears `measured[r]`, skips already-measured rows, and sits strictly below `known[r]`.
        if let Some((col_w, est_id, est_keys, fold_user, wrap_code, settling_from)) = est_setup {
            stack = stack.virtual_row_estimates(move |s: &S, i| {
                if i >= est_keys.stable_rows {
                    return None;
                }
                let r = est_keys.get(i)?;
                let _paused = rune::tracked::Paused::new();
                s.with_transcript(&est_id, |t| {
                    row_height::estimate(s, t, r, col_w, fold_user, wrap_code, settling_from)
                })
                .flatten()
            });
            if let Some(ev) = estimates_ver {
                stack = stack.virtual_row_estimates_version(ev);
            }
        }
    }
    if t.is_none() {
        if let Some(head)=s.partial_output(id) {
            let copy_label = format!("{} · {}", opencode_i18n::t!("ui.message.copy"), opencode_i18n::t!("plugin.file.view.preview"));
            let session=id.to_owned();
            stack=stack.child(col().key("output-preview").w_full().max_w(crate::style::content_w()).padding(12.0).gap(4.0).fill(p.bg_base)
                .child(text(opencode_i18n::t!("plugin.file.view.preview")).font(crate::style::UI_MED).color(p.text))
                .child(crate::scroller::scroller("output-head").hidden(col().w_full().max_h(240.0),crate::tools::preview_words::<S>(p,head)))
                .child(row().key("copy-preview").self_start().role("button").focusable(true).label(copy_label.clone()).px(8.0).min_h(28.0).center().radius(6.0).hover(p.hover).fill(p.layer2)
                    .on_press(move |s:&mut S,tx:&mut Tx|{if let Some(part)=s.partial_output(&session){tx.copy(part.to_owned());}})
                    .child(text(copy_label).font(UI).color(p.text))));
        }
        // Official's session page shows only its header while the messages load: no spinner, no
        // words, at any delay (`session/screen.tsx:451-454`). A read that failed says why, with Retry.
        if let Some(why) = s.loading_error(id) {
            let session = id.to_owned();
            stack = stack.child(
                row()
                    .key("loading")
                    .w_full()
                    .max_w(crate::style::content_w())
                    .h(40.0)
                    .gap(8.0)
                    .center()
                    .child(text(why).font(UI).color(p.faint))
                    .child(
                        row().key("loading-retry").role("button").focusable(true).label_static(opencode_i18n::t!("common.retry")).px(8.0).min_h(28.0).center().radius(6.0).hover(p.hover).fill(p.layer2)
                            .on_press(move |s: &mut S, tx: &mut rune::Tx| s.retry_loading(&session, tx))
                            .child(text(opencode_i18n::t!("common.retry")).font(UI).color(p.text)),
                    ),
            );
        }
    }
    // Its edges fade only while rows are under them, and never over a stuck group header. Under
    // a session header the top one is Desktop's `session-header-fade`: a 16 pt linear ramp of
    // the page's colour under the header's bottom edge, whole as soon as rows go under it; the
    // bottom one is Desktop's 20 px 4-stop piecewise-linear viewport mask (`packages/app/src/index.css:96-107`:
    // 0 -> 0.16 @ 5px -> 0.50 @ 10px -> 0.84 @ 15px -> 1.0 @ 20px).
    // Without a session header (narrow windows, `virtualizer.tsx:1182-1208`), official has only
    // the bottom 20 px fade (`end_only`) and never fades rows under the narrow location bar.
    let bottom_fade = rune::ScrollFade::strength(20.0).stops(&[(0.25, 0.16), (0.5, 0.5), (0.75, 0.84)]);
    let fade = match header {
        Some(_) => rune::ScrollFade::strength(16.0).linear().full_at(0.01).below_sticky().with_end(bottom_fade),
        None => bottom_fade.end_only(),
    };
    let mut scroll = marks.view(col())
        .key(scroll_key)
        .grow(1.0)
        .shrink()
        .w_full()
        .scroll(ScrollSpec { stick_bottom: true })
        .scroll_fade(fade)
        // It scrolls with the keys once a click focuses it but is no Tab stop, as Desktop's
        // `ScrollView` (`tabIndex={-1}` and its own `onKeyDown`, `scroll-view.tsx`,
        // opencode#65758), with no ring: the rows inside show focus (opencode#65690).
        .focusable(true)
        .tab_index(-1)
        .role("region")
        .label_static(opencode_i18n::t!("ui.scrollView.ariaLabel"))
        .no_focus_ring()
        .on_key(S::on_timeline_key)
        // `sticky top-0 z-30` (`session-identity-header.tsx:54`). Callers apply `.sticky_top(0.0)`
        // inside the header's own `region_with` so its placeholder stays unmodified for Rune's
        // `same_root_el` flattened-node reuse. Rows under it clip at its bottom edge (`below_sticky`).
        .children(header)
        // With older messages still to land above, the rows stand at the viewport's end even while
        // they are shorter than it (a restored session's saved last turns in a tall window, a
        // newest page of short messages): where they stay once the rest is above them. Without
        // this they started at the top and moved down by what the viewport had left (70 pt in a
        // 1200 px window) when the server's page landed. A whole short session starts at the top.
        .children(s.more_above(id).then(|| el().key("above").grow(1.0)))
        .child(stack);
    // Near its top, older messages load above what's on screen.
    if let Some(top) = s.watch_scroll_top(id) {
        scroll = scroll.on_scroll_offset(top);
    }
    scroll
}

/// Transcript `t`'s rows, top to bottom, projected afresh ([`rows`] keeps them while what they
/// read holds).
#[allow(dead_code)]
pub(crate) fn project<S: TimelineHost>(s: &S, t: &Transcript) -> Vec<RowSpec> {
    let inputs = span::Inputs::read(s, t);
    span::project(s, t, &inputs, 0..inputs.shown, true).flatten()
}

/// The first message of transcript `t`'s row keyed `key`, if it has one.
pub fn row_message<S: TimelineHost>(s: &S, t: &Transcript, key: &str) -> Option<usize> {
    let rows = rows(s, t);
    let r = rows.iter().find(|r| r.key == key)?;
    match &r.content {
        RowContent::User { message, .. } | RowContent::Error { message, .. } | RowContent::TurnText { message, .. } => Some(*message),
        RowContent::Compaction { message: i, .. } | RowContent::Notice { message: i, .. } | RowContent::TurnTail { anchor: i, .. } | RowContent::TurnFooter { anchor: i, .. } | RowContent::ToolImages { start: i, .. } => Some(*i as usize),
        RowContent::Turn { start, .. } => Some(*start),
        RowContent::TurnDiff { detail, .. } => Some(detail.idle as usize),
        RowContent::UserImages { id, .. } => t.messages.iter().position(|m| m.id() == id),
        RowContent::Gap { .. } | RowContent::Pending { .. } | RowContent::PendingFooter | RowContent::PendingNotice(..) | RowContent::CompactionQueued(_) | RowContent::TurnDivider(_) => None,
    }
}

/// Whether transcript `t` has a row keyed `key`.
pub fn has_row<S: TimelineHost>(s: &S, t: &Transcript, key: &str) -> bool {
    rows(s, t).iter().any(|r| r.key == key)
}

/// The keys of a transcript's rows, top to bottom.
pub fn row_keys<S: TimelineHost>(s: &S, t: &Transcript) -> Vec<String> {
    rows(s, t).iter().map(|r| r.key.clone()).collect()
}

/// A prompt's attachments (`attachments`), in a row 8 above its bubble. Returns the room over
/// its bubble: 4 in a run (`above`), 8 under its pictures or where it starts the session, else
/// 16 (`rhythm` knows what it stands under). With `older` messages still to land above it
/// doesn't start the session.
pub fn prompt_images(out: &mut Vec<RowSpec>, id: &str, older: bool, above: bool) -> f32 {
    prompt_images_in(out, id, older, above)
}

pub(super) fn prompt_images_in(out: &mut Vec<RowSpec>, id: &str, older: bool, above: bool) -> f32 {
    let start = out.is_empty() && !older;
    let gallery = attachments::any(id);
    if gallery {
        let pt = if start { 8.0 } else { 16.0 };
        out.push(RowSpec { key: format!("ui-{id}"), content: RowContent::UserImages { id: id.to_owned(), pt }, streaming: false });
    }
    if above { 4.0 } else if start || gallery { 8.0 } else { 16.0 }
}

/// Space above a turn's row (`rhythm` respaces it under a row it knows), as Desktop spaces assistant parts (`session-timeline-row.tsx:696-700`):
/// none under the prompt but a text part's own 24 (`message-part.css:569-571`), 8 between two
/// tools, 16 before anything else.
pub fn part_gap(prev: Option<bool>, tool: bool) -> f32 {
    match prev {
        None if !tool => 24.0,
        None => 0.0,
        Some(true) if tool => 8.0,
        Some(_) => 16.0,
    }
}

/// A turn's rows, `steps` being its messages `start..end` one for one. `live`: these steps end
/// the transcript and the last one is still running.
#[allow(clippy::too_many_arguments)]
pub fn turn_rows(session: &str, out: &mut Vec<RowSpec>, steps: &[Entry], start: usize, end: usize, live: bool, detail: &crate::detail::Detail, script_diffs: bool, flatten_cm: bool, tiles: bool) {
    let blocks = turns::fold_with_flags((session, start), steps, live, detail, script_diffs, flatten_cm);
    let script_links = turns::script_placement_locs(&blocks);
    let direct = end - start == steps.len();
    // Whether the row above was a tool; `None` above the turn's first row.
    let mut prev: Option<bool> = None;
    let take_locs = |at: &mut Vec<turns::Loc>| std::rc::Rc::<[turns::Loc]>::from(std::mem::take(at));
    let group_fold = |key: &str, steps: &[Step]| {
        let f = turns::group_disclosure_key(key, steps);
        (f != key).then(|| f.into_boxed_str())
    };
    for (i, mut b) in blocks.into_iter().enumerate() {
        let tool = !matches!(b, Block::Text { .. });
        let pt = part_gap(prev, tool);
        if direct && let Block::Text { key, msg, part, live, .. } = b {
            out.push(RowSpec {
                content: RowContent::TurnText { message: start + msg, part, live, pt },
                key,
                streaming: live,
            });
            prev = Some(tool);
            continue;
        }
        let shimmers = match &b {
            Block::Thought { live: thinking, steps, .. } => *thinking || (live && steps.iter().any(|st| matches!(st, Step::Thought { took_ms: None, .. }))),
            Block::Group { steps, .. } => {
                live && !steps.is_empty()
                    && steps.iter().all(|st| matches!(st, Step::Thought { .. }))
                    && steps.iter().any(|st| matches!(st, Step::Thought { took_ms: None, .. }))
            }
            _ => false,
        };
        let (after_changes, script_loc) = script_links.get(i).copied().unwrap_or((false, None));
        let kind = if direct {
            match &mut b {
                Block::Group { key, steps, at } => {
                    TurnRowKind::Group { after_changes, group: take_locs(at), fold: group_fold(key, steps) }
                }
                Block::Events { at, .. } => TurnRowKind::Events { group: take_locs(at) },
                Block::Subagent { at, .. } => TurnRowKind::Subagent { loc: *at },
                Block::Question { at, .. } => TurnRowKind::Question { loc: *at },
                Block::Secret { at, .. } => TurnRowKind::Secret { loc: *at },
                Block::Thought { at, live: thinking, .. } => TurnRowKind::Thought { thinking: *thinking, group: take_locs(at) },
                Block::Calls { kind: k, at, .. } => TurnRowKind::Calls { kind: *k, after_changes, script_loc, group: take_locs(at) },
                Block::Text { .. } => TurnRowKind::Fallback { fold: None },
            }
        } else {
            let fold = match &b {
                Block::Group { key, steps, .. } => group_fold(key, steps),
                _ => None,
            };
            TurnRowKind::Fallback { fold }
        };
        let content = RowContent::Turn {
            start,
            end,
            pt,
            detail: Box::new(TurnRow { block: i as u32, edges: rhythm::block_edges(&b, tiles), kind, live, shimmers }),
        };
        match b {
            Block::Group { key, steps, .. } => {
                // An open group's steps arrive whole: as a streaming row, opening one paced its
                // height at text-reveal speeds (seconds for a long group) and shutting snapped.
                out.push(RowSpec { streaming: false, content, key });
                // A group shows all of its calls' images once in a single gallery below the group,
                // open or closed (`context-group.tsx:370-373`, opencode#66430).
                let tools = attachments::group_tool_image_ids(&steps);
                if let Some(first) = tools.first() {
                    let key = format!("ti-{first}");
                    let content = RowContent::ToolImages { start: start as u32, end: end as u32, tools: tools.into_boxed_slice() };
                    out.push(RowSpec { key, content, streaming: false });
                }
            }
            Block::Text { key, live, .. } => {
                out.push(RowSpec { content, key, streaming: live });
            }
            Block::Events { key, .. } | Block::Subagent { key, .. } => out.push(RowSpec { key, content, streaming: false }),
            Block::Question { id, .. } => out.push(RowSpec { key: format!("q-{id}"), content, streaming: false }),
            Block::Secret { id, .. } => out.push(RowSpec { key: format!("sec-{id}"), content, streaming: false }),
            Block::Thought { key, .. } | Block::Calls { key, .. } => out.push(RowSpec { key, content, streaming: false }),
        }
        prev = Some(tool);
    }
    // Like Desktop, only the turn's last step reports its error, 24 below the work above it. A
    // running step's retry shows in the turn's tail (`tail::turn_tail`), so nothing mounts as it
    // starts or clears.
    let Some((at, a)) = steps.iter().enumerate().rev().find_map(|(i, e)| match e {
        Entry::Step(a) => Some((i, *a)),
        _ => None,
    }) else { return };
    let message = start + at;
    if live && a.retry().is_some() {
        return;
    }
    if a.has_error() && !a.failure().is_some_and(|f| interrupted(&f.kind)) {
        // 24 below what's above it (`pt-6`), until `rhythm` respaces it.
        out.push(RowSpec { key: format!("e-{}", a.id), content: RowContent::Error { message, pt: 24.0 }, streaming: false });
    }
}

/// An abort or interruption, which Desktop doesn't report as an error: the turn's tail says
/// Interrupted instead (`tail::turn_tail`).
pub fn interrupted(kind: &str) -> bool {
    let k = kind.to_lowercase();
    k.contains("abort") || k.contains("interrupt")
}

/// The direction of the prompt message `mi` answers (the last prompt at or before it), which its
/// reply reads in until its own words arrive.
fn prompt_dir(t: &Transcript, mi: usize) -> Option<rune::Direction> {
    let upto = (mi + 1).min(t.messages.len());
    t.messages[..upto].iter().rev().find_map(|m| match m {
        Message::User { text, .. } => Some(rune::Direction::of(text)),
        _ => None,
    })?
}
