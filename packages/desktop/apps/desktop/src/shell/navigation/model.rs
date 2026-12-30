//! Canonical data types for New navigation's Sessions list
//! (`packages/app/src/shell/navigation/model.ts`, `opencode#67793`).

use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use opencode_kit::model::{InternedDir, OptParentId, SharedStr};
use opencode_kit::servers::ServerKey;

/// Copy-on-write `Rc`-backed container for `NavState` tables shared with [`ViewInput`].
///
/// Reads deref directly; mutations copy-on-write via [`Rc::make_mut`] only when a cached
/// [`ViewInput`] still shares the backing table, while [`Self::share`] clones the handle in O(1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shared<T>(Rc<T>);

impl<T> Shared<T> {
    #[inline]
    pub fn share(&self) -> Rc<T> {
        Rc::clone(&self.0)
    }

    #[cfg(feature = "perf-monitor")]
    #[inline]
    pub fn as_rc(&self) -> &Rc<T> {
        &self.0
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for Shared<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        Rc::make_mut(&mut self.0)
    }
}

/// `Rc<[T]>` slice wrapper with `Deref<Target = [T]>` and `IntoIterator` for `&SharedSlice<T>`,
/// allowing O(1) snapshot sharing across [`ViewInput`] updates without breaking `for x in &slice`.
#[derive(Debug, PartialEq, Eq)]
pub struct SharedSlice<T>(Rc<[T]>);

impl<T> Clone for SharedSlice<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<T> Default for SharedSlice<T> {
    #[inline]
    fn default() -> Self {
        Self(Rc::from([]))
    }
}

impl<T> From<Vec<T>> for SharedSlice<T> {
    #[inline]
    fn from(v: Vec<T>) -> Self {
        Self(Rc::from(v))
    }
}

impl<T> SharedSlice<T> {
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    #[cfg(feature = "perf-monitor")]
    #[inline]
    pub fn as_rc(&self) -> &Rc<[T]> {
        &self.0
    }
}

impl<T> Deref for SharedSlice<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<'a, T> IntoIterator for &'a SharedSlice<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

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

#[derive(Debug)]
pub struct NavSession {
    pub key: Rc<str>,
    pub uid: Rc<str>,
    pub server: ServerKey,
    pub id: SharedStr,
    pub parent_id: OptParentId,
    pub title: Box<str>,
    pub directory: InternedDir,
    pub project_id: Option<Rc<str>>,
    pub project_name: Rc<str>,
    pub branch: Option<Rc<str>>,
    pub detached: bool,
    pub worktree: Option<Rc<str>>,
    pub running_children: usize,
    pub status: Status,
    pub request_since: Option<i64>,
    pub run_since: Option<i64>,
    pub activity: i64,
    pub archived: bool,
    pub hidden: bool,
    pub hidden_at: Option<i64>,
}

impl Clone for NavSession {
    fn clone(&self) -> Self {
        Self {
            key: Rc::clone(&self.key),
            uid: Rc::clone(&self.uid),
            server: self.server.clone(),
            id: self.id.clone(),
            parent_id: self.parent_id.clone(),
            title: self.title.clone(),
            directory: self.directory.share(),
            project_id: self.project_id.clone(),
            project_name: Rc::clone(&self.project_name),
            branch: self.branch.clone(),
            detached: self.detached,
            worktree: self.worktree.clone(),
            running_children: self.running_children,
            status: self.status,
            request_since: self.request_since,
            run_since: self.run_since,
            activity: self.activity,
            archived: self.archived,
            hidden: self.hidden,
            hidden_at: self.hidden_at,
        }
    }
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
    pub id: Rc<str>,
    pub name: Rc<str>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<NavProject>() <= 48);

/// A person's own section (`tabs::sections`): its sessions by uid (`NavSession::uid`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserSection {
    pub id: String,
    pub name: String,
    pub members: Vec<String>,
}

#[derive(Clone)]
pub struct ViewInput {
    pub sessions: SharedSlice<Rc<NavSession>>,
    pub drafts: SharedSlice<NavDraft>,
    pub pins: SharedSlice<String>,
    pub selected: Option<String>,
    pub now: i64,
    pub servers: SharedSlice<NavServer>,
    pub projects: Rc<[NavProject]>,
    pub collapsed: Rc<HashSet<String>>,
    /// Project groups explicitly expanded to all root sessions despite the preview limit.
    pub project_show_all: Rc<HashSet<String>>,
    pub subagents: Rc<HashMap<String, SubagentView>>,
    pub user_sections: Rc<[UserSection]>,
    /// Group by Project's groups in the order they were dragged to (`tabs::sections`
    /// `group_order`, shared with Manual's Group by Project).
    pub group_order: Rc<[String]>,
}

#[inline]
fn rc_eq<T: PartialEq>(a: &Rc<T>, b: &Rc<T>) -> bool {
    Rc::ptr_eq(a, b) || *a == *b
}

impl ViewInput {
    /// Fast pointer-equality check so `cached_view` skips `project()` when a `Tracked` version
    /// moved for an unrelated field (e.g. `session.usage.updated` bumping `SessionInfo.cost`).
    pub fn same_as(&self, other: &Self) -> bool {
        self.now == other.now
            && self.selected == other.selected
            && self.sessions.len() == other.sessions.len()
            && Rc::ptr_eq(&self.projects, &other.projects)
            && (self.pins.ptr_eq(&other.pins) || self.pins == other.pins)
            && (self.drafts.ptr_eq(&other.drafts) || self.drafts == other.drafts)
            && (self.servers.ptr_eq(&other.servers) || self.servers == other.servers)
            && rc_eq(&self.collapsed, &other.collapsed)
            && rc_eq(&self.project_show_all, &other.project_show_all)
            && rc_eq(&self.subagents, &other.subagents)
            && (Rc::ptr_eq(&self.user_sections, &other.user_sections) || self.user_sections == other.user_sections)
            && (Rc::ptr_eq(&self.group_order, &other.group_order) || self.group_order == other.group_order)
            && (self.sessions.ptr_eq(&other.sessions)
                || self.sessions.iter().zip(other.sessions.iter()).all(|(a, b)| Rc::ptr_eq(a, b)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
    Drafts,
    Pinned,
    /// A person's own section, right under the pins.
    User,
    Group,
    Main,
    Working,
    /// Every hidden session, folded at the bottom of Sort: Recent.
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusBucket {
    NeedsYou,
    NeedsAttention,
    Running,
    Idle,
}

/// Group by Date's sections: calendar days by last activity, from local midnight, with the week
/// starting where the system's region says. Empty ones don't show (`DATE_SECTIONS`, `opencode#69418`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateSection {
    Today,
    Yesterday,
    Week,
    LastWeek,
    Month,
    Older,
}

impl DateSection {
    pub const ALL: [Self; 6] = [Self::Today, Self::Yesterday, Self::Week, Self::LastWeek, Self::Month, Self::Older];

    pub fn id(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Yesterday => "yesterday",
            Self::Week => "week",
            Self::LastWeek => "lastWeek",
            Self::Month => "month",
            Self::Older => "older",
        }
    }
}

#[derive(Clone, Debug)]
pub enum SectionHeading {
    Status(StatusBucket),
    Date(DateSection),
    Project { server: Option<ServerKey>, project_id: Option<String>, name: String, shelf: Option<RunningLink> },
    Server { name: String },
    /// A person's own section (`tabs::sections`), drawn with side tabs' header.
    User { id: String, name: String },
    Running,
    Hidden,
}

impl SectionHeading {
    /// The project group's server when the heading can name it beside the project title.
    pub(crate) fn project_server(&self) -> Option<&ServerKey> {
        match self {
            Self::Project { server: Some(server), project_id: Some(_), .. } => Some(server),
            _ => None,
        }
    }

    /// Whether the grouped heading itself accounts for one server, so its rows omit server names.
    pub(crate) fn names_server(&self) -> bool {
        matches!(self, Self::Server { .. }) || self.project_server().is_some()
    }
}

/// When all of a project's rows moved to Running, its heading links there instead of folding.
#[derive(Clone, Debug)]
pub struct RunningLink {
    pub first_uid: Rc<str>,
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
    pub session: Rc<NavSession>,
    pub status: Status,
    pub depth: usize,
    pub subagents: Option<SubagentView>,
    pub pinned: bool,
    /// Listed in the Hidden section.
    pub archived: bool,
    pub hidden_until_reply: bool,
    pub more: Vec<SubagentMore>,
    /// How many times the row jumped within its section while shown (`view_model::carry_epochs`):
    /// each jump mounts it under a new key, so it fades out of its old slot and into its new one.
    pub epoch: u32,
}

impl SessionRow {
    pub fn uid(&self) -> &str {
        &self.session.uid
    }

    /// Scoped virtual row key preserving TopAnchor scroll position across section moves (`opencode-rune#3825`).
    pub fn vkey(&self, sec_id: &str) -> String {
        if self.epoch == 0 {
            return format!("nav-vrow-{sec_id}\0{}", self.uid());
        }
        format!("nav-vrow-{sec_id}\0{}\0{}", self.uid(), self.epoch)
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

    /// Key matched against `ViewInput::selected` at render time so selection switches reuse
    /// cached `Section` row vectors without cloning them via `Rc::make_mut`.
    pub fn selection_key(&self) -> &str {
        match self {
            Self::Draft(d) => d.draft.key.as_ref(),
            Self::Session(s) => s.session.key.as_ref(),
        }
    }

    pub fn vkey(&self, sec_id: &str) -> String {
        match self { Self::Draft(d) => d.vkey.clone(), Self::Session(s) => s.vkey(sec_id) }
    }

    /// Emits this row's virtual key via a stack buffer to avoid per-row heap allocations.
    pub fn emit_vkey(&self, sec_id: &str, emit: &mut dyn FnMut(&str)) {
        match self {
            Self::Draft(d) => emit(&d.vkey),
            Self::Session(s) if s.epoch != 0 => emit(&s.vkey(sec_id)),
            Self::Session(s) => {
                let parts = ["nav-vrow-", sec_id, "\0", s.uid()];
                let (mut buf, mut len) = ([0u8; 256], 0usize);
                for part in parts {
                    let Some(dst) = len.checked_add(part.len()).and_then(|e| buf.get_mut(len..e)) else {
                        emit(&s.vkey(sec_id));
                        return;
                    };
                    dst.copy_from_slice(part.as_bytes());
                    len += part.len();
                }
                if let Ok(key) = std::str::from_utf8(&buf[..len]) {
                    emit(key);
                }
            }
        }
    }

    pub fn element_key(&self) -> String {
        match self {
            Self::Draft(d) => format!("nav-draft-{}", d.draft.id),
            Self::Session(s) => format!("nav-row-{}", s.uid()),
        }
    }
}

/// Height of a project group's Show more / Show less footer line.
pub const MORE_H: f32 = 28.0;

/// A project group's preview footer: `hidden` root sessions remain behind Show more, or `all`
/// marks the fully expanded state whose footer offers Show less.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionMore {
    pub key: Box<str>,
    pub hidden: usize,
    pub all: bool,
}

/// One virtualized line inside `nav-sessions-scroll` (header, row, or project preview footer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavLine {
    Header { sec: u32 },
    Row { sec: u32, row: u32, pos: u32, size: u32 },
    More { sec: u32 },
}

impl NavLine {
    #[inline]
    pub fn sec(self) -> u32 {
        match self {
            Self::Header { sec } | Self::Row { sec, .. } | Self::More { sec } => sec,
        }
    }
}

#[derive(Clone)]
pub struct Section {
    pub id: String,
    pub vhdr_key: String,
    pub kind: SectionKind,
    pub heading: Option<SectionHeading>,
    /// Whether its header folds it: every headed section but Group by Date's Today.
    pub collapsible: bool,
    pub collapsed: bool,
    pub rows: Vec<Row>,
    /// Frame for a limited project group's preview footer; none when every session shows.
    pub more: Option<Box<SectionMore>>,
    pub hidden_mark: Option<HiddenMark>,
    /// Sessions this section holds but does not show (collapsed or beyond a project preview), for
    /// header counts. Derived from the entry count minus `rows.len()`, with no per-session IDs.
    pub hidden_count: usize,
    /// Every session the section holds, shown or not, by read state (`opencode#69404`).
    pub unread: Rc<[(ServerKey, SharedStr)]>,
    pub read: Rc<[(ServerKey, SharedStr)]>,
    /// Running sessions the section holds; a collapsed Running tray says how many.
    pub running: usize,
}

pub struct ListView {
    pub sections: Vec<Rc<Section>>,
    pub order: Rc<[String]>,
    pub empty: bool,
    /// Precomputed virtualized lines and layout version when Working renders inline.
    pub lines_inline: (Rc<[NavLine]>, u64),
    /// Precomputed virtualized lines and layout version when Working moves to the bottom shelf.
    pub lines_shelf: (Rc<[NavLine]>, u64),
    /// Index of the `SectionKind::Working` section in `sections`, if present.
    pub shelf_idx: Option<usize>,
    /// Pinned sessions placed in `Zone::Hidden` (including subagents hidden via a hidden ancestor).
    pub hidden_pins: Rc<[(ServerKey, SharedStr)]>,
}

impl ListView {
    /// Emits the virtual row key for `line` without allocating on the hot path.
    pub fn emit_line_vkey(&self, line: NavLine, emit: &mut dyn FnMut(&str)) {
        emit_section_line_vkey(&self.sections, line, emit);
    }
}

/// Emits the virtual row key for `line` against `sections` without heap allocation when `<= 256 B`.
pub(super) fn emit_section_line_vkey(sections: &[Rc<Section>], line: NavLine, emit: &mut dyn FnMut(&str)) {
    match line {
        NavLine::Header { sec } => emit(&sections[sec as usize].vhdr_key),
        NavLine::More { sec } => {
            if let Some(more) = &sections[sec as usize].more {
                emit(&more.key);
            }
        }
        NavLine::Row { sec, row, .. } => {
            let section = &sections[sec as usize];
            section.rows[row as usize].emit_vkey(&section.id, emit);
        }
    }
}