//! Timeline row specifications and compact cold-payload types.

use super::rhythm;
use crate::compaction::Run;
use crate::turns;

/// One timeline row's content, before it becomes a growth-stack child.
#[derive(Clone, PartialEq)]
pub struct RowSpec {
    pub key: String,
    pub content: RowContent,
    pub streaming: bool,
}

impl RowSpec {
    /// Whether this row starts an assistant reply (carrying the assistive-only `h3` heading).
    #[inline]
    pub(super) fn is_reply_head(&self) -> bool {
        match &self.content {
            RowContent::Turn { detail, .. } => detail.reply_head,
            RowContent::TurnText { reply_head, .. } | RowContent::Error { reply_head, .. } => {
                *reply_head
            }
            _ => false,
        }
    }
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
    pub(crate) has_mcp_app: bool,
    pub(crate) reply_head: bool,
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PendingKind {
    Subagent,
    Report,
    External,
}

#[derive(Clone, PartialEq)]
pub enum RowContent {
    /// Standalone inter-row vertical gap (`TimelineRow.TurnGap`, `timeline-next/projection.ts`),
    /// keeping inter-turn and pre-divider spacing outside collapsible rows' `.clip_soft(0.0)`
    /// fold boxes while preserving zero shift when older history prepends above row 0.
    Gap {
        height: f32,
        divider: Option<crate::compaction::Beside>,
    },
    /// `top`: the room over its bubble (`prompt_images`, or `4 pt` in a joined prompt run).
    User {
        message: usize,
        above: bool,
        below: bool,
        top: f32,
    },
    /// An undelivered steer: the bubble it becomes once delivered, muted and marked Pending,
    /// under the same row key so delivery keeps it in place.
    Pending {
        id: String,
        above: bool,
        below: bool,
        top: f32,
    },
    /// The single right-aligned "Pending" footer sitting in its own row below all undelivered
    /// steers so new steers inserting above push it smoothly downward without ever clipping or
    /// remounting it.
    PendingFooter,
    /// A switched agent or model, a move, updated instructions (`turn_errors`), and what sits
    /// beside it should it draw as a divider, and the room over it as a line (`rhythm`).
    Notice {
        message: u32,
        alongside: Option<u32>,
        from: Option<u32>,
        run: Run,
        pt: f32,
    },
    /// A background result or external input still waiting in the inbox:
    /// the notice it shows as once delivered, under the same row key, and the room over it.
    PendingNotice(Box<str>, PendingKind, f32),
    /// The turn's last step's error. A retry the server waits to try shows in the turn's tail.
    Error {
        message: usize,
        pt: f32,
        reply_head: bool,
    },
    Compaction {
        message: u32,
        piece: crate::compaction::Piece,
        run: Run,
    },
    /// A compaction the server admitted but hasn't started.
    CompactionQueued(Run),
    /// Between a stopped step and the steps the run went on with: Interrupted.
    TurnDivider(Run),
    /// Persistent clickable `"Forked from <title>"` breadcrumb at a forked session's divergence.
    ForkOrigin(Run),
    TurnText {
        message: usize,
        part: usize,
        live: bool,
        reply_head: bool,
        pt: f32,
    },
    /// Block `detail.block` of the turn in messages `start..end`, and its place in the rhythm from
    /// the fold that made it (`detail.edges`), so spacing the rows never folds the turn again.
    Turn {
        start: usize,
        end: usize,
        pt: f32,
        detail: Box<TurnRow>,
    },
    /// The running turn's tail (`tail::turn_tail`): the status line while it runs (`busy`),
    /// sealing in place as the reply's footer when it ends. `detail.run`: the run's first prompt,
    /// which keys its fades, so a steer delivered mid-run keeps them and a new run lands at once.
    /// `detail.tail`: the clearance Working keeps above the activity pill, held inside this row so
    /// it glides with the run instead of snapping the room under the timeline.
    TurnTail {
        reply: Option<u32>,
        anchor: u32,
        detail: Box<TurnTailDetail>,
    },
    /// A finished turn's settled footer (`tail::settled_tail`), under the same `tail-{turn}` key.
    /// `sources`: it leads with the Sources chip, read once here so its spacing (`rhythm`) and
    /// what it draws agree.
    TurnFooter {
        reply: Option<u32>,
        anchor: u32,
        interrupted: bool,
        sources: bool,
        extra: f32,
    },
    /// A prompt's images, and a group's tool-result images (by tool call ids in `start..end`):
    /// built, and so fetched and decoded, only when the row mounts.
    UserImages { id: String, pt: f32 },
    ToolImages {
        start: u32,
        end: u32,
        tools: Box<[String]>,
    },
    /// Changed files: the run that ended at message `detail.idle` (its idle marker), from prompt
    /// `from`, which changed `detail.files`.
    /// `detail.pt`: the room over Changed files (`pt-4`, less what the reply's footer leaves under it).
    TurnDiff {
        from: Box<str>,
        detail: Box<TurnDiffDetail>,
    },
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
        Self {
            digest: Self::signature(&locs),
            locs: locs.into_boxed_slice(),
        }
    }

    pub(super) fn shift(&mut self, by: u32) {
        for loc in &mut self.locs {
            loc.entry += by;
        }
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
    fn deref(&self) -> &Self::Target {
        &self.locs
    }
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
    Events {
        group: std::rc::Rc<[turns::Loc]>,
    },
    Subagent {
        loc: turns::Loc,
    },
    Question {
        loc: turns::Loc,
    },
    Thought {
        thinking: bool,
        group: std::rc::Rc<[turns::Loc]>,
    },
    Calls {
        kind: turns::Calls,
        after_changes: bool,
        script_loc: Option<turns::Loc>,
        group: std::rc::Rc<[turns::Loc]>,
    },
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
