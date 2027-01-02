//! The timeline's vertical rhythm, as Desktop's New timeline spaces rows
//! (`timeline-next/spacing.ts`, `timeline-next.css`): by who did what. Each thing the user did
//! (a prompt, a command) stands apart, the agent's reply reads as one stretch, and what happened
//! to the session (a switch, a notice) sits together. The room is measured between what a reader
//! sees (a line of text, a card's edge), never between the rows' boxes:
//!
//! | above, below                                                    | gap     |
//! |-----------------------------------------------------------------|---------|
//! | a different block, or either is the user's, or work reporting back | `L` 32 |
//! | the agent's words beside its activity, in a block               | `M` 20  |
//! | two of the same kind (words, or lines of activity), in a block  | `S` 16  |
//!
//! Dividers and compactions classify as `Who::Event` rows spaced `L` (32 pt) from prompts and
//! agent blocks (`timeline-next/spacing.ts` `rowBlock`), while stacked dividers keep their own
//! `DIVIDER_GAP_PT` line-to-line (`compaction::side`). Changed files and the running turn's tail keep
//! their own room. A finished turn's footer (`TurnFooter`) holds its own height above the `L`
//! (32 pt) inter-turn gap (`timeline-next/spacing.ts`, `timeline-next.css:20-22`).
//!
//! A row holds the room over what it shows, so a row that arrives brings its own room and the
//! settled row above it never grows after the fact; prompts and dividers place their top room on
//! the row above them so older history loading above never shifts what is on screen ([`space_at`]).

use std::cell::RefCell;

use opencode_kit::model::{Message, Part, ProseText, Transcript};

use super::lru::{SessionLru, ensure_rest_hook};
use super::{PendingKind, RowContent, RowSpec};
use crate::turns::{self, Block};

/// The small gap: between rows of activity in a reply, or a run of session events
/// (`--timeline-gap-s`).
pub const S: f32 = 16.0;
/// The medium gap: between the agent's words and its activity (`--timeline-gap-m`).
pub const M: f32 = 20.0;
/// The large gap: around each thing the user did, and wherever a block starts
/// (`--timeline-gap-l`).
pub const L: f32 = 32.0;
/// The prompt owns this part of the gap whether Working or the first reply follows it
/// (packages/app/src/session/timeline/message-timeline.tsx, StatusLane). Keep it on
/// one growth track: a folding tail can shed it faster than streaming text opens.
pub(super) const PROMPT_LEAD: f32 = L - M;

/// A wordless tail directly under a prompt keeps the same landing motion even
/// when an empty completion folds the gap away before Working finishes fading.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptLead { None, Present, Retiring }

/// A notice's room over it where nothing here spaces it (under a divider or a footer).
pub const NOTICE_PT: f32 = 12.0;

/// Who a row is (`TimelineBlock`); `None` spaces itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Who {
    User = 0,
    Agent = 1,
    Event = 2,
}

/// What a row shows (`TimelineItem`): the agent's words, or a line of activity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Item {
    Prose = 0,
    Line = 1,
}

const FLAG_WHO_MASK: u8 = 0b0000_0011;
const FLAG_ITEM_LINE: u8 = 1 << 2;
const FLAG_REPORTS: u8 = 1 << 3;
/// An `AssistantPart` activity row (`timeline-next/row.tsx:808-830`, `opencode#67434`):
/// blocks stand `M` (20 pt) apart except between a standalone `execute` part row and its own
/// immediately following script file changes, which keep `S` (16 pt).
const FLAG_ASSISTANT_PART: u8 = 1 << 4;
/// Standalone `22 pt` icon tile row (`Timeline icon tiles`): measures from the tile's edges
/// (`TILE_INSET = 3 pt`) against prose/thoughts, while adjacent tile rows keep a crisp `14 pt`
/// tile-to-tile stack pitch (`20 pt` text-to-text).
const FLAG_TILE: u8 = 1 << 5;
const FLAG_SCRIPT_MASK: u8 = 0b1100_0000;
const FLAG_SCRIPT_EXECUTE: u8 = 0b0100_0000;
const FLAG_SCRIPT_CHANGES: u8 = 0b1000_0000;

/// A row's place in the rhythm: who and what, how far inside its box what shows starts and
/// ends (a 28 pt trigger's 16 pt line sits 6 in; Markdown's trimmed half-leading, prose_insets), whether it
/// is work reporting back, which always starts a block, and the room at its foot a finished
/// turn's tail holds (`tail::settled_tail`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edges {
    top: f32,
    bottom: f32,
    /// Non-zero 32-bit hash of the script ID when this row is a standalone `Calls::One` `execute`
    /// part (`FLAG_SCRIPT_EXECUTE`) or `Calls::Files` starting with a `Step::Change`
    /// (`FLAG_SCRIPT_CHANGES`). Mutually exclusive by block kind, so one field serves both.
    script_tag: u32,
    /// Bit-packed `Who` (0..2), `Item` (2), `reports` (3), `assistant_part` (4), `tile` (5),
    /// and script role (6..8).
    flags: u8,
}

const _: () = assert!(std::mem::size_of::<Edges>() == 16);

impl Edges {
    #[inline]
    const fn with_flag(mut self, flag: u8) -> Self {
        self.flags |= flag;
        self
    }

    #[inline]
    const fn with_top(mut self, top: f32) -> Self {
        self.top = top;
        self
    }

    #[inline]
    const fn with_bottom(mut self, bottom: f32) -> Self {
        self.bottom = bottom;
        self
    }

    #[inline]
    const fn with_script(mut self, role: u8, tag: u32) -> Self {
        if tag != 0 {
            self.flags = (self.flags & !FLAG_SCRIPT_MASK) | role;
            self.script_tag = tag;
        }
        self
    }

    #[inline]
    const fn who(self) -> Who {
        match self.flags & FLAG_WHO_MASK {
            0 => Who::User,
            1 => Who::Agent,
            _ => Who::Event,
        }
    }

    #[inline]
    const fn item(self) -> Item {
        if self.flags & FLAG_ITEM_LINE != 0 { Item::Line } else { Item::Prose }
    }

    #[inline]
    const fn reports(self) -> bool {
        self.flags & FLAG_REPORTS != 0
    }

    #[inline]
    const fn assistant_part(self) -> bool {
        self.flags & FLAG_ASSISTANT_PART != 0
    }

    #[inline]
    const fn tile(self) -> bool {
        self.flags & FLAG_TILE != 0
    }

    #[inline]
    const fn execute_tag(self) -> u32 {
        if self.flags & FLAG_SCRIPT_MASK == FLAG_SCRIPT_EXECUTE { self.script_tag } else { 0 }
    }

    #[inline]
    const fn changes_script_tag(self) -> u32 {
        if self.flags & FLAG_SCRIPT_MASK == FLAG_SCRIPT_CHANGES { self.script_tag } else { 0 }
    }
}

const fn edges(who: Who, item: Item, inset: f32) -> Edges {
    let flags = (who as u8) | if matches!(item, Item::Line) { FLAG_ITEM_LINE } else { 0 };
    Edges { top: inset, bottom: inset, script_tag: 0, flags }
}

const TILE_EDGES: Edges = edges(Who::Agent, Item::Line, crate::activity::tiles::TILE_INSET)
    .with_flag(FLAG_ASSISTANT_PART | FLAG_TILE);

/// Edge-to-edge gap between two stacked `22 pt` icon tiles (`20 pt` text-to-text, `36 pt` pitch).
const TILE_STACK: f32 = 14.0;

fn script_tag(id: &str) -> u32 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    id.hash(&mut h);
    let raw = h.finish();
    ((raw ^ (raw >> 32)) as u32).max(1)
}

/// A 28 pt trigger around a 16 pt line.
pub(super) const LINE_INSET: f32 = 6.0;
/// Half-leading over and under `md` in points, as Desktop trims it (`timeline-next.css:449-452`,
/// `text-box: trim-both text`): Inter's ascent (1984/2048 em) and descent (494/2048) rounded to
/// device pixels, the leading floored above them and the rest below, as Blink splits it and Rune
/// lays the line out.
fn line_insets(md: rune::TextStyle) -> (f32, f32) {
    let s = crate::scroller::device_scale();
    let line = (md.line_px() * s * 64.0).round() / 64.0;
    let text = (md.size * s * 1984.0 / 2048.0).round() + (md.size * s * 494.0 / 2048.0).round();
    let over = ((line - text) / 2.0).floor();
    (over / s, (line - text - over) / s)
}

fn atx_heading_level(line: &str) -> Option<usize> {
    let s = line.trim_start_matches(' ');
    if line.len() - s.len() > 3 { return None; }
    let n = s.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&n) { return None; }
    let rest = &s[n..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) { return None; }
    Some(n)
}

fn atx_heading(line: &str) -> Option<rune::TextStyle> {
    atx_heading_level(line).map(|n| crate::style::md_headings()[(n - 1).min(3)])
}

/// Top half-leading of `body`'s first line in points when it starts with text (rather than a
/// fenced block), matching `text-box: trim-both text` (`timeline-next.css:425-428`).
pub(crate) fn prose_top_inset(body: &str) -> f32 {
    // Only a fence or up to six heading markers and their delimiter matter.
    let text = body.trim();
    let first = text[..text.ceil_char_boundary(8)].lines().next().unwrap_or("");
    if first.starts_with("```") || first.starts_with("~~~") { 0.0 } else { line_insets(atx_heading(first).unwrap_or_else(|| crate::style::md_font(true))).0 }
}

const REPLY_TAIL_KEPT: usize = 2048;

/// Last-line Markdown classification for bottom half-leading trim, kept free of font metrics and
/// display scale so settled entries stay valid across readability and DPI changes (matching
/// [`opencode_kit::model::ProseTopKind`] for the leading edge).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum TailKind {
    None = 0,
    Body = 1,
    H1 = 2,
    H2 = 3,
    H3 = 4,
    H4 = 5,
}

#[derive(Clone, Copy)]
struct CachedReplyTail {
    code: bool,
    kind: TailKind,
}

thread_local! {
    static REPLY_TAIL_CACHE: RefCell<SessionLru<(u64, usize), CachedReplyTail, REPLY_TAIL_KEPT>> =
        RefCell::new(SessionLru::new());
}

pub(super) fn rest_trim() {
    REPLY_TAIL_CACHE.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.trim_to(0);
        }
    });
}

pub(super) fn cache_bytes() -> usize {
    REPLY_TAIL_CACHE.with(|c| c.try_borrow().map_or(0, |m| m.table_bytes()))
}

/// Returns `(closed_code_block, bottom_trim_pt)` for `text`, caching settled [`ProseText`] tail
/// facts by `(content_hash, len)` so hits avoid `ColdStr` decompression and full-body rescans
/// while evaluating half-leading against the current font and display scale.
pub(super) fn reply_tail_prose(
    text: &ProseText,
    epoch: impl FnOnce() -> Option<u64>,
) -> (bool, f32) {
    if text.is_settled() {
        if text.is_blank() {
            return (false, 0.0);
        }
        let key = (text.content_hash(), text.len());
        if let Some(cached) = REPLY_TAIL_CACHE.with_borrow_mut(|m| m.get_mut(&key).copied()) {
            return (cached.code, tail_trim(cached.kind));
        }
        let ep = epoch();
        let tail = text.with_str(|body| {
            let facts = super::row_height::reply_facts(body, ep);
            CachedReplyTail {
                code: facts.code,
                kind: facts.tail,
            }
        });
        REPLY_TAIL_CACHE.with_borrow_mut(|m| {
            m.insert_or_evict(key, tail);
        });
        ensure_rest_hook();
        return (tail.code, tail_trim(tail.kind));
    }
    let ep = epoch();
    text.with_str(|body| {
        let facts = super::row_height::reply_facts(body, ep);
        (facts.code, facts.trim)
    })
}

pub(crate) fn prose_bottom_trim_prose(body: &ProseText) -> f32 {
    reply_tail_prose(body, || None).1
}

pub(crate) fn thought_bottom_trim_body(body: &str) -> f32 {
    super::row_height::thought_facts(body, None).trim
}

fn is_non_prose_tail(last: &str, open_fence: bool) -> bool {
    open_fence
        || last.is_empty()
        || last.ends_with("```")
        || last.ends_with("~~~")
        || last.starts_with('|')
        || matches!(last, "---" | "***" | "___")
        || (last.starts_with("![") && last.ends_with(')'))
}

pub(super) fn tail_kind(last: &str, open_fence: bool) -> TailKind {
    if is_non_prose_tail(last, open_fence) {
        return TailKind::None;
    }
    match atx_heading_level(last) {
        None => TailKind::Body,
        Some(1) => TailKind::H1,
        Some(2) => TailKind::H2,
        Some(3) => TailKind::H3,
        Some(_) => TailKind::H4,
    }
}

/// Bottom half-leading for `kind` (timeline-next.css:425-428).
pub(super) fn tail_trim(kind: TailKind) -> f32 {
    let style = match kind {
        TailKind::None => return 0.0,
        TailKind::Body => crate::style::md_font(true),
        TailKind::H1 => crate::style::md_headings()[0],
        TailKind::H2 => crate::style::md_headings()[1],
        TailKind::H3 => crate::style::md_headings()[2],
        TailKind::H4 => crate::style::md_headings()[3],
    };
    line_insets(style).1
}

/// Bottom half-leading for `kind` using `thought_markdown_style` (`THOUGHT` for headings 1–6 —
/// `heading_font(4, THOUGHT)` cascades to 5–6 — `thought_font()` otherwise).
pub(super) fn thought_tail_trim(kind: TailKind) -> f32 {
    let style = match kind {
        TailKind::None => return 0.0,
        TailKind::Body => crate::style::thought_font(),
        TailKind::H1 | TailKind::H2 | TailKind::H3 | TailKind::H4 => crate::style::THOUGHT,
    };
    line_insets(style).1
}

/// Words. Every prose row trims its own bottom half-leading via `.mb(-prose_bottom_trim_prose(body))`
/// (`timeline-next.css:425-428`, `text-box: trim-both text`), so `whole_rows()` rounds the
/// trimmed height just as Blink + TanStack Virtual (`virtualizer.tsx:369`) do; the footer under
/// it moves down by the same trim (`parts::footer_top`), which its tail's room counts.
/// Like [`prose_top_inset`], reading [`opencode_kit::model::ProseText::top_kind`] in O(1) with
/// zero decompression on settled prose.
pub(crate) fn prose_top_inset_prose(body: &opencode_kit::model::ProseText) -> f32 {
    use opencode_kit::model::ProseTopKind;
    let style = match body.top_kind() {
        ProseTopKind::Fence => return 0.0,
        ProseTopKind::Body => crate::style::md_font(true),
        ProseTopKind::H1 => crate::style::md_headings()[0],
        ProseTopKind::H2 => crate::style::md_headings()[1],
        ProseTopKind::H3 => crate::style::md_headings()[2],
        ProseTopKind::H4 => crate::style::md_headings()[3],
    };
    line_insets(style).0
}

fn prose(body: &str) -> Edges {
    edges(Who::Agent, Item::Prose, 0.0).with_top(prose_top_inset(body))
}

fn prose_edges(body: &opencode_kit::model::ProseText) -> Edges {
    edges(Who::Agent, Item::Prose, 0.0).with_top(prose_top_inset_prose(body))
}

/// Block `b`'s place in the rhythm, which its row keeps from the fold that made it
/// (`RowContent::Turn`'s `detail.edges`), so spacing a turn never folds it again.
pub fn block_edges(b: &Block, tiles: bool) -> Edges {
    let part = edges(Who::Agent, Item::Line, LINE_INSET).with_flag(FLAG_ASSISTANT_PART);
    match b {
        Block::Text { body, .. } => prose_edges(body),
        // Work reporting back starts a block of its own, which the reply continues; with
        // Timeline icon tiles enabled, tiled shell reports stay on the unified tile pitch.
        Block::Events { steps, .. } => {
            if tiles {
                TILE_EDGES
            } else if steps.iter().all(|s| matches!(s, turns::Step::Notice(_))) {
                part.with_flag(FLAG_REPORTS)
            } else {
                part
            }
        }
        // A subagent's rows, its reports too, continue the reply (`spacing.ts`'s `reportsBack`
        // counts only events rows).
        Block::Subagent { .. } if tiles => TILE_EDGES,
        Block::Subagent { .. } | Block::Group { .. } | Block::Thought { .. } => part,
        Block::Calls { kind, steps, .. } => {
            let top = if *kind == turns::Calls::Files && turns::file_run_head_is_card(steps) { 0.0 } else { LINE_INSET };
            let mut e = part.with_top(top);
            if *kind == turns::Calls::One {
                if let Some(tool) = steps.first().and_then(turns::Step::tool_ref).filter(|t| t.name == "execute") {
                    e = e.with_script(FLAG_SCRIPT_EXECUTE, script_tag(tool.id));
                }
            } else if *kind == turns::Calls::Files
                && let Some(turns::Step::Change { script, .. }) = steps.first()
            {
                e = e.with_script(FLAG_SCRIPT_CHANGES, script_tag(script));
            }
            e
        }
        // Its 28 pt header sits 6 in like a trigger, and its open answers end 6 over its foot
        // (`question_row::answered`), so the rhythm measures from the words either way.
        Block::Question { .. } => part,
    }
}

fn is_divider(t: &Transcript, row: &RowContent) -> bool {
    match row {
        RowContent::Notice { message, .. } => matches!(&t.messages[*message as usize], Message::Notice(n) if crate::turn_errors::is_divider(n)),
        RowContent::Compaction { message, piece, .. } => matches!(&t.messages[*message as usize], Message::Compaction(_) if crate::compaction::is_divider(*piece)),
        RowContent::CompactionQueued(_) | RowContent::TurnDivider(_) | RowContent::ForkOrigin(_) => true,
        _ => false,
    }
}

fn edges_of(t: &Transcript, tiles: bool, row: &RowContent) -> Option<Edges> {
    let part = edges(Who::Agent, Item::Line, LINE_INSET).with_flag(FLAG_ASSISTANT_PART);
    Some(match row {
        RowContent::User { .. } | RowContent::Pending { .. } | RowContent::UserImages { .. } => edges(Who::User, Item::Line, 0.0),
        RowContent::Notice { message, .. } => match &t.messages[*message as usize] {
            Message::Notice(n) if matches!(n.kind, opencode_kit::model::NoticeKind::External(_)) => edges(Who::Event, Item::Line, 0.0),
            Message::Notice(n) if tiles && !crate::turn_errors::is_divider(n) => TILE_EDGES,
            Message::Notice(n) if matches!(n.kind, opencode_kit::model::NoticeKind::Finished(ref f) if f.subagent) => part,
            Message::Notice(n) if matches!(n.kind, opencode_kit::model::NoticeKind::Finished(_)) => part.with_flag(FLAG_REPORTS),
            _ => edges(Who::Event, Item::Line, 0.0),
        },
        RowContent::Compaction { piece, .. } => {
            if crate::compaction::is_divider(*piece) {
                edges(Who::Event, Item::Line, 0.0)
            } else {
                edges(Who::Event, Item::Prose, 10.0)
            }
        }
        RowContent::CompactionQueued(_) | RowContent::TurnDivider(_) | RowContent::ForkOrigin(_) => edges(Who::Event, Item::Line, 0.0),
        RowContent::PendingNotice(_, kind, _) => match kind {
            PendingKind::External => edges(Who::Event, Item::Line, 0.0),
            _ if tiles => TILE_EDGES,
            PendingKind::Subagent => part,
            PendingKind::Report => part.with_flag(FLAG_REPORTS),
        },
        // Changed files owns its top padding, but the next turn still needs its full gap.
        RowContent::Error { .. } | RowContent::TurnDiff { .. } => edges(Who::Agent, Item::Line, 0.0),
        RowContent::TurnText { message, part, .. } => match &t.messages[*message] {
            Message::Assistant(a) => match a.parts.get(*part) {
                Some(Part::Text { text }) => prose_edges(text),
                _ => prose(""),
            },
            _ => prose(""),
        },
        RowContent::Turn { detail, .. } => detail.edges,
        // A group's tool-result gallery keeps its own `S` (16 pt) top gap below the group and
        // holds 8 pt bottom padding (`images::gallery`), spacing the row after it as an activity
        // block (`M` 20 pt to prose/activity, `L` 32 pt to the next prompt).
        RowContent::ToolImages { .. } => edges(Who::Agent, Item::Line, 0.0).with_bottom(8.0).with_flag(FLAG_ASSISTANT_PART),
        // The running turn's tail spaces itself; a finished turn's footer sits above the full `L` gap.
        RowContent::TurnFooter { .. } => edges(Who::Agent, Item::Prose, 0.0),
        _ => return None,
    })
}

/// The gap between two rows (`spacing.ts`'s `gap` + `timeline-next/row.tsx:805-816`):
/// blocks stand `M` apart while a script stands `S` from its own file changes.
fn gap(above: Edges, below: Edges) -> f32 {
    if below.reports() || above.who() != below.who() || below.who() == Who::User {
        L
    } else if above.item() == below.item() {
        if above.tile() && below.tile() {
            return TILE_STACK;
        }
        let before_own_changes = above.execute_tag() != 0 && above.execute_tag() == below.changes_script_tag();
        if above.assistant_part() && !before_own_changes { M } else { S }
    } else {
        M
    }
}

pub(super) fn last_prompt_key(rows: &[RowSpec]) -> Option<&str> {
    let row = rows.last()?;
    matches!(row.content, RowContent::User { .. } | RowContent::UserImages { .. }).then_some(&row.key)
}

fn starts_reply(row: &RowContent) -> bool {
    matches!(row, RowContent::TurnText { .. } | RowContent::Turn { .. } | RowContent::Error { .. }
        | RowContent::PendingNotice(..) | RowContent::Notice { .. })
}

fn prompt_lead(key: &str) -> RowSpec {
    RowSpec {
        key: format!("gap-reply-{key}"),
        content: RowContent::Gap { height: PROMPT_LEAD, divider: None },
        streaming: false,
    }
}

/// Inserts standalone [`RowContent::Gap`] rows (`TimelineRow.TurnGap`, `timeline-next/projection.ts`)
/// before non-joined prompts, dividers, and compaction error cards whenever rows exist above them
/// (`has_above || i > 0`), keeping inter-row spacing out of collapsible rows' `.clip_soft(0.0)`
/// boxes while preserving adjacent `joined_row_face("bubble")` prompt runs (`above == true`).
pub(super) fn insert_gaps(t: &Transcript, has_above: bool, out: &mut Vec<RowSpec>, next: Option<&RowSpec>) {
    if out.is_empty() {
        return;
    }
    let old = std::mem::take(out);
    out.reserve(old.len() + 4);
    let mut after_user_images: Option<String> = None;
    for (idx, mut row) in old.into_iter().enumerate() {
        let can_gap = has_above || idx > 0;
        let initial = match &mut row.content {
            RowContent::UserImages { id, pt } => {
                after_user_images = Some(id.clone());
                can_gap.then(|| std::mem::take(pt).round())
            }
            RowContent::User { message, above, top, .. } => {
                let under_own_images = after_user_images.take().as_deref() == Some(t.messages[*message].id());
                (can_gap && !*above && !under_own_images).then(|| std::mem::take(top).round())
            }
            RowContent::Pending { id, above, top, .. } => {
                let under_own_images = after_user_images.take().as_deref() == Some(id.as_str());
                (can_gap && !*above && !under_own_images).then(|| std::mem::take(top).round())
            }
            c => {
                after_user_images = None;
                let needs = is_divider(t, c)
                    || matches!(c, RowContent::Compaction { piece: crate::compaction::Piece::Error, .. });
                if needs && let RowContent::Notice { pt, .. } = c {
                    *pt = 0.0;
                }
                (can_gap && needs).then_some(0.0)
            }
        };
        if let Some(height) = initial {
            out.push(RowSpec {
                key: format!("gap-{}", row.key),
                content: RowContent::Gap { height, divider: None },
                streaming: false,
            });
        }
        if let Some(key) = last_prompt_key(out) {
            match &mut row.content {
                first if starts_reply(first) => out.push(prompt_lead(key)),
                RowContent::TurnTail { detail, .. } if detail.prompt_lead == PromptLead::Present => out.push(prompt_lead(key)),
                RowContent::TurnFooter { reply: None, extra, .. } => {
                    out.push(prompt_lead(key));
                    *extra -= PROMPT_LEAD;
                }
                _ => {}
            }
        }
        out.push(row);
    }
    // A long turn's first block can already be in the next cached chunk.
    if let Some(key) = last_prompt_key(out)
        && next.is_some_and(|r| starts_reply(&r.content) && !is_divider(t, &r.content))
    {
        out.push(prompt_lead(key));
    }
}

/// Sets the room between each row in `out` and the row above it (see the table above), either on
/// the row's own top padding or in its preceding [`RowContent::Gap`] row.
pub(super) fn space(t: &Transcript, tiles: bool, out: &mut [RowSpec]) {
    space_at(t, tiles, out, 0..out.len());
}

/// [`space`] for rows `at` alone, from the row above them: where two spans of a projection meet
/// (`projection`).
///
/// Intra-turn rows bring their own top room (`pt`), so a row arriving under a settled one never
/// changes the settled row above. Prompts and dividers sit below a dedicated [`RowContent::Gap`]
/// row (`timeline-next/projection.ts` `TurnGap`), so older history prepending above row 0 shifts
/// visible rows by `0 pt` and collapsible rows above a prompt or divider clip cleanly at their
/// own bottom edge.
pub(super) fn space_at(t: &Transcript, tiles: bool, out: &mut [RowSpec], at: std::ops::Range<usize>) {
    let start = at.start.min(out.len());
    let mut above: Option<(usize, Option<Edges>)> = out[..start]
        .iter()
        .enumerate()
        .rfind(|(_, r)| !matches!(r.content, RowContent::Gap { .. }))
        .map(|(i, r)| (i, edges_of(t, tiles, &r.content)));
    let end = at.end.min(out.len());
    for i in start..end {
        if matches!(out[i].content, RowContent::Gap { .. }) {
            continue;
        }
        let here = edges_of(t, tiles, &out[i].content);
        let Some((up, prev)) = above.replace((i, here)) else { continue };
        let gap_slot = i.checked_sub(1).filter(|&g| matches!(out[g].content, RowContent::Gap { .. }));
        let here_divider = is_divider(t, &out[i].content);
        let up_divider = is_divider(t, &out[up].content);
        let after_active_tail = matches!(out[up].content, RowContent::TurnTail { .. } | RowContent::TurnFooter { reply: None, .. });
        if here_divider {
            if let RowContent::Notice { pt, .. } = &mut out[i].content {
                *pt = 0.0;
            }
            // Stacked dividers sit `DIVIDER_GAP_PT` apart via `compaction::side`, and a divider under
            // an active `TurnTail` carries its own `Over::Tail` gap so the running tail's height
            // stays fixed; any other row above spaces through the `Gap` row (`Over::Above`).
            let h = if up_divider || after_active_tail {
                0.0
            } else if let (Some(prev), Some(h)) = (prev, here) {
                (gap(prev, h) - prev.bottom - h.top).max(0.0).round()
            } else {
                L
            };
            if let Some(g) = gap_slot && let RowContent::Gap { height, .. } = &mut out[g].content {
                *height = h;
            }
            continue;
        }
        if matches!(out[i].content, RowContent::Compaction { piece: crate::compaction::Piece::Error, .. }) {
            if let (Some(prev), Some(h)) = (prev, here)
                && let Some(g) = gap_slot
                && let RowContent::Gap { height, .. } = &mut out[g].content
            {
                *height = (gap(prev, h) - prev.bottom - h.top).max(0.0).round();
            }
            continue;
        }
        if up_divider && let RowContent::TurnDiff { detail, .. } = &mut out[i].content {
            detail.pt = L;
            continue;
        }
        let prompt = matches!(out[i].content, RowContent::User { .. } | RowContent::Pending { .. } | RowContent::UserImages { .. });
        if prompt && let Some(g) = gap_slot {
            let h = if after_active_tail {
                (L - crate::working::LANE_TEXT_BOTTOM).max(0.0).round()
            } else if let (Some(prev), Some(h)) = (prev, here) {
                if prev.who() != Who::User { (gap(prev, h) - prev.bottom - h.top).max(0.0).round() } else { 16.0 }
            } else {
                16.0
            };
            if let Some(room) = top_of(&mut out[i].content) {
                *room = 0.0;
            }
            if let RowContent::Gap { height, .. } = &mut out[g].content {
                *height = h;
            }
            continue;
        }
        if let (Some(prev), Some(h)) = (prev, here) {
            let lead = if gap_slot.is_some() && prev.who() == Who::User { PROMPT_LEAD } else { 0.0 };
            let room = (gap(prev, h) - lead - prev.bottom - h.top).max(0.0);
            match &mut out[i].content {
                // Consecutive joined prompts (`above == true`) keep `4 pt` on the lower bubble.
                RowContent::User { top, .. } | RowContent::Pending { top, .. } => if prev.who() != Who::User && room > 0.0 { *top = room },
                RowContent::UserImages { pt, .. } => if prev.who() != Who::User && room > 0.0 { *pt = room },
                RowContent::Notice { pt, .. } | RowContent::PendingNotice(_, _, pt) => *pt = room,
                RowContent::Error { pt, .. } | RowContent::TurnText { pt, .. } | RowContent::Turn { pt, .. } => *pt = room,
                _ => {}
            }
        }
        if let Some(room) = top_of(&mut out[i].content) {
            *room = if prompt && after_active_tail {
                (L - crate::working::LANE_TEXT_BOTTOM).max(0.0).round()
            } else {
                room.round()
            };
        }
    }
}

/// The room a row takes over what it shows. Dividers, a tool's pictures and the turn's tail keep
/// their own.
pub(super) fn top_of(row: &mut RowContent) -> Option<&mut f32> {
    match row {
        RowContent::User { top, .. } | RowContent::Pending { top, .. } => Some(top),
        RowContent::Notice { pt, .. } | RowContent::PendingNotice(_, _, pt) => Some(pt),
        RowContent::Error { pt, .. } | RowContent::TurnText { pt, .. } | RowContent::Turn { pt, .. } => Some(pt),
        RowContent::UserImages { pt, .. } => Some(pt),
        RowContent::TurnDiff { detail, .. } => Some(&mut detail.pt),
        _ => None,
    }
}

/// Extra top room inside the active `TurnTail` lane so `Working` / `Thinking` / `Waiting`
/// follows the same vertical rhythm as every other assistant activity row (`L` 32 pt below a
/// user prompt, `M` 20 pt below prose or activity) instead of crowding at `LANE_TEXT_TOP` (11 pt).
pub(super) fn tail_extra_iter<'a>(t: &Transcript, tiles: bool, rows_rev: impl IntoIterator<Item = &'a RowSpec>) -> f32 {
    let Some(prev) = rows_rev.into_iter().find_map(|r| edges_of(t, tiles, &r.content)) else { return 0.0 };
    let tail = edges(Who::Agent, Item::Line, crate::working::LANE_TEXT_TOP).with_flag(FLAG_ASSISTANT_PART);
    (gap(prev, tail) - prev.bottom - tail.top).max(0.0).round()
}
