//! Canonical data types for New navigation's Sessions list
//! (`packages/app/src/shell/navigation/model.ts`, `opencode#67793`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_kit::model::OptParentId;
use opencode_kit::servers::ServerKey;

use super::groups::{GroupsDoc, NavGroup};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Approval,
    Question,
    Working,
    Failed,
    Unread,
    Idle,
}

#[derive(Clone, Copy, Debug)]
pub struct FamilyRequest {
    pub kind: Status,
    pub since: i64,
}

#[derive(Clone, Debug)]
pub struct NavSession {
    pub key: Box<str>,
    pub uid: Box<str>,
    pub server: ServerKey,
    pub id: String,
    pub parent_id: OptParentId,
    pub title: Box<str>,
    pub directory: Box<str>,
    pub project_id: Option<Box<str>>,
    pub project_name: Box<str>,
    pub branch: Option<Box<str>>,
    pub detached: bool,
    pub worktree: Option<Box<str>>,
    pub running_children: usize,
    pub status: Status,
    pub request_since: Option<i64>,
    pub run_since: Option<i64>,
    pub activity: i64,
    pub archived: bool,
    pub hidden: bool,
    pub hidden_at: Option<i64>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<NavSession>() <= 264);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavDraft {
    pub key: Box<str>,
    pub uid: Box<str>,
    pub id: Box<str>,
    pub server: ServerKey,
    pub project_id: Option<Box<str>>,
    pub preview: Box<str>,
    pub updated: i64,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<NavDraft>() <= 104);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavServer {
    pub key: ServerKey,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavProject {
    pub server: ServerKey,
    pub id: Box<str>,
    pub name: Box<str>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<NavProject>() <= 48);

pub struct ViewInput {
    pub sessions: Vec<Rc<NavSession>>,
    pub drafts: Vec<NavDraft>,
    pub pins: Vec<String>,
    pub groups: GroupsDoc,
    pub selected: Option<String>,
    pub now: i64,
    pub servers: Vec<NavServer>,
    pub projects: Rc<[NavProject]>,
    pub collapsed: HashSet<String>,
    pub expanded: HashMap<String, usize>,
    pub subagents: HashMap<String, SubagentView>,
}

impl ViewInput {
    /// Fast pointer-equality check so `cached_view` skips `project()` when a `Tracked` version
    /// moved for an unrelated field (e.g. `session.usage.updated` bumping `SessionInfo.cost`).
    pub fn same_as(&self, other: &Self) -> bool {
        self.now == other.now
            && self.selected == other.selected
            && self.sessions.len() == other.sessions.len()
            && Rc::ptr_eq(&self.projects, &other.projects)
            && self.pins == other.pins
            && self.drafts == other.drafts
            && self.servers == other.servers
            && self.collapsed == other.collapsed
            && self.expanded == other.expanded
            && self.subagents == other.subagents
            && self.groups == other.groups
            && self.sessions.iter().zip(&other.sessions).all(|(a, b)| Rc::ptr_eq(a, b))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
    Drafts,
    Pinned,
    Group,
    Main,
    Working,
    Archived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusBucket {
    Attention,
    Running,
    Recent,
}

#[derive(Clone, Debug)]
pub enum SectionHeading {
    Pinned,
    Status(StatusBucket),
    Project { server: Option<ServerKey>, project_id: Option<String>, name: String, shelf: Option<RunningLink> },
    Server { name: String },
    Group(NavGroup),
    Running,
    Archived,
}

/// When all of a project's rows moved to Running, its heading links there instead of folding.
#[derive(Clone, Debug)]
pub struct RunningLink {
    pub first_uid: Box<str>,
    pub count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HiddenMark {
    Attention,
    Unread,
    Working,
}

/// Folding a branch remembers whether it was showing the preview or the full list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SubagentView {
    #[default]
    Preview,
    All,
    FoldedPreview,
    FoldedAll,
}

pub enum SubagentAction {
    ToggleBranch,
    ToggleLimit,
}

impl SubagentView {
    pub fn folded(self) -> bool {
        matches!(self, Self::FoldedPreview | Self::FoldedAll)
    }

    pub fn step(self, action: SubagentAction) -> Self {
        use SubagentAction::{ToggleBranch, ToggleLimit};
        match (self, action) {
            (Self::Preview, ToggleBranch) => Self::FoldedPreview,
            (Self::All, ToggleBranch) => Self::FoldedAll,
            (Self::FoldedPreview, ToggleBranch) => Self::Preview,
            (Self::FoldedAll, ToggleBranch) => Self::All,
            (Self::Preview, ToggleLimit) => Self::All,
            (Self::All, ToggleLimit) => Self::Preview,
            (folded, ToggleLimit) => folded,
        }
    }
}

/// Most subagents a parent shows directly in the list (`SUBAGENT_LIMIT`, `opencode#68891`).
/// Ones that need you or are selected still show past the limit; `View all` expands every child
/// inline (and toggles back via `Show less`).
pub const SUBAGENT_LIMIT: usize = 3;

/// A `View all N` / `Show less` toggle rendered below the last shown subagent of a parent whose
/// children would otherwise be capped or filtered (`SessionRow.more`, `opencode#68891`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentMore {
    pub parent_key: String,
    pub parent_uid: String,
    pub count: usize,
    pub depth: usize,
    pub expanded: bool,
}

impl SubagentMore {
    pub fn element_key(&self) -> String {
        format!("nav-sub-more-{}-{}", self.parent_uid, self.depth)
    }
}

#[derive(Clone, Debug)]
pub struct SessionRow {
    pub vkey: Box<str>,
    pub session: Rc<NavSession>,
    pub status: Status,
    pub depth: usize,
    pub subagents: Option<SubagentView>,
    pub pinned: bool,
    pub selected: bool,
    pub archived: bool,
    pub hidden_until_reply: bool,
    pub more: Vec<SubagentMore>,
}

impl SessionRow {
    pub fn uid(&self) -> &str {
        &self.session.uid
    }

    /// Whether this row supports archive/restore actions: root sessions always do; subagents only
    /// when locally hidden (never archived independently of their root).
    pub fn can_archive(&self) -> bool {
        if self.session.parent_id.is_none() {
            return true;
        }
        self.archived
            && self.depth == 0
            && !self.session.archived
            && (self.hidden_until_reply || self.session.hidden)
    }
}

#[derive(Clone, Debug)]
pub struct DraftRow {
    pub uid: String,
    pub vkey: String,
    pub draft: NavDraft,
    pub selected: bool,
}

#[derive(Clone, Debug)]
pub enum Row {
    Draft(DraftRow),
    Session(SessionRow),
}

impl Row {
    pub fn uid(&self) -> &str {
        match self { Self::Draft(d) => &d.uid, Self::Session(s) => s.uid() }
    }

    pub fn vkey(&self) -> &str {
        match self { Self::Draft(d) => &d.vkey, Self::Session(s) => &s.vkey }
    }

    pub fn element_key(&self) -> String {
        match self {
            Self::Draft(d) => format!("nav-draft-{}", d.draft.id),
            Self::Session(s) => format!("nav-row-{}", s.uid()),
        }
    }
}

pub struct Section {
    pub id: String,
    pub vhdr_key: String,
    pub vmore_key: String,
    pub kind: SectionKind,
    pub heading: Option<SectionHeading>,
    pub collapsed: bool,
    pub rows: Vec<Row>,
    pub more: usize,
    pub hidden_mark: Option<HiddenMark>,
    /// Every session the section holds, shown or not, by read state (`opencode#69404`).
    pub unread: Vec<(ServerKey, String)>,
    pub read: Vec<(ServerKey, String)>,
    /// Running sessions the section holds; a collapsed Running tray says how many.
    pub running: usize,
}

pub struct ListView {
    pub sections: Vec<Section>,
    pub order: Vec<String>,
    pub empty: bool,
}