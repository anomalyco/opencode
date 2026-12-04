//! Pure projection engine for New navigation's Sessions list
//! (`packages/app/src/shell/navigation/view.ts`, `opencode#67793`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_feature_settings::new_navigation::{GroupBy, NavigationSettings, ShowCount};

use super::groups::nav_key;
pub use super::model::*;
pub use super::source::collect_input;

const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

fn family_requests(sessions: &[Rc<NavSession>], subagents: bool) -> HashMap<usize, FamilyRequest> {
    if !sessions.iter().any(|s| matches!(s.status, Status::Approval | Status::Question)) {
        return HashMap::new();
    }
    let by_key: HashMap<&str, usize> = if !subagents {
        sessions.iter().enumerate().map(|(i, s)| (s.key.as_str(), i)).collect()
    } else {
        HashMap::new()
    };
    let mut out: HashMap<usize, FamilyRequest> = HashMap::new();
    let mut record = |target: usize, req: FamilyRequest| {
        out.entry(target)
            .and_modify(|cur| {
                if req.since < cur.since {
                    *cur = req;
                }
            })
            .or_insert(req);
    };
    for (idx, s) in sessions.iter().enumerate() {
        if !matches!(s.status, Status::Approval | Status::Question) {
            continue;
        }
        let req = FamilyRequest { kind: s.status, since: s.request_since.unwrap_or(s.activity) };
        record(idx, req);
        if !subagents && s.parent_id.is_some() {
            let mut seen = HashSet::with_capacity(8);
            seen.insert(idx);
            let mut cur = idx;
            while let Some(pid) = sessions[cur].parent_id.as_deref() {
                let pkey = nav_key(&sessions[cur].server, pid);
                let Some(&pidx) = by_key.get(pkey.as_str()) else { break };
                if !seen.insert(pidx) {
                    break;
                }
                cur = pidx;
                if sessions[cur].parent_id.is_none() {
                    record(cur, req);
                    break;
                }
            }
        }
    }
    out
}

fn session_matches(s: &NavSession, st: Status, f: &Filters) -> bool {
    if !f.status.is_empty() && !f.status.contains(&st) {
        return false;
    }
    if !f.server.is_empty() && !f.server.contains(&s.server) {
        return false;
    }
    if f.project.is_empty() {
        return true;
    }
    match s.project_id.as_deref() {
        Some(pid) => {
            let srv = s.server.as_str();
            f.project.iter().any(|pk| pk.strip_prefix(srv).and_then(|r| r.strip_prefix('\0')) == Some(pid))
        }
        None => f.project.iter().any(|pk| pk == "none"),
    }
}

fn draft_matches(d: &NavDraft, f: &Filters) -> bool {
    if !f.status.is_empty() {
        return false;
    }
    if !f.server.is_empty() && !f.server.contains(&d.server) {
        return false;
    }
    if f.project.is_empty() {
        return true;
    }
    match d.project_id.as_deref() {
        Some(pid) => {
            let srv = d.server.as_str();
            f.project.iter().any(|pk| pk.strip_prefix(srv).and_then(|r| r.strip_prefix('\0')) == Some(pid))
        }
        None => f.project.iter().any(|pk| pk == "none"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Zone { Pinned, Archived, Active }

#[derive(Clone, Copy)]
struct SessionEntry {
    idx: usize,
    depth: usize,
    parent_pos: Option<usize>,
}

enum SpecEntries {
    Drafts(Vec<DraftRow>),
    Sessions(Vec<SessionEntry>),
}

impl SpecEntries {
    fn is_empty(&self) -> bool {
        match self { Self::Drafts(v) => v.is_empty(), Self::Sessions(v) => v.is_empty() }
    }
}

struct Spec {
    id: String,
    kind: SectionKind,
    heading: Option<SectionHeading>,
    entries: SpecEntries,
}

pub fn project(input: &ViewInput, settings: &NavigationSettings) -> ListView {
    let n = input.sessions.len();
    let requests = family_requests(&input.sessions, settings.subagents);
    let needs_you = |idx: usize| requests.contains_key(&idx);
    let is_hidden = |s: &NavSession| s.hidden || super::hide::is_hidden_until_reply(s, s.hidden_at);
    let active = |idx: usize, s: &NavSession| needs_you(idx) || (!s.archived && !is_hidden(s));
    let status_of = |idx: usize, s: &NavSession| requests.get(&idx).map_or(s.status, |r| r.kind);
    let listed = |s: &NavSession| settings.subagents || s.parent_id.is_none();

    let pin_set: HashSet<&str> = input.pins.iter().map(String::as_str).collect();
    let selected_key = input.selected.as_deref();

    let mut zones: Vec<Option<Zone>> = Vec::with_capacity(n);
    let mut base_count = 0usize;
    let mut shown_count = 0usize;
    for (idx, s) in input.sessions.iter().enumerate() {
        let is_listed = listed(s);
        let is_active = active(idx, s);
        if is_listed && (is_active || settings.archived) {
            base_count += 1;
        }
        if !is_listed {
            zones.push(None);
            continue;
        }
        let is_sel = selected_key == Some(s.key.as_str());
        if !is_sel && !is_active && !settings.archived {
            zones.push(None);
            continue;
        }
        if !session_matches(s, status_of(idx, s), &input.filters) {
            zones.push(None);
            continue;
        }
        shown_count += 1;
        let z = if pin_set.contains(s.key.as_str()) && (is_active || is_sel) {
            Zone::Pinned
        } else if !is_active && settings.archived {
            Zone::Archived
        } else {
            Zone::Active
        };
        zones.push(Some(z));
    }

    let need_by_key = settings.subagents || !input.pins.is_empty();
    let by_key: HashMap<&str, usize> = if need_by_key {
        input.sessions.iter().enumerate().map(|(i, s)| (s.key.as_str(), i)).collect()
    } else {
        HashMap::new()
    };

    let mut parent_idx: Vec<Option<usize>> = vec![None; n];
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    if settings.subagents {
        for (idx, s) in input.sessions.iter().enumerate() {
            let Some(oz) = zones[idx] else { continue };
            if oz == Zone::Pinned {
                continue;
            }
            let Some(pid) = s.parent_id.as_deref() else { continue };
            let pkey = nav_key(&s.server, pid);
            let Some(&pidx) = by_key.get(pkey.as_str()) else { continue };
            let Some(pz) = zones[pidx] else { continue };
            if (pz == Zone::Archived) == (oz == Zone::Archived) {
                parent_idx[idx] = Some(pidx);
                children.entry(pidx).or_default().push(idx);
            }
        }
    }

    let manual_rank: HashMap<&str, usize> = input.groups.order.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
    let cmp_recent = |&a: &usize, &b: &usize| {
        let (sa, sb) = (&input.sessions[a], &input.sessions[b]);
        sb.activity.cmp(&sa.activity).then_with(|| sa.key.cmp(&sb.key))
    };
    let cmp_manual = |&a: &usize, &b: &usize| {
        let ra = manual_rank.get(input.sessions[a].key.as_str()).map_or(0, |&i| i + 1);
        let rb = manual_rank.get(input.sessions[b].key.as_str()).map_or(0, |&i| i + 1);
        ra.cmp(&rb).then_with(|| cmp_recent(&a, &b))
    };
    let cmp_started = |&a: &usize, &b: &usize| {
        let (sa, sb) = (&input.sessions[a], &input.sessions[b]);
        sa.run_since.unwrap_or(i64::MAX).cmp(&sb.run_since.unwrap_or(i64::MAX)).then_with(|| sa.key.cmp(&sb.key))
    };

    let flatten_roots = |roots: Vec<usize>| -> Vec<SessionEntry> {
        if children.is_empty() {
            return roots.into_iter().map(|idx| SessionEntry { idx, depth: 0, parent_pos: None }).collect();
        }
        let mut out = Vec::with_capacity(roots.len());
        let mut stack: Vec<(usize, usize, Option<usize>)> = Vec::new();
        for root in roots {
            stack.push((root, 0, None));
            while let Some((cur, depth, parent_pos)) = stack.pop() {
                let pos = out.len();
                out.push(SessionEntry { idx: cur, depth, parent_pos });
                if let Some(kids) = children.get(&cur) {
                    let mut sorted = kids.clone();
                    sorted.sort_by(&cmp_recent);
                    for child in sorted.into_iter().rev() {
                        stack.push((child, depth + 1, Some(pos)));
                    }
                }
            }
        }
        out
    };

    let build_entries = |mut list: Vec<usize>, sort: &dyn Fn(&usize, &usize) -> Ordering| -> Vec<SessionEntry> {
        list.sort_by(sort);
        flatten_roots(list)
    };

    let mut placed: Vec<usize> = Vec::new();
    let mut archived_list: Vec<usize> = Vec::new();
    for idx in 0..n {
        if parent_idx[idx].is_some() {
            continue;
        }
        match zones[idx] {
            Some(Zone::Active) => placed.push(idx),
            Some(Zone::Archived) => archived_list.push(idx),
            _ => {}
        }
    }

    let pinned_roots: Vec<usize> = input
        .pins
        .iter()
        .filter_map(|k| by_key.get(k.as_str()).copied().filter(|&idx| zones[idx] == Some(Zone::Pinned)))
        .collect();
    let pinned_entries = flatten_roots(pinned_roots);
    let archived_entries = build_entries(archived_list, &cmp_recent);

    let mut drafts_sorted = input.drafts.clone();
    drafts_sorted.sort_by_key(|d| std::cmp::Reverse(d.updated));
    let draft_rows: Vec<DraftRow> = drafts_sorted
        .into_iter()
        .filter(|d| selected_key == Some(d.key.as_str()) || draft_matches(d, &input.filters))
        .map(|d| DraftRow {
            selected: selected_key == Some(d.key.as_str()),
            uid: d.uid.clone(),
            vkey: format!("nav-vdraft-{}", d.id),
            draft: d,
        })
        .collect();

    let mut body_sessions: Vec<usize> = Vec::with_capacity(placed.len());
    let mut shelf_list: Vec<usize> = Vec::new();
    for &idx in &placed {
        if settings.running_at_bottom && status_of(idx, &input.sessions[idx]) == Status::Working {
            shelf_list.push(idx);
        } else {
            body_sessions.push(idx);
        }
    }

    let mut specs = vec![
        Spec { id: "drafts".into(), kind: SectionKind::Drafts, heading: None, entries: SpecEntries::Drafts(draft_rows) },
        Spec { id: "pinned".into(), kind: SectionKind::Pinned, heading: Some(SectionHeading::Pinned), entries: SpecEntries::Sessions(pinned_entries) },
    ];

    // User-created manual groups always show first, regardless of GroupBy (`model.ts:12`, `opencode#67795`).
    let group_ids: HashSet<&str> = input.groups.groups.iter().map(|g| g.id.as_str()).collect();
    for g in &input.groups.groups {
        let mut members: Vec<usize> = body_sessions
            .iter()
            .copied()
            .filter(|&idx| input.groups.membership.get(&input.sessions[idx].key).map(String::as_str) == Some(g.id.as_str()))
            .collect();
        members.sort_by(&cmp_manual);
        specs.push(Spec {
            id: format!("group:{}", g.id),
            kind: SectionKind::Group,
            heading: Some(SectionHeading::Group(g.clone())),
            entries: SpecEntries::Sessions(flatten_roots(members)),
        });
    }
    let ungrouped_sessions: Vec<usize> = if group_ids.is_empty() {
        body_sessions
    } else {
        body_sessions
            .into_iter()
            .filter(|&idx| input.groups.membership.get(&input.sessions[idx].key).is_none_or(|gid| !group_ids.contains(gid.as_str())))
            .collect()
    };

    match settings.group_by {
        GroupBy::None => {
            specs.push(Spec { id: "main".into(), kind: SectionKind::Main, heading: None, entries: SpecEntries::Sessions(build_entries(ungrouped_sessions, &cmp_recent)) });
        }
        GroupBy::Status => {
            let (mut attn, mut run, mut rec) = (Vec::new(), Vec::new(), Vec::new());
            for idx in ungrouped_sessions {
                if requests.contains_key(&idx) {
                    attn.push(idx);
                } else if status_of(idx, &input.sessions[idx]) == Status::Working {
                    run.push(idx);
                } else {
                    rec.push(idx);
                }
            }
            attn.sort_by(|&a, &b| {
                requests
                    .get(&a)
                    .map_or(0, |r| r.since)
                    .cmp(&requests.get(&b).map_or(0, |r| r.since))
                    .then_with(|| input.sessions[a].key.cmp(&input.sessions[b].key))
            });
            specs.push(Spec { id: "status:attention".into(), kind: SectionKind::Group, heading: Some(SectionHeading::Status(StatusBucket::Attention)), entries: SpecEntries::Sessions(flatten_roots(attn)) });
            specs.push(Spec { id: "status:running".into(), kind: SectionKind::Group, heading: Some(SectionHeading::Status(StatusBucket::Running)), entries: SpecEntries::Sessions(build_entries(run, &cmp_started)) });
            specs.push(Spec { id: "status:recent".into(), kind: SectionKind::Group, heading: Some(SectionHeading::Status(StatusBucket::Recent)), entries: SpecEntries::Sessions(build_entries(rec, &cmp_recent)) });
        }
        GroupBy::Project => {
            struct ProjectBucket {
                rank: usize,
                project_id: Option<String>,
                name: String,
                list: Vec<usize>,
            }
            let mut buckets: HashMap<String, ProjectBucket> = HashMap::new();
            for idx in ungrouped_sessions {
                let s = &input.sessions[idx];
                let (bid, rank, project_id, name) = match &s.project_id {
                    Some(pid) => {
                        let name = input
                            .projects
                            .iter()
                            .find(|p| p.server == s.server && p.id == *pid)
                            .map_or_else(|| s.project_name.clone(), |p| p.name.clone());
                        (format!("project:{}", nav_key(&s.server, pid)), 0usize, Some(pid.clone()), name)
                    }
                    None => ("project:none".to_owned(), 1usize, None, String::new()),
                };
                buckets.entry(bid).or_insert_with(|| ProjectBucket { rank, project_id, name, list: Vec::new() }).list.push(idx);
            }
            let mut ordered: Vec<(String, ProjectBucket)> = buckets.into_iter().collect();
            ordered.sort_by(|a, b| a.1.rank.cmp(&b.1.rank).then_with(|| rune::text::compare_names(&a.1.name, &b.1.name)));
            for (id, bucket) in ordered {
                specs.push(Spec {
                    id,
                    kind: SectionKind::Group,
                    heading: Some(SectionHeading::Project { project_id: bucket.project_id, name: bucket.name }),
                    entries: SpecEntries::Sessions(build_entries(bucket.list, &cmp_recent)),
                });
            }
        }
        GroupBy::Server => {
            let mut buckets: HashMap<String, (usize, String, Vec<usize>)> = HashMap::new();
            for idx in ungrouped_sessions {
                let s = &input.sessions[idx];
                let rank = input.servers.iter().position(|srv| srv.key == s.server).unwrap_or(input.servers.len());
                let name = input.servers.get(rank).map_or_else(|| s.server.as_str().to_owned(), |srv| srv.name.clone());
                buckets.entry(format!("server:{}", s.server.as_str())).or_insert_with(|| (rank, name, Vec::new())).2.push(idx);
            }
            let mut ordered: Vec<(String, usize, String, Vec<usize>)> = buckets.into_iter().map(|(id, (r, nm, list))| (id, r, nm, list)).collect();
            ordered.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| rune::text::compare_names(&a.2, &b.2)));
            for (id, _, name, list) in ordered {
                specs.push(Spec { id, kind: SectionKind::Group, heading: Some(SectionHeading::Server { name }), entries: SpecEntries::Sessions(build_entries(list, &cmp_recent)) });
            }
        }
    }

    specs.push(Spec { id: "archived".into(), kind: SectionKind::Archived, heading: Some(SectionHeading::Archived), entries: SpecEntries::Sessions(archived_entries) });
    specs.push(Spec { id: "working".into(), kind: SectionKind::Working, heading: Some(SectionHeading::Running), entries: SpecEntries::Sessions(build_entries(shelf_list, &cmp_started)) });

    let make_session_row = |idx: usize, depth: usize| -> Row {
        let s = &input.sessions[idx];
        Row::Session(SessionRow {
            session: Rc::clone(s),
            status: status_of(idx, s),
            depth,
            pinned: pin_set.contains(s.key.as_str()),
            selected: selected_key == Some(s.key.as_str()),
            archived: zones[idx] == Some(Zone::Archived),
            hidden_until_reply: !s.archived && super::hide::is_hidden_until_reply(s, s.hidden_at),
        })
    };

    let mut sections = Vec::with_capacity(specs.len());
    for item in specs {
        if item.entries.is_empty() && !matches!(item.heading, Some(SectionHeading::Group(_))) {
            continue;
        }
        sections.push(finish(item, input, settings, &requests, &status_of, &make_session_row));
    }
    let total_rows: usize = sections.iter().map(|sec| sec.rows.len()).sum();
    let mut order = Vec::with_capacity(total_rows);
    for sec in &sections {
        for r in &sec.rows {
            order.push(r.uid().to_owned());
        }
    }
    let empty = base_count == 0 && input.drafts.is_empty();
    let filtered_out = (base_count > 0 || !input.drafts.is_empty()) && shown_count == 0 && total_rows == 0;
    ListView { sections, order, empty, filtered_out }
}

fn finish(
    item: Spec,
    input: &ViewInput,
    settings: &NavigationSettings,
    requests: &HashMap<usize, FamilyRequest>,
    status_of: &dyn Fn(usize, &NavSession) -> Status,
    make_session_row: &dyn Fn(usize, usize) -> Row,
) -> Section {
    let collapsible = item.heading.is_some();
    let collapsed = collapsible && input.collapsed.contains(&item.id);
    let selected_key = input.selected.as_deref();
    let vhdr_key = format!("nav-vhdr-{}", item.id);
    let vmore_key = format!("nav-vmore-{}", item.id);

    match item.entries {
        SpecEntries::Drafts(drafts) => {
            let total = drafts.len();
            let rows: Vec<Row> = if collapsed {
                drafts.into_iter().filter(|d| d.selected).map(Row::Draft).collect()
            } else {
                drafts.into_iter().map(Row::Draft).collect()
            };
            Section {
                id: item.id,
                vhdr_key,
                vmore_key,
                kind: item.kind,
                heading: item.heading,
                collapsed,
                more: 0,
                rows,
                total,
                hidden_mark: None,
            }
        }
        SpecEntries::Sessions(entries) => {
            let total = entries.len();
            let mut keep = vec![false; total];
            if collapsed {
                for (pos, e) in entries.iter().enumerate() {
                    if selected_key == Some(input.sessions[e.idx].key.as_str()) {
                        keep[pos] = true;
                    }
                }
            } else if matches!(item.kind, SectionKind::Group | SectionKind::Main) {
                let extra = input.expanded.get(&item.id).copied().unwrap_or(0);
                let base = match settings.show {
                    ShowCount::N5 => 5,
                    ShowCount::N10 => 10,
                    ShowCount::N30 => 30,
                    ShowCount::Week | ShowCount::All => usize::MAX / 2,
                };
                let count_limit = base.saturating_add(extra);
                let since_limit = if extra == 0 && settings.show == ShowCount::Week {
                    input.now.saturating_sub(WEEK_MS)
                } else {
                    i64::MIN
                };
                for (pos, e) in entries.iter().enumerate() {
                    let s = &input.sessions[e.idx];
                    let forced = selected_key == Some(s.key.as_str()) || requests.contains_key(&e.idx);
                    if (pos < count_limit && s.activity >= since_limit) || forced {
                        let mut cur = Some(pos);
                        while let Some(p) = cur {
                            if keep[p] {
                                break;
                            }
                            keep[p] = true;
                            cur = entries[p].parent_pos;
                        }
                    }
                }
            } else {
                keep.fill(true);
            }

            let mut kept_count = 0usize;
            let mut hidden_attn = false;
            let mut hidden_unread = false;
            for (pos, e) in entries.iter().enumerate() {
                if keep[pos] {
                    kept_count += 1;
                } else if collapsed {
                    if requests.contains_key(&e.idx) {
                        hidden_attn = true;
                    } else if matches!(status_of(e.idx, &input.sessions[e.idx]), Status::Unread | Status::Failed) {
                        hidden_unread = true;
                    }
                }
            }
            let hidden_mark = if !collapsed {
                None
            } else if hidden_attn {
                Some(HiddenMark::Attention)
            } else if hidden_unread {
                Some(HiddenMark::Unread)
            } else {
                None
            };
            let mut rows = Vec::with_capacity(kept_count);
            for (pos, e) in entries.iter().enumerate() {
                if keep[pos] {
                    rows.push(make_session_row(e.idx, e.depth));
                }
            }
            Section {
                id: item.id,
                vhdr_key,
                vmore_key,
                kind: item.kind,
                heading: item.heading,
                collapsed,
                more: if collapsed { 0 } else { total - kept_count },
                rows,
                total,
                hidden_mark,
            }
        }
    }
}