//! Canonical data types for New navigation's Sessions list
//! (`packages/app/src/shell/navigation/model.ts`, `opencode#67793`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_feature_settings::new_navigation::{NavigationSettings, ShowCount};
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
    pub key: String,
    pub uid: String,
    pub vkey: String,
    pub server: ServerKey,
    pub id: String,
    pub parent_id: Option<String>,
    pub title: String,
    pub directory: String,
    pub project_id: Option<String>,
    pub project_name: String,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub running_children: usize,
    pub status: Status,
    pub request_since: Option<i64>,
    pub run_since: Option<i64>,
    pub activity: i64,
    pub archived: bool,
    pub hidden: bool,
    pub hidden_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavDraft {
    pub key: String,
    pub uid: String,
    pub id: String,
    pub server: ServerKey,
    pub project_id: Option<String>,
    pub preview: String,
    pub updated: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavServer {
    pub key: ServerKey,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavProject {
    pub server: ServerKey,
    pub id: String,
    pub name: String,
}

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
    Project { project_id: Option<String>, name: String },
    Server { name: String },
    Group(NavGroup),
    Running,
    Archived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HiddenMark {
    Attention,
    Unread,
}

/// Most subagents a parent shows directly in the list (`SUBAGENT_LIMIT`, `opencode#68891`).
/// Ones that need you or are selected still show past the limit; `View all` opens the parent.
pub const SUBAGENT_LIMIT: usize = 3;

/// A `View all N` link rendered below the last kept subagent of a parent with more than
/// `SUBAGENT_LIMIT` children (`SessionRow.more`, `opencode#68891`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentMore {
    pub parent_server: ServerKey,
    pub parent_id: String,
    pub count: usize,
    pub depth: usize,
}

#[derive(Clone, Debug)]
pub struct SessionRow {
    pub session: Rc<NavSession>,
    pub status: Status,
    pub depth: usize,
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
        match self { Self::Draft(d) => &d.vkey, Self::Session(s) => &s.session.vkey }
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
    pub total: usize,
    pub more: usize,
    pub hidden_mark: Option<HiddenMark>,
}

pub struct ListView {
    pub sections: Vec<Section>,
    pub order: Vec<String>,
    pub empty: bool,
}

pub fn more_step(_kind: SectionKind, settings: &NavigationSettings) -> usize {
    match settings.show {
        ShowCount::N5 => 5,
        ShowCount::N10 => 10,
        ShowCount::N30 => 30,
        ShowCount::Week => 10,
        ShowCount::All => usize::MAX / 4,
    }
}