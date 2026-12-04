//! Pure projection engine for New navigation's Sessions list
//! (`packages/app/src/shell/navigation/{view,source,contract}.ts`, `opencode#67793`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use opencode_feature_settings::new_navigation::{GroupBy, NavigationSettings, ShowCount};
use opencode_i18n::t;
use opencode_kit::servers::ServerKey;

use super::groups::{GroupsDoc, NavGroup, nav_key};
use crate::tabs::pins::{self, PinItem};
use crate::{App, Route, TabStatus};

const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Approval,
    Question,
    Working,
    Failed,
    Unread,
    Idle,
}

impl Status {
    pub const ALL: [Self; 6] = [Self::Approval, Self::Question, Self::Working, Self::Failed, Self::Unread, Self::Idle];

    pub fn name(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Question => "question",
            Self::Working => "working",
            Self::Failed => "failed",
            Self::Unread => "unread",
            Self::Idle => "idle",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Approval => t!("navigation.status.approval"),
            Self::Question => t!("navigation.status.question"),
            Self::Working => t!("navigation.status.working"),
            Self::Failed => t!("navigation.status.failed"),
            Self::Unread => t!("navigation.status.unread"),
            Self::Idle => t!("navigation.status.idle"),
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        match v {
            "approval" => Some(Self::Approval),
            "question" => Some(Self::Question),
            "working" => Some(Self::Working),
            "failed" => Some(Self::Failed),
            "unread" => Some(Self::Unread),
            "idle" => Some(Self::Idle),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    pub status: Vec<Status>,
    pub project: Vec<String>,
    pub server: Vec<ServerKey>,
}

impl Filters {
    pub fn active_count(&self) -> usize {
        self.status.len() + self.project.len() + self.server.len()
    }

    pub fn is_empty(&self) -> bool {
        self.active_count() == 0
    }
}

#[derive(Clone, Debug)]
pub struct FamilyRequest {
    pub kind: Status,
    pub since: i64,
}

#[derive(Clone, Debug)]
pub struct NavSession {
    pub key: String,
    pub uid: String,
    pub server: ServerKey,
    pub id: String,
    pub parent_id: Option<String>,
    pub title: String,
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

#[derive(Clone, Debug)]
pub struct NavDraft {
    pub key: String,
    pub uid: String,
    pub id: String,
    pub server: ServerKey,
    pub project_id: Option<String>,
    pub preview: String,
    pub updated: i64,
}

#[derive(Clone, Debug)]
pub struct NavServer {
    pub key: ServerKey,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct NavProject {
    pub server: ServerKey,
    pub id: String,
    pub name: String,
}

pub struct ViewInput {
    pub sessions: Vec<NavSession>,
    pub drafts: Vec<NavDraft>,
    pub pins: Vec<String>,
    pub groups: GroupsDoc,
    pub selected: Option<String>,
    pub now: i64,
    pub servers: Vec<NavServer>,
    pub projects: Vec<NavProject>,
    pub filters: Filters,
    pub collapsed: HashSet<String>,
    pub expanded: HashMap<String, usize>,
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

#[derive(Clone, Debug)]
pub struct SessionRow {
    pub key: String,
    pub uid: String,
    pub session: NavSession,
    pub status: Status,
    pub request: Option<FamilyRequest>,
    pub depth: usize,
    pub pinned: bool,
    pub selected: bool,
    pub archived: bool,
    pub hidden_until_reply: bool,
}

#[derive(Clone, Debug)]
pub struct DraftRow {
    pub key: String,
    pub uid: String,
    pub draft: NavDraft,
    pub selected: bool,
}

#[derive(Clone, Debug)]
pub enum Row {
    Draft(DraftRow),
    Session(SessionRow),
}

impl Row {
    pub fn key(&self) -> &str {
        match self { Self::Draft(d) => &d.key, Self::Session(s) => &s.key }
    }

    pub fn uid(&self) -> &str {
        match self { Self::Draft(d) => &d.uid, Self::Session(s) => &s.uid }
    }

    pub fn selected(&self) -> bool {
        match self { Self::Draft(d) => d.selected, Self::Session(s) => s.selected }
    }

    fn forced(&self) -> bool {
        match self { Self::Draft(d) => d.selected, Self::Session(s) => s.selected || s.request.is_some() }
    }

    fn activity(&self) -> i64 {
        match self { Self::Draft(d) => d.draft.updated, Self::Session(s) => s.session.activity }
    }
}

pub struct Section {
    pub id: String,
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
    pub filtered_out: bool,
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

fn family_requests(sessions: &[NavSession], subagents: bool) -> HashMap<String, FamilyRequest> {
    let mut children: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, s) in sessions.iter().enumerate() {
        if let Some(pid) = &s.parent_id {
            children.entry(nav_key(&s.server, pid)).or_default().push(idx);
        }
    }
    fn collect_below(
        idx: usize,
        sessions: &[NavSession],
        children: &HashMap<String, Vec<usize>>,
        seen: &mut HashSet<String>,
        out: &mut Vec<FamilyRequest>,
    ) {
        let Some(kids) = children.get(&sessions[idx].key) else { return };
        for &cidx in kids {
            let c = &sessions[cidx];
            if !seen.insert(c.key.clone()) {
                continue;
            }
            if matches!(c.status, Status::Approval | Status::Question) {
                out.push(FamilyRequest { kind: c.status, since: c.request_since.unwrap_or(c.activity) });
            }
            collect_below(cidx, sessions, children, seen, out);
        }
    }
    let mut out = HashMap::new();
    for (idx, s) in sessions.iter().enumerate() {
        let mut found = Vec::new();
        if matches!(s.status, Status::Approval | Status::Question) {
            found.push(FamilyRequest { kind: s.status, since: s.request_since.unwrap_or(s.activity) });
        }
        if !subagents && s.parent_id.is_none() {
            let mut seen = HashSet::new();
            seen.insert(s.key.clone());
            collect_below(idx, sessions, &children, &mut seen, &mut found);
        }
        if let Some(oldest) = found.into_iter().min_by_key(|r| r.since) {
            out.insert(s.key.clone(), oldest);
        }
    }
    out
}

fn project_filter_key(server: &ServerKey, project_id: Option<&str>) -> String {
    match project_id {
        Some(id) => nav_key(server, id),
        None => "none".to_owned(),
    }
}

fn session_matches(s: &NavSession, st: Status, f: &Filters) -> bool {
    if !f.status.is_empty() && !f.status.contains(&st) {
        return false;
    }
    if !f.server.is_empty() && !f.server.contains(&s.server) {
        return false;
    }
    f.project.is_empty() || f.project.contains(&project_filter_key(&s.server, s.project_id.as_deref()))
}

fn draft_matches(d: &NavDraft, f: &Filters) -> bool {
    if !f.status.is_empty() {
        return false;
    }
    if !f.server.is_empty() && !f.server.contains(&d.server) {
        return false;
    }
    f.project.is_empty() || f.project.contains(&project_filter_key(&d.server, d.project_id.as_deref()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Zone { Pinned, Archived, Active }

struct Entry { row: Row, parent: Option<String> }
struct Spec { id: String, kind: SectionKind, heading: Option<SectionHeading>, entries: Vec<Entry> }

pub fn project(input: &ViewInput, settings: &NavigationSettings) -> ListView {
    let requests = family_requests(&input.sessions, settings.subagents);
    let parent_of = |s: &NavSession| s.parent_id.as_ref().map(|pid| nav_key(&s.server, pid));
    let needs_you = |s: &NavSession| requests.contains_key(&s.key);
    let is_hidden = |s: &NavSession| s.hidden || super::hide::is_hidden_until_reply(s, s.hidden_at);
    let active = |s: &NavSession| needs_you(s) || (!s.archived && !is_hidden(s));
    let status_of = |s: &NavSession| requests.get(&s.key).map_or(s.status, |r| r.kind);
    let listed = |s: &NavSession| settings.subagents || s.parent_id.is_none();

    let shown: Vec<&NavSession> = input
        .sessions
        .iter()
        .filter(|s| {
            if !listed(s) {
                return false;
            }
            if input.selected.as_deref() != Some(s.key.as_str()) && !active(s) && !settings.archived {
                return false;
            }
            session_matches(s, status_of(s), &input.filters)
        })
        .collect();

    let pin_set: HashSet<&str> = input.pins.iter().map(String::as_str).collect();
    let zones: HashMap<&str, Zone> = shown
        .iter()
        .map(|s| {
            let z = if pin_set.contains(s.key.as_str()) && (active(s) || input.selected.as_deref() == Some(s.key.as_str())) {
                Zone::Pinned
            } else if !active(s) && settings.archived {
                Zone::Archived
            } else {
                Zone::Active
            };
            (s.key.as_str(), z)
        })
        .collect();

    let attached = |s: &NavSession| -> bool {
        let Some(p) = parent_of(s) else { return false };
        let Some(&pz) = zones.get(p.as_str()) else { return false };
        let Some(&oz) = zones.get(s.key.as_str()) else { return false };
        oz != Zone::Pinned && (pz == Zone::Archived) == (oz == Zone::Archived)
    };

    let mut children: HashMap<String, Vec<&NavSession>> = HashMap::new();
    for s in &shown {
        if attached(s)
            && let Some(p) = parent_of(s)
        {
            children.entry(p).or_default().push(*s);
        }
    }

    let manual_rank: HashMap<&str, usize> = input.groups.order.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
    let cmp_recent = |a: &&NavSession, b: &&NavSession| b.activity.cmp(&a.activity).then_with(|| a.key.cmp(&b.key));
    let cmp_manual = |a: &&NavSession, b: &&NavSession| {
        let ra = manual_rank.get(a.key.as_str()).map_or(0, |&i| i + 1);
        let rb = manual_rank.get(b.key.as_str()).map_or(0, |&i| i + 1);
        ra.cmp(&rb).then_with(|| cmp_recent(a, b))
    };
    let cmp_started = |a: &&NavSession, b: &&NavSession| {
        a.run_since.unwrap_or(i64::MAX).cmp(&b.run_since.unwrap_or(i64::MAX)).then_with(|| a.key.cmp(&b.key))
    };

    let make_row = |s: &NavSession, depth: usize| -> Row {
        Row::Session(SessionRow {
            key: s.key.clone(),
            uid: s.uid.clone(),
            session: s.clone(),
            status: status_of(s),
            request: requests.get(&s.key).cloned(),
            depth,
            pinned: pin_set.contains(s.key.as_str()),
            selected: input.selected.as_deref() == Some(s.key.as_str()),
            archived: zones.get(s.key.as_str()) == Some(&Zone::Archived),
            hidden_until_reply: !s.archived && super::hide::is_hidden_until_reply(s, s.hidden_at),
        })
    };

    let flatten = |root: &NavSession| -> Vec<Entry> {
        let mut out = Vec::new();
        let mut stack: Vec<(&NavSession, usize, Option<String>)> = vec![(root, 0, None)];
        while let Some((cur, depth, parent)) = stack.pop() {
            out.push(Entry { row: make_row(cur, depth), parent });
            if let Some(kids) = children.get(&cur.key) {
                let mut sorted = kids.clone();
                sorted.sort_by(cmp_recent);
                for child in sorted.into_iter().rev() {
                    stack.push((child, depth + 1, Some(cur.key.clone())));
                }
            }
        }
        out
    };

    let build_entries = |mut list: Vec<&NavSession>, sort: fn(&&NavSession, &&NavSession) -> Ordering| -> Vec<Entry> {
        list.sort_by(sort);
        list.into_iter().flat_map(&flatten).collect()
    };

    let tops: Vec<&NavSession> = shown.iter().copied().filter(|s| !attached(s)).collect();
    let placed: Vec<&NavSession> = tops.iter().copied().filter(|s| zones.get(s.key.as_str()) == Some(&Zone::Active)).collect();
    let shelf_keys: HashSet<&str> = if settings.running_at_bottom {
        placed.iter().filter(|s| status_of(s) == Status::Working).map(|s| s.key.as_str()).collect()
    } else {
        HashSet::new()
    };

    let by_key: HashMap<&str, &NavSession> = input.sessions.iter().map(|s| (s.key.as_str(), s)).collect();
    let pinned_entries: Vec<Entry> = input
        .pins
        .iter()
        .filter_map(|k| by_key.get(k.as_str()).copied().filter(|_| zones.get(k.as_str()) == Some(&Zone::Pinned)))
        .flat_map(&flatten)
        .collect();
    let archived_list: Vec<&NavSession> = tops.iter().copied().filter(|s| zones.get(s.key.as_str()) == Some(&Zone::Archived)).collect();
    let archived_entries = build_entries(archived_list, cmp_recent);

    let mut drafts_sorted = input.drafts.clone();
    drafts_sorted.sort_by(|a, b| b.updated.cmp(&a.updated));
    let draft_entries: Vec<Entry> = drafts_sorted
        .into_iter()
        .filter(|d| input.selected.as_deref() == Some(d.key.as_str()) || draft_matches(d, &input.filters))
        .map(|d| Entry {
            row: Row::Draft(DraftRow {
                selected: input.selected.as_deref() == Some(d.key.as_str()),
                key: d.key.clone(),
                uid: d.uid.clone(),
                draft: d,
            }),
            parent: None,
        })
        .collect();

    let body_sessions: Vec<&NavSession> = placed.iter().copied().filter(|s| !shelf_keys.contains(s.key.as_str())).collect();
    let mut specs = vec![
        Spec { id: "drafts".into(), kind: SectionKind::Drafts, heading: None, entries: draft_entries },
        Spec { id: "pinned".into(), kind: SectionKind::Pinned, heading: Some(SectionHeading::Pinned), entries: pinned_entries },
    ];

    // User-created manual groups always show first, regardless of GroupBy (`model.ts:12`, `opencode#67795`).
    let group_ids: HashSet<&str> = input.groups.groups.iter().map(|g| g.id.as_str()).collect();
    for g in &input.groups.groups {
        let mut members: Vec<&NavSession> = body_sessions
            .iter()
            .copied()
            .filter(|s| input.groups.membership.get(&s.key).map(String::as_str) == Some(g.id.as_str()))
            .collect();
        members.sort_by(cmp_manual);
        specs.push(Spec {
            id: format!("group:{}", g.id),
            kind: SectionKind::Group,
            heading: Some(SectionHeading::Group(g.clone())),
            entries: members.into_iter().flat_map(&flatten).collect(),
        });
    }
    let ungrouped_sessions: Vec<&NavSession> = body_sessions
        .iter()
        .copied()
        .filter(|s| input.groups.membership.get(&s.key).is_none_or(|gid| !group_ids.contains(gid.as_str())))
        .collect();

    match settings.group_by {
        GroupBy::None => {
            specs.push(Spec { id: "main".into(), kind: SectionKind::Main, heading: None, entries: build_entries(ungrouped_sessions, cmp_recent) });
        }
        GroupBy::Status => {
            let (mut attn, mut run, mut rec) = (Vec::new(), Vec::new(), Vec::new());
            for s in ungrouped_sessions {
                if requests.contains_key(&s.key) {
                    attn.push(s);
                } else if status_of(s) == Status::Working {
                    run.push(s);
                } else {
                    rec.push(s);
                }
            }
            attn.sort_by(|a, b| {
                requests.get(&a.key).map_or(0, |r| r.since).cmp(&requests.get(&b.key).map_or(0, |r| r.since)).then_with(|| a.key.cmp(&b.key))
            });
            specs.push(Spec { id: "status:attention".into(), kind: SectionKind::Group, heading: Some(SectionHeading::Status(StatusBucket::Attention)), entries: attn.into_iter().flat_map(&flatten).collect() });
            specs.push(Spec { id: "status:running".into(), kind: SectionKind::Group, heading: Some(SectionHeading::Status(StatusBucket::Running)), entries: build_entries(run, cmp_started) });
            specs.push(Spec { id: "status:recent".into(), kind: SectionKind::Group, heading: Some(SectionHeading::Status(StatusBucket::Recent)), entries: build_entries(rec, cmp_recent) });
        }
        GroupBy::Project => {
            struct ProjectBucket<'a> {
                rank: usize,
                project_id: Option<String>,
                name: String,
                list: Vec<&'a NavSession>,
            }
            let mut buckets: HashMap<String, ProjectBucket<'_>> = HashMap::new();
            for s in ungrouped_sessions {
                let (bid, rank, project_id, name) = match &s.project_id {
                    Some(pid) => {
                        let name = input.projects.iter().find(|p| p.server == s.server && p.id == *pid).map_or_else(|| s.project_name.clone(), |p| p.name.clone());
                        (format!("project:{}", nav_key(&s.server, pid)), 0usize, Some(pid.clone()), name)
                    }
                    None => ("project:none".to_owned(), 1usize, None, String::new()),
                };
                buckets.entry(bid).or_insert_with(|| ProjectBucket { rank, project_id, name, list: Vec::new() }).list.push(s);
            }
            let mut ordered: Vec<(String, ProjectBucket<'_>)> = buckets.into_iter().collect();
            ordered.sort_by(|a, b| a.1.rank.cmp(&b.1.rank).then_with(|| rune::text::compare_names(&a.1.name, &b.1.name)));
            for (id, bucket) in ordered {
                specs.push(Spec {
                    id,
                    kind: SectionKind::Group,
                    heading: Some(SectionHeading::Project { project_id: bucket.project_id, name: bucket.name }),
                    entries: build_entries(bucket.list, cmp_recent),
                });
            }
        }
        GroupBy::Server => {
            let mut buckets: HashMap<String, (usize, String, Vec<&NavSession>)> = HashMap::new();
            for s in ungrouped_sessions {
                let rank = input.servers.iter().position(|srv| srv.key == s.server).unwrap_or(input.servers.len());
                let name = input.servers.get(rank).map_or_else(|| s.server.as_str().to_owned(), |srv| srv.name.clone());
                buckets.entry(format!("server:{}", s.server.as_str())).or_insert_with(|| (rank, name, Vec::new())).2.push(s);
            }
            let mut ordered: Vec<(String, usize, String, Vec<&NavSession>)> = buckets.into_iter().map(|(id, (r, n, list))| (id, r, n, list)).collect();
            ordered.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| rune::text::compare_names(&a.2, &b.2)));
            for (id, _, name, list) in ordered {
                specs.push(Spec { id, kind: SectionKind::Group, heading: Some(SectionHeading::Server { name }), entries: build_entries(list, cmp_recent) });
            }
        }
    }

    let shelf_list: Vec<&NavSession> = placed.iter().copied().filter(|s| shelf_keys.contains(s.key.as_str())).collect();
    specs.push(Spec { id: "working".into(), kind: SectionKind::Working, heading: Some(SectionHeading::Running), entries: build_entries(shelf_list, cmp_started) });
    specs.push(Spec { id: "archived".into(), kind: SectionKind::Archived, heading: Some(SectionHeading::Archived), entries: archived_entries });

    let mut sections = Vec::new();
    for item in specs {
        if item.entries.is_empty() && !matches!(item.heading, Some(SectionHeading::Group(_))) {
            continue;
        }
        sections.push(finish(item, input, settings));
    }
    let order: Vec<String> = sections.iter().flat_map(|sec| sec.rows.iter().map(|r| r.uid().to_owned())).collect();
    let base_count = input.sessions.iter().filter(|s| listed(s) && (active(s) || settings.archived)).count();
    let empty = base_count == 0 && input.drafts.is_empty();
    let filtered_out = (base_count > 0 || !input.drafts.is_empty()) && shown.is_empty() && sections.iter().all(|s| s.rows.is_empty());
    ListView { sections, order, empty, filtered_out }
}

fn finish(item: Spec, input: &ViewInput, settings: &NavigationSettings) -> Section {
    let collapsible = item.heading.is_some();
    let collapsed = collapsible && input.collapsed.contains(&item.id);
    let total = item.entries.len();
    let rows: Vec<Row> = if collapsed {
        item.entries.iter().filter(|e| e.row.selected()).map(|e| e.row.clone()).collect()
    } else {
        limited(&item, input, settings)
    };
    let rendered: HashSet<&str> = rows.iter().map(Row::key).collect();
    let hidden: Vec<&Row> = item.entries.iter().map(|e| &e.row).filter(|r| !rendered.contains(r.key())).collect();
    let hidden_mark = if collapsed {
        if hidden.iter().any(|r| matches!(r, Row::Session(s) if s.request.is_some())) {
            Some(HiddenMark::Attention)
        } else if hidden.iter().any(|r| matches!(r, Row::Session(s) if matches!(s.status, Status::Unread | Status::Failed))) {
            Some(HiddenMark::Unread)
        } else {
            None
        }
    } else {
        None
    };
    Section { id: item.id, kind: item.kind, heading: item.heading, collapsed, more: if collapsed { 0 } else { hidden.len() }, rows, total, hidden_mark }
}

fn limited(item: &Spec, input: &ViewInput, settings: &NavigationSettings) -> Vec<Row> {
    let extra = input.expanded.get(&item.id).copied().unwrap_or(0);
    let (count_limit, since_limit) = match item.kind {
        SectionKind::Group | SectionKind::Main => {
            let base = match settings.show {
                ShowCount::N5 => 5,
                ShowCount::N10 => 10,
                ShowCount::N30 => 30,
                ShowCount::Week | ShowCount::All => usize::MAX / 2,
            };
            let since = if extra == 0 && settings.show == ShowCount::Week { input.now.saturating_sub(WEEK_MS) } else { i64::MIN };
            (base.saturating_add(extra), since)
        }
        _ => return item.entries.iter().map(|e| e.row.clone()).collect(),
    };
    let parents: HashMap<&str, Option<&str>> = item.entries.iter().map(|e| (e.row.key(), e.parent.as_deref())).collect();
    let mut keep: HashSet<&str> = HashSet::new();
    for (idx, e) in item.entries.iter().enumerate() {
        let fresh = matches!(e.row, Row::Draft(_)) || e.row.activity() >= since_limit;
        if (idx < count_limit && fresh) || e.row.forced() {
            let mut cur = Some(e.row.key());
            while let Some(k) = cur {
                if !keep.insert(k) {
                    break;
                }
                cur = parents.get(k).copied().flatten().filter(|p| parents.contains_key(p));
            }
        }
    }
    item.entries.iter().filter(|e| keep.contains(e.row.key())).map(|e| e.row.clone()).collect()
}

/// Builds a ViewInput from live App state (source.ts).
pub fn collect_input(s: &App) -> ViewInput {
    let here = crate::servers::runtime::active(s).clone();
    let servers: Vec<NavServer> = crate::servers::registry::list(s)
        .into_iter()
        .filter(|e| !crate::servers::registry::is_hidden(s, &e.key()))
        .map(|e| NavServer { key: e.key(), name: crate::servers::registry::label(&e.conn) })
        .collect();
    let projects: Vec<NavProject> = s.projects.iter().map(|p| NavProject { server: here.clone(), id: p.id.clone(), name: p.name.clone() }).collect();
    let mut running_by_parent: HashMap<&str, usize> = HashMap::with_capacity(s.running.len());
    for rid in &s.running {
        if let Some(p) = s.session(rid).and_then(|i| i.parent.as_deref()) {
            *running_by_parent.entry(p).or_default() += 1;
        }
    }
    // Chain the separately loaded archived roots (`inbox_archived()`) so New Navigation's
    // "Show archived" section stays populated with `archived=false` on `SESSION_INDEX_PATH`.
    let sessions: Vec<NavSession> = s
        .sessions
        .iter()
        .chain(s.inbox_archived().iter().filter(|a| s.session(&a.id).is_none()))
        .filter(|info| !crate::view::is_automation(&info.title))
        .map(|info| {
            let key = nav_key(&here, &info.id);
            let uid = crate::tabs::session_uid(&here, &info.id);
            let st = session_status(s, &here, info);
            let project = s.project_for_session(info);
            let project_id = project.map(|p| p.id.clone()).or_else(|| (!info.project.is_empty() && info.project != "global").then(|| info.project.clone()));
            let project_name = project.map(|p| p.name.clone()).unwrap_or_else(|| opencode_kit::path::basename(&info.directory).to_owned());
            let hidden = crate::session_menu::preferences::hidden(&here, &info.id);
            let hidden_at = crate::session_menu::preferences::hidden_at(&here, &info.id);
            let worktree = project
                .filter(|p| p.directory != info.directory)
                .map(|_| opencode_kit::path::basename(&info.directory).to_owned());
            let running_children = running_by_parent.get(info.id.as_str()).copied().unwrap_or(0);
            NavSession {
                key,
                uid,
                server: here.clone(),
                id: info.id.clone(),
                parent_id: info.parent.clone(),
                title: info.title.clone(),
                project_id,
                project_name,
                branch: None,
                worktree,
                running_children,
                status: st,
                request_since: matches!(st, Status::Approval | Status::Question).then_some(info.updated),
                run_since: (st == Status::Working).then_some(info.updated),
                activity: s.recent_page.time(info),
                archived: info.archived.is_some(),
                hidden,
                hidden_at,
            }
        })
        .collect();
    let drafts: Vec<NavDraft> = crate::view::inbox::draft_ids(s)
        .into_iter()
        .filter_map(|id| {
            let t = s.tabs.iter().find(|t| t.is_draft() && t.id == id)?;
            // Single-line draft preview (`packages/app/src/shell/navigation/source.ts:146`).
            let preview = crate::tabs::draft_title(s.draft_text(&t.id).as_deref());
            Some(NavDraft {
                key: format!("draft:{}", t.id),
                uid: t.uid(),
                id: t.id.clone(),
                server: t.server.clone(),
                project_id: None,
                preview,
                updated: s.now_minute_ms(),
            })
        })
        .collect();
    let mut pin_keys = Vec::new();
    for item in &pins::state(s).doc.items {
        match item {
            PinItem::Session(r) => pin_keys.push(nav_key(&r.server, &r.session_id)),
            PinItem::Group(g) => {
                for r in &g.sessions {
                    pin_keys.push(nav_key(&r.server, &r.session_id));
                }
            }
        }
    }
    let selected = if s.settings_open() {
        None
    } else {
        match &*s.route {
            Route::Session { server, id } => Some(nav_key(server, id)),
            Route::Draft(id) => Some(format!("draft:{id}")),
            Route::Home | Route::Automations => None,
        }
    };
    let nav_state = super::state(s);
    ViewInput {
        sessions,
        drafts,
        pins: pin_keys,
        groups: nav_state.groups.doc.clone(),
        selected,
        now: s.now_minute_ms(),
        servers,
        projects,
        filters: nav_state.filters.clone(),
        collapsed: nav_state.collapsed.clone(),
        expanded: nav_state.expanded.clone(),
    }
}

fn session_status(s: &App, server: &ServerKey, info: &opencode_kit::model::SessionInfo) -> Status {
    let (permission, form) = s.family_requests(&info.id);
    if permission.is_some() {
        return Status::Approval;
    }
    if form.is_some() {
        return Status::Question;
    }
    let muted = crate::session_menu::preferences::muted(server, &info.id);
    match s.tab_status(&info.id) {
        Some(TabStatus::Attention) => Status::Approval,
        Some(TabStatus::Busy) => Status::Working,
        Some(TabStatus::Failed) if !muted => Status::Failed,
        Some(TabStatus::Unread) if !muted => Status::Unread,
        _ => Status::Idle,
    }
}
