//! Shared virtualized session timeline: message rows, assistant turn folding, streamed line
//! reveal, disclosure glides, scroll follower, and edge fades (`p255`).

use opencode_kit::model::{self, InboxItem, Message, Part, Transcript};
use rune::{El, GrowthSpec, KeyboardDismissMode, ScrollSpec, Tx, col, el, row, text};

use crate::TimelineHost;
use crate::compaction::Run;
use crate::palette::Pal;
use crate::style::UI;
use crate::turns::{self, Entry};

pub mod attachments;
mod delivery;
mod dividers;
pub(crate) mod group_hash;
mod notice_hash;
pub(crate) mod lru;
pub mod parts;
pub mod pose;
mod projection;
pub mod rhythm;
mod row_build;
mod stamp_cache;
mod stream_prefix;
mod row_height;
mod span;
mod tls;
mod turn_cache;
mod turn_of;
pub mod tail;
pub mod user_markdown;
mod wrap;

pub use dividers::divider_runs;
pub use parts::*;
pub use pose::{NEAR_TOP_PT, pose_layer_id};
pub use tail::*;
pub use projection::{
    Projection, TurnMeta, is_climbing as projection_climbing, poll as projection_poll, rows,
    wanted as projection_wanted,
};
pub use turn_cache::turn_rows;
pub use turn_of::turn_of;
pub(crate) use turn_of::{forget_turn_of, rest_turn_of, turn_of_cache_bytes};
pub(crate) use row_height::{math_version_tracked, note_math_changed};
pub(crate) use tls::{forget_sessions, rest_trim, retain_sessions};
pub use tls::tls_cache_bytes;

thread_local! {
    pub static ROW_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static EAGER_ROWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FULLY_PROJECTED: std::cell::RefCell<lru::SessionLru<lru::OwnedSessionKey, (), 32>> = std::cell::RefCell::new(lru::SessionLru::new());
}

/// Whether `session`'s transcript is already fully projected (no unprojected tail slicing pending).
/// Used to gate `at_end` in `timeline_fx_stamp` so scrolling 1 px off/onto bottom on a settled,
/// already-projected transcript invalidates zero `fade_inputs` bits.
pub fn is_fully_projected<S: TimelineHost>(s: &S, session: &str) -> bool {
    if projection::is_climbing() { return false; }
    if s.with_transcript(session, |t| t.messages.len() <= 300) == Some(true) { return true; }
    let lookup = (s.transcript_source_id(), session);
    FULLY_PROJECTED.with_borrow(|m| m.get(&lookup as &dyn lru::SessionKey).is_some())
}

/// Logical input ranges visited by reply discovery, not Markdown parser bytes.
/// `full` is the work of visiting every eligible source from byte zero.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReplyScans {
    pub full: u64,
    pub visited: u64,
    pub resumed: u64,
    pub cold: u64,
}

thread_local! {
    static REPLY_SCANS: std::cell::Cell<ReplyScans> = const {
        std::cell::Cell::new(ReplyScans { full: 0, visited: 0, resumed: 0, cold: 0 })
    };
}

pub fn take_reply_scans() -> ReplyScans { REPLY_SCANS.take() }

fn record_reply_scan(start: usize, len: usize) {
    let mut scans = REPLY_SCANS.get();
    scans.full += len as u64;
    scans.visited += (len - start) as u64;
    scans.resumed += u64::from(start != 0);
    scans.cold += u64::from(start == 0);
    REPLY_SCANS.set(scans);
}

pub fn timeline_reset_row_builds() { ROW_BUILDS.set(0); }

pub fn timeline_row_builds() -> usize { ROW_BUILDS.get() }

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
    pub prompt_lead: rhythm::PromptLead,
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
    TurnFooter { reply: Option<u32>, anchor: u32, interrupted: bool, sources: bool, extra: f32 },
    /// A prompt's images, and a group's tool-result images (by tool call ids in `start..end`):
    /// built, and so fetched and decoded, only when the row mounts.
    UserImages { id: String, pt: f32 },
    ToolImages { start: u32, end: u32, tools: Box<[String]> },
    /// Changed files: the run that ended at message `detail.idle` (its idle marker), from prompt
    /// `from`, which changed `detail.files`.
    /// `detail.pt`: the room over Changed files (`pt-4`, less what the reply's footer leaves under it).
    TurnDiff { from: Box<str>, detail: Box<TurnDiffDetail> },
}

/// Turn-relative positions and their memo signature. A group can move within its turn
/// during chunk assembly; only that relocation changes the signature.
#[derive(Clone, PartialEq)]
pub struct GroupLocs {
    locs: Box<[turns::Loc]>,
    pub(crate) digest: u64,
}

impl GroupLocs {
    pub(crate) fn new(locs: Vec<turns::Loc>) -> Self {
        Self { digest: Self::signature(&locs), locs: locs.into_boxed_slice() }
    }

    fn shift(&mut self, by: u32) {
        for loc in &mut self.locs { loc.entry += by; }
        self.digest = Self::signature(&self.locs);
    }

    fn signature(locs: &[turns::Loc]) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        locs.hash(&mut h);
        h.finish()
    }
}

impl std::ops::Deref for GroupLocs {
    type Target = [turns::Loc];
    fn deref(&self) -> &Self::Target { &self.locs }
}

/// Direct block kind on [`TurnRow`] so virtual rows reconstruct their steps from `loc` /
/// `group` without re-folding the turn.
#[derive(Clone, PartialEq)]
pub enum TurnRowKind {
    Group {
        after_changes: bool,
        group: std::rc::Rc<GroupLocs>,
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
    pub(crate) fn new(messages: &'a [Message]) -> Self { Self { messages, ids: None } }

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

/// `O(1)` check whether `n` echoes a composer (`!`) shell command in `t.messages[..shown]`.
#[inline]
pub(crate) fn echoes_user_shell_in(t: &Transcript, shown: usize, n: &model::Notice) -> bool {
    finished_shell_id(n).is_some_and(|shell_id| t.has_user_shell_before(shell_id, shown))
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

/// Like [`entries_in`], using `t`'s `O(1)` user-shell index over `t.messages[..shown]`.
pub(crate) fn entries_for<'a>(t: &Transcript, shown: usize, messages: &'a [Message], detail: &crate::detail::Detail) -> Vec<Entry<'a>> {
    messages.iter().map(|m| match m {
        Message::Assistant(a) => Entry::Step(a),
        Message::Note { step, .. } => Entry::Step(step),
        Message::Notice(n) if n.kind == model::NoticeKind::Idle => Entry::Idle,
        Message::Notice(n) if echoes_user_shell_in(t, shown, n) => Entry::Skip,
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

/// Desktop's `tailSize`, the room under the timeline's last row (`virtualizer.tsx:156-160`, its
/// `paddingEnd`): 36 pt Working lane, 14 pt gap, 32 pt activity pill (44 on touch) and 10 pt
/// composer gap. The run's turn's tail (`tail::turn_tail`) holds the Working lane, and
/// activity pills float inside the rest so they never push rows above or double-count the lane.
const TAIL: f32 = 92.0;
/// Viewport multiplier kept mounted either side of the timeline's virtual window.
pub(crate) const BOTTOM_OVERSCAN: f32 = 0.5;

/// Shared environment captured once behind `Rc` by `timeline()`'s virtual-list closures
/// (`on_visible_rows`, row keys, row builder, known heights, and unmeasured estimates) so every
/// `line_reveal` / streaming frame allocates one shared capture instead of 4-5 redundant
/// `Rc<Projection>` / `Rc<Marks>` / `String` clones.
struct TimelineVirtualEnv {
    id: Box<str>,
    focus_key: std::rc::Rc<str>,
    specs: std::rc::Rc<Projection>,
    marks: std::rc::Rc<crate::recall::Marks>,
    row_ctx: stamp_cache::TimelineRowCtx,
    pal: Pal,
    sticky: f32,
    layout: u64,
    est: Option<(f32, Option<Box<str>>)>,
}

/// The timeline, running down to the composer under the pills' `lane` (`jump::over`): at its end
/// its last row stands over the lane, clear of the fade into the composer. When `header` is
/// `Some(hdr)`, mounts `hdr` directly inside `scroll-{id}` to preserve the legacy caller contract
/// (prefer [`timeline_with_top`] with a stationary sibling overlay for `PoseOnly`).
pub fn timeline<S: TimelineHost>(s: &S, p: &Pal, id: &str, t: Option<&Transcript>, lane: f32, header: Option<El>) -> El {
    let top = if header.is_some() { crate::style::HEADER_H } else { 0.0 };
    timeline_inner(s, p, id, t, lane, top, header)
}

/// The timeline with an explicit top header clearance `top` (`HEADER_H` when a stationary
/// identity header sits above the viewport, else `0.0`).
pub fn timeline_with_top<S: TimelineHost>(s: &S, p: &Pal, id: &str, t: Option<&Transcript>, lane: f32, top: f32) -> El {
    timeline_inner(s, p, id, t, lane, top, None)
}

fn timeline_inner<S: TimelineHost>(s: &S, p: &Pal, id: &str, t: Option<&Transcript>, lane: f32, top: f32, header: Option<El>) -> El {
    // A place coming back (`crate::returning`) lands in the commit whose transcript has its row,
    // the one that first draws the rows: until then the timeline keeps its loading look rather
    // than draw its end and then move to the place.
    let t = t.filter(|_| !s.ends().due(id));
    let sticky = if top > 0.0 || header.is_some() { crate::style::HEADER_H } else { 0.0 };
    crate::style::set_sticky_top(sticky);
    crate::knobs::sync_tables(s.knobs());
    let suppress_decorative = s.software_decorative_reduced();
    let e = crate::experiments::stream_edge_for(s.knobs(), suppress_decorative);
    let growth_spring = if suppress_decorative { rune::Spring::NONE } else { crate::knobs::growth(s.knobs()) };
    let specs = t.map(|t| rows(s, t)).unwrap_or_default();
    if let Some(t) = t {
        let lookup = (s.transcript_source_id(), t.session.as_str());
        FULLY_PROJECTED.with_borrow_mut(|m| {
            if projection::is_climbing() { m.remove(&lookup as &dyn lru::SessionKey); }
            else { m.insert_or_evict(lru::OwnedSessionKey(lookup.0, t.session.clone()), ()); }
        });
    }
    let eager = EAGER_ROWS.get();
    // Where it's drawn, for its place when it shows again (`recall`).
    let marks = s.ends().recall.marks(id);
    marks.set_header(sticky);
    let more_above = s.more_above(id);
    let nested = t.is_none() && s.partial_output(id).is_some();
    let has_inline_header = header.is_some();
    // Record the scrollport's structure for the fast-scroll probe and composer launches.
    let mut facts = crate::recall::ScrollFacts::timeline(top > 0.0 || has_inline_header, has_inline_header, t.map(|_| eager), nested, more_above);
    if lane > 0.0 { facts.0 |= crate::recall::ScrollFacts::ACTIVITY_LANE; }
    marks.set_scroll_facts(facts);
    // At the end Jump to latest is hidden. The ordinary lane and fade clear
    // the last line regardless of which prompt is open or how its controls fit.
    let fade_floor = crate::jump::fade(s, crate::jump::lane(true).max(lane));
    let scroll_key = format!("scroll-{id}");
    let shared_focus_key: std::rc::Rc<str> = std::rc::Rc::from(scroll_key.as_str());
    let select_key = std::rc::Rc::clone(&shared_focus_key);
    // Follow the live split. The start-edge hold in packages/app/src/session/timeline/virtualizer.tsx
    // makes end-aligned bubbles jump and would offset rows a second time on close.
    let mut stack = col()
        .key("timeline").w_full().center().px(crate::style::sides() / 2.0).pt(crate::style::timeline_top())
        // Constant: Working's clearance over the activity pill lives in the run's turn's tail
        // (`RowContent::TurnTail`), which glides, so the room under the timeline never snaps.
        .pb(((if crate::style::hover_none() { 104.0 } else { TAIL }) - crate::working::LANE).max(fade_floor))
        // One selection across the whole timeline, as a page's: a drag runs from a prompt
        // through tools and replies, Cmd+A takes every message, and Shift+Arrow / Home / End
        // extend it (Rune's `selection_extend_key`, as a browser's page). No caret browsing: a
        // click in a reply drew a text caret there, as if the reply could be typed into, while
        // typing went to the composer.
        .selection_group(true).tab_index(-1).no_focus_ring()
        .on_selection_change(move |s: &mut S, change: &rune::SelectionChange, tx: &mut Tx| on_selection_change(s, &select_key, change, tx))
        // Rows stack on whole points, as Desktop's virtualizer rounds each row's measured
        // height and places it at the running total (`virtualizer.tsx:362,370,1081`).
        .whole_rows().growth(GrowthSpec { spring: growth_spring, edge: e });
    stack = marks.stack(stack);
    let latest_copy = t.and_then(|t| parts::latest_copy_message(s, t));
    // Eager construction is the benchmark and regression-test reference.
    if eager && let Some(t) = t {
        let _marks = crate::recall::enter(std::rc::Rc::clone(&marks));
        let (vis_marks, vis_keys) = (std::rc::Rc::clone(&marks), std::rc::Rc::clone(&specs));
        stack = stack
            .on_visible_rows(move |_: &mut S, shown| {
                vis_marks.set_at_top(shown.start == 0);
                vis_marks.shown(
                    (shown.start.min(vis_keys.len())..shown.end.min(vis_keys.len()))
                        .filter_map(|i| vis_keys.get(i).filter(|r| !matches!(r.content, RowContent::Gap { .. })).map(|r| r.key.as_str())),
                );
                false
            })
            .virtualize(80.0)
            .children((0..specs.len()).filter_map(|i| specs.get(i)).map(|r| {
                let el = r.build(s, p, t, &specs, e.word_fade, latest_copy).key(r.key.clone());
                if matches!(r.content, RowContent::Gap { .. }) { el } else { marks.row(&r.key, el) }
            }));
    } else if t.is_some() {
        let layout_info = row_height::layout(s, p, &scroll_key);
        let layout = layout_info.hash;
        let row_ctx = stamp_cache::TimelineRowCtx::new(s, p, id, t, sticky, layout, e.word_fade, latest_copy);
        let est = layout_info.col_w.map(|col_w| (col_w, row_height::settling_row(s, id)));
        let settling_est = est.as_ref().and_then(|(_, sr)| sr.as_deref());
        let n = specs.len();
        // A projection kept from the last build has the keys it had: the list needn't ask each
        // row's again.
        let version = specs.generation;
        // Skip scanning `0..specs.len()` in `sync_known_heights_checked` and
        // `sync_row_estimates_checked` on steady-state commits (composer typing, `plugin:perf`
        // ticks, unchanged warm tab returns) for hosts that expose a transcript version.
        // Unversioned hosts (e.g. storyboards) omit the stamps and keep per-commit scanning.
        let has_version = s.transcript_version(id).is_some();
        let heights_ver = has_version.then(|| row_height::heights_version(s, id, &specs, &marks, layout));
        let estimates_ver = has_version.then(|| row_height::estimates_version(s, id, &specs, layout, settling_est));
        let has_est = est.is_some();
        let env = std::rc::Rc::new(TimelineVirtualEnv {
            id: Box::from(id), focus_key: shared_focus_key, specs, marks: std::rc::Rc::clone(&marks),
            row_ctx, pal: *p, sticky, layout, est,
        });
        let (env_vis, env_key, env_row, env_h) = (std::rc::Rc::clone(&env), std::rc::Rc::clone(&env), std::rc::Rc::clone(&env), std::rc::Rc::clone(&env));
        stack = stack
            .on_visible_rows(move |_: &mut S, shown| {
                env_vis.marks.set_at_top(shown.start == 0);
                env_vis.marks.shown((shown.start.min(env_vis.specs.len())..shown.end.min(env_vis.specs.len()))
                    .filter_map(|i| env_vis.specs.get(i).filter(|r| !matches!(r.content, RowContent::Gap { .. })).map(|r| r.key.as_str())));
                false
            })
            .virtual_rows_key_with(n, 80.0,
                move |_: &S, i, emit| emit(env_key.specs.get(i).map_or("", |r| r.key.as_str())),
                move |s: &S, i| {
                    // Rows build after this returns, maybe beside another timeline's.
                    crate::style::set_sticky_top(env_row.sticky);
                    let _marks = crate::recall::enter(std::rc::Rc::clone(&env_row.marks));
                    let _viewable_pass = crate::tools::enter_viewable_pass();
                    let _render_tier = env_row.row_ctx.table_knobs.apply();
                    let Some(r) = env_row.specs.get(i) else { return col() };
                    if matches!(r.content, RowContent::Gap { .. }) {
                        return s.with_transcript(&env_row.id, |t| r.build_with(s, &env_row.pal, t, &env_row.specs, &env_row.row_ctx, None, None)).unwrap_or_else(el);
                    }
                    // A row that leaves the mounted range takes its focused control with it: the
                    // viewport takes focus then, without scrolling, so the scroll keys keep working
                    // (official `session/timeline/virtualizer.tsx`, opencode#65921), not a control
                    // somewhere else.
                    let highlighted = env_row.row_ctx.highlighted_row.as_deref() == Some(r.key.as_str());
                    let make_shell = |shape: Option<u64>| row_build::RowShell {
                        highlighted, marks: &env_row.marks, shaped: shape.is_some(),
                        mark_id: env_row.marks.prepare_row(&r.key, shape), focus_key: &env_row.focus_key,
                    };
                    s.with_transcript(&env_row.id, |t| {
                        let settle_eligible = i < env_row.specs.stamp_settled_rows && !r.streaming && !r.is_live_turn_row(&env_row.specs) && !EAGER_ROWS.get();
                        if settle_eligible {
                            let find_ver = s.find_row_version(&r.key);
                            if let Some(hit) = stamp_cache::lookup(s, t, r, &env_row.specs, &env_row.row_ctx, find_ver) {
                                if hit.hold_math && let Some(m) = s.math_client() { m.hold(); }
                                let shell = make_shell(hit.shape);
                                let combined = stamp_cache::combine_shell_ver(hit.ver_hash, Some(shell));
                                return rune::memo(r.key.as_str(), combined, || {
                                    let build = || r.build_unmemoized(s, &env_row.pal, t, &env_row.specs, env_row.row_ctx.fade, env_row.row_ctx.latest_copy);
                                    let el = if hit.collect_math { rune_kit::math::collect(&r.key, build) } else { build() };
                                    r.apply_shell(&env_row.pal, Some(shell), el)
                                });
                            }
                            let shape = row_height::shape(s, t, r, env_row.layout);
                            let write = stamp_cache::CacheWrite { shape, find_ver };
                            return r.build_with(s, &env_row.pal, t, &env_row.specs, &env_row.row_ctx, Some(make_shell(shape)), Some(write));
                        }
                        let shape = row_height::shape(s, t, r, env_row.layout);
                        r.build_with(s, &env_row.pal, t, &env_row.specs, &env_row.row_ctx, Some(make_shell(shape)), None)
                    }).unwrap_or_else(|| {
                        let row_el = if highlighted { col().fill(env_row.pal.accent.alpha(0.12)).radius(8.0) } else { col() };
                        env_row.marks.row_shaped(&r.key, row_el, None).focus_return(&*env_row.focus_key)
                    })
                },
            )
            .virtual_rows_version(version)
            // Desktop mounts the visible rows plus a small overscan (`packages/app/src/
            // session/timeline/virtualizer.tsx`, `defaultRangeExtractor` with overscan: 2).
            // Rune's generic pinned-list default forces at least 32 rows to mount. A chat
            // row can be many screens of Markdown, making every tab visit shape and lay out
            // dozens of invisible replies. Use a viewport budget instead, including at end.
            .virtual_overscan(BOTTOM_OVERSCAN, 0.25)
            // Switching back starts from the heights this tab already drew, rather than
            // mounting a screenful of 80 pt estimates that may each be 2,000 pt replies.
            .virtual_row_heights(move |s: &S, i| {
                if i >= env_h.specs.stable_rows { return None; }
                let r = env_h.specs.get(i)?;
                // A gap is fixed height, not measured: answer it exactly instead of letting the
                // list fall back to its 80 pt uniform estimate for an unmounted row.
                if let RowContent::Gap { height, divider } = &r.content { return Some(RowSpec::gap_height(s, *height, *divider)); }
                s.with_transcript(&env_h.id, |t| {
                    env_h.marks.height_for(&r.key, || {
                        if env_h.specs.stable_rows >= env_h.specs.len() { row_height::shape(s, t, r, env_h.layout) }
                        else { row_height::prefix_shape(s, t, r, env_h.layout) }
                    })
                }).flatten()
            });
        if let Some(hv) = heights_ver { stack = stack.virtual_row_heights_version(hv); }
        // Unmeasured-only conservative lower-bound estimates for cold opens (`rune#4183`): never
        // clears `measured[r]`, skips already-measured rows, and sits strictly below `known[r]`.
        if has_est {
            stack = stack.virtual_row_estimates(move |s: &S, i| {
                let (col_w, settling_row) = env.est.as_ref()?;
                if i >= env.specs.stable_rows { return None; }
                let r = env.specs.get(i)?;
                let _paused = rune::tracked::Paused::new();
                s.with_transcript(&env.id, |t| {
                    row_height::estimate(s, t, r, *col_w, env.row_ctx.fold_user, env.row_ctx.wrap_code, settling_row.as_deref())
                }).flatten()
            });
            if let Some(ev) = estimates_ver { stack = stack.virtual_row_estimates_version(ev); }
        }
    }
    if t.is_none() {
        if let Some(head)=s.partial_output(id) {
            let copy_label = format!("{} · {}", opencode_i18n::t!("ui.message.copy"), opencode_i18n::t!("plugin.file.view.preview"));
            let session=id.to_owned();
            stack=stack.child(col().key("output-preview").w_full().max_w(crate::style::content_w()).padding(12.0).gap(4.0).fill(p.bg_base)
                .child(text(opencode_i18n::t!("plugin.file.view.preview")).font(crate::style::UI_MED).color(p.text))
                .child(crate::scroller::scroller("output-head").dismiss_keyboard_on_drag().hidden(col().w_full().max_h(240.0),crate::tools::preview_words::<S>(p,head)))
                .child(row().key("copy-preview").self_start().role("button").focusable(true).label(copy_label.clone()).px(8.0).min_h(28.0).center().radius(6.0).hover(p.hover).fill(p.layer2)
                    .on_press(move |s:&mut S,tx:&mut Tx|{if let Some(part)=s.partial_output(&session){tx.copy(part.to_owned());}})
                    .child(text(copy_label).font(UI).color(p.text))));
        }
        // Official's session page shows only its header while the messages load: no spinner, no
        // words, at any delay (`session/screen.tsx:451-454`). A read that failed says why, with Retry.
        if let Some(why) = s.loading_error(id) {
            let session = id.to_owned();
            stack = stack.child(
                row().key("loading").w_full().max_w(crate::style::content_w()).h(40.0).gap(8.0).center()
                    .child(text(why).font(UI).color(p.faint))
                    .child(
                        row().key("loading-retry").role("button").focusable(true).label_static(opencode_i18n::t!("common.retry")).px(8.0).min_h(28.0).center().radius(6.0).hover(p.hover).fill(p.layer2)
                            .on_press(move |s: &mut S, tx: &mut rune::Tx| s.retry_loading(&session, tx))
                            .child(text(opencode_i18n::t!("common.retry")).font(UI).color(p.text)),
                    ),
            );
        }
    }
    let top_slot = header.or_else(|| {
        (top > 0.0).then(|| el().key("header-spacer").w_full().h(crate::style::HEADER_H).shrink_by(0.0).inert().a11y_hidden())
    });
    let near_id = id.to_owned();
    marks.view(col())
        .key(scroll_key).grow(1.0).shrink().min_h(0.0).w_full()
        .scroll(ScrollSpec { stick_bottom: true })
        // On touch devices, dragging the conversation dismisses the software keyboard (iOS Messages UX).
        .keyboard_dismiss_mode(if crate::style::touch_controls() { KeyboardDismissMode::OnDrag } else { KeyboardDismissMode::None })
        // It scrolls with the keys once a click focuses it but is no Tab stop, as Desktop's
        // `ScrollView` (`tabIndex={-1}` and its own `onKeyDown`, `scroll-view.tsx`,
        // opencode#65758), with no ring: the rows inside show focus (opencode#65690).
        .focusable(true).tab_index(-1).role("region").label_static(opencode_i18n::t!("ui.scrollView.ariaLabel")).no_focus_ring()
        .on_key(S::on_timeline_key)
        // Either a legacy inline header or the non-sticky `HEADER_H` spacer preserving scroll
        // coordinates while the stationary overlay header sits outside `scroll-{id}` (`rune#6503`).
        .children(top_slot)
        // With older messages still to land above, the rows stand at the viewport's end even while
        // they are shorter than it (a restored session's saved last turns in a tall window, a
        // newest page of short messages): where they stay once the rest is above them. Without
        // this they started at the top and moved down by what the viewport had left (70 pt in a
        // 1200 px window) when the server's page landed. A whole short session starts at the top.
        .children(more_above.then(|| el().key("above").grow(1.0)))
        .child(stack)
        // Certificate-bounded near-top observer (`rune#6503`): fires only on threshold crossings
        // and rebuilds only when the host reports a view change.
        .on_near_top_if(pose::NEAR_TOP_PT, move |s: &mut S, near| s.on_timeline_near_top(&near_id, near))
}

/// Transcript `t`'s rows, top to bottom, projected afresh ([`rows`] keeps them while what they
/// read holds).
#[allow(dead_code)]
pub(crate) fn project<S: TimelineHost>(s: &S, t: &Transcript) -> Vec<RowSpec> {
    let inputs = span::Inputs::read(s, t);
    span::project(s, t, &inputs, 0..inputs.shown, true).flatten()
}

/// A selection made in the timeline stops it following its end, as new rows would scroll the
/// selection, and the Quote toolbar or comment editor standing by it, away (Desktop's timeline
/// `onClick`: "Following would scroll a selection away", `virtualizer.tsx:1231-1234`). Arriving
/// back at the end follows again (`crate::follow`).
fn on_selection_change<S: TimelineHost>(s: &mut S, scroll_key: &str, change: &rune::SelectionChange, tx: &mut Tx) {
    if !change.dragging() && change.selection().is_some_and(|sel| !sel.text().is_empty()) {
        tx.release_stick_bottom(scroll_key);
    }
    S::on_timeline_selection_change(s, change, tx);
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
        RowContent::UserImages { id, .. } => t.hot_index_of(id),
        RowContent::Gap { .. } | RowContent::Pending { .. } | RowContent::PendingFooter | RowContent::PendingNotice(..) | RowContent::CompactionQueued(_) | RowContent::TurnDivider(_) => None,
    }
}

/// Projects only the single prompt-bounded span around hot message `mi` (`O(1 turn)`) instead of
/// forcing a full-transcript `projection::rows(s, t)` during `session_pages.poll` / `land_place`.
fn has_row_in_span<S: TimelineHost>(s: &S, t: &Transcript, mi: usize, key: &str) -> bool {
    let inp = span::Inputs::read(s, t);
    if mi >= inp.shown { return false; }
    let msgs = &t.messages[..inp.shown];
    let mut start = t.prev_user_at_or_before(mi).unwrap_or(0);
    while start > 0 && !span::boundary(msgs, start) {
        start = t.prev_user_at_or_before(start - 1).unwrap_or(0);
    }
    let mut end = t.first_user_in(mi + 1..inp.shown).unwrap_or(inp.shown);
    while end < inp.shown && !span::boundary(msgs, end) {
        end = t.first_user_in(end + 1..inp.shown).unwrap_or(inp.shown);
    }
    span::project(s, t, &inp, start..end, end == inp.shown).chunks.iter().any(|c| c.iter().any(|r| r.key == key))
}

/// Whether transcript `t` has a row keyed `key`: answers unambiguous message-keyed rows (`u-`,
/// `ui-`, `d-`, `cmp-`, `t-`, `e-`, `td-`, `th-`, `tail-`, non-switch `n-`) via `TranscriptIndex`
/// in O(1) or a single local turn span, falling back to authoritative `rows(s, t)` for switch
/// notices (which can collapse across blank prompts) and ambiguous tool-call / `c-*` keys.
pub fn has_row<S: TimelineHost>(s: &S, t: &Transcript, key: &str) -> bool {
    let revert = s.session_revert(&t.session);
    let shown = t.visible_len(revert);
    let is_digits = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    if let Some(id) = key.strip_prefix("u-") {
        if let Some(i) = t.hot_index_of(id) {
            return i < shown && matches!(t.messages.get(i), Some(Message::User { id, text }) if !text.is_blank() || !model::user_comments(id).is_empty());
        }
        return revert.is_none() && s.inbox_for(&t.session).is_some_and(|inbox| {
            inbox.steering().any(|it| it.id == id && (!it.text.trim().is_empty() || !model::user_comments(&it.id).is_empty() || !attachments::any(&it.id)))
        });
    }
    if let Some(id) = key.strip_prefix("ui-") {
        if t.hot_index_of(id).is_some_and(|i| i < shown && matches!(t.messages.get(i), Some(Message::User { .. }))) {
            return attachments::any(id);
        }
        return revert.is_none() && s.inbox_for(&t.session).is_some_and(|i| i.steering().any(|it| it.id == id)) && attachments::any(id);
    }
    if let Some(id) = key.strip_prefix("d-") {
        return t.hot_index_of(id).is_some_and(|i| {
            i + 1 < shown
                && matches!(t.messages.get(i), Some(Message::Assistant(a)) if a.failure().is_some_and(|f| interrupted(&f.kind)))
                && matches!(t.messages.get(i + 1), Some(Message::Assistant(_)))
        });
    }
    if let Some(rest) = key.strip_prefix("cmp-") {
        let Some((id, _)) = rest.rsplit_once('-') else { return false };
        return t.hot_index_of(id).is_some_and(|i| {
            i < shown && matches!(t.messages.get(i), Some(Message::Compaction(c)) if crate::compaction::pieces(c).iter().any(|p| p.key(id) == key))
        });
    }
    if let Some(rest) = key.strip_prefix("t-") && let Some((id, n_str)) = rest.rsplit_once('-') && let Ok(n) = n_str.parse::<usize>() {
        if let Some(mi) = t.hot_index_of(id) {
            if mi >= shown { return false; }
            let step = match t.messages.get(mi) { Some(Message::Assistant(a)) => a, Some(Message::Note { step, .. }) => &**step, _ => return false };
            let Some((pi, text)) = step.parts.iter().enumerate().filter_map(|(pi, p)| match p { Part::Text { text } => Some((pi, text)), _ => None }).nth(n) else { return false };
            if text.is_blank() { return false; }
            if s.timeline_detail().placement(crate::detail::Category::Commentary) == crate::detail::Placement::Separate || step.text_phase(pi) == Some(model::TextPhase::FinalAnswer) { return true; }
            return has_row_in_span(s, t, mi, key);
        }
        if t.hot_index_of("").is_none() { return false; }
    }
    if let Some(id) = key.strip_prefix("e-").or_else(|| key.strip_prefix("td-")) {
        return t.hot_index_of(id).is_some_and(|mi| mi < shown && has_row_in_span(s, t, mi, key));
    }
    if let Some(id) = key.strip_prefix("tail-") && !id.is_empty() {
        return t.hot_index_of(id).is_some_and(|mi| mi < shown && has_row_in_span(s, t, mi, key));
    }
    if let Some(rest) = key.strip_prefix("th-") && let Some((id, n)) = rest.rsplit_once('-') && is_digits(n) {
        if let Some(mi) = t.hot_index_of(id) { return mi < shown && has_row_in_span(s, t, mi, key); }
        if t.hot_index_of("").is_none() { return false; }
    }
    if let Some(id) = key.strip_prefix("n-") {
        if let Some(mi) = t.hot_index_of(id) {
            if mi >= shown { return false; }
            let is_switch = matches!(t.messages.get(mi), Some(Message::Notice(n)) if matches!(n.kind, model::NoticeKind::Agent { .. } | model::NoticeKind::Model { .. } | model::NoticeKind::Moved { .. }));
            if !is_switch { return has_row_in_span(s, t, mi, key); }
        } else {
            let detail = s.timeline_detail();
            return revert.is_none() && s.inbox_for(&t.session).is_some_and(|i| {
                i.waiting_notices().any(|n| n.id == id && !echoes_user_shell_in(t, shown, n) && crate::detail::notice_placement(n, &detail) != crate::detail::Placement::Hidden && turns::notice_row_key(n, &detail) == key)
            });
        }
    }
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

/// An abort or interruption, which Desktop doesn't report as an error: the turn's tail says
/// Interrupted instead (`tail::turn_tail`).
pub fn interrupted(kind: &str) -> bool {
    let bytes = kind.as_bytes();
    bytes.windows(5).any(|w| w.eq_ignore_ascii_case(b"abort"))
        || bytes.windows(9).any(|w| w.eq_ignore_ascii_case(b"interrupt"))
}

/// The direction of the prompt message `mi` answers (the last prompt at or before it), which its
/// reply reads in until its own words arrive (`O(log U)` via `Transcript`'s user index).
fn prompt_dir(t: &Transcript, mi: usize) -> Option<rune::Direction> {
    let idx = t.prev_user_at_or_before(mi)?;
    let Message::User { text, .. } = t.messages.get(idx)? else { return None };
    text.with_str(rune::Direction::of)
}
